import XCTest

@testable import PhoenixMobile

/// The watchdog's rule: only time the process was scheduled is held against the main thread.
final class MainThreadHoldTests: XCTestCase {
    private let sleep: TimeInterval = 0.25

    private func held(_ wakes: [(elapsed: TimeInterval, ticked: Bool)]) -> MainThreadHold {
        var hold = MainThreadHold()
        for wake in wakes { hold.wake(elapsed: wake.elapsed, sleep: sleep, ticked: wake.ticked) }
        return hold
    }

    private func onTime(_ count: Int) -> [(elapsed: TimeInterval, ticked: Bool)] {
        Array(repeating: (sleep, false), count: count)
    }

    func testAMainThreadHeldOnScheduleEndsTheApp() {
        let hold = held(onTime(13))
        XCTAssertEqual(hold.held, 3.25, accuracy: 0.001)
        XCTAssertEqual(hold.unscheduled, 0)
        XCTAssertTrue(hold.ends(limit: 3, heldByXCTest: false))
    }

    func testALateWakeIsNotHeldAgainstTheMainThread() {
        let hold = held([(10, false)])
        XCTAssertEqual(hold.held, 0.25, accuracy: 0.001)
        XCTAssertEqual(hold.unscheduled, 9.75, accuracy: 0.001)
        XCTAssertFalse(hold.ends(limit: 3, heldByXCTest: false))
    }

    func testAHoldAcrossALateWakeCountsOnlyItsOnScheduleTime() {
        let hold = held(onTime(6) + [(10, false)] + onTime(6))
        XCTAssertEqual(hold.held, 3.25, accuracy: 0.001)
        XCTAssertEqual(hold.unscheduled, 9.75, accuracy: 0.001)
        XCTAssertTrue(hold.ends(limit: 3, heldByXCTest: false))
    }

    func testAWakeWithinTheSlackIsOnSchedule() {
        let hold = held([(sleep + MainThreadHold.slack, false)])
        XCTAssertEqual(hold.held, sleep + MainThreadHold.slack, accuracy: 0.001)
        XCTAssertEqual(hold.unscheduled, 0)
    }

    func testATickStartsTheHoldOver() {
        let hold = held(onTime(11) + [(sleep, true)] + onTime(2))
        XCTAssertEqual(hold.held, 0.5, accuracy: 0.001)
        XCTAssertFalse(hold.ends(limit: 3, heldByXCTest: false))
    }

    func testAHoldByXCTestEndsOnlyPastTheCapOfOnScheduleTime() {
        let short = held(onTime(116))
        XCTAssertEqual(short.held, 29, accuracy: 0.001)
        XCTAssertTrue(short.ends(limit: 3, heldByXCTest: false))
        XCTAssertFalse(short.ends(limit: 3, heldByXCTest: true))

        let stalled = held(onTime(116) + [(20, false)])
        XCTAssertEqual(stalled.held, 29.25, accuracy: 0.001)
        XCTAssertFalse(stalled.ends(limit: 3, heldByXCTest: true), "a stall does not count toward the cap")

        let long = held(onTime(124))
        XCTAssertTrue(long.ends(limit: 3, heldByXCTest: true))
    }
}
