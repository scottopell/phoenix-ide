import SwiftUI
import UIKit

/// Which container draws the transcript (ADR-370). The collection view replaces the lazy
/// stack slice by slice; until it is the default, it is chosen here.
enum TranscriptContainer {
    static let key = "transcript.container"
    static let collection = "collection"
    static let stack = "stack"

    static var usesCollection: Bool {
        UserDefaults.standard.string(forKey: key) == collection
    }
}

/// One row of the collection transcript: a message by its id, or the reply as it streams.
enum TranscriptRow: Hashable, Sendable {
    /// A `TranscriptUnit`, by its id: a message, or a run of tool activity.
    case unit(String)
    case streaming
}

/// The transcript as a UIKit collection view (ADR-370).
struct CollectionTranscript: UIViewControllerRepresentable {
    let messages: [Message]
    let toolIndex: [String: ToolUseRef]
    let streamingText: String
    var streamingRequestId: String?
    @Environment(AppModel.self) private var model: AppModel?
    @AppStorage(CompactToolActivity.key) private var compactToolActivity = CompactToolActivity.defaultOn

    func makeUIViewController(context: Context) -> TranscriptCollectionController {
        TranscriptCollectionController()
    }

    func updateUIViewController(_ controller: TranscriptCollectionController, context: Context) {
        controller.update(
            messages: messages, toolIndex: toolIndex, streamingText: streamingText,
            streamingRequestId: streamingRequestId,
            environment: TranscriptRowEnvironment(values: context.environment, model: model),
            compact: compactToolActivity)
    }
}

/// Owns the collection view, its rows, their measured heights and its offset.
@MainActor
final class TranscriptCollectionController: UIViewController, UICollectionViewDelegate {
    private let layout = TranscriptLayout()
    private(set) var collectionView: UICollectionView!
    private var dataSource: UICollectionViewDiffableDataSource<Int, TranscriptRow>!

    private var units: [String: TranscriptUnit] = [:]
    private var rows: [TranscriptRow] = []
    /// The reply as it streams, observed by its one cell.
    private let streaming = StreamingReply()
    /// What every row reads besides its message, observed by the rows.
    private let context = TranscriptRowContext()

    /// The rows' heights as drawn at `measuredWidth`; a row without one is estimated.
    private var heights: [TranscriptRow: CGFloat] = [:]
    private var measuredWidth: CGFloat = 0
    /// The end is kept in view from opening until the reader first moves the transcript.
    private(set) var keepsEnd = true

    #if DEBUG
    /// Cells configured since the transcript was made: what an accessibility query built.
    private(set) var cellsConfigured = 0
    /// The rows any cell was configured for.
    private(set) var rowsConfigured: Set<TranscriptRow> = []
    /// Heights reported that changed what was known.
    private(set) var heightsChanged = 0
    /// Hosting controllers the cells made.
    var hostingsMade = 0
    /// The rows a height is kept for.
    var rowsWithHeights: Set<TranscriptRow> { Set(heights.keys) }
    /// Rows sized before their cells were made.
    private(set) var presized = 0
    var layoutPasses: Int { layout.passes }
    static weak var current: TranscriptCollectionController?

    var debugState: String {
        guard let view = collectionView else { return "unloaded" }
        return String(format: "rows %d offset %.0f content %.0f bounds %.0fx%.0f inset %.0f/%.0f keepsEnd %d visible %d configured %d rowsConfigured %d",
                      rows.count, view.contentOffset.y, view.contentSize.height, view.bounds.width, view.bounds.height,
                      view.adjustedContentInset.top, view.adjustedContentInset.bottom, keepsEnd ? 1 : 0, view.visibleCells.count,
                      cellsConfigured, rowsConfigured.count)
    }
    #endif

    #if DEBUG
    override func viewWillAppear(_ animated: Bool) {
        super.viewWillAppear(animated)
        MainThreadWatchdog.mark("transcript appear")
    }

    override func viewWillDisappear(_ animated: Bool) {
        super.viewWillDisappear(animated)
        MainThreadWatchdog.mark("pop")
    }

    override func viewDidDisappear(_ animated: Bool) {
        super.viewDidDisappear(animated)
        MainThreadWatchdog.mark("transcript gone")
    }
    #endif

