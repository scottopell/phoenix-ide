import SwiftUI

/// The note being written on a passage, above the composer (REQ-IOS-025). The
/// keyboard opens only when the note field is tapped.
struct NoteDock: View {
    @Bindable var draft: ComposerDraft
    let unfinished: DraftUnfinishedNote

    var body: some View {
        VStack(alignment: .leading, spacing: 6) {
            HStack(alignment: .center, spacing: 8) {
                Text("“\(unfinished.anchor.quotation)”")
                    .font(.caption)
                    .foregroundStyle(.secondary)
                    .lineLimit(2)
                    .frame(maxWidth: .infinity, alignment: .leading)
                    .accessibilityLabel("Note on: \(unfinished.anchor.quotation)")
                Button {
                    draft.discardUnfinishedNote()
                } label: {
                    Image(systemName: "xmark.circle.fill")
                        .font(.title3)
                        .symbolRenderingMode(.hierarchical)
                        .foregroundStyle(.secondary)
                        .frame(minWidth: 44, minHeight: 44)
                }
                // Not tinted: a gray clear button, legible in both appearances.
                .buttonStyle(.plain)
                .accessibilityLabel("Discard note")
                .accessibilityIdentifier("noteDock.discard")
            }
            HStack(alignment: .bottom, spacing: 8) {
                TextField("Note", text: Binding(
                    get: { draft.unfinishedNote?.note ?? "" },
                    set: { draft.editUnfinishedNote($0) }), axis: .vertical)
                    .lineLimit(1...4)
                    .padding(.horizontal, 10)
                    .padding(.vertical, 8)
                    .background(Color(.secondarySystemBackground))
                    .clipShape(RoundedRectangle(cornerRadius: 12))
                    .accessibilityIdentifier("noteDock.note")
                Button("Add to message") {
                    if let number = draft.addUnfinishedNote() {
                        AccessibilityNotification.Announcement("Note \(number) added to your message").post()
                    }
                }
                .buttonStyle(.borderedProminent)
                .frame(minHeight: 44)
                .disabled(unfinished.note.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty)
                .accessibilityIdentifier("noteDock.add")
            }
        }
        .padding(.horizontal, 12)
        .padding(.vertical, 8)
        .background(.bar)
        .accessibilityElement(children: .contain)
        .accessibilityIdentifier("noteDock")
    }
}
