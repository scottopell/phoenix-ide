#if DEBUG
import SwiftUI

/// The conversation screen with an agent's reply, for adding notes with real
/// gestures. The session never connects, and is shown as live.
struct FixtureNotesScreen: View {
    static let longFlag = "-fixture-notes-long"
    /// Notes already added: one mid-line, and two on one line.
    static let markedFlag = "-fixture-notes-marked"
    /// The dock already open on a short passage, or with `long` after it, a long one.
    static let dockFlag = "-fixture-notes-dock"
    /// A note on a message that is not in the transcript.
    static let missingFlag = "-fixture-notes-missing"
    /// A collapsed disclosure in the reply, with a note on the passage inside it.
    static let disclosureFlag = "-fixture-notes-disclosure"
    /// A table too long to be drawn whole in the reply, with a note on a row it leaves out.
    static let tableFlag = "-fixture-notes-table"
    /// A short table whose cells are several words, for selecting within a cell.
    static let wordsTableFlag = "-fixture-notes-table-words"

    /// A reply with a heading, a paragraph and a list, with a note from the heading to the
    /// list's second item, and one on a passage within the first note's.
    static let acrossFlag = "-fixture-notes-across"

    /// A reply of every kind of block, longer than the screen, for selecting across them.
    static let selectFlag = "-fixture-notes-select"

    static let everyBlock = """
        ## Rollout

        Ship the release on Friday at noon, as [the plan](https://example.com/plan) says.

        - Drain the old hosts first
        - Watch the error rate for an hour

        > Nobody deploys while the alarm is on.

        ```
        ./dev.py prod deploy --host east --wait-for-green --then-host west --and-notify everyone
        ```

        | Host | Region | State | Owner | Last checked |
        | --- | --- | --- | --- | --- |
        | alpha | the east region | ready after migration | the platform team | this morning |
        | beta | the west region | waiting for staging | the storage team | yesterday |


        """ + (1...12).map { "Step \($0) waits for the one before it to finish, and is reported when it does." }
        .joined(separator: "\n\n")

    @State private var model = AppModel()
    @State private var session: ConversationSession = Self.makeSession()

    var body: some View {
        ConversationView(session: session)
            .environment(model)
            .overlay(alignment: .topLeading) {
                Color.clear.frame(width: 1, height: 1)
                    .accessibilityElement()
                    .accessibilityLabel("Fixture ready: notes")
                    .accessibilityIdentifier("fixture.ready.notes")
            }
    }

