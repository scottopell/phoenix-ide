import PhotosUI
import SwiftUI

struct ComposerInputRow: View {
    @Binding var draft: String
    let isOnline: Bool
    let canSend: Bool
    let showsCancel: Bool
    let onSend: () -> Void
    let onCancel: () -> Void
    let attachmentControl: AnyView
    /// Accessibility focus on the message field, where the screen asks for it.
    var spoken: AccessibilityFocusState<Bool>.Binding?
    /// The most lines the field grows to before it scrolls.
    var maxLines = ComposerInputRow.minimumMaxLines
    /// Changes on each send: the field is made anew, so text the keyboard still holds
    /// (an autocorrection, a QuickType pick) can't outlive the draft being emptied.
    var fieldGeneration = 0
    var dictation: ComposerDictation?
    var ownerDraft: ComposerDraft?
    var keyboardFocus: Binding<Bool> = .constant(false)

    /// Six lines, the least the field grows to wherever it is shown.
    static let minimumMaxLines = 6

    /// The transcript's height that a growing field leaves it, at the least.
    static let transcriptFloor: CGFloat = 120
    /// The field's padding and the row's, around its lines.
    static let fieldChrome: CGFloat = 32

    /// The lines the field grows to in `availableHeight`, the height it shares with the
    /// transcript: up to two fifths of it, and six lines where there is room for them, so
    /// a long message (a review, say) is read whole; never so many that the transcript
    /// is left less than `transcriptFloor`, and never fewer than one.
    /// Send's color: grey while it cannot send, as a disabled control reads; orange for
    /// a send that is kept until the connection is back.
    static func sendTint(canSend: Bool, isOnline: Bool) -> Color {
        guard canSend else { return Color(.tertiaryLabel) }
        return isOnline ? .accentColor : .orange
    }

    static func maxLines(availableHeight: CGFloat, lineHeight: CGFloat) -> Int {
        guard lineHeight > 0 else { return minimumMaxLines }
        let wanted = max(minimumMaxLines, Int(availableHeight * 0.4 / lineHeight))
        let room = Int((availableHeight - transcriptFloor - fieldChrome) / lineHeight)
        return max(1, min(wanted, room))
    }

    var body: some View {
        let replaced = dictation?.replacesEditor == true
        HStack(alignment: .bottom, spacing: 8) {
            if !replaced { attachmentControl }
            Group {
                if let dictation, let ownerDraft {
                    DictationField(text: $draft, voice: dictation, draft: ownerDraft, maxLines: maxLines, focused: keyboardFocus)
                } else {
                    TextField("Message", text: $draft, axis: .vertical)
                }
            }
                .id(fieldGeneration)
                .lineLimit(1...maxLines)
                .padding(.horizontal, 10)
                .padding(.vertical, 8)
                .background(Color(.secondarySystemBackground))
                .clipShape(RoundedRectangle(cornerRadius: 16))
                .accessibilityIdentifier("conversation.composer")
                .modifier(SpokenFocus(binding: spoken))
                // Keep the same UITextView and first responder while the recorder covers a blank draft.
                .frame(height: replaced ? 0 : nil)
                .opacity(replaced ? 0 : 1)
                .accessibilityHidden(replaced)
                .allowsHitTesting(!replaced)
            if let dictation, dictation.ready, !dictation.active {
                HStack(spacing: 0) {
                    if dictation.valid && !dictation.choices.isEmpty {
                        Button(action: dictation.record) {
                            Image(systemName: "mic.fill").frame(width: 44, height: 44).contentShape(Rectangle())
                        }
                        .accessibilityLabel("Dictate message")
                        .accessibilityHint(dictation.selected.map { "Records with \($0.name) on \(dictation.destination)" }
                            ?? "Choose a speech model first")
                        .accessibilityIdentifier("conversation.dictate")
                    }
                    Button(action: dictation.choose) {
                        Image(systemName: "slider.horizontal.3")
                            .foregroundStyle(.secondary)
                            .overlay(alignment: .topTrailing) {
                                if !dictation.saved.isEmpty {
                                    Circle().fill(.tint).frame(width: 6, height: 6).offset(x: 5, y: -3)
                                }
                            }
                            .frame(width: 44, height: 44).contentShape(Rectangle())
                    }
                    .help("Dictation model, location and saved recordings")
                    .accessibilityLabel("Dictation model, location and saved recordings")
                    .accessibilityValue("\(dictation.destination), \(dictation.saved.count) saved")
                    .accessibilityIdentifier("conversation.dictationOptions")
                }
                .disabled(dictation.hasMarkedText)
            }
            if showsCancel {
                Button(action: onCancel) {
                    if dictation?.active == true {
                        Text("Stop agent").font(.footnote).foregroundStyle(.red)
                            .frame(minWidth: 44, minHeight: 44)
                    } else {
                        Image(systemName: "stop.circle.fill")
                            .font(.title2)
                            .foregroundStyle(.red)
                    }
                }
                .disabled(!isOnline)
                .accessibilityLabel("Stop agent")
                .accessibilityIdentifier("conversation.cancel")
            }
            if !replaced {
                Button(action: onSend) {
                    Image(systemName: "arrow.up.circle.fill")
                        .font(.title2)
                        .foregroundStyle(Self.sendTint(canSend: canSend, isOnline: isOnline))
                }
                .disabled(!canSend)
                .accessibilityIdentifier("conversation.send")
            }
        }
        .padding(.horizontal, 10)
        .padding(.vertical, replaced ? 0 : 8)
    }
}

