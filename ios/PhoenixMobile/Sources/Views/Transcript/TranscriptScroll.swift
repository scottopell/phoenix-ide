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
