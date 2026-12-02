import SwiftUI
import UIKit

/// Whether the transcript keeps its tail in view (REQ-IOS-027). Following is changed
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
        /// The reader moved the transcript. `atTail`: its tail is in view now.
        case readerMoved(towardEarlier: Bool, atTail: Bool)
        /// The transcript was taken to its end: a message was sent from here, or a
        /// reply or message arrived.
        case shownEnd
        /// What is queued grew, and now takes more than half the view.
        case queueGrewPastHalf
        /// The reply finished, or a new one started.
        case replyChanged
    }

    private(set) var mode = Mode.following
    /// Set for the rest of a reply once its queue grew too tall to be kept in view.
    private(set) var followsReplyEnd = false

    mutating func apply(_ event: Event) {
        switch event {
        case .readerMoved(towardEarlier: true, _):
            mode = .reading
        case .readerMoved(towardEarlier: false, atTail: true), .shownEnd:
            mode = .following
        case .readerMoved(towardEarlier: false, atTail: false):
            break
        case .queueGrewPastHalf:
            followsReplyEnd = true
        case .replyChanged:
            followsReplyEnd = false
        }
    }

    /// Where the view is kept as what is drawn grows or the view changes; nothing
    /// while the reader reads.
    func target(queueFits: Bool) -> Target? {
        guard mode == .following else { return nil }
        return !followsReplyEnd && queueFits ? .end : .replyEnd
    }

    /// The end of the transcript is kept in view with the reply while what is queued
    /// takes at most half the view. Before the view is measured, the end.
    static func queueFits(queue: CGFloat, viewport: CGFloat) -> Bool {
        viewport <= 0 || queue <= viewport / 2
    }

    /// How close to the tail counts as at it.
    static let tailDistance: CGFloat = 100
}

/// Watches the transcript's scroll view and tells what the reader moved from what
/// moved by itself. Read only: the transcript scrolls, and says when it does.
@MainActor
final class TranscriptScrollBridge {
    private weak var scrollView: UIScrollView?
    private var observations: [NSKeyValueObservation] = []
    private var lastContentSize = CGSize.zero
    private var lastViewSize = CGSize.zero
    private var ownMoves = 0

    /// The reader moved the transcript; whether toward earlier content.
    var readerMoved: (_ towardEarlier: Bool) -> Void = { _ in }
    /// The view's width changed: rows were laid out again.
    var widthChanged: () -> Void = {}

    var view: UIScrollView? { scrollView }

    func attach(_ view: UIScrollView) {
        guard view !== scrollView else { return }
        scrollView = view
        lastContentSize = view.contentSize
        lastViewSize = view.bounds.size
        observations = [
            view.observe(\.contentOffset, options: [.old, .new]) { [weak self] view, change in
                guard let old = change.oldValue?.y, let new = change.newValue?.y, old != new else { return }
                MainActor.assumeIsolated { self?.offsetChanged(view, from: old, to: new) }
            },
        ]
    }

    /// A change of the offset is the reader's unless this transcript made it, or the
    /// content or the view changed size with it: a lazy stack corrects the offset as it
    /// measures rows, and the keyboard and rotation resize the view. A drag always is.
    private func offsetChanged(_ view: UIScrollView, from old: CGFloat, to new: CGFloat) {
        let resized = view.contentSize != lastContentSize || view.bounds.size != lastViewSize
        let widthChanged = view.bounds.width != lastViewSize.width
        lastContentSize = view.contentSize
        lastViewSize = view.bounds.size
        if widthChanged { self.widthChanged() }
        let dragged = view.isTracking || view.isDragging || view.isDecelerating
        guard dragged || (ownMoves == 0 && !resized) else { return }
        readerMoved(new < old)
    }

    /// Runs `move` as this transcript's own: offset changes until the layouts after it
    /// are done are not the reader's.
    func own(_ move: () -> Void) {
        ownMoves += 1
        move()
        DispatchQueue.main.async {
            DispatchQueue.main.async { self.ownMoves -= 1 }
        }
    }

    /// How far the transcript's end is below the view's bottom edge.
    var endBelow: CGFloat {
        guard let view = scrollView else { return 0 }
        return view.contentSize.height + view.adjustedContentInset.bottom
            - view.contentOffset.y - view.bounds.height
    }
}

/// Puts the bridge on the scroll view it is drawn in.
struct TranscriptScrollFinder: UIViewRepresentable {
    let bridge: TranscriptScrollBridge

    final class Finder: UIView {
        var found: (UIScrollView) -> Void = { _ in }

        override func didMoveToWindow() {
            super.didMoveToWindow()
            var view = superview
            while let current = view, !(current is UIScrollView) { view = current.superview }
            if let scrollView = view as? UIScrollView { found(scrollView) }
        }
    }

    func makeUIView(context: Context) -> Finder {
        let finder = Finder()
        finder.isUserInteractionEnabled = false
        finder.found = { [bridge] in bridge.attach($0) }
        return finder
    }

    func updateUIView(_ view: Finder, context: Context) {}
}
