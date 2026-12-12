import SwiftUI

/// The other unsent drafts of a ProductConversation, read-only, and the queued sends of
/// its other rows (REQ-IOS-026): above a row's composer, and in Product History where no
/// composer is shown.
struct OtherDrafts: View {
    /// `ComposerDraft.others`, read by the view that shows them when it appears: which
    /// rows hold drafts changes only by this app's own actions.
    let drafts: [ComposerDraft]
    /// `AppModel.otherQueuedRows`, read with the drafts.
    var queued = AppModel.QueuedRows()
    /// Above a composer the blocks scroll within this height; in History they do not.
    var maxHeight: CGFloat?
    /// While the keyboard is up the blocks are one line, opened by a tap: the composer and
    /// the transcript keep the room.
    var collapsed = false
    @State private var opened: Set<String> = []
    /// The blocks' own height, measured as they lay out.
    @State private var contentHeight: CGFloat = 0

    /// One thing shown: a draft, a queued send, or rows whose queue cannot be read.
    enum Item: Identifiable {
        /// A draft, with the queued entry made from its submission, shown in its block.
        case draft(ComposerDraft, entry: OutboxEntry?)
        case entry(String, OutboxEntry)
        case unreadable(Int)

        var id: String {
            switch self {
            case .draft(let draft, _): "draft:" + draft.rowId
            case .entry(_, let entry): "entry:" + entry.localId
            case .unreadable: "unreadable"
            }
        }

        var summary: String {
            switch self {
            case .draft(let draft, _): ReadOnlyDraftBlock.summary(draft)
            case .entry(_, let entry): QueuedEntryBlock.summary(entry)
            case .unreadable(let rows): OtherDrafts.unreadable(rows)
            }
        }
    }

    static func unreadable(_ rows: Int) -> String {
        rows == 1 ? "The queue of another transcript cannot be read" : "The queues of \(rows) other transcripts cannot be read"
    }

    private var items: [Item] { Self.items(drafts: drafts, queued: queued) }

    static func items(drafts: [ComposerDraft], queued: AppModel.QueuedRows) -> [Item] {
        // A draft whose discard has not been written stays, to say so.
        let shownDrafts = drafts.filter { !$0.stored.isEmpty || $0.durability == .unsaved }
        // An entry made from a submission the draft's block shows is shown there, once,
        // with its state.
        let queuedEntries = queued.rows.flatMap { row in row.entries.map { (row: row.rowId, entry: $0) } }
        let drafted = shownDrafts.map { draft in
            Item.draft(draft, entry: queuedEntries.first {
                $0.row == draft.rowId && $0.entry.localId == draft.submission?.local_id
            }?.entry)
        }
        let submitted = Set(shownDrafts.compactMap { draft in draft.submission.map { draft.rowId + "\u{0}" + $0.local_id } })
        let entries = queuedEntries
            .filter { !submitted.contains($0.row + "\u{0}" + $0.entry.localId) }
            .map { Item.entry($0.row, $0.entry) }
        return drafted + entries + (queued.unreadable.isEmpty ? [] : [.unreadable(queued.unreadable.count)])
    }

