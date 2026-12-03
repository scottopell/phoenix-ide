import XCTest

@testable import PhoenixMobile

final class ConversationSessionReducerTests: XCTestCase {
    @MainActor
    private func makeSession(
        onHardDeleted: @escaping (String) -> Void = { _ in }
    ) -> ConversationSession {
        DiskStore.baseDirectory = FileManager.default.temporaryDirectory
            .appendingPathComponent("phoenix-session-tests-\(UUID().uuidString)")
        return ConversationSession(
            conversationId: "c1",
            api: PhoenixAPI(
                baseURL: URL(string: "https://phoenix.invalid")!,
                password: nil,
                allowSelfSigned: false)!,
            connectivity: ConnectivityMonitor(),
            onHardDeleted: onHardDeleted)
    }

    private func json(_ raw: String) throws -> JSONValue {
        try JSONDecoder().decode(JSONValue.self, from: Data(raw.utf8))
    }

    private func conversation(state: String = "{\"type\":\"idle\"}") throws -> Conversation {
        try JSONDecoder().decode(
            Conversation.self,
            from: Data("{\"id\":\"c1\",\"slug\":\"c1\",\"state\":\(state)}".utf8))
    }

    private func message(id: String, type: String = "agent", content: String) throws -> Message {
        try JSONDecoder().decode(
            Message.self,
            from: Data("{\"message_id\":\"\(id)\",\"sequence_id\":2,\"message_type\":\"\(type)\",\"content\":\(content)}".utf8))
    }

    @MainActor
    func testPriorSnapshotsMigrateAndReminderSnapshotFencesOlderWriters() async throws {
        let session = makeSession()
        struct LegacySnapshot: Codable {
            var conversation: Conversation?
            var messages: [Message]
            var lastSequenceId: Int64
            var syncedAt: Date?
        }
        var prior = LegacySnapshot(conversation: try conversation(),
            messages: [try message(id: "legacy", content: "[]")], lastSequenceId: 2, syncedAt: Date())
        for version in [1, 2] {
            if version == 2 {
                prior.messages[0].origin = .slackGateway(requestId: "request-1")
            }
            XCTAssertTrue(DiskStore.saveVersioned(prior, name: "conv-c1", version: version))
            XCTAssertTrue(ConversationSession.hasCachedSnapshot(conversationId: "c1"))
            let restored = ConversationSession(conversationId: "c1",
                api: PhoenixAPI(baseURL: URL(string: "https://phoenix.invalid")!, password: nil, allowSelfSigned: false)!,
                connectivity: ConnectivityMonitor())
            XCTAssertEqual(restored.messages, prior.messages)
        }
        var reminder = try message(id: "reminder", type: "user", content: "[]")
        reminder.origin = .scheduledReminder(reminderId: "reminder-1")
        session.receive(.initSnapshot(.init(conversation: try conversation(), messages: [reminder],
            agentWorking: false, presentationMode: "idle", lastSequenceId: 0,
            pendingAnchorSequenceId: 2, pendingEvents: [], pendingTruncated: false)))
        let saved = await session.flushSnapshotPersistence()
        XCTAssertTrue(saved)
        for version in [1, 2] {
            guard case .incompatible(storedVersion: 3) = DiskStore.loadVersionedResult(
                LegacySnapshot.self, name: "conv-c1", version: version) else {
                return XCTFail("Reminder snapshots must be recognized as newer by an older client")
            }
            XCTAssertFalse(DiskStore.saveVersioned(prior, name: "conv-c1", version: version))
        }
        let restored = ConversationSession(conversationId: "c1",
            api: PhoenixAPI(baseURL: URL(string: "https://phoenix.invalid")!, password: nil, allowSelfSigned: false)!,
            connectivity: ConnectivityMonitor())
        XCTAssertEqual(restored.messages, [reminder])
    }

