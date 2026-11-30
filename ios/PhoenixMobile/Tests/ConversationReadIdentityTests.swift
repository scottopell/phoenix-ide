import XCTest

@testable import PhoenixMobile

/// `PresentationConversation` strips the aggregate identity from every conversation
/// payload, so a session cannot supply the one that advancing the read cursor needs.
final class ConversationReadIdentityTests: XCTestCase {
    @MainActor
    func testAnInitEventGivesTheSessionNoProductConversationIdentity() throws {
        DiskStore.baseDirectory = FileManager.default.temporaryDirectory
            .appendingPathComponent("phoenix-read-identity-\(UUID().uuidString)")
        let session = ConversationSession(
            conversationId: "c1",
            api: try XCTUnwrap(PhoenixAPI(
                baseURL: URL(string: "https://phoenix.invalid")!,
                password: nil,
                allowSelfSigned: false)),
            connectivity: ConnectivityMonitor())
        let payload = """
        {
          "sequence_id": 0,
          "conversation": {"id": "c1", "slug": "c1", "state": {"type": "idle"}},
          "messages": [],
          "agent_working": false,
          "presentation_mode": "idle",
          "last_sequence_id": 0,
          "pending_anchor_sequence_id": 0,
          "pending_events": [],
          "pending_truncated": false,
          "transcript_generation": 1,
          "transcript_coverage": "tail"
        }
        """
        let event = try XCTUnwrap(PhoenixEvent.decode(frame: SSEFrame(event: "init", data: payload)))
        session.receive(event)

        XCTAssertEqual(session.conversation?.id, "c1")
        XCTAssertNil(session.conversation?.product_conversation_id)
    }
}
