import SwiftUI

/// How many notes are attached, above the composer (REQ-IOS-025). It opens the sheet
/// and removes nothing.
struct AnnotationChip: View {
    let count: Int
    let open: () -> Void

    var body: some View {
        Button(action: open) {
            Label(count == 1 ? "1 note" : "\(count) notes", systemImage: "text.bubble")
                .font(.subheadline.weight(.medium))
                .padding(.horizontal, 12)
                .frame(minHeight: 32)
                .background(Color(.secondarySystemBackground), in: Capsule())
                .frame(minHeight: 44)
                .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .accessibilityHint("Opens the notes on this message")
        .accessibilityIdentifier("annotations.chip")
    }
}

/// The notes as the sheet lists them: a row keeps its place while the sheet is open,
/// and becomes a placeholder once its annotation is removed or sent.
struct AnnotationSheetRow: Identifiable, Equatable {
    enum State: Equatable {
        case editable
        case sending
        case removed
        case sent
    }

    var number: Int
    var anchor: DraftTextAnchor
    var note: String
    var state: State

    var id: Int { number }

    /// The rows for the draft's annotations and its submission's, in creation order.
    @MainActor
    static func rows(_ draft: ComposerDraft) -> [AnnotationSheetRow] {
        let editable = draft.annotations.map { AnnotationSheetRow(number: $0.number, anchor: $0.anchor, note: $0.note, state: .editable) }
        let sending = (draft.submission?.annotations ?? []).map {
            AnnotationSheetRow(number: $0.number, anchor: $0.anchor, note: $0.note, state: .sending)
        }
        return (editable + sending).sorted { $0.number < $1.number }
    }

    /// The rows as the draft now has them, each in its place: one gone since
    /// `previous` becomes a placeholder, sent if it was sending, removed otherwise.
    @MainActor
    static func next(_ previous: [AnnotationSheetRow], in draft: ComposerDraft) -> [AnnotationSheetRow] {
        let now = Dictionary(uniqueKeysWithValues: rows(draft).map { ($0.number, $0) })
        return previous.map { row in
            if let current = now[row.number] { return current }
            var gone = row
            gone.state = row.state == .sending || row.state == .sent ? .sent : .removed
            return gone
        }
    }
}

/// The notes on this draft, in one sheet: each can be opened, jumped to and removed.
struct AnnotationSheet: View {
    @Bindable var draft: ComposerDraft
    /// Whether notes can be changed: the conversation accepts chat.
    let isEditable: Bool
    /// Asks to bring a passage into view. Where it is not drawn, the sheet is left open
    /// and says why.
    let jump: (DraftTextAnchor, Int) -> PassagePlace
    /// The annotations whose passages are set apart while the sheet is shown.
    @Binding var emphasized: Set<Int>
    let close: () -> Void

    @State private var rows: [AnnotationSheetRow] = []
    @State private var path: [Int] = []
    @State private var visible: Set<Int> = []
    @State private var unavailable: (number: Int, why: String)?
    /// Each live row's height, so that its placeholder keeps its place exactly.
    @State private var rowHeights: [Int: CGFloat] = [:]
    @AccessibilityFocusState private var focus: Focus?

    enum Focus: Hashable {
        case row(Int)
        case close
    }

    var body: some View {
        NavigationStack(path: $path) {
            list
                .navigationTitle("Notes")
                .navigationBarTitleDisplayMode(.inline)
                .toolbar {
                    ToolbarItem(placement: .confirmationAction) {
                        Button("Done", action: close)
                            .accessibilityFocused($focus, equals: .close)
                            .accessibilityIdentifier("annotations.done")
                    }
                }
                .navigationDestination(for: Int.self) { number in
                    if let row = rows.first(where: { $0.number == number }) {
                        AnnotationDetail(
                            draft: draft, row: row, isEditable: isEditable && row.state == .editable,
                            unavailable: unavailable?.number == number ? unavailable?.why : nil,
                            jump: { tryJump(row) },
                            remove: {
                                draft.removeAnnotation(number: number)
                                rows = AnnotationSheetRow.next(rows, in: draft)
                                path.removeAll()
                                moveFocus(afterRemoving: number)
                            })
                        .onAppear { emphasized = [number] }
                    }
                }
        }
        .onAppear { rows = AnnotationSheetRow.rows(draft) }
        .onChange(of: AnnotationSheetRow.rows(draft)) { rows = AnnotationSheetRow.next(rows, in: draft) }
        .onChange(of: path) { old, new in
            // Back from a note: focus returns to its row, unless it was removed there, in
            // which case focus has already moved on.
            if new.isEmpty, let number = old.last,
               rows.contains(where: { $0.number == number && ($0.state == .editable || $0.state == .sending) }) {
                emphasized = [number]
                DispatchQueue.main.async { focus = .row(number) }
            }
        }
        .onChange(of: focus) { _, focus in
            if case .row(let number) = focus { emphasized = [number] }
        }
    }

