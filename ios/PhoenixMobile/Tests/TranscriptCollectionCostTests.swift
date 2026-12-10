import SwiftUI
import XCTest

@testable import PhoenixMobile

/// What a streaming reply costs the main thread, on the collection transcript (ADR-370)
/// and on the lazy stack it replaces, driven the same way: a token every 20 ms.
@MainActor
final class TranscriptCollectionCostTests: XCTestCase {
    @Observable
    final class Model {
        var text = "The reply starts here."
    }

    private struct Stack: View {
        let model: Model
        let messages: [Message]
        var body: some View {
            ConversationTranscriptView(
                messages: messages, toolIndex: [:], streamingText: model.text,
                streamingRequestId: "cost")
        }
    }

    private var window: UIWindow?
    private let messages = Array(FixtureScenario.heavyMessages().suffix(51))

    private func host(_ controller: UIViewController) throws {
        let scene = try XCTUnwrap(UIApplication.shared.connectedScenes.compactMap { $0 as? UIWindowScene }.first)
        let window = UIWindow(windowScene: scene)
        window.frame = CGRect(x: 0, y: 0, width: 390, height: 700)
        window.rootViewController = controller
        window.isHidden = false
        self.window = window
        controller.view.layoutIfNeeded()
        RunLoop.main.run(until: Date().addingTimeInterval(0.8))
    }

    private struct Costs: CustomStringConvertible {
        let each: [Double]
        let chars: Int
        var sorted: [Double] { each.sorted() }
        var p50: Double { sorted[sorted.count / 2] }
        var p95: Double { sorted[sorted.count * 95 / 100] }
        var worst: Double { sorted.last ?? 0 }
        var busy: Double { each.reduce(0, +) / (Double(each.count) * 20 + each.reduce(0, +)) }
        func mean(_ part: ArraySlice<Double>) -> Double { part.reduce(0, +) / Double(part.count) }
        var description: String {
            String(format: "p50 %.2f p95 %.2f max %.2f ms, first 100 mean %.2f, last 100 mean %.2f, main thread busy %.0f%%, reply %d chars",
                   p50, p95, worst, mean(each.prefix(100)), mean(each.suffix(100)), busy * 100, chars)
        }
    }

    /// Each token: the update and the layout it causes, then 20 ms of run loop. Whatever
    /// the run loop does past those 20 ms (a parse its timer fires, a commit) is the
    /// token's too.
    private func stream(update: (String) -> Void, layout: () -> Void) -> Costs {
        let words = ["phoenix", "runtime", "state", "message", "stream", "context", "render,", "profile."]
        var reply = "The reply starts here."
        var costs: [Double] = []
        for token in 0..<600 {
            reply += (token % 40 == 39 ? "\n\n" : " ") + words[token % 8]
            let start = CACurrentMediaTime()
            update(reply)
            layout()
            let updated = CACurrentMediaTime() - start
            let wait = CACurrentMediaTime()
            RunLoop.main.run(until: Date().addingTimeInterval(0.02))
            let over = max(0, CACurrentMediaTime() - wait - 0.02)
            costs.append((updated + over) * 1000)
        }
        RunLoop.main.run(until: Date().addingTimeInterval(0.5))
        return Costs(each: costs, chars: reply.count)
    }

    /// A token configures no cell: the reply's one cell observes its text, so streaming
    /// costs what drawing the bubble costs (REQ-IOS-031). The time per token is printed as
    /// a measurement, not asserted: it is the runner's speed as much as the transcript's.
    func testAStreamedTokenConfiguresNoCell() throws {
        let controller = TranscriptCollectionController()
        try host(controller)
        let update = { (text: String) in
            controller.update(messages: self.messages, toolIndex: [:], streamingText: text, streamingRequestId: "cost", environment: TranscriptRowEnvironment(values: EnvironmentValues(), model: nil))
        }
        update("The reply starts here.")
        RunLoop.main.run(until: Date().addingTimeInterval(0.8))
        let configured = controller.cellsConfigured
        let costs = stream(update: update, layout: { controller.view.layoutIfNeeded() })
        print("streamed token cost, collection: \(costs)")

        XCTAssertEqual(controller.cellsConfigured, configured, "600 tokens configured no cell")
        let view = controller.collectionView!
        let end = view.contentSize.height + view.adjustedContentInset.bottom - view.bounds.height
        XCTAssertEqual(view.contentOffset.y, end, accuracy: 1, "the end is in view as the reply grows")
    }