    override func viewDidLoad() {
        super.viewDidLoad()
        layout.height = { [weak self] row in self?.heights[row] }
        layout.measured = { [weak self] row, height in self?.heights[row] = height }
        layout.keepsEnd = { [weak self] in self?.keepsEnd ?? false }
        let collectionView = TranscriptCollectionView(frame: view.bounds, collectionViewLayout: layout)
        collectionView.didLayout = { [weak self] in
            guard let self, self.keepsEnd else { return }
            self.showEnd()
        }
        collectionView.autoresizingMask = [.flexibleWidth, .flexibleHeight]
        collectionView.backgroundColor = .clear
        collectionView.keyboardDismissMode = .interactive
        collectionView.alwaysBounceVertical = true
        collectionView.delegate = self
        collectionView.accessibilityIdentifier = "conversation.transcript"
        view.addSubview(collectionView)
        self.collectionView = collectionView

        let registration = UICollectionView.CellRegistration<TranscriptHostingCell, TranscriptRow> { [weak self] cell, _, row in
            self?.configure(cell, row)
        }
        dataSource = UICollectionViewDiffableDataSource(collectionView: collectionView) { view, path, row in
            view.dequeueConfiguredReusableCell(using: registration, for: path, item: row)
        }
        #if DEBUG
        Self.current = self
        #endif
    }

    func update(
        messages list: [Message], toolIndex: [String: ToolUseRef], streamingText: String,
        streamingRequestId: String?, environment: TranscriptRowEnvironment, compact: Bool = false
    ) {
        loadViewIfNeeded()
        context.take(environment, toolIndex: toolIndex)
        let built = TranscriptUnit.build(list, compact: compact)
        var changed: [TranscriptRow] = []
        var next: [String: TranscriptUnit] = [:]
        for unit in built {
            next[unit.id] = unit
            if let old = units[unit.id], old.messages != unit.messages {
                changed.append(.unit(unit.id))
            }
        }
        streaming.text = streamingText
        streaming.requestId = streamingRequestId
        for id in units.keys where next[id] == nil { heights[.unit(id)] = nil }
        if streamingText.isEmpty { heights[.streaming] = nil }
        units = next
        rows = built.map { .unit($0.id) } + (streamingText.isEmpty ? [] : [.streaming])
        // What a row draws changed: its height is measured again when it is drawn.
        for row in changed { heights[row] = nil }

        var snapshot = NSDiffableDataSourceSnapshot<Int, TranscriptRow>()
        snapshot.appendSections([0])
        snapshot.appendItems(rows)
        let current = Set(dataSource.snapshot().itemIdentifiers)
        snapshot.reconfigureItems(changed.filter { current.contains($0) })
        layout.rows = rows
        matchWidth()
        if keepsEnd, collectionView.bounds.height > 0 {
            // Applying lays the rows out at once: at the end, and with the end's heights known.
            sizeTheEnd()
            layout.invalidateLayout()
            layout.prepare()
            showEnd()
        }
        #if DEBUG
        MainThreadWatchdog.mark("snapshot apply")
        #endif
        dataSource.apply(snapshot, animatingDifferences: false)
        #if DEBUG
        MainThreadWatchdog.mark("transcript settle")
        #endif
        settle()
    }

    override func viewDidLayoutSubviews() {
        super.viewDidLayoutSubviews()
        #if DEBUG
        MainThreadWatchdog.mark("transcript layout")
        #endif
        matchWidth()
        settle()
    }

    /// Heights hold for one width: at another, every row is sized again.
    private func matchWidth() {
        let width = collectionView.bounds.width
        guard width != measuredWidth else { return }
        measuredWidth = width
        heights = [:]
        layout.invalidateLayout()
    }

    private func configure(_ cell: TranscriptHostingCell, _ row: TranscriptRow) {
        #if DEBUG
        cellsConfigured += 1
        rowsConfigured.insert(row)
        #endif
        cell.knownHeight = { [weak self] in self?.heights[row] }
        guard let view = rowView(row) else { return }
        cell.host(row, view, in: self)
    }

    private func rowView(_ row: TranscriptRow) -> AnyView? {
        let report: (CGFloat) -> Void = { [weak self] height in self?.measured(row, height) }
        let context = context
        switch row {
        case .unit(let id):
            switch units[id] {
            case .message(let message):
                return AnyView(MeasuredRow(report: report) {
                    ContextualRow(context: context) { MessageView(message: message, toolIndex: $0.toolIndex) }
                })
            case .toolRun(let run):
                return AnyView(MeasuredRow(report: report) {
                    ContextualRow(context: context) { ToolRunRow(run: run, toolIndex: $0.toolIndex) }
                })
            case nil:
                return nil
            }
        case .streaming:
            let streaming = streaming
            return AnyView(MeasuredRow(report: report) {
                ContextualRow(context: context) { _ in StreamingReplyRow(reply: streaming) }
            })
        }
    }

