import SwiftUI
import UIKit

/// One row of the collection transcript: a message by its id, or the reply as it streams.
enum TranscriptRow: Hashable, Sendable {
    /// A `TranscriptUnit`, by its id: a message, or a run of tool activity.
    case unit(String)
    case streaming
    /// What is queued to send, below everything else.
    case queue
    /// Loads the next earlier context, above everything else (43012).
    case loadEarlier
    /// Loads the live transcript's messages before its first loaded one, above them;
    /// the earlier contexts are offered once there are none.
    case loadOlder
    /// Where a context begins, by its transcript row: an earlier one, or the live one.
    case contextBoundary(String)
    /// A unit of an earlier context, by its id: read only.
    case earlierUnit(String)

    /// A row of the live context: what the transcript opens on and follows.
    var isLive: Bool {
        switch self {
        case .unit, .streaming, .queue: true
        case .loadEarlier, .loadOlder, .contextBoundary, .earlierUnit: false
        }
    }
}

/// Owns the collection view, its rows, their measured heights and its offset.
@MainActor
final class TranscriptCollectionController: UIViewController, UICollectionViewDelegate {
    private let layout = TranscriptLayout()
    private(set) var collectionView: UICollectionView!
    private var dataSource: UICollectionViewDiffableDataSource<Int, TranscriptRow>!

    private var units: [String: TranscriptUnit] = [:]
    /// Selecting in the agent messages.
    private(set) var textSelection: TranscriptSelection?
    /// The units of the earlier contexts shown, by id.
    private var earlierUnits: [String: TranscriptUnit] = [:]
    /// The earlier segment (`transcript_row_id`) owning each unit in `earlierUnits`.
    private var earlierUnitSegment: [String: String] = [:]
    private var earlier = EarlierContexts.none
    /// The earlier contexts' own tool calls, which draw their results.
    private var earlierToolIndex: [String: ToolUseRef] = [:]
    private var earlierQuestionSettlements = QuestionSettlements.none
    private var older = OlderMessages.none
    private var loadOlder: () -> Void = {}
    /// The first live message's sequence, to tell older messages from new ones.
    private var firstSequence: Int64?
    private var loadEarlier: () -> Void = {}
    private var onJumpFailed: (MarkdownJump) -> Void = { _ in }
    private var rows: [TranscriptRow] = []
    /// The reply as it streams, observed by its one cell.
    private let streaming = StreamingReply()
    /// What every row reads besides its message, observed by the rows.
    private let context = TranscriptRowContext()
    #if DEBUG
    /// What the reader opened in this transcript's rows, for tests.
    var rowStateForTesting: TranscriptRowState { context.rowState }
    var jumpTargetsForTesting: MarkdownJumpTargets { context.jumpTargets }
    #endif

    /// The rows' heights as drawn at `measuredWidth`; a row without one is estimated.
    private var heights: [TranscriptRow: CGFloat] = [:]
    private var measuredWidth: CGFloat = 0

    /// Every follow decision (REQ-IOS-028): the controller measures, sends what happened,
    /// and applies the command it gets back.
    private(set) var placement = TranscriptPlacement()
    var scroll: TranscriptScroll { placement.scroll }
    var opening: Bool { placement.opening }
    /// The offset at the last move of a reader's gesture.
    private var gestureOffset: CGFloat = 0
    private var messageCount = 0
    private var queuedIds: [String] = []
    private var outboxSession: ConversationSession?
    private var jumpToken: UUID?
    var follow = TranscriptFollowState() {
        didSet { follow.showNew = { [weak self] in self?.showNewMessages() } }
    }

    /// The end is kept in view, whatever rows above it change.
    var keepsEnd: Bool { placement.keepsEnd }

    #if DEBUG
    /// Cells configured since the transcript was made: what an accessibility query built.
    private(set) var cellsConfigured = 0
    /// The rows any cell was configured for.
    private(set) var rowsConfigured: Set<TranscriptRow> = []
    /// Heights reported that changed what was known.
    private(set) var heightsChanged = 0
    /// The rows, in order.
    var rowsForTesting: [TranscriptRow] { rows }
    /// Hosting controllers the cells made.
    var hostingsMade = 0
    /// Snapshots applied.
    private(set) var applies = 0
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
        collectionView.didLayout = { [weak self] in self?.laidOut() }
        collectionView.autoresizingMask = [.flexibleWidth, .flexibleHeight]
        collectionView.backgroundColor = .clear
        collectionView.keyboardDismissMode = .interactive
        collectionView.alwaysBounceVertical = true
        collectionView.delegate = self
        collectionView.accessibilityIdentifier = "conversation.transcript"
        view.addSubview(collectionView)
        self.collectionView = collectionView
        textSelection = TranscriptSelection(collectionView, reader: .init(
            began: { [weak self] in
                guard let self else { return }
                scrollViewWillBeginDragging(self.collectionView)
            },
            stopped: { [weak self] in self?.readerStopped() }
        )) { [weak self] row, id in self?.drawn(row, messageID: id) }

