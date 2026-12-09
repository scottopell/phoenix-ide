import Foundation

/// A deadline that nothing it waits on can hold.
enum Deadline {
    /// The result of `operation`, or `URLError(.timedOut)` once `seconds` have passed.
    ///
    /// The operation runs in a task of its own, which is cancelled at the deadline and
    /// not waited for: a task group returns only once each of its children has ended,
    /// so an operation that does not end when cancelled would hold its deadline, and
    /// whatever retries after it. `onTimeout` runs when the deadline ends the race;
    /// `discardingLate` gets a result that comes after the race ended, to release it.
    static func race<T: Sendable>(
        within seconds: TimeInterval,
        onTimeout: @escaping @Sendable () -> Void = {},
        discardingLate: @escaping @Sendable (T) -> Void = { _ in },
        _ operation: @escaping @Sendable () async throws -> T
    ) async throws -> T {
        let race = Race<T>()
        return try await withTaskCancellationHandler {
            try await withCheckedThrowingContinuation { continuation in
                race.begin(continuation)
                let work = Task {
                    do {
                        let value = try await operation()
                        if !race.finish(.success(value)) { discardingLate(value) }
                    } catch {
                        race.finish(.failure(error))
                    }
                }
                let timer = Task {
                    try? await Task.sleep(for: .seconds(seconds))
                    guard !Task.isCancelled else { return }
                    if race.finish(.failure(URLError(.timedOut))) { onTimeout() }
                }
                race.hold(work: work, timer: timer)
            }
        } onCancel: {
            race.finish(.failure(CancellationError()))
        }
    }

    /// Which of the operation, the timer and the caller's cancellation ends the race
    /// first; the others then have nothing to resume, and their tasks are cancelled.
    private final class Race<T: Sendable>: @unchecked Sendable {
        private let lock = NSLock()
        private var continuation: CheckedContinuation<T, Error>?
        private var early: Result<T, Error>?
        private var tasks: [Task<Void, Never>] = []
        private var ended = false

        func begin(_ continuation: CheckedContinuation<T, Error>) {
            let early: Result<T, Error>? = lock.withLock {
                if let early = self.early { return early }
                self.continuation = continuation
                return nil
            }
            if let early { continuation.resume(with: early) }
        }

        func hold(work: Task<Void, Never>, timer: Task<Void, Never>) {
            let cancel: Bool = lock.withLock {
                tasks = [work, timer]
                return ended
            }
            if cancel { work.cancel(); timer.cancel() }
        }

        /// Ends the race with `result` if nothing has: whether it did.
        @discardableResult
        func finish(_ result: Result<T, Error>) -> Bool {
            let (first, continuation, tasks): (Bool, CheckedContinuation<T, Error>?, [Task<Void, Never>]) = lock.withLock {
                guard !ended else { return (false, nil, []) }
                ended = true
                let continuation = self.continuation
                self.continuation = nil
                if continuation == nil { early = result }
                return (true, continuation, self.tasks)
            }
            guard first else { return false }
            continuation?.resume(with: result)
            tasks.forEach { $0.cancel() }
            return true
        }
    }
}
