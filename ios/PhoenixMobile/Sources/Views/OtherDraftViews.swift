import SwiftUI

/// The other unsent drafts of a ProductConversation, read-only (REQ-IOS-026): above a
/// row's composer, and in Product History where no composer is shown.
struct OtherDrafts: View {
    /// `ComposerDraft.others`, read by the view that shows them when it appears: which
    /// rows hold drafts changes only by this app's own actions.
    let drafts: [ComposerDraft]
    /// Above a composer the blocks scroll within this height; in History they do not.
    var maxHeight: CGFloat?
    /// While the keyboard is up each block is its one-line summary, opened by a tap: the
    /// composer keeps the room.
    var collapsed = false
    @State private var opened: Set<String> = []
    /// The blocks' own height, measured as they lay out.
    @State private var contentHeight: CGFloat = 0

    var body: some View {
        // A draft whose discard has not been written stays, to say so.
        let shown = drafts.filter { !$0.stored.isEmpty || $0.durability == .unsaved }
        if !shown.isEmpty {
            if let maxHeight {
                // As tall as the blocks, summaries or whole, up to the limit; beyond it
                // they scroll.
                ScrollView {
                    blocks(shown)
                        .onGeometryChange(for: CGFloat.self) { $0.size.height } action: { contentHeight = $0 }
                }
                .frame(height: min(contentHeight, maxHeight))
                .background(.bar)
            } else {
                blocks(shown)
            }
        }
    }

    private func blocks(_ shown: [ComposerDraft]) -> some View {
        VStack(alignment: .leading, spacing: 8) {
            ForEach(shown, id: \.rowId) { draft in
                if collapsed, !opened.contains(draft.rowId) {
                    Button { opened.insert(draft.rowId) } label: {
                        HStack(spacing: 6) {
                            Image(systemName: "chevron.right").font(.caption2.weight(.semibold))
                            Text(ReadOnlyDraftBlock.summary(draft)).font(.caption.weight(.semibold)).lineLimit(1)
                            Spacer(minLength: 0)
                        }
                        .foregroundStyle(.secondary)
                        .frame(maxWidth: .infinity, minHeight: 44, alignment: .leading)
                        .contentShape(Rectangle())
                    }
                    .buttonStyle(.plain)
                    .accessibilityHint("Shows the draft")
                    .accessibilityIdentifier("otherDraft.summary")
                } else {
                    ReadOnlyDraftBlock(draft: draft)
                }
            }
        }
        .padding(.horizontal, 12)
        .padding(.vertical, 6)
        // Each time the keyboard comes up, every block is its summary again.
        .onChange(of: collapsed) { _, collapsed in if collapsed { opened = [] } }
    }
}

/// One unsent draft of another row: its text, notes, images and a submission being
/// sent, with Copy text and Discard. Nothing here edits it or appends to it.
struct ReadOnlyDraftBlock: View {
    let draft: ComposerDraft
    @State private var confirmsDiscard = false
    @State private var shownImage: ShownImage?

    /// The image shown full screen, held itself: the draft's images can change under it,
    /// as when its submission is handed to the queue.
    private struct ShownImage: Identifiable {
        let id = UUID()
        let image: ImagePayload
    }

    private var summary: String { Self.summary(draft) }

