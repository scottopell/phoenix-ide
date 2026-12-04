import XCTest

@testable import PhoenixMobile

final class ConversationListStoreTests: XCTestCase {
    private struct LegacyCache: Codable {
        var conversations: [Conversation]
        var lastRefreshed: Date
    }

    private func conversation(
        id: String,
        aggregateId: String? = nil,
        title: String,
        archived: Bool = false,
        state: [String: Any]? = nil
    ) throws -> Conversation {
        var json: [String: Any] = [
            "id": id,
            "slug": id,
            "title": title,
            "archived": archived,
        ]
        json["product_conversation_id"] = aggregateId
        json["state"] = state
        let data = try JSONSerialization.data(withJSONObject: json)
        return try JSONDecoder().decode(Conversation.self, from: data)
    }

    func testRefreshMergePreservesOnlyRowsUpsertedDuringRequest() throws {
        let merged = ConversationListStore.merging(
            [
                try conversation(id: "one", title: "stale"),
                try conversation(id: "two", title: "fresh"),
            ],
            preserving: [
                "one": try conversation(id: "one", title: "SSE update"),
                "three": try conversation(id: "three", title: "new conversation"),
            ])
        let byId = Dictionary(uniqueKeysWithValues: merged.map { ($0.id, $0) })

        XCTAssertEqual(byId["one"]?.title, "SSE update")
        XCTAssertEqual(byId["two"]?.title, "fresh")
        XCTAssertEqual(byId["three"]?.title, "new conversation")
    }

    func testRefreshMergeKeysRowsByAggregateIdentity() throws {
        let merged = ConversationListStore.merging(
            [
                try conversation(id: "root-a", aggregateId: "pc-1", title: "root"),
                try conversation(id: "other", aggregateId: "pc-2", title: "other"),
            ],
            preserving: [
                "pc-1": try conversation(id: "latest-a", aggregateId: "pc-1", title: "latest")
            ])
        let byAggregate = Dictionary(uniqueKeysWithValues: merged.map { ($0.aggregateIdentity, $0) })

        XCTAssertEqual(merged.count, 2)
        XCTAssertEqual(byAggregate["pc-1"]?.id, "latest-a")
        XCTAssertEqual(byAggregate["pc-1"]?.title, "latest")
        XCTAssertEqual(byAggregate["pc-2"]?.id, "other")
    }
    func testRefreshMergeCannotResurrectArchivedRows() throws {
        let merged = ConversationListStore.merging(
            [
                try conversation(id: "fresh-archived", aggregateId: "pc-archived", title: "old", archived: true),
                try conversation(id: "removed-during-refresh", aggregateId: "pc-removed", title: "old"),
                try conversation(id: "active", aggregateId: "pc-active", title: "active"),
            ],
            preserving: [
                "pushed-archived": try conversation(
                    id: "pushed-archived", aggregateId: "pc-pushed-archived", title: "archived", archived: true),
                "pc-removed": try conversation(
                    id: "removed-during-refresh", aggregateId: "pc-removed", title: "newer update"),
            ],
            excluding: ["pc-removed"])

        XCTAssertEqual(
            Set(merged.map(\.aggregateIdentity)),
            ["pc-active", "pc-archived", "pc-pushed-archived"])
    }

    @MainActor
    func testExternalRefreshRemovesUnconfirmedTypedProvisioningShell() throws {
        DiskStore.baseDirectory = FileManager.default.temporaryDirectory
            .appendingPathComponent("phoenix-list-tests-\(UUID().uuidString)")
        let store = ConversationListStore()
        store.upsert(try conversation(
            id: "shell",
            aggregateId: "pc-shell",
            title: "Creating",
            state: ["type": "provisioning", "job_id": "job-shell"]))
        let token = store.externalRefreshToken()

        XCTAssertTrue(store.applyExternal(
            [try conversation(id: "ready", aggregateId: "pc-ready", title: "Ready")],
            startedAt: token))

        XCTAssertEqual(
            Set(store.conversations.map(\.aggregateIdentity)),
            ["pc-ready"])
    }

    func testRefreshBoundaryPreservesOnlyProvisioningShellsMissingFromFreshList() throws {
        let provisioning = try conversation(
            id: "shell",
            aggregateId: "pc-shell",
            title: "Creating",
            state: ["type": "provisioning", "job_id": "job-shell"])
        let staleReady = try conversation(id: "stale", aggregateId: "pc-stale", title: "Stale")
        let freshReady = try conversation(id: "ready", aggregateId: "pc-ready", title: "Ready")

        let preserved = ConversationListStore.preservingMissing(
            [
                provisioning.aggregateIdentity: provisioning,
                staleReady.aggregateIdentity: staleReady,
            ],
            in: [freshReady])
        let merged = ConversationListStore.merging([freshReady], preserving: preserved)

        XCTAssertEqual(Set(merged.map(\.aggregateIdentity)), ["pc-shell", "pc-ready"])
    }

