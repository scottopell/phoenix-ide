#if DEBUG
import Foundation

/// `-main-thread-watchdog-ms <n>`: UI tests end the app when its main thread has not run a
/// 100 ms timer for longer than n ms, so a blocked main thread fails the test at once
/// rather than as a query that times out a minute later. Only the app's own work counts: a
/// main thread held by XCTest's evaluation of a query is let run. Before it ends the app it
/// writes a record: how long the main thread was held, what the app last marked it was
/// doing, and the main thread's frames, innermost first.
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

    /// The main thread's return addresses, innermost first, read while it is suspended.
    /// Memory is allocated before the suspension and the addresses are named after it, so
    /// nothing here waits on a lock the main thread may hold.
    private static func stack(of thread: thread_act_t, within bounds: ClosedRange<UInt>) -> [UInt] {
        var pcs = [UInt](repeating: 0, count: 48)
        var found = 0
        guard thread_suspend(thread) == KERN_SUCCESS else { return [] }
        var state = arm_thread_state64_t()
        var count = mach_msg_type_number_t(MemoryLayout<arm_thread_state64_t>.size / MemoryLayout<natural_t>.size)
        let result = withUnsafeMutablePointer(to: &state) {
            $0.withMemoryRebound(to: natural_t.self, capacity: Int(count)) {
                thread_get_state(thread, ARM_THREAD_STATE64, $0, &count)
            }
        }
        if result == KERN_SUCCESS {
            pcs[0] = UInt(state.__pc)
            pcs[1] = UInt(state.__lr)
            found = 2
            var fp = UInt(state.__fp)
            while found < pcs.count, fp % 8 == 0, bounds.contains(fp), bounds.contains(fp + 15) {
                let frame = UnsafePointer<UInt>(bitPattern: fp)!
                let next = frame[0]
                pcs[found] = frame[1]
                found += 1
                guard next > fp else { break }
                fp = next
            }
        }
        thread_resume(thread)
        return Array(pcs.prefix(found))
    }

    /// Libraries that only carry a call: the first frame from the top in any other library
    /// says whose work held the thread.
    private static let plumbing: Set<String> = [
        "libsystem_kernel.dylib", "libsystem_trace.dylib", "libsystem_pthread.dylib", "libsystem_c.dylib",
        "libsystem_malloc.dylib", "libsystem_platform.dylib", "libdispatch.dylib", "libobjc.A.dylib",
        "libc++abi.dylib", "libc++.1.dylib", "CoreFoundation", "Foundation",
    ]
    private static let xcTest: Set<String> = ["XCTAutomationSupport", "XCTest", "XCTestCore", "XCUIAutomation"]

    private static func name(_ pc: UInt) -> (image: String, symbol: String) {
        var info = Dl_info()
        guard pc != 0, dladdr(UnsafeRawPointer(bitPattern: pc), &info) != 0 else { return ("?", "?") }
        let image = info.dli_fname.map { (String(cString: $0) as NSString).lastPathComponent } ?? "?"
        let symbol = info.dli_sname.map { String(cString: $0) } ?? "?"
        return (image, String(symbol.prefix(80)))
    }

    static func startIfRequested() {
        let args = ProcessInfo.processInfo.arguments
        guard let i = args.firstIndex(of: flag), args.indices.contains(i + 1), let ms = Double(args[i + 1]) else { return }
        let limit = ms / 1000
        let main = mach_thread_self()
        let top = UInt(bitPattern: pthread_get_stackaddr_np(pthread_self()))
        let bounds = (top - UInt(pthread_get_stacksize_np(pthread_self())))...top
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
                guard gap > limit else { continue }
                let frames = stack(of: main, within: bounds).map(name)
                let owner = frames.first { !plumbing.contains($0.image) }?.image ?? "?"
                // XCTest evaluating its own query on the main thread (an element at a time,
                // each logged) is the test's time, not the app's: ended only past a hard cap.
                if xcTest.contains(owner), gap < 30 { continue }
                let shown = frames.prefix(12).map { "\($0.image) \($0.symbol)" }.joined(separator: " < ")
                let record = String(format: "main thread held %.1f s after %@, in %@: %@ (at %@)",
                                    gap, trail, owner, shown, ISO8601DateFormatter().string(from: Date()))
                try? record.write(to: recordURL, atomically: true, encoding: .utf8)
                fatalError(record)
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
