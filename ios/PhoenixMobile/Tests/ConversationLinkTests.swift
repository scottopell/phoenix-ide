import SwiftUI
import XCTest

@testable import PhoenixMobile

private final class DocumentReadProtocol: URLProtocol {
    static var responseURL: URL?
    static var status = 200
    static var headers: [String: String] = ["Content-Type": "application/json"]
    static var body = Data()

    override class func canInit(with request: URLRequest) -> Bool {
        request.url?.host == "doc-read-protocol.invalid"
    }

    override class func canonicalRequest(for request: URLRequest) -> URLRequest { request }

    override func startLoading() {
        let url = Self.responseURL ?? request.url!
        let response = HTTPURLResponse(
            url: url,
            statusCode: Self.status,
            httpVersion: nil,
            headerFields: Self.headers
        )!
        client?.urlProtocol(self, didReceive: response, cacheStoragePolicy: .notAllowed)
        client?.urlProtocol(self, didLoad: Self.body)
        client?.urlProtocolDidFinishLoading(self)
    }

    override func stopLoading() {}
}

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

    /// An exact citation (relative or same-origin absolute) must NOT reuse an unpinned route
    /// already in the path, because continuation would move the unpinned route off the cited
    /// transcript.
    func testExactCitationDoesNotReuseUnpinnedRouteAndStaysPinnedThroughContinuation() throws {
        let server = try XCTUnwrap(URL(string: "https://phoenix.example:8031"))
        let cases = [
            "/c/row-1?source_transcript=row-1#message-m",
            "/transcript?source_transcript=row-1#message-m",
            "https://phoenix.example:8031/c/row-1?source_transcript=row-1#message-m",
        ]
        for raw in cases {
            let parsed = try XCTUnwrap(ConversationLink(url: try XCTUnwrap(URL(string: raw)), serverURL: server), raw)
            guard case .transcript(let id) = parsed.destination else {
                return XCTFail("Expected .transcript for \(raw)")
            }
            let exact = ConversationRoute(id, exactTranscript: true)
            let unpinned = ConversationRoute(id, exactTranscript: false)
            let initialPath = [ConversationRoute("origin"), unpinned]
            let chosen = ConversationListView.route(exact, in: initialPath, showsHistory: { _ in false })
            XCTAssertTrue(chosen.exactTranscript, "Must remain pinned for \(raw)")
            XCTAssertEqual(chosen, exact, "Must not downgrade to unpinned route for \(raw)")

            let afterFollow = ConversationListView.path(initialPath, following: chosen)
            XCTAssertEqual(afterFollow, [ConversationRoute("origin"), unpinned, exact])

            // When continuation replaces the unpinned route with row-2, the exact pinned route stays on row-1.
            let afterUnpinnedContinue = ConversationListView.path(
                afterFollow,
                replacing: unpinned,
                with: ConversationRoute("row-2")
            )
            XCTAssertEqual(
                afterUnpinnedContinue,
                [ConversationRoute("origin"), ConversationRoute("row-2"), exact],
                "Unpinned route may advance while pinned exact transcript stays on \(id) for \(raw)"
            )
            let afterExactContinue = ConversationListView.path(
                afterFollow,
                replacing: exact,
                with: ConversationRoute("row-2")
            )
            XCTAssertEqual(afterExactContinue, afterFollow, "Pinned exact transcript must not move on continuation for \(raw)")

            // Re-following the same exact citation once a pinned route IS in the path reuses that pinned route.
            let reused = ConversationListView.route(exact, in: afterFollow, showsHistory: { _ in false })
            XCTAssertEqual(reused, exact)
            XCTAssertEqual(ConversationListView.path(afterFollow, following: reused), afterFollow)
        }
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

    func testExactConfiguredSameOriginAbsoluteURLsNavigateInternallyWithoutCapturingPeers() throws {
        let server = try XCTUnwrap(URL(string: "https://phoenix.example:8031"))
        let subpathServer = try XCTUnwrap(URL(string: "https://phoenix.example:8031/phoenix"))

        XCTAssertEqual(
            ConversationLink(
                url: try XCTUnwrap(URL(string: "https://phoenix.example:8031/c/alpha-task?source_transcript=row-1#message-msg-2")),
                serverURL: server
            ),
            ConversationLink(destination: .transcript("row-1"), messageID: "msg-2")
        )
        XCTAssertEqual(
            ConversationLink(
                url: try XCTUnwrap(URL(string: "https://phoenix.example:8031/phoenix/c/original-member?source_transcript=original-member&source_tool=call-1#message-m")),
                serverURL: subpathServer
            ),
            ConversationLink(destination: .transcript("original-member"), messageID: "m", toolCallID: "call-1")
        )
        XCTAssertEqual(
            ConversationLink(
                url: try XCTUnwrap(URL(string: "https://phoenix.example:8031/global")),
                serverURL: server
            ),
            ConversationLink(destination: .coordinator, messageID: nil)
        )

        // Peer origin, wrong scheme/port, embedded credentials, and non-routed paths must never be captured.
        for rejected in [
            "https://peer.example:8031/c/alpha-task",
            "https://peer.example:8031/settings/mcp",
            "http://phoenix.example:8031/c/alpha-task",
            "https://phoenix.example:9000/c/alpha-task",
            "https://user:secret@phoenix.example:8031/c/alpha-task",
            "https://phoenix.example:8031/api/slack-gateway/requests/req-1/source",
            "https://phoenix.example:8031/projects/demo",
            "https://phoenix.example:8031/tasks/123",
            "https://phoenix.example:8031/settings",
            "file:///Users/example/.phoenix-ide/coordinator/evidence/example/design.md",
        ] {
            let url = try XCTUnwrap(URL(string: rejected))
            XCTAssertNil(ConversationLink(url: url, serverURL: server), rejected)
        }
    }

    func testCurrentConversationMessageFragmentAndAllowlistedWebOnlyRoutes() throws {
        let server = try XCTUnwrap(URL(string: "https://phoenix.example:8031"))
        let subpathServer = try XCTUnwrap(URL(string: "https://phoenix.example:8031/phoenix"))

        XCTAssertEqual(
            link("#message-turn-4"),
            ConversationLink(destination: .currentConversationMessage("turn-4"), messageID: "turn-4")
        )
        XCTAssertNil(link("#message-"))
        XCTAssertNil(link("#unknown-heading"))

        XCTAssertEqual(
            link("/settings/mcp"),
            ConversationLink(destination: .webOnlyRoute("/settings/mcp"), messageID: nil)
        )
        XCTAssertEqual(
            link("/settings/slack#slack-return-7"),
            ConversationLink(destination: .webOnlyRoute("/settings/slack#slack-return-7"), messageID: nil)
        )
        XCTAssertEqual(
            link("/codex/login"),
            ConversationLink(destination: .webOnlyRoute("/codex/login"), messageID: nil)
        )
        XCTAssertEqual(
            link("/s/share-token-1"),
            ConversationLink(destination: .webOnlyRoute("/s/share-token-1"), messageID: nil)
        )
        XCTAssertEqual(
            ConversationLink(url: try XCTUnwrap(URL(string: "https://phoenix.example:8031")), serverURL: server),
            ConversationLink(destination: .webOnlyRoute("/"), messageID: nil)
        )
        XCTAssertEqual(
            ConversationLink(url: try XCTUnwrap(URL(string: "https://phoenix.example:8031/settings/mcp")), serverURL: server),
            ConversationLink(destination: .webOnlyRoute("/settings/mcp"), messageID: nil)
        )
        XCTAssertEqual(
            ConversationLink(url: try XCTUnwrap(URL(string: "https://phoenix.example:8031/phoenix/settings/mcp")), serverURL: subpathServer),
            ConversationLink(destination: .webOnlyRoute("/settings/mcp"), messageID: nil)
        )

        XCTAssertEqual(
            ConversationLink.webHandoffURL(for: "/settings/mcp", serverURL: server)?.absoluteString,
            "https://phoenix.example:8031/settings/mcp"
        )
        XCTAssertEqual(
            ConversationLink.webHandoffURL(for: "/settings/slack#slack-return-7", serverURL: subpathServer)?.absoluteString,
            "https://phoenix.example:8031/phoenix/settings/slack#slack-return-7"
        )
        XCTAssertNil(ConversationLink.webHandoffURL(for: "https://peer.example:8031/settings/mcp", serverURL: server))
        XCTAssertNil(ConversationLink.webHandoffURL(for: "/settings/mcp", serverURL: URL(string: "https://user:secret@phoenix.example:8031")))
    }

    func testConversationFileTargetParsingAndRootBoundResolution() throws {
        let root = "/Users/example/.phoenix-ide/coordinator"

        let rel = try XCTUnwrap(ConversationFileTarget(url: try XCTUnwrap(URL(string: "evidence/example/design.md"))))
        XCTAssertEqual(rel, ConversationFileTarget(rawPath: "evidence/example/design.md"))
        XCTAssertEqual(
            RootBoundPathResolution.resolve(rel, activeRoot: root),
            .resolved(
                absolutePath: "/Users/example/.phoenix-ide/coordinator/evidence/example/design.md",
                displayPath: "evidence/example/design.md"
            )
        )

        let anchored = try XCTUnwrap(ConversationFileTarget(url: try XCTUnwrap(URL(string: "evidence/example/design.md#L10-L24"))))
        XCTAssertEqual(anchored, ConversationFileTarget(rawPath: "evidence/example/design.md", line: 10, endLine: 24))

        let colonLine = try XCTUnwrap(ConversationFileTarget(url: try XCTUnwrap(URL(string: "src/main.rs:42:10"))))
        XCTAssertEqual(colonLine, ConversationFileTarget(rawPath: "src/main.rs", line: 42, endLine: nil))

        let sibling = try XCTUnwrap(ConversationFileTarget(url: try XCTUnwrap(URL(string: "./permissions.md"))))
        XCTAssertEqual(
            RootBoundPathResolution.resolve(
                sibling,
                activeRoot: root,
                relativeToDocument: "/Users/example/.phoenix-ide/coordinator/evidence/example/design.md"
            ),
            .resolved(
                absolutePath: "/Users/example/.phoenix-ide/coordinator/evidence/example/permissions.md",
                displayPath: "evidence/example/permissions.md"
            )
        )

        // Path traversal escaping the active root and outside-root absolute paths must fail closed.
        let escape = try XCTUnwrap(ConversationFileTarget(url: try XCTUnwrap(URL(string: "../../../etc/passwd.txt"))))
        if case .unavailable = RootBoundPathResolution.resolve(
            escape,
            activeRoot: root,
            relativeToDocument: "/Users/example/.phoenix-ide/coordinator/evidence/example/design.md"
        ) {
            // expected
        } else {
            XCTFail("Expected traversal outside activeRoot to be rejected")
        }

        let outside = try XCTUnwrap(ConversationFileTarget(url: try XCTUnwrap(URL(string: "/Users/other/secret.md"))))
        if case .unavailable = RootBoundPathResolution.resolve(outside, activeRoot: root) {
            // expected
        } else {
            XCTFail("Expected outside-root absolute path to be rejected")
        }

        // Nil root and "/" root must never authorize resolution.
        if case .unavailable = RootBoundPathResolution.resolve(rel, activeRoot: nil) {} else {
            XCTFail("Expected nil activeRoot to be rejected")
        }
        if case .unavailable = RootBoundPathResolution.resolve(rel, activeRoot: "/") {} else {
            XCTFail("Expected / activeRoot to be rejected")
        }

        // Schemes, excluded server namespaces, and non-file routes must never parse as file targets.
        for invalid in [
            "file:///Users/example/.phoenix-ide/coordinator/evidence/example/design.md",
            "https://phoenix.example:8031/evidence/example/design.md",
            "/api/files/read",
            "/preview/tmp/example.png",
            "/projects/demo",
            "/c/slug",
            "src/main.rs:42#L10",
            "src/main.rs:0",
            "www.example.com",
            "1.2",
            "..md",
            ".gitignore.",
            ".env..",
            "+.rs",
            "proof.blood:01",
            "proof.blood#L01",
            "product-conversations/source",
            "settings/profile",
        ] {
            let url = try XCTUnwrap(URL(string: invalid))
            XCTAssertNil(ConversationFileTarget(url: url), invalid)
        }
    }

    /// Reproduces natural niche-extension sibling and parent-relative links inside a viewed README
    /// (`/example/project/turn/README.md` under workspace root `/example`).
    func testNicheExtensionSiblingAndParentRelativeDocumentLinksWithinAuthorizedWorkspace() throws {
        let workspaceRoot = "/example"
        let viewedReadme = "/example/project/turn/README.md"

        let mainBlood = try XCTUnwrap(ConversationFileTarget(url: try XCTUnwrap(URL(string: "main.blood"))))
        XCTAssertEqual(mainBlood, ConversationFileTarget(rawPath: "main.blood"))
        XCTAssertEqual(
            RootBoundPathResolution.resolve(mainBlood, activeRoot: workspaceRoot, relativeToDocument: viewedReadme),
            .resolved(absolutePath: "/example/project/turn/main.blood", displayPath: "project/turn/main.blood")
        )

        let proofBlood = try XCTUnwrap(ConversationFileTarget(url: try XCTUnwrap(URL(string: "./proof.blood:42"))))
        XCTAssertEqual(proofBlood, ConversationFileTarget(rawPath: "./proof.blood", line: 42))
        XCTAssertEqual(
            RootBoundPathResolution.resolve(proofBlood, activeRoot: workspaceRoot, relativeToDocument: viewedReadme),
            .resolved(absolutePath: "/example/project/turn/proof.blood", displayPath: "project/turn/proof.blood")
        )

        let alliumRule = try XCTUnwrap(
            ConversationFileTarget(url: try XCTUnwrap(URL(string: "../../other-repo/specs/bedrock/bedrock.allium#L1788")))
        )
        XCTAssertEqual(
            alliumRule,
            ConversationFileTarget(rawPath: "../../other-repo/specs/bedrock/bedrock.allium", line: 1788)
        )
        XCTAssertEqual(
            RootBoundPathResolution.resolve(alliumRule, activeRoot: workspaceRoot, relativeToDocument: viewedReadme),
            .resolved(
                absolutePath: "/example/other-repo/specs/bedrock/bedrock.allium",
                displayPath: "other-repo/specs/bedrock/bedrock.allium"
            )
        )

        // When the confirmed active root is narrower (`/example/project`), the same `../../` link escapes it and fails closed.
        if case .unavailable(let title, _) = RootBoundPathResolution.resolve(
            alliumRule, activeRoot: "/example/project", relativeToDocument: viewedReadme
        ) {
            XCTAssertEqual(title, "Outside workspace root")
        } else {
            XCTFail("Expected parent-relative escape outside narrower activeRoot to fail closed")
        }

        // Known extensionless files, dotfiles, and binary-extension candidates are valid file syntax
        // (server `/api/files/read` decides binary vs readable text).
        let makefile = try XCTUnwrap(ConversationFileTarget(url: try XCTUnwrap(URL(string: "./Makefile:12"))))
        XCTAssertEqual(makefile, ConversationFileTarget(rawPath: "./Makefile", line: 12))
        let gitignore = try XCTUnwrap(ConversationFileTarget(url: try XCTUnwrap(URL(string: ".gitignore"))))
        XCTAssertEqual(gitignore, ConversationFileTarget(rawPath: ".gitignore"))
        let pdf = try XCTUnwrap(ConversationFileTarget(url: try XCTUnwrap(URL(string: "docs/manual.pdf"))))
        XCTAssertEqual(pdf, ConversationFileTarget(rawPath: "docs/manual.pdf"))
    }

    func testActiveFileRootAndReadFileResponseDecoding() throws {
        let ordinary = try JSONDecoder().decode(
            Conversation.self,
            from: Data(#"{"id":"r1","cwd":"/repo","worktree_path":"/repo/.phoenix/worktrees/w1"}"#.utf8)
        )
        XCTAssertEqual(ordinary.activeFileRoot, "/repo/.phoenix/worktrees/w1")

        let coordinator = try JSONDecoder().decode(
            Conversation.self,
            from: Data(#"{"id":"r2","runtime_role":"coordinator","cwd":"/Users/example/.phoenix-ide/coordinator","worktree_path":"/ignored"}"#.utf8)
        )
        XCTAssertEqual(coordinator.activeFileRoot, "/Users/example/.phoenix-ide/coordinator")

        let archived = try JSONDecoder().decode(
            Conversation.self,
            from: Data(#"{"id":"r3","archived":true,"cwd":"/repo"}"#.utf8)
        )
        XCTAssertNil(archived.activeFileRoot)

        let textFile = try JSONDecoder().decode(
            ReadFileResponse.self,
            from: Data(#"{"kind":"text","content":"hello","encoding":"utf-8","category":"markdown"}"#.utf8)
        )
        XCTAssertEqual(textFile, .text(content: "hello", encoding: "utf-8", category: "markdown"))

        let imageFile = try JSONDecoder().decode(
            ReadFileResponse.self,
            from: Data(#"{"kind":"image","mime_type":"image/png","url":"/preview/tmp/a.png"}"#.utf8)
        )
        XCTAssertEqual(imageFile, .image(mimeType: "image/png", url: "/preview/tmp/a.png"))
    }

    /// Document reads verify same-origin, non-redirected JSON/image responses without opening real sessions.
    func testDocumentReadRejectsProxyHTMLSignInRedirectsCrossOriginAndAuthErrors() async throws {
        defer {
            DocumentReadProtocol.responseURL = nil
            DocumentReadProtocol.status = 200
            DocumentReadProtocol.headers = ["Content-Type": "application/json"]
            DocumentReadProtocol.body = Data()
        }
        let baseURL = URL(string: "https://doc-read-protocol.invalid")!
        let config = URLSessionConfiguration.ephemeral
        config.protocolClasses = [DocumentReadProtocol.self]
        let api = try XCTUnwrap(PhoenixAPI(baseURL: baseURL, password: "secret", allowSelfSigned: false, configuration: config))

        // 1. Valid same-origin JSON response succeeds.
        DocumentReadProtocol.responseURL = nil
        DocumentReadProtocol.status = 200
        DocumentReadProtocol.headers = ["Content-Type": "application/json; charset=utf-8"]
        DocumentReadProtocol.body = Data(##"{"kind":"text","content":"# Mapping","encoding":"utf-8","category":"markdown"}"##.utf8)
        let ok = try await api.readFile(path: "/workspace/design.md", cwd: "/workspace")
        XCTAssertEqual(ok, .text(content: "# Mapping", encoding: "utf-8", category: "markdown"))

        // 2. Proxy 200 HTML sign-in page must NEVER be treated as a document.
        DocumentReadProtocol.responseURL = nil
        DocumentReadProtocol.status = 200
        DocumentReadProtocol.headers = ["Content-Type": "text/html; charset=utf-8"]
        DocumentReadProtocol.body = Data("<html><body>Sign in</body></html>".utf8)
        do {
            _ = try await api.readFile(path: "/workspace/design.md", cwd: "/workspace")
            XCTFail("Expected HTML sign-in response to be rejected")
        } catch let error as APIError {
            guard case .unexpectedDocumentResponse = error else {
                return XCTFail("Expected unexpectedDocumentResponse, got \(error)")
            }
        }

        // 3. Proxy 302 redirect to an external SSO sign-in page is blocked and rejected.
        DocumentReadProtocol.responseURL = nil
        DocumentReadProtocol.status = 302
        DocumentReadProtocol.headers = ["Location": "https://sso.example/login", "Content-Type": "text/html"]
        DocumentReadProtocol.body = Data()
        do {
            _ = try await api.readFile(path: "/workspace/design.md", cwd: "/workspace")
            XCTFail("Expected 302 redirect response to be rejected")
        } catch let error as APIError {
            guard case .unexpectedDocumentResponse = error else {
                return XCTFail("Expected unexpectedDocumentResponse for 302, got \(error)")
            }
        }

        // 4. Cross-origin 200 JSON response URL is rejected.
        DocumentReadProtocol.responseURL = URL(string: "https://other.invalid/api/files/read?path=/workspace/design.md")!
        DocumentReadProtocol.status = 200
        DocumentReadProtocol.headers = ["Content-Type": "application/json"]
        DocumentReadProtocol.body = Data(#"{"kind":"text","content":"spoof","encoding":"utf-8","category":"markdown"}"#.utf8)
        do {
            _ = try await api.readFile(path: "/workspace/design.md", cwd: "/workspace")
            XCTFail("Expected cross-origin response URL to be rejected")
        } catch let error as APIError {
            guard case .unexpectedDocumentResponse = error else {
                return XCTFail("Expected unexpectedDocumentResponse for cross-origin URL, got \(error)")
            }
        }

        // 5. 401 and 403 auth rejections surface as HTTP auth errors.
        for authStatus in [401, 403] {
            DocumentReadProtocol.responseURL = nil
            DocumentReadProtocol.status = authStatus
            DocumentReadProtocol.headers = ["Content-Type": "application/json"]
            DocumentReadProtocol.body = Data(#"{"error":"Authentication required"}"#.utf8)
            do {
                _ = try await api.readFile(path: "/workspace/design.md", cwd: "/workspace")
                XCTFail("Expected HTTP \(authStatus) to throw")
            } catch let error as APIError {
                guard case .http(let status, _) = error, status == authStatus else {
                    return XCTFail("Expected HTTP \(authStatus), got \(error)")
                }
            }
        }

        // 6. Preview image fetch rejects HTML sign-in pages and accepts same-origin image bytes.
        DocumentReadProtocol.responseURL = nil
        DocumentReadProtocol.status = 200
        DocumentReadProtocol.headers = ["Content-Type": "text/html"]
        DocumentReadProtocol.body = Data("<html>Login</html>".utf8)
        do {
            _ = try await api.readPreviewImageData(previewURL: "/preview/workspace/diagram.png")
            XCTFail("Expected non-image preview response to be rejected")
        } catch let error as APIError {
            guard case .unexpectedDocumentResponse = error else {
                return XCTFail("Expected unexpectedDocumentResponse for HTML preview, got \(error)")
            }
        }

        DocumentReadProtocol.responseURL = nil
        DocumentReadProtocol.status = 200
        DocumentReadProtocol.headers = ["Content-Type": "image/png"]
        DocumentReadProtocol.body = Data([0x89, 0x50, 0x4E, 0x47])
        let png = try await api.readPreviewImageData(previewURL: "/preview/workspace/diagram.png")
        XCTAssertEqual(png, Data([0x89, 0x50, 0x4E, 0x47]))
    }

    func testCanceledOrStaleDocumentRequestNeverPublishesErrorState() {
        let first = UUID()
        let second = UUID()

        XCTAssertTrue(
            DocumentSheetView.shouldPublishLoadResult(
                requestedEntryID: first, currentEntryID: first, isCancelled: false
            )
        )
        XCTAssertTrue(
            DocumentSheetView.shouldPublishLoadResult(
                requestedEntryID: first, currentEntryID: first, isCancelled: false,
                error: APIError.transport(underlying: URLError(.notConnectedToInternet))
            )
        )
        // Pressing Back cancels the in-flight sibling request or switches current.id.
        XCTAssertFalse(
            DocumentSheetView.shouldPublishLoadResult(
                requestedEntryID: first, currentEntryID: first, isCancelled: true
            )
        )
        XCTAssertFalse(
            DocumentSheetView.shouldPublishLoadResult(
                requestedEntryID: first, currentEntryID: second, isCancelled: false
            )
        )
        XCTAssertFalse(
            DocumentSheetView.shouldPublishLoadResult(
                requestedEntryID: first, currentEntryID: first, isCancelled: false,
                error: CancellationError()
            )
        )
        XCTAssertFalse(
            DocumentSheetView.shouldPublishLoadResult(
                requestedEntryID: first, currentEntryID: first, isCancelled: false,
                error: URLError(.cancelled)
            )
        )
        XCTAssertFalse(
            DocumentSheetView.shouldPublishLoadResult(
                requestedEntryID: first, currentEntryID: first, isCancelled: false,
                error: APIError.transport(underlying: URLError(.cancelled))
            )
        )
    }

    func testEarlierContextActionLoadsContinuationHistoryBeforeRejectingAnchor() {
        let seg0 = ProductConversationSegment(
            segment_ordinal: 0,
            transcript_row_id: "row-0",
            slug: nil,
            title: nil,
            messages: [
                Message(
                    message_id: "msg-oldest",
                    conversation_id: "row-0",
                    sequence_id: 1,
                    message_type: "user",
                    content: .object(["text": .string("oldest")]),
                    display_data: nil,
                    created_at: nil
                )
            ],
            handoff: nil
        )
        let seg1 = ProductConversationSegment(
            segment_ordinal: 1,
            transcript_row_id: "row-1",
            slug: nil,
            title: nil,
            messages: [
                Message(
                    message_id: "msg-mid",
                    conversation_id: "row-1",
                    sequence_id: 2,
                    message_type: "agent",
                    content: .object(["text": .string("mid")]),
                    display_data: nil,
                    created_at: nil
                )
            ],
            handoff: nil
        )

        // When earlierSegments starts empty on a continued conversation, fetch history first instead of rejecting.
        XCTAssertEqual(
            LinkedMessage.earlierContextAction(
                messageID: "msg-oldest",
                segments: [],
                canLoadEarlierHistory: true,
                isLoadingEarlier: false,
                hasCheckedEarlierHistory: false
            ),
            .loadEarlierHistory
        )

        // While the continuation history fetch is in flight, wait without clearing or alerting.
        XCTAssertEqual(
            LinkedMessage.earlierContextAction(
                messageID: "msg-oldest",
                segments: [],
                canLoadEarlierHistory: true,
                isLoadingEarlier: true,
                hasCheckedEarlierHistory: false
            ),
            .wait
        )

        // Once segments load, reveal enough newest segments to reach the cited message (oldest-first)
        // and carry the exact segmentRowID so TranscriptCollection scrolls to that historical row.
        XCTAssertEqual(
            LinkedMessage.earlierContextAction(
                messageID: "msg-oldest",
                segments: [seg0, seg1],
                canLoadEarlierHistory: true,
                canRevealEarlierRows: true,
                isLoadingEarlier: false,
                hasCheckedEarlierHistory: true
            ),
            .revealAndJump(neededLoaded: 2, segmentRowID: "row-0")
        )
        XCTAssertEqual(
            LinkedMessage.earlierContextAction(
                messageID: "msg-mid",
                segments: [seg0, seg1],
                canLoadEarlierHistory: true,
                canRevealEarlierRows: true,
                isLoadingEarlier: false,
                hasCheckedEarlierHistory: true
            ),
            .revealAndJump(neededLoaded: 1, segmentRowID: "row-1")
        )

        // When older live pages remain unloaded, TranscriptCollection hides earlier rows behind
        // `.loadOlder`, so earlierContextAction fails closed instead of issuing an unresolvable jump.
        XCTAssertEqual(
            LinkedMessage.earlierContextAction(
                messageID: "msg-oldest",
                segments: [seg0, seg1],
                canLoadEarlierHistory: true,
                canRevealEarlierRows: false,
                isLoadingEarlier: false,
                hasCheckedEarlierHistory: true
            ),
            .notFound
        )

        // Only after checking continuation history (or when none can exist) report notFound.
        XCTAssertEqual(
            LinkedMessage.earlierContextAction(
                messageID: "msg-missing",
                segments: [seg0, seg1],
                canLoadEarlierHistory: true,
                isLoadingEarlier: false,
                hasCheckedEarlierHistory: true
            ),
            .notFound
        )
        XCTAssertEqual(
            LinkedMessage.earlierContextAction(
                messageID: "msg-missing",
                segments: [],
                canLoadEarlierHistory: false,
                isLoadingEarlier: false,
                hasCheckedEarlierHistory: false
            ),
            .notFound
        )
    }

    func testShouldOpenExternallyRejectsFileCustomCredentialAndSchemelessURLs() throws {
        for allowed in [
            "https://example.com/docs",
            "https://peer.example:8031/c/alpha-task",
            "http://127.0.0.1:8031/c/alpha",
            "mailto:user@example.com",
        ] {
            XCTAssertTrue(ConversationLink.shouldOpenExternally(try XCTUnwrap(URL(string: allowed))), allowed)
        }
        for blocked in [
            "file:///Users/example/.phoenix-ide/coordinator/evidence/example/design.md",
            "javascript:alert(1)",
            "data:text/html,unsafe",
            "phoenix://conversation/58cff20d-81c3-4655-b9d8-61fe615bda28",
            "vscode://file/workspace/src/main.rs",
            "https://user:secret@example.com/private",
            "/transcript",
            "/c/alpha#section",
        ] {
            XCTAssertFalse(ConversationLink.shouldOpenExternally(try XCTUnwrap(URL(string: blocked))), blocked)
        }
    }

    func testShareableURLResolvesRelativeInAppPathAgainstServerOrigin() throws {
        let server = try XCTUnwrap(URL(string: "https://phoenix.example:8031"))
        let subpathServer = try XCTUnwrap(URL(string: "https://phoenix.example:8031/phoenix/"))
        let relative = try XCTUnwrap(URL(string: "/c/alpha#message-m"))
        XCTAssertEqual(
            ConversationLink.shareableURL(for: relative, serverURL: server).absoluteString,
            "https://phoenix.example:8031/c/alpha#message-m"
        )
        XCTAssertEqual(
            ConversationLink.shareableURL(for: relative, serverURL: subpathServer).absoluteString,
            "https://phoenix.example:8031/phoenix/c/alpha#message-m"
        )
        let workspaceFile = try XCTUnwrap(URL(string: "evidence/example/design.md"))
        XCTAssertEqual(
            ConversationLink.shareableURL(for: workspaceFile, serverURL: server).relativeString,
            "evidence/example/design.md"
        )
    }
}
