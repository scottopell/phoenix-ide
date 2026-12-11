import SwiftUI
import UIKit
import os

/// Whether the transcript keeps its tail in view (REQ-IOS-028). Following is changed
/// by what the reader does, never worked out from where the view is when content
/// arrives: content that grows moves the tail away, and a position test at that
/// moment would take a follower for a reader.
struct TranscriptScroll: Equatable {
    enum Mode: Equatable {
        case following
        case reading
    }

    /// What is kept in view while following.
    enum Target: Equatable {
        /// The transcript's end, with what is queued below the reply.
        case end
        /// The reply's end, when what is queued is too tall to be kept in view with it.
        case replyEnd
    }

    enum Event: Equatable {
        /// The reader moved the transcript without a gesture: to its top, by a tap on
        /// the status bar, or to a passage they asked for. `atTail`: the end of what is
        /// followed is near the bottom edge.
        case readerSettled(atTail: Bool)
        /// The reader let go of the transcript and it stopped. A gesture that never
        /// left the tail keeps following, however far the content grew meanwhile.
        case readerLetGo(atTail: Bool)
        /// During a gesture, the reader moved the transcript toward earlier content
        /// and the end of what is followed is no longer near the bottom edge.
        case readerLeftTail
        /// The transcript was taken to its end: a message was sent from here, or a
        /// reply or message arrived.
        case shownEnd
    }

    private(set) var mode = Mode.following

    mutating func apply(_ event: Event) {
        switch event {
        case .readerSettled(atTail: true), .readerLetGo(atTail: true), .shownEnd:
            mode = .following
        case .readerSettled(atTail: false), .readerLeftTail:
            mode = .reading
        case .readerLetGo(atTail: false):
            break
        }
    }

    /// Where the view is kept as what is drawn grows or the view changes; nothing
    /// while the reader reads. `withQueue`: what is queued is kept in view with the reply.
    func target(withQueue: Bool) -> Target? {
        guard mode == .following else { return nil }
        return withQueue ? .end : .replyEnd
    }

    /// The end of the transcript is kept in view with the reply while what is queued
    /// takes at most half the view. Before the view is measured, the end.
    static func queueFits(queue: CGFloat, viewport: CGFloat) -> Bool {
        viewport <= 0 || queue <= viewport / 2
    }

    /// Whether what is below the reply, grown from `old` to `new`, makes the reply's end
    /// what is followed for the rest of the reply: only when it grew past half the view. A
    /// view that became smaller sets nothing, since it may become larger again.
    static func latchesReplyEnd(belowGrewFrom old: CGFloat, to new: CGFloat, viewport: CGFloat, streaming: Bool) -> Bool {
        streaming && new > old && !queueFits(queue: new, viewport: viewport)
    }

    /// Whether growth moves the view to what is followed: once its end has left the view
    /// downwards. A reply grows into the space below it first.
    static func followsGrowth(targetBelow: CGFloat) -> Bool {
        targetBelow > 0
    }

    /// Whether letting go at the tail shows what is followed: only for a reader who was
    /// still following as they let go, and only if something was laid out during it.
    /// Otherwise the place where the finger let go is kept.
    static func showsAfterLetGo(wasFollowing: Bool, laidOutDuringGesture: Bool) -> Bool {
        wasFollowing && laidOutDuringGesture
    }

    /// What a move during the reader's gesture says: it reads when it leaves the tail. A
    /// move past either end (a bounce) or one the layout made is not the reader's.
    static func readerMove(
        from old: CGFloat, to new: CGFloat, targetBelow: CGFloat, beyondContent: Bool, laidOut: Bool = false
    ) -> Event? {
        guard !beyondContent, !laidOut, leavesTail(from: old, to: new, targetBelow: targetBelow) else { return nil }
        return .readerLeftTail
    }

    /// What reaching the top without a gesture (a tap on the status bar) says: the reader
    /// reads, unless the end of what is followed is still at the tail.
    static func topReached(targetBelow: CGFloat) -> Event? {
        atTail(below: targetBelow) ? nil : .readerSettled(atTail: false)
    }

    /// Whether something arrived: a message, or a reply that started or ended. A follower
    /// is shown it, a reader is offered it.
    static func arrived(messagesBefore: Int, after: Int, replyBefore: Bool, replyAfter: Bool) -> Bool {
        after > messagesBefore || replyBefore != replyAfter
    }

    /// Whether an end this far below the view's bottom edge (negative: above it) is
    /// at the tail.
    static func atTail(below: CGFloat) -> Bool {
        abs(below) <= tailDistance
    }

    /// Whether a move during a gesture leaves the tail: any move while the end of what
    /// is followed is more than the tail's distance from the bottom edge, on either
    /// side, except one down toward an end below the edge, which goes toward the tail.
    /// That covers a move away from the end, and one that starts away from it, as
    /// inside a tall queue below the reply. A still finger moves nothing.
    static func leavesTail(from old: CGFloat, to new: CGFloat, targetBelow: CGFloat) -> Bool {
        new != old && !atTail(below: targetBelow) && !(targetBelow > 0 && new > old)
    }

