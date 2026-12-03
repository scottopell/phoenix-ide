import XCTest

@testable import PhoenixMobile

/// REQ-IOS-009: what is typed into New is kept per server until the chat is
/// published or discarded.
@MainActor
final class NewChatDraftTests: XCTestCase {
    private var previousDirectory: URL!

    override func setUp() async throws {
        previousDirectory = DiskStore.baseDirectory
        DiskStore.baseDirectory = FileManager.default.temporaryDirectory
            .appendingPathComponent("phoenix-new-chat-\(UUID().uuidString)")
    }

    override func tearDown() async throws {
        try? FileManager.default.removeItem(at: DiskStore.baseDirectory)
        DiskStore.baseDirectory = previousDirectory
    }

    private let draft = NewChatDraft(cwd: "/repo", text: "Fix the build", model: "m-1", effort: "high")

    func testADraftIsKeptPerServer() {
        XCTAssertTrue(NewChatDraft.save(draft, server: "https://a.example"))
        XCTAssertEqual(NewChatDraft.load(server: "https://a.example"), draft)
        XCTAssertNil(NewChatDraft.load(server: "https://b.example"), "another server has none")
        XCTAssertEqual(NewChatDraft.load(server: "HTTPS://A.example:443/"), draft, "one server, spelled another way")
    }

    func testAnEmptyDraftIsNotKeptAndClearingRemovesIt() {
        NewChatDraft.save(draft, server: "https://a.example")
        NewChatDraft.save(NewChatDraft(cwd: "/other", text: "x"), server: "https://b.example")
        NewChatDraft.clear(server: "https://a.example")
        XCTAssertNil(NewChatDraft.load(server: "https://a.example"))
        XCTAssertNotNil(NewChatDraft.load(server: "https://b.example"), "only that server's")
        NewChatDraft.save(NewChatDraft(cwd: " ", text: "\n"), server: "https://b.example")
        XCTAssertNil(NewChatDraft.load(server: "https://b.example"))
        XCTAssertFalse(FileManager.default.fileExists(atPath: DiskStore.baseDirectory
            .appendingPathComponent("PhoenixMobile").appendingPathComponent(NewChatDraft.storeName + ".json").path))
    }

    func testClearingLocalDataRemovesDrafts() async {
        NewChatDraft.save(draft, server: "https://a.example")
        await DiskStore.removeAllAndWait()
        XCTAssertNil(NewChatDraft.load(server: "https://a.example"))
    }

    /// The restored model is kept until the server's models are loaded and one chosen.
    func testTheRestoredModelIsKeptUntilOneIsChosen() {
        let loading = NewConversationView.draft(
            cwd: "/repo", text: "t", selectedModel: nil, restoredModel: "m-1", effort: "high")
        XCTAssertEqual(loading.model, "m-1")
        XCTAssertEqual(loading.effort, "high")
        let chosen = NewConversationView.draft(
            cwd: "/repo", text: "t", selectedModel: "m-2", restoredModel: "m-1", effort: nil)
        XCTAssertEqual(chosen.model, "m-2")
    }
}
