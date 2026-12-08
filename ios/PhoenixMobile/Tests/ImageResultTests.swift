import XCTest

@testable import PhoenixMobile

/// Where a tool result's images are read from, and what the card says they show.
final class ImageResultTests: XCTestCase {
    private let png = JSONValue.object(["media_type": .string("image/png"), "data": .string("iVBORw0KGgo=")])

    func testTheTypedImagesComeFirst() {
        let content = JSONValue.object(["content": .string("Read a.png"), "images": .array([png, png])])
        let legacy = JSONValue.object(["type": .string("image"), "media_type": .string("image/jpeg"), "data": .string("x")])
        let images = ToolResultImage.all(content: content, displayData: legacy)
        XCTAssertEqual(images.map(\.media_type), ["image/png", "image/png"])
    }

    func testOlderRowsCarryTheImageInDisplayDataOrAsText() {
        let legacy = JSONValue.object(["type": .string("image"), "media_type": .string("image/jpeg"), "data": .string("x")])
        XCTAssertEqual(
            ToolResultImage.all(content: .object(["content": .string("Screenshot taken")]), displayData: legacy),
            [ToolResultImage(media_type: "image/jpeg", data: "x")])
        let text = #"{"type":"image","media_type":"image/png","data":"y"}"#
        XCTAssertEqual(
            ToolResultImage.all(content: .object(["content": .string(text)]), displayData: nil),
            [ToolResultImage(media_type: "image/png", data: "y")])
    }

    func testWhatIsNotAnImageGivesNone() {
        XCTAssertEqual(ToolResultImage.all(content: .object(["content": .string("no image")]), displayData: nil), [])
        XCTAssertEqual(
            ToolResultImage.all(
                content: .object(["images": .array([.object(["media_type": .string("image/png")])])]),
                displayData: .object(["artifact_path": .string("/tmp/s.png")])),
            [], "no data, and a screenshot's artifact path is not an image")
        XCTAssertEqual(
            ToolResultImage.all(content: .object(["content": .string(#"{"type":"text","data":"z"}"#)]), displayData: nil),
            [])
    }

    /// The result's text is kept, as where a screenshot was saved; an older row's image
    /// as JSON text is not shown as text.
    func testTheResultTextIsKeptUnlessItIsTheImage() {
        XCTAssertEqual(
            ImageResultCard.detail("Screenshot taken (saved as /tmp/shot-1.png)"),
            "Screenshot taken (saved as /tmp/shot-1.png)")
        XCTAssertEqual(ImageResultCard.detail(#"{"type":"image","media_type":"image/png","data":"y"}"#), "")
        XCTAssertEqual(ImageResultCard.detail("  "), "")
    }

    func testTheCaptionNamesWhatTheImageIsOf() {
        XCTAssertEqual(ImageResultCard.caption(toolName: "read_image", input: .object(["path": .string("docs/a.png")])), "docs/a.png")
        XCTAssertEqual(
            ImageResultCard.caption(toolName: "browser_take_screenshot", input: .object(["selector": .string("#main")])),
            "screenshot of #main")
        XCTAssertEqual(ImageResultCard.caption(toolName: "browser_take_screenshot", input: .object([:])), "screenshot")
    }
}
