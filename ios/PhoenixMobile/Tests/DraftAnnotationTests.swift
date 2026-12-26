import XCTest

@testable import PhoenixMobile

/// REQ-IOS-025 and ios_draft.allium "editing": notes in the draft.
@MainActor
final class DraftAnnotationTests: XCTestCase {
    private var previousDirectory: URL!

    override func setUp() async throws {
        previousDirectory = DiskStore.baseDirectory
        DiskStore.baseDirectory = FileManager.default.temporaryDirectory
            .appendingPathComponent("phoenix-annotation-\(UUID().uuidString)")
        ComposerDraft.forgetStandInsForTesting()
    }

    override func tearDown() async throws {
        try? FileManager.default.removeItem(at: DiskStore.baseDirectory)
        DiskStore.baseDirectory = previousDirectory
    }

    private func anchor(_ quotation: String, block: Int = 0) -> DraftTextAnchor {
        DraftTextAnchor(message_id: "m-1", sequence_id: 4, block_index: block, utf16_start: 0,
                        utf16_end: quotation.utf16.count, quotation: quotation)
    }

    private func note(_ draft: ComposerDraft, _ quotation: String, _ text: String) -> Int? {
        draft.startNote(at: anchor(quotation))
        draft.editUnfinishedNote(text)
        return draft.addUnfinishedNote()
    }

    private func passage(_ quotation: String, from start: Int, block: Int = 0) -> DraftTextAnchor {
        DraftTextAnchor(message_id: "m-1", sequence_id: 4, block_index: block, utf16_start: start,
                        utf16_end: start + quotation.utf16.count, quotation: quotation)
    }

    /// REQ-IOS-025: a selection opens the dock on its passage, and dragging the handles
    /// moves that one note rather than opening another.
    func testASelectionOpensTheDockAndTheHandlesMoveIt() {
        let draft = ComposerDraft(rowId: "row")
        XCTAssertTrue(draft.followSelection(at: passage("Hello", from: 0)))
        XCTAssertEqual(draft.unfinishedNote?.anchor.quotation, "Hello")
        XCTAssertTrue(draft.noteFollowsSelection)
        XCTAssertTrue(draft.followSelection(at: passage("Hello world", from: 0)))
        XCTAssertEqual(draft.unfinishedNote?.anchor.quotation, "Hello world")
        XCTAssertEqual(draft.unfinishedNote?.note, "")
        XCTAssertTrue(draft.annotations.isEmpty)
    }

    /// A blank note that follows a selection closes when the selection goes away.
    func testClearingTheSelectionClosesABlankNote() {
        let draft = ComposerDraft(rowId: "row")
        draft.followSelection(at: passage("Hello", from: 0))
        draft.selectionCleared(messageID: "m-1", blockIndex: 0)
        XCTAssertNil(draft.unfinishedNote)
    }

    /// Once the reader writes, the note and its text stay when the selection goes away,
    /// and another selection does not replace it.
    func testANoteWithTextStaysWhenTheSelectionGoes() {
        let draft = ComposerDraft(rowId: "row")
        draft.followSelection(at: passage("Hello", from: 0))
        draft.editUnfinishedNote("why this?")
        draft.selectionCleared(messageID: "m-1", blockIndex: 0)
        XCTAssertEqual(draft.unfinishedNote?.note, "why this?")
        XCTAssertFalse(draft.followSelection(at: passage("world", from: 6)))
        XCTAssertEqual(draft.unfinishedNote?.anchor.quotation, "Hello")
    }

    /// A tap on the note field keeps a blank note, as Add note does.
    func testABlankNoteKeptByItsFieldOrByAddNoteStays() {
        let draft = ComposerDraft(rowId: "row")
        draft.followSelection(at: passage("Hello", from: 0))
        draft.keepNote()
        draft.selectionCleared(messageID: "m-1", blockIndex: 0)
        XCTAssertNotNil(draft.unfinishedNote, "kept by a tap on its field")
        draft.discardUnfinishedNote()
        draft.startNote(at: passage("Hello", from: 0))
        draft.selectionCleared(messageID: "m-1", blockIndex: 0)
        XCTAssertNotNil(draft.unfinishedNote, "kept by Add note")
    }

