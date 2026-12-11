import XCTest

@testable import PhoenixMobile

/// REQ-IOS-026: a composer draft per transcript row, kept across relaunch.
@MainActor
final class DraftStoreTests: XCTestCase {
    private var previousDirectory: URL!

    override func setUp() async throws {
        previousDirectory = DiskStore.baseDirectory
        DiskStore.baseDirectory = FileManager.default.temporaryDirectory
            .appendingPathComponent("phoenix-draft-\(UUID().uuidString)")
        ComposerDraft.forgetStandInsForTesting()
    }

    override func tearDown() async throws {
        try? FileManager.default.removeItem(at: DiskStore.baseDirectory)
        DiskStore.baseDirectory = previousDirectory
        ComposerDraft.forgetStandInsForTesting()
    }

    private func file(_ row: String) -> URL {
        DiskStore.baseDirectory.appendingPathComponent("PhoenixMobile", isDirectory: true)
            .appendingPathComponent(ComposerDraft.fileName(rowId: row) + ".json")
    }

    private let image = ImagePayload(data: "aGVsbG8=", media_type: "image/png")

    func testTextAndImagesSurviveARelaunch() async {
        let draft = ComposerDraft(rowId: "a")
        draft.text = "half a thought"
        draft.images = [image]
        await draft.saveNow()
        let again = ComposerDraft(rowId: "a")
        XCTAssertEqual(again.text, "half a thought")
        XCTAssertEqual(again.images, [image])
        XCTAssertEqual(again.durability, .saved)
        XCTAssertEqual(ComposerDraft(rowId: "b").text, "", "each row has its own draft")
    }

    func testChangesAreSavedWithinASecondWithoutBeingAsked() async throws {
        let draft = ComposerDraft(rowId: "a")
        draft.text = "one"
        draft.text = "one two"
        XCTAssertFalse(FileManager.default.fileExists(atPath: file("a").path), "coalesced, not written at once")
        try await Task.sleep(for: .milliseconds(1_400))
        XCTAssertEqual(ComposerDraft(rowId: "a").text, "one two")
    }

    func testAnEmptiedDraftLeavesNoFile() async {
        let draft = ComposerDraft(rowId: "a")
        draft.text = "x"
        await draft.saveNow()
        XCTAssertTrue(FileManager.default.fileExists(atPath: file("a").path))
        draft.text = "  "
        await draft.saveNow()
        XCTAssertFalse(FileManager.default.fileExists(atPath: file("a").path))
    }

    func testAnUnreadableDraftIsStoodInForAndNeverWritten() async throws {
        try FileManager.default.createDirectory(
            at: file("a").deletingLastPathComponent(), withIntermediateDirectories: true)
        try Data("not json".utf8).write(to: file("a"))
        let draft = ComposerDraft(rowId: "a")
        XCTAssertEqual(draft.durability, .standIn)
        XCTAssertEqual(draft.text, "")
        draft.text = "typed"
        await draft.saveNow()
        draft.text = ""
        await draft.saveNow()
        XCTAssertEqual(try Data(contentsOf: file("a")), Data("not json".utf8), "neither written nor removed")
        // Readable again, but not loaded again in this process.
        try FileManager.default.removeItem(at: file("a"))
        XCTAssertEqual(ComposerDraft(rowId: "a").durability, .standIn)
    }

    func testADraftFromANewerVersionIsStoodInFor() async throws {
        try FileManager.default.createDirectory(
            at: file("a").deletingLastPathComponent(), withIntermediateDirectories: true)
        let newer = #"{"schema_version":99,"payload":{"text":"from the future"}}"#
        try Data(newer.utf8).write(to: file("a"))
        let draft = ComposerDraft(rowId: "a")
        XCTAssertEqual(draft.durability, .standIn)
        draft.text = "typed"
        await draft.saveNow()
        XCTAssertEqual(try String(contentsOf: file("a")), newer)
    }

