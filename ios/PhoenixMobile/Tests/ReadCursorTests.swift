import Network
import SwiftUI
import XCTest

@testable import PhoenixMobile

/// REQ-IOS-023: viewing a conversation acknowledges it once, then observes new
/// messages. The real view runs against a local HTTP server whose init event,
/// like the real one, carries no ProductConversation identity.
@MainActor
final class ReadCursorTests: XCTestCase {
    private let coordinatorKey = "phoenix.coordinatorConversationId"
    private var server: ReadServer!
    private var model: AppModel!
    private var window: UIWindow?
    private var previousDirectory: URL!

    override func setUp() async throws {
        previousDirectory = DiskStore.baseDirectory
        DiskStore.baseDirectory = FileManager.default.temporaryDirectory
            .appendingPathComponent("phoenix-read-cursor-\(UUID().uuidString)")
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
        server.stop()
        DiskStore.baseDirectory = previousDirectory
        UserDefaults.standard.removeObject(forKey: coordinatorKey)
    }

    private func makeModel() throws {
        model = AppModel()
        model.installAPIForTesting(baseURL: try XCTUnwrap(URL(string: server.url)))
    }

    /// Shows the conversation and waits for the server's init event.
    private func open(_ row: String) async throws -> ConversationSession {
        let session = try XCTUnwrap(model.session(for: row))
        let scene = try XCTUnwrap(
            UIApplication.shared.connectedScenes.compactMap { $0 as? UIWindowScene }.first)
        let window = UIWindow(windowScene: scene)
        window.rootViewController = UIHostingController(
            rootView: NavigationStack { ConversationView(session: session) }
                .environment(model)
                .environment(\.scenePhase, .active))
        window.makeKeyAndVisible()
        self.window = window
        await eventually("the init event arrived") { session.conversation != nil }
        XCTAssertNil(session.conversation?.product_conversation_id)
        return session
    }

    private func eventually(
        _ what: String, file: StaticString = #filePath, line: UInt = #line, _ condition: () -> Bool
    ) async {
        for _ in 0..<400 where !condition() { try? await Task.sleep(for: .milliseconds(25)) }
        XCTAssertTrue(condition(), "never: \(what); requests: \(server.advances)", file: file, line: line)
    }

    private func settle() async { try? await Task.sleep(for: .milliseconds(500)) }

