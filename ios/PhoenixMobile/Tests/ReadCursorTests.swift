import Network
import SwiftUI
import XCTest

@testable import PhoenixMobile

/// REQ-IOS-023. The real view runs against a local HTTP server whose init event,
/// like the real one, carries no ProductConversation identity.
@MainActor
final class ReadCursorTests: XCTestCase {
    private let coordinatorKey = "phoenix.coordinatorConversationId"
    private var server: ReadServer!
    private var model: AppModel!
    private var screen: Screen!
    private var window: UIWindow?
    private var previousDirectory: URL!
    private var previousTiming: (debounce: Duration, floor: Duration)!

    override func setUp() async throws {
        previousDirectory = DiskStore.baseDirectory
        previousTiming = (ReadCursor.debounce, ReadCursor.floor)
        DiskStore.baseDirectory = FileManager.default.temporaryDirectory
            .appendingPathComponent("phoenix-read-cursor-\(UUID().uuidString)")
        ReadCursor.debounce = .milliseconds(20)
        ReadCursor.floor = .milliseconds(100)
        UserDefaults.standard.removeObject(forKey: coordinatorKey)
        UserDefaults.standard.removeObject(forKey: "phoenix.serverURL")
        server = try await ReadServer.start()
    }

    override func tearDown() async throws {
        window?.isHidden = true
        window?.rootViewController = nil
        window = nil
        model?.backgrounded()
        model = nil
        server?.stop()
        DiskStore.baseDirectory = previousDirectory
        ReadCursor.debounce = previousTiming.debounce
        ReadCursor.floor = previousTiming.floor
        UserDefaults.standard.removeObject(forKey: coordinatorKey)
    }

    private func makeModel() throws {
        model = AppModel()
        model.installAPIForTesting(baseURL: try XCTUnwrap(URL(string: server.url)))
    }

    /// Pushes the conversations in order and waits for the last one's init event.
    @discardableResult
    private func open(
        _ rows: String..., phase: ScenePhase = .active,
        until ready: @MainActor (ConversationSession) -> Bool = { $0.showsLatest }
    ) async throws -> ConversationSession {
        screen = Screen()
        screen.phase = phase
        let scene = try XCTUnwrap(
            UIApplication.shared.connectedScenes.compactMap { $0 as? UIWindowScene }.first)
        let window = UIWindow(windowScene: scene)
        window.rootViewController = UIHostingController(rootView: Host(screen: screen, model: model))
        window.makeKeyAndVisible()
        self.window = window
        for row in rows {
            screen.path.append(row)
            let session = try XCTUnwrap(model.session(for: row))
            await eventually("\(row) is ready") { ready(session) }
        }
        let session = try XCTUnwrap(model.session(for: rows[rows.count - 1]))
        XCTAssertNil(session.conversation?.product_conversation_id)
        return session
    }

    private func eventually(
        _ what: String, file: StaticString = #filePath, line: UInt = #line, _ condition: () -> Bool
    ) async {
        // A bound on a hang, not on speed: hosted runners stall for many seconds.
        let deadline = ContinuousClock.now + .seconds(60)
        while !condition(), ContinuousClock.now < deadline { try? await Task.sleep(for: .milliseconds(25)) }
        XCTAssertTrue(condition(), "never: \(what); requests: \(server.advances)", file: file, line: line)
    }

    private func settle() async { try? await Task.sleep(for: .milliseconds(600)) }

    private func receiveMessage(_ number: Int, in session: ConversationSession) throws {
        let json = #"{"message_id":"m\#(number)","sequence_id":\#(number),"message_type":"agent","content":[]}"#
        session.receive(.message(
            seq: Int64(number), message: try JSONDecoder().decode(Message.self, from: Data(json.utf8))))
    }

    /// Settled after opening: `id` acknowledged exactly once, and nothing else but observations of it.
    private func assertAcknowledgedOnce(
        _ id: String, file: StaticString = #filePath, line: UInt = #line
    ) async {
        await eventually("acknowledged", file: file, line: line) { !self.server.advances.isEmpty }
        await settle()
        XCTAssertEqual(server.advances.first, "\(id) acknowledged", file: file, line: line)
        XCTAssertEqual(Set(server.advances.dropFirst()).subtracting(["\(id) observed"]), [], file: file, line: line)
    }