        let registration = UICollectionView.CellRegistration<TranscriptHostingCell, TranscriptRow> { [weak self] cell, _, row in
            self?.configure(cell, row)
        }
        dataSource = UICollectionViewDiffableDataSource(collectionView: collectionView) { view, path, row in
            view.dequeueConfiguredReusableCell(using: registration, for: path, item: row)
        }
        follow.showNew = { [weak self] in self?.showNewMessages() }
        streaming.grewByText = { [weak self] in
            guard let self else { return }
            self.send(.replyGrewByText)
            self.collectionView.setNeedsLayout()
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
        streamStartSequence: Int64? = nil, jump: MarkdownJump? = nil,
        onJumpFailed: @escaping (MarkdownJump) -> Void = { _ in },
        earlier: EarlierContexts = .none, loadEarlier: @escaping () -> Void = {},
        older: OlderMessages = .none, loadOlder: @escaping () -> Void = {}
    ) {
        loadViewIfNeeded()
        self.loadEarlier = loadEarlier
        self.loadOlder = loadOlder
        self.onJumpFailed = onJumpFailed
        let olderChanged = older != self.older
        self.older = older
        // Messages put before the first one are older ones: they are not arrivals, and the
        // reader keeps what they read.
        let previousFirst = self.firstSequence
        let prepended = previousFirst.map { first in list.prefix { $0.sequence_id < first }.count } ?? 0
        self.firstSequence = list.first?.sequence_id
        let (earlierRows, earlierUnitsChanged) = earlierRows(earlier, compact: compact)
        let earlierChanged = earlier != self.earlier
        self.earlier = earlier
        if earlierChanged { earlierToolIndex = earlier.toolIndex }
        if earlierChanged { earlierQuestionSettlements = earlier.questionSettlements }
        context.take(
            environment, toolIndex: toolIndex,
            questionSettlements: environment.questionSettlements.merging(earlierQuestionSettlements))
        // While a reply streams, a message that arrived after it started is drawn below
        // it, so that nothing is inserted above a reader inside it (REQ-IOS-028).
        let split = ConversationTranscriptView.rows(list, streaming: !streamingText.isEmpty, startedAfter: streamStartSequence)
        let built = TranscriptUnit.build(split.above, compact: compact)
        let below = split.below.map { TranscriptUnit.message($0) }
        var changed: [TranscriptRow] = earlierUnitsChanged
        var next: [String: TranscriptUnit] = [:]
        for unit in built + below {
            next[unit.id] = unit
            if let old = units[unit.id], unit.differs(from: old) {
                changed.append(.unit(unit.id))
            }
        }
        let change = TranscriptPlacement.change(
            messagesBefore: messageCount + prepended, after: list.count, replyBefore: streaming.text, replyAfter: streamingText,
            requestBefore: streaming.requestId, requestAfter: streamingRequestId)
        streaming.text = streamingText
        streaming.requestId = streamingRequestId
        // The reply that ended: the first message no unit held before.
        let replyRow: TranscriptRow? = change.replyBoundary && streamingText.isEmpty
            ? list.first { message in !units.values.contains { $0.contains(message.message_id) } }
                .flatMap { message in next.values.first { $0.contains(message.message_id) } }
                .map { .unit($0.id) }
            : nil
        for id in units.keys where next[id] == nil { heights[.unit(id)] = nil }
        if streamingText.isEmpty { heights[.streaming] = nil }
        units = next
        context.jumpTargets.keepPending { id in
            next.values.contains { $0.contains(id) }
                || (!older.available && earlierUnits.values.contains { $0.contains(id) })
        }
        self.outboxSession = outboxSession
        let queued = outboxSession != nil && !queuedIds.isEmpty
        if !queued { heights[.queue] = nil }
        let above: [TranscriptRow] = older.available ? [.loadOlder] : earlierRows
        rows = above + built.map { .unit($0.id) } + (streamingText.isEmpty ? [] : [.streaming])
            + below.map { .unit($0.id) } + (queued ? [.queue] : [])
        // The load row and the boundaries draw the earlier contexts' state.
        if earlierChanged {
            changed += earlierRows.filter { if case .earlierUnit = $0 { return false } else { return true } }
        }
        if olderChanged { changed.append(.loadOlder) }
        // What is queued when the transcript opens was not just sent; a new last entry
        // afterwards was, since entries are made on this device only.
        let opened = dataSource.snapshot().itemIdentifiers.contains(where: \.isLive)
        let sent = opened && (queuedIds.last.map { !self.queuedIds.contains($0) } ?? false)
        // What is queued changed: the queue's row is sized again.
        let queueChanged = queuedIds != self.queuedIds
        if queueChanged { heights[.queue] = nil }
        self.queuedIds = queuedIds
        if opened, change.changed {
            send(.changed(arrived: change.arrived, replyBoundary: change.replyBoundary,
                          followMoves: ConversationTranscriptView.Seen.followMoves))
        }
        if sent { send(.explicitEnd) }
        messageCount = list.count
        // What a row draws changed: its height is measured again when it is drawn.
        for row in changed { heights[row] = nil }

        let shown = dataSource.snapshot().itemIdentifiers
        // Rows put above the reader keep what they read where it is; so does a reply that
        // ended, its row taking the place the streaming one had.
        let anchor = placement.keepsEnd ? nil
            : earlierChanged || prepended > 0 ? readingAnchor(in: shown)
            : replyRow.flatMap { replyEndAnchor(in: shown, reply: $0) }
        layout.rows = rows
        matchWidth()
        // Drawn at its height, not an estimate, so what follows it does not move.
        if anchor != nil, let replyRow { presize(replyRow) }
        // Nothing the rows draw from changed (the connection's state, say): no snapshot.
        guard rows != shown || !changed.isEmpty || queueChanged else {
            settle()
            jumpIfNew(jump, compact: compact)
            return
        }
        var snapshot = NSDiffableDataSourceSnapshot<Int, TranscriptRow>()
        snapshot.appendSections([0])
        snapshot.appendItems(rows)
        // Only a row shown before and still shown is drawn again in place.
        let current = Set(shown).intersection(rows)
        snapshot.reconfigureItems(changed.filter { current.contains($0) })
        if placement.keepsEnd, collectionView.bounds.height > 0 {
            // Applying lays the rows out at once: at the end, and with the end's heights known.
            sizeTheEnd()
            layout.invalidateLayout()
            layout.prepare()
            showEnd()
        }
        #if DEBUG
        MainThreadWatchdog.mark("snapshot apply")
        applies += 1
        #endif
        dataSource.apply(snapshot, animatingDifferences: false)
        if let anchor { restore(anchor) }
        #if DEBUG
        MainThreadWatchdog.mark("transcript settle")
        #endif
        settle()
        jumpIfNew(jump, compact: compact)
    }

