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
}
