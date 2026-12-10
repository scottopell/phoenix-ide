import CoreGraphics

/// Where the collection transcript puts its view (REQ-IOS-028, ADR-370): every decision the
/// controller acts on, as a value. The controller measures, sends what happened, and applies
/// the command it gets back; it keeps no follow state of its own.
struct TranscriptPlacement: Equatable {
    /// What the controller measured at the moment of an event.
    struct Geometry: Equatable {
        /// The content's height and the view's size and insets.
        var content: CGFloat = 0
        var bounds: CGSize = .zero
        var insetTop: CGFloat = 0
        var insetBottom: CGFloat = 0
        /// How far the transcript's end is below the view's bottom edge.
        var endBelow: CGFloat = 0
        /// How far the reply's end is below the view's bottom edge, while a reply streams.
        var replyEndBelow: CGFloat?
        /// The height of what is drawn below the reply: what arrived during it, and the queue.
        var belowReply: CGFloat = 0
        /// The height the rows are seen in.
        var viewport: CGFloat = 0
        /// What arrives may move the view: VoiceOver is not running.
        var followMoves = true
    }

    enum Command: Equatable {
        case keep
        /// The transcript's end at the bottom edge.
        case placeEnd
        /// The reply's end at the bottom edge.
        case placeReplyEnd
        /// The rows at the end sized, then the end placed after the next layout pass.
        case sizeTailThenPlaceEnd
    }

    enum Event: Equatable {
        /// What the transcript draws changed, after it first drew. `arrived`: a message, or a
        /// reply that started, ended or replaced another. `replyBoundary`: a reply ended or
        /// another took its place.
        case changed(arrived: Bool, replyBoundary: Bool, followMoves: Bool)
        /// The reply's bubble grew by a parse of its text (its own rule, not a disclosure).
        case replyGrewByText
        /// The reply's row grew.
        case replyHeightGrew
        case textSizeChanged
        /// A layout pass placed the rows.
        case layoutPassed(Geometry)
        case readerBegan(Geometry)
        /// During a gesture or the flick it started. `beyondContent`: pulled past an end.
        case readerMoved(from: CGFloat, to: CGFloat, beyondContent: Bool, Geometry)
        /// The finger is off and the transcript stopped.
        case readerStopped(Geometry)
        /// A tap on the status bar took the transcript to its top.
        case scrolledToTop(Geometry)
        /// "New messages", or a message sent from here.
        case explicitEnd
        /// A passage the reader asked for.
        case jumped
    }

    private(set) var scroll = TranscriptScroll()
    /// From opening until what is drawn changes or the reader moves the transcript, its end
    /// is kept in view, whatever its rows' late sizes.
    private(set) var opening = true
    /// "New messages" is offered.
    private(set) var offersNew = false
    /// A finger is on the transcript, or a flick it started still moves it.
    private(set) var moving = false

    private var gestureContent: CGFloat = 0
    private var gestureBounds: CGSize = .zero
    /// For the rest of a reply, once what is below it grew past half the view.
    private(set) var followsReplyEnd = false
    private var lastBelowReply: CGFloat = 0
    /// What the last placement was for, and whether it put what is followed at the edge.
    private var placedBounds: CGSize = .zero
    private var placedInsets = CGPoint.zero
    private var placedAtTarget = false
    /// The end asked for, kept until the content's height settles.
    private var explicitPending = false
    private var explicitContent: CGFloat = -1
    /// After a text size change, until the content's height settles.
    private var restylePending = false
    private var restyleContent: CGFloat = -1
    /// Since the last placement: the reply grew by its text, or something arrived.
    private var replyGrew = false
    private var arrivedPending = false
    /// Within one layout pass: the two halves of the reply's growth.
    private var replyTextGrew = false
    private var replyHeightGrew = false

    /// What a change of what is drawn says: whether it changed at all, whether something
    /// arrived (a message, or a reply that started, ended or replaced another), and whether
    /// a reply ended or another took its place.
    static func change(
        messagesBefore: Int, after: Int, replyBefore: String, replyAfter: String,
        requestBefore: String?, requestAfter: String?
    ) -> (changed: Bool, arrived: Bool, replyBoundary: Bool) {
        let replaced = requestBefore != nil && requestAfter != nil && requestBefore != requestAfter
        let ended = !replyBefore.isEmpty && replyAfter.isEmpty
        let arrived = replaced || TranscriptScroll.arrived(
            messagesBefore: messagesBefore, after: after, replyBefore: !replyBefore.isEmpty, replyAfter: !replyAfter.isEmpty)
        return (replyAfter != replyBefore || after != messagesBefore || replaced, arrived, ended || replaced)
    }

    /// The end is kept, whatever rows above it change.
    var keepsEnd: Bool { opening || explicitPending }

    /// The rows at the end are sized before they are placed: while the end is kept, or when
    /// something arrived for a follower.
    var sizesTail: Bool { keepsEnd || arrivedPending }

    /// What is below the reply is kept in view with it while it takes at most half the view,
    /// unless it grew past that during this reply.
    private func withQueue(_ geometry: Geometry) -> Bool {
        guard geometry.replyEndBelow != nil else { return true }
        return !followsReplyEnd && TranscriptScroll.queueFits(queue: geometry.belowReply, viewport: geometry.viewport)
    }

