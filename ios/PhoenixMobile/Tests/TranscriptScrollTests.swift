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
        let cases: [(start: [E], event: E, mode: TranscriptScroll.Mode)] = [
            ([], .readerMoved(towardEarlier: true, atTail: true), .reading),
            ([], .readerMoved(towardEarlier: true, atTail: false), .reading),
            ([], .readerMoved(towardEarlier: false, atTail: false), .following),
            ([], .readerMoved(towardEarlier: false, atTail: true), .following),
            ([], .shownEnd, .following),
            ([.readerMoved(towardEarlier: true, atTail: false)], .readerMoved(towardEarlier: false, atTail: false), .reading),
            ([.readerMoved(towardEarlier: true, atTail: false)], .readerMoved(towardEarlier: false, atTail: true), .following),
            ([.readerMoved(towardEarlier: true, atTail: false)], .readerMoved(towardEarlier: true, atTail: true), .reading),
            ([.readerMoved(towardEarlier: true, atTail: false)], .shownEnd, .following),
        ]
        for (start, event, mode) in cases {
            XCTAssertEqual(after(start + [event]).mode, mode, "\(start) then \(event)")
        }
    }

    func testWhatIsFollowed() {
        XCTAssertEqual(after([]).target(withQueue: true), .end)
        XCTAssertEqual(after([]).target(withQueue: false), .replyEnd)
        XCTAssertNil(after([.readerMoved(towardEarlier: true, atTail: true)]).target(withQueue: true))
        XCTAssertNil(after([.readerMoved(towardEarlier: true, atTail: true)]).target(withQueue: false))
        XCTAssertEqual(after([.readerMoved(towardEarlier: true, atTail: false), .shownEnd]).target(withQueue: true), .end)
    }

    func testTheQueueFitsInHalfTheView() {
        XCTAssertTrue(TranscriptScroll.queueFits(queue: 0, viewport: 500))
        XCTAssertTrue(TranscriptScroll.queueFits(queue: 250, viewport: 500))
        XCTAssertFalse(TranscriptScroll.queueFits(queue: 250.5, viewport: 500))
        XCTAssertTrue(TranscriptScroll.queueFits(queue: 80, viewport: 0), "not measured yet")
    }
}