    func testAFailedSaveIsSaidAndTriedAgain() async throws {
        let draft = ComposerDraft(rowId: "a")
        // A directory where the file belongs makes the write fail.
        try FileManager.default.createDirectory(at: file("a"), withIntermediateDirectories: true)
        draft.text = "kept in memory"
        await draft.saveNow()
        XCTAssertEqual(draft.durability, .unsaved)
        XCTAssertEqual(draft.text, "kept in memory")
        try FileManager.default.removeItem(at: file("a"))
        draft.text = "kept in memory, then saved"
        await draft.saveNow()
        XCTAssertEqual(draft.durability, .saved)
        XCTAssertEqual(ComposerDraft(rowId: "a").text, "kept in memory, then saved")
    }

    func testAStoredDraftIsLeftOutOfBackups() async throws {
        let draft = ComposerDraft(rowId: "a")
        draft.text = "x"
        await draft.saveNow()
        let values = try file("a").resourceValues(forKeys: [.isExcludedFromBackupKey])
        XCTAssertEqual(values.isExcludedFromBackup, true)
    }

    func testASessionsDraftSurvivesTheSession() async throws {
        func session() -> ConversationSession {
            ConversationSession(
                conversationId: "row",
                api: PhoenixAPI(baseURL: URL(string: "https://phoenix.invalid")!, password: nil, allowSelfSigned: false)!,
                connectivity: ConnectivityMonitor())
        }
        let first = session()
        first.draft.text = "before going back"
        await first.draft.saveNow()
        ComposerDraft.forgetLiveDraftsForTesting()
        XCTAssertEqual(session().draft.text, "before going back")
    }

    /// Clearing local data: a row opened again starts empty, and a draft opened before
    /// never writes its contents back.
    func testClearingLocalDataRetiresOpenDrafts() async throws {
        let old = ComposerDraft.shared(rowId: "row")
        old.text = "deleted with local data"
        await old.saveNow()
        old.text = "typed just before the clear"
        ComposerDraft.retireAll()
        await DiskStore.removeAllAndWait()
        old.text = "typed after the clear"
        await old.saveNow()
        try await Task.sleep(for: .milliseconds(1_300))
        XCTAssertFalse(FileManager.default.fileExists(atPath: file("row").path), "never written again")
        let reopened = ComposerDraft.shared(rowId: "row")
        XCTAssertFalse(reopened === old)
        XCTAssertEqual(reopened.text, "")
    }

    func testAnOlderRevisionIsSupersededNotWritten() async {
        let writer = DiskStore.versionedWriter(name: "receipts", version: 1)
        let older = writer.reserveRevision()
        let newer = writer.reserveRevision()
        let newerReceipt = await writer.saveReceipt("new", revision: newer)
        let olderReceipt = await writer.saveReceipt("old", revision: older)
        XCTAssertEqual(newerReceipt, .written(revision: newer))
        XCTAssertEqual(olderReceipt, .superseded)
        XCTAssertEqual(DiskStore.loadVersioned(String.self, name: "receipts", version: 1), "new")
    }

    /// REQ-IOS-026: the relation a list, Product History or a lookup supplied is kept
    /// with its source, replaced by a newer one, and kept when a list omits the row.
    func testARelationIsKeptWithItsSource() async {
        let a = ComposerDraft.shared(rowId: "a")
        a.text = "half a thought"
        await a.saveNow()
        let empty = ComposerDraft.shared(rowId: "empty")
        ComposerDraft.supply(["a": "pc-1", "empty": "pc-1", "other": "pc-2"], source: .list)
        XCTAssertEqual(a.relation, DraftRelation(product_conversation_id: "pc-1", source: .list))
        XCTAssertEqual(empty.relation?.product_conversation_id, "pc-1", "an empty draft keeps it in memory")
        XCTAssertFalse(FileManager.default.fileExists(atPath: file("empty").path), "with no file")
        ComposerDraft.supply(["a": "pc-1"], source: .productHistory)
        XCTAssertEqual(a.relation?.source, .productHistory, "the newer one")
        ComposerDraft.supply(["b": "pc-3"], source: .list)
        XCTAssertEqual(a.relation?.product_conversation_id, "pc-1", "kept when a list omits the row")
        await a.saveNow()
        ComposerDraft.forgetLiveDraftsForTesting()
        XCTAssertEqual(ComposerDraft.shared(rowId: "a").relation,
                       DraftRelation(product_conversation_id: "pc-1", source: .productHistory))
    }