/// Message input. Offline and supported mid-turn sends remain available;
/// state decisions and archive operations disable text and image submission.
private struct SpokenFocus: ViewModifier {
    let binding: AccessibilityFocusState<Bool>.Binding?

    func body(content: Content) -> some View {
        if let binding { content.accessibilityFocused(binding) } else { content }
    }
}

struct ComposerView: View {
    @Environment(AppModel.self) private var model
    let session: ConversationSession
    @Bindable var draft: ComposerDraft
    /// Set to move accessibility focus to the message field; cleared once it has.
    var focusRequest: Binding<Bool> = .constant(false)
    /// The height the message field shares with the transcript, which it grows into.
    var availableHeight: CGFloat?
    /// Read so that the field's line count follows a change of text size.
    @Environment(\.dynamicTypeSize) private var typeSize
    @AccessibilityFocusState private var spoken: Bool

    @State private var pickerItems: [PhotosPickerItem] = []
    @State private var attachmentError: String?
    @State private var isLoadingAttachments = false
    @State private var attachmentLoadGeneration = UUID()
    @State private var attachmentLoadTask: Task<Void, Never>?
    @State private var isSubmitting = false
    @State private var voice = ComposerDictation()
    @Environment(\.scenePhase) private var scenePhase
    private var host: ComposerDictation.Host {
        .init(row: draft.rowId, generation: model.apiGeneration,
              editable: session.acceptsChatMessage && draft.submission == nil && !isSubmitting)
    }
    @State private var textViewFocused = false
    @State private var fieldGeneration = 0

    private var textViewFocus: Binding<Bool> {
        let generation = fieldGeneration
        return Binding(get: { textViewFocused }, set: { value in
            guard generation == fieldGeneration, textViewFocused != value else { return }
            textViewFocused = value
        })
    }

    private static let maxAttachments = ImageProcessing.maxAttachments

    private var maxLines: Int {
        guard let availableHeight else { return ComposerInputRow.minimumMaxLines }
        _ = typeSize
        return ComposerInputRow.maxLines(
            availableHeight: availableHeight, lineHeight: UIFont.preferredFont(forTextStyle: .body).lineHeight)
    }

    var body: some View {
        VStack(spacing: 0) {
            Divider()

            if !draft.images.isEmpty {
                attachmentChips
            }
            if let durabilityNote {
                Text(durabilityNote)
                    .font(.caption2)
                    .foregroundStyle(.orange)
                    .frame(maxWidth: .infinity, alignment: .leading)
                    .padding(.horizontal, 12)
                    .padding(.top, 4)
                    .accessibilityIdentifier("conversation.draftNotSaved")
            }
            if let attachmentError {
                Text(attachmentError)
                    .font(.caption2)
                    .foregroundStyle(.red)
                    .frame(maxWidth: .infinity, alignment: .leading)
                    .padding(.horizontal, 12)
                    .padding(.top, 4)
            }

            if let closed = ComposerClosedReason(
                state: session.typedState, acceptsActions: session.acceptsConversationActions,
                successor: session.successorConversationId) {
                HStack(spacing: 6) {
                    Text(closed.text)
                        .font(.caption)
                        .foregroundStyle(.secondary)
                    if let successor = closed.successor {
                        NavigationLink(value: ConversationRoute(model.resolvedNavigationConversationId(
                            aggregateId: model.listStore.aggregateId(forTranscriptRowId: successor),
                            latestTranscriptRowId: successor))) {
                            Text(ComposerClosedReason.openContinuation)
                        }
                        .font(.caption.bold())
                        .accessibilityIdentifier("conversation.openContinuation")
                    }
                    Spacer(minLength: 0)
                }
                .padding(.horizontal, 12)
                .padding(.top, 6)
                .accessibilityElement(children: .contain)
                .accessibilityIdentifier("conversation.composerClosed")
            }

            DictationControls(voice: voice, draft: draft, availableHeight: availableHeight ?? .infinity)
            ComposerInputRow(
                draft: $draft.text,
                isOnline: model.connectivity.isOnline,
                canSend: canSend,
                showsCancel: session.showsStop,
                onSend: send,
                onCancel: { session.cancel() },
                attachmentControl: AnyView(
                    PhotosPicker(
                        selection: $pickerItems,
                        maxSelectionCount: max(0, Self.maxAttachments - draft.images.count),
                        matching: .images
                    ) {
                        Image(systemName: "photo.badge.plus")
                            .font(.title3)
                    }
                    .disabled(draft.images.count >= Self.maxAttachments || isLoadingAttachments)),
                spoken: $spoken,
                maxLines: voice.active ? min(2, maxLines) : maxLines,
                fieldGeneration: fieldGeneration, dictation: voice, ownerDraft: draft, keyboardFocus: textViewFocus)
            .onChange(of: focusRequest.wrappedValue) { _, requested in
                guard requested else { return }
                spoken = true
                focusRequest.wrappedValue = false
            }
        }
        .background(.bar)
        .onChange(of: pickerItems) { _, items in
            guard !items.isEmpty else { return }
            attachmentLoadTask?.cancel()
            let generation = UUID()
            attachmentLoadGeneration = generation
            isLoadingAttachments = true
            attachmentLoadTask = Task {
                await loadPickedItems(items, generation: generation)
            }
        }
        .task(id: host) { [host] in
            await voice.connect(host, api: model.api, currentGeneration: { [weak model] in model?.apiGeneration },
                                session: session, draft: draft)
        }
        .onChange(of: scenePhase) { _, phase in
            if phase == .background { voice.interrupt() }
            else if phase == .inactive {
                if case .requesting = voice.phase { return }
                voice.interrupt()
            }
        }
        .onDisappear {
            voice.disconnect()
            textViewFocused = false
            attachmentLoadTask?.cancel()
            attachmentLoadGeneration = UUID()
            isLoadingAttachments = false
        }
    }

