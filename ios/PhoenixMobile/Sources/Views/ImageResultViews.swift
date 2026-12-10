import SwiftUI

/// One image a tool returned, as `{media_type, data}` with base64 data.
struct ToolResultImage: Decodable, Equatable {
    let media_type: String
    let data: String

    /// The images of a result: the typed `images` of its content, where `read_image` and
    /// `browser_take_screenshot` put them; else, for rows written before that channel,
    /// an image in `display_data` or an image as the result's JSON text.
    static func all(content: JSONValue, displayData: JSONValue?) -> [ToolResultImage] {
        if let images = content["images"]?.arrayValue {
            let decoded = images.compactMap(decode)
            if !decoded.isEmpty { return decoded }
        }
        if let legacy = displayData.flatMap(decodeLegacy) { return [legacy] }
        let text = content["content"]?.stringValue ?? content["result"]?.stringValue ?? ""
        if let data = text.data(using: .utf8),
           let json = try? JSONDecoder().decode(JSONValue.self, from: data),
           let legacy = decodeLegacy(json)
        {
            return [legacy]
        }
        return []
    }

    private static func decode(_ value: JSONValue) -> ToolResultImage? {
        guard let data = try? JSONEncoder().encode(value),
              let image = try? JSONDecoder().decode(ToolResultImage.self, from: data),
              !image.data.isEmpty
        else { return nil }
        return image
    }

    /// `{type: "image", media_type, data}`.
    private static func decodeLegacy(_ value: JSONValue) -> ToolResultImage? {
        guard value["type"]?.stringValue == "image" else { return nil }
        return decode(value)
    }
}

/// A `read_image` or `browser_take_screenshot` result: what was looked at, and the
/// images, each opened full screen on a tap.
struct ImageResultCard: View {
    let images: [ToolResultImage]
    let caption: String
    /// The result's text, such as where a screenshot was saved: kept, and copyable.
    var detail = ""
    @RowLocal private var shown: ShownImage? = nil

    static let thumbnailHeight: CGFloat = 160

    private struct ShownImage: Identifiable {
        let id: Int
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 6) {
            Label(caption, systemImage: "photo")
                .font(.caption.monospaced())
                .foregroundStyle(.secondary)
                .lineLimit(1)
                .truncationMode(.head)
            if !detail.isEmpty {
                Text(detail)
                    .font(.caption2.monospaced())
                    .foregroundStyle(.secondary)
                    .lineLimit(3)
                    .toolTextSelectable(detail)
                    .accessibilityIdentifier("tool.image.detail")
            }
            ScrollView(.horizontal, showsIndicators: false) {
                HStack(spacing: 6) {
                    ForEach(Array(images.enumerated()), id: \.offset) { index, image in
                        Button {
                            shown = ShownImage(id: index)
                        } label: {
                            // One height whether decoded or not: the card does not change
                            // size when the image arrives. A maximum height hung the main
                            // thread on iPhone SE (tasks/42038).
                            Base64ImageView(base64: image.data)
                                .frame(height: Self.thumbnailHeight)
                                .clipShape(RoundedRectangle(cornerRadius: 8))
                        }
                        .buttonStyle(.plain)
                        .accessibilityLabel(images.count > 1 ? "Image \(index + 1) of \(images.count), \(caption)" : caption)
                        .accessibilityHint("Opens it full screen")
                        .accessibilityIdentifier("tool.image.thumbnail")
                    }
                }
            }
        }
        .accessibilityElement(children: .contain)
        .accessibilityIdentifier("tool.imageResult")
        .fullScreenCover(item: $shown) { item in
            FullScreenToolImage(image: images[item.id], caption: caption) { shown = nil }
        }
    }
}

/// One tool image filling the screen, with Done.
private struct FullScreenToolImage: View {
    let image: ToolResultImage
    let caption: String
    let close: () -> Void

    var body: some View {
        NavigationStack {
            ScrollView([.horizontal, .vertical]) {
                Base64ImageView(base64: image.data)
                    .containerRelativeFrame([.horizontal, .vertical])
            }
            .background(Color.black)
            .navigationTitle(caption)
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .confirmationAction) {
                    Button("Done", action: close)
                        .accessibilityIdentifier("tool.image.done")
                }
            }
        }
    }
}

extension ImageResultCard {
    /// The result's text, unless it is the image itself, as an older row's JSON is.
    static func detail(_ resultText: String) -> String {
        let text = resultText.trimmingCharacters(in: .whitespacesAndNewlines)
        return text.hasPrefix("{") && text.contains("\"type\"") ? "" : text
    }

    /// What the image is of: the file read, or the page or element captured.
    static func caption(toolName: String, input: JSONValue?) -> String {
        switch toolName {
        case "read_image":
            return input?["path"]?.stringValue ?? "image"
        default:
            if let selector = input?["selector"]?.stringValue, !selector.isEmpty {
                return "screenshot of \(selector)"
            }
            return "screenshot"
        }
    }
}