    /// A stored draft that is not open is given its relation too.
    /// A relation supplied before the row has any draft is kept for it: a draft made
    /// later starts with it, saves it and reads it back.
    func testARelationSuppliedBeforeTheDraftExistsIsKept() async {
        ComposerDraft.supply(["h": "pc-x"], source: .productHistory)
        XCTAssertNil(DiskStore.names(withPrefix: ComposerDraft.fileName(rowId: "h")).first, "no file for an empty draft")
        let draft = ComposerDraft.shared(rowId: "h")
        draft.text = "written after History loaded"
        await draft.saveNow()
        ComposerDraft.forgetLiveDraftsForTesting()
        XCTAssertEqual(ComposerDraft.shared(rowId: "h").relation,
                       DraftRelation(product_conversation_id: "pc-x", source: .productHistory))
    }

    func testARelationReachesADraftThatIsNotOpen() async {
        let a = ComposerDraft.shared(rowId: "a")
        a.text = "x"
        await a.saveNow()
        ComposerDraft.forgetLiveDraftsForTesting()
        ComposerDraft.supply(["a": "pc-1"], source: .list)
        await ComposerDraft.shared(rowId: "a").saveNow()
        ComposerDraft.forgetLiveDraftsForTesting()
        XCTAssertEqual(ComposerDraft.shared(rowId: "a").relation?.product_conversation_id, "pc-1")
    }

