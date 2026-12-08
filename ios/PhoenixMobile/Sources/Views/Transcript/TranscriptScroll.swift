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
        /// The reader moved the transcript without a gesture. `atTail`: the end of
        /// what is followed is near the bottom edge.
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

/// Watches the transcript's scroll view and tells what the reader did from what
/// moved by itself. Read only: the transcript scrolls, and says when it does.
@MainActor
final class TranscriptScrollBridge: NSObject {
    private static let log = Logger(subsystem: "PhoenixMobile", category: "transcript")

    private weak var scrollView: UIScrollView?
    private var observations: [NSKeyValueObservation] = []
    private var lastContentSize = CGSize.zero
    private var lastViewSize = CGSize.zero
    private var lastInsets = UIEdgeInsets.zero
    private var lastWidth: CGFloat = 0
    private var ownMoves = 0
    private var settling = false
    /// Changes of the content's or the view's size, all of them and as of the last commit:
    /// SwiftUI can report the offset of a layout before its size.
    private var layoutChanges = 0
    private var layoutChangesAtCommit = 0
    private var commits: CFRunLoopObserver?

    /// What the reader did.
    var reader: (TranscriptScroll.Event) -> Void = { _ in }
    /// How far the end of what is followed is below the view's bottom edge.
    var targetBelow: () -> CGFloat = { 0 }
    /// The view's width changed: rows were laid out again.
    var widthChanged: () -> Void = {}

    var view: UIScrollView? { scrollView }

    func attach(_ view: UIScrollView) {
        guard view !== scrollView else { return }
        scrollView?.panGestureRecognizer.removeTarget(self, action: #selector(panned(_:)))
        scrollView = view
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
        if commits == nil {
            let observer = CFRunLoopObserverCreateWithHandler(
                nil, CFRunLoopActivity.beforeWaiting.rawValue, true, Self.afterCommit
            ) { [weak self] observer, _ in
                MainActor.assumeIsolated {
                    guard let self else { return CFRunLoopObserverInvalidate(observer) }
                    self.layoutChangesAtCommit = self.layoutChanges
                }
            }
            CFRunLoopAddObserver(CFRunLoopGetMain(), observer, .commonModes)
            commits = observer
        }
        view.panGestureRecognizer.addTarget(self, action: #selector(panned(_:)))
    }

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

    /// A change of the offset is the reader's unless this transcript made it, or the
    /// content, the view or its insets changed with it: a lazy stack corrects the offset as it
    /// measures rows, and the keyboard and rotation resize the view. During a gesture
    /// only leaving the tail counts; where the reader lets go decides the rest.
    private func offsetChanged(_ view: UIScrollView, from old: CGFloat, to new: CGFloat) {
        // The keyboard changes the insets, and the offset with them.
        let resized = layoutChanges != layoutChangesAtCommit
            || view.contentSize != lastContentSize || view.bounds.size != lastViewSize
            || view.adjustedContentInset != lastInsets
        lastContentSize = view.contentSize
        lastViewSize = view.bounds.size
        lastInsets = view.adjustedContentInset
        laidOut()
        guard !beyondContent(view) else { return }
        if view.isTracking || view.isDragging || view.isDecelerating {
            // A finger held still while the reply grows moves nothing itself: the offset
            // the content's growth corrects is not the reader's.
            if !resized, TranscriptScroll.leavesTail(from: old, to: new, targetBelow: targetBelow()) {
                reader(.readerLeftTail)
            }
        } else if ownMoves == 0, !resized, !settling {
            // Decided once the layout is committed: a move that a change of the content or
            // the view comes with is the layout's. One toward an end below the edge does not
            // leave the tail, as during a gesture: a scroll of this transcript's can land
            // after the commits its own move is counted for.
            let changes = layoutChanges
            let leaves = TranscriptScroll.leavesTail(from: old, to: new, targetBelow: targetBelow())
            Self.afterCommits(1) { [weak self] in
                guard let self, let view = self.scrollView, self.ownMoves == 0, !self.settling,
                      self.layoutChanges == changes,
                      !view.isTracking, !view.isDragging, !view.isDecelerating
                else { return }
                let atTail = TranscriptScroll.atTail(below: self.targetBelow())
                guard atTail || leaves else { return }
                self.reader(.readerSettled(atTail: atTail))
            }
        }
    }

    /// Pulled past either end: the bounce back is not the reader's.
    private func beyondContent(_ view: UIScrollView) -> Bool {
        let top = -view.adjustedContentInset.top
        let bottom = view.contentSize.height + view.adjustedContentInset.bottom - view.bounds.height
        return view.contentOffset.y < top - 0.5 || view.contentOffset.y > max(top, bottom) + 0.5
    }

    @objc private func panned(_ gesture: UIPanGestureRecognizer) {
        switch gesture.state {
        case .ended, .cancelled, .failed:
            settling = true
            settle()
        default:
            break
        }
    }

    /// Decides from where the view is once it has stopped after the reader let go.
    /// Looks again every 50 ms while it coasts.
    private func settle(after delay: TimeInterval = 0) {
        DispatchQueue.main.asyncAfter(deadline: .now() + delay) { [weak self] in
            guard let self else { return }
            guard let view = self.scrollView else {
                self.settling = false
                return
            }
            if view.isDecelerating, !view.isTracking { return self.settle(after: 0.05) }
            self.settling = false
            if view.isTracking { return }
            self.reader(.readerLetGo(atTail: TranscriptScroll.atTail(below: self.targetBelow())))
        }
    }

    /// Runs `move` as this transcript's own: offset changes until the layouts after it
    /// are done are not the reader's, nor, for an animated move, those until 0.3 s
    /// later, as it reaches its end.
    func own(animated: Bool = false, _ move: () -> Void) {
        ownMoves += 1
        move()
        if animated {
            let timer = Timer(timeInterval: 0.3, repeats: false) { [weak self] _ in
                MainActor.assumeIsolated { self?.ownMoves -= 1 }
            }
            RunLoop.main.add(timer, forMode: .common)
        } else {
            Self.afterCommits(2) { [weak self] in self?.ownMoves -= 1 }
        }
    }

    /// Runs `done` once Core Animation has committed `count` times from now, in an
    /// observer of the run loop: also while a task on the main actor runs the run loop
    /// itself, which does not serve the main queue.
    private static func afterCommits(_ count: Int, _ done: @escaping @MainActor () -> Void) {
        let observer = CFRunLoopObserverCreateWithHandler(
            nil, CFRunLoopActivity.beforeWaiting.rawValue, false, afterCommit
        ) { _, _ in
            MainActor.assumeIsolated {
                if count > 1 { afterCommits(count - 1, done) } else { done() }
            }
        }
        CFRunLoopAddObserver(CFRunLoopGetMain(), observer, .commonModes)
    }

    /// Core Animation's own observer has 2,000,000.
    private static let afterCommit = 3_000_000

    #if DEBUG
    var ownMovesForTesting: Int { ownMoves }
    #endif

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
