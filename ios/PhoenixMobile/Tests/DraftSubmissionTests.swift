import XCTest

@testable import PhoenixMobile

/// REQ-IOS-026, ios_draft.allium "handoff to the queue" and "relaunch": a send
/// leaves its words in the draft or in the queue, never in both or neither.
@MainActor
final class DraftSubmissionTests: XCTestCase {
    private var previousDirectory: URL!

    override func setUp() async throws {
        previousDirectory = DiskStore.baseDirectory
        DiskStore.baseDirectory = FileManager.default.temporaryDirectory
            .appendingPathComponent("phoenix-submission-\(UUID().uuidString)")
        ComposerDraft.forgetStandInsForTesting()
        ComposerDraft.forgetLiveDraftsForTesting()
    }

    override func tearDown() async throws {
        try? FileManager.default.removeItem(at: DiskStore.baseDirectory)
        DiskStore.baseDirectory = previousDirectory
        ComposerDraft.forgetStandInsForTesting()
    }

    /// A session that never received the conversation, so nothing drains by itself.
    private func bare(_ row: String = "row") -> ConversationSession {
        ConversationSession(
            conversationId: row,
            api: PhoenixAPI(baseURL: URL(string: "https://phoenix.invalid")!, password: nil, allowSelfSigned: false)!,
            connectivity: ConnectivityMonitor())
    }