    /// Sizes rows before their cells exist, in the controller's traits: hidden, in view.
    private lazy var sizer: UIHostingController<AnyView> = {
        let sizer = UIHostingController(rootView: AnyView(EmptyView()))
        sizer.safeAreaRegions = []
        sizer.view.isHidden = true
        addChild(sizer)
        view.insertSubview(sizer.view, at: 0)
        sizer.didMove(toParent: self)
        return sizer
    }()

    /// While the end is kept: the rows that fill the view from the end are sized before
    /// they are placed, so that only their cells are made, each at its height.
    private func sizeTheEnd() {
        let width = collectionView.bounds.width - TranscriptLayout.insets.left - TranscriptLayout.insets.right
        guard width > 0 else { return }
        var filled: CGFloat = 0
        var sized = false
        for row in rows.reversed() {
            if filled >= collectionView.bounds.height { break }
            if heights[row] == nil, let view = rowView(row) {
                #if DEBUG
                presized += 1
                #endif
                sizer.rootView = view
                heights[row] = sizer.sizeThatFits(in: CGSize(width: width, height: .greatestFiniteMagnitude)).height
                sized = true
            }
            filled += (heights[row] ?? TranscriptLayout.estimate) + TranscriptLayout.spacing
        }
        sizer.rootView = AnyView(EmptyView())
        if sized { layout.invalidateLayout() }
    }

    /// A drawn row whose height changed after it was sized, such as a reply that grows or
    /// a row that opens: the layout takes the new height as it takes a cell's first size.
    private func measured(_ row: TranscriptRow, _ height: CGFloat) {
        guard collectionView.bounds.width == measuredWidth, height > 0 else { return }
        guard let known = heights[row], abs(known - height) >= 0.5 else { return }
        #if DEBUG
        heightsChanged += 1
        #endif
        layout.resize(row, to: height)
    }

    /// After a change of rows or size: the end stays in view while it is kept.
    private func settle() {
        guard keepsEnd, !rows.isEmpty, collectionView.bounds.height > 0 else { return }
        sizeTheEnd()
        collectionView.layoutIfNeeded()
        showEnd()
    }

    private func showEnd() {
        let view = collectionView!
        let end = layout.collectionViewContentSize.height + view.adjustedContentInset.bottom - view.bounds.height
        let target = max(-view.adjustedContentInset.top, end)
        if abs(view.contentOffset.y - target) > 0.5 { view.contentOffset.y = target }
    }

    // MARK: - The reader

    func scrollViewWillBeginDragging(_ scrollView: UIScrollView) {
        keepsEnd = false
    }

    func scrollViewDidScrollToTop(_ scrollView: UIScrollView) {
        keepsEnd = false
    }
}

/// The values of the transcript's environment its rows read; the rest each cell's hosting
/// controller takes from its traits (ADR-370).
struct TranscriptRowEnvironment {
    let addNote: ((MarkdownSelection) -> Void)?
    let annotationMarks: [MarkdownAnnotationMark]
    let emphasized: Set<Int>
    let jump: MarkdownJump?
    let sourceServerURL: String
    let model: AppModel?

    init(values: EnvironmentValues, model: AppModel?) {
        addNote = values.markdownAddNote
        annotationMarks = values.markdownAnnotationMarks
        emphasized = values.markdownEmphasized
        jump = values.markdownJump
        sourceServerURL = values.sourceServerURL
        self.model = model
    }
}

/// The tool index and environment the rows draw with. A value is set only when it changed.
@MainActor @Observable
final class TranscriptRowContext {
    private(set) var toolIndex: [String: ToolUseRef] = [:]
    private(set) var annotationMarks: [MarkdownAnnotationMark] = []
    private(set) var emphasized: Set<Int> = []
    private(set) var jump: MarkdownJump?
    private(set) var sourceServerURL = ""
    private(set) var acceptsNotes = false
    private(set) var model: AppModel?
    /// What the reader opened in the rows, kept while the transcript is shown.
    @ObservationIgnored let rowState = TranscriptRowState()
    @ObservationIgnored private var addNote: ((MarkdownSelection) -> Void)?

    func take(_ values: TranscriptRowEnvironment, toolIndex: [String: ToolUseRef]) {
        if self.toolIndex != toolIndex { self.toolIndex = toolIndex }
        if annotationMarks != values.annotationMarks { annotationMarks = values.annotationMarks }
        if emphasized != values.emphasized { emphasized = values.emphasized }
        if jump != values.jump { jump = values.jump }
        if sourceServerURL != values.sourceServerURL { sourceServerURL = values.sourceServerURL }
        if acceptsNotes != (values.addNote != nil) { acceptsNotes = values.addNote != nil }
        if model !== values.model { model = values.model }
        addNote = values.addNote
    }