    /// The rows of the earlier contexts shown, and the row that loads more, in order; their
    /// units are kept apart from the live ones, so they never count as arrivals.
    private func earlierRows(_ earlier: EarlierContexts, compact: Bool) -> (rows: [TranscriptRow], changed: [TranscriptRow]) {
        var result: [TranscriptRow] = earlier.offersMore || earlier.status != .ready ? [.loadEarlier] : []
        var changed: [TranscriptRow] = []
        var next: [String: TranscriptUnit] = [:]
        var nextSegments: [String: String] = [:]
        for segment in earlier.shown {
            result.append(.contextBoundary(segment.transcript_row_id))
            for unit in TranscriptUnit.build(segment.messages, compact: compact) {
                next[unit.id] = unit
                nextSegments[unit.id] = segment.transcript_row_id
                result.append(.earlierUnit(unit.id))
                // A unit keeps its first message's id as its grouping changes: drawn again.
                if let old = earlierUnits[unit.id], unit.differs(from: old) { changed.append(.earlierUnit(unit.id)) }
            }
        }
        if !earlier.shown.isEmpty { result.append(.contextBoundary(earlier.currentRowId)) }
        for id in earlierUnits.keys where next[id] == nil { heights[.earlierUnit(id)] = nil }
        earlierUnits = next
        earlierUnitSegment = nextSegments
        return (result, changed)
    }