    private var canSend: Bool {
        session.acceptsChatMessage
            && !voice.active && !voice.hasMarkedText
            && !isLoadingAttachments
            && !isSubmitting
            && draft.submission == nil
            && (!draft.text.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
                || !draft.images.isEmpty || !draft.annotations.isEmpty)
    }

    private var durabilityNote: String? { draft.durability.note }

    private var attachmentChips: some View {
        ScrollView(.horizontal, showsIndicators: false) {
            HStack(spacing: 6) {
                ForEach(Array(draft.images.enumerated()), id: \.offset) { index, attachment in
                    ZStack(alignment: .topTrailing) {
                        Base64ImageView(base64: attachment.data)
                            .frame(height: 56)
                            .clipShape(RoundedRectangle(cornerRadius: 8))
                        Button {
                            draft.images.remove(at: index)
                        } label: {
                            Image(systemName: "xmark.circle.fill")
                                .font(.caption)
                                .foregroundStyle(.white, .black.opacity(0.6))
                        }
                        .padding(2)
                    }
                }
            }
            .padding(.horizontal, 12)
            .padding(.top, 6)
        }
    }

    /// Failures are surfaced, not swallowed: a photo that silently vanished from the
    /// send would be omission-as-data-loss in the other direction.
    private func loadPickedItems(_ items: [PhotosPickerItem], generation: UUID) async {
        attachmentError = nil
        let (loaded, problem) = await ImageProcessing.load(items, after: draft.images)
        guard !Task.isCancelled, generation == attachmentLoadGeneration else { return }
        draft.images.append(contentsOf: loaded)
        attachmentError = problem
        pickerItems = []
        isLoadingAttachments = false
        attachmentLoadTask = nil
    }

    /// The draft leaves the field here, before any wait (ios_draft.allium
    /// `UserSendsDraft`); only its write and queueing are awaited.
    private func send() {
        guard canSend, let localId = session.takeDraftForSend() else { return }
        fieldGeneration += 1
        isSubmitting = true
        Task {
            defer { isSubmitting = false }
            if await session.sendTaken(localId: localId) { attachmentError = nil }
        }
    }
}

/// Why the composer cannot send in a conversation that takes no more messages, said
/// beside it; nil while it can, or while it waits for something that will pass (a turn,
/// a question, an approval), which the state area shows.
struct ComposerClosedReason: Equatable {
    let text: String
    /// The continuation the conversation continued in, to open from here.
    let successor: String?

    static let openContinuation = "Open it"

    init?(state: ConversationState, acceptsActions: Bool, successor: String?) {
        if let successor, Self.closed(state) != nil || !acceptsActions {
            self.init(text: "This conversation continued.", successor: successor)
            return
        }
        guard acceptsActions else {
            self.init(text: "This conversation takes no more messages.", successor: nil)
            return
        }
        guard let text = Self.closed(state) else { return nil }
        self.init(text: text, successor: nil)
    }

    private init(text: String, successor: String?) {
        self.text = text
        self.successor = successor
    }

    /// What a state that takes no more messages says.
    private static func closed(_ state: ConversationState) -> String? {
        switch state {
        case .contextExhausted: "The context is full: continue it to keep working."
        case .handedOff: "This conversation continued."
        case .terminal: "This conversation is closed."
        case .completed, .failed: "This sub-agent has finished."
        case .creationFailed, .creationCancelled: "This conversation was not created."
        case .recoverableContinuationFailure: "The continuation summary failed: retry it to keep working."
        case .error(_, let kind) where !kind.isUserResumable: "This error can't be resumed: see the error above."
        default: nil
        }
    }
}