    /// A touch on the dock keeps the note before the selection is cleared, so a note field
    /// whose focus is reported late still finds its note.
    func testATouchOnTheDockKeepsTheNoteWhenFocusArrivesLate() {
        let draft = ComposerDraft(rowId: "row")
        draft.followSelection(at: passage("Hello", from: 0))
        draft.keepNote()  // touch-down on the dock
        draft.selectionCleared(messageID: "m-1", blockIndex: 0)  // the text view resigns
        XCTAssertNotNil(draft.unfinishedNote, "still open for the field")
        draft.keepNote()  // the field's focus, reported late
        draft.editUnfinishedNote("why")
        XCTAssertEqual(draft.unfinishedNote?.note, "why")
    }

    /// A selection that goes away in another block leaves the note alone: selecting in a
    /// new block clears the old one's.
    func testClearingAnotherBlocksSelectionLeavesTheNote() {
        let draft = ComposerDraft(rowId: "row")
        draft.followSelection(at: passage("Second", from: 0, block: 1))
        draft.selectionCleared(messageID: "m-1", blockIndex: 0)
        draft.selectionCleared(messageID: "m-2", blockIndex: 1)
        XCTAssertEqual(draft.unfinishedNote?.anchor.quotation, "Second")
    }

    func testNumbersFollowCreationAndAreNotReused() {
        let draft = ComposerDraft(rowId: "row")
        XCTAssertEqual(note(draft, "a", "one"), 1)
        XCTAssertEqual(note(draft, "b", "two"), 2)
        draft.removeAnnotation(number: 1)
        XCTAssertEqual(note(draft, "c", "three"), 3, "1 is not reused while 2 is held")
        XCTAssertEqual(draft.annotations.map(\.number), [2, 3])
        draft.removeAnnotation(number: 2)
        draft.removeAnnotation(number: 3)
        XCTAssertEqual(note(draft, "d", "four"), 1, "an empty draft starts again")
    }

    func testABlankNoteIsNotAdded() {
        let draft = ComposerDraft(rowId: "row")
        XCTAssertNil(note(draft, "a", "   "))
        XCTAssertTrue(draft.annotations.isEmpty)
        XCTAssertNotNil(draft.unfinishedNote, "still in the dock")
    }

    func testANoteWithTextIsNotReplacedByAnotherPassage() {
        let draft = ComposerDraft(rowId: "row")
        XCTAssertTrue(draft.startNote(at: anchor("first")))
        draft.editUnfinishedNote("half")
        XCTAssertFalse(draft.startNote(at: anchor("second")))
        XCTAssertEqual(draft.unfinishedNote?.anchor.quotation, "first")
        draft.discardUnfinishedNote()
        XCTAssertTrue(draft.startNote(at: anchor("second")))
        XCTAssertTrue(draft.startNote(at: anchor("third")), "a blank note is replaced")
        XCTAssertEqual(draft.unfinishedNote?.anchor.quotation, "third")
    }

    func testABlankQuotationStartsNothing() {
        XCTAssertFalse(ComposerDraft(rowId: "row").startNote(at: anchor("  \n")))
    }

    func testNotesAndTheUnfinishedNoteSurviveARelaunch() async {
        let draft = ComposerDraft(rowId: "row")
        _ = note(draft, "kept", "a note")
        draft.startNote(at: anchor("still open"))
        draft.editUnfinishedNote("typing")
        await draft.saveNow()
        let again = ComposerDraft(rowId: "row")
        XCTAssertEqual(again.annotations.map(\.note), ["a note"])
        XCTAssertEqual(again.unfinishedNote?.note, "typing")
        XCTAssertFalse(again.startNote(at: anchor("next")), "the dock's note is kept until added or discarded")
        XCTAssertEqual(again.unfinishedNote?.anchor.quotation, "still open")
    }

    func testEditingAndRemovingTouchOnlyThatNote() {
        let draft = ComposerDraft(rowId: "row")
        draft.text = "draft text"
        _ = note(draft, "a", "one")
        _ = note(draft, "b", "two")
        draft.editAnnotation(number: 2, note: "two, edited")
        draft.removeAnnotation(number: 1)
        XCTAssertEqual(draft.annotations.map(\.note), ["two, edited"])
        XCTAssertEqual(draft.text, "draft text")
    }

