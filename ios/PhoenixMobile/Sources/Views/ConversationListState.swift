import SwiftUI

/// What a conversation row says about its conversation (REQ-IOS-024). The
/// server's `requires_action` and `presentation_mode` decide; the state type
/// is consulted only when a row carries no mode.
enum ConversationListState: String, CaseIterable, Sendable {
    case working, needsYou, error, idle, done, unknown

    static func resolve(
        presentationMode: String?,
        requiresAction: Bool,
        stateType: String?
    ) -> ConversationListState {
        if requiresAction { return .needsYou }
        if let presentationMode, !presentationMode.isEmpty {
            switch presentationMode {
            case "idle": return .idle
            case "working": return .working
            case "needs_action": return .needsYou
            case "error": return .error
            case "done": return .done
            default: return .unknown
            }
        }
        // Mirrors the server's ConvState::presentation_mode.
        switch stateType {
        case "idle":
            return .idle
        case "error", "creation_failed", "recoverable_continuation_failure":
            return .error
        case "awaiting_task_approval", "awaiting_user_response", "context_exhausted":
            return .needsYou
        case "creation_cancelled", "handed_off", "terminal", "completed", "failed":
            return .done
        case "provisioning", "awaiting_llm", "llm_requesting", "seeded_llm_requesting",
             "server_overload_retrying", "tool_executing", "cancelling", "cancelling_tool",
             "awaiting_sub_agents", "cancelling_sub_agents", "awaiting_recovery",
             "awaiting_continuation":
            return .working
        default:
            return .unknown
        }
    }

    /// No symbol is a circle: UnreadDot uses the solid and hollow ones.
    var symbol: String {
        switch self {
        case .working: "arrow.triangle.2.circlepath"
        case .needsYou: "exclamationmark.bubble.fill"
        case .error: "xmark"
        case .idle: "checkmark"
        case .done: "minus"
        case .unknown: "questionmark"
        }
    }

    var words: String {
        switch self {
        case .working: "Working"
        case .needsYou: "Needs you"
        case .error: "Error"
        case .idle: "Idle"
        case .done: "Done"
        case .unknown: "State unknown"
        }
    }

    var color: UIColor {
        let (light, dark): (UInt32, UInt32) = switch self {
        case .working: (0xB45309, 0xFBBF24)
        case .needsYou: (0x1D4ED8, 0x60A5FA)
        case .error: (0xB91C1C, 0xF87171)
        case .idle: (0x15803D, 0x4ADE80)
        case .done: (0x4B5563, 0x9CA3AF)
        case .unknown: (0x6D28D9, 0xC4B5FD)
        }
        return UIColor { traits in
            let rgb = traits.userInterfaceStyle == .dark ? dark : light
            return UIColor(
                red: CGFloat((rgb >> 16) & 0xFF) / 255,
                green: CGFloat((rgb >> 8) & 0xFF) / 255,
                blue: CGFloat(rgb & 0xFF) / 255,
                alpha: 1)
        }
    }
}

struct StateDot: View {
    var presentationMode: String?
    var requiresAction = false
    var stateType: String?

    @ScaledMetric(relativeTo: .caption) private var width: CGFloat = 18

    private var state: ConversationListState {
        .resolve(
            presentationMode: presentationMode,
            requiresAction: requiresAction,
            stateType: stateType)
    }

    var body: some View {
        StateSymbol(state: state)
            // One width for every shape, so titles line up.
            .frame(width: width)
            .foregroundStyle(Color(uiColor: state.color))
            .accessibilityElement()
            .accessibilityLabel(state.words)
    }
}

/// The untinted indicator shape, separate so its silhouette can be tested.
struct StateSymbol: View {
    let state: ConversationListState

    var body: some View {
        Image(systemName: state.symbol)
            .font(.caption.weight(.semibold))
    }
}