    /// How close to the bottom edge the end of what is followed counts as at the tail.
    static let tailDistance: CGFloat = 100
}

/// Watches the transcript's scroll view and tells what the reader did. Only a gesture
/// on the scroll view is the reader's, and a move to its top: every other change of the
/// offset is this transcript's or its layout's. Read only: the transcript scrolls itself.
@MainActor
final class TranscriptScrollBridge: NSObject {
    private static let log = Logger(subsystem: "PhoenixMobile", category: "transcript")

    private weak var scrollView: UIScrollView?
    private var observations: [NSKeyValueObservation] = []
    private var lastContentSize = CGSize.zero
    private var lastViewSize = CGSize.zero
    private var lastInsets = UIEdgeInsets.zero
    private var lastWidth: CGFloat = 0
    /// A gesture of the reader's has moved the transcript, and it has not stopped yet.
    private var readerMoving = false
    /// `layoutChanges` as of the commit before the reader's gesture first moved the transcript.
    private var layoutChangesBeforeGesture = 0
    /// The content or the view changed size while the reader's last gesture moved the
    /// transcript: what grew meanwhile was not followed.
    private(set) var laidOutDuringGesture = false
    /// Changes of the content's or the view's size, all of them and as of the last commit:
    /// SwiftUI can report the offset of a layout before its size.
    private var layoutChanges = 0
    private var layoutChangesAtCommit = 0
    private var idle: CFRunLoopObserver?
    /// The transcript has shown its first messages at its end. Before then the view is
    /// still settling, empty or estimated, and no move without a gesture is the reader's.
    private(set) var endShown = false

    #if DEBUG
    /// Moves made while set are taken as made by the reader's finger.
    static var readerGestureForTesting = false
    #endif

    /// What the reader did.
    var reader: (TranscriptScroll.Event) -> Void = { _ in }
    /// A reader's scroll began (true) or stopped (false).
    var scrolling: (Bool) -> Void = { _ in }
    /// How far the end of what is followed is below the view's bottom edge.
    var targetBelow: () -> CGFloat = { 0 }
    /// The view's width changed: rows were laid out again.
    var widthChanged: () -> Void = {}

    var view: UIScrollView? { scrollView }

    func attach(_ view: UIScrollView) {
        guard view !== scrollView else { return }
        scrollView = view
        readerMoving = false
        lastContentSize = view.contentSize
        lastViewSize = view.bounds.size
        lastInsets = view.adjustedContentInset
        lastWidth = view.bounds.width
        observations = [
            view.observe(\.contentOffset, options: [.old, .new]) { [weak self] view, change in
                guard let old = change.oldValue?.y, let new = change.newValue?.y, old != new else { return }
                MainActor.assumeIsolated { self?.offsetChanged(view, from: old, to: new) }
            },
            view.observe(\.contentSize, options: [.old, .new]) { [weak self] view, change in
                guard change.oldValue != change.newValue else { return }
                MainActor.assumeIsolated {
                    self?.layoutChanges += 1
                    self?.lastContentSize = view.contentSize
                }
            },
            view.observe(\.bounds, options: [.old, .new]) { [weak self] view, change in
                guard change.oldValue?.size != change.newValue?.size else { return }
                MainActor.assumeIsolated {
                    self?.layoutChanges += 1
                    self?.lastViewSize = view.bounds.size
                }
            },
        ]
        if idle == nil {
            // Each time the main run loop has done its work, after Core Animation's commit.
            let observer = CFRunLoopObserverCreateWithHandler(
                nil, CFRunLoopActivity.beforeWaiting.rawValue, true, Self.afterCommit
            ) { [weak self] observer, _ in
                MainActor.assumeIsolated {
                    guard let self else { return CFRunLoopObserverInvalidate(observer) }
                    self.layoutChangesAtCommit = self.layoutChanges
                    self.letGoIfStopped()
                }
            }
            CFRunLoopAddObserver(CFRunLoopGetMain(), observer, .commonModes)
            idle = observer
        }
    }

    /// The transcript's first messages have been shown at its end.
    func showedEnd() { endShown = true }

    /// No scroll view to watch: the transcript follows and never sees a reader.
    func notFound() {
        Self.log.error("No scroll view around the transcript: reader moves are not seen")
    }

    /// Rows are laid out again at another width: rotation, or a window that changed size.
    func laidOut() {
        guard let view = scrollView, view.bounds.width != lastWidth else { return }
        lastWidth = view.bounds.width
        if lastWidth > 0 { widthChanged() }
    }

