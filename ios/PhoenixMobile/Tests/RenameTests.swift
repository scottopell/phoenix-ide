import Foundation
import XCTest

@testable import PhoenixMobile

private final class RenameProtocol: URLProtocol {
    static var captured: [URLRequest] = []
    static var status = 200
    static var body = ""

    override class func canInit(with request: URLRequest) -> Bool {
        request.url?.host == "rename-protocol.invalid"
    }

    override class func canonicalRequest(for request: URLRequest) -> URLRequest { request }

    override func startLoading() {
        Self.captured.append(request)
        let response = HTTPURLResponse(
            url: request.url!, statusCode: Self.status,
            httpVersion: nil, headerFields: ["Content-Type": "application/json"])!
        client?.urlProtocol(self, didReceive: response, cacheStoragePolicy: .notAllowed)
        client?.urlProtocol(self, didLoad: Data(Self.body.utf8))
        client?.urlProtocolDidFinishLoading(self)
    }

    override func stopLoading() {}
}

@MainActor
final class RenameTests: XCTestCase {
    private let baseURL = URL(string: "https://rename-protocol.invalid")!

    private var configuration: URLSessionConfiguration {
        let configuration = URLSessionConfiguration.ephemeral
        configuration.protocolClasses = [RenameProtocol.self]
        return configuration
    }

    private func row(title: String, lifecycle: String = #"{"state":"open","close_action":{"availability":"available"}}"#) -> String {
        """
        {"product_conversation_id":"pc","canonical_route":"/product-conversations/pc",\
        "canonical_root":{"transcript_row_id":"root","slug":"root","title":"\(title)"},\
        "lifecycle":\(lifecycle),"latest_transcript_row_id":"root","updated_at":"2025-01-02T03:04:05Z",\
        "presentation":{"kind":"state","display_name":"\(title)","presentation_mode":"idle"},\
        "read_state":{"state":"read"},"cached_pr":null}
        """
    }

    /// A list row as the app builds it from the server's.
    private func listed(title: String = "Root") throws -> Conversation {
        let api = try XCTUnwrap(PhoenixAPI(baseURL: baseURL, password: nil, allowSelfSigned: false))
        return api.productConversationListRowToConversation(
            try JSONDecoder().decode(ProductConversationListRow.self, from: Data(row(title: title).utf8)))
    }

    private func body(_ request: URLRequest) throws -> [String: Any] {
        var data = request.httpBody ?? Data()
        if data.isEmpty, let stream = request.httpBodyStream {
            stream.open()
            defer { stream.close() }
            var buffer = [UInt8](repeating: 0, count: 4096)
            while stream.hasBytesAvailable {
                let count = stream.read(&buffer, maxLength: buffer.count)
                if count <= 0 { break }
                data.append(buffer, count: count)
            }
        }
        return try XCTUnwrap(JSONSerialization.jsonObject(with: data) as? [String: Any])
    }

    override func setUp() {
        super.setUp()
        RenameProtocol.captured = []
        RenameProtocol.status = 200
        RenameProtocol.body = row(title: "Renamed")
    }

    func testARenameSendsTheTitleAndAGeneratedNameAsksForOne() async throws {
        let api = try XCTUnwrap(PhoenixAPI(
            baseURL: baseURL, password: nil, allowSelfSigned: false, configuration: configuration))

        let renamed = try await api.renameProductConversation(reference: "pc", title: "Renamed")
        let generated = try await api.regenerateProductConversationName(reference: "pc")

        XCTAssertEqual(renamed.canonical_root.title, "Renamed")
        XCTAssertEqual(generated.product_conversation_id, "pc")
        let requests = RenameProtocol.captured
        XCTAssertEqual(requests.map(\.httpMethod), ["PATCH", "POST"])
        XCTAssertEqual(
            requests.map(\.url?.path),
            ["/api/product-conversations/pc/title", "/api/product-conversations/pc/regenerate-name"])
        XCTAssertEqual(try body(requests[0])["title"] as? String, "Renamed")
    }

    /// The list stream sends the renamed row; the answer may be older than a list it sent.
    func testTheAnswerLeavesTheListToItsStream() async throws {
        let model = AppModel()
        model.installAPIForTesting(baseURL: baseURL, configuration: configuration)
        model.connectivity.setOnlineForTesting(true)
        let shown = try listed(title: "From the stream")
        model.listStore.upsert(shown)
        RenameProtocol.body = row(title: "Older answer")

        let renamed = await model.renameProductConversation(shown, .title("Older answer"))

        XCTAssertTrue(renamed)
        XCTAssertNil(model.lastActionError)
        XCTAssertEqual(model.listStore.conversations.map(\.title), ["From the stream"])
    }

    func testARefusedRenameSaysWhy() async throws {
        let model = AppModel()
        model.installAPIForTesting(baseURL: baseURL, configuration: configuration)
        model.connectivity.setOnlineForTesting(true)
        RenameProtocol.status = 409
        RenameProtocol.body = #"{"error":"Only an open conversation can be renamed","error_type":"product_conversation_not_open"}"#
        let conversation = try listed()

        let renamed = await model.renameProductConversation(conversation, .generated)

        XCTAssertFalse(renamed)
        XCTAssertEqual(RenameProtocol.captured.map(\.url?.path), ["/api/product-conversations/pc/regenerate-name"])
        XCTAssertNotNil(model.lastActionError)
        XCTAssertTrue(model.lastActionError?.contains("Only an open conversation can be renamed") == true,
                      model.lastActionError ?? "")
    }

    func testOfflineARenameSendsNothing() async throws {
        let model = AppModel()
        model.installAPIForTesting(baseURL: baseURL, configuration: configuration)
        model.connectivity.setOnlineForTesting(false)

        let renamed = await model.renameProductConversation(
            try listed(), .title("Renamed"))

        XCTAssertFalse(renamed)
        XCTAssertEqual(model.lastActionError, "Renaming needs a connection.")
        XCTAssertTrue(RenameProtocol.captured.isEmpty)
    }

    func testOnlyAnOpenConversationOfTheListOffersRename() throws {
        let open = try listed()
        XCTAssertEqual(open.product_close_action, .available)
        XCTAssertTrue(ConversationListView.offersRename(for: open, isCoordinator: false))
        XCTAssertFalse(ConversationListView.offersRename(for: open, isCoordinator: true))
        var history = open
        history.product_close_action = nil
        XCTAssertFalse(ConversationListView.offersRename(for: history, isCoordinator: false))
        var legacy = open
        legacy.product_conversation_id = nil
        XCTAssertFalse(ConversationListView.offersRename(for: legacy, isCoordinator: false))
        var archived = open
        archived.archived = true
        XCTAssertFalse(ConversationListView.offersRename(for: archived, isCoordinator: false))
    }

    func testANameIsOneToTwoHundredCharactersAfterTrimming() {
        XCTAssertEqual(ConversationListView.renameTitle("  Plan  "), "Plan")
        XCTAssertNil(ConversationListView.renameTitle("   "))
        XCTAssertNotNil(ConversationListView.renameTitle(String(repeating: "x", count: 200)))
        XCTAssertNil(ConversationListView.renameTitle(String(repeating: "x", count: 201)))
    }
}