    /// The first row in view that stays, and how far below the view's top it begins.
    private func readingAnchor(in shown: [TranscriptRow]) -> (row: TranscriptRow, below: CGFloat)? {
        let view = collectionView!
        let top = view.contentOffset.y + view.adjustedContentInset.top
        let staying = Set(rows)
        guard let row = shown.first(where: { row in
            staying.contains(row) && row != .loadEarlier && row != .loadOlder && layout.frame(of: row).maxY > top
        }) else { return nil }
        return (row, layout.frame(of: row).minY - top)
    }

    /// Where the row that now holds an ended reply goes: a row shown before keeps its top,
    /// a new one takes the streaming row's.
    private func replyEndAnchor(in shown: [TranscriptRow], reply: TranscriptRow) -> (row: TranscriptRow, below: CGFloat)? {
        let view = collectionView!
        let top = view.contentOffset.y + view.adjustedContentInset.top
        let visible = CGRect(x: 0, y: top, width: view.bounds.width, height: view.bounds.height - view.adjustedContentInset.top)
        // A reader away from the reply keeps the row they are reading: rows below them may
        // change order as the reply ends (a message drawn below it goes above).
        guard shown.contains(.streaming), layout.frame(of: .streaming).intersects(visible) else {
            return readingAnchor(in: shown)
        }
        let from: TranscriptRow = shown.contains(reply) ? reply : .streaming
        return (reply, layout.frame(of: from).minY - top)
    }

    /// Sizes a row before it is placed.
    private func presize(_ row: TranscriptRow) {
        let width = collectionView.bounds.width - TranscriptLayout.insets.left - TranscriptLayout.insets.right
        guard width > 0, heights[row] == nil, let view = rowView(row) else { return }
        sizer.rootView = view
        heights[row] = sizer.sizeThatFits(in: CGSize(width: width, height: .greatestFiniteMagnitude)).height
        sizer.rootView = AnyView(EmptyView())
        layout.invalidateLayout()
    }

    /// Puts the anchor row back where it was in the view.
    private func restore(_ anchor: (row: TranscriptRow, below: CGFloat)) {
        let view = collectionView!
        layout.invalidateLayout()
        layout.prepare()
        let target = layout.frame(of: anchor.row).minY - anchor.below - view.adjustedContentInset.top
        let top = -view.adjustedContentInset.top
        let end = max(top, layout.collectionViewContentSize.height + view.adjustedContentInset.bottom - view.bounds.height)
        view.contentOffset.y = min(end, max(top, target))
    }