    @MainActor
    func testExternalRefreshCannotOverwriteAnInterveningUpsert() throws {
        DiskStore.baseDirectory = FileManager.default.temporaryDirectory
            .appendingPathComponent("phoenix-list-tests-\(UUID().uuidString)")
        let store = ConversationListStore()
        let token = store.externalRefreshToken()
        store.upsert(try conversation(id: "one", title: "SSE update"))

        XCTAssertFalse(store.applyExternal(
            [try conversation(id: "one", title: "stale response")], startedAt: token))
        XCTAssertEqual(store.conversations.first?.title, "SSE update")
    }

    @MainActor
    func testAListReadBeforeAnAppliedListCannotReplaceIt() throws {
        DiskStore.baseDirectory = FileManager.default.temporaryDirectory
            .appendingPathComponent("phoenix-list-tests-\(UUID().uuidString)")
        let store = ConversationListStore()
        let token = store.externalRefreshToken()
        XCTAssertTrue(store.applyExternal(
            [try conversation(id: "one", title: "stream")],
            startedAt: store.externalRefreshToken(),
            supersedingRefresh: true))
        XCTAssertFalse(store.applyExternal(
            [try conversation(id: "one", title: "older read")], startedAt: token))
        XCTAssertEqual(store.conversations.first?.title, "stream")
    }

    /// An open conversation that is busy would otherwise keep every list out.
    @MainActor
    func testALiveUpdateOfAListedRowDoesNotMakeAListStale() throws {
        DiskStore.baseDirectory = FileManager.default.temporaryDirectory
            .appendingPathComponent("phoenix-list-tests-\(UUID().uuidString)")
        let store = ConversationListStore()
        func row(
            _ mode: String, _ id: String = "one", title: String = "t", archived: Bool = false
        ) throws -> Conversation {
            var row = try conversation(id: id, aggregateId: "pc-1", title: title, archived: archived)
            row.presentation_mode = mode
            return row
        }
        func mode() -> String? { store.conversations.first { $0.id == "one" }?.presentation_mode }
        XCTAssertTrue(store.applyExternal([try row("listed")], startedAt: store.externalRefreshToken()))

        var token = store.externalRefreshToken()
        store.upsert(try row("live"))
        let other = try conversation(id: "two", aggregateId: "pc-2", title: "new")
        var listed = try row("stale", title: "renamed")
        listed.product_close_action = .available
        XCTAssertTrue(store.applyExternal([listed, other], startedAt: token))
        XCTAssertEqual(mode(), "live")
        XCTAssertEqual(store.conversations.count, 2)
        // What is the list's, the list has.
        let kept = try XCTUnwrap(store.conversations.first { $0.id == "one" })
        XCTAssertEqual(kept.title, "renamed")
        XCTAssertEqual(kept.product_close_action, .available)

        // And nothing more comes: the next list, and every later one, is newer.
        for next in ["newer", "newest"] {
            XCTAssertTrue(store.applyExternal([try row(next), other], startedAt: store.externalRefreshToken()))
            XCTAssertEqual(mode(), next)
        }

        // A list that has the row closed, continued or not at all is read again.
        for list in [[try row("x", archived: true)], [try row("x", "next")], [other]] {
            token = store.externalRefreshToken()
            store.upsert(try row("live"))
            XCTAssertFalse(store.applyExternal(list, startedAt: token))
        }
    }

    /// Ember's row is in no list, and Ember can be busy.
    @MainActor
    func testEmbersUpdatesDoNotMakeAListStale() throws {
        DiskStore.baseDirectory = FileManager.default.temporaryDirectory
            .appendingPathComponent("phoenix-list-tests-\(UUID().uuidString)")
        let store = ConversationListStore()
        let one = try conversation(id: "one", aggregateId: "pc-1", title: "one")
        var ember = try conversation(id: "ember", title: "Ember")
        ember.runtime_role = "coordinator"
        for mode in ["working", "idle", "working"] {
            let token = store.externalRefreshToken()
            ember.presentation_mode = mode
            store.upsert(ember)
            XCTAssertTrue(store.applyExternal([one], startedAt: token), mode)
            XCTAssertEqual(
                store.conversations.first { $0.id == "ember" }?.presentation_mode, mode)
        }
        // A row of a chat the server has not named, already there and busy.
        store.upsert(try conversation(id: "stand-in", title: "Creating"))
        let token = store.externalRefreshToken()
        store.upsert(try conversation(id: "stand-in", title: "Created"))
        XCTAssertTrue(store.applyExternal([one], startedAt: token))
        XCTAssertEqual(store.conversations.first { $0.id == "stand-in" }?.title, "Created")
        // A list that has it is the one to say which conversation it is.
        let listing = store.externalRefreshToken()
        store.upsert(try conversation(id: "stand-in", title: "Busy"))
        XCTAssertTrue(store.applyExternal(
            [one, try conversation(id: "stand-in", aggregateId: "pc-2", title: "Named")], startedAt: listing))
        XCTAssertEqual(store.conversations.filter { $0.id == "stand-in" }.map(\.aggregateIdentity), ["pc-2"])
    }

