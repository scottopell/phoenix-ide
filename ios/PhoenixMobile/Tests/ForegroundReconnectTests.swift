import Network
import XCTest

@testable import PhoenixMobile

/// Coming back to an open conversation (REQ-IOS-005), against a local HTTP server
/// whose streams stay silent unless told otherwise.
@MainActor
final class ForegroundReconnectTests: XCTestCase {
    private var server: StreamServer!
    private var model: AppModel!
    private var directory = DiskStore.baseDirectory

    override func setUp() async throws {
        directory = DiskStore.baseDirectory
        DiskStore.baseDirectory = FileManager.default.temporaryDirectory
            .appendingPathComponent("phoenix-foreground-\(UUID().uuidString)")
        UserDefaults.standard.removeObject(forKey: "phoenix.coordinatorConversationId")
        UserDefaults.standard.removeObject(forKey: "phoenix.serverURL")
        server = try await StreamServer.start()
        model = AppModel()
        model.connectivity.stopObservingForTesting()
        model.installAPIForTesting(baseURL: try XCTUnwrap(URL(string: server.url)))
    }

    override func tearDown() async throws {
        model?.backgrounded()
        model = nil
        server?.stop()
        DiskStore.baseDirectory = directory
        UserDefaults.standard.removeObject(forKey: "phoenix.serverURL")
    }

    /// A stream that is silent for 45 s is connected anew by itself, so what something
    /// else is to bring about must be seen before that.
    private let beforeIdle = 30.0

    @discardableResult
    private func eventually(
        _ what: @autoclosure () -> String, within seconds: Double = 60, file: StaticString = #filePath, line: UInt = #line,
        _ condition: () -> Bool
    ) async -> Double {
        let start = ContinuousClock.now
        while !condition(), ContinuousClock.now < start + .seconds(seconds) {
            try? await Task.sleep(for: .milliseconds(20))
        }
        XCTAssertTrue(condition(), "never: \(what()); \(server.timeline)", file: file, line: line)
        let taken = ContinuousClock.now - start
        return Double(taken.components.seconds) + Double(taken.components.attoseconds) / 1e18
    }

    private func settle(_ seconds: Double = 0.5) async { try? await Task.sleep(for: .seconds(seconds)) }

    private func open(_ row: String = "X") async throws -> ConversationSession {
        let session = try XCTUnwrap(model.session(for: row))
        session.start()
        await eventually("live (\(session.streamStateForTesting))") { session.showsLatest }
        return session
    }