    private var list: some View {
        let rows = self.rows
        let above = rows.prefix { !visible.contains($0.number) }.count
        let below = rows.reversed().prefix { !visible.contains($0.number) }.count
        let scrolled = !visible.isEmpty && above + below > 0
        return List {
            ForEach(rows) { row in
                rowView(row)
                    .onAppear { visible.insert(row.number) }
                    .onDisappear { visible.remove(row.number) }
            }
        }
        .listStyle(.plain)
        .safeAreaInset(edge: .top, spacing: 0) {
            if scrolled, above > 0 { hiddenCount("\(above) more above") }
        }
        .safeAreaInset(edge: .bottom, spacing: 0) {
            if scrolled, below > 0 { hiddenCount("\(below) more below") }
        }
    }

    private func hiddenCount(_ text: String) -> some View {
        Text(text)
            .font(.caption)
            .foregroundStyle(.secondary)
            .frame(maxWidth: .infinity)
            .padding(.vertical, 4)
            .background(.bar)
    }

    @ViewBuilder
    private func rowView(_ row: AnnotationSheetRow) -> some View {
        switch row.state {
        case .removed, .sent:
            // Inert, in the row's place: a repeated tap lands here and does nothing.
            Text(row.state == .removed ? "Note \(row.number) removed" : "Note \(row.number) sent")
                .font(.subheadline)
                .foregroundStyle(.secondary)
                .frame(maxWidth: .infinity, minHeight: max(48, rowHeights[row.number] ?? 48), alignment: .leading)
                .accessibilityFocused($focus, equals: .row(row.number))
                .accessibilityIdentifier("annotations.placeholder.\(row.number)")
        case .editable, .sending:
            HStack(spacing: 4) {
                Button {
                    path = [row.number]
                } label: {
                    HStack(alignment: .top, spacing: 8) {
                        AnnotationNumber(number: row.number)
                        VStack(alignment: .leading, spacing: 2) {
                            Text("“\(row.anchor.quotation)”")
                                .font(.caption)
                                .foregroundStyle(.secondary)
                                .lineLimit(1)
                            Text(row.note)
                                .font(.subheadline)
                                .foregroundStyle(.primary)
                                .lineLimit(2)
                            if row.state == .sending {
                                Text("Sending")
                                    .font(.caption.weight(.medium))
                                    .foregroundStyle(.orange)
                            }
                            if let unavailable, unavailable.number == row.number {
                                Text(unavailable.why)
                                    .font(.caption)
                                    .foregroundStyle(.red)
                            }
                        }
                        Spacer(minLength: 0)
                    }
                    .frame(minHeight: 48)
                    .contentShape(Rectangle())
                }
                .buttonStyle(.plain)
                .accessibilityElement(children: .combine)
                .accessibilityLabel("Note \(row.number) on: \(row.anchor.quotation). \(row.note)\(row.state == .sending ? ". Sending" : "")")
                .accessibilityHint("Opens the note")
                .accessibilityFocused($focus, equals: .row(row.number))
                .accessibilityIdentifier("annotations.open.\(row.number)")
                iconButton("arrow.up.forward.circle", label: "Jump to passage of note \(row.number)") { tryJump(row) }
                    .accessibilityIdentifier("annotations.jump.\(row.number)")
                if isEditable && row.state == .editable {
                    iconButton("trash", label: "Remove note \(row.number)", role: .destructive) {
                        draft.removeAnnotation(number: row.number)
                        rows = AnnotationSheetRow.next(rows, in: draft)
                        moveFocus(afterRemoving: row.number)
                    }
                    .accessibilityIdentifier("annotations.remove.\(row.number)")
                }
            }
            .background(GeometryReader { geometry in
                Color.clear
                    .onAppear { rowHeights[row.number] = geometry.size.height }
                    .onChange(of: geometry.size.height) { _, height in rowHeights[row.number] = height }
            })
        }
    }

