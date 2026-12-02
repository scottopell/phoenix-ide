import XCTest

@testable import PhoenixMobile

/// REQ-IOS-027: following is changed by what the reader does.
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
            ([], .queueGrewPastHalf, .following),
            ([], .replyChanged, .following),
            ([.readerMoved(towardEarlier: true, atTail: false)], .readerMoved(towardEarlier: false, atTail: false), .reading),
            ([.readerMoved(towardEarlier: true, atTail: false)], .readerMoved(towardEarlier: false, atTail: true), .following),
            ([.readerMoved(towardEarlier: true, atTail: false)], .readerMoved(towardEarlier: true, atTail: true), .reading),
            ([.readerMoved(towardEarlier: true, atTail: false)], .shownEnd, .following),
            ([.readerMoved(towardEarlier: true, atTail: false)], .queueGrewPastHalf, .reading),
            ([.readerMoved(towardEarlier: true, atTail: false)], .replyChanged, .reading),
        ]
        for (start, event, mode) in cases {
            XCTAssertEqual(after(start + [event]).mode, mode, "\(start) then \(event)")
        }
    }

    func testWhatIsFollowed() {
        XCTAssertEqual(after([]).target(queueFits: true), .end)
        XCTAssertEqual(after([]).target(queueFits: false), .replyEnd)
        XCTAssertNil(after([.readerMoved(towardEarlier: true, atTail: true)]).target(queueFits: true))
        // A queue that grew past half keeps the reply's end for the rest of that reply.
        let latched = after([.queueGrewPastHalf])
        XCTAssertEqual(latched.target(queueFits: true), .replyEnd)
        XCTAssertEqual(after([.queueGrewPastHalf, .readerMoved(towardEarlier: true, atTail: false), .shownEnd])
            .target(queueFits: true), .replyEnd, "also after the reader moved")
        XCTAssertEqual(after([.queueGrewPastHalf, .replyChanged]).target(queueFits: true), .end)
    }

    func testTheQueueFitsInHalfTheView() {
        XCTAssertTrue(TranscriptScroll.queueFits(queue: 0, viewport: 500))
        XCTAssertTrue(TranscriptScroll.queueFits(queue: 250, viewport: 500))
        XCTAssertFalse(TranscriptScroll.queueFits(queue: 250.5, viewport: 500))
        XCTAssertTrue(TranscriptScroll.queueFits(queue: 80, viewport: 0), "not measured yet")
    }
}