    /// A row cached before the field, against a list that says it is open.
    @MainActor
    func testARowThatDoesNotSayItIsClosedIsOpen() throws {
        DiskStore.baseDirectory = FileManager.default.temporaryDirectory
            .appendingPathComponent("phoenix-list-tests-\(UUID().uuidString)")
        let store = ConversationListStore()
        var row = try conversation(id: "one", aggregateId: "pc-1", title: "t")
        XCTAssertTrue(store.applyExternal([row], startedAt: store.externalRefreshToken()))
        let token = store.externalRefreshToken()
        row.archived = nil
        store.upsert(row)
        XCTAssertTrue(store.applyExternal(
            [try conversation(id: "one", aggregateId: "pc-1", title: "t")], startedAt: token))
    }

    @MainActor
    func testRemoveByTranscriptRowIdRemovesAggregateRow() throws {
        DiskStore.baseDirectory = FileManager.default.temporaryDirectory
            .appendingPathComponent("phoenix-list-tests-\(UUID().uuidString)")
        let store = ConversationListStore()
        store.upsert(try conversation(id: "latest-a", aggregateId: "pc-1", title: "latest"))

        store.removeByTranscriptRowId("latest-a")

        XCTAssertTrue(store.conversations.isEmpty)
    }

    @MainActor
    func testProjectHistoryPersistsAuthoritativeLocalFallback() throws {
        DiskStore.baseDirectory = FileManager.default.temporaryDirectory
            .appendingPathComponent("phoenix-list-tests-\(UUID().uuidString)")
        let store = ConversationListStore()
        store.upsert(try conversation(
            id: "latest", aggregateId: "pc-1", title: "open"))

        store.projectHistory(aggregateId: "pc-1")

        XCTAssertEqual(store.conversations.count, 1)
        XCTAssertEqual(store.conversations.first?.aggregateIdentity, "pc-1")
        XCTAssertEqual(store.conversations.first?.archived, true)
        XCTAssertEqual(store.conversations.first?.presentation_mode, "done")
        XCTAssertEqual(store.conversations.first?.requires_action, false)

        let reloaded = ConversationListStore()
        XCTAssertEqual(reloaded.conversations.first?.archived, true)
        XCTAssertEqual(reloaded.conversations.first?.presentation_mode, "done")
        XCTAssertEqual(reloaded.conversations.first?.requires_action, false)
    }

    @MainActor
    func testBackgroundExternalRefreshPreservesHistoryRows() throws {
        DiskStore.baseDirectory = FileManager.default.temporaryDirectory
            .appendingPathComponent("phoenix-list-tests-\(UUID().uuidString)")
        let store = ConversationListStore()
        let token = store.externalRefreshToken()

        XCTAssertTrue(store.applyExternal([
            try conversation(id: "latest-open", aggregateId: "pc-open", title: "open"),
            try conversation(id: "latest-history", aggregateId: "pc-history", title: "history", archived: true),
        ], startedAt: token))
        XCTAssertEqual(
            Set(store.conversations.map(\.aggregateIdentity)),
            ["pc-open", "pc-history"])
    }

    @MainActor
    func testLegacyCacheRefreshThenTranscriptUpdateKeepsSingleAggregateProjection() throws {
        DiskStore.baseDirectory = FileManager.default.temporaryDirectory
            .appendingPathComponent("phoenix-list-tests-\(UUID().uuidString)")
        let store = ConversationListStore()
        store.upsert(try conversation(id: "legacy-row", title: "legacy"))
        let refreshToken = store.externalRefreshToken()
        XCTAssertTrue(store.applyExternal([
            try conversation(id: "latest-row", aggregateId: "pc-1", title: "root title")
        ], startedAt: refreshToken))
        store.upsert(try conversation(id: "newer-row", aggregateId: "pc-1", title: "root title"))

        XCTAssertEqual(store.conversations.count, 1)
        XCTAssertEqual(store.conversations.first?.aggregateIdentity, "pc-1")
        XCTAssertEqual(store.conversations.first?.id, "newer-row")
    }