    /// The latest note action, through one that does not change while notes are accepted.
    var addNoteAction: ((MarkdownSelection) -> Void)? {
        acceptsNotes ? { [weak self] in self?.addNote?($0) } : nil
    }
}

/// A row with the transcript's environment, from the context it follows.
private struct ContextualRow<Content: View>: View {
    let context: TranscriptRowContext
    @ViewBuilder let content: (TranscriptRowContext) -> Content

    var body: some View {
        content(context)
            .environment(\.markdownAddNote, context.addNoteAction)
            .environment(\.markdownAnnotationMarks, context.annotationMarks)
            .environment(\.markdownEmphasized, context.emphasized)
            .environment(\.markdownJump, context.jump)
            .environment(\.sourceServerURL, context.sourceServerURL)
            .environment(context.model)
            .environment(context.rowState)
    }
}

/// The streaming reply's text, observed by its cell.
@MainActor @Observable
final class StreamingReply {
    var text = ""
    var requestId: String?
    /// Its parse, kept with it.
    @ObservationIgnored let stream = MarkdownStream()
}

private struct StreamingReplyRow: View {
    let reply: StreamingReply

    var body: some View {
        StreamingBubble(text: reply.text, requestID: reply.requestId, stream: reply.stream)
    }
}

/// A cell whose row is drawn by a hosting controller, a child of the transcript's (ADR-370).
final class TranscriptHostingCell: UICollectionViewCell {
    private var hosting: UIHostingController<AnyView>?
    private var hostedRow: TranscriptRow?
    /// The row's height as last sized at this width, if it still holds.
    var knownHeight: () -> CGFloat? = { nil }

    /// The row's height at the width the layout gives it: sized once, then known.
    override func preferredLayoutAttributesFitting(
        _ layoutAttributes: UICollectionViewLayoutAttributes
    ) -> UICollectionViewLayoutAttributes {
        guard knownHeight() == nil, let hosting else { return layoutAttributes }
        let size = hosting.sizeThatFits(in: CGSize(width: layoutAttributes.size.width, height: .greatestFiniteMagnitude))
        let fitted = layoutAttributes.copy() as! UICollectionViewLayoutAttributes
        fitted.size.height = size.height
        return fitted
    }

    /// The same row is drawn again in place; another row gets a hosting controller of its
    /// own, so that nothing of the row before, its elements or a selection, comes with it.
    func host(_ row: TranscriptRow, _ view: AnyView, in parent: UIViewController) {
        if let hosting, hostedRow == row {
            hosting.rootView = view
            return
        }
        if let old = hosting {
            old.willMove(toParent: nil)
            old.view.removeFromSuperview()
            old.removeFromParent()
        }
        hostedRow = row
        #if DEBUG
        (parent as? TranscriptCollectionController)?.hostingsMade += 1
        #endif
        let hosting = UIHostingController(rootView: view)
        hosting.safeAreaRegions = []
        hosting.view.backgroundColor = .clear
        hosting.view.frame = contentView.bounds
        hosting.view.autoresizingMask = [.flexibleWidth, .flexibleHeight]
        parent.addChild(hosting)
        contentView.addSubview(hosting.view)
        hosting.didMove(toParent: parent)
        self.hosting = hosting
    }
}

/// Tells its controller when a layout pass has placed the rows, with every cell sized.
final class TranscriptCollectionView: UICollectionView {
    var didLayout: () -> Void = {}

    override func layoutSubviews() {
        super.layoutSubviews()
        didLayout()
    }
}

/// A row laid out at its own height, whatever the cell's, which it reports when it changes:
/// a row that opens, or a reply that grows, is measured again.
private struct MeasuredRow<Content: View>: View {
    let report: (CGFloat) -> Void
    @ViewBuilder let content: () -> Content

    var body: some View {
        content()
            .fixedSize(horizontal: false, vertical: true)
            .frame(maxWidth: .infinity, alignment: .topLeading)
            .onGeometryChange(for: CGFloat.self) { $0.size.height } action: { report($0) }
    }
}

/// Rows one above the other, each at its measured height or, until its cell is sized, a
/// fixed estimate.
final class TranscriptLayout: UICollectionViewLayout {
    var rows: [TranscriptRow] = []
    var height: (TranscriptRow) -> CGFloat? = { _ in nil }
    var measured: (TranscriptRow, CGFloat) -> Void = { _, _ in }
    var keepsEnd: () -> Bool = { false }

    static let estimate: CGFloat = 120
    static let spacing: CGFloat = 10
    static let insets = UIEdgeInsets(top: 8, left: 12, bottom: 8, right: 12)