    private func jumpIfNew(_ jump: MarkdownJump?, compact: Bool) {
        guard let jump, jump.token != jumpToken else { return }
        jumpToken = jump.token
        if !show(jump, compact: compact) {
            onJumpFailed(jump)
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
        send(.textSizeChanged)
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

    /// What the row draws of an agent message, for a selection in it. One of an earlier
    /// context takes no notes.
    private func drawn(_ row: TranscriptRow, messageID: String) -> TranscriptSelection.Drawn? {
        let unit: TranscriptUnit?
        let notes: ((MarkdownNoteRequest) -> Void)?
        switch row {
        case .unit(let id): (unit, notes) = (units[id], context.notesAction)
        case .earlierUnit(let id): (unit, notes) = (earlierUnits[id], nil)
        default: return nil
        }
        guard let unit, let message = unit.messages.first(where: { $0.message_id == messageID }),
              message.message_type == "agent" else { return nil }
        var hidesToolCalls = false
        if case .agentTurn = unit { hidesToolCalls = true }
        return TranscriptSelection.Drawn(content: message.content, hidesToolCalls: hidesToolCalls, notes: notes)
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
            case .agentTurn(let turn):
                return AnyView(MeasuredRow(report: report) {
                    ContextualRow(context: context) { AgentTurnRow(turn: turn, toolIndex: $0.toolIndex) }
                })
            case nil:
                return nil
            }
        case .streaming:
            let streaming = streaming
            return AnyView(MeasuredRow(report: report) {
                ContextualRow(context: context) { _ in StreamingReplyRow(reply: streaming) }
            })
        case .loadOlder:
            let older = older
            let load = loadOlder
            return AnyView(MeasuredRow(report: report) { OlderLoadRow(older: older, load: load) })
        case .loadEarlier:
            let earlier = earlier
            let load = loadEarlier
            return AnyView(MeasuredRow(report: report) { EarlierLoadRow(earlier: earlier, load: load) })
        case .contextBoundary(let rowId):
            let earlier = earlier
            let title = earlier.segments.first { $0.transcript_row_id == rowId }?.title
            return AnyView(MeasuredRow(report: report) {
                ContextBoundaryRow(
                    number: earlier.number(of: rowId), total: earlier.total, title: title,
                    isCurrent: rowId == earlier.currentRowId, handoff: earlier.handoff(into: rowId))
            })
        case .earlierUnit(let id):
            guard let unit = earlierUnits[id] else { return nil }
            let toolIndex = earlierToolIndex
            return AnyView(MeasuredRow(report: report) {
                ReadOnlyRow(context: context) { _ in
                    switch unit {
                    case .message(let message): MessageView(message: message, toolIndex: toolIndex)
                    case .toolRun(let run): ToolRunRow(run: run, toolIndex: toolIndex)
                    case .agentTurn(let turn): AgentTurnRow(turn: turn, toolIndex: toolIndex)
                    }
                }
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

    /// A row's height, from its cell's first size or a later change.
    private func took(_ row: TranscriptRow, _ height: CGFloat) {
        let known = heights[row]
        heights[row] = height
        if row == .streaming, let known, height > known + 0.5 { send(.replyHeightGrew) }
    }

    /// After a change of rows or size: the rows at the end are sized while the end is kept
    /// or something arrived, and the layout pass places what is followed.
    private func settle() {
        guard !rows.isEmpty, collectionView.bounds.height > 0 else { return }
        if placement.sizesTail { sizeTheEnd() }
        collectionView.layoutIfNeeded()
        laidOut()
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

    /// What the placement decides from, as measured now.
    private var geometry: TranscriptPlacement.Geometry {
        let view = collectionView!
        let edge = view.contentOffset.y + view.bounds.height - view.adjustedContentInset.bottom
        let content = layout.collectionViewContentSize.height
        return TranscriptPlacement.Geometry(
            content: content, bounds: view.bounds.size,
            insetTop: view.adjustedContentInset.top, insetBottom: view.adjustedContentInset.bottom,
            endBelow: content - edge,
            replyEndBelow: rows.contains(.streaming)
                ? layout.frame(of: .streaming).maxY + TranscriptLayout.insets.bottom - edge : nil,
            belowReply: belowReply,
            viewport: view.bounds.height - view.adjustedContentInset.top - view.adjustedContentInset.bottom,
            followMoves: ConversationTranscriptView.Seen.followMoves)
    }

    /// Sends what happened, and applies what is decided.
    private func send(_ event: TranscriptPlacement.Event) {
        apply(placement.handle(event))
        if follow.offersNew != placement.offersNew {
            follow.offersNew = placement.offersNew
            // Room below the last row for the control, so that it covers nothing.
            collectionView.contentInset.bottom = placement.offersNew ? CollectionTranscript.offerHeight : 0
        }
    }

    private func apply(_ command: TranscriptPlacement.Command) {
        switch command {
        case .keep:
            break
        case .placeEnd:
            showEnd()
        case .placeReplyEnd:
            placeReplyEnd()
        case .sizeTailThenPlaceEnd:
            sizeTheEnd()
            collectionView.setNeedsLayout()
        }
    }

    /// After each layout pass.
    private func laidOut() {
        textSelection?.follow()
        guard !rows.isEmpty, collectionView.bounds.height > 0 else { return }
        send(.layoutPassed(geometry))
    }

    private func placeReplyEnd() {
        #if DEBUG
        ConversationTranscriptView.replyEndFollowsForTesting += 1
        #endif
        let view = collectionView!
        let top = -view.adjustedContentInset.top
        let end = max(top, layout.collectionViewContentSize.height + view.adjustedContentInset.bottom - view.bounds.height)
        let replyEnd = layout.frame(of: .streaming).maxY + TranscriptLayout.insets.bottom
        let target = min(end, max(top, replyEnd + view.adjustedContentInset.bottom - view.bounds.height))
        if abs(view.contentOffset.y - target) > 0.5 { view.contentOffset.y = target }
    }

    private func showEnd() {
        let view = collectionView!
        let end = layout.collectionViewContentSize.height + view.adjustedContentInset.bottom - view.bounds.height
        let target = max(-view.adjustedContentInset.top, end)
        if abs(view.contentOffset.y - target) > 0.5 { view.contentOffset.y = target }
    }

    /// "New messages": the end, followed from here.
    private func showNewMessages() {
        send(.explicitEnd)
        collectionView.layoutIfNeeded()
        laidOut()
    }

    private func resolveJumpTarget(_ jump: MarkdownJump) -> (unit: TranscriptUnit, row: TranscriptRow)? {
        if let segmentRowID = jump.segmentRowID {
            guard let unit = earlierUnits.values.first(where: {
                earlierUnitSegment[$0.id] == segmentRowID && $0.contains(jump.messageID)
            }) else {
                return nil
            }
            return (unit, .earlierUnit(unit.id))
        }
        if let liveUnit = units.values.first(where: { $0.contains(jump.messageID) }) {
            return (liveUnit, .unit(liveUnit.id))
        }
        if let historicalUnit = earlierUnits.values.first(where: { $0.contains(jump.messageID) }) {
            return (historicalUnit, .earlierUnit(historicalUnit.id))
        }
        return nil
    }

    /// A passage the reader asked for, in the middle of the view: they read there.
    /// Returns false when the target row (including an exact historical `segmentRowID`)
    /// is not present in the applied snapshot, leaving follow placement untouched.
    @discardableResult
    private func show(_ jump: MarkdownJump, compact: Bool) -> Bool {
        guard let (unit, row) = resolveJumpTarget(jump),
              let path = dataSource.indexPath(for: row)
        else {
            return false
        }
        send(.jumped)
        if case .toolRun(let run) = unit { context.rowState.set(.collapsed(run.id), open: true) }
        // A collapsed input, such as a sub-agent's result or a handoff, opens to show it.
        if case .message(let message) = unit { context.rowState.set(.collapsed(message.message_id), open: true) }
        // A tool result in a turn is drawn only under its call's open chip.
        if case .agentTurn(let turn) = unit,
           let call = turn.results.first(where: { $0.value.message_id == jump.messageID })?.key
            ?? jump.toolCallID.flatMap({ id in turn.calls.contains { $0.id == id } ? id : nil })
        {
            context.rowState.selection(.turnCall(turn.agent.message_id)).selected = call
        }
        // Rows drawn for the first time take their heights as they are laid out, which moves
        // the row: it is scrolled to again until it stays.
        var offset = CGFloat.nan
        for _ in 0..<6 {
            collectionView.layoutIfNeeded()
            collectionView.scrollToItem(at: path, at: .centeredVertically, animated: false)
            collectionView.layoutIfNeeded()
            if abs(collectionView.contentOffset.y - offset) < 0.5 { break }
            offset = collectionView.contentOffset.y
        }
        // The row is in: its block centres the passage as the row is laid out.
        context.jumpTargets.jump(jump)
        collectionView.layoutIfNeeded()
        return true
    }

    // MARK: - The reader

    func scrollViewWillBeginDragging(_ scrollView: UIScrollView) {
        gestureOffset = scrollView.contentOffset.y
        send(.readerBegan(geometry))
    }

    /// During a gesture, or the flick it started.
    func scrollViewDidScroll(_ scrollView: UIScrollView) {
        guard placement.moving else { return }
        let offset = scrollView.contentOffset.y
        let top = -scrollView.adjustedContentInset.top
        let bottom = max(top, scrollView.contentSize.height + scrollView.adjustedContentInset.bottom - scrollView.bounds.height)
        send(.readerMoved(from: gestureOffset, to: offset, beyondContent: offset < top - 0.5 || offset > bottom + 0.5, geometry))
        gestureOffset = offset
    }

    func scrollViewDidEndDragging(_ scrollView: UIScrollView, willDecelerate decelerate: Bool) {
        if !decelerate { readerStopped() }
    }

    func scrollViewDidEndDecelerating(_ scrollView: UIScrollView) {
        readerStopped()
    }

    private func readerStopped() {
        send(.readerStopped(geometry))
    }

    func scrollViewDidScrollToTop(_ scrollView: UIScrollView) {
        send(.scrolledToTop(geometry))
    }
}

/// The values of the transcript's environment its rows read; the rest each cell's hosting
/// controller takes from its traits (ADR-370).
struct TranscriptRowEnvironment {
    let notes: ((MarkdownNoteRequest) -> Void)?
    let annotationMarks: [MarkdownAnnotationMark]
    let emphasized: Set<Int>
    let sourceServerURL: String
    let questionSettlements: QuestionSettlements
    let openURL: OpenURLAction
    let model: AppModel?

    init(values: EnvironmentValues, model: AppModel?) {
        notes = values.markdownNotes
        annotationMarks = values.markdownAnnotationMarks
        emphasized = values.markdownEmphasized
        sourceServerURL = values.sourceServerURL
        questionSettlements = values.questionSettlements
        openURL = values.openURL
        self.model = model
    }
}

/// The tool index and environment the rows draw with. A value is set only when it changed.
@MainActor @Observable
final class TranscriptRowContext {
    private(set) var toolIndex: [String: ToolUseRef] = [:]
    private(set) var questionSettlements = QuestionSettlements.none
    private(set) var annotationMarks: [MarkdownAnnotationMark] = []
    private(set) var emphasized: Set<Int> = []
    private(set) var sourceServerURL = ""
    private(set) var acceptsNotes = false
    private(set) var model: AppModel?
    /// What the reader opened in the rows, kept while the transcript is shown.
    @ObservationIgnored let rowState = TranscriptRowState()
    /// The text blocks the rows draw, which the transcript's jumps are handed to.
    @ObservationIgnored let jumpTargets = MarkdownJumpTargets()
    @ObservationIgnored private var notes: ((MarkdownNoteRequest) -> Void)?
    /// The transcript's link action, which opens links into Phoenix in the app: each
    /// cell's hosting root would otherwise have the system's.
    @ObservationIgnored private var openURL: OpenURLAction?

    func take(
        _ values: TranscriptRowEnvironment, toolIndex: [String: ToolUseRef],
        questionSettlements: QuestionSettlements = .none
    ) {
        if self.toolIndex != toolIndex { self.toolIndex = toolIndex }
        if self.questionSettlements != questionSettlements { self.questionSettlements = questionSettlements }
        if annotationMarks != values.annotationMarks { annotationMarks = values.annotationMarks }
        if emphasized != values.emphasized { emphasized = values.emphasized }
        if sourceServerURL != values.sourceServerURL { sourceServerURL = values.sourceServerURL }
        if acceptsNotes != (values.notes != nil) { acceptsNotes = values.notes != nil }
        if model !== values.model { model = values.model }
        notes = values.notes
        openURL = values.openURL
    }

    /// The latest link action, through one that does not change.
    @ObservationIgnored private(set) lazy var openURLAction = OpenURLAction { [weak self] url in
        guard let action = self?.openURL else { return .systemAction }
        action(url)
        return .handled
    }

    /// The latest note action, through one that does not change while notes are accepted.
    var notesAction: ((MarkdownNoteRequest) -> Void)? {
        acceptsNotes ? { [weak self] in self?.notes?($0) } : nil
    }
}

/// A row with the transcript's environment, from the context it follows.
private struct ContextualRow<Content: View>: View {
    let context: TranscriptRowContext
    @ViewBuilder let content: (TranscriptRowContext) -> Content

    var body: some View {
        content(context)
            .environment(\.markdownNotes, context.notesAction)
            .environment(\.markdownAnnotationMarks, context.annotationMarks)
            .environment(\.markdownEmphasized, context.emphasized)
            .environment(\.markdownJumpTargets, context.jumpTargets)
            .environment(\.isInTranscript, true)
            .environment(\.sourceServerURL, context.sourceServerURL)
            .environment(\.questionSettlements, context.questionSettlements)
            .environment(\.openURL, context.openURLAction)
            .environment(context.model)
            .environment(context.rowState)
    }
}

/// A row of an earlier context: the transcript's environment without its notes,
/// while still participating in citation jumps so `#message-` citations can centre
/// historical passages (43012).
private struct ReadOnlyRow<Content: View>: View {
    let context: TranscriptRowContext
    @ViewBuilder let content: (TranscriptRowContext) -> Content

    var body: some View {
        content(context)
            .environment(\.markdownJumpTargets, context.jumpTargets)
            .environment(\.isInTranscript, true)
            .environment(\.sourceServerURL, context.sourceServerURL)
            .environment(\.questionSettlements, context.questionSettlements)
            .environment(\.openURL, context.openURLAction)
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
    /// The row it draws.
    var row: TranscriptRow? { hostedRow }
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