    func testAStreamedTokenOnTheLazyStack() throws {
        let model = Model()
        let controller = UIHostingController(rootView: Stack(model: model, messages: messages))
        try host(controller)
        let costs = stream(update: { model.text = $0 }, layout: { controller.view.layoutIfNeeded() })
        print("streamed token cost, lazy stack: \(costs)")
    }

    /// The longest the main thread goes without its run loop over the second after a
    /// transcript of all 484 messages first appears, with the open itself counted.
    private func largestGap(opening open: () -> Void) -> (open: Double, gap: Double) {
        let start = CACurrentMediaTime()
        open()
        let opened = (CACurrentMediaTime() - start) * 1000
        var gap = opened
        let end = CACurrentMediaTime() + 1
        while CACurrentMediaTime() < end {
            let wait = CACurrentMediaTime()
            RunLoop.main.run(until: Date().addingTimeInterval(0.01))
            gap = max(gap, (CACurrentMediaTime() - wait - 0.01) * 1000)
        }
        return (opened, gap)
    }

    /// What the first row of its kind costs once per process (fonts, the Markdown caches)
    /// is paid before either container is timed, so neither pays it for the other.
    private func warmUp(_ messages: [Message]) {
        let host = UIHostingController(rootView: VStack {
            ForEach(messages.suffix(6), id: \.message_id) { MessageView(message: $0, toolIndex: [:]) }
        }.frame(width: 366).environment(TranscriptRowState()))
        host.view.frame = CGRect(x: 0, y: 0, width: 390, height: 4000)
        host.view.layoutIfNeeded()
        _ = host.sizeThatFits(in: CGSize(width: 366, height: CGFloat.greatestFiniteMagnitude))
    }

    /// Opening all 484 messages makes and sizes only the rows that fill the view from the end,
    /// in a fixed number of layout passes, with no height corrected afterwards: what keeps a
    /// cached open under 100 ms on a device (REQ-IOS-031). The time is printed as a
    /// measurement, not asserted: on a shared runner it is the runner's speed.
    func testAllOfALongConversationOpensBuildingOnlyTheRowsInView() throws {
        let all = FixtureScenario.heavyMessages()
        warmUp(all)
        let controller = TranscriptCollectionController()
        try host(controller)
        let (opened, gap) = largestGap {
            controller.update(messages: all, toolIndex: [:], streamingText: "", streamingRequestId: nil, environment: TranscriptRowEnvironment(values: EnvironmentValues(), model: nil))
            controller.view.layoutIfNeeded()
        }
        print(String(format: "open of %d messages, collection: %.1f ms, largest gap %.1f ms", all.count, opened, gap)
              + ", cells \(controller.cellsConfigured), presized \(controller.presized), layout passes \(controller.layoutPasses)")
        let view = controller.collectionView!
        let end = view.contentSize.height + view.adjustedContentInset.bottom - view.bounds.height
        XCTAssertEqual(view.contentOffset.y, end, accuracy: 1, "opened at its end")
        let shown = view.visibleCells.count
        XCTAssertGreaterThan(shown, 0)
        XCTAssertLessThanOrEqual(controller.rowsConfigured.count, shown + 2, "rows made: the ones shown and the edges")
        XCTAssertLessThanOrEqual(controller.presized, shown + 2, "rows sized before they were placed")
        XCTAssertLessThanOrEqual(controller.layoutPasses, 4, "layout passes for the open")
        XCTAssertEqual(controller.heightsChanged, 0, "no row's height corrected after it was placed")
    }