    @MainActor
    func testMessageUpdateWaitsForMessageIdentity() throws {
        let session = makeSession()
        session.receive(.initSnapshot(.init(
            conversation: try conversation(), messages: [], agentWorking: false,
            presentationMode: "idle", lastSequenceId: 0,
            pendingAnchorSequenceId: 0, pendingEvents: [], pendingTruncated: false)))

        session.receive(.messageUpdated(
            seq: 1, messageId: "m1", content: try json("[{\"type\":\"text\",\"text\":\"patched\"}]"),
            displayData: try json("{\"status\":\"running\",\"tool_starts\":{\"a\":1}}"),
            durationMs: nil,
            transcriptGeneration: 2))
        session.receive(.messageUpdated(
            seq: 2, messageId: "m1", content: nil,
            displayData: try json("{\"status\":\"completed\",\"tool_starts\":{\"b\":2}}"),
            durationMs: 321, transcriptGeneration: 2))
        session.receive(.message(
            seq: 3,
            message: try message(
                id: "m1", content: "[{\"type\":\"text\",\"text\":\"original\"}]")))

        XCTAssertEqual(
            session.messages[0].content.arrayValue?.first?["text"]?.stringValue,
            "patched")
        XCTAssertEqual(session.conversation?.transcript_generation, 2)
        XCTAssertEqual(session.messages[0].display_data?["status"]?.stringValue, "completed")
        XCTAssertEqual(session.messages[0].display_data?["tool_starts"]?["a"]?.numberValue, 1)
        XCTAssertEqual(session.messages[0].display_data?["tool_starts"]?["b"]?.numberValue, 2)
        XCTAssertEqual(session.messages[0].display_data?["duration_ms"]?.numberValue, 321)
    }

    @MainActor
    func testInitDropsPatchesFromThePreviousStreamBeforeReplay() throws {
        let session = makeSession()
        session.receive(.initSnapshot(.init(
            conversation: try conversation(), messages: [], agentWorking: false,
            presentationMode: "idle", lastSequenceId: 0,
            pendingAnchorSequenceId: 0, pendingEvents: [], pendingTruncated: false)))
        session.receive(.messageUpdated(
            seq: 1, messageId: "m1",
            content: try json("[{\"type\":\"text\",\"text\":\"stale patch\"}]"),
            displayData: nil, durationMs: nil, transcriptGeneration: nil))

        session.receive(.initSnapshot(.init(
            conversation: try conversation(), messages: [], agentWorking: false,
            presentationMode: "idle", lastSequenceId: 2,
            pendingAnchorSequenceId: 2, pendingEvents: [], pendingTruncated: false)))
        session.receive(.message(
            seq: 3,
            message: try message(
                id: "m1", content: "[{\"type\":\"text\",\"text\":\"fresh\"}]")))

        XCTAssertEqual(
            session.messages[0].content.arrayValue?.first?["text"]?.stringValue,
            "fresh")
    }

    @MainActor
    func testAgentDoneClearsUntypedWorkingMode() throws {
        let session = makeSession()
        session.receive(.initSnapshot(.init(
            conversation: try conversation(state: "{\"type\":\"provisioning\"}"),
            messages: [], agentWorking: true, presentationMode: "working",
            lastSequenceId: 0, pendingAnchorSequenceId: 0,
            pendingEvents: [], pendingTruncated: false)))

        session.receive(.agentDone(seq: 1))

        XCTAssertEqual(session.typedState, .idle)
        XCTAssertEqual(session.presentationMode, "idle")
        XCTAssertFalse(session.agentWorking)
    }

    @MainActor
    func testHardDeleteClearsLocalTranscriptAndSignalsOwner() async throws {
        var deletedId: String?
        let session = makeSession { deletedId = $0 }
        session.receive(.initSnapshot(.init(
            conversation: try conversation(),
            messages: [try message(id: "m1", content: "[]")],
            agentWorking: false, presentationMode: "idle", lastSequenceId: 0,
            pendingAnchorSequenceId: 0, pendingEvents: [], pendingTruncated: false)))
        let initialSnapshotSaved = await session.flushSnapshotPersistence()
        XCTAssertTrue(initialSnapshotSaved)
        XCTAssertTrue(ConversationSession.hasCachedSnapshot(conversationId: "c1"))

        session.receive(.conversationHardDeleted(seq: 1, conversationId: "c1"))

        XCTAssertTrue(session.isHardDeleted)
        XCTAssertTrue(session.messages.isEmpty)
        XCTAssertNil(session.conversation)
        XCTAssertTrue(session.outbox.entries.isEmpty)
        XCTAssertEqual(deletedId, "c1")
        XCTAssertFalse(ConversationSession.hasCachedSnapshot(conversationId: "c1"))
    }

