import Network
import XCTest

@testable import PhoenixMobile

/// Aggregate reconciliation against a local HTTP server (REQ-IOS-005): a row
/// id standing in for a missing ProductConversation identity is never read as
/// a removed ProductConversation.
@MainActor
final class ReconciliationIdentityTests: XCTestCase {
    private var server: StubServer!

    override func setUp() async throws {
        DiskStore.baseDirectory = FileManager.default.temporaryDirectory
            .appendingPathComponent("phoenix-reconciliation-identity-\(UUID().uuidString)")
        UserDefaults.standard.removeObject(forKey: "phoenix.coordinatorConversationId")
        // Another suite may have left a server behind.
        UserDefaults.standard.removeObject(forKey: "phoenix.serverURL")
        server = try await StubServer.start()
    }

    override func tearDown() async throws {
        server.stop()
        UserDefaults.standard.removeObject(forKey: "phoenix.serverURL")
    }

    /// The host's own network would otherwise report over the test: a path change on
    /// the machine abandons the client's connections and starts reconciliation over.
    private func makeModel() -> AppModel {
        let model = AppModel()
        model.connectivity.stopObservingForTesting()
        return model
    }

    private func row(
        _ id: String, product: String? = nil, state: String? = nil
    ) throws -> Conversation {
        var conversation = try JSONDecoder().decode(
            Conversation.self, from: Data(#"{"id":"\#(id)"}"#.utf8))
        conversation.product_conversation_id = product
        conversation.state = state.map { .object(["type": .string($0)]) }
        return conversation
    }

    private func queue(_ text: String, in model: AppModel, row: String) async throws {
        // A session needs a client; this one never reaches a server.
        if model.serverURLString.isEmpty { model.installAPIForTesting() }
        let session = try XCTUnwrap(model.session(for: row))
        _ = await session.outbox.enqueue(text: text)
        XCTAssertEqual(Outbox.storedContents(conversationId: row), .hasVisibleEntries)
    }

    /// Runs the production reconciliation once the list names `products`.
    private func reconcile(_ model: AppModel, products: [(id: String, row: String, root: String)]) async {
        server.products = products
        model.serverURLString = server.url
        let before = server.listRequests
        for _ in 0..<200 where server.listRequests == before {
            try? await Task.sleep(for: .milliseconds(25))
        }
        XCTAssertGreaterThan(
            server.listRequests, before,
            """
            the list stream never sent the list; online \(model.connectivity.isOnline), \
            events task \(model.aggregateEventStreamOwnedForTesting), \
            reconciling \(model.aggregateReconciliationId != nil), \
            reconciliations started \(model.aggregateReconciliationStartsForTesting), client \(model.isConfigured), \
            server \(model.serverURLString)
            """)
        try? await Task.sleep(for: .milliseconds(500))
        model.backgrounded()
    }

    private func assertKept(
        _ model: AppModel, row: String, product: String, file: StaticString = #filePath, line: UInt = #line
    ) {
        XCTAssertEqual(
            Outbox.storedContents(conversationId: row), .hasVisibleEntries, file: file, line: line)
        XCTAssertFalse(model.deletedProductHistoryIds.contains(row), file: file, line: line)
        XCTAssertFalse(model.deletedProductHistoryIds.contains(product), file: file, line: line)
        XCTAssertEqual(model.session(for: row)?.isHardDeleted, false, file: file, line: line)
        XCTAssertEqual(
            model.listStore.conversations.map(\.aggregateIdentity), [product], file: file, line: line)
    }

    func testCreatedIdleRowKeepsItsQueue() async throws {
        let model = makeModel()
        model.listStore.upsert(try row("X", state: "idle"))
        try await queue("queued words", in: model, row: "X")
        await reconcile(model, products: [("product-X", "X", "X")])
        assertKept(model, row: "X", product: "product-X")
    }

    func testRowThatLeftProvisioningKeepsItsQueue() async throws {
        let model = makeModel()
        model.listStore.upsert(try row("X", state: "provisioning"))
        model.listStore.upsert(try row("X", state: "idle"))
        try await queue("queued words", in: model, row: "X")
        await reconcile(model, products: [("product-X", "X", "X")])
        assertKept(model, row: "X", product: "product-X")
    }

    func testProvisioningRowThatTheListNamesIsListedOnceAndKeepsItsQueue() async throws {
        let model = makeModel()
        model.listStore.upsert(try row("X", state: "provisioning"))
        try await queue("queued words", in: model, row: "X")
        await reconcile(model, products: [("product-X", "X", "X")])
        assertKept(model, row: "X", product: "product-X")
    }

    func testStampedStandInKeepsItsQueue() async throws {
        let model = makeModel()
        model.listStore.upsert(try row("X", product: "X", state: "idle"))
        try await queue("queued words", in: model, row: "X")
        await reconcile(model, products: [("product-X", "X", "X")])
        assertKept(model, row: "X", product: "product-X")
    }

    func testLiveUpdateDoesNotStampAStandIn() async throws {
        let model = makeModel()
        model.installAPIForTesting()
        let created = try row("X", state: "idle")
        model.listStore.upsert(created)
        let merged = model.integrateBackgroundConversationUpdate(existing: created, update: created)
        XCTAssertNil(merged.product_conversation_id)
        let session = try XCTUnwrap(model.session(for: "X"))
        session.receive(.initSnapshot(.init(
            conversation: created, messages: [], agentWorking: false, presentationMode: "idle",
            lastSequenceId: 1, pendingAnchorSequenceId: 1, pendingEvents: [],
            pendingTruncated: false)))
        XCTAssertNil(model.listStore.conversations.first?.product_conversation_id)
    }

    func testStandInFromRelaunchedCacheKeepsItsQueue() async throws {
        for product in [nil, "X"] as [String?] {
            DiskStore.baseDirectory = FileManager.default.temporaryDirectory
                .appendingPathComponent("phoenix-reconciliation-relaunch-\(UUID().uuidString)")
            let first = makeModel()
            first.listStore.upsert(try row("X", product: product, state: "idle"))
            first.installAPIForTesting()
            try await queue("queued words", in: first, row: "X")
            try await Task.sleep(for: .milliseconds(300))

            UserDefaults.standard.removeObject(forKey: "phoenix.serverURL")
            let model = makeModel()
            XCTAssertEqual(model.listStore.conversations.map(\.id), ["X"])
            await reconcile(model, products: [("product-X", "X", "X")])
            assertKept(model, row: "X", product: "product-X")
        }
    }

    func testStandInThatContinuedIntoAnotherRowKeepsItsQueue() async throws {
        let model = makeModel()
        model.listStore.upsert(try row("X", state: "idle"))
        try await queue("queued words", in: model, row: "X")
        await reconcile(model, products: [("product-X", "Y", "X")])
        assertKept(model, row: "X", product: "product-X")
    }

    func testStandInTheServerDoesNotNameKeepsItsQueue() async throws {
        let model = makeModel()
        model.listStore.upsert(try row("X", state: "idle"))
        try await queue("queued words", in: model, row: "X")
        await reconcile(model, products: [])
        XCTAssertEqual(Outbox.storedContents(conversationId: "X"), .hasVisibleEntries)
        XCTAssertFalse(model.deletedProductHistoryIds.contains("X"))
    }

    func testMigratedRootWhoseIdentityEqualsItsRowIsKeptWhileListed() async throws {
        let model = makeModel()
        await reconcile(model, products: [("R", "R", "R")])
        model.foregrounded()
        try await queue("queued words", in: model, row: "R")
        await reconcile(model, products: [("R", "R", "R")])
        assertKept(model, row: "R", product: "R")
    }

    func testMigratedRootIsRemovedOnceTheServerDeletesIt() async throws {
        let model = makeModel()
        await reconcile(model, products: [("R", "R", "R")])
        model.foregrounded()
        try await queue("queued words", in: model, row: "R")
        await reconcile(model, products: [])
        XCTAssertEqual(Outbox.storedContents(conversationId: "R"), .empty)
        XCTAssertTrue(model.deletedProductHistoryIds.contains("R"))
    }

    func testMigratedRootDeletedWhileTheAppWasClosedIsRemovedAfterRelaunch() async throws {
        let first = makeModel()
        await reconcile(first, products: [("R", "R", "R")])
        try await queue("queued words", in: first, row: "R")
        try await Task.sleep(for: .milliseconds(300))

        UserDefaults.standard.removeObject(forKey: "phoenix.serverURL")
        let model = makeModel()
        await reconcile(model, products: [])
        XCTAssertEqual(Outbox.storedContents(conversationId: "R"), .empty)
    }

    func testRowUpsertedAfterTheListNamedItJoinsThatConversation() async throws {
        let model = makeModel()
        await reconcile(model, products: [("product-X", "X", "X")])
        model.listStore.upsert(try row("X", state: "idle"))
        XCTAssertEqual(model.listStore.conversations.map(\.aggregateIdentity), ["product-X"])
        await reconcileContinued(model)
        model.listStore.upsert(try row("X", state: "idle"))
        XCTAssertEqual(model.listStore.conversations.map(\.id), ["Y"])
    }

    private func reconcileContinued(_ model: AppModel) async {
        model.foregrounded()
        await reconcile(model, products: [("product-X", "Y", "X")])
    }

    /// A list from the stream can be older than one read since: a conversation it
    /// lacks is removed only once the server answers that it has none.
    func testAConversationTheServerStillHasIsNotRemoved() async throws {
        let model = makeModel()
        await reconcile(model, products: [("product-A", "A", "A"), ("product-B", "B", "B")])
        model.foregrounded()
        try await queue("kept", in: model, row: "A")
        server.existing = ["product-A"]
        await reconcile(model, products: [("product-B", "B", "B")])
        XCTAssertEqual(Outbox.storedContents(conversationId: "A"), .hasVisibleEntries)
        XCTAssertFalse(model.deletedProductHistoryIds.contains("product-A"))
    }

    /// REQ-IOS-026: a list that names a row with a draft gives the draft its relation.
    func testAListGivesADraftItsRelation() async throws {
        let model = makeModel()
        let draft = ComposerDraft.shared(rowId: "Y")
        draft.text = "kept with its conversation"
        await draft.saveNow()
        await reconcile(model, products: [(id: "product-Y", row: "Y", root: "Y")])
        XCTAssertEqual(draft.relation, DraftRelation(product_conversation_id: "product-Y", source: .list))
    }

    /// REQ-IOS-026: a draft with no relation is looked up by its row id once a list is
    /// applied; a row the server does not have, and Ember's draft, are left as they are.
    func testADraftWithoutARelationIsLookedUpByItsRow() async throws {
        let model = makeModel()
        func draft(_ row: String) async -> ComposerDraft {
            let draft = ComposerDraft.shared(rowId: row)
            draft.text = "text of \(row)"
            await draft.saveNow()
            return draft
        }
        let unplaced = await draft("Z")
        let missing = await draft("W")
        let ember = await draft("E")
        ember.markCoordinator()
        server.existing = ["Z", "E"]
        await reconcile(model, products: [("product-B", "B", "B")])
        for _ in 0..<80 where unplaced.relation == nil { try? await Task.sleep(for: .milliseconds(25)) }
        XCTAssertEqual(unplaced.relation, DraftRelation(product_conversation_id: "pc-1", source: .lookup), "the server's answer")
        XCTAssertNil(missing.relation, "not found: nothing changes")
        XCTAssertNil(ember.relation, "Ember's draft is never looked up")
        XCTAssertEqual(ComposerDraft.rowsWithoutRelation(), ["W"], "left to look up")
    }

    /// REQ-IOS-026: after a relaunch, a row known only by its stored queue (its draft was
    /// sent, so it has no file) is looked up too, and its queue shown with the others.
    func testARowKnownOnlyByItsQueueIsLookedUp() async throws {
        let model = makeModel()
        let queue = Outbox(conversationId: "Q")
        _ = await queue.enqueue(text: "still to send from Q")
        ComposerDraft.forgetLiveDraftsForTesting()
        XCTAssertEqual(AppModel.storedQueueRows(), ["Q"])
        XCTAssertFalse(ComposerDraft.knowsRelation(rowId: "Q"))
        server.existing = ["Q"]
        await reconcile(model, products: [("product-B", "B", "B")])
        for _ in 0..<80 where !ComposerDraft.knowsRelation(rowId: "Q") { try? await Task.sleep(for: .milliseconds(25)) }
        XCTAssertTrue(ComposerDraft.rows(in: "pc-1").contains("Q"), "placed by the lookup")
        XCTAssertEqual(model.otherQueuedRows(of: "pc-1", excluding: "A").rows.map(\.rowId), ["Q"], "its queue is shown")
    }

    /// A lookup that found nothing is tried again when a conversation opens, as every
    /// opening of one does, not only the first.
    func testALookupIsTriedAgainWhenAConversationOpens() async throws {
        let model = makeModel()
        let draft = ComposerDraft.shared(rowId: "Z")
        draft.text = "placed later"
        await draft.saveNow()
        await reconcile(model, products: [("product-B", "B", "B")])
        try? await Task.sleep(for: .milliseconds(500))
        XCTAssertNil(draft.relation, "not found the first time")
        server.existing = ["Z"]
        model.lookUpDraftRelations()
        for _ in 0..<80 where draft.relation == nil { try? await Task.sleep(for: .milliseconds(25)) }
        XCTAssertEqual(draft.relation?.source, .lookup)
    }

    /// REQ-IOS-026: a row known only by its draft's relation keeps its queue shown once
    /// the draft is emptied, as by sending it.
    func testARowsQueueIsFoundAfterItsDraftIsEmptied() async throws {
        let model = makeModel()
        model.installAPIForTesting()
        let draft = ComposerDraft.shared(rowId: "B")
        draft.text = "sent from B"
        draft.supply(DraftRelation(product_conversation_id: "product-P", source: .list))
        await draft.saveNow()
        let stored = Outbox(conversationId: "B")
        _ = await stored.enqueue(text: "queued on B")
        draft.text = ""
        await draft.saveNow()
        XCTAssertTrue(ComposerDraft.others(in: "product-P", excluding: "A").isEmpty, "no draft block")
        XCTAssertEqual(model.otherQueuedRows(of: "product-P", excluding: "A").rows.map(\.rowId), ["B"], "its queue still is")
        // Also when the relation was supplied before the row had a draft.
        ComposerDraft.supply(["C": "product-P"], source: .list)
        let other = Outbox(conversationId: "C")
        _ = await other.enqueue(text: "queued on C")
        XCTAssertEqual(model.otherQueuedRows(of: "product-P", excluding: "A").rows.map(\.rowId), ["B", "C"])
    }

    /// REQ-IOS-026, REQ-IOS-002: an entry whose message History has loaded for its own row
    /// is not shown queued; a message of the same id under another row does not count.
    func testAQueuedEntryDeliveredInHistoryIsNotShown() async throws {
        let outbox = Outbox(conversationId: "B")
        let first = await outbox.enqueue(text: "delivered")
        let second = await outbox.enqueue(text: "still waiting")
        let delivered = try XCTUnwrap(first)
        let waiting = try XCTUnwrap(second)
        func segment(_ row: String, _ ordinal: Int64, _ ids: [String]) -> ProductConversationSegment {
            ProductConversationSegment(
                segment_ordinal: ordinal, transcript_row_id: row, slug: nil, title: nil,
                messages: ids.enumerated().map { index, id in
                    Message(message_id: id, conversation_id: row, sequence_id: Int64(index), message_type: "user",
                            content: .object(["text": .string("x")]), display_data: nil, created_at: "2025-01-02T03:04:05Z")
                },
                handoff: nil)
        }
        let history = [segment("B", 0, ["B:\(delivered.localId)"]), segment("C", 1, [waiting.localId])]
        XCTAssertEqual(AppModel.undelivered([delivered, waiting], row: "B", history: history).map(\.text), ["still waiting"])
        XCTAssertEqual(AppModel.undelivered([delivered, waiting], row: "B", history: []).count, 2, "no history, all shown")
    }

    /// REQ-IOS-026: an entry made from a draft's submission is shown once, in the draft's
    /// block, with its state: withheld while the draft holds the submission.
    func testAnEntryFromASubmissionKeepsItsStateInTheDraftsBlock() async throws {
        let draft = ComposerDraft.shared(rowId: "B")
        draft.text = "to send"
        draft.supply(DraftRelation(product_conversation_id: "product-P", source: .list))
        await draft.saveNow()
        _ = await draft.recordSubmission(localId: "l-1")
        let outbox = Outbox(conversationId: "B")
        let queuedDurably = await outbox.enqueueDurably(localId: "l-1", text: "to send", images: [], fromRecordedDraft: true)
        XCTAssertTrue(queuedDurably)
        let another = await outbox.enqueue(text: "another")
        let other = try XCTUnwrap(another)
        let queued = AppModel.QueuedRows(rows: [.init(rowId: "B", entries: outbox.visibleEntries)])
        let items = OtherDrafts.items(drafts: [draft], queued: queued)
        XCTAssertEqual(items.map(\.id), ["draft:B", "entry:" + other.localId], "the submission's entry once")
        guard case .draft(_, let entry) = items.first else { return XCTFail("the draft first") }
        let shown = try XCTUnwrap(entry, "the entry goes with the draft's block")
        XCTAssertEqual(ReadOnlyDraftBlock.status(shown, draft: draft), "Waiting to finish saving this send")
    }

    /// REQ-IOS-026: the queued sends of a conversation's other rows are found by the rows
    /// its drafts name, read from their stored queues without opening any row; a queue
    /// that cannot be read is named.
    func testOtherRowsQueuedSendsAreFoundWithoutOpeningThem() async throws {
        let model = makeModel()
        model.installAPIForTesting()
        for row in ["B", "C"] {
            let draft = ComposerDraft.shared(rowId: row)
            draft.text = "draft of \(row)"
            draft.supply(DraftRelation(product_conversation_id: "product-P", source: .list))
            await draft.saveNow()
        }
        let stored = Outbox(conversationId: "B")
        _ = await stored.enqueue(text: "waiting on B")
        let folder = DiskStore.baseDirectory.appendingPathComponent("PhoenixMobile", isDirectory: true)
        try FileManager.default.createDirectory(at: folder, withIntermediateDirectories: true)
        try Data("not json".utf8).write(to: folder.appendingPathComponent("outbox-C.json"))
        let sessionsBefore = model.sessionCountForTesting
        let queued = model.otherQueuedRows(of: "product-P", excluding: "A")
        XCTAssertEqual(queued.rows.map(\.rowId), ["B"])
        XCTAssertEqual(queued.rows.first?.entries.map(\.text), ["waiting on B"])
        XCTAssertEqual(queued.unreadable, ["C"])
        // A session is what loads a row's transcript and talks to the server for it.
        XCTAssertEqual(model.sessionCountForTesting, sessionsBefore, "no row is opened to list its queue")
        XCTAssertTrue(model.otherQueuedRows(of: "product-P", excluding: "B").rows.isEmpty, "the open row's own queue is its own")
        // Opened, an unreadable queue is still named, not shown as empty.
        _ = model.session(for: "C")
        XCTAssertEqual(model.otherQueuedRows(of: "product-P", excluding: "A").unreadable, ["C"])
        // A queue change is announced, so a view showing it reads it again.
        let before = DraftRelations.shared.version
        _ = await stored.enqueue(text: "and another")
        XCTAssertGreaterThan(DraftRelations.shared.version, before)
        let items = OtherDrafts.items(drafts: ComposerDraft.others(in: "product-P", excluding: "A"), queued: queued)
        XCTAssertEqual(items.map(\.id), ["draft:B", "draft:C", "entry:" + queued.rows[0].entries[0].localId, "unreadable"])
        // Why an entry waits is known from its row's draft, the row not opened.
        let held = ComposerDraft.shared(rowId: "B")
        let recorded = await held.recordSubmission(localId: queued.rows[0].entries[0].localId)
        XCTAssertEqual(recorded, .recorded)
        XCTAssertEqual(model.withheldReason(row: "B", entry: queued.rows[0].entries[0]), "Waiting to finish saving this send")
        // And the entry it came from shows once, in the draft's block.
        XCTAssertFalse(OtherDrafts.items(drafts: ComposerDraft.others(in: "product-P", excluding: "A"), queued: queued).contains { $0.id.hasPrefix("entry:") })
    }

    func testOrdinaryDeletedConversationIsStillRemoved() async throws {
        let model = makeModel()
        await reconcile(model, products: [("product-A", "A", "A"), ("product-B", "B", "B")])
        model.foregrounded()
        try await queue("deleted", in: model, row: "A")
        try await queue("kept", in: model, row: "B")
        await reconcile(model, products: [("product-B", "B", "B")])
        XCTAssertEqual(Outbox.storedContents(conversationId: "A"), .empty)
        assertKept(model, row: "B", product: "product-B")
    }

    /// REQ-IOS-026: a conversation deleted after the list forgot it is found by its row's
    /// draft relation, and every draft placed in it goes.
    @MainActor
    func testADeletionTheListForgotIsFoundByTheDraftsRelation() async throws {
        let model = makeModel()
        for row in ["A", "B"] {
            let draft = ComposerDraft.shared(rowId: row)
            draft.text = "draft of \(row)"
            draft.supply(DraftRelation(product_conversation_id: "product-P", source: .list))
            await draft.saveNow()
        }
        let kept = ComposerDraft.shared(rowId: "C")
        kept.text = "another conversation's"
        kept.supply(DraftRelation(product_conversation_id: "product-Q", source: .list))
        await kept.saveNow()
        model.handleHardDeletedForTesting("A", aggregateIdentity: nil)
        for _ in 0..<80 where ComposerDraft.pendingRemovalsForTesting.isEmpty == false {
            try? await Task.sleep(for: .milliseconds(25))
        }
        ComposerDraft.forgetLiveDraftsForTesting()
        XCTAssertTrue(ComposerDraft.shared(rowId: "B").stored.isEmpty, "the other row's draft went too")
        XCTAssertEqual(ComposerDraft.shared(rowId: "C").text, "another conversation's")
    }

    /// A conversation_update on an open conversation reaches its list row and the
    /// list's cache; the row keeps the list's title (REQ-IOS-005).
    func testOpenConversationUpdateReachesListRowAndCache() async throws {
        let model = makeModel()
        var listed = try row("X", product: "product-X", state: "idle")
        listed.title = "Listed title"
        listed.cwd = "/repo"
        listed.branch_name = "main"
        model.listStore.upsert(listed)
        model.installAPIForTesting()
        let session = try XCTUnwrap(model.session(for: "X"))
        session.receive(.initSnapshot(.init(
            conversation: listed, messages: [], agentWorking: false, presentationMode: "idle",
            lastSequenceId: 1, pendingAnchorSequenceId: 1, pendingEvents: [],
            pendingTruncated: false)))

        session.receive(.conversationUpdate(seq: 2, conversation: .object([
            "cwd": .string("/repo/.worktrees/task"),
            "branch_name": .string("task-branch"),
            "title": .string("Session title"),
        ])))

        let updated = try XCTUnwrap(model.listStore.conversations.first)
        XCTAssertEqual(updated.cwd, "/repo/.worktrees/task")
        XCTAssertEqual(updated.branch_name, "task-branch")
        XCTAssertEqual(updated.title, "Listed title")
        XCTAssertEqual(updated.product_conversation_id, "product-X")

        UserDefaults.standard.removeObject(forKey: "phoenix.serverURL")
        let relaunched = makeModel()
        relaunched.connectivity.setOnlineForTesting(false)
        let cached = try XCTUnwrap(relaunched.listStore.conversations.first)
        XCTAssertEqual(cached.cwd, "/repo/.worktrees/task")
        XCTAssertEqual(cached.branch_name, "task-branch")
    }
}

/// Answers the list stream with the product list, and closes it; a conversation
/// that is not in `existing` as not found; every other request as unavailable.
private final class StubServer: @unchecked Sendable {
    private let listener: NWListener
    private let queue = DispatchQueue(label: "stub-server")
    private let lock = NSLock()
    private var storedProducts: [(id: String, row: String, root: String)] = []
    private var storedRequests = 0
    private var storedExisting: Set<String> = []

    var existing: Set<String> {
        get { lock.withLock { storedExisting } }
        set { lock.withLock { storedExisting = newValue } }
    }

    var products: [(id: String, row: String, root: String)] {
        get { lock.withLock { storedProducts } }
        set { lock.withLock { storedProducts = newValue } }
    }

    var listRequests: Int { lock.withLock { storedRequests } }
    /// On 127.0.0.1, where the listener is: the name localhost is tried on [::1] first, and
    /// anything listening there at this port would answer in its place. Setting a
    /// model's server URL rebuilds its client whether or not the URL changed.
    var url: String { "http://127.0.0.1:\(listener.port!.rawValue)" }

    private init(listener: NWListener) { self.listener = listener }

    static func start() async throws -> StubServer {
        let server = StubServer(listener: try loopbackListener())
        server.listener.newConnectionHandler = { [weak server] in server?.serve($0) }
        await withCheckedContinuation { (ready: CheckedContinuation<Void, Never>) in
            server.listener.stateUpdateHandler = { state in
                if case .ready = state {
                    server.listener.stateUpdateHandler = nil
                    ready.resume()
                }
            }
            server.listener.start(queue: server.queue)
        }
        return server
    }

    func stop() { listener.cancel() }

    private func serve(_ connection: NWConnection) {
        connection.start(queue: queue)
        connection.receive(minimumIncompleteLength: 1, maximumLength: 65_536) { [weak self] data, _, _, _ in
            guard let self, let data else { return connection.cancel() }
            let line = String(decoding: data, as: UTF8.self).components(separatedBy: "\r\n")[0]
            let isList = line.hasPrefix("GET /api/product-conversations/events HTTP")
            let product = line.hasPrefix("GET /api/product-conversations/") && !isList
                ? line.dropFirst("GET /api/product-conversations/".count).prefix { $0 != "?" && $0 != " " }
                : nil
            if let product {
                let body = self.existing.contains(String(product)) ? Self.snapshot : "{}"
                let status = self.existing.contains(String(product)) ? "200 OK" : "404 Not Found"
                let response = "HTTP/1.1 \(status)\r\nContent-Type: application/json\r\n"
                    + "Content-Length: \(body.utf8.count)\r\nConnection: close\r\n\r\n\(body)"
                return connection.send(content: Data(response.utf8), completion: .contentProcessed { _ in
                    connection.cancel()
                })
            }
            let response = isList
                ? "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n"
                    + "event: product_conversations_snapshot\ndata: {\"sequence_id\":1,\"list\":\(self.listBody())}\n\n"
                : "HTTP/1.1 503 Service Unavailable\r\nContent-Type: application/json\r\n"
                    + "Content-Length: 2\r\nConnection: close\r\n\r\n{}"
            connection.send(content: Data(response.utf8), completion: .contentProcessed { _ in
                if isList { self.lock.withLock { self.storedRequests += 1 } }
                connection.cancel()
            })
        }
    }

    private static let snapshot = #"{"product_conversation_id":"pc-1","close":null,"canonical_route":"/product-conversations/pc-1","requested_transcript_row_id":"latest-1","canonical_root":{"transcript_row_id":"root-1","slug":"root-1","title":"Root"},"ordinary_lifecycle":"open","latest_transcript_row_id":"latest-1","writable_transcript_row_id":"latest-1","updated_at":"2025-01-02T03:04:05Z","presentation":{"kind":"state","display_name":"Root","presentation_mode":"idle"},"work_identity":null,"source":null,"chain_qa_compatibility":null,"latest_opening":{"status":"none"},"segments":[{"segment_ordinal":0,"transcript_row_id":"latest-1","slug":"root-1","title":"Root","messages":[],"handoff":null}],"before":null,"has_older":false}"#

    private func listBody() -> String {
        let rows = products.map { product in
            """
            {"product_conversation_id":"\(product.id)","canonical_route":"/product-conversations/\(product.id)",\
            "canonical_root":{"transcript_row_id":"\(product.root)","slug":null,"title":"T"},\
            "lifecycle":{"state":"open","close_action":{"availability":"available"}},\
            "latest_transcript_row_id":"\(product.row)","updated_at":"2025-01-02T03:04:05Z",\
            "presentation":{"kind":"state","display_name":"T","presentation_mode":"idle"},\
            "read_state":{"state":"read"},"cached_pr":null}
            """
        }
        return "{\"product_conversations\":[\(rows.joined(separator: ","))],\"coordinator\":null}"
    }
}

/// A listener on 127.0.0.1, where the test's client connects: a port free there, so
/// that a listener left from an earlier test on another address family cannot answer.
private func loopbackListener() throws -> NWListener {
    let parameters = NWParameters.tcp
    parameters.requiredLocalEndpoint = NWEndpoint.hostPort(host: "127.0.0.1", port: .any)
    return try NWListener(using: parameters)
}
