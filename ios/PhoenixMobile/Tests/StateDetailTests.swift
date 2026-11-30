#if DEBUG
import SwiftUI
import XCTest
@testable import PhoenixMobile

@MainActor
final class StateDetailTests: XCTestCase {
    func testToolText() {
        XCTAssertEqual(StateDetailText.tool(name: "keyword_search", pending: 1), "Running keyword search")
        XCTAssertEqual(StateDetailText.tool(name: "bash", pending: 3), "3 tools pending")
    }

    func testUnrecognizedStateNeverShowsItsTypeName() {
        let state: JSONValue = .object(["type": .string("made_up_state")])
        XCTAssertEqual(ConversationState.parse(state), .other(type: "made_up_state"))
        XCTAssertEqual(
            StateDetailText.unrecognized(presentationMode: "working", agentWorking: true, state: state),
            .working("Working…"))
        XCTAssertEqual(
            StateDetailText.unrecognized(presentationMode: "needs_action", agentWorking: false, state: state),
            .needsAction(title: "Action needed", footnote: "Handle this from the web UI."))
        XCTAssertEqual(
            StateDetailText.unrecognized(presentationMode: "error", agentWorking: false, state: state),
            .error("Something went wrong. See the web UI."))
        for mode in ["idle", "done", ""] {
            XCTAssertEqual(
                StateDetailText.unrecognized(presentationMode: mode, agentWorking: false, state: state),
                .none)
        }
    }

    func testServerMessageIsVerbatim() {
        let state: JSONValue = .object([
            "type": .string("made_up_state"), "message": .string("tool_call failed"),
        ])
        XCTAssertEqual(
            StateDetailText.unrecognized(presentationMode: "error", agentWorking: false, state: state),
            .error("tool_call failed"))
    }

    // MARK: - Bounded card

    func testHeightRule() {
        XCTAssertEqual(BoundedStateCard<EmptyView>.height(content: 80, available: 800), 80)
        XCTAssertEqual(BoundedStateCard<EmptyView>.height(content: 900, available: 800), 400)
        XCTAssertEqual(BoundedStateCard<EmptyView>.height(content: 900, available: 200), 120)
        XCTAssertEqual(BoundedStateCard<EmptyView>.height(content: 900, available: .infinity), 900)
    }

    func testShortCardTakesOnlyItsOwnHeight() throws {
        let host = Host(
            state: .error(message: "Short.", kind: .unknown), mode: "error",
            size: CGSize(width: 320, height: 568), type: .large)
        let scroll = try XCTUnwrap(host.cardScrollView)
        XCTAssertGreaterThan(scroll.bounds.height, 40)
        XCTAssertEqual(scroll.bounds.height, scroll.contentSize.height, accuracy: 1)
    }

    func testTallCardsStayBoundedAndScrollToTheirEnd() throws {
        for card in FixtureBoundedCard.allCases {
            let host = Host(
                state: card.state, mode: card == .error ? "error" : "needs_action",
                size: CGSize(width: 320, height: 260), type: .accessibility5)
            let scroll = try XCTUnwrap(host.cardScrollView, card.rawValue)
            XCTAssertEqual(scroll.bounds.height, 130, accuracy: 1, card.rawValue)
            XCTAssertGreaterThan(scroll.contentSize.height, scroll.bounds.height, card.rawValue)
            let end = CGPoint(x: 0, y: scroll.contentSize.height - scroll.bounds.height)
            scroll.setContentOffset(end, animated: false)
            XCTAssertEqual(scroll.contentOffset.y, end.y, accuracy: 1, card.rawValue)
            let composer = try XCTUnwrap(host.composerFrame, card.rawValue)
            XCTAssertLessThanOrEqual(composer.maxY, 261, card.rawValue)
            XCTAssertGreaterThanOrEqual(composer.minY, 129, card.rawValue)
        }
    }

    @MainActor
    private final class Host {
        private let window: UIWindow
        private let root: UIView

        init(state: ConversationState, mode: String, size: CGSize, type: DynamicTypeSize) {
            let view = VStack(spacing: 0) {
                Spacer(minLength: 0)
                StateDetailBody(
                    state: state, presentationMode: mode, agentWorking: false, isOnline: true,
                    acceptsActions: true, busy: false, convState: nil,
                    availableHeight: size.height, resolveNavigation: { $0 }, onAction: { _ in })
                ComposerInputRow(
                    draft: .constant(""), isOnline: true, canSend: false, showsCancel: false,
                    onSend: {}, onCancel: {}, attachmentControl: AnyView(EmptyView()))
            }
            .frame(width: size.width, height: size.height)
            .environment(\.dynamicTypeSize, type)
            let controller = UIHostingController(rootView: view)
            // The bare window lies under the status bar, and a ScrollView that
            // reaches the safe area grows into it. ConversationView keeps its
            // cards inside the safe area.
            controller.safeAreaRegions = []
            window = UIWindow(frame: CGRect(origin: .zero, size: size))
            window.rootViewController = controller
            window.isHidden = false
            root = controller.view
            root.frame = window.bounds
            for _ in 0..<5 {
                root.layoutIfNeeded()
                RunLoop.main.run(until: Date().addingTimeInterval(0.05))
            }
        }

        private func descendants(_ view: UIView) -> [UIView] {
            view.subviews.flatMap { [$0] + descendants($0) }
        }

        var cardScrollView: UIScrollView? {
            descendants(root).compactMap { $0 as? UIScrollView }
                .first { !($0 is UITextView) }
        }

        var composerFrame: CGRect? {
            let card = cardScrollView
            return descendants(root)
                .first { view in
                    (view is UITextField || view is UITextView)
                        && !(card.map { view.isDescendant(of: $0) } ?? false)
                }
                .map { $0.convert($0.bounds, to: root) }
        }
    }
}
#endif
