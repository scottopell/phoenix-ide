#if DEBUG
import SwiftUI

/// The image renderer's fixture: each kind of image result.
extension FixtureScenario {
    static var imagesScenario: FixtureScenario {
        FixtureScenario(
            id: .images,
            title: "Images",
            summary: "Image results: a file read, a screenshot of an element, an older row's image, and one that cannot be decoded.",
            screen: .init(
                title: "Images",
                isOnline: true,
                cacheNote: nil,
                connectionNote: nil,
                storageWarning: nil,
                messages: imageMessages,
                toolIndex: imageToolIndex,
                streamingText: "",
                statePayload: .object(["type": .string("idle")]),
                presentationMode: "idle",
                requiresAction: false,
                bannerStyle: .info,
                bannerTitle: "Images fixture",
                bannerDetail: "Each image result as the server sends it.",
                accessibilityID: "fixture.footer.images"))
    }

    /// A picture drawn here, as base64 PNG: no file is read.
    private static func picture(_ text: String, _ color: UIColor, size: CGSize) -> String {
        UIGraphicsImageRenderer(size: size).pngData { context in
            color.setFill()
            context.fill(CGRect(origin: .zero, size: size))
            (text as NSString).draw(
                at: CGPoint(x: 16, y: 16),
                withAttributes: [.font: UIFont.boldSystemFont(ofSize: 28), .foregroundColor: UIColor.white])
        }.base64EncodedString()
    }

    private static let imageCases: [(id: String, tool: String, input: JSONValue, content: JSONValue, display: JSONValue?)] = {
        let image = { (data: String) in JSONValue.object(["media_type": .string("image/png"), "data": .string(data)]) }
        return [
            ("tool-image-read", "read_image", .object(["path": .string("docs/diagram.png")]),
             .object(["content": .string("Read docs/diagram.png"),
                      "images": .array([image(picture("diagram.png", .systemBlue, size: CGSize(width: 480, height: 300)))])]),
             nil),
            ("tool-image-shot", "browser_take_screenshot", .object(["selector": .string("#checkout")]),
             .object(["content": .string("Screenshot taken (saved as /tmp/screenshot.png)"),
                      "images": .array([image(picture("#checkout", .systemTeal, size: CGSize(width: 390, height: 600)))])]),
             .object(["artifact_path": .string("/tmp/screenshot.png")])),
            ("tool-image-legacy", "read_image", .object(["path": .string("old/photo.png")]),
             .object(["content": .string("Read old/photo.png")]),
             .object(["type": .string("image"), "media_type": .string("image/png"),
                      "data": .string(picture("older row", .systemIndigo, size: CGSize(width: 300, height: 200)))])),
            ("tool-image-broken", "read_image", .object(["path": .string("broken.png")]),
             .object(["content": .string("Read broken.png"), "images": .array([image("bm90IGFuIGltYWdl")])]),
             nil),
        ]
    }()

    static var imageMessages: [Message] {
        var messages: [Message] = [
            .init(
                message_id: "m-images-agent",
                conversation_id: "fixture-conv",
                sequence_id: 1,
                message_type: "agent",
                content: .array([.object(["type": .string("text"), "text": .string("Four images:")])]
                    + imageCases.map { item in
                        .object([
                            "type": .string("tool_use"), "id": .string(item.id),
                            "name": .string(item.tool), "input": item.input,
                        ])
                    }),
                display_data: nil,
                created_at: "2025-01-02T03:04:15Z"),
        ]
        for (index, item) in imageCases.enumerated() {
            var content = item.content
            if case .object(var object) = content {
                object["tool_use_id"] = .string(item.id)
                content = .object(object)
            }
            messages.append(.init(
                message_id: "m-images-result-\(index)",
                conversation_id: "fixture-conv",
                sequence_id: Int64(2 + index),
                message_type: "tool",
                content: content,
                display_data: item.display,
                created_at: "2025-01-02T03:04:16Z"))
        }
        return messages
    }

    static var imageToolIndex: [String: ToolUseRef] {
        Dictionary(uniqueKeysWithValues: imageCases.map { ($0.id, ToolUseRef(name: $0.tool, input: $0.input)) })
    }
}
#endif
