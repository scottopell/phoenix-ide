import UIKit
import XCTest

@testable import PhoenixMobile

/// REQ-IOS-028: following is changed by what the reader does.
final class TranscriptScrollTests: XCTestCase {
    private func after(_ events: [TranscriptScroll.Event]) -> TranscriptScroll {
        var scroll = TranscriptScroll()
        for event in events { scroll.apply(event) }
        return scroll
    }

    func testEachEventFromEachMode() {
        typealias E = TranscriptScroll.Event
        let reading: [E] = [.readerLeftTail]
        let cases: [(start: [E], event: E, mode: TranscriptScroll.Mode)] = [
            ([], .readerSettled(atTail: true), .following),
            ([], .readerSettled(atTail: false), .reading),
            ([], .readerLeftTail, .reading),
            ([], .readerLetGo(atTail: true), .following),
            ([], .readerLetGo(atTail: false), .following),
            ([], .shownEnd, .following),
            (reading, .readerSettled(atTail: true), .following),
            (reading, .readerLetGo(atTail: true), .following),
            (reading, .readerLetGo(atTail: false), .reading),
            (reading, .readerSettled(atTail: false), .reading),
            (reading, .readerLeftTail, .reading),
            (reading, .shownEnd, .following),
        ]
        for (start, event, mode) in cases {
            XCTAssertEqual(after(start + [event]).mode, mode, "\(start) then \(event)")
        }
    }

    func testWhatIsFollowed() {
        XCTAssertEqual(after([]).target(withQueue: true), .end)
        XCTAssertEqual(after([]).target(withQueue: false), .replyEnd)
        XCTAssertNil(after([.readerLeftTail]).target(withQueue: true))
        XCTAssertNil(after([.readerSettled(atTail: false)]).target(withQueue: false))
        XCTAssertEqual(after([.readerLeftTail, .shownEnd]).target(withQueue: true), .end)
    }

    func testTheTailIsNearTheBottomEdgeEitherSide() {
        XCTAssertTrue(TranscriptScroll.atTail(below: 0))
        XCTAssertTrue(TranscriptScroll.atTail(below: 100))
        XCTAssertTrue(TranscriptScroll.atTail(below: -100))
        XCTAssertFalse(TranscriptScroll.atTail(below: 100.5))
        XCTAssertFalse(TranscriptScroll.atTail(below: -250))
    }

    func testAMoveOutsideTheTailLeavesIt() {
        // Up, from an end below the edge.
        XCTAssertTrue(TranscriptScroll.leavesTail(from: 500, to: 480, targetBelow: 120))
        // Down, into a tall queue: the reply's end is above the edge.
        XCTAssertTrue(TranscriptScroll.leavesTail(from: 500, to: 520, targetBelow: -120))
        // Up inside a tall queue, the reply's end still far above the edge.
        XCTAssertTrue(TranscriptScroll.leavesTail(from: 500, to: 480, targetBelow: -300))
        // Within the tail, either way.
        XCTAssertFalse(TranscriptScroll.leavesTail(from: 500, to: 480, targetBelow: 80))
        XCTAssertFalse(TranscriptScroll.leavesTail(from: 500, to: 520, targetBelow: -80))
        // No move.
        XCTAssertFalse(TranscriptScroll.leavesTail(from: 500, to: 500, targetBelow: 300))
        // Down toward an end below the edge, as when the reply grew just as a finger
        // came down at the tail: toward the tail, not away from it.
        XCTAssertFalse(TranscriptScroll.leavesTail(from: 500, to: 504, targetBelow: 118))
    }

    @MainActor
    private func attached(
        endShown: Bool = true,
        _ body: (UIScrollView, TranscriptScrollBridge, () -> [TranscriptScroll.Event], (CGFloat) -> Void) throws -> Void
    ) throws {
        let scene = try XCTUnwrap(UIApplication.shared.connectedScenes.compactMap { $0 as? UIWindowScene }.first)
        let window = UIWindow(windowScene: scene)
        window.frame = CGRect(x: 0, y: 0, width: 390, height: 600)
        let view = UIScrollView(frame: window.bounds)
        view.contentInsetAdjustmentBehavior = .never
        view.contentSize = CGSize(width: 390, height: 3_000)
        window.addSubview(view)
        window.isHidden = false
        defer { window.isHidden = true }
        let bridge = TranscriptScrollBridge()
        var events: [TranscriptScroll.Event] = []
        var below: CGFloat = 500
        bridge.reader = { events.append($0) }
        bridge.targetBelow = { below }
        bridge.attach(view)
        if endShown { bridge.showedEnd() }
        view.contentOffset.y = 1_000
        try body(view, bridge, { events }, { below = $0 })
    }