    func testAllOfALongConversationOpensOnTheLazyStack() throws {
        let all = FixtureScenario.heavyMessages()
        warmUp(all)
        let model = Model()
        model.text = ""
        let scene = try XCTUnwrap(UIApplication.shared.connectedScenes.compactMap { $0 as? UIWindowScene }.first)
        let window = UIWindow(windowScene: scene)
        window.frame = CGRect(x: 0, y: 0, width: 390, height: 700)
        window.isHidden = false
        self.window = window
        let (opened, gap) = largestGap {
            let controller = UIHostingController(rootView: Stack(model: model, messages: all))
            window.rootViewController = controller
            controller.view.layoutIfNeeded()
        }
        print(String(format: "open of %d messages, lazy stack: %.1f ms, largest gap %.1f ms", all.count, opened, gap))
    }

    // MARK: - At the length of a long conversation

    private func streamOnTheCollection(_ messages: [Message]) throws -> (Costs, TranscriptCollectionController, configured: Int) {
        let controller = TranscriptCollectionController()
        try host(controller)
        let update = { (text: String) in
            controller.update(messages: messages, toolIndex: [:], streamingText: text, streamingRequestId: "cost", environment: TranscriptRowEnvironment(values: EnvironmentValues(), model: nil))
        }
        update("The reply starts here.")
        RunLoop.main.run(until: Date().addingTimeInterval(0.8))
        let configured = controller.cellsConfigured
        return (stream(update: update, layout: { controller.view.layoutIfNeeded() }), controller, configured)
    }

    /// At the length of a long conversation, too, a token configures no cell. The time per
    /// token is printed as a measurement.
    func testAStreamedTokenAt484MessagesConfiguresNoCell() throws {
        let all = FixtureScenario.heavyMessages()
        warmUp(all)
        let (costs, controller, configured) = try streamOnTheCollection(all)
        print("streamed token cost at \(all.count), collection: \(costs)")
        XCTAssertEqual(controller.cellsConfigured, configured, "600 tokens configured no cell")
        let view = controller.collectionView!
        let end = view.contentSize.height + view.adjustedContentInset.bottom - view.bounds.height
        XCTAssertEqual(view.contentOffset.y, end, accuracy: 1, "the end is in view as the reply grows")
    }

    func testAStreamedTokenAt484MessagesOnTheLazyStack() throws {
        let all = FixtureScenario.heavyMessages()
        warmUp(all)
        let model = Model()
        let controller = UIHostingController(rootView: Stack(model: model, messages: all))
        try host(controller)
        let costs = stream(update: { model.text = $0 }, layout: { controller.view.layoutIfNeeded() })
        print("streamed token cost at \(all.count), lazy stack: \(costs)")
    }

    /// A fast scroll through all 484 messages, 60 points a frame for 300 frames: each frame's
    /// layout and the cells it makes, and the frames over a 60 Hz frame's 16.7 ms.
    private func scroll(_ view: UIScrollView, layout: () -> Void) -> (p95: Double, worst: Double, hitches: Int) {
        var costs: [Double] = []
        for _ in 0..<300 {
            let start = CACurrentMediaTime()
            view.contentOffset.y = max(-view.adjustedContentInset.top, view.contentOffset.y - 60)
            layout()
            RunLoop.main.run(until: Date())
            costs.append((CACurrentMediaTime() - start) * 1000)
        }
        let sorted = costs.sorted()
        return (sorted[sorted.count * 95 / 100], sorted.last ?? 0, costs.filter { $0 > 16.7 }.count)
    }

    func testAFastScrollThroughALongConversationOnTheCollection() throws {
        let all = FixtureScenario.heavyMessages()
        warmUp(all)
        let controller = TranscriptCollectionController()
        try host(controller)
        controller.update(messages: all, toolIndex: [:], streamingText: "", streamingRequestId: nil, environment: TranscriptRowEnvironment(values: EnvironmentValues(), model: nil))
        RunLoop.main.run(until: Date().addingTimeInterval(0.8))
        controller.scrollViewWillBeginDragging(controller.collectionView)
        let result = scroll(controller.collectionView) { controller.view.layoutIfNeeded() }
        print(String(format: "fast scroll, collection: p95 %.1f ms, worst %.1f ms, %d of 300 frames over 16.7 ms", result.p95, result.worst, result.hitches))
    }