    var body: some View {
        let shown = items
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

    /// With the keyboard up and more than one thing to show: one line for them all.
    static func combinedSummary(_ items: [Item]) -> String {
        var drafts = 0, queued = 0, unreadable = 0
        for item in items {
            switch item {
            case .draft: drafts += 1
            case .entry: queued += 1
            case .unreadable(let rows): unreadable += rows
            }
        }
        var parts: [String] = []
        if drafts > 0 { parts.append(drafts == 1 ? "1 other draft" : "\(drafts) other drafts") }
        if queued > 0 { parts.append(queued == 1 ? "1 queued message" : "\(queued) queued messages") }
        if unreadable > 0 { parts.append(unreadable == 1 ? "1 queue unreadable" : "\(unreadable) queues unreadable") }
        return parts.joined(separator: " · ")
    }

    private func summaryRow(_ text: String, hint: String, open: @escaping () -> Void) -> some View {
        Button(action: open) {
            HStack(spacing: 6) {
                Image(systemName: "chevron.right").font(.caption2.weight(.semibold))
                Text(text).font(.caption.weight(.semibold)).lineLimit(1)
                Spacer(minLength: 0)
            }
            .foregroundStyle(.secondary)
            .frame(maxWidth: .infinity, minHeight: 44, alignment: .leading)
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .accessibilityHint(hint)
        .accessibilityIdentifier("otherDraft.summary")
    }

    @ViewBuilder
    private func blocks(_ shown: [Item]) -> some View {
        if collapsed, shown.count > 1, opened.isEmpty {
            // One 44 pt row for them all, whatever their number.
            summaryRow(Self.combinedSummary(shown), hint: "Shows them") { opened = Set(shown.map(\.id)) }
                .padding(.horizontal, 12)
                .onChange(of: collapsed) { _, collapsed in if collapsed { opened = [] } }
        } else {
            itemBlocks(shown)
        }
    }

    private func itemBlocks(_ shown: [Item]) -> some View {
        VStack(alignment: .leading, spacing: 8) {
            ForEach(shown) { item in
                if collapsed, !opened.contains(item.id) {
                    summaryRow(item.summary, hint: "Shows it") { opened.insert(item.id) }
                } else {
                    switch item {
                    case .draft(let draft, let entry): ReadOnlyDraftBlock(draft: draft, entry: entry)
                    case .entry(let row, let entry): QueuedEntryBlock(entry: entry, rowId: row)
                    case .unreadable(let rows):
                        Label(Self.unreadable(rows), systemImage: "exclamationmark.triangle")
                            .font(.caption)
                            .foregroundStyle(.orange)
                            .accessibilityIdentifier("otherDraft.unreadable")
                    }
                }
            }
        }
        .padding(.horizontal, 12)
        // A 44 pt row needs no more room around it.
        .padding(.vertical, collapsed ? 0 : 6)
        // Each time the keyboard comes up, every block is its summary again.
        .onChange(of: collapsed) { _, collapsed in if collapsed { opened = [] } }
    }
}

/// A send queued on another row of the conversation: its text, images and state, with
/// Copy text, and Retry and Discard when it failed, as the row's own queue offers them.
struct QueuedEntryBlock: View {
    let entry: OutboxEntry
    let rowId: String
    @Environment(AppModel.self) private var model
    /// The image shown full screen, held itself: the entry can change under it.
    @State private var shownImage: ShownEntryImage?

    /// "Queued message · failed".
    static func summary(_ entry: OutboxEntry) -> String {
        var parts = ["Queued message"]
        if !entry.images.isEmpty { parts.append(entry.images.count == 1 ? "1 image" : "\(entry.images.count) images") }
        switch entry.status {
        case .failed, .recoverableInconsistency: parts.append("failed")
        case .steeringQueued: parts.append("after the current turn")
        default: parts.append(entry.acceptedByServer ? "sent" : "waiting")
        }
        return parts.joined(separator: " · ")
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 6) {
            Text(Self.summary(entry))
                .font(.caption.weight(.semibold))
                .foregroundStyle(.secondary)
            OutboxEntryBody(
                entry: entry,
                withheldReason: model.withheldReason(row: rowId, entry: entry),
                onRetry: { model.retryQueued(row: rowId, localId: entry.localId) },
                onDiscard: { Task { await model.discardQueued(row: rowId, localId: entry.localId) } })
            if !entry.images.isEmpty {
                ScrollView(.horizontal, showsIndicators: false) {
                    HStack(spacing: 6) {
                        ForEach(Array(entry.images.enumerated()), id: \.offset) { index, image in
                            Button { shownImage = ShownEntryImage(image: image) } label: {
                                Base64ImageView(base64: image.data)
                                    .frame(height: 56)
                                    .clipShape(RoundedRectangle(cornerRadius: 6))
                            }
                            .buttonStyle(.plain)
                            .accessibilityLabel(entry.images.count > 1 ? "Image \(index + 1) of \(entry.images.count)" : "Image")
                            .accessibilityHint("Opens it full screen, to view or share")
                        }
                    }
                }
                .fullScreenCover(item: $shownImage) { shown in
                    DraftImageViewer(image: shown.image) { shownImage = nil }
                }
            }
            Button("Copy text") { Clipboard.pasteboard.string = entry.text }
                .font(.caption)
                .buttonStyle(.borderless)
                .frame(minHeight: 44)
                .disabled(entry.text.isEmpty)
                .accessibilityIdentifier("otherDraft.entryCopy")
        }
        .padding(10)
        .frame(maxWidth: .infinity, alignment: .leading)
        .background(Color.secondary.opacity(0.08), in: RoundedRectangle(cornerRadius: 10))
        .accessibilityElement(children: .contain)
        .accessibilityIdentifier("otherDraft.entry")
    }

    private struct ShownEntryImage: Identifiable {
        let id = UUID()
        let image: ImagePayload
    }
}

/// One unsent draft of another row: its text, notes, images and a submission being
/// sent, with Copy text and Discard. Nothing here edits it or appends to it.
struct ReadOnlyDraftBlock: View {
    let draft: ComposerDraft
    /// The queued entry made from the draft's submission, if its row's queue has one.
    var entry: OutboxEntry?
    @State private var confirmsDiscard = false
    @State private var shownImage: ShownImage?

    /// The image shown full screen, held itself: the draft's images can change under it,
    /// as when its submission is handed to the queue.
    private struct ShownImage: Identifiable {
        let id = UUID()
        let image: ImagePayload
    }

    private var summary: String { Self.summary(draft) }

    /// Where the send made from the draft's submission stands, as its queue says it.
    static func status(_ entry: OutboxEntry, draft: ComposerDraft) -> String {
        switch entry.status {
        case .steeringQueued: return "Queued for after current turn"
        case .failed, .recoverableInconsistency: return entry.lastError.map { "Failed: \($0)" } ?? "Failed to send"
        default:
            return entry.acceptedByServer
                ? "Sent — awaiting confirmation"
                : ConversationSession.withheldReason(for: entry, draft: draft) ?? "Queued — will send"
        }
    }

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
                if let entry {
                    Label(Self.status(entry, draft: draft), systemImage: "clock")
                        .font(.caption)
                        .foregroundStyle(.secondary)
                        .accessibilityIdentifier("otherDraft.sendState")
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
struct DraftImageViewer: View {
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
