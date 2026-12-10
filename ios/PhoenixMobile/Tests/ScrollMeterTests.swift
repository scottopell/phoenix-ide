import XCTest

@testable import PhoenixMobile

/// The preview's scroll meter counts a hitch where the display waited more than one and a
/// half of its own frame, whatever its rate.
@MainActor
final class ScrollMeterTests: XCTestCase {
    private func frames(_ gaps: [Double], every frame: Double) -> (timestamps: [Double], durations: [Double]) {
        var timestamps = [0.0]
        for gap in gaps { timestamps.append(timestamps.last! + gap) }
        return (timestamps, Array(repeating: frame, count: timestamps.count))
    }

    func testAt60HzOneLongGapIsOneHitch() {
        let frame = 1.0 / 60
        let drawn = frames(Array(repeating: frame, count: 9) + [0.050], every: frame)
        let summary = ScrollMeter.summary(began: drawn.timestamps[0] - 0.5 * frame, timestamps: drawn.timestamps, durations: drawn.durations)
        XCTAssertEqual(summary.frames, 11)
        XCTAssertEqual(summary.hitches, 1)
        XCTAssertEqual(summary.hitchTime, (0.050 - frame) * 1000, accuracy: 0.01)
        XCTAssertEqual(summary.worstGap, 50, accuracy: 0.01)
    }

    func testAt120HzTwoFramesIsAHitchAndOneAndAQuarterIsNot() {
        let frame = 1.0 / 120
        let drawn = frames([frame, 2 * frame, 1.25 * frame, frame], every: frame)
        let summary = ScrollMeter.summary(began: drawn.timestamps[0] - 0.5 * frame, timestamps: drawn.timestamps, durations: drawn.durations)
        XCTAssertEqual(summary.hitches, 1)
        XCTAssertEqual(summary.hitchTime, frame * 1000, accuracy: 0.01)
    }

    /// The first frame is measured from when the scroll began: a first row that holds the
    /// main thread as the gesture starts is a hitch; a first frame on time is not.
    func testALateFirstFrameIsAHitchAndAnOnTimeOneIsNot() {
        let frame = 1.0 / 120
        let late = ScrollMeter.summary(began: 0, timestamps: [0.060, 0.060 + frame], durations: [frame, frame])
        XCTAssertEqual(late.hitches, 1)
        XCTAssertEqual(late.hitchTime, (0.060 - frame) * 1000, accuracy: 0.01)
        XCTAssertEqual(late.worstGap, 60, accuracy: 0.01)
        let onTime = ScrollMeter.summary(began: 0, timestamps: [0.8 * frame, 1.8 * frame], durations: [frame, frame])
        XCTAssertEqual(onTime.hitches, 0)
    }

    func testNoFramesNoHitches() {
        let summary = ScrollMeter.summary(began: 0, timestamps: [], durations: [])
        XCTAssertEqual(summary.frames, 0)
        XCTAssertEqual(summary.hitches, 0)
    }

    /// The results are for the last conversation scrolled on each container.
    func testAnotherConversationStartsOver() {
        let meter = ScrollMeter()
        meter.reset()
        meter.conversation = "a"
        meter.began(.collection)
        meter.ended(.collection)
        XCTAssertEqual(meter.results[.collection]?.conversation, "a")
        meter.conversation = "b"
        meter.began(.collection)
        meter.ended(.collection)
        XCTAssertEqual(meter.results[.collection]?.conversation, "b")
        XCTAssertNil(meter.results[.stack])
        meter.reset()
        XCTAssertTrue(meter.results.isEmpty)
    }

    /// Until Reset starts it, the meter runs no display link and measures nothing.
    func testNothingIsMeasuredUntilReset() {
        let meter = ScrollMeter()
        meter.began(.stack)
        meter.ended(.stack)
        XCTAssertFalse(meter.armed)
        XCTAssertTrue(meter.results.isEmpty)
        meter.reset()
        meter.began(.stack)
        meter.ended(.stack)
        XCTAssertNotNil(meter.results[.stack])
    }

    /// A transcript that goes away mid-scroll ends its measurement: the other container,
    /// scrolled next, is measured.
    func testATranscriptThatGoesAwayEndsItsMeasurement() {
        let meter = ScrollMeter()
        meter.reset()
        meter.conversation = "a"
        meter.began(.stack)
        meter.transcriptGone()
        XCTAssertNotNil(meter.results[.stack])
        meter.began(.collection)
        meter.ended(.collection)
        XCTAssertNotNil(meter.results[.collection], "measured after the stack went away")
        meter.began(.stack)
        meter.reset()
        meter.began(.collection)
        meter.ended(.collection)
        XCTAssertNotNil(meter.results[.collection], "measured after a reset mid-scroll")
        meter.reset()
    }
}
