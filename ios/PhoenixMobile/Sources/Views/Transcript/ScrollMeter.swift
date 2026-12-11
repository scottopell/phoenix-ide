import QuartzCore
import SwiftUI
import UIKit

/// The new transcript's preview meter (ADR-370's slice (c) gate on a device): while a
/// reader scrolls a transcript, the frames the display drew and the hitches between them,
/// for each container, in the last conversation scrolled on it. A display link runs only
/// during a reader's scroll; each frame appends to a buffer allocated beforehand, and the
/// frames are summed when the scroll stops.
@MainActor @Observable
final class ScrollMeter {
    enum Container: String, CaseIterable {
        case collection = "New transcript"
        case stack = "Today's transcript"
    }

    struct Result: Equatable {
        var conversation: String?
        var frames = 0
        var hitches = 0
        /// The time the display waited past each hitch's expected frame, summed.
        var hitchTime: Double = 0
        var worstGap: Double = 0
        var rows = 0
        /// The shortest frame the display link was given: the rate it sampled at.
        var frameInterval: Double = 0
    }

    static let shared = ScrollMeter()

    private(set) var results: [Container: Result] = [:]
    /// The conversation on screen, set by its view: a scroll is counted for it.
    @ObservationIgnored var conversation: String?

    @ObservationIgnored private var measuring: Container?
    /// Reset starts the meter: until then no display link runs, for anyone.
    @ObservationIgnored private(set) var armed = false
    @ObservationIgnored private var link: CADisplayLink?
    @ObservationIgnored private let capacity = 8_192
    @ObservationIgnored private let timestamps: UnsafeMutableBufferPointer<CFTimeInterval>
    @ObservationIgnored private let durations: UnsafeMutableBufferPointer<CFTimeInterval>
    @ObservationIgnored private var count = 0
    /// When the reader's scroll began: the wait to the first frame counts too.
    @ObservationIgnored private var start: CFTimeInterval = 0
    @ObservationIgnored private var rows = 0

    init() {
        timestamps = .allocate(capacity: capacity)
        durations = .allocate(capacity: capacity)
    }

    /// A reader began to scroll a transcript in the conversation on screen.
    func began(_ container: Container) {
        guard armed, measuring == nil else { return }
        if results[container]?.conversation != conversation {
            results[container] = Result(conversation: conversation)
        }
        measuring = container
        count = 0
        start = CACurrentMediaTime()
        rows = 0
        let link = CADisplayLink(target: Tick(self), selector: #selector(Tick.tick))
        // Every frame the display can draw, 120 Hz on ProMotion (with
        // CADisableMinimumFrameDurationOnPhone in Info.plist).
        let most = Float(UIScreen.main.maximumFramesPerSecond)
        link.preferredFrameRateRange = CAFrameRateRange(minimum: most, maximum: most, preferred: most)
        link.add(to: .main, forMode: .common)
        self.link = link
    }

    /// The reader's scroll stopped: its frames are summed.
    func ended(_ container: Container) {
        guard measuring == container else { return }
        link?.invalidate()
        link = nil
        measuring = nil
        let summary = Self.summary(
            began: start, timestamps: Array(timestamps.prefix(count)), durations: Array(durations.prefix(count)))
        var result = results[container] ?? Result()
        result.frames += summary.frames
        result.hitches += summary.hitches
        result.hitchTime += summary.hitchTime
        result.worstGap = max(result.worstGap, summary.worstGap)
        result.rows += rows
        let shortest = durations.prefix(count).filter { $0 > 0 }.min().map { $0 * 1000 } ?? 0
        if shortest > 0 { result.frameInterval = result.frameInterval > 0 ? min(result.frameInterval, shortest) : shortest }
        results[container] = result
    }

    /// The transcript went away: a scroll still measured ends with it.
    func transcriptGone() {
        if let measuring { ended(measuring) }
    }

    /// A row was drawn while a reader scrolls.
    func rowDrawn() {
        if measuring != nil { rows += 1 }
    }

    func reset() {
        transcriptGone()
        results = [:]
        armed = true
    }

    fileprivate func frame(_ link: CADisplayLink) {
        guard count < capacity else { return }
        timestamps[count] = link.timestamp
        durations[count] = link.targetTimestamp - link.timestamp
        count += 1
    }

    /// Frames drawn, the gaps between them over one and a half of the display's frame (a
    /// hitch), the time past the expected frame at each hitch, and the longest gap. The
    /// first frame is measured from when the scroll began, against its own duration.
    nonisolated static func summary(
        began: CFTimeInterval, timestamps: [CFTimeInterval], durations: [CFTimeInterval]
    ) -> (frames: Int, hitches: Int, hitchTime: Double, worstGap: Double) {
        var hitches = 0
        var hitchTime: Double = 0
        var worst: Double = 0
        for i in timestamps.indices {
            let gap = timestamps[i] - (i == 0 ? began : timestamps[i - 1])
            let frame = durations[i == 0 ? 0 : i - 1]
            worst = max(worst, gap)
            if frame > 0, gap > frame * 1.5 {
                hitches += 1
                hitchTime += gap - frame
            }
        }
        return (timestamps.count, hitches, hitchTime * 1000, worst * 1000)
    }

    /// The two containers' results, as text to paste.
    var report: String {
        let device = UIDevice.current.model + " " + UIDevice.current.systemVersion
        let lines = Container.allCases.map { container in
            guard let result = results[container], result.frames > 0 else { return "\(container.rawValue): not scrolled" }
            return String(
                format: "%@: %d frames, %d hitches, %.0f ms hitch time, worst gap %.0f ms, %d rows drawn, sampled every %.1f ms",
                container.rawValue, result.frames, result.hitches, result.hitchTime, result.worstGap, result.rows, result.frameInterval)
        }
        return (["Scroll meter, \(device), display up to \(UIScreen.main.maximumFramesPerSecond) Hz"] + lines).joined(separator: "\n")
    }

    /// The display link holds its target strongly: this holds the meter weakly.
    private final class Tick: NSObject {
        weak var meter: ScrollMeter?
        init(_ meter: ScrollMeter) { self.meter = meter }
        @MainActor @objc func tick(_ link: CADisplayLink) { meter?.frame(link) }
    }
}

/// The meter's lines in Settings > Preview, with Copy and Reset.
struct ScrollMeterSection: View {
    private let meter = ScrollMeter.shared

    var body: some View {
        ForEach(ScrollMeter.Container.allCases, id: \.self) { container in
            LabeledContent(container.rawValue) {
                if let result = meter.results[container], result.frames > 0 {
                    Text(String(format: "%d hitches, %.0f ms, worst %.0f ms", result.hitches, result.hitchTime, result.worstGap))
                        .font(.caption.monospacedDigit())
                } else {
                    Text("Not scrolled").font(.caption).foregroundStyle(.secondary)
                }
            }
            .accessibilityIdentifier("settings.scrollMeter.\(container == .collection ? "collection" : "stack")")
        }
        HStack {
            Button("Copy") { Clipboard.pasteboard.string = meter.report }
                .accessibilityIdentifier("settings.scrollMeter.copy")
            Spacer()
            Button("Reset", role: .destructive) { meter.reset() }
                .accessibilityIdentifier("settings.scrollMeter.reset")
        }
        .buttonStyle(.borderless)
    }
}