    /// "Unsent draft · 1 image · 1 note".
    static func summary(_ draft: ComposerDraft) -> String {
        var parts = ["Unsent draft"]
        let images = draft.images.count + (draft.submission?.images.count ?? 0)
        if images > 0 { parts.append(images == 1 ? "1 image" : "\(images) images") }
        let notes = draft.annotations.count + (draft.unfinishedNote == nil ? 0 : 1)
            + (draft.submission?.annotations.count ?? 0)
        if notes > 0 { parts.append(notes == 1 ? "1 note" : "\(notes) notes") }
        if draft.submission != nil { parts.append("being sent") }
        return parts.joined(separator: " · ")
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 6) {
            Text(summary)
                .font(.caption.weight(.semibold))
                .foregroundStyle(.secondary)
            if !draft.text.isEmpty {
                Text(draft.text)
                    .font(.callout)
                    .textSelection(.enabled)
            }
            ForEach(draft.annotations, id: \.number) { annotation in
                Text("Note \(annotation.number): \(annotation.note)")
                    .font(.caption)
            }
            if let unfinished = draft.unfinishedNote {
                Text("Unfinished note: \(unfinished.note)")
                    .font(.caption)
            }
            if let submission = draft.submission {
                if !submission.text.isEmpty {
                    Text("Being sent: \(submission.text)")
                        .font(.caption)
                        .foregroundStyle(.secondary)
                }
                ForEach(submission.annotations.sorted { $0.number < $1.number }, id: \.number) { annotation in
                    Text("Being sent, note \(annotation.number): \(annotation.note)")
                        .font(.caption)
                        .foregroundStyle(.secondary)
                }
            }
            let images = draft.images + (draft.submission?.images ?? [])
            if !images.isEmpty {
                ScrollView(.horizontal, showsIndicators: false) {
                    HStack(spacing: 6) {
                        ForEach(Array(images.enumerated()), id: \.offset) { index, image in
                            Button { shownImage = ShownImage(image: image) } label: {
                                Base64ImageView(base64: image.data)
                                    .frame(height: 56)
                                    .clipShape(RoundedRectangle(cornerRadius: 6))
                            }
                            .buttonStyle(.plain)
                            .accessibilityLabel(images.count > 1 ? "Image \(index + 1) of \(images.count)" : "Image")
                            .accessibilityHint("Opens it full screen, to view or share")
                        }
                    }
                }
                .fullScreenCover(item: $shownImage) { shown in
                    DraftImageViewer(image: shown.image) { shownImage = nil }
                }
            }
            if draft.stored.isEmpty, draft.durability == .unsaved {
                // Discarded in memory, but its file could not be removed: it would return.
                HStack(spacing: 12) {
                    Label("Not deleted from this device", systemImage: "exclamationmark.triangle")
                        .font(.caption)
                        .foregroundStyle(.orange)
                    Button("Retry") { Task { await draft.saveNow() } }
                        .font(.caption.bold())
                        .accessibilityIdentifier("otherDraft.retryDiscard")
                }
                .frame(minHeight: 44)
            } else if let note = draft.durability.note {
                Text(note)
                    .font(.caption)
                    .foregroundStyle(.orange)
                    .accessibilityIdentifier("otherDraft.notSaved")
            }
            HStack(spacing: 16) {
                Button("Copy text") { Clipboard.pasteboard.string = draft.copiedText }
                    .disabled(draft.copiedText.isEmpty)
                    .accessibilityIdentifier("otherDraft.copy")
                Button("Discard", role: .destructive) { confirmsDiscard = true }
                    .disabled(draft.submission != nil)
                    .accessibilityIdentifier("otherDraft.discard")
            }
            .font(.caption)
            .buttonStyle(.borderless)
            .frame(minHeight: 44)
        }
        .padding(10)
        .frame(maxWidth: .infinity, alignment: .leading)
        .background(Color.secondary.opacity(0.08), in: RoundedRectangle(cornerRadius: 10))
        .overlay(RoundedRectangle(cornerRadius: 10).strokeBorder(Color.secondary.opacity(0.3), style: StrokeStyle(lineWidth: 1, dash: [4, 3])))
        .accessibilityElement(children: .contain)
        .accessibilityIdentifier("otherDraft")
        .confirmationDialog("Discard this draft?", isPresented: $confirmsDiscard, titleVisibility: .visible) {
            Button("Discard", role: .destructive) { draft.discard() }
        } message: {
            Text("Its text, notes and images are deleted from this device.")
        }
    }
}

/// A draft's image filling the screen, with Share and Done.
private struct DraftImageViewer: View {
    let image: ImagePayload
    let close: () -> Void
    /// Decoded away from the main thread, for Share.
    @State private var decoded: UIImage?

    var body: some View {
        NavigationStack {
            ScrollView([.horizontal, .vertical]) {
                Base64ImageView(base64: image.data)
                    .containerRelativeFrame([.horizontal, .vertical])
            }
            .background(Color.black)
            .navigationTitle("Draft image")
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .cancellationAction) {
                    if let decoded {
                        ShareLink(item: Image(uiImage: decoded), preview: SharePreview("Draft image", image: Image(uiImage: decoded)))
                    }
                }
                ToolbarItem(placement: .confirmationAction) {
                    Button("Done", action: close)
                }
            }
        }
        .task(id: image.data) {
            let data = image.data
            decoded = await Task.detached(priority: .userInitiated) {
                Data(base64Encoded: data).flatMap(UIImage.init(data:))
            }.value
        }
    }
}
