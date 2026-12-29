import SwiftUI
import UIKit

/// Which message a tool result is, for cards that link to it on the web.
struct ToolResultOrigin: Equatable {
    let messageID: String
    let conversationID: String?
}

/// A `present_svg` result: the reference the server published. The app does not draw
/// the SVG itself (REQ-IOS-010); the web does.
struct SvgArtifact: Equatable {
    let artifactID: String
    let conversationID: String
    let title: String
    let description: String
    let width: Double
    let height: Double

    /// Accepts only what the web's `svgArtifactFromResult` accepts.
    init?(resultText text: String, conversationID owner: String?) {
        guard text.utf16.count <= 16_384,
              let data = text.data(using: .utf8),
              let value = try? JSONDecoder().decode(JSONValue.self, from: data),
              let artifactID = value["artifact_id"]?.stringValue, Self.isIdentifier(artifactID),
              let conversationID = value["conversation_id"]?.stringValue,
              Self.isConversationIdentifier(conversationID), conversationID == owner,
              let title = value["title"]?.stringValue, Self.isBounded(title, 200),
              let description = value["description"]?.stringValue, Self.isBounded(description, 2_000),
              let width = value["width"]?.numberValue, Self.isDimension(width),
              let height = value["height"]?.numberValue, Self.isDimension(height),
              value["validation"]?.stringValue == "accepted_static_svg"
        else { return nil }
        self.artifactID = artifactID
        self.conversationID = conversationID
        self.title = title
        self.description = description
        self.width = width
        self.height = height
    }

    /// The conversation on the web, pinned to this transcript and opened at the result.
    func webURL(serverURL: String, messageID: String) -> URL? {
        guard let base = URL(string: serverURL),
              base.scheme == "https" || base.scheme == "http", base.host != nil,
              var components = URLComponents(
                url: base.appendingPathComponent("c").appendingPathComponent(conversationID),
                resolvingAgainstBaseURL: false)
        else { return nil }
        components.queryItems = [URLQueryItem(name: "source_transcript", value: conversationID)]
        components.fragment = "message-\(messageID)"
        return components.url
    }

    private static func isIdentifier(_ value: String) -> Bool {
        !value.isEmpty && value.utf16.count <= 128
            && value.unicodeScalars.allSatisfy { $0.isASCII && (CharacterSet.alphanumerics.contains($0) || $0 == "_" || $0 == "-") }
    }

    private static func isConversationIdentifier(_ value: String) -> Bool {
        if isIdentifier(value) { return true }
        let uuid: Substring?
        if value.utf16.count == 45, value.hasPrefix("urn:uuid:") {
            uuid = value.dropFirst(9)
        } else if value.utf16.count == 38, value.hasPrefix("{"), value.hasSuffix("}") {
            uuid = value.dropFirst().dropLast()
        } else {
            uuid = nil
        }
        guard let uuid else { return false }
        let groups = uuid.split(separator: "-", omittingEmptySubsequences: false)
        return groups.map(\.count) == [8, 4, 4, 4, 12]
            && groups.allSatisfy { $0.unicodeScalars.allSatisfy { $0.isASCII && CharacterSet(charactersIn: "0123456789abcdefABCDEF").contains($0) } }
    }

    private static func isBounded(_ value: String, _ limit: Int) -> Bool {
        !value.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty && value.unicodeScalars.count <= limit
    }

    private static func isDimension(_ value: Double) -> Bool {
        value.isFinite && value > 0 && value <= 16_384
    }
}

/// A presented SVG: its title and description, and a link to see it on the web.
struct SvgArtifactCard: View {
    let artifact: SvgArtifact
    let messageID: String
    @Environment(\.sourceServerURL) private var serverURL

    var body: some View {
        VStack(alignment: .leading, spacing: 4) {
            Label {
                Text(artifact.title)
                    .font(.subheadline.weight(.semibold))
                    .toolTextSelectable(artifact.title)
            } icon: {
                Image(systemName: "photo.on.rectangle")
                    .foregroundStyle(.secondary)
            }
            Text(artifact.description)
                .font(.caption)
                .foregroundStyle(.secondary)
                .toolTextSelectable(artifact.description)
            HStack(spacing: 8) {
                Text("SVG \(Int(artifact.width.rounded())) × \(Int(artifact.height.rounded()))")
                    .font(.caption2.monospacedDigit())
                    .foregroundStyle(.tertiary)
                Spacer(minLength: 0)
                if let url = artifact.webURL(serverURL: serverURL, messageID: messageID) {
                    Button {
                        UIApplication.shared.open(url)
                    } label: {
                        Label("Open on the web", systemImage: "safari")
                            .font(.caption)
                    }
                    .buttonStyle(.plain)
                    .foregroundStyle(.tint)
                    .accessibilityIdentifier("tool.presentSvg.open")
                } else {
                    Text("Shown on the web")
                        .font(.caption)
                        .foregroundStyle(.secondary)
                }
            }
        }
        .padding(8)
        .frame(maxWidth: .infinity, alignment: .leading)
        .background(Color(.tertiarySystemBackground))
        .overlay(
            RoundedRectangle(cornerRadius: 8)
                .strokeBorder(Color(.separator), lineWidth: 0.5))
        .clipShape(RoundedRectangle(cornerRadius: 8))
        .accessibilityElement(children: .contain)
        .accessibilityIdentifier("tool.presentSvg")
    }
}