    private static func makeSession() -> ConversationSession {
        // A fresh draft each launch: nothing typed before is shown.
        DiskStore.baseDirectory = FileManager.default.temporaryDirectory
            .appendingPathComponent("phoenix-notes-\(UUID().uuidString)")
        let session = ConversationSession(
            conversationId: "fixture-notes",
            api: PhoenixAPI(baseURL: URL(string: "https://phoenix.invalid")!, password: nil, allowSelfSigned: false)!,
            connectivity: ConnectivityMonitor())
        let conversation = try! JSONDecoder().decode(Conversation.self, from: Data(
            #"{"id":"fixture-notes","slug":"release-plan","state":{"type":"idle"}}"#.utf8))
        // With the flag, a reply too long to be drawn whole, read in its Show all sheet.
        let long = ProcessInfo.processInfo.arguments.contains(Self.longFlag)
            ? (0..<700).map { "Step \($0) of the rollout." }.joined(separator: " ") : nil
        var messages = try! JSONDecoder().decode([Message].self, from: Data(#"""
            [{"message_id":"fixture-notes-user","sequence_id":1,"message_type":"user","origin":{"kind":"user_api"},"content":{"text":"How should we roll out the new release?"}},
             {"message_id":"fixture-notes-agent","sequence_id":2,"message_type":"agent","content":[{"type":"text","text":"Ship the release on Friday at noon, after the migration has run on staging.\n\nKeep the old build available for a day, so that anyone who hits a problem can go back while we look into it."}]}]
            """#.utf8))
        if let long { messages[1].content = .array([.object(["type": .string("text"), "text": .string(long)])]) }
        let disclosure = ProcessInfo.processInfo.arguments.contains(Self.disclosureFlag)
        if disclosure {
            messages[1].content = .array([.object(["type": .string("text"), "text": .string(
                "Ship the release on Friday at noon, after the migration has run on staging.\n\n<details><summary>Rollback steps</summary>\n\nKeep the old build available for a day.\n\n</details>")])])
        }
        let table = ProcessInfo.processInfo.arguments.contains(Self.tableFlag)
        if table {
            let rows = (1...150).map { "| Host \($0) | ready |" }
            messages[1].content = .array([.object(["type": .string("text"), "text": .string(
                (["Ship the release on Friday at noon.", "", "| Host | State |", "|---|---|"] + rows)
                    .joined(separator: "\n"))])])
        }
        if ProcessInfo.processInfo.arguments.contains(Self.wordsTableFlag) {
            let rows = (1...3).map { "| Host \($0) in the west region | ready after the migration has run on staging |" }
            messages[1].content = .array([.object(["type": .string("text"), "text": .string(
                (["Ship the release on Friday at noon.", "", "| Host | State |", "|---|---|"] + rows)
                    .joined(separator: "\n"))])])
        }
        let across = ProcessInfo.processInfo.arguments.contains(Self.acrossFlag)
        if across {
            messages[1].content = .array([.object(["type": .string("text"), "text": .string(
                "## Rollout\n\nShip the release on Friday at noon, after the migration has run on staging.\n\n- Drain the old hosts first\n- Watch the error rate for an hour\n- Remove the old build")])])
        }
        if ProcessInfo.processInfo.arguments.contains(Self.selectFlag) {
            messages[1].content = .array([.object(["type": .string("text"), "text": .string(Self.everyBlock)])])
        }
        session.receive(.initSnapshot(.init(
            conversation: conversation, messages: messages, agentWorking: false,
            presentationMode: "idle", lastSequenceId: 2,
            pendingAnchorSequenceId: 0, pendingEvents: [], pendingTruncated: false)))
        session.showLiveWithoutServer()
        let arguments = ProcessInfo.processInfo.arguments
        if let flag = arguments.firstIndex(of: Self.dockFlag), long == nil {
            let first = "Ship the release on Friday at noon, after the migration has run on staging." as NSString
            let isLong = arguments.indices.contains(flag + 1) && arguments[flag + 1] == "long"
            let range = isLong ? NSRange(location: 0, length: first.length) : first.range(of: "the")
            session.draft.startNote(at: DraftTextAnchor(
                message_id: "fixture-notes-agent", sequence_id: 2, block_index: 0,
                utf16_start: range.location, utf16_end: NSMaxRange(range), quotation: first.substring(with: range)))
        }
        if ProcessInfo.processInfo.arguments.contains(Self.markedFlag), long == nil {
            let first = "Ship the release on Friday at noon, after the migration has run on staging." as NSString
            for (word, note) in [("release", "Which build is it?"), ("Friday", "A holiday here, and most of the team is away until Monday."), ("noon", "Which time zone?")] {
                let range = first.range(of: word)
                session.draft.startNote(at: DraftTextAnchor(
                    message_id: "fixture-notes-agent", sequence_id: 2, block_index: 0,
                    utf16_start: range.location, utf16_end: NSMaxRange(range), quotation: word))
                session.draft.editUnfinishedNote(note)
                session.draft.addUnfinishedNote()
            }
        }
        if disclosure {
            session.draft.startNote(at: DraftTextAnchor(
                message_id: "fixture-notes-agent", sequence_id: 2, block_index: 2,
                utf16_start: 9, utf16_end: 18, quotation: "old build"))
            session.draft.editUnfinishedNote("Which one is old?")
            session.draft.addUnfinishedNote()
        }
        if table, let cell = MarkdownMessage.contents(AgentMessageView.texts(messages[1].content))
            .flatMap(\.rows).lazy.compactMap({ row -> MarkdownText? in
                guard case .table(let table) = row.kind else { return nil }
                return table.rows[140][0]
            }).first, let index = cell.blockIndex
        {
            session.draft.startNote(at: DraftTextAnchor(
                message_id: "fixture-notes-agent", sequence_id: 2, block_index: Int(index),
                utf16_start: 0, utf16_end: (cell.string as NSString).length, quotation: cell.string))
            session.draft.editUnfinishedNote("Is this host in the first wave?")
            session.draft.addUnfinishedNote()
        }
        if across {
            let text = MarkdownMessageText(MarkdownMessage.contents(AgentMessageView.texts(messages[1].content)))
            for (start, end, note) in [
                (MarkdownPoint(block: 0, offset: 0), MarkdownPoint(block: 3, offset: 20), "Do these on Thursday."),
                (MarkdownPoint(block: 1, offset: 20), MarkdownPoint(block: 1, offset: 26), "A holiday here."),
            ] {
                session.draft.startNote(at: DraftTextAnchor(
                    message_id: "fixture-notes-agent", sequence_id: 2, block_index: start.block,
                    utf16_start: start.offset, end_block_index: end.block, utf16_end: end.offset,
                    quotation: text.quotation(from: start, to: end) ?? ""))
                session.draft.editUnfinishedNote(note)
                session.draft.addUnfinishedNote()
            }
        }
        if arguments.contains(Self.missingFlag) {
            session.draft.startNote(at: DraftTextAnchor(
                message_id: "fixture-notes-gone", sequence_id: 1, block_index: 0,
                utf16_start: 0, utf16_end: 9, quotation: "An answer"))
            session.draft.editUnfinishedNote("On a reply that is no longer here.")
            session.draft.addUnfinishedNote()
        }
        return session
    }
}
#endif