    /// A state restored from the cache can be acted on only once the server's snapshot
    /// confirms it, and only with a token from the latest snapshot (REQ-IOS-012).
    func testACachedApprovalIsActionableOnlyOnceTheSnapshotConfirmsIt() async throws {
        let approval = #"{"type":"awaiting_task_approval","title":"Fix login","priority":"p1","plan":"1. do it"}"#
        let cached = try JSONDecoder().decode(
            Conversation.self, from: Data(#"{"id":"X","slug":"x","state":\#(approval)}"#.utf8))
        ConversationSession.seedForUITesting(conversation: cached, messages: [])
        server.initState = approval
        server.snapshotDelay = 1
        let session = try XCTUnwrap(model.session(for: "X"))
        guard case .awaitingTaskApproval = session.typedState else {
            return XCTFail("not the cached approval: \(session.typedState)")
        }
        XCTAssertNil(session.current)
        XCTAssertEqual(session.actionReadiness, .confirming)
        session.start()
        await settle(0.5)
        XCTAssertNil(session.current, session.streamStateForTesting)
        XCTAssertEqual(session.actionReadiness, .confirming)

        await eventually("live (\(session.streamStateForTesting))") { session.showsLatest }
        guard case .awaitingTaskApproval = session.typedState else {
            return XCTFail("not the server's approval: \(session.typedState)")
        }
        let first = try XCTUnwrap(session.current)
        XCTAssertEqual(session.actionReadiness, .ready)

        model.backgrounded()
        XCTAssertNil(session.current)
        XCTAssertEqual(session.actionReadiness, .confirming)
        model.foregrounded()
        await eventually("live again (\(session.streamStateForTesting))") { session.showsLatest }
        XCTAssertNotEqual(session.current, first)
        XCTAssertNil(session.perform(.rejectTask, current: first), "a token from an earlier snapshot")
        XCTAssertNil(session.actionInFlight)
    }

    /// Stop is shown and acts before the snapshot: the server refuses a cancel when nothing runs.
    func testStopActsOnACachedTurnBeforeTheSnapshot() async throws {
        let cached = try JSONDecoder().decode(
            Conversation.self,
            from: Data(#"{"id":"X","slug":"x","state":{"type":"llm_requesting","attempt":1}}"#.utf8))
        ConversationSession.seedForUITesting(conversation: cached, messages: [])
        let session = try XCTUnwrap(model.session(for: "X"))
        XCTAssertNil(session.current)
        XCTAssertTrue(session.showsStop)
        let stop = try XCTUnwrap(session.cancel(), "Stop before the snapshot")
        await stop.value
        await eventually("cancel sent") { self.server.log.contains { $0.contains("/cancel") } }
    }

    /// The events stream sends its first frame after 15 s, its keep-alive.
    func testTheOpenConversationIsLiveAtOnceThoughNoEventArrives() async throws {
        let session = try await open()
        model.backgrounded()
        await settle()
        server.forget()
        // The list stream is never answered.
        server.holdsList = true
        model.foregrounded()
        await eventually("live again (\(session.streamStateForTesting))") { session.showsLatest }
    }

    /// A cancelled loop can still be waiting for its last bytes.
    func testGoingToTheBackgroundIsNotALostConnection() async throws {
        let session = try await open()
        model.backgrounded()
        for _ in 0..<40 {
            XCTAssertEqual(session.connection, .idle)
            await settle(0.025)
        }
    }

    /// Delivery waits for the list stream's list.
    func testQueuedMessagesAreSentAfterTheListThoughNoEventArrives() async throws {
        let session = try await open()
        model.backgrounded()
        _ = await session.outbox.enqueue(text: "queued")
        server.forget()
        server.holdsList = true
        model.foregrounded()
        await eventually("live (\(session.streamStateForTesting))") { session.showsLatest }
        await settle(1)
        XCTAssertFalse(server.log.contains { $0.contains("/chat") }, "\(server.timeline)")
        server.holdsList = false
        await eventually("sent") { self.server.log.contains { $0.contains("/chat") } }
    }

    /// An attempt that fails is followed by another, whose list lets delivery go; no
    /// list is asked for apart from the stream.
    func testAListStreamThatFailsIsConnectedAnew() async throws {
        let session = try await open()
        model.backgrounded()
        _ = await session.outbox.enqueue(text: "queued")
        server.forget()
        server.eventsFail = true
        model.foregrounded()
        await eventually("a failed attempt") { self.server.count("/events") == 1 }
        await settle(0.3)
        XCTAssertEqual(server.count("/chat"), 0)
        server.eventsFail = false
        await eventually("sent") { self.server.count("/chat") > 0 }
        XCTAssertEqual(server.count("/events"), 2, "\(server.timeline)")
        XCTAssertFalse(server.log.contains("GET /api/product-conversations"), "\(server.timeline)")
    }

    /// A failure that ends the stream for good is still shown with the list.
    func testAListStreamRefusedForGoodReportsWhy() async throws {
        server.eventsFailStatus = "401 Unauthorized"
        server.eventsFail = true
        model.startAggregateEventStreamForTesting()
        await eventually("reported") { self.model.listStore.lastError != nil }
        await eventually("ended") { !self.model.aggregateEventStreamOwnedForTesting }
        XCTAssertEqual(server.count("/events"), 1, "\(server.timeline)")
    }

    /// A stream that ends before its list is reported as a list that failed.
    func testAListStreamClosedBeforeItsListReportsIt() async throws {
        server.eventsCloseEmpty = true
        model.startAggregateEventStreamForTesting()
        await eventually("reported") { self.model.listStore.lastError != nil }
    }

    /// A list that has not come in time ends the attempt.
    func testAListThatIsLateEndsTheAttempt() async throws {
        let session = try await open()
        model.setListStreamFirstDeadlineForTesting(0.5)
        model.backgrounded()
        _ = await session.outbox.enqueue(text: "queued")
        server.forget()
        server.holdsList = true
        model.foregrounded()
        await eventually("another attempt", within: 10) { self.server.count("/events") == 2 }
        XCTAssertEqual(server.count("/chat"), 0)
        server.holdsList = false
        await eventually("sent") { self.server.count("/chat") > 0 }
    }

    /// Later lists of a connection are applied, but not one whose sequence is not
    /// above the last applied.
    func testALaterListIsAppliedUnlessItIsNotNewer() async throws {
        _ = try await open()
        model.startAggregateEventStreamForTesting()
        await eventually("listed") { self.model.listStore.conversations.map(\.title) == ["X"] }
        server.push(sequence: 1, title: "stale")
        await settle()
        XCTAssertEqual(model.listStore.conversations.map(\.title), ["X"])
        server.push(sequence: 2, title: "renamed")
        await eventually("renamed") { self.model.listStore.conversations.map(\.title) == ["renamed"] }
        XCTAssertEqual(server.count("/events"), 1, "\(server.timeline)")
    }

    /// Pull to refresh connects the list stream anew and returns with that
    /// connection's list; the list is not read apart from the stream.
    func testPullToRefreshConnectsTheListStreamAnew() async throws {
        model.startAggregateEventStreamForTesting()
        await eventually("listed") { self.model.listStore.conversations.map(\.title) == ["X"] }
        server.rename("renamed")
        await model.refreshList()
        XCTAssertEqual(model.listStore.conversations.map(\.title), ["renamed"])
        XCTAssertEqual(server.count("/events"), 2, "\(server.timeline)")
        XCTAssertFalse(server.log.contains("GET /api/product-conversations"), "\(server.timeline)")
    }

    /// It is under way until its list is applied.
    func testPullToRefreshIsUnderWayUntilItsList() async throws {
        server.holdsList = true
        let refresh = Task { await self.model.refreshList() }
        await eventually("asked") { self.server.count("/events") == 1 }
        XCTAssertTrue(model.isReconnectingList)
        server.holdsList = false
        await refresh.value
        XCTAssertFalse(model.isReconnectingList)
        XCTAssertEqual(model.listStore.conversations.map(\.title), ["X"])
    }

    /// One whose attempt fails returns with the failure shown.
    func testPullToRefreshThatFailsReportsWhy() async throws {
        server.eventsFail = true
        await model.refreshList()
        XCTAssertNotNil(model.listStore.lastError)
        XCTAssertFalse(model.isReconnectingList)
    }

    /// A close is shown at once, and the list that follows it comes by the stream;
    /// the list is not read apart from the stream.
    func testACloseIsShownAtOnceAndItsListComesByTheStream() async throws {
        model.startAggregateEventStreamForTesting()
        await eventually("listed") { self.model.listStore.conversations.map(\.title) == ["X"] }
        let row = try XCTUnwrap(model.listStore.conversations.first)
        let closed = await model.closeProductConversation(row)
        XCTAssertTrue(closed, "\(server.timeline)")
        XCTAssertEqual(model.listStore.conversations.map(\.archived), [true])
        server.closeConversation()
        server.push(sequence: 2, title: "closed")
        await eventually("the stream's list") {
            self.model.listStore.conversations.map(\.title) == ["closed"]
        }
        XCTAssertEqual(model.listStore.conversations.map(\.archived), [true])
        XCTAssertFalse(server.log.contains("GET /api/product-conversations"), "\(server.timeline)")
    }

    /// Queued messages of a conversation that is not open wait for the list again
    /// after a return, as an open one's do.
    func testAReturnHoldsDeliveryOfAConversationThatIsNotOpen() async throws {
        let outbox = Outbox(conversationId: "Y")
        _ = await outbox.enqueue(text: "queued")
        model.startAggregateEventStreamForTesting()
        await eventually("sent") { self.server.count("/chat") > 0 }
        let drain = try XCTUnwrap(model.drainSessionForTesting("Y"))
        XCTAssertTrue(drain.isDeliveryAllowedForTesting)
        model.backgrounded()
        server.holdsList = true
        model.foregrounded()
        XCTAssertFalse(drain.isDeliveryAllowedForTesting)
        server.holdsList = false
        await eventually("allowed again") { drain.isDeliveryAllowedForTesting }
    }

    /// The attempt that waited for its list is left, and the move's list lets
    /// delivery go.
    func testAMoveWhileTheListIsAwaitedStartsAnotherAttempt() async throws {
        let session = try await open()
        model.connectivity.setInterfaceForTesting("pdp_ip0")
        model.backgrounded()
        _ = await session.outbox.enqueue(text: "queued")
        server.forget()
        server.holdsList = true
        model.foregrounded()
        await eventually("waiting") { self.server.count("/events") == 1 }
        model.connectivity.setInterfaceForTesting("en0")
        await eventually("the move's attempt", within: 20) { self.server.count("/events") == 2 }
        await settle()
        XCTAssertEqual(server.count("/chat"), 0, "\(server.timeline)")
        server.holdsList = false
        await eventually("sent") { self.server.count("/chat") > 0 }
    }

    func testAReturnAndAMoveEachConnectTheListStreamAnew() async throws {
        _ = try await open()
        model.connectivity.setInterfaceForTesting("pdp_ip0")
        model.backgrounded()
        server.forget()
        server.holdsList = true
        model.foregrounded()
        await eventually("an attempt") { self.server.count("/events") == 1 }
        model.backgrounded()
        model.foregrounded()
        await eventually("another after a return") { self.server.count("/events") == 2 }
        model.connectivity.setInterfaceForTesting("en0")
        await eventually("another after a move", within: beforeIdle) { self.server.count("/events") == 3 }
    }

    /// The system can report a path without naming an interface.
    func testAnUpdateThatNamesNoInterfaceDoesNotEndAMove() async throws {
        let session = try await open()
        model.connectivity.setInterfaceForTesting("pdp_ip0")
        server.forget()
        model.connectivity.setInterfaceForTesting("en0")
        await settle(0.2)
        model.connectivity.setInterfaceForTesting(nil)
        await eventually("new stream", within: beforeIdle) { self.server.count("/stream") == 1 }
        await eventually("live (\(session.streamStateForTesting))") { session.showsLatest }
    }

    func testAnotherInterfaceReconnectsAtOnce() async throws {
        let session = try await open()
        model.foregrounded()
        model.connectivity.setInterfaceForTesting("pdp_ip0")
        await eventually("live (\(session.streamStateForTesting))") { session.showsLatest }
        await settle()
        server.forget()
        model.connectivity.setInterfaceForTesting("pdp_ip0")
        await settle()
        XCTAssertEqual(server.count("/stream"), 0)
        model.connectivity.setInterfaceForTesting("en0")
        await eventually("new stream", within: beforeIdle) { self.server.count("/stream") == 1 }
        await eventually("live (\(session.streamStateForTesting))") { session.showsLatest }
    }

    func testThePathChangingInTheBackgroundConnectsNothing() async throws {
        let session = try await open()
        model.connectivity.setInterfaceForTesting("pdp_ip0")
        await eventually("live (\(session.streamStateForTesting))") { session.showsLatest }
        model.backgrounded()
        await settle()
        server.forget()
        model.connectivity.setInterfaceForTesting("en0")
        await settle(2.5)
        XCTAssertEqual(server.log, [])
        XCTAssertEqual(session.connection, .idle)
        model.foregrounded()
        await eventually("live again (\(session.streamStateForTesting))") { session.showsLatest }
    }

    /// At the edge of a network.
    func testAnInterfaceThatComesAndGoesReconnectsNothing() async throws {
        let session = try await open()
        model.connectivity.setInterfaceForTesting("pdp_ip0")
        server.forget()
        for _ in 0..<5 {
            model.connectivity.setInterfaceForTesting("en0")
            await settle(0.1)
            model.connectivity.setInterfaceForTesting("pdp_ip0")
            await settle(0.1)
        }
        await settle(2.5)
        XCTAssertEqual(server.count("/stream"), 0)
        XCTAssertTrue(session.showsLatest)
    }

    /// Delivery waits for the list again after a move.
    func testAfterAMoveDeliveryWaitsForTheList() async throws {
        let session = try await open()
        // Saving the snapshot sends what waits, when it is done. A move has not come then.
        _ = await session.flushSnapshotPersistence()
        await eventually("drained") { !session.isDrainingForTesting }
        model.connectivity.setInterfaceForTesting("pdp_ip0")
        server.holdsList = true
        server.forget()
        // Waiting when the move comes, and added after it.
        _ = await session.outbox.enqueue(text: "waiting")
        model.connectivity.setInterfaceForTesting("en0")
        await eventually("list stream", within: beforeIdle) { self.server.count("/events") > 0 }
        _ = await session.outbox.enqueue(text: "held")
        session.drainOutbox()
        await settle(1)
        XCTAssertEqual(server.count("/chat"), 0, "\(server.timeline)")
        XCTAssertEqual(session.outbox.entries.map(\.attemptCount), [0, 0])
        server.holdsList = false
        await eventually("sent") { self.server.count("/chat") > 0 }
    }

    /// A move suspends delivery in the same callback that reports it, before any task
    /// runs: an observer added after the app model and the session finds it suspended.
    func testAMoveSuspendsDeliveryAtOnce() async throws {
        let session = try await open()
        _ = await session.flushSnapshotPersistence()
        await eventually("delivery allowed") { session.isDeliveryAllowedForTesting }
        model.connectivity.setInterfaceForTesting("pdp_ip0")
        var allowedAtTheMove: Bool?
        let token = model.connectivity.addRestoreObserver { allowedAtTheMove = session.isDeliveryAllowedForTesting }
        defer { model.connectivity.removeRestoreObserver(token) }
        model.connectivity.setInterfaceForTesting("en0")
        await eventually("moved") { allowedAtTheMove != nil }
        XCTAssertEqual(allowedAtTheMove, false)
    }

    /// The stream is accepted and never answered.
    func testReconnectNowLeavesAnUnansweredAttempt() async throws {
        let session = try await open()
        session.setFirstOpenDeadlineForTesting(3_600)
        model.backgrounded()
        server.forget()
        server.stalls = 1
        model.foregrounded()
        await eventually("attempt") { self.server.count("/stream") == 1 }
        XCTAssertEqual(session.connection, .connecting)
        session.reconnectNow()
        await eventually("live (\(session.streamStateForTesting))") { session.showsLatest }
    }

    /// A snapshot can take longer than the first attempt waits, on every return.
    func testLaterAttemptsTakeLongerAndOnlyASnapshotStartsItOver() async throws {
        let session = try await open()
        session.setFirstOpenDeadlineForTesting(0.5)
        model.backgrounded()
        server.stalls = .max

        func waitingToRetry() -> Bool {
            if case .waitingToRetry = session.connection { return true }
            return false
        }

        // An open deadline can expire before the loopback server receives the
        // request. Count the two attempts at their distinct client retry states.
        model.foregrounded()
        await eventually("first attempt timed out") { waitingToRetry() }
        XCTAssertEqual(session.grownDeadline, 1)
        let firstRetry = session.connection
        await eventually("second attempt timed out") { waitingToRetry() && session.connection != firstRetry }
        XCTAssertEqual(session.grownDeadline, 2)

        // A return restarts the short attempt, without resetting the longer deadline.
        model.backgrounded()
        model.foregrounded()
        await eventually("foreground attempt timed out") { waitingToRetry() }
        XCTAssertEqual(session.grownDeadline, 2)
        let foregroundRetry = session.connection

        session.reconnectNow()
        XCTAssertEqual(session.grownDeadline, 2)
        await eventually("manual attempt timed out") { waitingToRetry() && session.connection != foregroundRetry }
        XCTAssertEqual(session.grownDeadline, 2)
        XCTAssertFalse(session.showsLatest)
        server.stalls = 0
        await eventually("live (\(session.streamStateForTesting))") { session.showsLatest }
        XCTAssertEqual(session.grownDeadline, 1)
    }

    /// However long the last attempts were allowed, a return does not wait that long.
    func testTheFirstAttemptIsShortAlsoAfterLongOnes() async throws {
        let session = try await open()
        session.setFirstOpenDeadlineForTesting(0.5, grown: 3_600)
        model.backgrounded()
        server.stalls = 1
        model.foregrounded()
        await eventually("live (\(session.streamStateForTesting))") { session.showsLatest }
    }

    /// The first attempt is too short for it, the next is not.
    func testASlowSnapshotIsReached() async throws {
        let session = try await open()
        session.setFirstOpenDeadlineForTesting(1)
        model.backgrounded()
        server.snapshotDelay = 1.5
        model.foregrounded()
        await eventually("live (\(session.streamStateForTesting))") { session.showsLatest }
    }

    /// Left on one network, home on another: the attempt that is stuck on the first
    /// ends, and nothing it waited for is waited for again.
    func testAReturnAndAMoveEachLeaveAnAttemptThatIsStuck() async throws {
        let session = try await open()
        session.setFirstOpenDeadlineForTesting(3_600)
        model.connectivity.setInterfaceForTesting("pdp_ip0")
        model.backgrounded()
        server.stalls = 1
        server.forget()
        model.foregrounded()
        await eventually("stuck") { self.server.count("/stream") == 1 }
        model.backgrounded()
        model.foregrounded()
        await eventually("live after a return (\(session.streamStateForTesting))") { session.showsLatest }

        model.backgrounded()
        server.stalls = 1
        server.forget()
        model.foregrounded()
        await eventually("stuck") { self.server.count("/stream") == 1 }
        model.connectivity.setInterfaceForTesting("en0")
        await eventually("live after a move (\(session.streamStateForTesting))", within: beforeIdle) { session.showsLatest }
    }
}

private final class StreamServer: @unchecked Sendable {
    private let listener: NWListener
    private let queue = DispatchQueue(label: "stream-server")
    private let lock = NSLock()
    private var connections: [NWConnection] = []
    private var storedLog: [String] = []
    private var storedTimes: [TimeInterval] = []
    private let started = Date()
    private var storedHoldsList = false
    private var heldLists: [NWConnection] = []
    private var listStreams: [NWConnection] = []
    private var title = "X"
    private var closed = false
    private var storedStalls = 0
    private var storedDelay = 0.0
    private var storedInitState: String?
    private var storedEventsFail = false
    private var storedEventsCloseEmpty = false
    private var storedEventsFailStatus = "503 Service Unavailable"

    var url: String { "http://127.0.0.1:\(listener.port!.rawValue)" }
    var log: [String] { lock.withLock { storedLog } }
    /// The log with each request's time since the server started, for failure messages.
    var timeline: [String] {
        lock.withLock { zip(storedTimes, storedLog).map { String(format: "%.2f ", $0) + $1 } }
    }
    func forget() { lock.withLock { storedLog = []; storedTimes = [] } }
    func count(_ part: String) -> Int { log.filter { $0.contains(part) }.count }

    /// How many conversation streams are to be accepted and never answered.
    var stalls: Int {
        get { lock.withLock { storedStalls } }
        set { lock.withLock { storedStalls = newValue } }
    }

    var eventsFail: Bool {
        get { lock.withLock { storedEventsFail } }
        set { lock.withLock { storedEventsFail = newValue } }
    }

    var eventsFailStatus: String {
        get { lock.withLock { storedEventsFailStatus } }
        set { lock.withLock { storedEventsFailStatus = newValue } }
    }

    var eventsCloseEmpty: Bool {
        get { lock.withLock { storedEventsCloseEmpty } }
        set { lock.withLock { storedEventsCloseEmpty = newValue } }
    }

    /// The conversation's state in the snapshots sent from now on, as JSON; none is idle.
    var initState: String? {
        get { lock.withLock { storedInitState } }
        set { lock.withLock { storedInitState = newValue } }
    }

    var snapshotDelay: Double {
        get { lock.withLock { storedDelay } }
        set { lock.withLock { storedDelay = newValue } }
    }

    var holdsList: Bool {
        get { lock.withLock { storedHoldsList } }
        set {
            let held: [NWConnection] = lock.withLock {
                storedHoldsList = newValue
                defer { if !newValue { heldLists = [] } }
                return newValue ? [] : heldLists
            }
            for connection in held { openListStream(connection) }
        }
    }

    /// Renames the conversation, and sends the list again on each open list stream.
    func push(sequence: Int, title: String) {
        let (streams, closed) = lock.withLock {
            self.title = title
            return (listStreams, self.closed)
        }
        for connection in streams {
            send(connection, snapshot(sequence: sequence, title: title, closed: closed))
        }
    }

    /// Renames the conversation without sending the list.
    func rename(_ title: String) { lock.withLock { self.title = title } }

    /// Makes the conversation history in the lists sent from now on.
    func closeConversation() { lock.withLock { closed = true } }

    private init() throws { listener = try loopbackListener() }

    static func start() async throws -> StreamServer {
        let server = try StreamServer()
        server.listener.newConnectionHandler = { [weak server] in server?.serve($0) }
        await withCheckedContinuation { (ready: CheckedContinuation<Void, Never>) in
            server.listener.stateUpdateHandler = { state in
                if case .ready = state {
                    server.listener.stateUpdateHandler = nil
                    ready.resume()
                }
            }
            server.listener.start(queue: server.queue)
        }
        return server
    }

    func stop() {
        listener.cancel()
        lock.withLock { connections.forEach { $0.cancel() } }
    }

    private func serve(_ connection: NWConnection) {
        lock.withLock { connections.append(connection) }
        connection.start(queue: queue)
        receive(connection, Data())
    }

    private func receive(_ connection: NWConnection, _ received: Data) {
        connection.receive(minimumIncompleteLength: 1, maximumLength: 65_536) { [weak self] data, _, _, _ in
            guard let self, let data else { return connection.cancel() }
            let all = received + data
            guard all.range(of: Data("\r\n\r\n".utf8)) != nil else { return receive(connection, all) }
            let head = String(decoding: all, as: UTF8.self).prefix { $0 != "\r\n" && $0 != "\r" && $0 != "\n" }
            route(connection, head.split(separator: " ").prefix(2).joined(separator: " "))
        }
    }

    private func list(title: String, closed: Bool) -> String {
        let lifecycle = closed
            ? #"{"state":"history"}"#
            : #"{"state":"open","close_action":{"availability":"available"}}"#
        return #"{"product_conversations":[{"product_conversation_id":"product-X","canonical_route":"/product-conversations/product-X","canonical_root":{"transcript_row_id":"X","slug":null,"title":"\#(title)"},"latest_transcript_row_id":"X","updated_at":"2026-01-01T00:00:00Z","lifecycle":\#(lifecycle),"presentation":{"kind":"state","display_name":"X","presentation_mode":"idle"},"read_state":{"state":"read"},"cached_pr":null}],"coordinator":null}"#
    }

    private func snapshot(sequence: Int, title: String, closed: Bool) -> String {
        "event: product_conversations_snapshot\ndata: {\"sequence_id\":\(sequence),\"list\":\(list(title: title, closed: closed))}\n\n"
    }

    private func openListStream(_ connection: NWConnection) {
        let (title, closed) = lock.withLock {
            listStreams.append(connection)
            return (self.title, self.closed)
        }
        send(connection, "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n" + snapshot(sequence: 1, title: title, closed: closed))
    }

    private func route(_ connection: NWConnection, _ request: String) {
        lock.withLock {
            storedLog.append(request)
            storedTimes.append(Date().timeIntervalSince(started))
        }
        if request.hasSuffix("/api/product-conversations/events") {
            if eventsFail { return answer(connection, "{}", eventsFailStatus) }
            if eventsCloseEmpty {
                return send(connection, "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n: open\n\n") {
                    connection.cancel()
                }
            }
            let held: Bool = lock.withLock {
                if storedHoldsList { heldLists.append(connection) }
                return storedHoldsList
            }
            if !held { openListStream(connection) }
        } else if request.hasSuffix("/stream") {
            let stalls: Bool = lock.withLock {
                defer { storedStalls = max(0, storedStalls - 1) }
                return storedStalls > 0
            }
            if stalls { return }
            let state = initState.map { #","state":"# + $0 } ?? ""
            let start = #"{"type":"init","sequence_id":1,"conversation":{"id":"X"\#(state)},"messages":[],"agent_working":false,"presentation_mode":"idle","last_sequence_id":1,"pending_anchor_sequence_id":1,"pending_events":[],"pending_truncated":false}"#
            let delay = snapshotDelay
            queue.asyncAfter(deadline: .now() + delay) { self.send(connection, "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\nevent: init\ndata: \(start)\n\n") }
        } else if request.hasSuffix("/chat") {
            answer(connection, #"{"queued":true}"#)
        } else if request.hasPrefix("POST "), request.hasSuffix("/close") {
            answer(connection, #"{"success":true}"#)
        } else {
            answer(connection, "{}", "503 Service Unavailable")
        }
    }

    private func answer(_ connection: NWConnection, _ body: String, _ status: String = "200 OK") {
        send(connection, "HTTP/1.1 \(status)\r\nContent-Type: application/json\r\nContent-Length: \(body.utf8.count)\r\nConnection: close\r\n\r\n\(body)") {
            connection.cancel()
        }
    }

    private func send(_ connection: NWConnection, _ text: String, then: @escaping @Sendable () -> Void = {}) {
        connection.send(content: Data(text.utf8), completion: .contentProcessed { _ in then() })
    }
}

/// A listener on 127.0.0.1, where the test's client connects: a port free there, so
/// that a listener left from an earlier test on another address family cannot answer.
private func loopbackListener() throws -> NWListener {
    let parameters = NWParameters.tcp
    parameters.requiredLocalEndpoint = NWEndpoint.hostPort(host: "127.0.0.1", port: .any)
    return try NWListener(using: parameters)
}