    @MainActor
    func testOfflineAvailabilityRequiresAnAuthoritativeCachedConversation() async throws {
        let session = makeSession()
        session.pauseForBackground()
        let emptySnapshotSaved = await session.flushSnapshotPersistence()
        XCTAssertTrue(emptySnapshotSaved)
        XCTAssertFalse(ConversationSession.hasCachedSnapshot(conversationId: "c1"))

        session.receive(.initSnapshot(.init(
            conversation: try conversation(), messages: [], agentWorking: false,
            presentationMode: "idle", lastSequenceId: 0,
            pendingAnchorSequenceId: 0, pendingEvents: [], pendingTruncated: false)))
        let authoritativeSnapshotSaved = await session.flushSnapshotPersistence()
        XCTAssertTrue(authoritativeSnapshotSaved)
        XCTAssertTrue(ConversationSession.hasCachedSnapshot(conversationId: "c1"))
    }

    @MainActor
    func testSnapshotRemovalFencesPendingSaves() async throws {
        let session = makeSession()
        session.receive(.initSnapshot(.init(
            conversation: try conversation(), messages: [], agentWorking: false,
            presentationMode: "idle", lastSequenceId: 0,
            pendingAnchorSequenceId: 0, pendingEvents: [], pendingTruncated: false)))
        session.stop()

        await session.clearCachedSnapshotAndWait()

        XCTAssertFalse(ConversationSession.hasCachedSnapshot(conversationId: "c1"))
    }

    @MainActor
    func testCanonicalAuthoritativeMessageReconcilesOptimisticEntry() async throws {
        let session = makeSession()
        let entry = await session.outbox.enqueue(text: "sent once")!

        session.receive(.initSnapshot(.init(
            conversation: try conversation(),
            messages: [try message(
                id: "c1:\(entry.localId)", type: "user",
                content: "{\"text\":\"sent once\"}")],
            agentWorking: true, presentationMode: "working", lastSequenceId: 2,
            pendingAnchorSequenceId: 2, pendingEvents: [], pendingTruncated: false)))
        session.receive(.stateChange(
            seq: 3, state: .string("idle"), presentationMode: "idle",
            stateUpdatedAt: nil))
        let latestSnapshotSaved = await session.flushSnapshotPersistence()

        XCTAssertTrue(latestSnapshotSaved)
        XCTAssertTrue(session.outbox.visibleEntries.isEmpty)
        XCTAssertEqual(session.outbox.entries.first?.status, .reconciled)
    }

