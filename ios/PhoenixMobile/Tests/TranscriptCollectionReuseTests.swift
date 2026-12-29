import SwiftUI
import XCTest

@testable import PhoenixMobile

/// A cell the collection transcript (ADR-370) reuses for another row draws that row only:
/// nothing of the row it drew before, such as a selection in its text, comes with it.
@MainActor
final class TranscriptCollectionReuseTests: XCTestCase {
    private var window: UIWindow?

    private static func message(_ index: Int) -> Message {
        try! JSONDecoder().decode(Message.self, from: Data(
            #"{"message_id":"r\#(index)","sequence_id":\#(index + 1),"message_type":"agent","content":[{"type":"text","text":"Message \#(index), long enough that it takes up more than a single line of the screen."}]}"#.utf8))
    }

    private func spin(_ seconds: TimeInterval = 0.3) {
        RunLoop.main.run(until: Date().addingTimeInterval(seconds))
        window?.rootViewController?.view.layoutIfNeeded()
    }

    private func textViews() -> [MarkdownTextView] {
        // Cells kept for reuse are hidden: only what is shown counts.
        func all(_ view: UIView) -> [UIView] { view.isHidden ? [] : [view] + view.subviews.flatMap { all($0) } }
        return window.map { all($0).compactMap { $0 as? MarkdownTextView } } ?? []
    }

    func testASelectionStaysWithItsRowWhenItsCellIsReused() throws {
        let scene = try XCTUnwrap(UIApplication.shared.connectedScenes.compactMap { $0 as? UIWindowScene }.first)
        let window = UIWindow(windowScene: scene)
        window.frame = CGRect(x: 0, y: 0, width: 390, height: 700)
        let controller = TranscriptCollectionController()
        window.rootViewController = controller
        window.isHidden = false
        self.window = window
        controller.update(
            messages: (0..<80).map(Self.message), toolIndex: [:], streamingText: "",
            streamingRequestId: nil, environment: TranscriptRowEnvironment(values: EnvironmentValues(), model: nil))
        spin(0.8)

        let selected = try XCTUnwrap(textViews().first { $0.text.hasPrefix("Message 79") }, "the last row is drawn")
        let selection = try XCTUnwrap(controller.textSelection)
        let selecting = try XCTUnwrap(
            selection.begin(at: selected.convert(CGPoint(x: 8, y: 8), to: controller.collectionView)))
        selecting.select(NSRange(location: 0, length: 7))
        XCTAssertEqual(selecting.selectedText, "Message")

        // Up through the transcript: the last rows' cells are reused for earlier rows.
        let view = controller.collectionView!
        controller.scrollViewWillBeginDragging(view)
        for step in 1...12 {
            view.contentOffset.y = max(0, view.contentOffset.y - 600)
            spin(0.15)
            let isDrawn = textViews().contains { $0.text.hasPrefix("Message 79") }
            XCTAssertTrue(isDrawn || selection.current == nil, "step \(step): selected in another row")
        }
        // The row selected in is kept while it is, and its cell is reused once it is not.
        XCTAssertEqual(selection.current?.selectedText, "Message")
        selection.end()
        for _ in 1...3 {
            view.contentOffset.y = max(0, view.contentOffset.y - 600)
            spin(0.15)
        }
        XCTAssertNil(selection.current)
        XCTAssertFalse(textViews().contains { $0.text.hasPrefix("Message 79") }, "the last row's cell was reused")
    }
}