    func testAFastScrollThroughALongConversationOnTheLazyStack() throws {
        let all = FixtureScenario.heavyMessages()
        warmUp(all)
        let model = Model()
        model.text = ""
        let controller = UIHostingController(rootView: Stack(model: model, messages: all))
        try host(controller)
        func views(_ view: UIView) -> [UIView] { [view] + view.subviews.flatMap { views($0) } }
        let scrollView = try XCTUnwrap(views(controller.view).compactMap { $0 as? UIScrollView }
            .filter { !($0 is UITextView) }.first { scrollView in
                sequence(first: scrollView.superview, next: { $0?.superview }).allSatisfy { !($0 is UIScrollView) }
            })
        let result = scroll(scrollView) { controller.view.layoutIfNeeded() }
        print(String(format: "fast scroll, lazy stack: p95 %.1f ms, worst %.1f ms, %d of 300 frames over 16.7 ms", result.p95, result.worst, result.hitches))
    }

    /// The same scroll at a 60 Hz display's pace: each frame moves the view, lays it out,
    /// then leaves the run loop free until the frame's deadline, which is when cells are
    /// prefetched. A frame is dropped when its move and what ran meanwhile pass 16.7 ms.
    private func pacedScroll(_ view: UIScrollView, step: CGFloat, layout: () -> Void) -> (moves: Double, dropped: Int) {
        let frame = 1.0 / 60
        var moves: [Double] = []
        var dropped = 0
        for _ in 0..<300 {
            let start = CACurrentMediaTime()
            view.contentOffset.y = max(-view.adjustedContentInset.top, view.contentOffset.y - step)
            layout()
            moves.append((CACurrentMediaTime() - start) * 1000)
            while CACurrentMediaTime() < start + frame {
                RunLoop.main.run(mode: .default, before: Date(timeIntervalSinceNow: start + frame - CACurrentMediaTime()))
            }
            if CACurrentMediaTime() - start > frame + 0.001 { dropped += 1 }
        }
        let sorted = moves.sorted()
        return (sorted[sorted.count * 95 / 100], dropped)
    }

    private func pacedScrolls(_ name: String, _ make: () throws -> (UIScrollView, () -> Void)) rethrows {
        for step: CGFloat in [30, 60, 120] {
            let (view, layout) = try make()
            let result = pacedScroll(view, step: step, layout: layout)
            print(String(format: "paced scroll %@ at %.0f pt a frame: move p95 %.1f ms, %d of 300 frames dropped", name, step, result.moves, result.dropped))
        }
    }

    func testAPacedScrollOnTheCollection() throws {
        let all = FixtureScenario.heavyMessages()
        warmUp(all)
        try pacedScrolls("collection") {
            let controller = TranscriptCollectionController()
            try host(controller)
            controller.update(messages: all, toolIndex: [:], streamingText: "", streamingRequestId: nil, environment: TranscriptRowEnvironment(values: EnvironmentValues(), model: nil))
            RunLoop.main.run(until: Date().addingTimeInterval(0.8))
            controller.scrollViewWillBeginDragging(controller.collectionView)
            return (controller.collectionView, { controller.view.layoutIfNeeded() })
        }
    }

    func testAPacedScrollOnTheLazyStack() throws {
        let all = FixtureScenario.heavyMessages()
        warmUp(all)
        try pacedScrolls("lazy stack") {
            let model = Model()
            model.text = ""
            let controller = UIHostingController(rootView: Stack(model: model, messages: all))
            try host(controller)
            func views(_ view: UIView) -> [UIView] { [view] + view.subviews.flatMap { views($0) } }
            let scrollView = try XCTUnwrap(views(controller.view).compactMap { $0 as? UIScrollView }
                .filter { !($0 is UITextView) }.first { scrollView in
                sequence(first: scrollView.superview, next: { $0?.superview }).allSatisfy { !($0 is UIScrollView) }
            })
            return (scrollView, { controller.view.layoutIfNeeded() })
        }
    }