    /// An idle conversation, which accepts chat.
    private func session(_ row: String = "row") -> ConversationSession {
        let session = ConversationSession(
            conversationId: row,
            api: PhoenixAPI(baseURL: URL(string: "https://phoenix.invalid")!, password: nil, allowSelfSigned: false)!,
            connectivity: ConnectivityMonitor())
        let conversation = try! JSONDecoder().decode(
            Conversation.self, from: Data(#"{"id":"\#(row)","slug":"test","state":{"type":"idle"}}"#.utf8))
        session.receive(.initSnapshot(.init(
            conversation: conversation, messages: [], agentWorking: false,
            presentationMode: "idle", lastSequenceId: 0,
            pendingAnchorSequenceId: 0, pendingEvents: [], pendingTruncated: false)))
        return session
    }

    private func file(_ name: String) -> URL {
        DiskStore.baseDirectory.appendingPathComponent("PhoenixMobile", isDirectory: true)
            .appendingPathComponent(name + ".json")
    }

    private func storedDraft(_ row: String = "row") -> StoredDraft? {
        DiskStore.loadVersioned(StoredDraft.self, name: ComposerDraft.fileName(rowId: row), version: ComposerDraft.version)
    }

    private func storedOutbox(_ row: String = "row") -> [OutboxEntry] {
        DiskStore.loadVersioned([OutboxEntry].self, name: "outbox-\(row)", version: Outbox.schemaVersion) ?? []
    }

    func testASendMovesTheWordsIntoTheQueueAndOutOfTheDraft() async {
        let session = session()
        XCTAssertTrue(session.acceptsChatMessage)
        session.draft.text = "  hello  "
        let sent = await session.sendDraft()
        XCTAssertTrue(sent)
        XCTAssertEqual(storedOutbox().map(\.text), ["hello"])
        XCTAssertEqual(session.draft.text, "")
        XCTAssertNil(session.draft.submission)
        XCTAssertNil(storedDraft(), "the emptied draft leaves no file")
    }

    func testAFailedRecordReturnsTheWordsAndQueuesNothing() async throws {
        let session = session()
        session.draft.text = "keep me"
        // A directory where the draft's file belongs makes its write fail.
        try FileManager.default.createDirectory(at: file(ComposerDraft.fileName(rowId: "row")), withIntermediateDirectories: true)
        let sent = await session.sendDraft()
        XCTAssertFalse(sent)
        XCTAssertEqual(session.draft.text, "keep me")
        XCTAssertNil(session.draft.submission)
        XCTAssertTrue(session.outbox.entries.isEmpty)
        XCTAssertNotNil(session.lastErrorToast)
    }

    /// Task 37007: Send empties the composer when it is tapped, before any wait; only
    /// the write and the queueing come after.
    func testSendEmptiesTheDraftBeforeAnyWait() async {
        let session = session()
        session.draft.text = "hello"
        let localId = session.takeDraftForSend()
        XCTAssertNotNil(localId)
        XCTAssertEqual(session.draft.text, "", "empty with no await between the tap and here")
        XCTAssertEqual(session.draft.submission?.text, "hello")
        XCTAssertTrue(storedOutbox().isEmpty, "nothing is queued before the submission is written")
        let sent = await session.sendTaken(localId: localId!)
        XCTAssertTrue(sent)
        XCTAssertEqual(storedOutbox().map(\.text), ["hello"])
        XCTAssertNil(session.draft.submission)
    }

    /// The words are out of the field at once, and a failed write puts them back, ahead
    /// of anything typed since.
    func testATakenSendWhoseWriteFailsReturnsTheWords() async throws {
        let session = session()
        session.draft.text = "keep me"
        try FileManager.default.createDirectory(at: file(ComposerDraft.fileName(rowId: "row")), withIntermediateDirectories: true)
        let localId = try XCTUnwrap(session.takeDraftForSend())
        XCTAssertEqual(session.draft.text, "")
        session.draft.text = "typed after"
        let sent = await session.sendTaken(localId: localId)
        XCTAssertFalse(sent)
        XCTAssertTrue(session.draft.text.hasPrefix("keep me"), session.draft.text)
        XCTAssertTrue(session.draft.text.hasSuffix("typed after"), session.draft.text)
        XCTAssertNil(session.draft.submission)
        XCTAssertTrue(session.outbox.entries.isEmpty)
        XCTAssertNotNil(session.lastErrorToast)
    }

    /// A delivery trigger that runs between the tap and the write leaves the taken
    /// submission to its send.
    func testADeliveryTriggerLeavesASubmissionBeingRecorded() async throws {
        let session = session()
        session.draft.text = "mine"
        let localId = try XCTUnwrap(session.takeDraftForSend())
        await session.advanceSubmissionForTesting()
        XCTAssertEqual(session.draft.submission?.local_id, localId)
        XCTAssertEqual(session.draft.submissionStage, .recording)
        XCTAssertTrue(session.outbox.entries.isEmpty)
        let sent = await session.sendTaken(localId: localId)
        XCTAssertTrue(sent)
        XCTAssertEqual(storedOutbox().map(\.text), ["mine"])
    }

    func testAnUnreadableOutboxRefusesTheSend() async throws {
        try FileManager.default.createDirectory(
            at: file("outbox-row").deletingLastPathComponent(), withIntermediateDirectories: true)
        try Data("not json".utf8).write(to: file("outbox-row"))
        let session = session()
        session.draft.text = "keep me"
        let sent = await session.sendDraft()
        XCTAssertFalse(sent)
        XCTAssertEqual(session.draft.text, "keep me")
        XCTAssertNil(session.draft.submission)
        XCTAssertNotNil(session.lastErrorToast)
    }

    func testAStoodInDraftStillSendsDurably() async throws {
        try FileManager.default.createDirectory(
            at: file("draft-row").deletingLastPathComponent(), withIntermediateDirectories: true)
        try Data("not json".utf8).write(to: file("draft-row"))
        let session = session()
        XCTAssertEqual(session.draft.durability, .standIn)
        session.draft.text = "from memory"
        let sent = await session.sendDraft()
        XCTAssertTrue(sent)
        XCTAssertEqual(storedOutbox().map(\.text), ["from memory"])
        XCTAssertNil(session.draft.submission)
        XCTAssertEqual(try Data(contentsOf: file("draft-row")), Data("not json".utf8))
    }

    /// A relaunch after the entry was written but before the draft was cleared.
    func testARecordedSubmissionAlreadyQueuedIsClearedAfterRelaunch() async {
        let first = bare()
        first.draft.text = "sent before the crash"
        let r1 = await first.draft.recordSubmission(localId: "l1")
        XCTAssertEqual(r1, .recorded)
        let queued = await first.outbox.enqueueDurably(
            localId: "l1", text: "sent before the crash", images: [], fromRecordedDraft: true)
        XCTAssertTrue(queued)
        XCTAssertNotNil(storedDraft()?.submission, "the crash: the draft still holds it")

        ComposerDraft.forgetLiveDraftsForTesting()
        let relaunched = bare()
        XCTAssertEqual(relaunched.draft.submissionStage, .recovering)
        await relaunched.advanceSubmissionForTesting()
        XCTAssertNil(relaunched.draft.submission)
        XCTAssertEqual(relaunched.draft.text, "", "not back in the draft: it is in the queue")
        XCTAssertNil(storedDraft()?.submission)
        XCTAssertEqual(storedOutbox().map(\.localId), ["l1"])
    }

    /// A relaunch after the submission was recorded but before its entry was written.
    func testARecordedSubmissionNeverQueuedReturnsToTheDraftAfterRelaunch() async {
        let first = bare()
        first.draft.text = "recorded only"
        let r2 = await first.draft.recordSubmission(localId: "l1")
        XCTAssertEqual(r2, .recorded)

        ComposerDraft.forgetLiveDraftsForTesting()
        let relaunched = bare()
        relaunched.draft.text += ""
        await relaunched.advanceSubmissionForTesting()
        XCTAssertNil(relaunched.draft.submission)
        XCTAssertEqual(relaunched.draft.text, "recorded only")
        XCTAssertTrue(storedOutbox().isEmpty)
        await relaunched.draft.saveNow()
        XCTAssertEqual(storedDraft()?.text, "recorded only")
    }

    func testARecoveryWaitsForAReadableOutbox() async throws {
        let first = bare()
        first.draft.text = "held"
        let r3 = await first.draft.recordSubmission(localId: "l1")
        XCTAssertEqual(r3, .recorded)
        try Data("not json".utf8).write(to: file("outbox-row"))

        ComposerDraft.forgetLiveDraftsForTesting()
        let relaunched = bare()
        await relaunched.advanceSubmissionForTesting()
        XCTAssertEqual(relaunched.draft.submission?.local_id, "l1", "held, not returned or cleared")
        XCTAssertEqual(relaunched.draft.submissionStage, .recovering)
    }

    func testAnEntryFromARecordedDraftIsMarkedUntilAccepted() async {
        let session = session()
        session.draft.text = "marked"
        let sent = await session.sendDraft()
        XCTAssertTrue(sent)
        XCTAssertEqual(storedOutbox().map(\.fromRecordedDraft), [true], "the mark is stored")
        let localId = session.outbox.entries[0].localId
        session.outbox.markAccepted(localId, steering: false)
        XCTAssertNil(session.outbox.entries[0].fromRecordedDraft)
    }

    func testAStoodInDraftsSendIsNotMarked() async throws {
        try FileManager.default.createDirectory(
            at: file("draft-row").deletingLastPathComponent(), withIntermediateDirectories: true)
        try Data("not json".utf8).write(to: file("draft-row"))
        let session = session()
        session.draft.text = "memory only"
        let sent = await session.sendDraft()
        XCTAssertTrue(sent)
        XCTAssertEqual(session.outbox.entries.map(\.fromRecordedDraft), [nil])
    }

    /// A draft that cannot be read may still hold the submission a marked entry came
    /// from: delivering it could send the words twice once the draft is read again.
    func testAMarkedEntryWaitsWhileTheDraftCannotBeRead() async throws {
        let first = bare()
        first.draft.text = "earlier"
        _ = await first.draft.recordSubmission(localId: "l1")
        let queued = await first.outbox.enqueueDurably(
            localId: "l1", text: "earlier", images: [], fromRecordedDraft: true)
        XCTAssertTrue(queued)
        _ = await first.outbox.enqueue(text: "unmarked")
        try Data("not json".utf8).write(to: file("draft-row"))

        ComposerDraft.forgetLiveDraftsForTesting()
        let relaunched = bare()
        XCTAssertEqual(relaunched.draft.durability, .standIn)
        let marked = try XCTUnwrap(relaunched.outbox.entries.first { $0.localId == "l1" })
        let unmarked = try XCTUnwrap(relaunched.outbox.entries.first { $0.localId != "l1" })
        XCTAssertNotNil(relaunched.withheldReason(for: marked))
        XCTAssertNil(relaunched.withheldReason(for: unmarked), "other entries still go out")
    }

    func testAnEntryWaitsWhileItsSubmissionIsUnresolved() async {
        let session = bare()
        session.draft.text = "recorded"
        _ = await session.draft.recordSubmission(localId: "l1")
        _ = await session.outbox.enqueueDurably(localId: "l1", text: "recorded", images: [], fromRecordedDraft: true)
        let entry = session.outbox.entries[0]
        XCTAssertNotNil(session.withheldReason(for: entry))
        _ = await session.draft.clearSubmission(localId: "l1")
        XCTAssertNil(session.withheldReason(for: entry))
    }

    func testAFailedClearKeepsTheSubmissionHeld() async throws {
        let session = bare()
        session.draft.text = "recorded"
        _ = await session.draft.recordSubmission(localId: "l1")
        _ = await session.outbox.enqueueDurably(localId: "l1", text: "recorded", images: [], fromRecordedDraft: true)
        // A folder that cannot be changed makes the removal fail.
        let folder = file("draft-row").deletingLastPathComponent()
        try FileManager.default.setAttributes([.posixPermissions: 0o555], ofItemAtPath: folder.path)
        let cleared = await session.draft.clearSubmission(localId: "l1")
        XCTAssertFalse(cleared)
        XCTAssertEqual(session.draft.submission?.local_id, "l1", "held until the removal is written")
        XCTAssertNotNil(session.withheldReason(for: session.outbox.entries[0]))
        try FileManager.default.setAttributes([.posixPermissions: 0o755], ofItemAtPath: folder.path)
        let retried = await session.draft.clearSubmission(localId: "l1")
        XCTAssertTrue(retried)
        XCTAssertNil(session.draft.submission)
    }

    /// A save started while the clear is being written must not put the submission back.
    func testASaveDuringTheClearDoesNotRestoreTheSubmission() async {
        let session = bare()
        session.draft.text = "recorded"
        _ = await session.draft.recordSubmission(localId: "l1")
        _ = await session.outbox.enqueueDurably(localId: "l1", text: "recorded", images: [], fromRecordedDraft: true)
        let draft = session.draft
        // The clear reserves its write first; the user types, and a save starts while
        // the clear waits for its receipt.
        let clear = Task { await draft.clearSubmission(localId: "l1") }
        await Task.yield()
        draft.text = "typed while clearing"
        let save = Task { await draft.saveNow() }
        let cleared = await clear.value
        await save.value
        XCTAssertTrue(cleared)
        XCTAssertNil(draft.submission)
        XCTAssertNil(storedDraft()?.submission, "not written back")
        XCTAssertEqual(storedDraft()?.text, "typed while clearing")
    }

    func testARecoveryGoesOnOnceTheOutboxCanBeRead() async throws {
        let first = bare()
        first.draft.text = "held"
        _ = await first.draft.recordSubmission(localId: "l1")
        try Data("not json".utf8).write(to: file("outbox-row"))
        ComposerDraft.forgetLiveDraftsForTesting()
        let relaunched = bare()
        await relaunched.advanceSubmissionForTesting()
        XCTAssertEqual(relaunched.draft.submission?.local_id, "l1", "held")
        try FileManager.default.removeItem(at: file("outbox-row"))
        await relaunched.advanceSubmissionForTesting()
        XCTAssertNil(relaunched.draft.submission)
        XCTAssertEqual(relaunched.draft.text, "held", "not queued before: returned")
    }

    func testImagesOverTheBudgetKeepTheDraftAndRefuseTheSend() async {
        let session = session()
        let image = ImagePayload(data: "aGVsbG8=", media_type: "image/png")
        session.draft.images = Array(repeating: image, count: ImageProcessing.maxAttachments + 1)
        let sent = await session.sendDraft()
        XCTAssertFalse(sent)
        XCTAssertEqual(session.draft.images.count, ImageProcessing.maxAttachments + 1, "all kept")
        XCTAssertTrue(session.outbox.entries.isEmpty)
        XCTAssertNotNil(session.lastErrorToast)
    }

    func testAClearNamesItsSubmissionAndLeavesANewerOne() async {
        let draft = ComposerDraft(rowId: "row")
        draft.text = "newer"
        _ = await draft.recordSubmission(localId: "l2")
        let cleared = await draft.clearSubmission(localId: "l1")
        XCTAssertTrue(cleared, "l1 is not held")
        XCTAssertEqual(draft.submission?.local_id, "l2")
        XCTAssertEqual(storedDraft()?.submission?.local_id, "l2")
    }

    /// Sends and delivery triggers racing for one row: every send ends in the queue
    /// once, and the draft keeps no submission. Repeated, since the order varies.
    func testSendsAndDeliveryTriggersTakeTurns() async {
        for round in 0..<10 {
            ComposerDraft.forgetLiveDraftsForTesting()
            let row = "race-\(round)"
            let session = session(row)
            session.draft.text = "first \(round)"
            let first = Task { await session.sendDraft() }
            let trigger = Task { await session.advanceSubmissionForTesting() }
            let otherTrigger = Task { await session.advanceSubmissionForTesting() }
            let sentFirst = await first.value
            session.draft.text = "second \(round)"
            let second = Task { await session.sendDraft() }
            let lateTrigger = Task { await session.advanceSubmissionForTesting() }
            let sentSecond = await second.value
            await trigger.value
            await otherTrigger.value
            await lateTrigger.value
            XCTAssertTrue(sentFirst && sentSecond, "round \(round)")
            XCTAssertEqual(storedOutbox(row).map(\.text).sorted(), ["first \(round)", "second \(round)"], "round \(round)")
            XCTAssertNil(session.draft.submission, "round \(round)")
            XCTAssertNil(storedDraft(row)?.submission, "round \(round)")
        }
    }

    /// Two sessions of one row, an open one and the background drain's, share the draft.
    func testSessionsOfOneRowShareItsDraft() {
        XCTAssertTrue(bare().draft === bare().draft)
    }

    func testWordsTypedWhileASubmissionReturnsComeAfterIt() async {
        let draft = ComposerDraft(rowId: "row")
        draft.text = "first"
        let r4 = await draft.recordSubmission(localId: "l1")
        XCTAssertEqual(r4, .recorded)
        draft.text = "second"
        draft.returnSubmission()
        XCTAssertEqual(draft.text, "first\n\nsecond")
    }

    func testAnEnqueueThatIsNotWrittenSaysSo() async throws {
        let session = session()
        try FileManager.default.createDirectory(
            at: file("outbox-row").deletingLastPathComponent(), withIntermediateDirectories: true)
        try FileManager.default.createDirectory(at: file("outbox-row"), withIntermediateDirectories: true)
        let entry = await session.outbox.enqueue(text: "memory only")
        XCTAssertNil(entry)
        XCTAssertEqual(session.outbox.entries.count, 1, "kept in memory")
    }

    /// REQ-IOS-026: a send still being handed from the draft to the queue blocks
    /// archiving, as a queued message does.
    func testASubmissionBlocksArchiving() async {
        let open = bare()
        open.draft.text = "being handed on"
        let recorded = await open.draft.recordSubmission(localId: "l1")
        XCTAssertEqual(recorded, .recorded)
        XCTAssertFalse(open.beginArchiving(), "a submission is still being handed on")
    }
}
