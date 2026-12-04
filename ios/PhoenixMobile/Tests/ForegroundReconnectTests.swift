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
        _ what: String, within seconds: Double = 60, file: StaticString = #filePath, line: UInt = #line,
        _ condition: () -> Bool
    ) async -> Double {
        let start = ContinuousClock.now
        while !condition(), ContinuousClock.now < start + .seconds(seconds) {
            try? await Task.sleep(for: .milliseconds(20))
        }
        XCTAssertTrue(condition(), "never: \(what); \(server.timeline)", file: file, line: line)
        let taken = ContinuousClock.now - start
        return Double(taken.components.seconds) + Double(taken.components.attoseconds) / 1e18
    }

    private func settle(_ seconds: Double = 0.5) async { try? await Task.sleep(for: .seconds(seconds)) }

    private func open(_ row: String = "X") async throws -> ConversationSession {
        let session = try XCTUnwrap(model.session(for: row))
        session.start()
        await eventually("live") { session.showsLatest }
        return session
    }

    /// The events stream sends its first frame after 15 s, its keep-alive.
    func testTheOpenConversationIsLiveAtOnceThoughNoEventArrives() async throws {
        let session = try await open()
        model.backgrounded()
        await settle()
        server.forget()
        // Neither the events nor the list is ever answered.
        server.holdsList = true
        model.foregrounded()
        await eventually("live again") { session.showsLatest }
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

    /// The list is read once the events stream is open, and delivery waits for it.
    func testQueuedMessagesAreSentAfterTheListThoughNoEventArrives() async throws {
        let session = try await open()
        model.backgrounded()
        _ = await session.outbox.enqueue(text: "queued")
        server.forget()
        server.holdsList = true
        model.foregrounded()
        await eventually("live") { session.showsLatest }
        await settle(1)
        XCTAssertFalse(server.log.contains { $0.contains("/chat") }, "\(server.timeline)")
        server.holdsList = false
        await eventually("sent") { self.server.log.contains { $0.contains("/chat") } }
    }

    /// The server answers the list with an error once; nothing else starts it again.
    func testAListThatFailsIsAskedForAgain() async throws {
        let session = try await open()
        model.backgrounded()
        _ = await session.outbox.enqueue(text: "queued")
        server.forget()
        server.listStatus = "404 Not Found"
        server.answersEvents = true
        model.foregrounded()
        await eventually("list", within: beforeIdle) { self.server.count("GET /api/product-conversations/events") == 1 && self.server.log.contains("GET /api/product-conversations") }
        server.listStatus = "200 OK"
        await eventually("sent") { self.server.count("/chat") > 0 }
    }

    /// The list takes longer than the events stream's first two waits.
    func testAStreamThatCannotOpenDoesNotStartTheListOver() async throws {
        let session = try await open()
        await model.refreshList()
        model.backgrounded()
        _ = await session.outbox.enqueue(text: "queued")
        server.forget()
        server.eventsFail = true
        server.holdsList = true
        model.foregrounded()
        await eventually("retries") { self.server.count("/events") >= 3 }
        XCTAssertEqual(server.count("GET /api/product-conversations") - server.count("/events"), 1, "\(server.timeline)")
        XCTAssertEqual(server.count("/chat"), 0)
        server.holdsList = false
        await eventually("sent") { self.server.count("/chat") > 0 }
        let retries = server.count("/events")
        await eventually("more retries") { self.server.count("/events") > retries }
        XCTAssertEqual(server.count("GET /api/product-conversations") - server.count("/events"), 1, "\(server.timeline)")
        // Nor does it suspend delivery again.
        server.forget()
        _ = await session.outbox.enqueue(text: "later")
        session.drainOutbox()
        await eventually("sent too") { self.server.count("/chat") > 0 }
    }

    /// What came between a list and the stream would otherwise be missed.
    func testAListAskedForBeforeTheStreamOpenedIsFollowedByAnother() async throws {
        _ = try await open()
        await model.refreshList()
        model.backgrounded()
        server.forget()
        server.eventsFail = true
        server.holdsList = true
        func lists() -> Int { server.log.filter { $0 == "GET /api/product-conversations" }.count }
        model.foregrounded()
        await eventually("a failed attempt") { self.server.count("/events") == 1 && lists() == 1 }
        server.eventsFail = false
        server.answersEvents = true
        await eventually("open") { self.server.count("/events") == 2 }
        await settle()
        XCTAssertEqual(lists(), 1, "the first is let finish")
        server.holdsList = false
        await eventually("another") { lists() == 2 }
        await settle(2)
        XCTAssertEqual(lists(), 2, "\(server.timeline)")
    }

    /// The task that waited there is cancelled, and must not end its successor's list.
    func testAMoveWhileAStreamWaitsForAnEarlierListStartsOne() async throws {
        let session = try await open()
        model.connectivity.setInterfaceForTesting("pdp_ip0")
        await model.refreshList()
        model.backgrounded()
        _ = await session.outbox.enqueue(text: "queued")
        server.forget()
        server.eventsFail = true
        server.holdsList = true
        func lists() -> Int { server.log.filter { $0 == "GET /api/product-conversations" }.count }
        model.foregrounded()
        await eventually("a failed attempt") { self.server.count("/events") == 1 && lists() == 1 }
        server.eventsFail = false
        server.answersEvents = true
        await eventually("open, and waiting") { self.server.count("/events") == 2 }
        await settle()
        // Not the requests: a list that is started over at once never sends one.
        let starts = model.aggregateReconciliationStartsForTesting
        model.connectivity.setInterfaceForTesting("en0")
        await eventually("the move's list", within: 20) { lists() == 2 }
        await settle()
        XCTAssertEqual(model.aggregateReconciliationStartsForTesting, starts + 1)
        XCTAssertEqual(lists(), 2, "\(server.timeline)")
        server.holdsList = false
        await eventually("sent, by that list") { self.server.count("/chat") > 0 }
        XCTAssertEqual(lists(), 2, "\(server.timeline)")
    }

    func testAReturnAndAMoveStartAListOver() async throws {
        _ = try await open()
        model.connectivity.setInterfaceForTesting("pdp_ip0")
        model.backgrounded()
        server.forget()
        server.holdsList = true
        func lists() -> Int { server.log.filter { $0 == "GET /api/product-conversations" }.count }
        model.foregrounded()
        await eventually("a list") { lists() == 1 }
        model.backgrounded()
        model.foregrounded()
        await eventually("another after a return") { lists() == 2 }
        model.connectivity.setInterfaceForTesting("en0")
        await eventually("another after a move", within: beforeIdle) { lists() == 3 }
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
        await eventually("live") { session.showsLatest }
    }

    func testAnotherInterfaceReconnectsAtOnce() async throws {
        let session = try await open()
        model.foregrounded()
        model.connectivity.setInterfaceForTesting("pdp_ip0")
        await eventually("live") { session.showsLatest }
        await settle()
        server.forget()
        model.connectivity.setInterfaceForTesting("pdp_ip0")
        await settle()
        XCTAssertEqual(server.count("/stream"), 0)
        model.connectivity.setInterfaceForTesting("en0")
        await eventually("new stream", within: beforeIdle) { self.server.count("/stream") == 1 }
        await eventually("live") { session.showsLatest }
    }

    func testThePathChangingInTheBackgroundConnectsNothing() async throws {
        let session = try await open()
        model.connectivity.setInterfaceForTesting("pdp_ip0")
        await eventually("live") { session.showsLatest }
        model.backgrounded()
        await settle()
        server.forget()
        model.connectivity.setInterfaceForTesting("en0")
        await settle(2.5)
        XCTAssertEqual(server.log, [])
        XCTAssertEqual(session.connection, .idle)
        model.foregrounded()
        await eventually("live again") { session.showsLatest }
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
        server.answersEvents = true
        server.holdsList = true
        server.forget()
        // Waiting when the move comes, and added after it.
        _ = await session.outbox.enqueue(text: "waiting")
        model.connectivity.setInterfaceForTesting("en0")
        await eventually("list", within: beforeIdle) { self.server.log.contains("GET /api/product-conversations") }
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
        await eventually("live") { session.showsLatest }
    }

    /// A snapshot can take longer than the first attempt waits, on every return.
    func testLaterAttemptsTakeLongerAndOnlyASnapshotStartsItOver() async throws {
        let session = try await open()
        session.setFirstOpenDeadlineForTesting(0.5)
        model.backgrounded()
        server.stalls = 4
        server.forget()
        model.foregrounded()
        await eventually("the second timed out") { session.grownDeadline == 2 }
        XCTAssertEqual(server.count("/stream"), 2)
        // Not a return, nor the short attempt it starts with.
        model.backgrounded()
        model.foregrounded()
        await eventually("the short one timed out") {
            if case .waitingToRetry = session.connection { return true } else { return false }
        }
        XCTAssertEqual(session.grownDeadline, 2)
        session.reconnectNow()
        XCTAssertEqual(session.grownDeadline, 2)
        await eventually("live") { session.showsLatest }
        XCTAssertEqual(session.grownDeadline, 1)
    }

    /// However long the last attempts were allowed, a return does not wait that long.
    func testTheFirstAttemptIsShortAlsoAfterLongOnes() async throws {
        let session = try await open()
        session.setFirstOpenDeadlineForTesting(0.5, grown: 3_600)
        model.backgrounded()
        server.stalls = 1
        model.foregrounded()
        await eventually("live") { session.showsLatest }
    }

    /// The first attempt is too short for it, the next is not.
    func testASlowSnapshotIsReached() async throws {
        let session = try await open()
        session.setFirstOpenDeadlineForTesting(1)
        model.backgrounded()
        server.snapshotDelay = 1.5
        model.foregrounded()
        await eventually("live") { session.showsLatest }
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
        await eventually("live after a return") { session.showsLatest }

        model.backgrounded()
        server.stalls = 1
        server.forget()
        model.foregrounded()
        await eventually("stuck") { self.server.count("/stream") == 1 }
        model.connectivity.setInterfaceForTesting("en0")
        await eventually("live after a move", within: beforeIdle) { session.showsLatest }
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
    private var storedStalls = 0
    private var storedDelay = 0.0
    private var storedEventsFail = false
    private var storedAnswersEvents = false
    private var storedListStatus = "200 OK"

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

    var answersEvents: Bool {
        get { lock.withLock { storedAnswersEvents } }
        set { lock.withLock { storedAnswersEvents = newValue } }
    }

    var eventsFail: Bool {
        get { lock.withLock { storedEventsFail } }
        set { lock.withLock { storedEventsFail = newValue } }
    }

    var snapshotDelay: Double {
        get { lock.withLock { storedDelay } }
        set { lock.withLock { storedDelay = newValue } }
    }

    var listStatus: String {
        get { lock.withLock { storedListStatus } }
        set { lock.withLock { storedListStatus = newValue } }
    }

    var holdsList: Bool {
        get { lock.withLock { storedHoldsList } }
        set {
            let held: [NWConnection] = lock.withLock {
                storedHoldsList = newValue
                defer { if !newValue { heldLists = [] } }
                return newValue ? [] : heldLists
            }
            for connection in held { answer(connection, list) }
        }
    }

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

    private var list: String {
        #"{"product_conversations":[{"product_conversation_id":"product-X","canonical_route":"/product-conversations/product-X","canonical_root":{"transcript_row_id":"X","slug":null,"title":"X"},"latest_transcript_row_id":"X","updated_at":"2026-01-01T00:00:00Z","lifecycle":{"state":"open","close_action":{"availability":"available"}},"presentation":{"kind":"state","display_name":"X","presentation_mode":"idle"},"read_state":{"state":"read"},"cached_pr":null}],"coordinator":null}"#
    }

    private func route(_ connection: NWConnection, _ request: String) {
        lock.withLock {
            storedLog.append(request)
            storedTimes.append(Date().timeIntervalSince(started))
        }
        if request.hasSuffix("/api/product-conversations/events") {
            if eventsFail { return answer(connection, "{}", "503 Service Unavailable") }
            // Open, and silent unless asked.
            send(connection, "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n" + (answersEvents ? "event: ping\ndata: {}\n\n" : ""))
        } else if request.hasSuffix("/stream") {
            let stalls: Bool = lock.withLock {
                defer { storedStalls = max(0, storedStalls - 1) }
                return storedStalls > 0
            }
            if stalls { return }
            let start = #"{"type":"init","sequence_id":1,"conversation":{"id":"X"},"messages":[],"agent_working":false,"presentation_mode":"idle","last_sequence_id":1,"pending_anchor_sequence_id":1,"pending_events":[],"pending_truncated":false}"#
            let delay = snapshotDelay
            queue.asyncAfter(deadline: .now() + delay) { self.send(connection, "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\nevent: init\ndata: \(start)\n\n") }
        } else if request == "GET /api/product-conversations" {
            let status: String = lock.withLock {
                if storedHoldsList { heldLists.append(connection) }
                return storedHoldsList ? "" : storedListStatus
            }
            if !status.isEmpty { answer(connection, list, status) }
        } else if request.hasSuffix("/chat") {
            answer(connection, #"{"queued":true}"#)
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
