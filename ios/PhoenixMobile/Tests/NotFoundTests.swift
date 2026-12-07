import Network
import XCTest

@testable import PhoenixMobile

/// A server that answers 404 to everything but the list (REQ-IOS-005).
@MainActor
final class NotFoundTests: XCTestCase {
    private var directory = DiskStore.baseDirectory
    private var model: AppModel!
    private var listener: NWListener!

    override func setUp() async throws {
        directory = DiskStore.baseDirectory
        DiskStore.baseDirectory = FileManager.default.temporaryDirectory
            .appendingPathComponent("phoenix-not-found-\(UUID().uuidString)")
        UserDefaults.standard.removeObject(forKey: "phoenix.coordinatorConversationId")
        UserDefaults.standard.removeObject(forKey: "phoenix.serverURL")
        let listener = try loopbackListener()
        listener.newConnectionHandler = { connection in
            connection.start(queue: .global())
            connection.receive(minimumIncompleteLength: 1, maximumLength: 65_536) { _, _, _, _ in
                let body = #"{"error":"not found"}"#
                connection.send(
                    content: Data("HTTP/1.1 404 Not Found\r\nContent-Type: application/json\r\nContent-Length: \(body.utf8.count)\r\nConnection: close\r\n\r\n\(body)".utf8),
                    completion: .contentProcessed { _ in connection.cancel() })
            }
        }
        await withCheckedContinuation { (ready: CheckedContinuation<Void, Never>) in
            listener.stateUpdateHandler = { state in
                if case .ready = state {
                    listener.stateUpdateHandler = nil
                    ready.resume()
                }
            }
            listener.start(queue: .global())
        }
        self.listener = listener
        model = AppModel()
        model.connectivity.stopObservingForTesting()
        model.installAPIForTesting(
            baseURL: try XCTUnwrap(URL(string: "http://127.0.0.1:\(listener.port!.rawValue)")))
    }

    override func tearDown() async throws {
        model?.backgrounded()
        model = nil
        listener?.cancel()
        DiskStore.baseDirectory = directory
    }

    private func eventually(_ what: String, _ condition: () -> Bool) async {
        let end = ContinuousClock.now + .seconds(60)
        while !condition(), ContinuousClock.now < end { try? await Task.sleep(for: .milliseconds(20)) }
        XCTAssertTrue(condition(), "never: \(what)")
    }

    private func initial() -> PhoenixEvent {
        PhoenixEvent.decode(frame: SSEFrame(
            event: "init",
            data: #"{"type":"init","sequence_id":1,"conversation":{"id":"X"},"messages":[{"message_id":"m","sequence_id":1,"message_type":"agent","content":[{"type":"text","text":"kept"}]}],"agent_working":false,"presentation_mode":"idle","last_sequence_id":1,"pending_anchor_sequence_id":1,"pending_events":[],"pending_truncated":false}"#))!
    }

    func testAStreamThatIsNotFoundRemovesNothing() async throws {
        let session = try XCTUnwrap(model.session(for: "X"))
        session.receive(initial())
        _ = await session.flushSnapshotPersistence()
        _ = await session.outbox.enqueue(text: "unsent")
        session.start()
        await eventually("unavailable") { session.isUnavailable }
        // Also not at the next attempts.
        try await Task.sleep(for: .seconds(2))
        XCTAssertFalse(session.isHardDeleted)
        XCTAssertEqual(session.messages.map(\.message_id), ["m"])
        XCTAssertEqual(session.outbox.visibleEntries.map(\.text), ["unsent"])
        XCTAssertTrue(DiskStore.names(withPrefix: "conv-").contains("conv-X"))
        XCTAssertTrue(DiskStore.names(withPrefix: "outbox-").contains("outbox-X"))
        session.receive(initial())
        XCTAssertFalse(session.isUnavailable)
    }

    /// What failed last is what is said.
    func testALostConnectionIsNotAnUnavailableChat() async throws {
        let session = try XCTUnwrap(model.session(for: "X"))
        session.receive(initial())
        session.start()
        await eventually("unavailable") { session.isUnavailable }
        listener.cancel()
        await eventually("a network failure") { !session.isUnavailable }
        XCTAssertEqual(session.messages.map(\.message_id), ["m"])
    }

    func testAnotherServerIsNotUnavailable() async throws {
        let session = try XCTUnwrap(model.session(for: "X"))
        session.start()
        await eventually("unavailable") { session.isUnavailable }
        session.replaceAPI(try XCTUnwrap(PhoenixAPI(
            baseURL: URL(string: "http://127.0.0.1:9")!, password: nil, allowSelfSigned: false)))
        XCTAssertFalse(session.isUnavailable)
    }

    func testAnUnsentMessageToAChatThatIsNotFoundIsKeptAsFailed() async throws {
        let session = try XCTUnwrap(model.session(for: "X"))
        session.receive(initial())
        _ = await session.outbox.enqueue(text: "unsent")
        session.drainOutbox()
        await eventually("failed") { session.outbox.visibleEntries.first?.status == .failed }
        XCTAssertEqual(session.outbox.visibleEntries.map(\.text), ["unsent"])
    }

    func testProductHistoryThatIsNotFoundRemovesNothing() async throws {
        let session = try XCTUnwrap(model.session(for: "X"))
        session.receive(initial())
        _ = await session.flushSnapshotPersistence()
        _ = await session.outbox.enqueue(text: "unsent")
        do {
            _ = try await model.loadProductHistory(productConversationId: "X")
            XCTFail("it answered")
        } catch {
            XCTAssertEqual(error as? ProductHistoryLoadError, .notFound)
        }
        XCTAssertTrue(model.session(for: "X") === session)
        XCTAssertFalse(session.isHardDeleted)
        XCTAssertEqual(session.messages.map(\.message_id), ["m"])
        XCTAssertEqual(session.outbox.visibleEntries.map(\.text), ["unsent"])
    }

    func testTheDeletionEventStillDeletes() async throws {
        let session = try XCTUnwrap(model.session(for: "X"))
        session.receive(initial())
        session.receive(.conversationHardDeleted(seq: 2, conversationId: "X"))
        XCTAssertTrue(session.isHardDeleted)
        XCTAssertEqual(session.messages, [])
    }
}

/// A listener on 127.0.0.1, where the test's client connects: a port free there, so
/// that a listener left from an earlier test on another address family cannot answer.
private func loopbackListener() throws -> NWListener {
    let parameters = NWParameters.tcp
    parameters.requiredLocalEndpoint = NWEndpoint.hostPort(host: "127.0.0.1", port: .any)
    return try NWListener(using: parameters)
}