    @MainActor
    private func idle() { RunLoop.main.run(until: Date().addingTimeInterval(0.1)) }

    @MainActor
    private func gesture(_ move: () -> Void) {
        TranscriptScrollBridge.readerGestureForTesting = true
        defer { TranscriptScrollBridge.readerGestureForTesting = false }
        move()
    }

    /// Whatever moves the offset without a gesture, the transcript itself, its layout, or
    /// a size that changes with it, is never the reader's.
    @MainActor
    func testAMoveWithoutAGestureIsNeverTheReaders() throws {
        try attached { view, _, events, _ in
            view.contentOffset.y = 800
            idle()
            view.contentOffset.y = 900
            view.contentSize.height = 2_800
            idle()
            view.contentOffset.y = 400
            idle()
            XCTAssertEqual(events(), [])
        }
    }

    /// A gesture that leaves the tail is the reader's at once; where it stops decides
    /// once it no longer moves, at the tail or away from it.
    @MainActor
    func testAGestureLeavesTheTailAndWhereItStopsDecides() throws {
        try attached { view, bridge, events, setBelow in
            gesture { view.contentOffset.y = 900 }
            XCTAssertEqual(events(), [.readerLeftTail])
            idle()
            XCTAssertEqual(events(), [.readerLeftTail, .readerLetGo(atTail: false)])
            XCTAssertFalse(bridge.laidOutDuringGesture, "nothing grew")
            setBelow(20)
            gesture { view.contentOffset.y = 950 }
            idle()
            XCTAssertEqual(events().last, .readerLetGo(atTail: true), "stopped at the tail")
            XCTAssertEqual(events().count, 3, "within the tail, the move left nothing")
        }
    }

    /// During a gesture, a move that a size change comes with is the layout's: a finger
    /// held still while the reply grows. Once it stops, that something grew is told.
    @MainActor
    func testDuringAGestureAMoveWithASizeChangeIsTheLayouts() throws {
        try attached { view, bridge, events, _ in
            gesture {
                view.contentSize.height = 3_200
                view.contentOffset.y = 900
            }
            XCTAssertEqual(events(), [])
            idle()
            XCTAssertEqual(events(), [.readerLetGo(atTail: false)])
            XCTAssertTrue(bridge.laidOutDuringGesture)
        }
    }

    /// A tap on the status bar takes the transcript to its top: the one move without a
    /// gesture that is the reader's, when the end is away from the edge there.
    @MainActor
    func testAMoveToTheTopIsTheReaders() throws {
        try attached { view, _, events, setBelow in
            view.contentOffset.y = 0
            XCTAssertEqual(events(), [.readerSettled(atTail: false)])
            view.contentOffset.y = 500
            setBelow(40)
            view.contentOffset.y = 0
            XCTAssertEqual(events(), [.readerSettled(atTail: false)], "a short transcript is at its tail there")
        }
    }

    /// An empty transcript is pinned to its bottom edge by its insets while its first
    /// messages load; a change of the insets that lands it at its top is the layout's.
    @MainActor
    func testATopMoveWithAnInsetChangeIsTheLayouts() throws {
        try attached { view, _, events, setBelow in
            view.contentSize.height = 17
            view.contentInset.top = 633
            view.contentOffset.y = -633
            idle()
            setBelow(135)
            view.contentInset.top = 768
            view.contentOffset.y = -768
            XCTAssertEqual(events(), [], "the insets moved it, not the reader")
        }
    }

    /// Until the transcript has shown its first messages at its end, no move without a
    /// gesture is the reader's; after, a move to the top is again.
    @MainActor
    func testBeforeTheEndIsShownNoMoveIsTheReaders() throws {
        try attached(endShown: false) { view, bridge, events, _ in
            view.contentOffset.y = 0
            XCTAssertEqual(events(), [])
            bridge.showedEnd()
            view.contentOffset.y = 500
            idle()
            view.contentOffset.y = 0
            XCTAssertEqual(events(), [.readerSettled(atTail: false)])
        }
    }

    func testTheQueueFitsInHalfTheView() {
        XCTAssertTrue(TranscriptScroll.queueFits(queue: 0, viewport: 500))
        XCTAssertTrue(TranscriptScroll.queueFits(queue: 250, viewport: 500))
        XCTAssertFalse(TranscriptScroll.queueFits(queue: 250.5, viewport: 500))
        XCTAssertTrue(TranscriptScroll.queueFits(queue: 80, viewport: 0), "not measured yet")
    }
}