    /// Ember's mark is kept with the draft, and a draft saved before the mark existed
    /// reads as unmarked.
    func testTheCoordinatorMarkIsKept() async throws {
        let ember = ComposerDraft.shared(rowId: "ember")
        ember.markCoordinator()
        ember.text = "for Ember"
        await ember.saveNow()
        ComposerDraft.forgetLiveDraftsForTesting()
        XCTAssertTrue(ComposerDraft.shared(rowId: "ember").isCoordinator)
        try FileManager.default.createDirectory(at: file("old").deletingLastPathComponent(), withIntermediateDirectories: true)
        try Data(#"{"schema_version":1,"payload":{"text":"older","images":[],"highest_annotation_number":0,"annotations":[]}}"#.utf8)
            .write(to: file("old"))
        let old = ComposerDraft.shared(rowId: "old")
        XCTAssertEqual(old.durability, .saved)
        XCTAssertEqual(old.text, "older")
        XCTAssertFalse(old.isCoordinator)
        XCTAssertNil(old.relation)
    }

    /// A draft made while its relation is known starts with it, and keeps it once text
    /// is typed: the list may have loaded before the composer opened.
    func testADraftStartsWithTheRelationAlreadyKnown() async {
        ComposerDraft.knownRelation = { $0 == "a" ? DraftRelation(product_conversation_id: "pc-1", source: .list) : nil }
        defer { ComposerDraft.knownRelation = { _ in nil } }
        let a = ComposerDraft.shared(rowId: "a")
        XCTAssertEqual(a.relation?.product_conversation_id, "pc-1")
        a.text = "typed after the list loaded"
        await a.saveNow()
        ComposerDraft.forgetLiveDraftsForTesting()
        ComposerDraft.knownRelation = { _ in nil }
        XCTAssertEqual(ComposerDraft.shared(rowId: "a").relation?.product_conversation_id, "pc-1")
    }

    /// A cached response fills a missing relation and replaces no newer one.
    func testACachedResponseFillsOnlyMissingRelations() async {
        let a = ComposerDraft.shared(rowId: "a"), b = ComposerDraft.shared(rowId: "b")
        a.text = "x"
        b.text = "y"
        await a.saveNow()
        await b.saveNow()
        ComposerDraft.supply(["a": "pc-new"], source: .list)
        ComposerDraft.supply(["a": "pc-cached", "b": "pc-cached"], source: .productHistory, onlyWhereMissing: true)
        XCTAssertEqual(a.relation, DraftRelation(product_conversation_id: "pc-new", source: .list))
        XCTAssertEqual(b.relation, DraftRelation(product_conversation_id: "pc-cached", source: .productHistory))
    }

    /// Leaving the foreground saves at once a relation given to a draft no conversation
    /// shows.
    func testPendingSavesAreMadeAtOnce() async throws {
        let a = ComposerDraft.shared(rowId: "a")
        a.text = "x"
        await a.saveNow()
        ComposerDraft.forgetLiveDraftsForTesting()
        ComposerDraft.supply(["a": "pc-1"], source: .list)
        await ComposerDraft.savePending()
        let stored = try String(contentsOf: file("a"))
        XCTAssertTrue(stored.contains("pc-1"), "written before the second the save waits")
    }

    /// Permanent deletion removes the rows' drafts and every draft the server placed in the
    /// conversation; a later save of such a draft writes nothing; another conversation's
    /// draft is kept.
    func testPermanentDeletionRemovesTheConversationsDrafts() async {
        func draft(_ row: String, _ product: String?) async -> ComposerDraft {
            let draft = ComposerDraft.shared(rowId: row)
            draft.text = "text of \(row)"
            if let product { draft.supply(DraftRelation(product_conversation_id: product, source: .list)) }
            await draft.saveNow()
            return draft
        }
        let open = await draft("a", nil)
        _ = await draft("b", "pc-gone")
        _ = await draft("c", "pc-kept")
        let removed = await ComposerDraft.removeDeleted(rowIds: ["a"], productConversationId: "pc-gone")
        XCTAssertTrue(removed)
        XCTAssertFalse(FileManager.default.fileExists(atPath: file("a").path))
        XCTAssertFalse(FileManager.default.fileExists(atPath: file("b").path))
        XCTAssertTrue(FileManager.default.fileExists(atPath: file("c").path), "another conversation's draft")
        open.text = "typed after deletion"
        await open.saveNow()
        XCTAssertFalse(FileManager.default.fileExists(atPath: file("a").path), "a late save writes nothing")
        // Asked for again, as a late relation update would, a deleted row's draft is fenced.
        let again = ComposerDraft.shared(rowId: "b")
        XCTAssertTrue(again.stored.isEmpty)
        again.text = "written after deletion"
        again.supply(DraftRelation(product_conversation_id: "pc-gone", source: .list))
        await again.saveNow()
        ComposerDraft.supply(["b": "pc-gone"], source: .list)
        await ComposerDraft.savePending()
        XCTAssertFalse(FileManager.default.fileExists(atPath: file("b").path), "the row stays deleted")
        XCTAssertEqual(ComposerDraft.unsent().drafts, 1)
    }

    /// Settings names the drafts that clearing local data would lose.
    func testClearingDataNamesUnsentDrafts() {
        XCTAssertEqual(SettingsView.lost(drafts: 1, queued: false, creating: false), "1 unsent draft will be lost.")
        XCTAssertEqual(SettingsView.lost(drafts: 2, queued: true, creating: true),
                       "2 unsent drafts, unsent queued messages and a chat that is still being created will be lost.")
        XCTAssertEqual(SettingsView.lost(drafts: 0, queued: true, creating: false), "Unsent queued messages will be lost.")
        XCTAssertEqual(SettingsView.lost(drafts: 0, queued: false, creating: false), "Nothing unsent will be lost.")
        XCTAssertEqual(SettingsView.lost(drafts: 0, queued: false, creating: false, newChats: 1),
                       "A message typed in New will be lost.")
        XCTAssertEqual(SettingsView.lost(drafts: 0, queued: false, creating: false, newChats: nil),
                       "Messages typed in New this app cannot read will be lost.")
        XCTAssertEqual(SettingsView.lost(drafts: 0, unreadableDrafts: 1, queued: false, unreadableQueues: true, creating: false),
                       "1 draft this app cannot read and queued messages this app cannot read will be lost.")
    }

    /// A removal that fails is recorded and tried again at launch, so a deleted
    /// conversation's draft does not come back.
    func testAFailedRemovalIsTriedAgainAtLaunch() async throws {
        let draft = ComposerDraft.shared(rowId: "gone")
        draft.text = "of a conversation since deleted"
        await draft.saveNow()
        let folder = DiskStore.baseDirectory.appendingPathComponent("PhoenixMobile", isDirectory: true)
        try FileManager.default.setAttributes([.posixPermissions: 0o555], ofItemAtPath: folder.path)
        defer { try? FileManager.default.setAttributes([.posixPermissions: 0o755], ofItemAtPath: folder.path) }
        let removed = await ComposerDraft.removeDeleted(rowIds: ["gone"], productConversationId: nil)
        XCTAssertFalse(removed)
        XCTAssertTrue(FileManager.default.fileExists(atPath: file("gone").path))
        XCTAssertEqual(ComposerDraft.pendingRemovalsForTesting, ["gone"])
        try FileManager.default.setAttributes([.posixPermissions: 0o755], ofItemAtPath: folder.path)
        // A launch: no draft is open, and the recorded removals run. Until they have, the
        // row's draft is fenced: its file is not read back.
        ComposerDraft.forgetLiveDraftsForTesting()
        XCTAssertTrue(ComposerDraft.shared(rowId: "gone").stored.isEmpty, "fenced across a relaunch")
        await ComposerDraft.retryPendingRemovals()
        XCTAssertFalse(FileManager.default.fileExists(atPath: file("gone").path), "removed this time")
        XCTAssertTrue(ComposerDraft.pendingRemovalsForTesting.isEmpty)
    }

    /// A draft whose file this app cannot read is counted as such, not as empty: clearing
    /// local data would delete it.
    func testAnUnreadableDraftIsNamedNotTakenAsEmpty() throws {
        let folder = DiskStore.baseDirectory.appendingPathComponent("PhoenixMobile", isDirectory: true)
        try FileManager.default.createDirectory(at: folder, withIntermediateDirectories: true)
        try Data("not json".utf8).write(to: file("unreadable"))
        let unsent = ComposerDraft.unsent()
        XCTAssertEqual(unsent.drafts, 0)
        XCTAssertEqual(unsent.unreadable, 1)
        XCTAssertNotEqual(SettingsView.currentLoss(), "Nothing unsent will be lost.")
    }

    /// A first message typed in New and left there is named: clearing local data deletes it.
    func testAMessageTypedInNewIsNamed() throws {
        NewChatDraft.save(NewChatDraft(cwd: "/tmp", text: "first message"), server: "https://a.example")
        XCTAssertEqual(NewChatDraft.unsentCount(), 1)
        XCTAssertTrue(SettingsView.currentLoss().contains("typed in New"), SettingsView.currentLoss())
        NewChatDraft.save(NewChatDraft(cwd: "/tmp", text: ""), server: "https://a.example")
        XCTAssertEqual(NewChatDraft.unsentCount(), 0, "a directory alone is no message")
        // Forms this app cannot read may hold one: they are named, not taken as empty.
        let folder = DiskStore.baseDirectory.appendingPathComponent("PhoenixMobile", isDirectory: true)
        try FileManager.default.createDirectory(at: folder, withIntermediateDirectories: true)
        try Data("not json".utf8).write(to: folder.appendingPathComponent(NewChatDraft.storeName + ".json"))
        XCTAssertNil(NewChatDraft.unsentCount())
        XCTAssertTrue(SettingsView.currentLoss().contains("typed in New this app cannot read"), SettingsView.currentLoss())
        // So are forms a newer version of the app wrote.
        XCTAssertTrue(DiskStore.saveVersioned(
            ["s": NewChatDraft(cwd: "/tmp", text: "from a newer app")], name: NewChatDraft.storeName,
            version: NewChatDraft.schemaVersion + 1))
        XCTAssertNil(NewChatDraft.unsentCount())
        XCTAssertTrue(SettingsView.currentLoss().contains("typed in New this app cannot read"), SettingsView.currentLoss())
    }

    /// A creation record this app cannot read, as a newer version's, is named: clearing
    /// local data deletes it.
    func testAnUnreadableCreationRecordIsNamed() {
        XCTAssertFalse(ConversationCreation.isUnreadable, "no record")
        XCTAssertTrue(DiskStore.saveVersioned(
            NewChatDraft(cwd: "/tmp", text: "from a newer app"), name: ConversationCreation.storeName,
            version: ConversationCreation.schemaVersion + 1))
        XCTAssertFalse(ConversationCreation.isSaved)
        XCTAssertTrue(ConversationCreation.isUnreadable)
        XCTAssertTrue(SettingsView.currentLoss().localizedCaseInsensitiveContains("a chat being created that this app cannot read"),
                      SettingsView.currentLoss())
        XCTAssertEqual(SettingsView.lost(drafts: 0, queued: false, creating: false, unreadableCreation: true),
                       "A chat being created that this app cannot read will be lost.")
    }
}