    /// The reader's finger is on the transcript, on it or on its scroll indicator, or it
    /// still coasts after a flick.
    private func gesture(_ view: UIScrollView) -> Bool {
        #if DEBUG
        if Self.readerGestureForTesting { return true }
        #endif
        return view.isTracking || view.isDragging || view.isDecelerating
    }

    /// During a gesture, a move that leaves the tail is the reader's, unless the content,
    /// the view or its insets changed with it: a finger held still while the reply grows
    /// moves nothing itself. Without one, only a move to the top is: a tap on the status
    /// bar. It is the layout's when the content, the view or its insets changed with it,
    /// as when an empty transcript is pinned to its bottom edge while its first messages
    /// load, and before the transcript has shown its end at all.
    private func offsetChanged(_ view: UIScrollView, from old: CGFloat, to new: CGFloat) {
        // The keyboard changes the insets, and the offset with them.
        let resized = layoutChanges != layoutChangesAtCommit
            || view.contentSize != lastContentSize || view.bounds.size != lastViewSize
            || view.adjustedContentInset != lastInsets
        lastContentSize = view.contentSize
        lastViewSize = view.bounds.size
        lastInsets = view.adjustedContentInset
        laidOut()
        if gesture(view) {
            if !readerMoving {
                layoutChangesBeforeGesture = layoutChangesAtCommit
                scrolling(true)
            }
            readerMoving = true
            if let event = TranscriptScroll.readerMove(
                from: old, to: new, targetBelow: targetBelow(), beyondContent: beyondContent(view), laidOut: resized) {
                reader(event)
            }
        } else if endShown, !resized, new < old, abs(new + view.adjustedContentInset.top) < 0.5,
                  let event = TranscriptScroll.topReached(targetBelow: targetBelow())
        {
            reader(event)
        }
    }

    /// Where the reader's gesture stopped decides: the finger is off the transcript and
    /// it no longer coasts.
    private func letGoIfStopped() {
        guard readerMoving else { return }
        guard let view = scrollView else {
            readerMoving = false
            scrolling(false)
            return
        }
        guard !gesture(view) else { return }
        readerMoving = false
        scrolling(false)
        laidOutDuringGesture = layoutChanges != layoutChangesBeforeGesture
        reader(.readerLetGo(atTail: TranscriptScroll.atTail(below: targetBelow())))
    }

    /// Pulled past either end: the bounce back is not the reader's.
    private func beyondContent(_ view: UIScrollView) -> Bool {
        let top = -view.adjustedContentInset.top
        let bottom = view.contentSize.height + view.adjustedContentInset.bottom - view.bounds.height
        return view.contentOffset.y < top - 0.5 || view.contentOffset.y > max(top, bottom) + 0.5
    }

    /// Core Animation's own observer has 2,000,000.
    private static let afterCommit = 3_000_000

    /// The reader's finger is on the transcript.
    var isTracking: Bool { scrollView?.isTracking ?? false }

    /// The reader's finger is on the transcript, or it still coasts after a flick.
    var isMovedByReader: Bool {
        guard let view = scrollView else { return false }
        return view.isTracking || view.isDragging || view.isDecelerating
    }

    /// How far the transcript's end is below the view's bottom edge.
    var endBelow: CGFloat {
        guard let view = scrollView else { return 0 }
        return view.contentSize.height + view.adjustedContentInset.bottom
            - view.contentOffset.y - view.bounds.height
    }

    /// The content's coordinate of a point drawn `below` the view's bottom edge now.
    func contentY(below: CGFloat) -> CGFloat {
        guard let view = scrollView else { return 0 }
        return view.contentOffset.y + view.bounds.height + below
    }

    /// How far a point of the content is below the view's bottom edge.
    func below(contentY: CGFloat) -> CGFloat {
        guard let view = scrollView else { return 0 }
        return contentY - view.contentOffset.y - view.bounds.height
    }
}

/// Puts the bridge on the scroll view it is drawn in.
struct TranscriptScrollFinder: UIViewRepresentable {
    let bridge: TranscriptScrollBridge

    final class Finder: UIView {
        var found: (UIScrollView?) -> Void = { _ in }
        var laidOut: () -> Void = {}

        override func didMoveToWindow() {
            super.didMoveToWindow()
            guard window != nil else { return }
            var view = superview
            while let current = view, !(current is UIScrollView) { view = current.superview }
            found(view as? UIScrollView)
        }

        override func layoutSubviews() {
            super.layoutSubviews()
            laidOut()
        }
    }

    func makeUIView(context: Context) -> Finder {
        let finder = Finder()
        finder.isUserInteractionEnabled = false
        finder.found = { [weak bridge] in
            if let view = $0 { bridge?.attach(view) } else { bridge?.notFound() }
        }
        finder.laidOut = { [weak bridge] in bridge?.laidOut() }
        return finder
    }

    func updateUIView(_ view: Finder, context: Context) {}
}
