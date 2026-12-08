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

    /// The transcript's own move is taken back once it is laid out, also while a task on
    /// the main actor runs the run loop, as hosted tests do; a move after that is the
    /// reader's.
    @MainActor
    func testAnOwnMoveIsTakenBackAndTheReaderIsSeenAfterIt() async throws {
        let scene = try XCTUnwrap(UIApplication.shared.connectedScenes.compactMap { $0 as? UIWindowScene }.first)
        let window = UIWindow(windowScene: scene)
        window.frame = CGRect(x: 0, y: 0, width: 390, height: 600)
        let view = UIScrollView(frame: window.bounds)
        view.contentSize = CGSize(width: 390, height: 3_000)
        window.addSubview(view)
        window.isHidden = false
        defer { window.isHidden = true }
        let bridge = TranscriptScrollBridge()
        var events: [TranscriptScroll.Event] = []
        bridge.reader = { events.append($0) }
        bridge.targetBelow = { 500 }
        bridge.attach(view)
        bridge.own { view.contentOffset.y = 400 }
        XCTAssertEqual(bridge.ownMovesForTesting, 1)
        RunLoop.main.run(until: Date().addingTimeInterval(0.3))
        XCTAssertEqual(bridge.ownMovesForTesting, 0)
        XCTAssertEqual(events, [])
        view.contentOffset.y = 300
        RunLoop.main.run(until: Date().addingTimeInterval(0.2))
        XCTAssertEqual(events, [.readerSettled(atTail: false)])
    }

    /// SwiftUI can move the offset of a layout before it reports the content's new size,
    /// as when a queued message leaves; and a size can change with no move of the offset.
    @MainActor
    func testAMoveThatASizeChangeComesWithIsNotTheReaders() async throws {
        let scene = try XCTUnwrap(UIApplication.shared.connectedScenes.compactMap { $0 as? UIWindowScene }.first)
        let window = UIWindow(windowScene: scene)
        window.frame = CGRect(x: 0, y: 0, width: 390, height: 600)
        let view = UIScrollView(frame: window.bounds)
        view.contentSize = CGSize(width: 390, height: 3_000)
        window.addSubview(view)
        window.isHidden = false
        defer { window.isHidden = true }
        let bridge = TranscriptScrollBridge()
        var events: [TranscriptScroll.Event] = []
        bridge.reader = { events.append($0) }
        bridge.targetBelow = { 500 }
        bridge.attach(view)
        view.contentOffset.y = 400
        view.contentSize.height = 2_500
        RunLoop.main.run(until: Date().addingTimeInterval(0.2))
        XCTAssertEqual(events, [], "the layout's")
        view.contentSize.height = 2_400
        RunLoop.main.run(until: Date().addingTimeInterval(0.2))
        view.contentOffset.y = 300
        RunLoop.main.run(until: Date().addingTimeInterval(0.2))
        XCTAssertEqual(events, [.readerSettled(atTail: false)], "the reader's, after a size changed alone")
        // Down toward an end below the edge, as a scroll of the transcript's that lands late.
        view.contentOffset.y = 350
        RunLoop.main.run(until: Date().addingTimeInterval(0.2))
        XCTAssertEqual(events, [.readerSettled(atTail: false)], "not a leaving")
    }

    func testTheQueueFitsInHalfTheView() {
        XCTAssertTrue(TranscriptScroll.queueFits(queue: 0, viewport: 500))
        XCTAssertTrue(TranscriptScroll.queueFits(queue: 250, viewport: 500))
        XCTAssertFalse(TranscriptScroll.queueFits(queue: 250.5, viewport: 500))
        XCTAssertTrue(TranscriptScroll.queueFits(queue: 80, viewport: 0), "not measured yet")
    }
}