    private func receiveMessage(in session: ConversationSession) throws {
        session.receive(.message(seq: 100, message: try JSONDecoder().decode(
            Message.self,
            from: Data(#"{"message_id":"m100","sequence_id":100,"message_type":"agent","content":[]}"#.utf8))))
    }

    private func assertOneAcknowledgementThenObserved(
        of id: String, in session: ConversationSession, file: StaticString = #filePath, line: UInt = #line
    ) async throws {
        await eventually("acknowledged", file: file, line: line) { self.server.advances.first == "\(id) acknowledged" }
        await settle()
        let before = server.advances.count
        try receiveMessage(in: session)
        await eventually("observed", file: file, line: line) { self.server.advances.count > before }
        XCTAssertEqual(server.advances.last, "\(id) observed", file: file, line: line)
        XCTAssertEqual(
            server.advances.filter { $0 != "\(id) observed" }, ["\(id) acknowledged"], file: file, line: line)
    }

    func testOpeningAcknowledgesOnceAndALaterMessageIsObserved() async throws {
        server.products = [(id: "product-X", row: "X", root: "X")]
        try makeModel()
        await model.refreshList()
        let session = try await open("X")
        try await assertOneAcknowledgementThenObserved(of: "product-X", in: session)
        XCTAssertEqual(model.listStore.readState(forAggregateId: "product-X"), .read)
    }

    func testAConversationOpenedBeforeItsListRowIsAcknowledgedWhenTheRowArrives() async throws {
        try makeModel()
        let session = try await open("X")
        await settle()
        XCTAssertEqual(server.advances, [])
        server.products = [(id: "product-X", row: "X", root: "X")]
        await model.refreshList()
        try await assertOneAcknowledgementThenObserved(of: "product-X", in: session)
    }

    func testANewConversationFetchesTheListRatherThanUseItsRowId() async throws {
        try makeModel()
        model.listStore.upsert(try JSONDecoder().decode(Conversation.self, from: Data(#"{"id":"X"}"#.utf8)))
        server.products = [(id: "product-X", row: "X", root: "X")]
        let session = try await open("X")
        try await assertOneAcknowledgementThenObserved(of: "product-X", in: session)
    }

    func testEmberIsAcknowledgedByItsOwnEntry() async throws {
        UserDefaults.standard.set("E", forKey: coordinatorKey)
        server.coordinator = "product-ember"
        try makeModel()
        await model.refreshList()
        let session = try await open("E")
        try await assertOneAcknowledgementThenObserved(of: "product-ember", in: session)
    }

    func testEmberOpenedBeforeItsEntryIsAcknowledgedWhenTheEntryArrives() async throws {
        UserDefaults.standard.set("E", forKey: coordinatorKey)
        try makeModel()
        let session = try await open("E")
        await settle()
        XCTAssertEqual(server.advances, [])
        server.coordinator = "product-ember"
        await model.refreshList()
        try await assertOneAcknowledgementThenObserved(of: "product-ember", in: session)
    }

    func testAnEarlierRowOfAContinuedConversationAdvancesNothing() async throws {
        server.products = [(id: "product-X", row: "Y", root: "X")]
        try makeModel()
        await model.refreshList()
        let session = try await open("X")
        try receiveMessage(in: session)
        await settle()
        XCTAssertEqual(server.advances, [])
    }

    func testTriggersDuringARequestBecomeOneObservation() async {
        let cursor = ReadCursor()
        var sent: [ProductConversationReadAdvance] = []
        func trigger() async {
            await cursor.advance(identity: { "p" }, refresh: { false }) { _, advance in
                sent.append(advance)
                if sent.count == 1 {
                    await trigger()
                    await trigger()
                }
                return true
            }
        }
        await trigger()
        XCTAssertEqual(sent, [.acknowledged, .observed])
    }

    func testAFailedAcknowledgementIsTriedAgainAsOne() async {
        let cursor = ReadCursor()
        var sent: [ProductConversationReadAdvance] = []
        for _ in 0..<3 {
            await cursor.advance(identity: { "p" }, refresh: { false }) { _, advance in
                sent.append(advance)
                return sent.count > 1
            }
        }
        XCTAssertEqual(sent, [.acknowledged, .acknowledged, .observed])
    }

    func testARowTheListNeverNamesStopsFetchingIt() async {
        let cursor = ReadCursor()
        var fetches = 0
        for _ in 0..<10 {
            await cursor.advance(
                identity: { nil },
                refresh: {
                    fetches += 1
                    return true
                },
                send: { _, _ in true })
        }
        XCTAssertEqual(fetches, 3)
    }
}

/// Answers the list, the stream and the read cursor; everything else is a 503.
private final class ReadServer: @unchecked Sendable {
    private let listener: NWListener
    private let queue = DispatchQueue(label: "read-cursor-server")
    private let lock = NSLock()
    private var storedProducts: [(id: String, row: String, root: String)] = []
    private var storedCoordinator: String?
    private var storedAdvances: [String] = []
    private var open: [NWConnection] = []

    var products: [(id: String, row: String, root: String)] {
        get { lock.withLock { storedProducts } }
        set { lock.withLock { storedProducts = newValue } }
    }

    var coordinator: String? {
        get { lock.withLock { storedCoordinator } }
        set { lock.withLock { storedCoordinator = newValue } }
    }

    /// "<identity> <kind>" for every read request, in order.
    var advances: [String] { lock.withLock { storedAdvances } }

    var url: String { "http://127.0.0.1:\(listener.port!.rawValue)" }

    private init() throws { listener = try NWListener(using: .tcp, on: .any) }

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
            finish(connection, "200 OK", list())
        case ("GET", 4, "stream"):
            let event = """
            {"type":"init","sequence_id":0,"conversation":{"id":"\(path[2])","state":{"type":"idle"}},"messages":[],\
            "agent_working":false,"presentation_mode":"idle","last_sequence_id":0,"pending_anchor_sequence_id":0,\
            "pending_events":[],"pending_truncated":false,"transcript_generation":1,"transcript_coverage":"complete"}
            """
            let response = "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\n\r\nevent: init\ndata: \(event)\n\n"
            connection.send(content: Data(response.utf8), completion: .contentProcessed { _ in })
        case ("POST", 4, "read"):
            let kind = body.contains("acknowledged") ? "acknowledged" : "observed"
            lock.withLock { storedAdvances.append("\(path[2]) \(kind)") }
            finish(connection, "200 OK", #"{"state":"read"}"#)
        default:
            finish(connection, "503 Service Unavailable", "{}")
        }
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
            #"{"product_conversation_id":"\#($0)","read_state":{"state":"unread","reason":"new_activity"}}"#
        } ?? "null"
        return "{\"product_conversations\":[\(rows.joined(separator: ","))],\"coordinator\":\(entry)}"
    }
}
