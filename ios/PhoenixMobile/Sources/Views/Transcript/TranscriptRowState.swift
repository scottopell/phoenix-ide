import SwiftUI

/// What the reader opened in the transcript's rows, by a key unique in the transcript. It is
/// kept by the transcript, not by a row's views, so a row drawn again shows it as the reader
/// left it (ADR-370).
@MainActor @Observable
final class TranscriptRowState {
    private var opened: Set<String> = []

    func isOpen(_ key: String) -> Bool { opened.contains(key) }

    func set(_ key: String, open: Bool) {
        if open { opened.insert(key) } else { opened.remove(key) }
    }
}

private struct TranscriptRowStateKey: EnvironmentKey {
    static let defaultValue: TranscriptRowState? = nil
}

extension EnvironmentValues {
    var transcriptRowState: TranscriptRowState? {
        get { self[TranscriptRowStateKey.self] }
        set { self[TranscriptRowStateKey.self] = newValue }
    }
}

private struct TranscriptRowScopeKey: EnvironmentKey {
    static let defaultValue = ""
}

extension EnvironmentValues {
    /// Where in the transcript a view is drawn: its message, then its tool call or result,
    /// then its place in a list. Part of every `RowOpen` key.
    var transcriptRowScope: String {
        get { self[TranscriptRowScopeKey.self] }
        set { self[TranscriptRowScopeKey.self] = newValue }
    }
}

private struct RowScope: ViewModifier {
    @Environment(\.transcriptRowScope) private var scope
    let part: String

    func body(content: Content) -> some View {
        content.environment(\.transcriptRowScope, scope.isEmpty ? part : scope + "/" + part)
    }
}

extension View {
    /// Draws this view one part further into the transcript's row scope.
    func rowScope(_ part: String) -> some View { modifier(RowScope(part: part)) }
}

/// Whether a part of a transcript row is open, by its name in the row's scope, kept by the
/// `TranscriptRowState` of what draws the row: the transcript, or the product history.
@MainActor @propertyWrapper
struct RowOpen: DynamicProperty {
    @Environment(\.transcriptRowState) private var store
    @Environment(\.transcriptRowScope) private var scope
    private let name: String

    init(_ name: String) { self.name = name }

    private var key: String { scope + "#" + name }

    var wrappedValue: Bool {
        get { store?.isOpen(key) ?? false }
        nonmutating set {
            assert(store != nil, "a row drawn without a TranscriptRowState cannot be opened")
            store?.set(key, open: newValue)
        }
    }
}
