import SwiftUI

/// The browser action tools, drawn by one card: the action as the web writes it, and
/// what came back, collapsed when it is long (console logs, snapshots).
enum BrowserAction {
    /// The web's `formatBrowserInput` line for a browser action.
    static func line(tool: String, input: JSONValue?) -> String {
        func text(_ key: String) -> String {
            if let value = input?[key]?.stringValue { return value }
            if let number = input?[key]?.numberValue { return number == number.rounded() ? String(Int64(number)) : String(number) }
            return ""
        }
        switch tool {
        case "browser_navigate": return "→ \(text("url"))"
        case "browser_eval": return "eval: \(MachineInput.oneLine(text("expression"), max: 80))"
        case "browser_recent_console_logs": return input?["limit"] != nil ? "console logs (\(text("limit")))" : "console logs"
        case "browser_clear_console_logs": return "clear console"
        case "browser_resize": return "resize \(text("width"))x\(text("height"))"
        case "browser_wait_for_selector":
            return "wait \"\(text("selector"))\"\(input?["visible"]?.boolValue == true ? " (visible)" : "")"
        case "browser_click": return "click \"\(text("selector"))\""
        case "browser_type":
            let verb = input?["clear"]?.boolValue == true ? "replace" : "type"
            return "\(verb) \"\(text("selector"))\" = \"\(MachineInput.oneLine(text("text"), max: 60))\""
        case "browser_key_press":
            let modifiers = input?["modifiers"]?.arrayValue?.compactMap(\.stringValue) ?? []
            return "key: \((modifiers + [text("key")]).joined(separator: "+"))"
        case "browser_snapshot": return "snapshot"
        case "browser_profile":
            let action = text("action")
            switch action {
            case "run_scenario":
                let steps = input?["steps"]?.arrayValue?.count ?? 0
                let runs = input?["runs"].flatMap { $0.numberValue.map { String(Int($0)) } } ?? "1"
                let warmup = input?["warmup"].flatMap { $0.numberValue.map { String(Int($0)) } } ?? "1"
                let throttle = input?["throttle_rate"]?.numberValue.map { ", throttle \(BrowserAction.number($0))x" } ?? ""
                let gc = input?["gc_per_run"]?.boolValue == false ? ", gc:off" : ""
                return "profile: scenario (\(steps) steps × \(runs) runs, \(warmup) warmup\(throttle)\(gc))"
            case "throttle": return "profile: throttle \(text("rate"))x"
            case "trace_start": return "profile: trace_start" + (input?["categories"]?.stringValue.map { " [\($0)]" } ?? "")
            case "heap_snapshot": return input?["baseline"] != nil ? "profile: heap_snapshot (diff)" : "profile: heap_snapshot"
            default: return action.isEmpty ? "profile" : "profile: \(action)"
            }
        default: return tool
        }
    }

    static func number(_ value: Double) -> String {
        value == value.rounded() ? String(Int64(value)) : String(value)
    }

    /// What the result says, without the tags an evaluation's value comes in.
    static func resultText(_ text: String) -> String {
        let trimmed = text.trimmingCharacters(in: .whitespacesAndNewlines)
        let open = "<javascript_result>", close = "</javascript_result>"
        if trimmed.hasPrefix(open), trimmed.hasSuffix(close) {
            return String(trimmed.dropFirst(open.count).dropLast(close.count))
        }
        return trimmed
    }
}

/// A browser action: what it did, on one line.
struct BrowserUseCard: View {
    let block: JSONValue

    var body: some View {
        let name = block["name"]?.stringValue ?? "browser"
        let line = BrowserAction.line(tool: name, input: block["input"])
        HStack(alignment: .firstTextBaseline, spacing: 6) {
            Image(systemName: "globe")
                .font(.caption)
                .foregroundStyle(.secondary)
            Text(line)
                .font(.caption.monospaced())
                .lineLimit(2)
                .truncationMode(.middle)
                .toolTextSelectable(line)
            Spacer(minLength: 0)
        }
        .padding(8)
        .frame(maxWidth: .infinity, alignment: .leading)
        .background(Color(.tertiarySystemBackground))
        .overlay(RoundedRectangle(cornerRadius: 8).strokeBorder(Color(.separator), lineWidth: 0.5))
        .clipShape(RoundedRectangle(cornerRadius: 8))
        .accessibilityElement(children: .combine)
        .accessibilityLabel("\(name): \(line)")
        .accessibilityIdentifier("tool.browser.use")
    }
}

/// What a browser action returned: its first line, and the rest on request.
struct BrowserResultCard: View {
    let text: String
    @RowOpen("browserResult") private var expanded: Bool

    /// What is drawn of a result at most, as the generic card's bound.
    static let shownCharacters = 8_000

    var body: some View {
        let shown = BrowserAction.resultText(text)
        let first = shown.split(separator: "\n", omittingEmptySubsequences: true).first.map(String.init) ?? ""
        let long = shown.contains("\n") || shown.count > 120
        VStack(alignment: .leading, spacing: 6) {
            HStack(alignment: .firstTextBaseline, spacing: 6) {
                Image(systemName: "checkmark.circle")
                    .foregroundStyle(.secondary)
                Text(MachineInput.oneLine(first, max: 120))
                    .font(.caption.monospaced())
                    .foregroundStyle(.secondary)
                    .lineLimit(1)
                Spacer(minLength: 4)
                if long { ToolCopyButton(label: "Copy the result", text: shown) }
            }
            if long, expanded {
                Text(String(shown.prefix(Self.shownCharacters)))
                    .font(.caption.monospaced())
                    .frame(maxWidth: .infinity, alignment: .leading)
                    .padding(6)
                    .background(Color(.secondarySystemBackground))
                    .clipShape(RoundedRectangle(cornerRadius: 6))
            }
            if long {
                Button(expanded ? "Show less" : "Show all") {
                    withAnimation(.easeInOut(duration: 0.15)) { expanded.toggle() }
                }
                .font(.caption)
                .frame(minHeight: 44)
                .accessibilityIdentifier("tool.browser.expand")
            }
        }
        .accessibilityElement(children: .contain)
        .accessibilityIdentifier("tool.browser.result")
    }
}
