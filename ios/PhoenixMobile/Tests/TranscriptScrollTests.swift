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

    func testTheQueueFitsInHalfTheView() {
        XCTAssertTrue(TranscriptScroll.queueFits(queue: 0, viewport: 500))
        XCTAssertTrue(TranscriptScroll.queueFits(queue: 250, viewport: 500))
        XCTAssertFalse(TranscriptScroll.queueFits(queue: 250.5, viewport: 500))
        XCTAssertTrue(TranscriptScroll.queueFits(queue: 80, viewport: 0), "not measured yet")
    }
}
