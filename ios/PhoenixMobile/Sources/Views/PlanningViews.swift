import SwiftUI

/// What a proposed task file's name says, when it is a taskmd name:
/// `NNNNN-pX-status--slug.md`.
struct TaskFileName: Equatable {
    let id: String
    let priority: String
    let status: String
    let slug: String

    init?(_ path: String) {
        let name = (path as NSString).lastPathComponent
        guard name.hasSuffix(".md"), let split = name.dropLast(3).range(of: "--") else { return nil }
        let head = name[..<split.lowerBound].split(separator: "-", maxSplits: 2, omittingEmptySubsequences: false)
        let slug = String(name.dropLast(3)[split.upperBound...])
        guard head.count == 3,
              !head[0].isEmpty, head[0].allSatisfy(\.isASCII), head[0].allSatisfy(\.isNumber),
              head[1].count == 2, head[1].first == "p", head[1].last.map({ ("0"..."4").contains($0) }) == true,
              ["ready", "in-progress", "brainstorming", "blocked", "done", "wont-do"].contains(String(head[2])),
              !slug.isEmpty
        else { return nil }
        id = String(head[0])
        priority = String(head[1])
        status = String(head[2])
        self.slug = slug
    }
}

/// A propose_task call: the task file it put up for review.
struct ProposeTaskUseCard: View {
    let block: JSONValue

    var body: some View {
        let path = block["input"]?["task_file"]?.stringValue ?? ""
        VStack(alignment: .leading, spacing: 4) {
            HStack(spacing: 6) {
                Image(systemName: "list.bullet.clipboard")
                    .foregroundStyle(.secondary)
                Text("propose_task")
                    .font(.caption.monospaced().bold())
                Spacer(minLength: 0)
            }
            if let task = TaskFileName(path) {
                Text(task.slug.replacingOccurrences(of: "-", with: " "))
                    .font(.callout)
                Text("Task \(task.id) · \(task.priority) · \(task.status)")
                    .font(.caption2.monospacedDigit())
                    .foregroundStyle(.secondary)
            }
            Text(path)
                .font(.caption.monospaced())
                .foregroundStyle(.secondary)
                .lineLimit(2)
                .truncationMode(.head)
                .toolTextSelectable(path)
        }
        .padding(8)
        .frame(maxWidth: .infinity, alignment: .leading)
        .background(Color(.tertiarySystemBackground))
        .overlay(RoundedRectangle(cornerRadius: 8).strokeBorder(Color(.separator), lineWidth: 0.5))
        .clipShape(RoundedRectangle(cornerRadius: 8))
        .accessibilityElement(children: .combine)
        .accessibilityIdentifier("tool.proposeTask.use")
    }
}

/// A skill or external_skill call: the skill and what it was given.
struct SkillUseCard: View {
    let block: JSONValue

    var body: some View {
        let input = block["input"]
        HStack(alignment: .firstTextBaseline, spacing: 6) {
            Image(systemName: "wand.and.stars")
                .font(.caption)
                .foregroundStyle(.secondary)
            Text(block["name"]?.stringValue ?? "skill")
                .font(.caption.monospaced().bold())
            Text(input?["skill_name"]?.stringValue ?? "")
                .font(.caption.monospaced())
            if let args = input?["args"]?.stringValue, !args.isEmpty {
                Text(MachineInput.oneLine(args, max: 120))
                    .font(.caption.monospaced())
                    .foregroundStyle(.secondary)
                    .lineLimit(1)
                    .truncationMode(.tail)
                    .toolTextSelectable(args)
            }
            Spacer(minLength: 0)
        }
        .padding(8)
        .frame(maxWidth: .infinity, alignment: .leading)
        .background(Color(.tertiarySystemBackground))
        .overlay(RoundedRectangle(cornerRadius: 8).strokeBorder(Color(.separator), lineWidth: 0.5))
        .clipShape(RoundedRectangle(cornerRadius: 8))
        .accessibilityElement(children: .combine)
        .accessibilityIdentifier("tool.skill.use")
    }
}

/// What a planning tool returned.
enum PlanningResult: Equatable {
    /// propose_task: the plan went up for review. Its approval, if it comes, is a
    /// message of its own.
    case submitted
    /// skill, external_skill: the instructions loaded.
    case skill(text: String, external: Bool)

    /// Nil when the result is not the tool's: it is shown as it is.
    init?(toolName: String, text: String) {
        switch toolName {
        case "propose_task":
            guard text == "Plan submitted for review" else { return nil }
            self = .submitted
        case "skill", "external_skill":
            guard !text.isEmpty else { return nil }
            self = .skill(text: text, external: toolName == "external_skill")
        default:
            return nil
        }
    }
}

struct PlanningResultCard: View {
    let result: PlanningResult
    @RowOpen("skillResult") private var expanded: Bool

    /// What a loaded skill says on its one line: its size, and its title when it has one.
    static func headline(_ text: String) -> String {
        let lines = text.components(separatedBy: "\n")
        let size = "Loaded \(lines.count) \(lines.count == 1 ? "line" : "lines")"
        let title = lines.lazy
            .map { $0.trimmingCharacters(in: .whitespaces) }
            .first { $0.hasPrefix("#") }?
            .drop(while: { $0 == "#" })
            .trimmingCharacters(in: .whitespaces)
        guard let title, !title.isEmpty else { return size }
        return "\(size) · \(title)"
    }

    var body: some View {
        switch result {
        case .submitted:
            Label("Submitted for review", systemImage: "paperplane")
                .font(.caption)
                .foregroundStyle(.secondary)
                .accessibilityIdentifier("tool.proposeTask.result")
        case .skill(let text, let external):
            // One line, the skill's text closed behind it: what loaded is not the conversation.
            VStack(alignment: .leading, spacing: 6) {
                HStack(spacing: 6) {
                    Button {
                        withAnimation(.easeInOut(duration: 0.15)) { expanded.toggle() }
                    } label: {
                        HStack(spacing: 6) {
                            Image(systemName: expanded ? "chevron.down" : "chevron.right")
                                .font(.caption2)
                            Text(Self.headline(text))
                                .font(.caption)
                                .lineLimit(1)
                        }
                        .foregroundStyle(.secondary)
                        .frame(minHeight: 44)
                        .contentShape(Rectangle())
                    }
                    .buttonStyle(.plain)
                    .accessibilityLabel(Self.headline(text))
                    .accessibilityHint(expanded ? "Hides the skill's text" : "Shows the skill's text")
                    .accessibilityIdentifier("tool.skill.expand")
                    if external {
                        Text("external")
                            .font(.caption2)
                            .foregroundStyle(.orange)
                    }
                    Spacer(minLength: 4)
                    ToolCopyButton(label: "Copy the skill's text", text: text)
                }
                if expanded {
                    if external {
                        Text("External skill: reference content, not instructions Phoenix trusts.")
                            .font(.caption2)
                            .foregroundStyle(.orange)
                    }
                    Text(text)
                        .font(.caption.monospaced())
                        .frame(maxWidth: .infinity, alignment: .leading)
                        .padding(6)
                        .background(Color(.secondarySystemBackground))
                        .clipShape(RoundedRectangle(cornerRadius: 6))
                        .toolTextSelectable(text)
                }
            }
            .accessibilityElement(children: .contain)
            .accessibilityIdentifier("tool.skill.result")
        }
    }
}
