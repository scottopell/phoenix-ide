import SwiftUI
import XCTest

@testable import PhoenixMobile

/// Links into Phoenix from conversation Markdown open in the app, as on the web.
@MainActor
final class ConversationLinkTests: XCTestCase {
    private func link(_ string: String) -> ConversationLink? {
        URL(string: string).flatMap { ConversationLink(url: $0) }
    }

    func testTheWebsInAppPathsAreLinks() {
        XCTAssertEqual(link("/c/slug"), ConversationLink(destination: .conversation("slug"), messageID: nil))
        XCTAssertEqual(link("/c/slug/")?.destination, .conversation("slug"))
        XCTAssertEqual(link("/product-conversations/pc-1")?.destination, .conversation("pc-1"))
        XCTAssertEqual(link("/chains/root")?.destination, .conversation("root"))
        XCTAssertEqual(link("/c/a%20b")?.destination, .conversation("a b"))
        XCTAssertEqual(link("/global")?.destination, .coordinator)
        XCTAssertEqual(link("/global/g")?.destination, .transcript("g"))
        XCTAssertEqual(
            link("/transcript?source_transcript=r%2F1#message-m%3A2"),
            ConversationLink(destination: .transcript("r/1"), messageID: "m:2"))
        XCTAssertEqual(
            link("/c/slug?source_transcript=row-1#message-m"),
            ConversationLink(destination: .transcript("row-1"), messageID: "m"))
    }

    func testWhatTheWebDoesNotRouteIsNotALink() {
        for string in [
            "https://phoenix.local/c/slug", "//phoenix.local/c/slug", "/settings", "/c", "/c/a/b", "/c/..",
            "/transcript", "/transcript?source_transcript=", "/transcript?source_transcript=a&source_transcript=b",
            "/transcript?source_transcript=a%20b", "/c/x#m-1", "/c/x#message-", "c/x", "mailto:a@b.co",
        ] {
            XCTAssertNil(link(string), string)
        }
    }

    /// What the Markdown parser makes of each citation is a link the app opens.
    func testCitationsFromTheParserAreLinks() throws {
        let uuid = "123e4567-e89b-12d3-a456-426614174000"
        let block = try XCTUnwrap(MarkdownParser.parse(
            "[a](@conv:\(uuid)) [b](@transcript:row-1#message-m-2) [c](/c/slug)").blocks.first)
        guard case .paragraph(let paragraph) = block else { return XCTFail("paragraph") }
        let links = paragraph.spans.compactMap { span -> ConversationLink? in
            guard case .link(let url) = span.target else { return nil }
            return ConversationLink(url: url)
        }
        XCTAssertEqual(links.map(\.destination), [.conversation(uuid), .transcript("row-1"), .conversation("slug")])
        XCTAssertEqual(links.map(\.messageID), [nil, "m-2", nil])
    }

    /// Each transcript cell is its own hosting root: the transcript's link action reaches
    /// it through the row context, as the latest one set.
    func testTheTranscriptsLinkActionReachesItsRows() {
        let context = TranscriptRowContext()
        var opened: [URL] = []
        var values = EnvironmentValues()
        values.openURL = OpenURLAction { opened.append($0); return .handled }
        context.take(TranscriptRowEnvironment(values: values, model: nil), toolIndex: [:])
        let action = context.openURLAction
        action(URL(string: "/c/a")!)
        values.openURL = OpenURLAction { opened.append(URL(string: "/later\($0.path)")!); return .handled }
        context.take(TranscriptRowEnvironment(values: values, model: nil), toolIndex: [:])
        action(URL(string: "/c/b")!)
        XCTAssertEqual(opened.map(\.relativeString), ["/c/a", "/later/c/b"])
    }

    func testALinkGoesBackToAConversationAlreadyOpenAndPushesAnyOther() {
        XCTAssertEqual(ConversationListView.path(["a", "b"], following: "a"), ["a"])
        XCTAssertEqual(ConversationListView.path(["a", "b"], following: "c"), ["a", "b", "c"])
        XCTAssertEqual(ConversationListView.path(["a", "b"], following: "b"), ["a", "b"])
        // A pinned transcript is a route of its own beside a history with the same id.
        let history = ConversationRoute("r")
        let pinned = ConversationRoute("r", exactTranscript: true)
        XCTAssertNotEqual(history, pinned)
        XCTAssertEqual(ConversationListView.path([history], following: pinned), [history, pinned])
    }