    @MainActor
    func testTranscriptAliasPersistsAcrossLatestTranscriptRotation() throws {
        DiskStore.baseDirectory = FileManager.default.temporaryDirectory
            .appendingPathComponent("phoenix-list-tests-\(UUID().uuidString)")
        let store = ConversationListStore()
        store.upsert(try conversation(id: "row-1", aggregateId: "pc-1", title: "root"))
        store.upsert(try conversation(id: "row-2", aggregateId: "pc-1", title: "root"))

        XCTAssertEqual(store.aggregateId(forTranscriptRowId: "row-1"), "pc-1")
        XCTAssertEqual(store.aggregateId(forTranscriptRowId: "row-2"), "pc-1")
        XCTAssertEqual(store.conversations.count, 1)
        XCTAssertEqual(store.conversations.first?.id, "row-2")
    }

    @MainActor
    func testTranscriptAliasPersistsAcrossFullRefreshReplacement() throws {
        DiskStore.baseDirectory = FileManager.default.temporaryDirectory
            .appendingPathComponent("phoenix-list-tests-\(UUID().uuidString)")
        let store = ConversationListStore()
        store.upsert(try conversation(id: "row-1", aggregateId: "pc-1", title: "predecessor"))
        let token = store.externalRefreshToken()

        XCTAssertTrue(store.applyExternal([
            try conversation(id: "row-2", aggregateId: "pc-1", title: "successor")
        ], startedAt: token))

        XCTAssertEqual(store.aggregateId(forTranscriptRowId: "row-1"), "pc-1")
        XCTAssertEqual(store.aggregateId(forTranscriptRowId: "row-2"), "pc-1")
        store.upsert(try conversation(id: "row-1", aggregateId: "pc-1", title: "late predecessor update"))

        XCTAssertEqual(store.conversations.count, 1)
        XCTAssertEqual(store.conversations.first?.aggregateIdentity, "pc-1")
    }

    @MainActor
    func testTranscriptAliasPersistsAcrossColdRestartAfterReplacement() throws {
        DiskStore.baseDirectory = FileManager.default.temporaryDirectory
            .appendingPathComponent("phoenix-list-tests-\(UUID().uuidString)")
        let first = ConversationListStore()
        first.upsert(try conversation(id: "row-1", aggregateId: "pc-1", title: "predecessor"))
        let token = first.externalRefreshToken()
        XCTAssertTrue(first.applyExternal([
            try conversation(id: "row-2", aggregateId: "pc-1", title: "successor")
        ], startedAt: token))

        let reloaded = ConversationListStore()

        XCTAssertEqual(reloaded.aggregateId(forTranscriptRowId: "row-1"), "pc-1")
        XCTAssertEqual(reloaded.aggregateId(forTranscriptRowId: "row-2"), "pc-1")
        XCTAssertEqual(reloaded.cachedTranscriptRowId(forAggregateId: "pc-1"), "row-2")
        reloaded.upsert(try conversation(id: "row-1", aggregateId: "pc-1", title: "late predecessor update"))
        XCTAssertEqual(reloaded.conversations.count, 1)
        XCTAssertEqual(reloaded.conversations.first?.aggregateIdentity, "pc-1")
    }

    @MainActor
    func testFullRefreshPreservesCanonicalTaskTitleAcrossRestart() throws {
        DiskStore.baseDirectory = FileManager.default.temporaryDirectory
            .appendingPathComponent("phoenix-list-tests-\(UUID().uuidString)")
        let seed = try JSONSerialization.data(withJSONObject: [
            "id": "row-1",
            "product_conversation_id": "pc-1",
            "slug": "root",
            "title": "Canonical",
            "task_title": "Canonical Task",
        ])
        let seededConversation = try JSONDecoder().decode(Conversation.self, from: seed)
        DiskStore.saveVersioned(
            LegacyCache(conversations: [seededConversation], lastRefreshed: Date()),
            name: "conversations",
            version: 1)

        let first = ConversationListStore()
        let token = first.externalRefreshToken()
        XCTAssertTrue(first.applyExternal([
            try conversation(id: "row-2", aggregateId: "pc-1", title: "successor")
        ], startedAt: token))

        let reloaded = ConversationListStore()

        XCTAssertEqual(reloaded.conversations.first?.task_title, "Canonical Task")
    }

    @MainActor
    func testExternalRefreshAppliesWithoutAnInterveningMutation() throws {
        DiskStore.baseDirectory = FileManager.default.temporaryDirectory
            .appendingPathComponent("phoenix-list-tests-\(UUID().uuidString)")
        let store = ConversationListStore()
        let token = store.externalRefreshToken()

        XCTAssertTrue(store.applyExternal(
            [try conversation(id: "one", title: "fresh")], startedAt: token))
        XCTAssertEqual(store.conversations.first?.title, "fresh")
    }
}

