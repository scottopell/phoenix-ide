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
        turnMainRunLoop { controller.rowsConfigured.contains(.streaming) && controller.collectionView.visibleCells.count > 1 }
        let configured = controller.cellsConfigured
        let costs = stream(update: update, layout: { controller.view.layoutIfNeeded() })
        print("streamed token cost, collection: \(costs)")

        XCTAssertEqual(controller.cellsConfigured, configured, "600 tokens configured no cell")
        let view = controller.collectionView!
        func end() -> CGFloat { view.contentSize.height + view.adjustedContentInset.bottom - view.bounds.height }
        turnMainRunLoop { abs(view.contentOffset.y - end()) <= 1 }
        XCTAssertEqual(view.contentOffset.y, end(), accuracy: 1, "the end is in view as the reply grows")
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
        turnMainRunLoop { controller.rowsConfigured.contains(.streaming) && controller.collectionView.visibleCells.count > 1 }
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
        func end() -> CGFloat { view.contentSize.height + view.adjustedContentInset.bottom - view.bounds.height }
        turnMainRunLoop { abs(view.contentOffset.y - end()) <= 1 }
        XCTAssertEqual(view.contentOffset.y, end(), accuracy: 1, "the end is in view as the reply grows")
    }

    private func flickReady(_ all: [Message]) throws -> TranscriptCollectionController {
        warmUp(all)
        let controller = TranscriptCollectionController()
        try host(controller)
        controller.update(messages: all, toolIndex: [:], streamingText: "", streamingRequestId: nil, environment: TranscriptRowEnvironment(values: EnvironmentValues(), model: nil))
        turnMainRunLoop { controller.collectionView.visibleCells.count > 0 }
        controller.scrollViewWillBeginDragging(controller.collectionView)
        return controller
    }

    /// Up through the 484-message heavy fixture, a step of 60 points at a time, until the
    /// message 100 above the end is drawn. Steps are counted, not timed: the cells make at
    /// most one hosting graph per row drawn (ADR-370's slice (c) gate (1)).
    func testAFlickThroughALongConversation() throws {
        let all = FixtureScenario.heavyMessages()
        let controller = try flickReady(all)
        let view = controller.collectionView!
        let target = all[all.count - 101].message_id
        let madeBefore = controller.hostingsMade
        MessageView.drawnForTesting = []
        var steps = 0
        while !MessageView.drawnForTesting.contains(target), steps < 2000,
              view.contentOffset.y > -view.adjustedContentInset.top {
            view.contentOffset.y = max(-view.adjustedContentInset.top, view.contentOffset.y - 60)
            view.layoutIfNeeded()
            RunLoop.main.run(until: Date())
            steps += 1
        }
        let rows = MessageView.drawnForTesting.count
        let made = controller.hostingsMade - madeBefore
        print("flick by steps, collection: \(steps) steps, \(rows) rows drawn, \(made) hosting controllers made")
        XCTAssertTrue(MessageView.drawnForTesting.contains(target), "did not reach the row in \(steps) steps")
        XCTAssertGreaterThan(rows, 50, "the flick crossed many rows")
        XCTAssertLessThanOrEqual(made, rows, "one hosting graph per row drawn, never more")
    }

    /// Moves the transcript by `step` points on each display frame, as a flick does, and
    /// keeps the frame times.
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

    /// The same flick on display frames, for the frames dropped per new row. A measurement
    /// for local runs only (`PHOENIX_MEASURE_FLICK=1`): on a shared runner a time is the
    /// runner's speed, and nothing here can fail the test.
    func testTheFramesAFlickDrops() throws {
        guard ProcessInfo.processInfo.environment["PHOENIX_MEASURE_FLICK"] == "1" else {
            throw XCTSkip("a timing measurement: set PHOENIX_MEASURE_FLICK=1 to run it")
        }
        let all = FixtureScenario.heavyMessages()
        let controller = try flickReady(all)
        let view = controller.collectionView!
        let madeBefore = controller.hostingsMade
        MessageView.drawnForTesting = []
        let flick = Flick(view, step: 60, target: all[all.count - 101].message_id)
        let link = CADisplayLink(target: flick, selector: #selector(Flick.tick))
        link.add(to: .main, forMode: .common)
        let deadline = Date().addingTimeInterval(60)
        while !flick.done, Date() < deadline { RunLoop.main.run(until: Date().addingTimeInterval(0.05)) }
        link.invalidate()
        let gaps = zip(flick.ticks.dropFirst(), flick.ticks).map { $0 - $1 }
        let frame = gaps.min() ?? (1.0 / 60)
        let dropped = gaps.filter { $0 > frame * 1.5 }.count
        let rows = MessageView.drawnForTesting.count
        print(String(format: "flick, collection: %d rows drawn, %d hosting controllers made, %d of %d frames dropped (%.2f a row), worst gap %.1f ms",
                     rows, controller.hostingsMade - madeBefore, dropped, gaps.count, Double(dropped) / Double(max(rows, 1)), (gaps.max() ?? 0) * 1000))
    }

    /// ADR-370's slice (c) gate (1): a row costs the collection no more than the lazy stack.
    /// The structural part is asserted: the same row draws the same text views in either
    /// container, in one hosting graph. Each container's first layout of it is printed.
    func testARowDrawsTheSameTextViewsOnBothContainers() throws {
        let all = FixtureScenario.heavyMessages()
        warmUp(all)
        let row = try XCTUnwrap(all.first {
            $0.message_type == "agent" && ($0.content.arrayValue?.first?["text"]?.stringValue?.contains("| sample-3 |") ?? false)
        }, "an agent row with a table, a paragraph and code")
        func textViews(_ view: UIView) -> Int {
            (view is UITextView && !view.isHidden ? 1 : 0) + view.subviews.reduce(0) { $0 + textViews($1) }
        }

        let collection = TranscriptCollectionController()
        try host(collection)
        let madeBefore = collection.hostingsMade
        var start = CACurrentMediaTime()
        collection.update(messages: [row], toolIndex: [:], streamingText: "", streamingRequestId: nil,
                          environment: TranscriptRowEnvironment(values: EnvironmentValues(), model: nil))
        collection.view.layoutIfNeeded()
        let collectionMs = (CACurrentMediaTime() - start) * 1000
        turnMainRunLoop { textViews(collection.collectionView) > 0 }
        let inCollection = textViews(collection.collectionView)
        let graphs = collection.hostingsMade - madeBefore

        let model = Model()
        model.text = ""
        let scene = try XCTUnwrap(UIApplication.shared.connectedScenes.compactMap { $0 as? UIWindowScene }.first)
        let window = UIWindow(windowScene: scene)
        window.frame = CGRect(x: 0, y: 0, width: 390, height: 700)
        window.isHidden = false
        self.window = window
        start = CACurrentMediaTime()
        let stack = UIHostingController(rootView: Stack(model: model, messages: [row]))
        window.rootViewController = stack
        stack.view.layoutIfNeeded()
        let stackMs = (CACurrentMediaTime() - start) * 1000
        turnMainRunLoop { textViews(stack.view) >= textViews(collection.collectionView) }
        let inStack = textViews(stack.view)

        print(String(format: "one row's first layout: collection %.1f ms, lazy stack %.1f ms; text views %d and %d",
                     collectionMs, stackMs, inCollection, inStack))
        XCTAssertGreaterThan(inStack, 0, "the row draws its text")
        XCTAssertEqual(inCollection, inStack, "the same text views in either container")
        XCTAssertEqual(graphs, 1, "one hosting graph for the row")
    }
}
