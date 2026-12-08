import Network
import SwiftUI
import XCTest

@testable import PhoenixMobile

/// A notification tap over an open conversation replaces the navigation path at
/// equal depth, where SwiftUI keeps a destination's state unless the destination
/// has an identity. Runs the app's own list against a local server.
@MainActor
final class DestinationIdentityTests: XCTestCase {
    private var server: ConversationServer!
    private var model: AppModel!
    private var window: UIWindow!
    private var previousDirectory: URL!
    private let keys = ["phoenix.coordinatorConversationId", "phoenix.serverURL"]
    private var previousValues: [String: Any] = [:]

    override func setUp() async throws {
        let automation = try XCTUnwrap(Self.automation)
        previousAutomation = automation.get()
        automation.set(1)
        previousDirectory = DiskStore.baseDirectory
        DiskStore.baseDirectory = FileManager.default.temporaryDirectory
            .appendingPathComponent("phoenix-destination-identity-\(UUID().uuidString)")
        for key in keys {
            previousValues[key] = UserDefaults.standard.object(forKey: key)
            UserDefaults.standard.removeObject(forKey: key)
        }
        server = try await ConversationServer.start()
        model = AppModel()
        model.installAPIForTesting(baseURL: try XCTUnwrap(URL(string: server.url)))
        // A runner that stalls for longer than the app's own request timeout fails a
        // refresh. That is reported, not lost, and a later one must work. A refresh
        // that succeeds with the wrong rows is not tried again.
        for attempt in 1...4 {
            await model.refreshList()
            guard let error = model.listStore.lastError else { break }
            print("loading the list, attempt \(attempt): \(error)")
        }
        XCTAssertNil(model.listStore.lastError)
        XCTAssertEqual(Set(model.listStore.conversations.map(\.id)), ["A", "B", "C"])
    }

    /// SwiftUI builds no accessibility elements in a process that nothing inspects.
    private static let automation: (get: @convention(c) () -> Int32, set: @convention(c) (Int32) -> Void)? = {
        guard let library = dlopen("/usr/lib/libAccessibility.dylib", RTLD_NOW),
              let get = dlsym(library, "_AXSAutomationEnabled"),
              let set = dlsym(library, "_AXSSetAutomationEnabled")
        else { return nil }
        return (
            unsafeBitCast(get, to: (@convention(c) () -> Int32).self),
            unsafeBitCast(set, to: (@convention(c) (Int32) -> Void).self))
    }()
    private var previousAutomation: Int32 = 0

    private func element(_ identifier: String, in object: NSObject) -> NSObject? {
        if (object as? UIAccessibilityIdentification)?.accessibilityIdentifier == identifier
            || (object.value(forKey: "accessibilityIdentifier") as? String) == identifier
        {
            return object
        }
        var children = (object.accessibilityElements ?? []).compactMap { $0 as? NSObject }
        let count = object.accessibilityElementCount()
        if children.isEmpty, count != NSNotFound, count > 0 {
            children = (0..<count).compactMap { object.accessibilityElement(at: $0) as? NSObject }
        }
        children += (object as? UIView)?.subviews ?? []
        for child in children {
            if let found = element(identifier, in: child) { return found }
        }
        return nil
    }

    /// The Send button, once it is enabled: the app, not only the text field, holds a draft.
    private var enabledSend: NSObject? {
        element("conversation.send", in: window)
            .flatMap { $0.accessibilityTraits.contains(.notEnabled) ? nil : $0 }
    }

    private func pressSend() async {
        await eventually("Send accepts a press") { self.enabledSend?.accessibilityActivate() ?? false }
    }

    private func show(path: [String] = []) throws {
        let scene = try XCTUnwrap(
            UIApplication.shared.connectedScenes.compactMap { $0 as? UIWindowScene }.first)
        window = UIWindow(windowScene: scene)
        window.rootViewController = UIHostingController(
            rootView: ConversationListView(path: path).environment(model).environment(\.scenePhase, .active))
        window.makeKeyAndVisible()
    }

    override func tearDown() async throws {
        window?.isHidden = true
        window?.rootViewController = nil
        window = nil
        model?.backgrounded()
        model = nil
        server?.stop()
        // Unset when setUp failed before it changed anything.
        guard previousDirectory != nil else { return }
        DiskStore.baseDirectory = previousDirectory
        Self.automation?.set(previousAutomation)
        for key in keys { UserDefaults.standard.set(previousValues[key], forKey: key) }
    }