    private var frames: [CGRect] = []
    private var index: [TranscriptRow: Int] = [:]
    private var contentHeight: CGFloat = 0
    /// The offset the adjustments since the last pass move to; UIKit sums them.
    private var plannedOffset: CGFloat?

    #if DEBUG
    private(set) var passes = 0
    #endif

    override func prepare() {
        super.prepare()
        #if DEBUG
        passes += 1
        #endif
        plannedOffset = nil
        let width = (collectionView?.bounds.width ?? 0) - Self.insets.left - Self.insets.right
        var y = Self.insets.top
        frames = []
        index = [:]
        for (i, row) in rows.enumerated() {
            let h = height(row) ?? Self.estimate
            frames.append(CGRect(x: Self.insets.left, y: y, width: max(0, width), height: h))
            index[row] = i
            y += h + Self.spacing
        }
        contentHeight = rows.isEmpty ? 0 : y - Self.spacing + Self.insets.bottom
    }

    override var collectionViewContentSize: CGSize {
        CGSize(width: collectionView?.bounds.width ?? 0, height: contentHeight)
    }

    func frame(of row: TranscriptRow) -> CGRect {
        index[row].map { frames[$0] } ?? .zero
    }

    override func layoutAttributesForElements(in rect: CGRect) -> [UICollectionViewLayoutAttributes]? {
        guard !frames.isEmpty else { return [] }
        // Rows are in order: the first whose bottom is past the rect's top, then on.
        var low = 0, high = frames.count
        while low < high {
            let mid = (low + high) / 2
            if frames[mid].maxY < rect.minY { low = mid + 1 } else { high = mid }
        }
        var result: [UICollectionViewLayoutAttributes] = []
        var i = low
        while i < frames.count, frames[i].minY <= rect.maxY {
            result.append(attributes(i))
            i += 1
        }
        return result
    }

    override func layoutAttributesForItem(at indexPath: IndexPath) -> UICollectionViewLayoutAttributes? {
        frames.indices.contains(indexPath.item) ? attributes(indexPath.item) : nil
    }

    private func attributes(_ i: Int) -> UICollectionViewLayoutAttributes {
        let attributes = UICollectionViewLayoutAttributes(forCellWith: IndexPath(item: i, section: 0))
        attributes.frame = frames[i]
        return attributes
    }

    override func shouldInvalidateLayout(forBoundsChange newBounds: CGRect) -> Bool {
        newBounds.width != collectionView?.bounds.width
    }

    override func shouldInvalidateLayout(
        forPreferredLayoutAttributes preferred: UICollectionViewLayoutAttributes,
        withOriginalAttributes original: UICollectionViewLayoutAttributes
    ) -> Bool {
        frames.indices.contains(original.indexPath.item)
            && abs(preferred.size.height - frames[original.indexPath.item].height) >= 0.5
    }

    override func invalidationContext(
        forPreferredLayoutAttributes preferred: UICollectionViewLayoutAttributes,
        withOriginalAttributes original: UICollectionViewLayoutAttributes
    ) -> UICollectionViewLayoutInvalidationContext {
        let context = super.invalidationContext(forPreferredLayoutAttributes: preferred, withOriginalAttributes: original)
        place(original.indexPath.item, height: preferred.size.height, in: context)
        return context
    }

    /// A row's height that changed after its cell was sized.
    func resize(_ row: TranscriptRow, to height: CGFloat) {
        guard let i = index[row] else { return measured(row, height) }
        let context = UICollectionViewLayoutInvalidationContext()
        place(i, height: height, in: context)
        invalidateLayout(with: context)
    }

    /// Takes row `i`'s height and moves what is in view by the change: the end while it is
    /// kept, else only for a row wholly above the view's top.
    private func place(_ i: Int, height: CGFloat, in context: UICollectionViewLayoutInvalidationContext) {
        guard frames.indices.contains(i), let view = collectionView else { return }
        let delta = height - frames[i].height
        measured(rows[i], height)
        context.contentSizeAdjustment = CGSize(width: 0, height: delta)
        // While the end is kept, the view goes to the end after the pass instead.
        let offset = plannedOffset ?? view.contentOffset.y
        if !keepsEnd(), frames[i].maxY <= offset + view.adjustedContentInset.top {
            context.contentOffsetAdjustment = CGPoint(x: 0, y: delta)
            plannedOffset = offset + delta
        }
        // So that a second change before the next pass is measured against this one.
        frames[i].size.height = height
        for j in frames.indices where j > i { frames[j].origin.y += delta }
        contentHeight += delta
    }
}
