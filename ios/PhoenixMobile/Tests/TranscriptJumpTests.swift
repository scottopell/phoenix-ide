import SwiftUI
import XCTest

@testable import PhoenixMobile

/// A jump to a passage brings its message's row in and puts the passage in the middle
/// of the transcript: the transcript scrolls the row in, then hands the jump to the
/// block that draws the passage, which centres it as the row is laid out.
@MainActor
final class TranscriptJumpTests: XCTestCase {
    private static let text = "Before the table.\n\n| Key | Value |\n| --- | --- |\n| one | the target cell |\n\nAfter the table there is a needle in this paragraph."

    private static var target: Message {
        let text = Self.text.replacingOccurrences(of: "\n", with: "\\n")
        return try! JSONDecoder().decode(Message.self, from: Data(
            #"{"message_id":"m-target","sequence_id":50,"message_type":"agent","content":[{"type":"text","text":"\#(text)"}]}"#.utf8))
    }

    private static func filler(_ index: Int) -> Message {
        try! JSONDecoder().decode(Message.self, from: Data(
            #"{"message_id":"f\#(index)","sequence_id":\#(index < 50 ? index : index + 1),"message_type":"agent","content":[{"type":"text","text":"Filler \#(index), long enough to take more than one line of the screen when drawn."}]}"#.utf8))
    }

    private var messages: [Message] {
        (20..<50).map(Self.filler) + [Self.target] + (50..<80).map(Self.filler)
    }

    private func texts() -> [MarkdownText] {
        MarkdownMessage.contents(AgentMessageView.texts(Self.target.content)).flatMap(\.rows).flatMap(\.texts)
    }

    private func transcript(jump: MarkdownJump? = nil) throws -> (TranscriptCollectionController, UIWindow) {
        let scene = try XCTUnwrap(UIApplication.shared.connectedScenes.compactMap { $0 as? UIWindowScene }.first)
        let window = UIWindow(windowScene: scene)
        window.frame = CGRect(x: 0, y: 0, width: 390, height: 700)
        let controller = TranscriptCollectionController()
        window.rootViewController = controller
        window.isHidden = false
        update(controller, jump: jump)
        RunLoop.main.run(until: Date().addingTimeInterval(0.8))
        return (controller, window)
    }

    private func update(_ controller: TranscriptCollectionController, jump: MarkdownJump?) {
        controller.update(
            messages: messages, toolIndex: [:], streamingText: "", streamingRequestId: nil,
            environment: TranscriptRowEnvironment(values: EnvironmentValues(), model: nil), jump: jump)
    }

    private func all(_ view: UIView) -> [UIView] { [view] + view.subviews.flatMap { all($0) } }

    /// The passage's middle, against the middle of what the transcript shows.
    private func offCentre(_ passage: CGRect, in view: UIView, _ scroll: UIScrollView) -> CGFloat {
        view.convert(passage, to: scroll).midY - scroll.bounds.midY
    }

    func testAJumpIntoAParagraphOfARowNotOnScreenCentresThePassage() throws {
        let (controller, window) = try transcript()
        defer { window.isHidden = true }
        let scroll = try XCTUnwrap(controller.collectionView)
        func paragraph() -> MarkdownTextView? {
            all(scroll).compactMap { $0 as? MarkdownTextView }.first { $0.text.contains("needle") }
        }
        if let shown = paragraph() {
            XCTAssertFalse(scroll.bounds.intersects(shown.convert(shown.bounds, to: scroll)), "the row is not on screen")
        }
        let text = try XCTUnwrap(texts().first { $0.string.contains("needle") })
        let range = (text.string as NSString).range(of: "needle")
        update(controller, jump: MarkdownJump(messageID: "m-target", blockIndex: Int(try XCTUnwrap(text.blockIndex)), range: range))
        RunLoop.main.run(until: Date().addingTimeInterval(1))
        let view = try XCTUnwrap(paragraph(), "the row is drawn")
        let off = offCentre(view.rect(of: range), in: view, scroll)
        XCTAssertLessThan(abs(off), 2, "the passage is \(off) pt from the middle")
    }

    func testAJumpIntoATableCellOfARowNotOnScreenCentresThePassage() throws {
        let (controller, window) = try transcript()
        defer { window.isHidden = true }
        let scroll = try XCTUnwrap(controller.collectionView)
        func canvas() -> MarkdownTableCanvasView? {
            all(scroll).compactMap { $0 as? MarkdownTableCanvasView }.first { $0.messageID == "m-target" }
        }
        if let shown = canvas() {
            XCTAssertFalse(scroll.bounds.intersects(shown.convert(shown.bounds, to: scroll)), "the row is not on screen")
        }
        let text = try XCTUnwrap(texts().first { $0.string == "the target cell" })
        let range = (text.string as NSString).range(of: "target")
        update(controller, jump: MarkdownJump(messageID: "m-target", blockIndex: Int(try XCTUnwrap(text.blockIndex)), range: range))
        RunLoop.main.run(until: Date().addingTimeInterval(1))
        let view = try XCTUnwrap(canvas(), "the row is drawn")
        let cell = try XCTUnwrap(view.cells.first { $0.string == "the target cell" })
        let off = offCentre(cell.geometry.rect(of: range), in: view, scroll)
        XCTAssertLessThan(abs(off), 2, "the passage is \(off) pt from the middle")
    }
}