    private func eventually(
        _ what: String, file: StaticString = #filePath, line: UInt = #line, _ condition: () -> Bool
    ) async {
        // A bound on a hang, not on speed: hosted runners stall for many seconds.
        let start = ContinuousClock.now
        let deadline = start + .seconds(60)
        var met = condition()
        while !met, ContinuousClock.now < deadline {
            try? await Task.sleep(for: .milliseconds(25))
            met = condition()
        }
        print("waited \(ContinuousClock.now - start) for: \(what)")
        XCTAssertTrue(met, "never: \(what)", file: file, line: line)
    }

    private func settle() async { try? await Task.sleep(for: .milliseconds(800)) }

    private func tapNotification(for row: String) async {
        model.pendingOpenConversationId = row
        await eventually("the tap for \(row) was handled") { self.model.pendingOpenConversationId == nil }
    }

    private func session(_ row: String) throws -> ConversationSession {
        try XCTUnwrap(model.session(for: row))
    }

    /// The composers on screen.
    private func composers() -> [UITextView] {
        func textViews(in view: UIView) -> [UITextView] {
            (view as? UITextView).map { [$0] } ?? view.subviews.flatMap { textViews(in: $0) }
        }
        return textViews(in: window)
    }

    private func openAndType(_ draft: String, in row: String) async throws {
        try show()
        await tapNotification(for: row)
        try await awaitLive(row)
        try await type(draft, in: row)
    }

    private func awaitLive(_ row: String) async throws {
        let opened = try session(row)
        await eventually("\(row) is live") { opened.connection == .live && opened.conversation != nil }
    }

    private func type(_ draft: String, in row: String) async throws {
        await eventually("\(row)'s composer") { self.composers().count == 1 }
        let composer = try XCTUnwrap(composers().first)
        XCTAssertTrue(composer.becomeFirstResponder())
        composer.insertText(draft)
        await eventually("\(row)'s composer holds the draft") {
            self.composers().map(\.text) == [draft] && self.enabledSend != nil
        }
    }

    func testSendAfterATapDeliversOnlyWhatWasTypedInThatConversation() async throws {
        try await openAndType("for A only", in: "A")
        await tapNotification(for: "B")
        try await awaitLive("B")
        await eventually("B's composer is empty") { self.composers().map(\.text) == [""] }
        try await type("for B", in: "B")
        await pressSend()
        await eventually("something was sent") { !self.server.sent.isEmpty }
        await settle()
        XCTAssertEqual(server.sent, ["B: for B"])
    }

    /// B was opened before, so its session can accept a message.
    func testSendRightAfterATapSendsNothingTypedInTheOtherConversation() async throws {
        let seen = try session("B")
        seen.start()
        try await awaitLive("B")
        seen.closeView()
        try await openAndType("for A only", in: "A")
        await tapNotification(for: "B")
        await settle()
        // In the old code Send is enabled here, holding the other conversation's draft.
        _ = enabledSend?.accessibilityActivate()
        await settle()
        XCTAssertEqual(server.sent, [])
        // And Send can be pressed here: the line above would have sent what there was.
        try await type("for B", in: "B")
        await pressSend()
        await eventually("B's own message was sent") { !self.server.sent.isEmpty }
        XCTAssertEqual(server.sent, ["B: for B"])
    }

    /// A tap for a conversation that the path already holds returns to it.
    private func assertTapReturns(to row: String, in path: [String], draftIsOnTop: Bool) async throws {
        try show(path: path)
        try await awaitLive(path[path.count - 1])
        if draftIsOnTop { try await type("still for \(row)", in: row) }
        await tapNotification(for: row)
        await eventually("only \(row) streams") { self.server.streams == [row] }
        await settle()
        let target = try session(row)
        await eventually("\(row) streams, with its draft") {
            self.server.streams == [row] && target.connection == .live
                && self.composers().map(\.text) == [draftIsOnTop ? "still for \(row)" : ""]
        }
    }

    func testATapForTheConversationOnTopOfAnotherKeepsItsDraftAndStream() async throws {
        try await assertTapReturns(to: "B", in: ["A", "B"], draftIsOnTop: true)
    }

    func testATapForAConversationUnderAnotherReturnsToItAndStartsIt() async throws {
        try await assertTapReturns(to: "B", in: ["A", "B", "C"], draftIsOnTop: false)
    }

    func testATapForTheRootUnderAnotherReturnsToItAndStartsIt() async throws {
        try await assertTapReturns(to: "A", in: ["A", "B"], draftIsOnTop: false)
    }

