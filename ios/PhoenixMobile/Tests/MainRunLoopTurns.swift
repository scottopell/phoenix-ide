import Foundation

/// Runs the main run loop in short turns until `condition` holds, for at most `turns`
/// turns. A test asserts what this waits for: a slow runner takes more turns, and a test
/// fails only when the condition never holds, not when a clock runs out first.
@MainActor @discardableResult
func turnMainRunLoop(atMost turns: Int = 1000, until condition: () -> Bool) -> Bool {
    for _ in 0..<turns {
        if condition() { return true }
        RunLoop.main.run(until: Date().addingTimeInterval(0.01))
    }
    return condition()
}
