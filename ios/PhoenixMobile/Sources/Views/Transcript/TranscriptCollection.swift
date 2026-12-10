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
    /// What is queued to send, below everything else.
    case queue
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

    /// Whether the reader follows the tail or reads (REQ-IOS-028), changed only by what the
    /// reader does, told by the scroll view's delegate.
    private(set) var scroll = TranscriptScroll()
    /// From opening until something arrives or the reader moves the transcript, its end is
    /// kept in view, whatever its rows' late sizes.
    private(set) var opening = true
    /// A finger is on the transcript, or a flick it started still moves it.
    private var movedByReader = false
    private var gestureOffset: CGFloat = 0
    /// The content's height and the view's size when the gesture began: whether anything
    /// was laid out during it.
    private var gestureContent: CGFloat = 0
    private var gestureBounds: CGSize = .zero
    /// Set for the rest of a reply once what is below it grew too tall to be kept in view
    /// with it: the reply's end is followed instead of the transcript's end.
    private var followsReplyEnd = false
    /// What is below the reply, as last measured.
    private var lastBelowReply: CGFloat = 0
    /// The view's size when what is followed was last placed, and whether that placement
    /// put the end of what is followed at the bottom edge. A transcript opened at its end
    /// above a tall queue has the reply's end above the view: a size change does not move
    /// it there.
    private var placedBounds: CGSize = .zero
    /// The view's insets then: the keyboard and the safe area change them, as a size does.
    private var placedInsets: UIEdgeInsets = .zero
    private var placedAtTarget = false
    /// The reader asked for the end ("New messages", a message sent from here): shown
    /// whatever the follow, also under VoiceOver.
    private var explicitEnd = false
    /// Since the last placement: the reply's text grew it, or something arrived.
    private var replyGrew = false
    private var arrivedPending = false
    /// In one update of the reply's cell: the bubble said it grew by its text, and the
    /// row's height grew. Both together are the reply's growth.
    private var replyTextGrew = false
    private var replyHeightGrew = false
    /// The end asked for is kept until the content's height settles.
    private var explicitContent: CGFloat = -1
    /// The text size changed: rows are sized again over the next passes, and what is
    /// followed is placed after each until the content's height settles.
    private var restyled = false
    private var restyledContent: CGFloat = -1
    private var messageCount = 0
    private var queuedIds: [String] = []
    private var outboxSession: ConversationSession?
    private var jumpToken: UUID?
    var follow = TranscriptFollowState() {
        didSet { follow.showNew = { [weak self] in self?.showNewMessages() } }
    }

    /// The end is kept in view, whatever rows above it change: while opening, and when the
    /// reader asked for it.
    var keepsEnd: Bool { opening || explicitEnd }

    /// What arrives moves the view: following, no finger on it, and VoiceOver not running.
    private var follows: Bool {
        scroll.mode == .following && !movedByReader && ConversationTranscriptView.Seen.followMoves
    }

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
        layout.measured = { [weak self] row, height in self?.took(row, height) }
        layout.keepsEnd = { [weak self] in self?.keepsEnd ?? false }
        let collectionView = TranscriptCollectionView(frame: view.bounds, collectionViewLayout: layout)
        collectionView.didLayout = { [weak self] in self?.placeAfterLayout() }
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
        follow.showNew = { [weak self] in self?.showNewMessages() }
        streaming.grewByText = { [weak self] in
            guard let self else { return }
            self.replyTextGrew = true
            self.pairReplyGrowth()
        }
        // Rows are as tall as their text: at another text size, each is sized again, and
        // what is followed is kept in view.
        registerForTraitChanges([UITraitPreferredContentSizeCategory.self]) { (self: Self, _) in
            self.textSizeChanged()
        }
        #if DEBUG
        Self.current = self
        #endif
    }

    func update(
        messages list: [Message], toolIndex: [String: ToolUseRef], streamingText: String,
        streamingRequestId: String?, environment: TranscriptRowEnvironment, compact: Bool = false,
        outboxSession: ConversationSession? = nil, queuedIds: [String] = [],
        streamStartSequence: Int64? = nil, jump: MarkdownJump? = nil
    ) {
        loadViewIfNeeded()
        context.take(environment, toolIndex: toolIndex)
        // While a reply streams, a message that arrived after it started is drawn below
        // it, so that nothing is inserted above a reader inside it (REQ-IOS-028).
        let split = ConversationTranscriptView.rows(list, streaming: !streamingText.isEmpty, startedAfter: streamStartSequence)
        let built = TranscriptUnit.build(split.above, compact: compact)
        let below = split.below.map { TranscriptUnit.message($0) }
        var changed: [TranscriptRow] = []
        var next: [String: TranscriptUnit] = [:]
        for unit in built + below {
            next[unit.id] = unit
            if let old = units[unit.id], old.messages != unit.messages {
                changed.append(.unit(unit.id))
            }
        }
        let textBefore = streaming.text
        let replyBefore = !textBefore.isEmpty
        // Another reply, with or without an empty one between: what this reply latched ends.
        let anotherReply = streaming.requestId != nil && streamingRequestId != nil && streamingRequestId != streaming.requestId
        let replyEnded = (replyBefore && streamingText.isEmpty) || anotherReply
        streaming.text = streamingText
        streaming.requestId = streamingRequestId
        for id in units.keys where next[id] == nil { heights[.unit(id)] = nil }
        if streamingText.isEmpty { heights[.streaming] = nil }
        units = next
        self.outboxSession = outboxSession
        let queued = outboxSession != nil && !queuedIds.isEmpty
        if !queued { heights[.queue] = nil }
        rows = built.map { .unit($0.id) } + (streamingText.isEmpty ? [] : [.streaming])
            + below.map { .unit($0.id) } + (queued ? [.queue] : [])
        if replyEnded {
            followsReplyEnd = false
            lastBelowReply = 0
        }
        // Entries are made on this device only, so a new last one was just sent: the reader
        // follows it.
        // What is queued when the transcript opens was not just sent.
        let opened = dataSource.snapshot().numberOfItems > 0
        let sent = opened && (queuedIds.last.map { !self.queuedIds.contains($0) } ?? false)
        // What is queued changed: the queue's row is sized again.
        if queuedIds != self.queuedIds { heights[.queue] = nil }
        self.queuedIds = queuedIds
        if sent { showEndFromHere() }
        // Once the transcript has opened, a change of what it draws ends the opening.
        if dataSource.snapshot().numberOfItems > 0, streamingText != textBefore || list.count != messageCount {
            opening = false
        }
        // Something arrived: a follower is shown it, a reader is offered it.
        if dataSource.snapshot().numberOfItems > 0,
           TranscriptScroll.arrived(messagesBefore: messageCount, after: list.count,
                                    replyBefore: replyBefore, replyAfter: !streamingText.isEmpty) {
            opening = false
            if scroll.mode == .reading || !ConversationTranscriptView.Seen.followMoves {
                offer(true)
            } else {
                arrivedPending = true
            }
        }
        messageCount = list.count
        // What a row draws changed: its height is measured again when it is drawn.
        for row in changed { heights[row] = nil }

        var snapshot = NSDiffableDataSourceSnapshot<Int, TranscriptRow>()
        snapshot.appendSections([0])
        snapshot.appendItems(rows)
        let current = Set(dataSource.snapshot().itemIdentifiers)
        snapshot.reconfigureItems(changed.filter { current.contains($0) })
        layout.rows = rows
        matchWidth()
        if opening || explicitEnd, collectionView.bounds.height > 0 {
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
        if let jump, jump.token != jumpToken {
            jumpToken = jump.token
            show(jump, compact: compact)
        }
    }

    override func viewDidLayoutSubviews() {
        super.viewDidLayoutSubviews()
        #if DEBUG
        MainThreadWatchdog.mark("transcript layout")
        #endif
        matchWidth()
        settle()
    }

    private func textSizeChanged() {
        heights = [:]
        restyled = true
        restyledContent = -1
        layout.invalidateLayout()
        collectionView.setNeedsLayout()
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
        case .queue:
            guard let session = outboxSession else { return nil }
            return AnyView(MeasuredRow(report: report) {
                ContextualRow(context: context) { _ in
                    VStack(alignment: .leading, spacing: TranscriptLayout.spacing) { OutboxSection(session: session) }
                }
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

    /// A row's height, from its cell's first size or a later change. The reply grew by its
    /// own text, not by something the reader opened in it, when a parse later than the one
    /// drawn when the view was last placed is drawn.
    private func took(_ row: TranscriptRow, _ height: CGFloat) {
        let known = heights[row]
        heights[row] = height
        if row == .streaming, let known, height > known + 0.5 {
            replyHeightGrew = true
            pairReplyGrowth()
        }
    }

    private func pairReplyGrowth() {
        guard replyTextGrew, replyHeightGrew else { return }
        replyTextGrew = false
        replyHeightGrew = false
        replyGrew = true
        collectionView.setNeedsLayout()
    }

    /// After a change of rows or size: the end while opening or asked for; else, while
    /// followed, what is followed when the reply grew, something arrived or the view
    /// changed size.
    private func settle() {
        guard !rows.isEmpty, collectionView.bounds.height > 0 else { return }
        if opening || explicitEnd || arrivedPending { sizeTheEnd() }
        collectionView.layoutIfNeeded()
        placeAfterLayout()
    }

    /// The height of what is drawn below the reply: messages that arrived during it, and
    /// what is queued. Rows not drawn yet are sized for it, as they decide what is followed.
    private var belowReply: CGFloat {
        guard let at = rows.firstIndex(of: .streaming) else { return 0 }
        let width = collectionView.bounds.width - TranscriptLayout.insets.left - TranscriptLayout.insets.right
        var total: CGFloat = 0
        for row in rows[(at + 1)...] {
            if heights[row] == nil, width > 0, let view = rowView(row) {
                sizer.rootView = view
                heights[row] = sizer.sizeThatFits(in: CGSize(width: width, height: .greatestFiniteMagnitude)).height
                sizer.rootView = AnyView(EmptyView())
                layout.invalidateLayout()
            }
            total += (heights[row] ?? TranscriptLayout.estimate) + TranscriptLayout.spacing
        }
        return total
    }

    private var viewport: CGFloat {
        collectionView.bounds.height - collectionView.adjustedContentInset.top - collectionView.adjustedContentInset.bottom
    }

    /// What is below the reply is kept in view with it while it takes at most half the
    /// view, unless it grew past that during this reply.
    private var withQueue: Bool {
        guard rows.contains(.streaming) else { return true }
        let below = belowReply
        if TranscriptScroll.latchesReplyEnd(belowGrewFrom: lastBelowReply, to: below, viewport: viewport, streaming: true) {
            followsReplyEnd = true
        }
        lastBelowReply = below
        return !followsReplyEnd && TranscriptScroll.queueFits(queue: below, viewport: viewport)
    }

    /// Where the end of what is followed is in the content: the reply's, when what is below
    /// it is too tall, else the transcript's.
    private func targetEnd(withQueue: Bool) -> CGFloat {
        if !withQueue {
            return layout.frame(of: .streaming).maxY + TranscriptLayout.insets.bottom
        }
        return layout.collectionViewContentSize.height
    }

    /// How far the end of what is followed is below the view's bottom edge.
    private func targetBelow(withQueue: Bool) -> CGFloat {
        targetEnd(withQueue: withQueue)
            - (collectionView.contentOffset.y + collectionView.bounds.height - collectionView.adjustedContentInset.bottom)
    }

    private var targetBelow: CGFloat { targetBelow(withQueue: withQueue) }

    /// After each layout pass: the end while opening or asked for; else, while followed,
    /// what is followed, when the reply grew, something arrived or the view changed size.
    private func placeAfterLayout() {
        guard !rows.isEmpty, collectionView.bounds.height > 0 else { return }
        defer {
            // A growth not paired within this update of the cell is not the reply's.
            replyTextGrew = false
            replyHeightGrew = false
        }
        if explicitEnd {
            showEnd()
            let content = layout.collectionViewContentSize.height
            if abs(content - explicitContent) < 0.5 { explicitEnd = false }
            explicitContent = content
            return
        }
        if opening {
            showEnd()
            return
        }
        let withQueue = withQueue
        guard follows else { return }
        let size = collectionView.bounds.size
        if restyled {
            let content = layout.collectionViewContentSize.height
            if abs(content - restyledContent) < 0.5 { restyled = false }
            restyledContent = content
        }
        let resized = size != placedBounds || collectionView.adjustedContentInset != placedInsets || restyled
        guard replyGrew || arrivedPending || resized else { return }
        replyGrew = false
        arrivedPending = false
        if (resized && placedAtTarget) || TranscriptScroll.followsGrowth(targetBelow: targetBelow(withQueue: withQueue)) {
            placeTarget(withQueue: withQueue)
        } else if resized {
            placed()
        }
    }

    private func placeTarget(withQueue: Bool) {
        let view = collectionView!
        if withQueue {
            showEnd()
            return
        }
        #if DEBUG
        ConversationTranscriptView.replyEndFollowsForTesting += 1
        #endif
        let top = -view.adjustedContentInset.top
        let end = max(top, layout.collectionViewContentSize.height + view.adjustedContentInset.bottom - view.bounds.height)
        let target = min(end, max(top, targetEnd(withQueue: false) + view.adjustedContentInset.bottom - view.bounds.height))
        if abs(view.contentOffset.y - target) > 0.5 { view.contentOffset.y = target }
        placed()
        placedAtTarget = true
    }

    /// What the view was placed for: the view's size.
    private func placed() {
        placedBounds = collectionView.bounds.size
        placedInsets = collectionView.adjustedContentInset
    }

    private func showEnd() {
        let view = collectionView!
        let end = layout.collectionViewContentSize.height + view.adjustedContentInset.bottom - view.bounds.height
        let target = max(-view.adjustedContentInset.top, end)
        if abs(view.contentOffset.y - target) > 0.5 { view.contentOffset.y = target }
        placed()
        placedAtTarget = withQueue
    }

    /// "New messages" offered or taken away, with room below the last row for it, so that
    /// it covers nothing.
    private func offer(_ shown: Bool) {
        guard follow.offersNew != shown else { return }
        follow.offersNew = shown
        collectionView.contentInset.bottom = shown ? CollectionTranscript.offerHeight : 0
    }

    /// The transcript's end, asked for by the reader: shown, and followed from here.
    private func showEndFromHere() {
        scroll.apply(.shownEnd)
        opening = false
        offer(false)
        explicitEnd = true
        explicitContent = -1
        collectionView.setNeedsLayout()
    }

    /// "New messages": the end, followed from here.
    private func showNewMessages() {
        showEndFromHere()
        sizeTheEnd()
        collectionView.layoutIfNeeded()
        placeAfterLayout()
    }

    /// A passage the reader asked for, in the middle of the view: they read there.
    private func show(_ jump: MarkdownJump, compact: Bool) {
        opening = false
        scroll.apply(.readerSettled(atTail: false))
        offer(false)
        let unit = units.values.first { $0.contains(jump.messageID) }
        if case .toolRun(let run) = unit { MachineInputExpansion.shared.open(run.id) }
        guard let unit, let path = dataSource.indexPath(for: .unit(unit.id)) else { return }
        collectionView.layoutIfNeeded()
        collectionView.scrollToItem(at: path, at: .centeredVertically, animated: false)
    }

    // MARK: - The reader

    func scrollViewWillBeginDragging(_ scrollView: UIScrollView) {
        opening = false
        movedByReader = true
        gestureOffset = scrollView.contentOffset.y
        gestureContent = layout.collectionViewContentSize.height
        gestureBounds = scrollView.bounds.size
    }

    /// During a gesture, or the flick it started: a move that leaves the tail reads.
    func scrollViewDidScroll(_ scrollView: UIScrollView) {
        guard movedByReader else { return }
        let offset = scrollView.contentOffset.y
        // Pulled past either end: the bounce back is not the reader's.
        let top = -scrollView.adjustedContentInset.top
        let bottom = max(top, scrollView.contentSize.height + scrollView.adjustedContentInset.bottom - scrollView.bounds.height)
        let beyond = offset < top - 0.5 || offset > bottom + 0.5
        if scroll.mode == .following, !beyond,
           TranscriptScroll.leavesTail(from: gestureOffset, to: offset, targetBelow: targetBelow) {
            scroll.apply(.readerLeftTail)
        }
        gestureOffset = offset
    }

    func scrollViewDidEndDragging(_ scrollView: UIScrollView, willDecelerate decelerate: Bool) {
        if !decelerate { readerLetGo() }
    }

    func scrollViewDidEndDecelerating(_ scrollView: UIScrollView) {
        readerLetGo()
    }

    func scrollViewDidScrollToTop(_ scrollView: UIScrollView) {
        opening = false
        scroll.apply(.readerSettled(atTail: false))
    }

    /// The reader let go and the transcript stopped: at the tail they follow. What grew
    /// during a gesture that never left the tail is shown; otherwise the place where the
    /// finger let go is kept.
    private func readerLetGo() {
        guard movedByReader else { return }
        movedByReader = false
        let wasFollowing = scroll.mode == .following
        let withQueue = withQueue
        let atTail = TranscriptScroll.atTail(below: targetBelow(withQueue: withQueue))
        scroll.apply(.readerLetGo(atTail: atTail))
        placed()
        placedAtTarget = atTail
        guard scroll.mode == .following else { return }
        offer(false)
        let laidOut = layout.collectionViewContentSize.height != gestureContent || collectionView.bounds.size != gestureBounds
        if TranscriptScroll.showsAfterLetGo(wasFollowing: wasFollowing, laidOutDuringGesture: laidOut),
           ConversationTranscriptView.Seen.followMoves {
            placeTarget(withQueue: withQueue)
        }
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
    /// The bubble grew by a parse of its text, by the bubble's own rule (not a disclosure
    /// the reader opened in it).
    @ObservationIgnored var grewByText: () -> Void = {}
}

private struct StreamingReplyRow: View {
    let reply: StreamingReply

    var body: some View {
        StreamingBubble(
            text: reply.text, requestID: reply.requestId, stream: reply.stream,
            target: { _ in .end }, follow: { [reply] _ in reply.grewByText() })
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
