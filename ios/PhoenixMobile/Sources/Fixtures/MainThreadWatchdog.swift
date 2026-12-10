#if DEBUG
import Foundation

/// `-main-thread-watchdog-ms <n>`: UI tests end the app when its main thread has not run a
/// 100 ms timer for longer than n ms, so a blocked main thread fails the test at once
/// rather than as a query that times out a minute later.
final class MainThreadWatchdog: @unchecked Sendable {
    static let flag = "-main-thread-watchdog-ms"
    private static let shared = MainThreadWatchdog()
    private let lock = NSLock()
    private var lastTick = Date()
    private var started = false

    static func startIfRequested() {
        let args = ProcessInfo.processInfo.arguments
        guard let i = args.firstIndex(of: flag), args.indices.contains(i + 1), let ms = Double(args[i + 1]) else { return }
        let limit = ms / 1000
        let dog = shared
        dog.lock.lock()
        defer { dog.lock.unlock() }
        guard !dog.started else { return }
        dog.started = true
        let timer = Timer(timeInterval: 0.1, repeats: true) { _ in
            dog.lock.lock()
            dog.lastTick = Date()
            dog.lock.unlock()
        }
        RunLoop.main.add(timer, forMode: .common)
        Thread.detachNewThread {
            while true {
                Thread.sleep(forTimeInterval: 0.25)
                dog.lock.lock()
                let gap = Date().timeIntervalSince(dog.lastTick)
                dog.lock.unlock()
                if gap > limit { fatalError("main thread blocked for \(gap) s") }
            }
        }
    }
}
#endif

#if DEBUG
import SwiftUI

/// `-transcript-cell-count`: how many cells the collection transcript has configured, for UI
/// tests that check an accessibility query builds cells for what is in view only (ADR-370).
struct TranscriptCellCount: View {
    static let flag = "-transcript-cell-count"
    @State private var count = 0
    @State private var state = ""

    var body: some View {
        Color.clear
            .frame(width: 1, height: 1)
            .accessibilityElement()
            .accessibilityLabel("Transcript cells")
            .accessibilityValue("\(count)")
            .accessibilityIdentifier("debug.transcriptCells")
            .overlay {
                Color.clear
                    .accessibilityElement()
                    .accessibilityLabel("Transcript state")
                    .accessibilityValue(state)
                    .accessibilityIdentifier("debug.transcriptState")
            }
            .task {
                while !Task.isCancelled {
                    count = TranscriptCollectionController.current?.cellsConfigured ?? 0
                    state = TranscriptCollectionController.current?.debugState ?? "none"
                    try? await Task.sleep(for: .milliseconds(200))
                }
            }
    }
}
#endif