    func testNumbersContinueWhileASubmissionHoldsNotes() async {
        let draft = ComposerDraft(rowId: "row")
        _ = note(draft, "a", "one")
        _ = await draft.recordSubmission(localId: "l1")
        XCTAssertTrue(draft.annotations.isEmpty)
        XCTAssertEqual(note(draft, "b", "two"), 2, "not 1 while the submission is unresolved")
    }

    private func session(state: String = "idle", messages: String = "") -> ConversationSession {
        let session = ConversationSession(
            conversationId: "row",
            api: PhoenixAPI(baseURL: URL(string: "https://phoenix.invalid")!, password: nil, allowSelfSigned: false)!,
            connectivity: ConnectivityMonitor())
        let conversation = try! JSONDecoder().decode(
            Conversation.self, from: Data(#"{"id":"row","slug":"test","state":{"type":"\#(state)"}}"#.utf8))
        let list = try! JSONDecoder().decode([Message].self, from: Data(("[" + messages + "]").utf8))
        session.receive(.initSnapshot(.init(
            conversation: conversation, messages: list, agentWorking: false,
            presentationMode: state, lastSequenceId: 0,
            pendingAnchorSequenceId: 0, pendingEvents: [], pendingTruncated: false)))
        return session
    }

    private let agent = #"{"message_id":"m-9","sequence_id":9,"message_type":"agent","content":[{"type":"text","text":"Ship it on Friday."}]}"#
    private let user = #"{"message_id":"u-1","sequence_id":8,"message_type":"user","content":{"text":"When?"}}"#

    private func selection(_ message: String, block: UInt32 = 0, _ range: NSRange, _ text: String) -> MarkdownSelection {
        MarkdownSelection(messageID: message, blockIndex: block, range: range, text: text)
    }

    func testANoteOnAnAgentMessageKeepsItsPassage() {
        let session = session(messages: agent)
        XCTAssertTrue(session.startNote(on: selection("m-9", NSRange(location: 8, length: 9), "on Friday")))
        XCTAssertEqual(session.draft.unfinishedNote?.anchor, DraftTextAnchor(
            message_id: "m-9", sequence_id: 9, block_index: 0, utf16_start: 8, utf16_end: 17, quotation: "on Friday"))
    }

    func testNotesAreNotStartedOnOtherText() {
        let session = session(messages: [agent, user].joined(separator: ","))
        XCTAssertFalse(session.startNote(on: selection("u-1", NSRange(location: 0, length: 5), "When?")), "a user message")
        XCTAssertFalse(session.startNote(on: selection("streaming:r1", NSRange(location: 0, length: 3), "abc")), "streaming text")
        XCTAssertNil(session.draft.unfinishedNote)
    }

    func testNotesAreNotStartedWhileChatIsNotAccepted() {
        let session = session(state: "awaiting_task_approval", messages: agent)
        XCTAssertFalse(session.acceptsChatMessage)
        XCTAssertFalse(session.startNote(on: selection("m-9", NSRange(location: 0, length: 4), "Ship")))
    }

    func testAnotherPassageWaitsWhileTheDockHoldsText() {
        let session = session(messages: agent)
        session.startNote(on: selection("m-9", NSRange(location: 0, length: 4), "Ship"))
        session.draft.editUnfinishedNote("half")
        XCTAssertFalse(session.startNote(on: selection("m-9", NSRange(location: 8, length: 9), "on Friday")))
        XCTAssertEqual(session.draft.unfinishedNote?.anchor.quotation, "Ship")
        XCTAssertNotNil(session.lastErrorToast)
    }

    func testASendOfNotesWithoutTextIsOneQueueEntryWithTheWebText() async {
        let session = ConversationSession(
            conversationId: "row",
            api: PhoenixAPI(baseURL: URL(string: "https://phoenix.invalid")!, password: nil, allowSelfSigned: false)!,
            connectivity: ConnectivityMonitor())
        let conversation = try! JSONDecoder().decode(
            Conversation.self, from: Data(#"{"id":"row","slug":"test","state":{"type":"idle"}}"#.utf8))
        session.receive(.initSnapshot(.init(
            conversation: conversation, messages: [], agentWorking: false,
            presentationMode: "idle", lastSequenceId: 0,
            pendingAnchorSequenceId: 0, pendingEvents: [], pendingTruncated: false)))
        _ = note(session.draft, "The deploy runs at noon.", "Make it 6 pm.")
        let sent = await session.sendDraft()
        XCTAssertTrue(sent)
        XCTAssertEqual(session.outbox.entries.map(\.text), [
            "Regarding message #4 (m-1):\n\n```text\nThe deploy runs at noon.\n```\n\nMake it 6 pm.",
        ])
        XCTAssertTrue(session.draft.annotations.isEmpty)
    }

    /// The sheet keeps each row in place: a removed note becomes a placeholder, and a
    /// sent one too, while the others are listed as they are now.
    func testSheetRowsKeepTheirPlaceAsPlaceholders() async {
        let draft = ComposerDraft(rowId: "row")
        _ = note(draft, "a", "one")
        _ = note(draft, "b", "two")
        _ = note(draft, "c", "three")
        let listed = AnnotationSheetRow.rows(draft)
        XCTAssertEqual(listed.map(\.number), [1, 2, 3])
        draft.removeAnnotation(number: 2)
        draft.editAnnotation(number: 3, note: "three, edited")
        let now = AnnotationSheetRow.next(listed, in: draft)
        XCTAssertEqual(now.map(\.number), [1, 2, 3])
        XCTAssertEqual(now.map(\.state), [.editable, .removed, .editable])
        XCTAssertEqual(now[2].note, "three, edited")
        _ = await draft.recordSubmission(localId: "l1")
        let sending = AnnotationSheetRow.next(now, in: draft)
        XCTAssertEqual(sending.map(\.state), [.sending, .removed, .sending])
        _ = await draft.clearSubmission(localId: "l1")
        XCTAssertEqual(AnnotationSheetRow.next(sending, in: draft).map(\.state), [.sent, .removed, .sent])
    }

    /// A passage in a row or column of a table that the transcript does not draw, or past
    /// the drawn start of a long cell, is not drawn; one in the drawn part is.
    func testAPassageInAPartOfATableThatIsNotDrawnIsSaid() throws {
        let rows = (1...150).map { "| row \($0) | \(String(repeating: "x", count: $0 == 2 ? 30_000 : 3)) |" }
        let text = (["| name | value |", "|---|---|"] + rows).joined(separator: "\n")
        let json = #"{"message_id":"m-t","sequence_id":10,"message_type":"agent","content":[{"type":"text","text":"#
            + jsonString("# T\n\n" + text) + "}]}"
        let message = try JSONDecoder().decode(Message.self, from: Data(json.utf8))
        let session = session(messages: json)
        let metrics = MarkdownMetrics(.large, legibility: nil)
        let table = try XCTUnwrap(MarkdownMessage.contents(AgentMessageView.texts(message.content))
            .flatMap(\.rows).lazy.compactMap { row -> MarkdownTable? in
                if case .table(let table) = row.kind { table } else { nil }
            }.first)
        func anchor(row: Int, column: Int, start: Int = 0, length: Int) -> DraftTextAnchor {
            let cell = table.rows[row][column]
            let quotation = (cell.string as NSString).substring(with: NSRange(location: start, length: length))
            return DraftTextAnchor(message_id: "m-t", sequence_id: 10, block_index: Int(cell.blockIndex!),
                                   utf16_start: start, utf16_end: start + length, quotation: quotation)
        }
        XCTAssertEqual(session.passagePlace(anchor(row: 1, column: 0, length: 3), metrics), .drawn)
        XCTAssertEqual(session.passagePlace(anchor(row: 140, column: 0, length: 3), metrics), .notDrawn, "a row left out")
        XCTAssertEqual(session.passagePlace(anchor(row: 2, column: 1, start: 29_000, length: 5), metrics),
                       .notDrawn, "past the drawn start of a long cell")
        XCTAssertEqual(session.passagePlace(anchor(row: 2, column: 1, length: 5), metrics), .drawn)
        var gone = anchor(row: 1, column: 0, length: 3)
        gone.quotation = "zzz"
        XCTAssertEqual(session.passagePlace(gone, metrics), .gone)
    }

    private func jsonString(_ string: String) -> String {
        String(decoding: try! JSONEncoder().encode(string), as: UTF8.self)
    }

    /// A jump finds a passage only where its message is and its text is still there.
    func testAPassageIsFoundOnlyWhereItsTextIs() {
        let session = session(messages: agent)
        func at(_ message: String, _ start: Int, _ quotation: String) -> DraftTextAnchor {
            DraftTextAnchor(message_id: message, sequence_id: 9, block_index: 0, utf16_start: start,
                            utf16_end: start + quotation.utf16.count, quotation: quotation)
        }
        XCTAssertTrue(session.findsPassage(at("m-9", 11, "Friday")))
        XCTAssertFalse(session.findsPassage(at("m-9", 11, "Monday")), "the text there changed")
        XCTAssertFalse(session.findsPassage(at("m-8", 11, "Friday")), "no such message")
        XCTAssertFalse(session.findsPassage(at("m-9", 40, "Friday")), "past the block's end")
    }

    /// A jump into a collapsed disclosure opens it.
    func testAJumpIntoACollapsedDisclosureOpensIt() throws {
        let text = "Intro.\\n\\n<details><summary>Outer</summary>\\n\\nHidden passage.\\n\\n</details>"
        let message = #"{"message_id":"m-7","sequence_id":7,"message_type":"agent","content":[{"type":"text","text":"\#(text)"}]}"#
        let session = session(messages: message)
        let parsed = try XCTUnwrap(session.messages.first)
        let contents = MarkdownMessage.contents(AgentMessageView.texts(parsed.content))
        let rows = contents.flatMap(\.rows)
        let hidden = try XCTUnwrap(rows.first { $0.texts.contains { $0.string == "Hidden passage." } })
        let index = try XCTUnwrap(hidden.texts.first?.blockIndex)
        let summaries = rows.filter { if case .summary = $0.kind { true } else { false } }
        XCTAssertEqual(summaries.count, 1)
        MarkdownExpansion.shared.removeAll()
        for summary in summaries {
            XCTAssertFalse(MarkdownExpansion.shared.isOpen(MarkdownExpansion.key(summary, messageID: "m-7"), by: false))
        }
        session.revealPassage(DraftTextAnchor(
            message_id: "m-7", sequence_id: 7, block_index: Int(index), utf16_start: 0, utf16_end: 6, quotation: "Hidden"))
        for summary in summaries {
            XCTAssertTrue(MarkdownExpansion.shared.isOpen(MarkdownExpansion.key(summary, messageID: "m-7"), by: false), "\(summary.kind)")
        }
        MarkdownExpansion.shared.removeAll()
    }

    // MARK: - Passages across blocks

    private func text(_ markdown: String) -> MarkdownMessageText {
        MarkdownMessageText(MarkdownMessage.contents([(0, markdown)]))
    }

    private func whole(_ text: MarkdownMessageText) throws -> (MarkdownPoint, MarkdownPoint) {
        let first = try XCTUnwrap(text.blocks.first), last = try XCTUnwrap(text.blocks.last)
        return (MarkdownPoint(block: first.index, offset: 0), MarkdownPoint(block: last.index, offset: last.string.utf16.count))
    }

    /// A quotation across blocks reads as the message does: blank lines between blocks,
    /// lines between a list's items and a table's rows, tabs between its cells.
    func testAQuotationAcrossBlocksKeepsTheirShape() throws {
        for (markdown, quotation) in [
            ("# Plan\n\nShip **it**.\n\n- one\n- two\n\nDone.", "Plan\n\nShip it.\n\none\ntwo\n\nDone."),
            ("- a\n  - b\n  - c\n- d", "a\nb\nc\nd"),
            ("- a\n\n  more\n- b", "a\n\nmore\nb"),
            ("> quoted\n\n```\nlet x = 1\n```", "quoted\n\nlet x = 1"),
            ("| a | b | c |\n|---|---|---|\n| 1 |  | 3 |\n|  | 5 | 6 |\n\nEnd", "a\tb\tc\n1\t\t3\n\t5\t6\n\nEnd"),
        ] {
            let text = text(markdown)
            let (start, end) = try whole(text)
            XCTAssertEqual(text.quotation(from: start, to: end), quotation)
            XCTAssertEqual(text.pieces(from: start, to: end, quoting: quotation)?.map(\.text), text.blocks.map(\.string))
        }
    }

    func testAPassageAcrossBlocksCoversEachInPartAndIsGoneWhenAnyChanged() throws {
        let text = text("# Plan\n\nShip it on Friday.\n\n- one\n- two\n- three")
        let start = MarkdownPoint(block: 0, offset: 2), end = MarkdownPoint(block: 3, offset: 2)
        let quotation = try XCTUnwrap(text.quotation(from: start, to: end))
        XCTAssertEqual(quotation, "an\n\nShip it on Friday.\n\none\ntw")
        XCTAssertEqual(text.pieces(from: start, to: end, quoting: quotation), [
            .init(block: 0, range: NSRange(location: 2, length: 2), text: "an"),
            .init(block: 1, range: NSRange(location: 0, length: 18), text: "Ship it on Friday."),
            .init(block: 2, range: NSRange(location: 0, length: 3), text: "one"),
            .init(block: 3, range: NSRange(location: 0, length: 2), text: "tw"),
        ])
        for other in ["an\n\nShip it on Monday.\n\none\ntw", quotation + "o", "an\n\none\ntw", ""] {
            XCTAssertNil(text.pieces(from: start, to: end, quoting: other), other)
        }
        XCTAssertNil(text.pieces(from: end, to: start, quoting: quotation), "out of order")
        XCTAssertNil(text.pieces(from: start, to: MarkdownPoint(block: 9, offset: 1), quoting: quotation), "no such block")
        XCTAssertNil(text.pieces(from: start, to: MarkdownPoint(block: 3, offset: 40), quoting: quotation), "past its end")
    }

    /// Text in a closed disclosure is not quoted, and the passage around it is still found.
    func testAPassageOverAClosedDisclosureLeavesItsTextOut() throws {
        let text = text("Before.\n\n<details><summary>More</summary>\n\nHidden.\n\n</details>\n\nAfter.")
        let (start, end) = try whole(text)
        let quotation = try XCTUnwrap(text.quotation(from: start, to: end) { $0.disclosures.isEmpty })
        XCTAssertFalse(quotation.contains("Hidden"), quotation)
        XCTAssertEqual(text.pieces(from: start, to: end, quoting: quotation)?.contains { $0.text == "Hidden." }, false)
        let all = try XCTUnwrap(text.quotation(from: start, to: end))
        XCTAssertEqual(text.pieces(from: start, to: end, quoting: all)?.contains { $0.text == "Hidden." }, true)
    }

    /// A closed disclosure's text is told from the same text after it.
    func testAClosedDisclosuresTextIsNotTakenForWhatFollowsIt() throws {
        for hidden in ["Done", "Done.", "Done.\n\nDone."] {
            let text = text("Before.\n\n<details><summary>Log</summary>\n\n\(hidden)\n\n</details>\n\nDone.")
            let (start, end) = try whole(text)
            for quotation in [
                try XCTUnwrap(text.quotation(from: start, to: end) { $0.disclosures.isEmpty }),
                try XCTUnwrap(text.quotation(from: start, to: end)),
            ] {
                let pieces = try XCTUnwrap(text.pieces(from: start, to: end, quoting: quotation), hidden)
                XCTAssertEqual(pieces.last?.block, end.block, hidden)
            }
        }
        // Many alike, none of which match: found out without trying every combination.
        let many = text("A" + String(repeating: "\n\n<details><summary>S</summary>\n\nS\n\n</details>", count: 40) + "\n\nB")
        let (start, end) = try whole(many)
        let closed = try XCTUnwrap(many.quotation(from: start, to: end) { $0.disclosures.isEmpty })
        XCTAssertNotNil(many.pieces(from: start, to: end, quoting: closed))
        XCTAssertNil(many.pieces(from: start, to: end, quoting: String(closed.dropLast()) + "C"))
    }

    /// An item whose marker's row has no text still begins at its first text.
    func testAnItemThatBeginsWithoutTextIsSeparatedAsAnItem() throws {
        for (source, quotation) in [
            ("Steps:\n\n-\n- two", "Steps:\n\ntwo"),
            ("- one\n- ***\n  two", "one\ntwo"),
            ("- one\n\n  more\n- two\n  - in", "one\n\nmore\ntwo\nin"),
        ] {
            let text = text(source)
            let (start, end) = try whole(text)
            XCTAssertEqual(text.quotation(from: start, to: end), quotation, source)
        }
    }

    /// A passage that ends in a line's indentation has its number after its last word.
    func testThePassagesNumberIsAfterTextThatCanBeSeen() throws {
        let session = session(messages: ##"{"message_id":"m-5","sequence_id":5,"message_type":"agent","content":[{"type":"text","text":"Run it.\n\n```\n    go\n```"}]}"##)
        XCTAssertTrue(session.startNote(on: MarkdownSelection(
            messageID: "m-5", start: MarkdownPoint(block: 0, offset: 0), end: MarkdownPoint(block: 1, offset: 2),
            text: "Run it.\n\n  ")))
        session.draft.editUnfinishedNote("How?")
        XCTAssertEqual(session.draft.addUnfinishedNote(), 1)
        XCTAssertEqual(session.annotationMarks.map(\.isEnd), [true, false])
    }

    /// Typing, and reading the marks again, makes none; a changed note does.
    func testMarksAreMadeOnlyWhenANoteOrItsMessageChanges() throws {
        let (session, _) = acrossSession()
        session.draft.editUnfinishedNote("Thursday")
        XCTAssertEqual(session.draft.addUnfinishedNote(), 1)
        let marks = session.annotationMarks
        let made = session.marksMadeForTesting
        for word in ["a", "ab", "abc"] {
            session.draft.text = word
            XCTAssertEqual(session.annotationMarks, marks)
        }
        XCTAssertEqual(session.marksMadeForTesting, made)
        session.draft.editAnnotation(number: 1, note: "Friday")
        XCTAssertEqual(session.annotationMarks.map(\.note), ["Friday", "Friday", "Friday"])
    }

    private func acrossSession() -> (ConversationSession, DraftTextAnchor) {
        let session = session(messages: ##"{"message_id":"m-5","sequence_id":5,"message_type":"agent","content":[{"type":"text","text":"# Plan\n\nShip it on Friday."},{"type":"text","text":"- one\n- two"}]}"##)
        XCTAssertTrue(session.startNote(on: MarkdownSelection(
            messageID: "m-5", start: MarkdownPoint(block: 0, offset: 0), end: MarkdownPoint(block: 2, offset: 3),
            text: "Plan\n\nShip it on Friday.\n\none")))
        return (session, session.draft.unfinishedNote!.anchor)
    }

    /// Each block of the passage is highlighted, its number is at the end alone, and a jump
    /// goes to its beginning.
    func testANoteAcrossBlocksIsMarkedInEachAndJumpedToAtItsStart() throws {
        let (session, anchor) = acrossSession()
        session.draft.editUnfinishedNote("Thursday")
        XCTAssertEqual(session.draft.addUnfinishedNote(), 1)
        let marks = session.annotationMarks
        XCTAssertEqual(marks.map(\.blockIndex), [0, 1, 2])
        XCTAssertEqual(marks.map(\.quotation), ["Plan", "Ship it on Friday.", "one"])
        XCTAssertEqual(marks.map { MarkdownAnnotationBadge.badges(
            [$0], messageID: "m-5", blockIndex: UInt32($0.blockIndex), in: $0.quotation).count }, [0, 0, 1])
        XCTAssertEqual(session.passagePlace(anchor, MarkdownMetrics(.large, legibility: nil)), .drawn)
        let jump = try XCTUnwrap(session.passageJump(anchor))
        XCTAssertEqual(jump.blockIndex, 0)
        XCTAssertEqual(jump.range, NSRange(location: 0, length: 1))
        var gone = anchor
        gone.quotation = "Plan\n\nShip it on Monday.\n\none"
        XCTAssertNil(session.passageJump(gone))
        XCTAssertFalse(session.findsPassage(gone))
    }

    /// A passage's end survives a save, and one saved before passages crossed blocks ends
    /// where it started.
    func testAnAnchorIsReadWithAndWithoutItsEndBlock() throws {
        let anchor = acrossSession().1
        XCTAssertEqual(anchor.end_block_index, 2)
        XCTAssertEqual(try JSONDecoder().decode(DraftTextAnchor.self, from: JSONEncoder().encode(anchor)), anchor)
        let old = #"{"message_id":"m","sequence_id":1,"block_index":3,"utf16_start":2,"utf16_end":6,"quotation":"four"}"#
        XCTAssertEqual(
            try JSONDecoder().decode(DraftTextAnchor.self, from: Data(old.utf8)),
            DraftTextAnchor(message_id: "m", sequence_id: 1, block_index: 3, utf16_start: 2, end_block_index: 3, utf16_end: 6, quotation: "four"))
    }
}