    func testEmberOpenedByATapWhileItsButtonWaitsKeepsTheSameView() async throws {
        server.holdsCoordinator = true
        try show()
        await eventually("the Ember button accepts a press") {
            self.element("conversationList.ember", in: self.window)?.accessibilityActivate() ?? false
        }
        await eventually("Ember was asked for") { self.server.heldCoordinators == 1 }
        await tapNotification(for: "E")
        try await awaitLive("E")
        try await type("for Ember", in: "E")
        server.holdsCoordinator = false
        await eventually("the button's answer arrived") { self.model.coordinatorConversationId == "E" }
        XCTAssertEqual(composers().map(\.text), ["for Ember"])
        XCTAssertEqual(server.streams, ["E"])
        // Going back once reaches the list, where the button is enabled again: the
        // request is over, and there was one Ember.
        try XCTUnwrap(navigationController(of: window.rootViewController)).popViewController(animated: false)
        await eventually("one step back is the list, with its button enabled") {
            self.element("conversationList.ember", in: self.window)
                .map { !$0.accessibilityTraits.contains(.notEnabled) } ?? false
        }
        await eventually("Ember closed") { self.server.streams.isEmpty }
    }

    private func navigationController(of controller: UIViewController?) -> UINavigationController? {
        (controller as? UINavigationController)
            ?? controller?.children.lazy.compactMap { self.navigationController(of: $0) }.first
    }

    func testThePathAfterARequestThatTookAWhile() {
        for (path, expected) in [
            ([], ["E"]), (["A"], ["A", "E"]), (["E"], ["E"]), (["E", "A"], ["E", "A"]), (["A", "E"], ["A", "E"]),
        ] as [([String], [String])] {
            XCTAssertEqual(ConversationListView.path(path, pushing: "E"), expected)
        }
    }

    func testThePathAfterATap() {
        for (path, id, expected) in [
            ([], "B", ["B"]), (["A"], "B", ["B"]), (["A"], "A", ["A"]), (["A", "B"], "B", ["A", "B"]),
            (["A", "B", "C"], "B", ["A", "B"]), (["A", "B"], "A", ["A"]), (["A", "B"], "C", ["C"]),
            (["B", "C", "B"], "B", ["B", "C", "B"]),
        ] as [([String], String, [String])] {
            XCTAssertEqual(ConversationListView.path(path, opening: id), expected)
        }
    }

    func testADraftIsNotLeftInTheComposerOfTheConversationOpenedOverIt() async throws {
        try await openAndType("for A only", in: "A")
        await tapNotification(for: "B")
        await eventually("B's composer is empty") { self.composers().map(\.text) == [""] }
    }

    func testTheConversationOpenedOverAnotherStartsAndTheOtherStops() async throws {
        try show()
        await tapNotification(for: "A")
        let first = try session("A")
        await eventually("A is live") { first.connection == .live && first.conversation != nil }
        await tapNotification(for: "B")
        let second = try session("B")
        await eventually("B is live") { second.connection == .live && second.conversation != nil }
        await eventually("A's stream closed and B's is open") { self.server.streams == ["B"] }
    }

    func testANotificationForTheConversationOnScreenKeepsItsDraft() async throws {
        try await openAndType("still for A", in: "A")
        await tapNotification(for: "A")
        await settle()
        XCTAssertEqual(composers().map(\.text), ["still for A"])
    }
}

/// Lists the conversations A and B, and streams an init event for each.
private final class ConversationServer: @unchecked Sendable {
    private let listener: NWListener
    private let queue = DispatchQueue(label: "destination-identity-server")
    private let lock = NSLock()
    private var open: [NWConnection] = []
    private var storedStreams: [String] = []
    private var storedSent: [String] = []
    private var storedHoldsCoordinator = false
    private var held: [NWConnection] = []

    /// While set, requests for Ember wait for their answer.
    var holdsCoordinator: Bool {
        get { lock.withLock { storedHoldsCoordinator } }
        set {
            let waiting: [NWConnection] = lock.withLock {
                storedHoldsCoordinator = newValue
                defer { if !newValue { held = [] } }
                return newValue ? [] : held
            }
            for connection in waiting { answerCoordinator(connection) }
        }
    }

    var heldCoordinators: Int { lock.withLock { held.count } }

    /// "<conversation>: <text>" for every message sent.
    var sent: [String] { lock.withLock { storedSent } }

    /// The conversations whose stream the app holds open, oldest first.
    var streams: [String] { lock.withLock { storedStreams } }