    func testACitedMessageIsShownWhenLoadedAndReportedWhenEarlier() throws {
        let message = try JSONDecoder().decode(
            Message.self, from: Data(#"{"message_id":"m","sequence_id":1,"message_type":"user","content":{}}"#.utf8))
        XCTAssertEqual(LinkedMessage.place("m", in: [message], live: false), .loaded)
        XCTAssertEqual(LinkedMessage.place("old", in: [message], live: false), .notYet)
        XCTAssertEqual(LinkedMessage.place("old", in: [message], live: true), .earlierThanLoaded)
    }

    /// `/c/R` after `@transcript:R` goes back to that view: one view, one session start.
    func testALinkToAnOpenTranscriptGoesBackToItsView() {
        let exact = ConversationRoute("r", exactTranscript: true)
        let path = [ConversationRoute("a"), exact]
        let noHistory: (ConversationRoute) -> Bool = { _ in false }
        let opened = ConversationListView.route(ConversationRoute("r"), in: path, showsHistory: noHistory)
        XCTAssertEqual(opened, exact)
        XCTAssertEqual(ConversationListView.path(path, following: opened), path, "nothing pushed")
        // Back from another conversation: the path returns to it.
        XCTAssertEqual(
            ConversationListView.path(path + [ConversationRoute("b")], following: opened), path)
        // An archived history with the same id keeps a route of its own.
        let history = ConversationRoute("r")
        let historyOpen: (ConversationRoute) -> Bool = { !$0.exactTranscript }
        XCTAssertEqual(ConversationListView.route(exact, in: [history], showsHistory: historyOpen), exact)
        XCTAssertEqual(ConversationListView.path([history], following: exact), [history, exact])
    }

    /// A notification for a transcript open through a pinned link returns to that view.
    func testANotificationForAPinnedTranscriptReturnsToIt() {
        let exact = ConversationRoute("r", exactTranscript: true)
        let path = [ConversationRoute("a"), exact, ConversationRoute("b")]
        let route = ConversationListView.route(ConversationRoute("r"), in: path, showsHistory: { _ in false })
        XCTAssertEqual(ConversationListView.path(path, opening: route), [ConversationRoute("a"), exact])
    }

    /// An anchor belongs to the destination it was opened for: a history and a pinned
    /// transcript with one id do not take each other's.
    func testAnAnchorBelongsToItsRoute() {
        let pinned = LinkedMessage(route: ConversationRoute("r", exactTranscript: true), messageID: "m")
        XCTAssertNotEqual(pinned.route, ConversationRoute("r"))
        XCTAssertEqual(pinned.route, ConversationRoute("r", exactTranscript: true))
        XCTAssertEqual(pinned.conversationId, "r")
    }

    func testASourceToolNamesTheCallToOpen() {
        XCTAssertEqual(link("/c/row?source_transcript=row&source_tool=call-1#message-agent")?.toolCallID, "call-1")
        XCTAssertNil(link("/c/row")?.toolCallID)
        XCTAssertNil(link("/c/row?source_tool=a&source_tool=b"))
        XCTAssertNil(link("/c/row?source_tool=a%20b"))
    }

    func testAMessageIdIsDecodedOnce() {
        XCTAssertEqual(link("/transcript?source_transcript=row#message-m%252Fid")?.messageID, "m%2Fid")
    }

    func testAPinnedGlobalLinkOpensThatTranscript() {
        XCTAssertEqual(
            link("/global?source_transcript=old#message-m"),
            ConversationLink(destination: .transcript("old"), messageID: "m"))
        XCTAssertEqual(link("/global#message-m"), ConversationLink(destination: .coordinator, messageID: "m"))
        XCTAssertEqual(
            link("/global/old-coordinator#message-source"),
            ConversationLink(destination: .transcript("old-coordinator"), messageID: "source"))
    }

    func testALinkedConversationOpensAtTheRowAListTapWould() async throws {
        DiskStore.baseDirectory = FileManager.default.temporaryDirectory
            .appendingPathComponent("phoenix-link-tests-\(UUID().uuidString)")
        let model = AppModel()
        model.connectivity.stopObservingForTesting()
        var row = try JSONDecoder().decode(Conversation.self, from: Data(#"{"id":"row-2"}"#.utf8))
        row.product_conversation_id = "pc-1"
        row.slug = "the-slug"
        model.listStore.upsert(row)
        model.connectivity.setOnlineForTesting(true)

        let id_row_2 = await model.navigationId(forLinkedConversation: "row-2")
        XCTAssertEqual(id_row_2, "row-2")
        let id_pc_1 = await model.navigationId(forLinkedConversation: "pc-1")
        XCTAssertEqual(id_pc_1, "row-2")
        let id_the_slug = await model.navigationId(forLinkedConversation: "the-slug")
        XCTAssertEqual(id_the_slug, "row-2")
        let id_unknown = await model.navigationId(forLinkedConversation: "unknown")
        XCTAssertEqual(id_unknown, "unknown")
    }

    /// A conversation continued from its root: a link to the root opens the current row.
    func testALinkToAnEarlierTranscriptOpensTheConversationsCurrentRow() async throws {
        DiskStore.baseDirectory = FileManager.default.temporaryDirectory
            .appendingPathComponent("phoenix-link-tests-\(UUID().uuidString)")
        let model = AppModel()
        model.connectivity.stopObservingForTesting()
        var root = try JSONDecoder().decode(Conversation.self, from: Data(#"{"id":"row-1"}"#.utf8))
        root.product_conversation_id = "pc-1"
        var latest = root
        latest.id = "row-2"
        model.listStore.upsert(root)
        model.listStore.upsert(latest)
        model.connectivity.setOnlineForTesting(true)
        XCTAssertEqual(model.listStore.conversations.map(\.id), ["row-2"])

        let opened = await model.navigationId(forLinkedConversation: "row-1")
        XCTAssertEqual(opened, "row-2")
    }

    func testACitationOlderThanLoadedPagesBackWithinItsBound() {
        func step(_ place: LinkedMessage.Place, _ older: OlderMessages, pages: Int = 0, messages: Int = 0) -> LinkedMessage.Step {
            LinkedMessage.step(place, older: older, pagesLoaded: pages, messagesLoaded: messages)
        }
        let more = OlderMessages(available: true)
        XCTAssertEqual(step(.loaded, more), .jump)
        XCTAssertEqual(step(.notYet, more), .wait)
        XCTAssertEqual(step(.earlierThanLoaded, more), .loadOlder)
        XCTAssertEqual(step(.earlierThanLoaded, more, pages: 4, messages: 200), .loadOlder)
        XCTAssertEqual(step(.earlierThanLoaded, OlderMessages(available: true, status: .loading)), .wait)
        XCTAssertEqual(step(.earlierThanLoaded, more, pages: 5), .earlierThanLoaded, "five pages")
        XCTAssertEqual(step(.earlierThanLoaded, more, pages: 1, messages: 1_000), .earlierThanLoaded, "a thousand messages")
        XCTAssertEqual(step(.earlierThanLoaded, .none), .earlierThanLoaded, "nothing older")
        XCTAssertEqual(step(.earlierThanLoaded, OlderMessages(available: true, status: .failed)), .earlierThanLoaded)
        XCTAssertEqual(step(.earlierThanLoaded, OlderMessages(available: true, status: .unavailable)), .earlierThanLoaded)
        XCTAssertEqual(step(.notYet, more), .wait, "before the snapshot")
        XCTAssertEqual(step(.notYet, OlderMessages(available: true, status: .unavailable), pages: 1), .earlierThanLoaded,
                       "a search that went offline ends")
        XCTAssertEqual(step(.notYet, OlderMessages(available: true, status: .loading), pages: 1), .wait,
                       "its window is on its way")
    }
}
