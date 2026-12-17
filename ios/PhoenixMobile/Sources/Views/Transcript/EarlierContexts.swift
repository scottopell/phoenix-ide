import SwiftUI

/// The earlier contexts of an open conversation, which the transcript offers above the
/// live one (task 43012): loaded one at a time, newest first, from its Product History.
struct EarlierContexts: Equatable {
    enum Status: Equatable {
        case ready
        case loading
        /// Nothing cached and the server cannot be reached.
        case unavailable
    }

    /// The earlier contexts known, oldest first; empty until the Product History is read.
    var segments: [ProductConversationSegment] = []
    /// The conversation has earlier contexts, known or not yet read.
    var exist = false
    /// How many of the newest earlier contexts are shown.
    var loaded = 0
    var status = Status.ready
    /// The live context's transcript row, for its boundary.
    var currentRowId = ""

    static let none = EarlierContexts()

    /// The earlier contexts shown, oldest first.
    var shown: ArraySlice<ProductConversationSegment> { segments.suffix(min(loaded, segments.count)) }
    /// More can be loaded: some are known and not shown, or none is read yet.
    var offersMore: Bool { exist && (segments.isEmpty || loaded < segments.count) }
    /// Contexts in all, the live one included, when known.
    var total: Int? { segments.isEmpty ? nil : segments.count + 1 }

    /// The context number of an earlier segment, or of the live context.
    func number(of rowId: String) -> Int? {
        if rowId == currentRowId { return segments.isEmpty ? nil : segments.count + 1 }
        return segments.firstIndex { $0.transcript_row_id == rowId }.map { $0 + 1 }
    }

    /// The handoff that led into a context: the previous segment's.
    func handoff(into rowId: String) -> ProductConversationHandoff? {
        if rowId == currentRowId { return segments.last?.handoff }
        guard let i = segments.firstIndex(where: { $0.transcript_row_id == rowId }), i > 0 else { return nil }
        return segments[i - 1].handoff
    }

    /// The earlier contexts of the conversation whose live row is `currentRowId`, from a
    /// Product History: the segments before the live row's, oldest first. Nil when the
    /// history does not hold the live row (it predates its continuation).
    static func segments(
        before currentRowId: String, in history: [ProductConversationSegment]
    ) -> [ProductConversationSegment]? {
        let ordered = history.sorted { $0.segment_ordinal < $1.segment_ordinal }
        guard let current = ordered.firstIndex(where: { $0.transcript_row_id == currentRowId }) else { return nil }
        return Array(ordered[..<current])
    }

    /// The earlier contexts a loaded Product History gives, or nil when it gives none for
    /// this row: it does not hold the live row, or nothing comes before it. Nil is shown
    /// as unavailable, with Retry.
    static func loaded(from history: [ProductConversationSegment], currentRowId: String) -> [ProductConversationSegment]? {
        guard let found = segments(before: currentRowId, in: history), !found.isEmpty else { return nil }
        return found
    }

    /// Whether the conversation has earlier contexts, from what the app holds: its list
    /// row, whose chain root is another row when it was continued, or a Product History
    /// with more than the live row. The live session's conversation does not say.
    static func exist(
        listRow: Conversation?, currentRowId: String, history: [ProductConversationSegment]?
    ) -> Bool {
        if let root = listRow?.chain_root_id, root != currentRowId { return true }
        return (history.flatMap { segments(before: currentRowId, in: $0) }?.isEmpty == false)
    }

    /// The tool calls of the earlier contexts shown, by id: their results are drawn by
    /// their own tools' views, as the live ones are.
    var toolIndex: [String: ToolUseRef] {
        ConversationSession.toolUseIndex(shown.flatMap(\.messages))
    }

    /// How the earlier contexts' questions were settled, from their own messages.
    var questionSettlements: QuestionSettlements {
        QuestionSettlements(transcripts: shown.map(\.messages))
    }
}

/// The row that loads the next earlier context.
struct EarlierLoadRow: View {
    let earlier: EarlierContexts
    let load: () -> Void

    private var label: String {
        if let total = earlier.total {
            let next = earlier.segments.count - earlier.loaded
            return "Load context \(next) of \(total)"
        }
        return "Load earlier context"
    }

    var body: some View {
        HStack(spacing: 8) {
            switch earlier.status {
            case .loading:
                ProgressView().controlSize(.small)
                Text("Loading earlier context…").font(.callout).foregroundStyle(.secondary)
            case .unavailable:
                Label("Earlier contexts unavailable offline", systemImage: "icloud.slash")
                    .font(.callout)
                    .foregroundStyle(.secondary)
                Button("Retry", action: load).font(.callout.bold())
            case .ready:
                Button(action: load) {
                    Label(label, systemImage: "arrow.up.circle")
                        .font(.callout.bold())
                        .frame(minHeight: 44)
                        .contentShape(Rectangle())
                }
                .accessibilityHint("Shows it above, without moving what you read")
            }
            Spacer(minLength: 0)
        }
        .frame(minHeight: 44)
        .accessibilityIdentifier("transcript.loadEarlier")
    }
}

/// Where a context begins: its number and title, a heading, and the handoff that led
/// into it.
struct ContextBoundaryRow: View {
    let number: Int?
    let total: Int?
    let title: String?
    let isCurrent: Bool
    let handoff: ProductConversationHandoff?

    private var heading: String {
        var parts: [String] = []
        if let number, let total { parts.append("Context \(number) of \(total)") } else if let number { parts.append("Context \(number)") }
        if isCurrent { parts.append("this context") } else if let title, !title.isEmpty { parts.append(title) }
        return parts.joined(separator: ", ")
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 6) {
            if let handoff {
                ProductHistoryHandoffView(handoff: handoff)
            }
            HStack(spacing: 8) {
                Rectangle().fill(.tertiary).frame(height: 1)
                Text(heading)
                    .font(.caption.weight(.semibold))
                    .foregroundStyle(.secondary)
                    .fixedSize()
                    .accessibilityAddTraits(.isHeader)
                Rectangle().fill(.tertiary).frame(height: 1)
            }
            .accessibilityElement(children: .combine)
            .accessibilityLabel(heading)
            .accessibilityAddTraits(.isHeader)
            .accessibilityIdentifier("transcript.contextBoundary")
        }
        .padding(.vertical, 4)
    }
}

/// The row above the live transcript's first loaded message while older ones exist. It
/// loads them as the reader reaches it; a failed load offers to try again.
struct OlderLoadRow: View {
    let older: OlderMessages
    let load: () -> Void

    var body: some View {
        HStack(spacing: 8) {
            switch older.status {
            case .ready, .loading:
                ProgressView().controlSize(.small)
                Text("Loading earlier messages…").font(.callout).foregroundStyle(.secondary)
            case .failed:
                Label("Earlier messages didn't load", systemImage: "exclamationmark.triangle")
                    .font(.callout)
                    .foregroundStyle(.secondary)
                Button("Retry", action: load).font(.callout.bold())
            case .unavailable:
                Label("Earlier messages unavailable offline", systemImage: "icloud.slash")
                    .font(.callout)
                    .foregroundStyle(.secondary)
                Button("Retry", action: load).font(.callout.bold())
            }
            Spacer(minLength: 0)
        }
        .frame(minHeight: 44)
        .onAppear { if older.status == .ready { load() } }
        .onChange(of: older) { if older.status == .ready { load() } }
        .accessibilityElement(children: .combine)
        .accessibilityIdentifier("transcript.loadOlder")
    }
}
