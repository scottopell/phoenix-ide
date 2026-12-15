import SwiftUI

/// The note being written on a passage, above the composer (REQ-IOS-025). The
/// keyboard opens only when the note field is tapped.
struct NoteDock: View {
    @Bindable var draft: ComposerDraft
    let unfinished: DraftUnfinishedNote
    @FocusState private var noteFocused: Bool

    private var isBlank: Bool {
        unfinished.note.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 2) {
            HStack(spacing: 4) {
                Text("“\(unfinished.anchor.quotation)”")
                    .font(.caption)
                    .foregroundStyle(.secondary)
                    .lineLimit(1)
                    .truncationMode(.tail)
                    .frame(maxWidth: .infinity, alignment: .leading)
                    .accessibilityLabel("Note on: \(unfinished.anchor.quotation)")
                Button {
                    draft.discardUnfinishedNote()
                } label: {
                    Image(systemName: "xmark.circle.fill")
                        .font(.body)
                        .symbolRenderingMode(.hierarchical)
                        .foregroundStyle(.secondary)
                        // A full touch target, over the spacing around the row.
                        .frame(width: 44, height: 44)
                        .contentShape(Rectangle())
                }
                // Not tinted: a gray clear button, legible in both appearances.
                .buttonStyle(.plain)
                .padding(.vertical, -12)
                .padding(.trailing, -10)
                .accessibilityLabel("Discard note")
                .accessibilityIdentifier("noteDock.discard")
            }
            .frame(minHeight: 20)
            HStack(alignment: .bottom, spacing: 4) {
                TextField("Note", text: Binding(
                    get: { draft.unfinishedNote?.note ?? "" },
                    set: { draft.editUnfinishedNote($0) }), axis: .vertical)
                    .lineLimit(1...4)
                    .padding(.horizontal, 10)
                    .padding(.vertical, 7)
                    .background(Color(.secondarySystemBackground))
                    .clipShape(RoundedRectangle(cornerRadius: 12))
                    .accessibilityIdentifier("noteDock.note")
                    .focused($noteFocused)
                    .onChange(of: noteFocused) { if noteFocused { draft.keepNote() } }
                Button {
                    if let number = draft.addUnfinishedNote() {
                        AccessibilityNotification.Announcement("Note \(number) added to your message").post()
                    }
                } label: {
                    Image(systemName: "plus.circle.fill")
                        .font(.title2)
                        .frame(width: 44, height: 44)
                        .contentShape(Rectangle())
                }
                .disabled(isBlank)
                .padding(.trailing, -6)
                .accessibilityLabel("Add to message")
                .accessibilityIdentifier("noteDock.add")
            }
        }
        .padding(.horizontal, 12)
        .padding(.top, 6)
        .padding(.bottom, 4)
        .background(.bar)
        // A touch on the dock keeps its note: it lands before the transcript's text gives
        // up its selection, which would otherwise close a blank note.
        .simultaneousGesture(DragGesture(minimumDistance: 0).onChanged { _ in draft.keepNote() })
        .accessibilityElement(children: .contain)
        .accessibilityIdentifier("noteDock")
    }
}
