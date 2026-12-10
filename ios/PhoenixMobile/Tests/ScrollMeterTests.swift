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
        let summary = ScrollMeter.summary(timestamps: drawn.timestamps, durations: drawn.durations)
        XCTAssertEqual(summary.frames, 11)
        XCTAssertEqual(summary.hitches, 1)
        XCTAssertEqual(summary.hitchTime, (0.050 - frame) * 1000, accuracy: 0.01)
        XCTAssertEqual(summary.worstGap, 50, accuracy: 0.01)
    }

    func testAt120HzTwoFramesIsAHitchAndOneAndAQuarterIsNot() {
        let frame = 1.0 / 120
        let drawn = frames([frame, 2 * frame, 1.25 * frame, frame], every: frame)
        let summary = ScrollMeter.summary(timestamps: drawn.timestamps, durations: drawn.durations)
        XCTAssertEqual(summary.hitches, 1)
        XCTAssertEqual(summary.hitchTime, frame * 1000, accuracy: 0.01)
    }

    func testNoFramesNoHitches() {
        let summary = ScrollMeter.summary(timestamps: [], durations: [])
        XCTAssertEqual(summary.frames, 0)
        XCTAssertEqual(summary.hitches, 0)
    }

    /// The results are for the last conversation scrolled on each container.
    func testAnotherConversationStartsOver() {
        let meter = ScrollMeter.shared
        meter.reset()
        meter.began(.collection, conversation: "a")
        meter.ended(.collection)
        XCTAssertEqual(meter.results[.collection]?.conversation, "a")
        meter.began(.collection, conversation: "b")
        meter.ended(.collection)
        XCTAssertEqual(meter.results[.collection]?.conversation, "b")
        XCTAssertNil(meter.results[.stack])
        meter.reset()
        XCTAssertTrue(meter.results.isEmpty)
    }
}
