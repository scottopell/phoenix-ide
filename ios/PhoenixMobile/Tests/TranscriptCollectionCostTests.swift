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
}