    var url: String { "http://127.0.0.1:\(listener.port!.rawValue)" }

    private init() throws { listener = try loopbackListener() }

    static func start() async throws -> ConversationServer {
        let server = try ConversationServer()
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
            let request = parts[0].components(separatedBy: " ")
            let path = request[1].components(separatedBy: "?")[0].split(separator: "/").map(String.init)
            if request[0] == "GET", path == ["api", "product-conversations", "events"] {
                let list = "event: product_conversations_snapshot\ndata: {\"sequence_id\":1,\"list\":\(self.list)}\n\n"
                connection.send(
                    content: Data("HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\n\r\n\(list)".utf8),
                    completion: .contentProcessed { _ in })
            } else if request[0] == "GET", path.count == 4, path[3] == "stream" {
                let event = """
                {"type":"init","sequence_id":0,"conversation":{"id":"\(path[2])","state":{"type":"idle"}},"messages":[],\
                "agent_working":false,"presentation_mode":"idle","last_sequence_id":0,"pending_anchor_sequence_id":0,\
                "pending_events":[],"pending_truncated":false,"transcript_generation":1,"transcript_coverage":"complete"}
                """
                self.lock.withLock { self.storedStreams.append(path[2]) }
                self.awaitClose(connection, stream: path[2])
                let head = "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\n\r\n"
                connection.send(
                    content: Data("\(head)event: init\ndata: \(event)\n\n".utf8),
                    completion: .contentProcessed { _ in })
            } else if request[0] == "POST", path == ["api", "global", "coordinator"] {
                let holds: Bool = self.lock.withLock {
                    if self.storedHoldsCoordinator { self.held.append(connection) }
                    return self.storedHoldsCoordinator
                }
                if !holds { self.answerCoordinator(connection) }
            } else if request[0] == "POST", path.count == 4, path[3] == "chat" {
                let body = try? JSONSerialization.jsonObject(with: Data(parts[1].utf8)) as? [String: Any]
                let text = body?["text"] as? String ?? "?"
                self.lock.withLock { self.storedSent.append("\(path[2]): \(text)") }
                self.answer(connection, "200 OK", #"{"queued":true}"#)
            } else {
                self.answer(connection, "503 Service Unavailable", "{}")
            }
        }
    }

    private func answerCoordinator(_ connection: NWConnection) {
        answer(connection, "200 OK", #"{"conversation":{"id":"E","runtime_role":"coordinator"}}"#)
    }

    private func awaitClose(_ connection: NWConnection, stream: String) {
        connection.receive(minimumIncompleteLength: 1, maximumLength: 65_536) { [weak self] _, _, isComplete, error in
            guard let self else { return }
            guard isComplete || error != nil else { return self.awaitClose(connection, stream: stream) }
            self.lock.withLock {
                if let index = self.storedStreams.firstIndex(of: stream) { self.storedStreams.remove(at: index) }
            }
            connection.cancel()
        }
    }

    private func answer(_ connection: NWConnection, _ status: String, _ body: String) {
        let response = "HTTP/1.1 \(status)\r\nContent-Type: application/json\r\n"
            + "Content-Length: \(body.utf8.count)\r\nConnection: close\r\n\r\n\(body)"
        connection.send(content: Data(response.utf8), completion: .contentProcessed { _ in connection.cancel() })
    }

    private var list: String {
        let rows = ["A", "B", "C"].map { row in
            """
            {"product_conversation_id":"product-\(row)","canonical_route":"/product-conversations/product-\(row)",\
            "canonical_root":{"transcript_row_id":"\(row)","slug":null,"title":"\(row)"},\
            "lifecycle":{"state":"open","close_action":{"availability":"available"}},\
            "latest_transcript_row_id":"\(row)","updated_at":"2025-01-02T03:04:05Z",\
            "presentation":{"kind":"state","display_name":"\(row)","presentation_mode":"idle"},\
            "read_state":{"state":"read"},"cached_pr":null}
            """
        }
        return "{\"product_conversations\":[\(rows.joined(separator: ","))],\"coordinator\":null}"
    }
}

/// A listener on 127.0.0.1, where the test's client connects: a port free there, so
/// that a listener left from an earlier test on another address family cannot answer.
private func loopbackListener() throws -> NWListener {
    let parameters = NWParameters.tcp
    parameters.requiredLocalEndpoint = NWEndpoint.hostPort(host: "127.0.0.1", port: .any)
    return try NWListener(using: parameters)
}
