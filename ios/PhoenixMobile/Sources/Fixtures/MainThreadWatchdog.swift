#if DEBUG
import Foundation

/// `-main-thread-watchdog-ms <n>`: UI tests end the app when its main thread has not run a
/// 100 ms timer for longer than n ms, so a blocked main thread fails the test at once
/// rather than as a query that times out a minute later. Before it ends the app it writes a
/// record: how long the main thread was held, what the app last marked it was doing, and
/// whether the main thread was running (held by work, as in a layout loop) or waiting (a
/// crash being reported, or a deadlock).
final class MainThreadWatchdog: @unchecked Sendable {
    static let flag = "-main-thread-watchdog-ms"
    private static let shared = MainThreadWatchdog()
    private let lock = NSLock()
    private var lastTick = Date()
    private var started = false
    /// The last few things the main thread marked, oldest first.
    private var marks = ["launch"]

    /// Where the record of the last time the watchdog ended the app is kept.
    static var recordURL: URL {
        FileManager.default.urls(for: .cachesDirectory, in: .userDomainMask)[0]
            .appendingPathComponent("main-thread-watchdog.txt")
    }

    /// Notes what the main thread is doing, for the record if the watchdog ends the app.
    static func mark(_ what: String) {
        let dog = shared
        dog.lock.lock()
        if dog.marks.last != what { dog.marks = Array((dog.marks + [what]).suffix(4)) }
        dog.lock.unlock()
    }

    /// Whether a thread is running, and how busy it is.
    private static func state(of thread: thread_act_t) -> String {
        var info = thread_basic_info()
        var count = mach_msg_type_number_t(MemoryLayout<thread_basic_info_data_t>.size / MemoryLayout<natural_t>.size)
        let result = withUnsafeMutablePointer(to: &info) {
            $0.withMemoryRebound(to: integer_t.self, capacity: Int(count)) {
                thread_info(thread, thread_flavor_t(THREAD_BASIC_INFO), $0, &count)
            }
        }
        guard result == KERN_SUCCESS else { return "its state unknown" }
        let cpu = Int(info.cpu_usage) * 100 / Int(TH_USAGE_SCALE)
        switch info.run_state {
        case TH_STATE_RUNNING: return "running at \(cpu)% cpu (held by work)"
        case TH_STATE_WAITING, TH_STATE_UNINTERRUPTIBLE:
            return "waiting at \(cpu)% cpu (a crash being reported, or a deadlock)"
        default: return "in run state \(info.run_state) at \(cpu)% cpu"
        }
    }

    static func startIfRequested() {
        let args = ProcessInfo.processInfo.arguments
        guard let i = args.firstIndex(of: flag), args.indices.contains(i + 1), let ms = Double(args[i + 1]) else { return }
        let limit = ms / 1000
        let main = mach_thread_self()
        let dog = shared
        dog.lock.lock()
        defer { dog.lock.unlock() }
        guard !dog.started else { return }
        dog.started = true
        // A record is of this run only.
        try? FileManager.default.removeItem(at: recordURL)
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
                let trail = dog.marks.map { "'\($0)'" }.joined(separator: " > ")
                dog.lock.unlock()
                if gap > limit {
                    let record = String(format: "main thread held %.1f s after %@, %@, at %@",
                                        gap, trail, Self.state(of: main), ISO8601DateFormatter().string(from: Date()))
                    try? record.write(to: recordURL, atomically: true, encoding: .utf8)
                    fatalError(record)
                }
            }
        }
    }
}
#endif

#if DEBUG
import SwiftUI

/// `-main-thread-watchdog-record`: the record the watchdog left when it last ended the app,
/// as an accessibility value, for a UI test that saw the app end.
struct MainThreadWatchdogRecord: View {
    static let flag = "-main-thread-watchdog-record"
    private let record = (try? String(contentsOf: MainThreadWatchdog.recordURL, encoding: .utf8)) ?? "none"

    var body: some View {
        Color.clear
            .frame(width: 1, height: 1)
            .accessibilityElement()
            .accessibilityLabel("Watchdog record")
            .accessibilityValue(record)
            .accessibilityIdentifier("debug.watchdogRecord")
    }
}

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