    /// How far the end of what is followed is below the bottom edge.
    func targetBelow(_ geometry: Geometry) -> CGFloat {
        if !withQueue(geometry), let reply = geometry.replyEndBelow { return reply }
        return geometry.endBelow
    }

    private func target(_ geometry: Geometry) -> Command {
        withQueue(geometry) ? .placeEnd : .placeReplyEnd
    }

    private mutating func placed(_ geometry: Geometry, atTarget: Bool) {
        placedBounds = geometry.bounds
        placedInsets = CGPoint(x: geometry.insetTop, y: geometry.insetBottom)
        placedAtTarget = atTarget
    }

    private mutating func updateLatch(_ geometry: Geometry) {
        guard geometry.replyEndBelow != nil else { return }
        if TranscriptScroll.latchesReplyEnd(
            belowGrewFrom: lastBelowReply, to: geometry.belowReply, viewport: geometry.viewport, streaming: true) {
            followsReplyEnd = true
        }
        lastBelowReply = geometry.belowReply
    }

    /// Whether the content's height held since the last pass: what was waiting to be sized
    /// has been.
    private static func settles(_ content: CGFloat, _ last: inout CGFloat) -> Bool {
        defer { last = content }
        return abs(content - last) < 0.5
    }

    mutating func handle(_ event: Event) -> Command {
        switch event {
        case .changed(let arrived, let replyBoundary, let followMoves):
            opening = false
            if replyBoundary {
                followsReplyEnd = false
                lastBelowReply = 0
            }
            guard arrived else { return .keep }
            if scroll.mode == .reading || !followMoves {
                offersNew = true
            } else {
                arrivedPending = true
            }
            return .keep

        case .replyGrewByText:
            replyTextGrew = true
            return pairReplyGrowth()

        case .replyHeightGrew:
            replyHeightGrew = true
            return pairReplyGrowth()

        case .textSizeChanged:
            restylePending = true
            restyleContent = -1
            return .keep

        case .layoutPassed(let geometry):
            defer {
                // A growth not paired within this pass is not the reply's.
                replyTextGrew = false
                replyHeightGrew = false
            }
            if explicitPending {
                if Self.settles(geometry.content, &explicitContent) { explicitPending = false }
                placed(geometry, atTarget: withQueue(geometry))
                return .placeEnd
            }
            if opening {
                placed(geometry, atTarget: withQueue(geometry))
                return .placeEnd
            }
            updateLatch(geometry)
            if restylePending, Self.settles(geometry.content, &restyleContent) { restylePending = false }
            guard scroll.mode == .following, !moving, geometry.followMoves else { return .keep }
            let resized = geometry.bounds != placedBounds
                || CGPoint(x: geometry.insetTop, y: geometry.insetBottom) != placedInsets || restylePending
            guard replyGrew || arrivedPending || resized else { return .keep }
            replyGrew = false
            arrivedPending = false
            if (resized && placedAtTarget) || TranscriptScroll.followsGrowth(targetBelow: targetBelow(geometry)) {
                placed(geometry, atTarget: true)
                return target(geometry)
            }
            placed(geometry, atTarget: placedAtTarget)
            return .keep

        case .readerBegan(let geometry):
            opening = false
            moving = true
            gestureContent = geometry.content
            gestureBounds = geometry.bounds
            return .keep

        case .readerMoved(let from, let to, let beyondContent, let geometry):
            if scroll.mode == .following,
               let read = TranscriptScroll.readerMove(from: from, to: to, targetBelow: targetBelow(geometry), beyondContent: beyondContent) {
                scroll.apply(read)
            }
            return .keep

        case .readerStopped(let geometry):
            guard moving else { return .keep }
            moving = false
            let wasFollowing = scroll.mode == .following
            let atTail = TranscriptScroll.atTail(below: targetBelow(geometry))
            scroll.apply(.readerLetGo(atTail: atTail))
            placed(geometry, atTarget: atTail)
            guard scroll.mode == .following else { return .keep }
            offersNew = false
            let laidOut = geometry.content != gestureContent || geometry.bounds != gestureBounds
            guard TranscriptScroll.showsAfterLetGo(wasFollowing: wasFollowing, laidOutDuringGesture: laidOut),
                  geometry.followMoves
            else { return .keep }
            placed(geometry, atTarget: true)
            return target(geometry)

        case .scrolledToTop(let geometry):
            opening = false
            if let settled = TranscriptScroll.topReached(targetBelow: targetBelow(geometry)) {
                scroll.apply(settled)
            }
            return .keep

        case .explicitEnd:
            scroll.apply(.shownEnd)
            opening = false
            offersNew = false
            explicitPending = true
            explicitContent = -1
            return .sizeTailThenPlaceEnd

        case .jumped:
            opening = false
            scroll.apply(.readerSettled(atTail: false))
            offersNew = false
            return .keep
        }
    }

    private mutating func pairReplyGrowth() -> Command {
        guard replyTextGrew, replyHeightGrew else { return .keep }
        replyTextGrew = false
        replyHeightGrew = false
        replyGrew = true
        return .keep
    }
}