    private func iconButton(
        _ symbol: String, label: String, role: ButtonRole? = nil, action: @escaping () -> Void
    ) -> some View {
        Button(role: role, action: action) {
            Image(systemName: symbol)
                .font(.body)
                // 44 pt on screen where the sheet draws its content smaller.
                .frame(width: 48, height: 48)
                .contentShape(Rectangle())
        }
        .buttonStyle(.borderless)
        .accessibilityLabel(label)
    }

    private func tryJump(_ row: AnnotationSheetRow) {
        if let why = jump(row.anchor, row.number).unavailable {
            unavailable = (row.number, why)
            AccessibilityNotification.Announcement("Note \(row.number): \(why)").post()
        } else {
            unavailable = nil
        }
    }

    /// To the next row still listed, else the one before, else the close control.
    private func moveFocus(afterRemoving number: Int) {
        let live = rows.filter { $0.state == .editable || $0.state == .sending }
        let next = live.first { $0.number > number } ?? live.last { $0.number < number }
        emphasized = next.map { [$0.number] } ?? []
        DispatchQueue.main.async { focus = next.map { .row($0.number) } ?? .close }
    }
}

/// One note, opened in the sheet: its whole quotation and its note, saved as typed.
struct AnnotationDetail: View {
    @Bindable var draft: ComposerDraft
    let row: AnnotationSheetRow
    let isEditable: Bool
    /// Why Jump could not show the passage, once it was asked to.
    let unavailable: String?
    let jump: () -> Void
    let remove: () -> Void

    var body: some View {
        Form {
            Section("Passage") {
                Text(row.anchor.quotation)
                    .textSelection(.enabled)
                    .accessibilityIdentifier("annotation.quotation")
                Button(action: jump) {
                    Label("Jump to passage", systemImage: "arrow.up.forward.circle")
                        .frame(minHeight: 44)
                }
                .accessibilityIdentifier("annotation.jump")
                if let unavailable {
                    Text(unavailable)
                        .font(.caption)
                        .foregroundStyle(.red)
                }
            }
            Section(row.state == .sending ? "Note (sending)" : "Note") {
                if isEditable {
                    TextField("Note", text: Binding(
                        get: { draft.annotations.first { $0.number == row.number }?.note ?? row.note },
                        set: { draft.editAnnotation(number: row.number, note: $0) }), axis: .vertical)
                        .lineLimit(3...10)
                        .accessibilityIdentifier("annotation.note")
                } else {
                    Text(row.note)
                        .accessibilityIdentifier("annotation.note")
                }
            }
        }
        .navigationTitle("Note \(row.number)")
        .navigationBarTitleDisplayMode(.inline)
        .toolbar {
            if isEditable {
                // Where the list's Done is: a repeated tap after going back closes the
                // sheet, and removes nothing.
                ToolbarItem(placement: .confirmationAction) {
                    Button("Remove", role: .destructive, action: remove)
                        .accessibilityLabel("Remove note \(row.number)")
                        .accessibilityIdentifier("annotation.remove")
                }
            }
        }
    }
}

/// A note's number, as drawn beside its passage.
struct AnnotationNumber: View {
    let number: Int

    var body: some View {
        Text("\(number)")
            .font(.caption.weight(.semibold).monospacedDigit())
            .frame(minWidth: 22, minHeight: 22)
            .background(Color(red: 220 / 255, green: 167 / 255, blue: 43 / 255).opacity(0.45), in: RoundedRectangle(cornerRadius: 4))
            .accessibilityHidden(true)
    }
}