    private func assertNextMessageIsObserved(
        _ id: String, in session: ConversationSession, file: StaticString = #filePath, line: UInt = #line
    ) async throws {
        server.forgetAdvances()
        try receiveMessage(100, in: session)
        await eventually("observed", file: file, line: line) { !self.server.advances.isEmpty }
        await settle()
        XCTAssertEqual(Set(server.advances), ["\(id) observed"], file: file, line: line)
    }

    // MARK: Opening

    func testOpeningAcknowledgesOnceAndALaterMessageIsObserved() async throws {
        server.products = [(id: "product-X", row: "X", root: "X")]
        try makeModel()
        await model.refreshList()
        let session = try await open("X")
        await assertAcknowledgedOnce("product-X")
        await eventually("the list shows it read") {
            self.model.listStore.readState(forAggregateId: "product-X") == .read
        }
        try await assertNextMessageIsObserved("product-X", in: session)
    }

    func testANewConversationNeedsNoEarlierListAndNeverSendsItsRowId() async throws {
        try makeModel()
        model.listStore.upsert(try JSONDecoder().decode(Conversation.self, from: Data(#"{"id":"X"}"#.utf8)))
        server.products = [(id: "product-X", row: "X", root: "X")]
        try await open("X")
        await assertAcknowledgedOnce("product-X")
    }

    func testAConversationOpenedBeforeItsListRowIsObservedWhenTheRowArrives() async throws {
        try makeModel()
        try await open("X")
        await settle()
        XCTAssertEqual(server.advances, [])
        server.products = [(id: "product-X", row: "X", root: "X")]
        await model.refreshList()
        await eventually("observed") { !self.server.advances.isEmpty }
        XCTAssertEqual(Set(server.advances), ["product-X observed"])
    }

    func testEmberIsAcknowledgedByItsOwnEntry() async throws {
        UserDefaults.standard.set("E", forKey: coordinatorKey)
        server.coordinator = (id: "product-ember", row: "E")
        try makeModel()
        let session = try await open("E")
        await assertAcknowledgedOnce("product-ember")
        try await assertNextMessageIsObserved("product-ember", in: session)
    }

    func testEmberOpenedBeforeItsEntryIsObservedOnTheNextMessage() async throws {
        UserDefaults.standard.set("E", forKey: coordinatorKey)
        try makeModel()
        let session = try await open("E")
        await settle()
        XCTAssertEqual(server.advances, [])
        server.coordinator = (id: "product-ember", row: "E")
        try await assertNextMessageIsObserved("product-ember", in: session)
    }

    // MARK: Output the user has not seen

    func testARowContinuedElsewhereStopsAdvancingBeforeTheListCatchesUp() async throws {
        server.products = [(id: "product-X", row: "X", root: "X")]
        try makeModel()
        await model.refreshList()
        let session = try await open("X")
        await assertAcknowledgedOnce("product-X")

        server.products = [(id: "product-X", row: "Y", root: "X")]
        server.forgetAdvances()
        try receiveMessage(100, in: session)
        await settle()
        screen.phase = .inactive
        await settle()
        screen.phase = .active
        await settle()
        XCTAssertEqual(server.advances, [])
        XCTAssertEqual(model.listStore.conversations.map(\.transcriptRowIdentity), ["X"])
    }

    func testARowContinuedBeforeItWasOpenedFromAStaleListAdvancesNothing() async throws {
        server.products = [(id: "product-X", row: "X", root: "X")]
        try makeModel()
        await model.refreshList()
        server.products = [(id: "product-X", row: "Y", root: "X")]
        try await open("X")
        await settle()
        XCTAssertEqual(server.advances, [])
    }

    func testARememberedEmberRowContinuedElsewhereAdvancesNothing() async throws {
        UserDefaults.standard.set("E", forKey: coordinatorKey)
        server.coordinator = (id: "product-ember", row: "E2")
        try makeModel()
        try await open("E")
        await settle()
        XCTAssertEqual(server.advances, [])
    }

    func testAStreamLostDuringTheListFetchSendsNothing() async throws {
        server.products = [(id: "product-X", row: "X", root: "X")]
        try makeModel()
        server.holdsList = true
        let session = try await open("X")
        await eventually("the list was asked for") { self.server.heldLists > 0 }
        session.pauseForBackground()
        server.holdsList = false
        await settle()
        XCTAssertEqual(server.advances, [])
    }

    func testALiveStreamWithoutItsSnapshotSendsNothing() async throws {
        server.products = [(id: "product-X", row: "X", root: "X")]
        server.holdsInit = true
        try makeModel()
        try await open("X", until: { $0.connection == .live })
        await model.refreshList()
        await settle()
        XCTAssertEqual(server.advances, [])
        server.holdsInit = false
        await assertAcknowledgedOnce("product-X")
    }

    func testAListFromTheServerConfiguredBeforeSendsNothing() async throws {
        server.products = [(id: "product-X", row: "X", root: "X")]
        try makeModel()
        server.holdsList = true
        try await open("X")
        await eventually("the list was asked for") { self.server.heldLists > 0 }
        model.installAPIForTesting(baseURL: try XCTUnwrap(URL(string: server.url)))
        server.holdsList = false
        await settle()
        XCTAssertEqual(server.advances, [])
    }

    // MARK: Not on screen

    func testDismissingDuringTheListFetchSendsNothing() async throws {
        server.products = [(id: "product-X", row: "X", root: "X")]
        try makeModel()
        server.holdsList = true
        let session = try await open("X")
        await eventually("the list was asked for") { self.server.heldLists > 0 }
        screen.path = []
        // Left once the view has closed: a pop's onDisappear comes after its transition,
        // and until then the conversation is on screen and sending is correct.
        await eventually("the view closed") { !session.showsLatest }
        await settle()
        server.holdsList = false
        await settle()
        XCTAssertEqual(server.advances, [])
    }

    func testLeavingTheForegroundDuringTheListFetchSendsNothing() async throws {
        server.products = [(id: "product-X", row: "X", root: "X")]
        try makeModel()
        server.holdsList = true
        try await open("X")
        await eventually("the list was asked for") { self.server.heldLists > 0 }
        screen.phase = .inactive
        await settle()
        server.holdsList = false
        await settle()
        XCTAssertEqual(server.advances, [])
    }

    func testAnInactiveSceneAdvancesNothingUntilItIsActive() async throws {
        server.products = [(id: "product-X", row: "X", root: "X")]
        try makeModel()
        try await open("X", phase: .inactive)
        await settle()
        XCTAssertEqual(server.advances, [])
        screen.phase = .active
        await assertAcknowledgedOnce("product-X")
    }

    func testAConversationCoveredByEmberAdvancesNothing() async throws {
        UserDefaults.standard.set("E", forKey: coordinatorKey)
        server.products = [(id: "product-X", row: "X", root: "X")]
        server.coordinator = (id: "product-ember", row: "E")
        try makeModel()
        await model.refreshList()
        try await open("X", "E")
        await eventually("Ember was acknowledged") { self.server.advances.contains("product-ember acknowledged") }
        await settle()
        server.forgetAdvances()
        try receiveMessage(100, in: try XCTUnwrap(model.session(for: "X")))
        screen.phase = .inactive
        await settle()
        screen.phase = .active
        await settle()
        XCTAssertEqual(Set(server.advances).subtracting(["product-ember observed"]), [])
    }

    // MARK: Unread marks

    func testAFailedAcknowledgementIsNeverReplayedAsOne() async throws {
        server.products = [(id: "product-X", row: "X", root: "X")]
        server.failsAdvances = true
        try makeModel()
        let session = try await open("X")
        await eventually("an attempt") { !self.server.advances.isEmpty }
        await settle()
        server.failsAdvances = false
        try await assertNextMessageIsObserved("product-X", in: session)
    }

    // MARK: Replacing the path (a notification tap)

    /// The app's own list and destinations, opened the way a notification tap does.
    private func showApp() throws {
        screen = Screen()
        let scene = try XCTUnwrap(
            UIApplication.shared.connectedScenes.compactMap { $0 as? UIWindowScene }.first)
        let window = UIWindow(windowScene: scene)
        window.rootViewController = UIHostingController(
            rootView: ConversationListView().environment(model).environment(\.scenePhase, .active))
        window.makeKeyAndVisible()
        self.window = window
    }

    private func tapNotification(for row: String) async throws {
        model.pendingOpenConversationId = row
        let session = try XCTUnwrap(model.session(for: row))
        await eventually("\(row) is shown") { session.showsLatest }
    }

    func testANotificationTapOverAnOpenConversationAcknowledgesTheNewOne() async throws {
        server.products = [(id: "product-A", row: "A", root: "A"), (id: "product-B", row: "B", root: "B")]
        try makeModel()
        await model.refreshList()
        try showApp()
        try await tapNotification(for: "A")
        await assertAcknowledgedOnce("product-A")
        server.forgetAdvances()
        try await tapNotification(for: "B")
        await assertAcknowledgedOnce("product-B")
        XCTAssertEqual(model.session(for: "A")?.showsLatest, false, "A's stream must not stay open")
    }

    func testANotificationTapForTheConversationOnScreenAcknowledgesItAgain() async throws {
        server.products = [(id: "product-A", row: "A", root: "A")]
        try makeModel()
        await model.refreshList()
        try showApp()
        try await tapNotification(for: "A")
        await assertAcknowledgedOnce("product-A")
        server.forgetAdvances()
        try await tapNotification(for: "A")
        await assertAcknowledgedOnce("product-A")
    }

    /// The list returns to a conversation under another one, then notes the tap.
    /// Going back to it without a tap is the control: that only observes.
    func testANotificationTapThatReturnsToACoveredConversationAcknowledgesIt() async throws {
        server.products = [(id: "product-A", row: "A", root: "A"), (id: "product-B", row: "B", root: "B")]
        try makeModel()
        await model.refreshList()
        // A is acknowledged before it is covered, which would cancel that.
        let covered = try await open("A")
        await assertAcknowledgedOnce("product-A")
        screen.path = ["A", "B"]
        await eventually("B was acknowledged") { self.server.advances.contains("product-B acknowledged") }
        await eventually("A is covered") { !covered.showsLatest }
        server.forgetAdvances()
        screen.path = ["A"]
        await eventually("going back was seen") { self.server.advances.contains("product-A observed") }
        await settle()
        XCTAssertFalse(server.advances.contains("product-A acknowledged"))

        screen.path = ["A", "B"]
        await eventually("A is covered again") { !covered.showsLatest }
        await eventually("B is shown again") { self.model.session(for: "B")?.showsLatest == true }
        server.forgetAdvances()
        screen.path = ConversationListView.path(screen.path, opening: "A")
        XCTAssertEqual(screen.path, ["A"])
        model.noteNotificationOpen("A")
        await eventually("the tap acknowledged A") { self.server.advances.contains("product-A acknowledged") }
        await settle()
        XCTAssertEqual(server.advances.filter { $0 == "product-A acknowledged" }.count, 1)
    }

    // MARK: The cursor alone

    func testReopeningAcknowledgesAndCancelsWhatWaited() async {
        ReadCursor.debounce = .seconds(600)
        ReadCursor.floor = .seconds(600)
        let cursor = ReadCursor()
        var sent: [ProductConversationReadAdvance] = []
        cursor.appeared()
        cursor.trigger(rowId: "X") { sent.append($0) }
        await eventually("the opening attempt") { sent.count == 1 }
        cursor.trigger(rowId: "X") { sent.append($0) }
        cursor.reopened()
        cursor.trigger(rowId: "X") { sent.append($0) }
        await eventually("the second opening") { sent.count == 2 }
        XCTAssertEqual(sent, [.acknowledged, .acknowledged])
    }

    func testTriggersDuringAnAttemptBecomeOneObservation() async {
        let cursor = ReadCursor()
        var sent: [ProductConversationReadAdvance] = []
        func trigger() {
            cursor.trigger(rowId: "X") { advance in
                sent.append(advance)
                if sent.count == 1 {
                    trigger()
                    trigger()
                }
            }
        }
        cursor.appeared()
        trigger()
        await eventually("two attempts") { sent.count == 2 }
        await settle()
        XCTAssertEqual(sent, [.acknowledged, .observed])
    }

    func testAMessageIsReadOnceItsDebounceHasPassedThoughTheFloorHasNot() async {
        ReadCursor.floor = .seconds(600)
        let cursor = ReadCursor()
        var sent: [ProductConversationReadAdvance] = []
        cursor.appeared()
        cursor.trigger(rowId: "X") { sent.append($0) }
        await eventually("the opening attempt") { sent.count == 1 }
        cursor.trigger(rowId: "X") { sent.append($0) }
        await eventually("the message was read") { sent.count == 2 }
        cursor.disappeared()
        await settle()
        XCTAssertEqual(sent, [.acknowledged, .observed])
    }

    func testLeavingBeforeTheDebounceSendsNothingAfterwards() async {
        ReadCursor.debounce = .milliseconds(400)
        ReadCursor.floor = .seconds(600)
        let cursor = ReadCursor()
        var sent: [ProductConversationReadAdvance] = []
        cursor.appeared()
        cursor.trigger(rowId: "X") { sent.append($0) }
        await eventually("the opening attempt") { sent.count == 1 }
        cursor.trigger(rowId: "X") { sent.append($0) }
        await Task.yield()
        cursor.disappeared()
        try? await Task.sleep(for: .seconds(1))
        XCTAssertEqual(sent, [.acknowledged])
    }

    func testSustainedTrafficIsReadAtTheFloorWithoutWaitingForQuiet() async {
        ReadCursor.debounce = .seconds(60)
        ReadCursor.floor = .milliseconds(200)
        let cursor = ReadCursor()
        var sent = 0
        cursor.appeared()
        cursor.trigger(rowId: "X") { _ in sent += 1 }
        await eventually("the opening attempt") { sent == 1 }
        cursor.trigger(rowId: "X") { _ in sent += 1 }
        await eventually("an attempt at the floor") { sent == 2 }
        cursor.disappeared()
    }

    func testABurstIsOneAttempt() async {
        ReadCursor.debounce = .seconds(60)
        ReadCursor.floor = .seconds(60)
        let cursor = ReadCursor()
        var sent = 0
        cursor.appeared()
        cursor.trigger(rowId: "X") { _ in sent += 1 }
        await eventually("the opening attempt") { sent == 1 }
        for _ in 0..<5 {
            cursor.trigger(rowId: "X") { _ in sent += 1 }
            try? await Task.sleep(for: .milliseconds(20))
        }
        XCTAssertEqual(sent, 1)
        cursor.disappeared()
    }

    func testAnAttemptCancelledBeforeItRanLeavesTheOpeningUnspent() async {
        let cursor = ReadCursor()
        var sent: [ProductConversationReadAdvance] = []
        cursor.appeared()
        cursor.trigger(rowId: "X") { sent.append($0) }
        cursor.stop()
        await settle()
        XCTAssertEqual(sent, [])
        cursor.trigger(rowId: "X") { sent.append($0) }
        await eventually("the opening attempt") { !sent.isEmpty }
        XCTAssertEqual(sent, [.acknowledged])
    }

    func testAnotherRowIsAnOpeningOfItsOwnAndCancelsWhatWaited() async {
        ReadCursor.debounce = .milliseconds(200)
        ReadCursor.floor = .seconds(60)
        let cursor = ReadCursor()
        var sent: [String] = []
        func trigger(_ row: String) {
            cursor.trigger(rowId: row) { sent.append("\(row) \($0.rawValue)") }
        }
        cursor.appeared()
        trigger("X")
        await eventually("X opened") { sent.count == 1 }
        trigger("X")
        trigger("Y")
        await eventually("Y opened") { sent.count == 2 }
        await settle()
        XCTAssertEqual(sent, ["X acknowledged", "Y acknowledged"])
    }

    func testATriggerOffScreenDoesNothing() async {
        let cursor = ReadCursor()
        var attempts = 0
        cursor.trigger(rowId: "X") { _ in attempts += 1 }
        cursor.appeared()
        cursor.disappeared()
        cursor.trigger(rowId: "X") { _ in attempts += 1 }
        await settle()
        XCTAssertEqual(attempts, 0)
    }
}

@MainActor
@Observable
private final class Screen {
    var path: [String] = []
    var phase: ScenePhase = .active
}

private struct Host: View {
    @Bindable var screen: Screen
    let model: AppModel

    var body: some View {
        NavigationStack(path: $screen.path) {
            Text("list").navigationDestination(for: String.self) { row in
                if let session = model.session(for: row) { ConversationView(session: session).id(row) }
            }
        }
        .environment(model)
        .environment(\.scenePhase, screen.phase)
    }
}

/// Answers the list, the stream and the read cursor; everything else is a 503.
private final class ReadServer: @unchecked Sendable {
    private let listener: NWListener
    private let queue = DispatchQueue(label: "read-cursor-server")
    private let lock = NSLock()
    private var storedProducts: [(id: String, row: String, root: String)] = []
    private var storedCoordinator: (id: String, row: String)?
    private var storedHoldsList = false
    private var storedHoldsInit = false
    private var heldStreams: [(NWConnection, String)] = []
    private var storedFailsAdvances = false
    private var held: [NWConnection] = []
    private var storedAdvances: [String] = []
    private var open: [NWConnection] = []

    var products: [(id: String, row: String, root: String)] {
        get { lock.withLock { storedProducts } }
        set { lock.withLock { storedProducts = newValue } }
    }

    /// While set, streams open without sending their init event.
    var holdsInit: Bool {
        get { lock.withLock { storedHoldsInit } }
        set {
            let waiting: [(NWConnection, String)] = lock.withLock {
                storedHoldsInit = newValue
                defer { if !newValue { heldStreams = [] } }
                return newValue ? [] : heldStreams
            }
            for (connection, row) in waiting { sendInit(connection, row) }
        }
    }

    /// While set, list requests wait for their answer.
    var holdsList: Bool {
        get { lock.withLock { storedHoldsList } }
        set {
            let waiting: [NWConnection] = lock.withLock {
                storedHoldsList = newValue
                defer { if !newValue { held = [] } }
                return newValue ? [] : held
            }
            for connection in waiting { finish(connection, "200 OK", list()) }
        }
    }

    var heldLists: Int { lock.withLock { held.count } }

    var failsAdvances: Bool {
        get { lock.withLock { storedFailsAdvances } }
        set { lock.withLock { storedFailsAdvances = newValue } }
    }

    func forgetAdvances() { lock.withLock { storedAdvances = [] } }

    var coordinator: (id: String, row: String)? {
        get { lock.withLock { storedCoordinator } }
        set { lock.withLock { storedCoordinator = newValue } }
    }

    /// "<identity> <kind>" for every read request, in order, including failed ones.
    var advances: [String] { lock.withLock { storedAdvances } }

    var url: String { "http://127.0.0.1:\(listener.port!.rawValue)" }

    private init() throws { listener = try loopbackListener() }

    static func start() async throws -> ReadServer {
        let server = try ReadServer()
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
        lock.withLock { open.forEach { $0.cancel() } }
    }

    private func serve(_ connection: NWConnection) {
        lock.withLock { open.append(connection) }
        connection.start(queue: queue)
        receive(connection, Data())
    }

    private func receive(_ connection: NWConnection, _ received: Data) {
        connection.receive(minimumIncompleteLength: 1, maximumLength: 65_536) { [weak self] data, _, _, _ in
            guard let self, let data else { return connection.cancel() }
            let all = received + data
            let parts = String(decoding: all, as: UTF8.self).components(separatedBy: "\r\n\r\n")
            let length = parts[0].components(separatedBy: "\r\n")
                .first { $0.lowercased().hasPrefix("content-length:") }
                .flatMap { Int($0.dropFirst("content-length:".count).trimmingCharacters(in: .whitespaces)) } ?? 0
            guard parts.count > 1, parts[1].utf8.count >= length else { return self.receive(connection, all) }
            self.answer(connection, head: parts[0], body: parts[1])
        }
    }

    private func answer(_ connection: NWConnection, head: String, body: String) {
        let request = head.components(separatedBy: " ")
        let path = request[1].components(separatedBy: "?")[0].split(separator: "/").map(String.init)
        switch (request[0], path.count, path.last) {
        case ("GET", 2, "product-conversations"):
            let holds: Bool = lock.withLock {
                if storedHoldsList { held.append(connection) }
                return storedHoldsList
            }
            if !holds { finish(connection, "200 OK", list()) }
        case ("GET", 3, "events"):
            let list = "event: product_conversations_snapshot\ndata: {\"sequence_id\":1,\"list\":\(list())}\n\n"
            connection.send(
                content: Data("HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\n\r\n\(list)".utf8),
                completion: .contentProcessed { _ in })
        case ("GET", 3, "coordinator"):
            guard let coordinator else { return finish(connection, "404 Not Found", "{}") }
            finish(connection, "200 OK", #"{"conversation":{"id":"\#(coordinator.row)"}}"#)
        case ("GET", 4, "stream"):
            // The comment gets the headers' bytes to the client at once.
            let opening = "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\n\r\n: open\n\n"
            connection.send(content: Data(opening.utf8), completion: .contentProcessed { _ in })
            let holds: Bool = lock.withLock {
                if storedHoldsInit { heldStreams.append((connection, path[2])) }
                return storedHoldsInit
            }
            if !holds { sendInit(connection, path[2]) }
        case ("POST", 4, "read"):
            let kind = body.contains("acknowledged") ? "acknowledged" : "observed"
            lock.withLock { storedAdvances.append("\(path[2]) \(kind)") }
            let fails = failsAdvances
            finish(connection, fails ? "503 Service Unavailable" : "200 OK", fails ? "{}" : #"{"state":"read"}"#)
        default:
            finish(connection, "503 Service Unavailable", "{}")
        }
    }

    private func sendInit(_ connection: NWConnection, _ row: String) {
        let event = """
        {"type":"init","sequence_id":0,"conversation":{"id":"\(row)","state":{"type":"idle"}},"messages":[],\
        "agent_working":false,"presentation_mode":"idle","last_sequence_id":0,"pending_anchor_sequence_id":0,\
        "pending_events":[],"pending_truncated":false,"transcript_generation":1,"transcript_coverage":"complete"}
        """
        connection.send(
            content: Data("event: init\ndata: \(event)\n\n".utf8), completion: .contentProcessed { _ in })
    }

    private func finish(_ connection: NWConnection, _ status: String, _ body: String) {
        let response = "HTTP/1.1 \(status)\r\nContent-Type: application/json\r\n"
            + "Content-Length: \(body.utf8.count)\r\nConnection: close\r\n\r\n\(body)"
        connection.send(content: Data(response.utf8), completion: .contentProcessed { _ in connection.cancel() })
    }

    private func list() -> String {
        let rows = products.map { product in
            """
            {"product_conversation_id":"\(product.id)","canonical_route":"/product-conversations/\(product.id)",\
            "canonical_root":{"transcript_row_id":"\(product.root)","slug":null,"title":"T"},\
            "lifecycle":{"state":"open","close_action":{"availability":"available"}},\
            "latest_transcript_row_id":"\(product.row)","updated_at":"2025-01-02T03:04:05Z",\
            "presentation":{"kind":"state","display_name":"T","presentation_mode":"idle"},\
            "read_state":{"state":"unread","reason":"new_activity"},"cached_pr":null}
            """
        }
        let entry = coordinator.map {
            #"{"product_conversation_id":"\#($0.id)","read_state":{"state":"unread","reason":"new_activity"}}"#
        } ?? "null"
        return "{\"product_conversations\":[\(rows.joined(separator: ","))],\"coordinator\":\(entry)}"
    }
}

/// A listener on 127.0.0.1, where the test's client connects: a port free there, so
/// that a listener left from an earlier test on another address family cannot answer.
private func loopbackListener() throws -> NWListener {
    let parameters = NWParameters.tcp
    parameters.requiredLocalEndpoint = NWEndpoint.hostPort(host: "127.0.0.1", port: .any)
    return try NWListener(using: parameters)
}