    /// Moves a scroll view by `step` points on each display frame, as a flick does, and
    /// counts the frames the display had to skip: gaps between ticks over one and a half
    /// frames. Each container draws in its own way, in real frames.
    private final class Flick: NSObject {
        let view: UIScrollView
        let step: CGFloat
        let target: String
        var ticks: [CFTimeInterval] = []
        var done = false
        init(_ view: UIScrollView, step: CGFloat, target: String) { self.view = view; self.step = step; self.target = target }
        @MainActor @objc func tick(_ link: CADisplayLink) {
            ticks.append(link.timestamp)
            view.contentOffset.y = max(-view.adjustedContentInset.top, view.contentOffset.y - step)
            if MessageView.drawnForTesting.contains(target) || ticks.count > 3000 || view.contentOffset.y <= -view.adjustedContentInset.top {
                done = true
                link.invalidate()
            }
        }
    }

    /// Flicks toward the start until the message 100 above the end has been drawn: both
    /// containers cross the same rows, however their offsets count the distance.
    private func flick(_ view: UIScrollView, _ all: [Message], step: CGFloat = 60) -> (dropped: Int, worst: Double, frames: Int, rows: Int) {
        MessageView.drawnForTesting = []
        let flick = Flick(view, step: step, target: all[all.count - 101].message_id)
        let link = CADisplayLink(target: flick, selector: #selector(Flick.tick))
        link.add(to: .main, forMode: .common)
        let deadline = Date().addingTimeInterval(20)
        while !flick.done, Date() < deadline { RunLoop.main.run(until: Date().addingTimeInterval(0.05)) }
        let gaps = zip(flick.ticks.dropFirst(), flick.ticks).map { $0 - $1 }
        let frame = gaps.sorted().first ?? (1.0 / 60)
        return (gaps.filter { $0 > frame * 1.5 }.count, (gaps.max() ?? 0) * 1000, gaps.count, MessageView.drawnForTesting.count)
    }

    func testAFlickOnTheCollection() throws {
        let all = FixtureScenario.heavyMessages()
        warmUp(all)
        let controller = TranscriptCollectionController()
        try host(controller)
        controller.update(messages: all, toolIndex: [:], streamingText: "", streamingRequestId: nil, environment: TranscriptRowEnvironment(values: EnvironmentValues(), model: nil))
        RunLoop.main.run(until: Date().addingTimeInterval(0.8))
        controller.scrollViewWillBeginDragging(controller.collectionView)
        let start = controller.collectionView.contentOffset.y
        let result = flick(controller.collectionView, all)
        print(String(format: "flick, collection: %d of %d frames dropped, worst gap %.1f ms, %d rows drawn", result.dropped, result.frames, result.worst, result.rows) + " (moved \(Int(start - controller.collectionView.contentOffset.y)) pt)")
    }

    func testAFlickOnTheLazyStack() throws {
        let all = FixtureScenario.heavyMessages()
        warmUp(all)
        let model = Model()
        model.text = ""
        let controller = UIHostingController(rootView: Stack(model: model, messages: all))
        try host(controller)
        func views(_ view: UIView) -> [UIView] { [view] + view.subviews.flatMap { views($0) } }
        let scrollView = try XCTUnwrap(views(controller.view).compactMap { $0 as? UIScrollView }
            .filter { !($0 is UITextView) }.first { scrollView in
                sequence(first: scrollView.superview, next: { $0?.superview }).allSatisfy { !($0 is UIScrollView) }
            })
        let start = scrollView.contentOffset.y
        let result = flick(scrollView, all)
        print(String(format: "flick, lazy stack: %d of %d frames dropped, worst gap %.1f ms, %d rows drawn", result.dropped, result.frames, result.worst, result.rows) + " (moved \(Int(start - scrollView.contentOffset.y)) pt)")
    }
}
