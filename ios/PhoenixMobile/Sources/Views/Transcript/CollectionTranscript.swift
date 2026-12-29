import SwiftUI

/// What the collection transcript offers the reader: "New messages", while they read and
/// something arrived below (REQ-IOS-028).
@MainActor @Observable
final class TranscriptFollowState {
    var offersNew = false
    @ObservationIgnored var showNew: () -> Void = {}
}

/// The transcript as a UIKit collection view (ADR-370), with "New messages" over it.
struct CollectionTranscript: View {
    let messages: [Message]
    let toolIndex: [String: ToolUseRef]
    let streamingText: String
    var streamingRequestId: String?
    var outboxSession: ConversationSession?
    var streamStartSequence: Int64?
    var jump: MarkdownJump?
    var onJumpFailed: (MarkdownJump) -> Void = { _ in }
    var earlier = EarlierContexts.none
    var loadEarlier: () -> Void = {}
    var older = OlderMessages.none
    var loadOlder: () -> Void = {}
    @State private var follow = TranscriptFollowState()
    @Environment(\.accessibilityReduceMotion) private var reduceMotion

    /// The "New messages" control's height with the space below it.
    static let offerHeight: CGFloat = 52

    var body: some View {
        CollectionTranscriptRepresentable(
            messages: messages, toolIndex: toolIndex, streamingText: streamingText,
            streamingRequestId: streamingRequestId, outboxSession: outboxSession,
            queuedIds: outboxSession?.outbox.visibleEntries.map(\.localId) ?? [],
            streamStartSequence: streamStartSequence, jump: jump, onJumpFailed: onJumpFailed,
            earlier: earlier, loadEarlier: loadEarlier,
            older: older, loadOlder: loadOlder, follow: follow)
            .overlay(alignment: .bottom) {
                if follow.offersNew {
                    Button {
                        follow.showNew()
                    } label: {
                        Label("New messages", systemImage: "arrow.down")
                            .font(.footnote.weight(.semibold))
                            .padding(.horizontal, 14)
                            .frame(minHeight: Self.offerHeight - 8)
                            .background(.regularMaterial, in: Capsule())
                    }
                    .buttonStyle(.plain)
                    .padding(.bottom, 8)
                    .transition(reduceMotion ? .identity : .opacity)
                    .accessibilityIdentifier("transcript.newMessages")
                }
            }
            .animation(reduceMotion ? nil : .easeOut(duration: 0.15), value: follow.offersNew)
            .onChange(of: follow.offersNew) { _, shown in
                if shown { AccessibilityNotification.Announcement("New messages below").post() }
            }
    }
}

private struct CollectionTranscriptRepresentable: UIViewControllerRepresentable {
    let messages: [Message]
    let toolIndex: [String: ToolUseRef]
    let streamingText: String
    var streamingRequestId: String?
    var outboxSession: ConversationSession?
    var queuedIds: [String]
    var streamStartSequence: Int64?
    var jump: MarkdownJump?
    var onJumpFailed: (MarkdownJump) -> Void
    var earlier: EarlierContexts
    var loadEarlier: () -> Void
    var older: OlderMessages
    var loadOlder: () -> Void
    let follow: TranscriptFollowState
    @Environment(AppModel.self) private var model: AppModel?
    @AppStorage(CompactToolActivity.key) private var compactToolActivity = CompactToolActivity.defaultOn

    func makeUIViewController(context: Context) -> TranscriptCollectionController {
        let controller = TranscriptCollectionController()
        controller.follow = follow
        return controller
    }

    func updateUIViewController(_ controller: TranscriptCollectionController, context: Context) {
        controller.update(
            messages: messages, toolIndex: toolIndex, streamingText: streamingText,
            streamingRequestId: streamingRequestId,
            environment: TranscriptRowEnvironment(values: context.environment, model: model),
            compact: compactToolActivity, outboxSession: outboxSession, queuedIds: queuedIds,
            streamStartSequence: streamStartSequence, jump: jump, onJumpFailed: onJumpFailed,
            earlier: earlier, loadEarlier: loadEarlier,
            older: older, loadOlder: loadOlder)
    }
}
