import XCTest

@testable import PhoenixMobile

/// A deadline that what it waits on cannot hold.
final class DeadlineTests: XCTestCase {
    /// Continuations never resumed by the operations below: kept, so that none is
    /// released unresumed, and resumed when the test ends.
    private final class Stuck: @unchecked Sendable {
        private let lock = NSLock()
        private var continuations: [CheckedContinuation<Void, Never>] = []
        func add(_ continuation: CheckedContinuation<Void, Never>) { lock.withLock { continuations.append(continuation) } }
        func release() { lock.withLock { continuations }.forEach { $0.resume() } }
    }

    private let stuck = Stuck()

    override func tearDown() {
        stuck.release()
    }

    /// An operation that never returns and does not end when cancelled.
    private func never() -> @Sendable () async throws -> Int {
        let stuck = stuck
        return {
            await withCheckedContinuation { stuck.add($0) }
            return 0
        }
    }

    /// The race's outcome, or nil when it has not ended within `limit`.
    private func outcome(within limit: TimeInterval, _ race: @escaping @Sendable () async throws -> Int) async -> Result<Int, Error>? {
        let box = Box()
        let ended = expectation(description: "the race ended")
        Task {
            do { box.result = .success(try await race()) } catch { box.result = .failure(error) }
            ended.fulfill()
        }
        let waited = await XCTWaiter().fulfillment(of: [ended], timeout: limit)
        return waited == .completed ? box.result : nil
    }

    private final class Box: @unchecked Sendable { var result: Result<Int, Error>? }

    func testAnOperationThatIgnoresCancellationCannotHoldTheDeadline() async throws {
        let start = Date()
        let result = await outcome(within: 3) { [never = never()] in
            try await Deadline.race(within: 0.2, never)
        }
        let taken = Date().timeIntervalSince(start)
        guard case .failure(let error)? = result else { return XCTFail("the deadline was held: \(String(describing: result))") }
        XCTAssertEqual((error as? URLError)?.code, .timedOut)
        XCTAssertLessThan(taken, 2, "ended at its deadline, not when the operation did")
    }

    func testAResultBeforeTheDeadlineIsReturned() async throws {
        let result = await outcome(within: 3) {
            try await Deadline.race(within: 5) { 42 }
        }
        guard case .success(let value)? = result else { return XCTFail("\(String(describing: result))") }
        XCTAssertEqual(value, 42)
    }

    func testTheTimeoutHandlerRunsAndALateResultIsReleased() async throws {
        let timedOut = expectation(description: "onTimeout")
        let released = expectation(description: "the late result is released")
        let result = await outcome(within: 3) {
            try await Deadline.race(
                within: 0.1,
                onTimeout: { timedOut.fulfill() },
                discardingLate: { value in if value == 7 { released.fulfill() } }
            ) {
                try? await Task.sleep(for: .seconds(0.4))
                return 7
            }
        }
        guard case .failure? = result else { return XCTFail("\(String(describing: result))") }
        await fulfillment(of: [timedOut, released], timeout: 3)
    }

    /// The caller's cancellation ends the race at once, though the operation goes on.
    func testCancellingTheCallerEndsTheRace() async throws {
        let box = Box()
        let ended = expectation(description: "the race ended")
        let never = never()
        let task = Task {
            do { box.result = .success(try await Deadline.race(within: 30, never)) } catch { box.result = .failure(error) }
            ended.fulfill()
        }
        try await Task.sleep(for: .seconds(0.1))
        task.cancel()
        await fulfillment(of: [ended], timeout: 3)
        guard case .failure(let error)? = box.result else { return XCTFail("\(String(describing: box.result))") }
        XCTAssertTrue(error is CancellationError, "\(error)")
    }
}
