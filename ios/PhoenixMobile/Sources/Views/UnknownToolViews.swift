import SwiftUI

/// Who a tool is, as its name says: an MCP tool is named `{server}__{tool}`
/// (crates/phoenix-tools/src/mcp.rs).
struct ToolIdentity: Equatable {
    let name: String
    /// The MCP server and the tool's own name on it, for an MCP tool.
    let mcp: (server: String, tool: String)?

    init(_ name: String) {
        self.name = name
        if let range = name.range(of: "__"), range.lowerBound != name.startIndex, range.upperBound != name.endIndex {
            mcp = (String(name[..<range.lowerBound]), String(name[range.upperBound...]))
        } else {
            mcp = nil
        }
    }

    static func == (lhs: ToolIdentity, rhs: ToolIdentity) -> Bool {
        lhs.name == rhs.name && lhs.mcp?.server == rhs.mcp?.server && lhs.mcp?.tool == rhs.mcp?.tool
    }

    /// The identity of a tool this app does not know, to badge; nil for a known tool, or
    /// when the call is not known.
    static func unknown(_ name: String?) -> ToolIdentity? {
        guard let name, ToolRenderer(toolName: name) == .generic else { return nil }
        return ToolIdentity(name)
    }

    /// What the badge says.
    var badge: String {
        if let mcp { return "MCP · \(mcp.server)" }
        return "not specially rendered"
    }
}

/// Marks a tool shown by the generic cards: an MCP tool by its server, any other as
/// not specially rendered, so a tool without its own renderer is never mistaken for one.
struct UnknownToolBadge: View {
    let identity: ToolIdentity

    var body: some View {
        Label(identity.badge, systemImage: identity.mcp == nil ? "questionmark.square.dashed" : "puzzlepiece.extension")
            .font(.caption2.weight(.semibold))
            .foregroundStyle(.secondary)
            .padding(.horizontal, 6)
            .padding(.vertical, 2)
            .overlay(Capsule().strokeBorder(Color.secondary.opacity(0.4), style: StrokeStyle(lineWidth: 1, dash: [3, 2])))
            .accessibilityLabel(identity.mcp.map { "MCP tool \($0.tool) from \($0.server)" } ?? "\(identity.name), not specially rendered")
            .accessibilityIdentifier("tool.unknown.badge")
    }
}
