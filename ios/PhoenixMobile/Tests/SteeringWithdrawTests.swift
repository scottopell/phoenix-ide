import Foundation
import XCTest

@testable import PhoenixMobile

private final class SteeringProtocol: URLProtocol {
    static var captured: [URLRequest] = []
    static var status = 200

    override class func canInit(with request: URLRequest) -> Bool {
        request.url?.host == "steering-protocol.invalid"
    }

    override class func canonicalRequest(for request: URLRequest) -> URLRequest { request }

    override func startLoading() {
        Self.captured.append(request)
        let response = HTTPURLResponse(
            url: request.url!, statusCode: Self.status,
            httpVersion: nil, headerFields: ["Content-Type": "application/json"])!
        client?.urlProtocol(self, didReceive: response, cacheStoragePolicy: .notAllowed)
        client?.urlProtocol(self, didLoad: Data(#"{"success":true}"#.utf8))
        client?.urlProtocolDidFinishLoading(self)
    }

    override func stopLoading() {}
}

/// Task 42006: a message queued for after the current turn can be withdrawn.
@MainActor
final class SteeringWithdrawTests: XCTestCase {
    override func setUp() async throws {
        SteeringProtocol.captured = []
        SteeringProtocol.status = 200
        DiskStore.baseDirectory = FileManager.default.temporaryDirectory
            .appendingPathComponent("phoenix-steering-\(UUID().uuidString)")
    }

    private func makeSession() throws -> ConversationSession {
        let configuration = URLSessionConfiguration.ephemeral
        configuration.protocolClasses = [SteeringProtocol.self]
        let api = try XCTUnwrap(PhoenixAPI(
            baseURL: URL(string: "https://steering-protocol.invalid")!, password: nil,
            allowSelfSigned: false, configuration: configuration))
        return ConversationSession(conversationId: "conversation-a", api: api, connectivity: ConnectivityMonitor())
    }

    private func queuedSteering(_ session: ConversationSession) async throws -> String {
        let queued = await session.outbox.enqueue(text: "after this turn")
        let entry = try XCTUnwrap(queued)
        session.outbox.markAccepted(entry.localId, steering: true)
        XCTAssertEqual(session.outbox.visibleEntries.first?.status, .steeringQueued)
        return entry.localId
    }

    /// Withdrawn: the server's queue entry is deleted by its message id, then the entry
    /// leaves this queue.
    func testWithdrawDeletesTheServersEntryThenTheLocalOne() async throws {
        let session = try makeSession()
        let localId = try await queuedSteering(session)
        await session.withdrawSteering(localId)
        let request = try XCTUnwrap(SteeringProtocol.captured.first)
        XCTAssertEqual(request.httpMethod, "DELETE")
        XCTAssertEqual(request.url?.path, "/api/conversations/conversation-a/steering-queue/\(localId)")
        XCTAssertTrue(session.outbox.visibleEntries.isEmpty)
    }

    /// Refused by the server: the entry stays queued, and the reason is shown.
    func testAFailedWithdrawalKeepsTheEntry() async throws {
        SteeringProtocol.status = 500
        let session = try makeSession()
        let localId = try await queuedSteering(session)
        await session.withdrawSteering(localId)
        XCTAssertEqual(session.outbox.visibleEntries.map(\.localId), [localId])
        XCTAssertNotNil(session.lastErrorToast)
        XCTAssertFalse(session.withdrawing.contains(localId))
    }

    /// Withdrawn from another client: the server's event takes the entry out here too.
    func testACancelledEventRemovesTheEntry() async throws {
        let session = try makeSession()
        let localId = try await queuedSteering(session)
        let event = try XCTUnwrap(PhoenixEvent.decode(pendingEntry: .object([
            "type": .string("steer_message_cancelled"), "sequence_id": .number(5), "message_id": .string(localId),
        ])))
        session.receive(event)
        for _ in 0..<40 where !session.outbox.visibleEntries.isEmpty {
            try? await Task.sleep(for: .milliseconds(25))
        }
        XCTAssertTrue(session.outbox.visibleEntries.isEmpty)
    }

    /// The server sends the steering queue's events as live projections, at the stream's
    /// current sequence: one at the session's own watermark is applied, and moves nothing.
    func testProjectionsAtTheWatermarkAreApplied() async throws {
        let session = try makeSession()
        let conversation = try JSONDecoder().decode(
            Conversation.self, from: Data(#"{"id":"conversation-a","slug":"a","state":{"type":"idle"}}"#.utf8))
        session.receive(.initSnapshot(.init(
            conversation: conversation, messages: [], agentWorking: false, presentationMode: "idle",
            lastSequenceId: 7, pendingAnchorSequenceId: 7, pendingEvents: [], pendingTruncated: false)))
        let queued = await session.outbox.enqueue(text: "after this turn")
        let localId = try XCTUnwrap(queued).localId
        func event(_ type: String) throws -> PhoenixEvent {
            try XCTUnwrap(PhoenixEvent.decode(pendingEntry: .object([
                "type": .string(type), "sequence_id": .number(7), "message_id": .string(localId),
            ])))
        }
        session.receive(try event("steer_message_queued"))
        XCTAssertEqual(session.outbox.visibleEntries.first?.status, .steeringQueued, "queued at the watermark")
        session.receive(try event("steer_message_cancelled"))
        for _ in 0..<40 where !session.outbox.visibleEntries.isEmpty {
            try? await Task.sleep(for: .milliseconds(25))
        }
        XCTAssertTrue(session.outbox.visibleEntries.isEmpty, "withdrawn at the watermark")
        XCTAssertEqual(session.lastSequenceIdForTesting, 7, "the cursor does not move")
    }
}
