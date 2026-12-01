import SwiftUI
import XCTest

@testable import PhoenixMobile

/// Where the transcript is while a reply arrives.
@MainActor
final class TranscriptFollowTests: XCTestCase {
    @Observable
    final class Model {
        var text: String
        var height: CGFloat = 500
        init(_ text: String) { self.text = text }
    }

    private struct Screen: View {
        let model: Model
        let messages: [Message]
        var body: some View {
            ConversationTranscriptView(
                messages: messages, toolIndex: [:], streamingText: model.text,
                streamingRequestId: "follow")
                .frame(width: 390, height: model.height)
                .frame(height: 600, alignment: .top)
        }
    }

    private var window: UIWindow?

    private func settle(_ seconds: TimeInterval = 0.4) {
        RunLoop.main.run(until: Date().addingTimeInterval(seconds))
        window?.rootViewController?.view.layoutIfNeeded()
    }

    private func transcript(_ model: Model) throws -> UIScrollView {
        let messages = try (0..<30).map { index in
            try JSONDecoder().decode(Message.self, from: Data(
                #"{"message_id":"f\#(index)","sequence_id":\#(index + 1),"message_type":"agent","content":[{"type":"text","text":"Message \#(index), long enough that it takes up more than a single line of the screen."}]}"#.utf8))
        }
        let scene = try XCTUnwrap(UIApplication.shared.connectedScenes.compactMap { $0 as? UIWindowScene }.first)
        let window = UIWindow(windowScene: scene)
        window.frame = CGRect(x: 0, y: 0, width: 390, height: 600)
        window.rootViewController = UIHostingController(rootView: Screen(model: model, messages: messages))
        window.isHidden = false
        self.window = window
        settle(0.8)
        func all(_ view: UIView) -> [UIView] { [view] + view.subviews.flatMap { all($0) } }
        return try XCTUnwrap(all(window).compactMap { $0 as? UIScrollView }
            .filter { !($0 is UITextView) }.max { $0.contentSize.height < $1.contentSize.height })
    }

    /// How far the streaming text's end is below the transcript's edge. The content's
    /// height is an estimate in a lazy stack, and says nothing.
    private func below(_ view: UIScrollView) -> CGFloat {
        func all(_ view: UIView) -> [UIView] { [view] + view.subviews.flatMap { all($0) } }
        let text = all(view).compactMap { $0 as? UITextView }.first {
            $0.window != nil && ($0.text.hasPrefix("Start.") || $0.text.hasPrefix("The first words"))
        }
        guard let text else { return .infinity }
        return text.convert(text.bounds, to: view).maxY - view.bounds.maxY
    }

    private func grow(_ model: Model, _ times: Int = 6) {
        for index in 0..<times {
            model.text += " more words that arrive, number \(index), and wrap onto another line"
            settle(0.25)
        }
    }

    func testAtTheBottomItFollowsWhatArrives() throws {
        let model = Model("Start.")
        let view = try transcript(model)
        XCTAssertLessThan(below(view), 1)
        grow(model)
        XCTAssertLessThan(below(view), 1)
    }

    func testAReplyThatStartsIsShown() throws {
        let model = Model("")
        let view = try transcript(model)
        model.text = "The first words of a reply."
        settle()
        XCTAssertLessThan(below(view), 1)
        grow(model)
        XCTAssertLessThan(below(view), 1)
    }

    func testAReaderFarUpIsNotMoved() throws {
        let model = Model("Start.")
        let view = try transcript(model)
        for up in [400, 900, 1_500] as [CGFloat] {
            view.contentOffset.y = max(0, view.contentOffset.y - up)
            settle()
            XCTAssertGreaterThan(below(view), 200, "at \(up)")
            let place = view.contentOffset.y
            grow(model, 3)
            XCTAssertEqual(view.contentOffset.y, place, accuracy: 2, "at \(up)")
        }
    }

    func testABubbleThatComesBackIntoViewMovesNothing() throws {
        let model = Model("Start.")
        let view = try transcript(model)
        grow(model, 12)
        let bottom = view.contentOffset.y
        view.contentOffset.y = 0
        settle()
        model.text += " and a few more words that arrive meanwhile, over several lines of the bubble"
        settle()
        view.contentOffset.y = bottom - 250
        settle()
        XCTAssertEqual(view.contentOffset.y, bottom - 250, accuracy: 2)
    }

    func testAReaderInsideALongReplyIsNotMoved() throws {
        let model = Model("Start.")
        let view = try transcript(model)
        grow(model, 12)
        view.contentOffset.y -= 200
        settle()
        let place = view.contentOffset.y
        grow(model, 4)
        XCTAssertEqual(view.contentOffset.y, place, accuracy: 2)
    }

    func testAReaderWhoReturnsToTheBottomIsFollowedAgain() throws {
        let model = Model("Start.")
        let view = try transcript(model)
        view.contentOffset.y -= 1_500
        settle()
        for _ in 0..<40 where below(view) > 0 {
            view.contentOffset.y += min(below(view), 200)
            settle(0.05)
        }
        settle()
        XCTAssertLessThan(below(view), 1)
        grow(model)
        XCTAssertLessThan(below(view), 1)
    }

    /// It grows downwards from where the user tapped. At the very bottom the scroll
    /// view keeps the bottom in view by itself, so this is a little above.
    func testOpeningADisclosureNearTheBottomMovesNothing() throws {
        let body = String(repeating: "A long body that is hidden at first. ", count: 30)
        let source = "Start.\n\n<details><summary>S</summary>\n\n\(body)\n\n</details>"
        let content = MarkdownContent(ordinal: 0, document: MarkdownParser.parse(source))
        guard case .summary(let text, _) = content.rows[1].kind else { return XCTFail("summary") }
        let view = try transcript(Model(source))
        view.contentOffset.y -= 60
        settle()
        let place = view.contentOffset.y
        let key = MarkdownExpansion.key(
            content.rows[1], text, messageID: MarkdownExpansion.streamingID("follow"))
        MarkdownExpansion.shared.set(key, open: true)
        settle()
        XCTAssertEqual(view.contentOffset.y, place, accuracy: 2)
        XCTAssertGreaterThan(view.contentSize.height, view.bounds.maxY + 300, "it did open")
        MarkdownExpansion.shared.set(key, open: false)
    }

    func testTheBottomStaysInViewWhenTheKeyboardTakesSpace() throws {
        let model = Model("Start.")
        let view = try transcript(model)
        grow(model, 3)
        model.height = 260
        settle()
        XCTAssertLessThan(below(view), 1)
        grow(model, 3)
        XCTAssertLessThan(below(view), 1)
    }
}