    /// What the user opened in a reply goes with the reply, or with nothing.
    @MainActor
    func testWhatWasOpenedInAStreamingReplyMovesToItsMessageOrIsDropped() throws {
        let expansion = MarkdownExpansion.shared
        let session = makeSession()
        func key(_ id: String) -> MarkdownExpansion.Key { .init(messageID: id, number: 0) }
        func isOpen(_ id: String) -> Bool { expansion.isOpen(key(id), by: false) }
        func stream(_ request: String, _ seq: Int64) {
            session.receive(.token(seq: seq, text: "a", requestId: request))
            expansion.set(key(MarkdownExpansion.streamingID(request)), open: true)
        }
        session.receive(.stateChange(
            seq: 1, state: .string("llm_requesting"), presentationMode: "working", stateUpdatedAt: nil))
        stream("reducer-r1", 2)
        XCTAssertEqual(session.streamingRequestId, "reducer-r1")
        let json = #"{"message_id":"reducer-m1","sequence_id":3,"message_type":"agent","content":[]}"#
        session.receive(.message(
            seq: 3, message: try JSONDecoder().decode(Message.self, from: Data(json.utf8))))
        XCTAssertNil(session.streamingRequestId)
        XCTAssertTrue(isOpen("reducer-m1"))
        XCTAssertFalse(isOpen(MarkdownExpansion.streamingID("reducer-r1")))

        stream("reducer-r2", 4)
        session.receive(.token(seq: 5, text: "b", requestId: "reducer-r3"))
        XCTAssertEqual(session.streamingText, "b")
        XCTAssertFalse(isOpen(MarkdownExpansion.streamingID("reducer-r2")), "retried")

        stream("reducer-r3", 6)
        func reconnect(replaying events: [JSONValue], tip: Int64) throws {
            session.receive(.initSnapshot(.init(
                conversation: try conversation(), messages: [], agentWorking: true,
                presentationMode: "working", lastSequenceId: tip, pendingAnchorSequenceId: 3,
                pendingEvents: events, pendingTruncated: events.isEmpty)))
        }
        let replayed = try self.json(
            #"{"type":"token","sequence_id":6,"text":"a","request_id":"reducer-r3"}"#)
        try reconnect(replaying: [replayed], tip: 6)
        XCTAssertTrue(isOpen(MarkdownExpansion.streamingID("reducer-r3")), "the same reply")
        try reconnect(replaying: [], tip: 6)
        XCTAssertFalse(isOpen(MarkdownExpansion.streamingID("reducer-r3")), "lost")
        session.receive(.token(seq: 7, text: "a", requestId: "reducer-r3"))
        expansion.set(key(MarkdownExpansion.streamingID("reducer-r3")), open: true)
        session.receive(.agentDone(seq: 8))
        XCTAssertFalse(isOpen(MarkdownExpansion.streamingID("reducer-r3")))
    }

    /// REQ-IOS-028: a reply records where it started, a message that arrives while it
    /// streams is drawn below it, and once the reply ends all are in sequence order.
    @MainActor
    func testAMessageArrivingDuringAReplyIsDrawnBelowItUntilItEnds() throws {
        let session = makeSession()
        func arrive(_ id: String, _ type: String, _ seq: Int64) throws {
            let json = #"{"message_id":"\#(id)","sequence_id":\#(seq),"message_type":"\#(type)","content":{"text":"x"}}"#
            session.receive(.message(seq: seq, message: try JSONDecoder().decode(Message.self, from: Data(json.utf8))))
        }
        try arrive("before", "user", 1)
        session.receive(.stateChange(
            seq: 2, state: .string("llm_requesting"), presentationMode: "working", stateUpdatedAt: nil))
        session.receive(.token(seq: 3, text: "streaming", requestId: "reducer-below"))
        XCTAssertEqual(session.streamStartSequence, 3, "the first token's own place")
        try arrive("steer", "user", 4)
        XCTAssertFalse(session.streamingText.isEmpty, "a message that is not the reply's does not end it")
        var rows = ConversationTranscriptView.rows(
            session.messages, streaming: true, startedAfter: session.streamStartSequence)
        XCTAssertEqual(rows.above.map(\.message_id), ["before"])
        XCTAssertEqual(rows.below.map(\.message_id), ["steer"])
        try arrive("reply", "agent", 5)
        XCTAssertTrue(session.streamingText.isEmpty)
        XCTAssertNil(session.streamStartSequence)
        rows = ConversationTranscriptView.rows(
            session.messages, streaming: !session.streamingText.isEmpty, startedAfter: session.streamStartSequence)
        XCTAssertEqual(rows.above.map(\.message_id), ["before", "steer", "reply"], "in sequence order")
        XCTAssertEqual(rows.below.map(\.message_id), [])
    }

    /// Restored from disk, a transcript can already hold a message that came after the
    /// reply started: the reply's replayed first token places it, not the newest message.
    @MainActor
    func testARestoredMessageFromDuringAReplyStaysBelowIt() throws {
        let session = makeSession()
        func message(_ id: String, _ seq: Int64) throws -> Message {
            try JSONDecoder().decode(Message.self, from: Data(
                #"{"message_id":"\#(id)","sequence_id":\#(seq),"message_type":"user","content":{"text":"x"}}"#.utf8))
        }
        let token = try json(#"{"type":"token","sequence_id":4,"text":"streaming","request_id":"reducer-restored"}"#)
        session.receive(.initSnapshot(.init(
            conversation: try conversation(state: #"{"type":"llm_requesting"}"#),
            messages: [try message("before", 1), try message("steer", 5)], agentWorking: true,
            presentationMode: "working", lastSequenceId: 5, pendingAnchorSequenceId: 3,
            pendingEvents: [token], pendingTruncated: false)))
        XCTAssertEqual(session.streamingText, "streaming")
        XCTAssertEqual(session.streamStartSequence, 4)
        let rows = ConversationTranscriptView.rows(
            session.messages, streaming: true, startedAfter: session.streamStartSequence)
        XCTAssertEqual(rows.above.map(\.message_id), ["before"])
        XCTAssertEqual(rows.below.map(\.message_id), ["steer"])
    }
}
