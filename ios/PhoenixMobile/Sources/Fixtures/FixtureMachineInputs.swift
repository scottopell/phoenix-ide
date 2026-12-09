#if DEBUG
import SwiftUI

/// Machine-made inputs as a busy conversation has them: sub-agent results, an Ember
/// tracking observation and an automatic message among the reader's own prompts, a
/// continuation boundary, and an event and a reminder, which keep their own form.
extension FixtureScenario {
    static var machineInputsScenario: FixtureScenario {
        FixtureScenario(
            id: .machineInputs,
            title: "Machine inputs",
            summary: "System-generated inputs and a continuation boundary, collapsed to one line each.",
            screen: .init(
                title: "Machine inputs",
                isOnline: true,
                cacheNote: nil,
                connectionNote: nil,
                storageWarning: nil,
                messages: machineInputMessages,
                toolIndex: ["tool-mi-spawn": ToolUseRef(name: "spawn_agents", input: machineInputSpawnInput)],
                streamingText: "",
                statePayload: .object(["type": .string("idle")]),
                presentationMode: "idle",
                requiresAction: false,
                bannerStyle: .info,
                bannerTitle: "Machine inputs fixture",
                bannerDetail: "System inputs and a context boundary, each one line until opened.",
                accessibilityID: "fixture.footer.machineInputs"))
    }

    private static let machineInputSpawnInput: JSONValue = .object(["tasks": .array([
        .object(["task": .string("Read the sync code and list what it caches"), "mode": .string("explore")]),
        .object(["task": .string("Find where drafts are dropped"), "mode": .string("explore")]),
        .object(["task": .string("Check the tests that cover drafts"), "mode": .string("explore")]),
    ])])

    static let machineInputEmberText: String = {
        let observation = #"{"captured_registry":{"registry_revision":41,"active_count":39,"review_required_count":2,"items":[{"id":"t-1","kind":"requested_work","title":"Nightly sync drops drafts","title_truncated":false,"disposition":"tracking","revision":3,"review_required":true,"latest_evidence_ordinal":7}],"has_more":true,"next_cursor":"c-1","omitted_count":38},"requested_item_due_for_review":{"id":"t-1","kind":"requested_work","title":"Nightly sync drops drafts","title_truncated":false,"disposition":"tracking","revision":3,"review_required":true,"latest_evidence_ordinal":7},"captured_at_us":1796800000000000,"admitted_input_sequence_id":1}"#
        return EmberTracking.prefix + observation
    }()

    /// As the server persists a spawn's results for the parent: long, as they are in practice.
    static let machineInputSubAgentText = """
        Sub-agent results (3 completed):

        Task: "Read the sync code and list what it caches"
        Child: run-0
        Run: run-0
        Completed: The sync layer caches four things on disk:
        - conversation rows, refreshed from GET /api/product-conversations on launch and on return;
        - message pages per transcript row, newest page first, 51 messages a page;
        - composer drafts per transcript row, written on every keystroke and read back at launch;
        - the outbox, one record per queued send, removed when the server echoes it.
        Drafts and the outbox are the only state the server cannot rebuild.
        The nightly sync (NightlySync.run) refreshes rows and pages, then calls
        DraftStore.replaceAll(with:) with the server's copy of every draft.

        Task: "Find where drafts are dropped"
        Child: run-1
        Run: run-1
        Completed: DraftStore.replaceAll(with:) deletes every local draft before writing the
        server's copies. It compares only the server's updated_at with the last sync time,
        not with the local draft's own edit time, so a draft edited offline after the last
        sync is replaced whenever the server's copy is newer than that sync, which is always
        true after another device saved anything. Reproduced in DraftStoreTests with a draft
        edited offline at 10:02 and a server copy saved at 10:01: the local edit is lost.
        Lines: DraftStore.swift 88-121, NightlySync.swift 40-57.

        Task: "Check the tests that cover drafts"
        Child: run-2
        Run: run-2
        Completed: DraftStoreTests covers save, load and delete, and replaceAll with an empty
        local store. Nothing covers replaceAll when a local draft is newer than the server's,
        and NightlySyncTests stubs DraftStore entirely. Suggested tests:
        1. a local draft newer than the server's survives a sync;
        2. a server draft newer than the local one replaces it;
        3. a draft deleted locally and edited on the server comes back once;
        4. two devices editing the same draft keep the later edit.
        All four fail on main for the first and fourth case.
        """

    static var machineInputMessages: [Message] {
        func message(_ n: Int, _ type: String, _ content: JSONValue, origin: InputOrigin? = nil, display: JSONValue? = nil) -> Message {
            Message(
                message_id: "m-mi-\(n)", conversation_id: "fixture-conv", sequence_id: Int64(n), message_type: type,
                content: content, display_data: display, created_at: "2025-01-02T03:04:\(10 + n)Z", origin: origin)
        }
        func text(_ value: String, meta: Bool = false) -> JSONValue {
            meta ? .object(["text": .string(value), "is_meta": .bool(true)]) : .object(["text": .string(value)])
        }
        return [
            message(1, "user", text("Find out why the nightly sync drops drafts, and check what Ember is tracking."), origin: .userApi),
            message(2, "agent", .array([
                .object(["type": .string("text"), "text": .string("I'll send three sub-agents to read the sync code and its tests.")]),
                .object(["type": .string("tool_use"), "id": .string("tool-mi-spawn"), "name": .string("spawn_agents"), "input": machineInputSpawnInput]),
            ])),
            message(3, "tool", .object(["tool_use_id": .string("tool-mi-spawn"), "content": .string("Spawning 3 sub-agent(s): run-0, run-1, run-2")])),
            message(4, "user", text(machineInputSubAgentText), origin: .systemGenerated),
            message(5, "user", text(machineInputEmberText, meta: true), origin: .systemGenerated),
            message(6, "agent", .array([.object(["type": .string("text"), "text": .string(
                "The sync replaces local drafts with the server's copy when the server's is newer. Ember tracks this as \"Nightly sync drops drafts\", flagged for review.")])])),
            message(7, "continuation", .object(["summary": .string(
                "Handoff: the nightly sync replaces the draft table with the server's copy when the server's is newer, without merging local edits. Next: merge per draft by its edit time, and add a test that edits a draft offline across a sync.")])),
            message(8, "user", text("A pull request was opened for the sync fix."), origin: .subscriptionEvent(eventId: "ev-1")),
            message(9, "user", text("Check whether the sync fix passed CI."), origin: .scheduledReminder(reminderId: "r-1")),
            message(10, "user", text("Continue: the previous turn reached its turn limit before replying."), origin: .systemGenerated),
            message(11, "agent", .array([.object(["type": .string("text"), "text": .string("CI passed on the sync fix; it is ready for review.")])])),
        ]
    }
}
#endif
