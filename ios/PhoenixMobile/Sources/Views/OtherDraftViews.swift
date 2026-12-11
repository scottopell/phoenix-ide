import SwiftUI

/// The other unsent drafts of a ProductConversation, read-only (REQ-IOS-026): above a
/// row's composer, and in Product History where no composer is shown.
struct OtherDrafts: View {
    let productConversationId: String
    /// The row whose own composer is shown, which is not repeated here.
    var excluding: String?
    /// Above a composer the blocks scroll within this height; in History they do not.
    var maxHeight: CGFloat?

    /// Read when shown: which rows hold drafts changes only by this app's own actions.
    @State private var drafts: [ComposerDraft] = []
    @State private var contentHeight: CGFloat = 0

    var body: some View {
        let shown = drafts.filter { !$0.stored.isEmpty }
        Group {
            if !shown.isEmpty {
                if let maxHeight {
                    ScrollView {
                        blocks(shown)
                            .onGeometryChange(for: CGFloat.self) { $0.size.height } action: { contentHeight = $0 }
                    }
                    // As tall as the blocks, up to the limit; beyond it they scroll.
                    .frame(height: min(contentHeight, maxHeight))
                    .background(.bar)
                } else {
                    blocks(shown)
                }
            }
        }
        .onAppear { drafts = ComposerDraft.others(in: productConversationId, excluding: excluding) }
    }

    private func blocks(_ shown: [ComposerDraft]) -> some View {
        VStack(alignment: .leading, spacing: 8) {
            ForEach(shown, id: \.rowId) { draft in
                ReadOnlyDraftBlock(draft: draft)
            }
        }
        .padding(.horizontal, 12)
        .padding(.vertical, 6)
    }
}

/// One unsent draft of another row: its text, notes, images and a submission being
/// sent, with Copy text and Discard. Nothing here edits it or appends to it.
struct ReadOnlyDraftBlock: View {
    let draft: ComposerDraft
    @State private var confirmsDiscard = false
    @State private var shownImage: ShownImage?

    private struct ShownImage: Identifiable {
        let id: Int
    }

    private var summary: String {
        var parts = ["Unsent draft"]
        let images = draft.images.count + (draft.submission?.images.count ?? 0)
        if images > 0 { parts.append(images == 1 ? "1 image" : "\(images) images") }
        let notes = draft.annotations.count + (draft.unfinishedNote == nil ? 0 : 1)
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
            if let submission = draft.submission, !submission.text.isEmpty {
                Text("Being sent: \(submission.text)")
                    .font(.caption)
                    .foregroundStyle(.secondary)
            }
            let images = draft.images + (draft.submission?.images ?? [])
            if !images.isEmpty {
                ScrollView(.horizontal, showsIndicators: false) {
                    HStack(spacing: 6) {
                        ForEach(Array(images.enumerated()), id: \.offset) { index, image in
                            Button { shownImage = ShownImage(id: index) } label: {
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
                    DraftImageViewer(image: images[shown.id]) { shownImage = nil }
                }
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
