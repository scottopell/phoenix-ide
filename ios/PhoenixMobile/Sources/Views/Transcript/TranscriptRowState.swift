import SwiftUI

/// Where in a transcript a view is drawn: its message, then its tool call or result, then
/// its place in a list.
struct TranscriptRowScope: Hashable, Sendable {
    var parts: [String] = []

    func appending(_ part: String) -> TranscriptRowScope {
        TranscriptRowScope(parts: parts + [part])
    }
}

/// One part of a transcript row that a reader can open: its scope and its name there.
struct RowPartKey: Hashable, Sendable {
    let scope: TranscriptRowScope
    let name: String
}

/// What the reader opened in the transcript's rows. It is kept by the transcript, not by a
/// row's views, so a row drawn again shows it as the reader left it (ADR-370). Each part is
/// observed on its own: opening one redraws only the views that read it.
@MainActor @Observable
final class TranscriptRowState {
    @MainActor @Observable
    final class Part {
        var open = false
    }

    @ObservationIgnored private var parts: [RowPartKey: Part] = [:]

    /// Which one of a part's items is open, if any.
    @MainActor @Observable
    final class Selection {
        var selected: String?
    }

    @ObservationIgnored private var selections: [RowPartKey: Selection] = [:]

    func selection(_ key: RowPartKey) -> Selection {
        if let selection = selections[key] { return selection }
        let selection = Selection()
        selections[key] = selection
        return selection
    }

    func part(_ key: RowPartKey) -> Part {
        if let part = parts[key] { return part }
        let part = Part()
        parts[key] = part
        return part
    }

    func isOpen(_ key: RowPartKey) -> Bool { part(key).open }

    #if DEBUG
    /// The parts asked for so far, for tests.
    var keysForTesting: Set<RowPartKey> { Set(parts.keys) }
    #endif

    func set(_ key: RowPartKey, open: Bool) { part(key).open = open }
}

private struct TranscriptRowScopeKey: EnvironmentKey {
    static let defaultValue = TranscriptRowScope()
}

extension EnvironmentValues {
    /// Where in the transcript a view is drawn. Part of every `RowOpen` key, and what
    /// `RowLocal` state belongs to.
    var transcriptRowScope: TranscriptRowScope {
        get { self[TranscriptRowScopeKey.self] }
        set { self[TranscriptRowScopeKey.self] = newValue }
    }
}

private struct RowScope: ViewModifier {
    @Environment(\.transcriptRowScope) private var scope
    let part: String

    func body(content: Content) -> some View {
        content.environment(\.transcriptRowScope, scope.appending(part))
    }
}

extension View {
    /// Draws this view one part further into the transcript's row scope.
    func rowScope(_ part: String) -> some View { modifier(RowScope(part: part)) }
}

/// Whether a part of a transcript row is open, by its name in the row's scope, kept by the
/// `TranscriptRowState` of what draws the row: the transcript, or the product history.
/// Anything that draws rows provides one; a row drawn without it does not draw.
@MainActor @propertyWrapper
struct RowOpen: DynamicProperty {
    @Environment(TranscriptRowState.self) private var store
    @Environment(\.transcriptRowScope) private var scope
    private let name: String

    init(_ name: String) { self.name = name }

    var wrappedValue: Bool {
        get { store.isOpen(RowPartKey(scope: scope, name: name)) }
        nonmutating set { store.set(RowPartKey(scope: scope, name: name), open: newValue) }
    }
}

/// Which one of a part's items is open, by the part's name in the row's scope, kept as
/// `RowOpen` is: one item at most, or none.
@MainActor @propertyWrapper
struct RowSelection: DynamicProperty {
    @Environment(TranscriptRowState.self) private var store
    @Environment(\.transcriptRowScope) private var scope
    private let name: String

    init(_ name: String) { self.name = name }

    var wrappedValue: String? {
        get { store.selection(RowPartKey(scope: scope, name: name)).selected }
        nonmutating set { store.selection(RowPartKey(scope: scope, name: name)).selected = newValue }
    }
}

/// State of a view in a transcript row that holds only while the view draws that row, such
/// as a copy's feedback, a sheet or a measured width. A view drawn again for another row,
/// as a reused cell does, reads its initial value: nothing of one row shows in another.
@MainActor @propertyWrapper
struct RowLocal<Value>: DynamicProperty {
    private struct Held {
        let scope: TranscriptRowScope
        let value: Value
    }

    @Environment(\.transcriptRowScope) private var scope
    @State private var held: Held?
    private let initial: Value

    init(wrappedValue: Value) { initial = wrappedValue }

    var wrappedValue: Value {
        get {
            if let held, held.scope == scope { return held.value }
            return initial
        }
        nonmutating set { held = Held(scope: scope, value: newValue) }
    }

    var projectedValue: Binding<Value> {
        Binding(get: { wrappedValue }, set: { wrappedValue = $0 })
    }
}

private struct RowWidth: ViewModifier {
    private struct Measured: Equatable {
        let scope: TranscriptRowScope
        let width: CGFloat
    }

    @Environment(\.transcriptRowScope) private var scope
    let width: Binding<CGFloat>

    func body(content: Content) -> some View {
        content.onGeometryChange(for: Measured.self) { [scope] in
            Measured(scope: scope, width: $0.size.width)
        } action: { width.wrappedValue = $0.width }
    }
}

extension View {
    /// Measures this view's width into `RowLocal` state, again for each row it draws.
    func rowWidth(_ width: Binding<CGFloat>) -> some View { modifier(RowWidth(width: width)) }
}
