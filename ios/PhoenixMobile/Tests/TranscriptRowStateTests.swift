import SwiftUI
import XCTest

@testable import PhoenixMobile

/// What a reader opens in a transcript row is kept by the transcript's `TranscriptRowState`,
/// not by the view: a row drawn again by a new hosting view, as a container does for a row
/// that left the screen, is still open, and only the part that was opened is.
@MainActor
final class TranscriptRowStateTests: XCTestCase {
    private var window: UIWindow?

    override func tearDown() async throws {
        window?.isHidden = true
        window = nil
    }

    private struct Probe: View {
        @RowOpen("part") var open: Bool
        let opens: Bool
        let seen: (Bool) -> Void

        var body: some View {
            Text(open ? "open" : "closed")
                .onAppear { if opens { open = true } }
                .onChange(of: open, initial: true) { seen(open) }
        }
    }

    /// Draws a probe in a fresh hosting controller and returns whether it was open last.
    private func draw(_ store: TranscriptRowState, scope: String, opens: Bool = false) throws -> Bool? {
        var last: Bool?
        let scene = try XCTUnwrap(UIApplication.shared.connectedScenes.compactMap { $0 as? UIWindowScene }.first)
        let window = UIWindow(windowScene: scene)
        window.frame = CGRect(x: 0, y: 0, width: 390, height: 200)
        window.rootViewController = UIHostingController(rootView: Probe(opens: opens) { last = $0 }
            .rowScope(scope)
            .environment(store))
        window.isHidden = false
        self.window = window
        RunLoop.main.run(until: Date().addingTimeInterval(0.3))
        window.isHidden = true
        self.window = nil
        return last
    }

    func testARowDrawnAgainIsStillOpen() throws {
        let store = TranscriptRowState()
        XCTAssertEqual(try draw(store, scope: "m1/use:a", opens: true), true, "opened")
        XCTAssertEqual(try draw(store, scope: "m1/use:a"), true, "drawn again by a new view, still open")
    }

    func testOnlyThePartThatWasOpenedIsOpen() throws {
        let store = TranscriptRowState()
        _ = try draw(store, scope: "m1/use:a", opens: true)
        XCTAssertEqual(try draw(store, scope: "m1/use:b"), false, "another call in the same message")
        XCTAssertEqual(try draw(store, scope: "m2/use:a"), false, "the same call id in another message")
        XCTAssertEqual(try draw(TranscriptRowState(), scope: "m1/use:a"), false, "another transcript")
    }

    private struct LocalProbe: View {
        @RowLocal var count = 0
        let bumps: Bool
        let seen: (Int) -> Void

        var body: some View {
            let _ = seen(count)
            Text("\(count)")
                .onAppear { if bumps { count += 1 } }
        }
    }

    /// A row in a hosting controller that keeps its views when given another row.
    private struct LocalRow: View {
        let scope: String
        let bumps: Bool
        let seen: (Int) -> Void

        var body: some View {
            LocalProbe(bumps: bumps, seen: seen).rowScope(scope)
        }
    }

    /// One hosting controller given one row and then another, as a reused cell is: the
    /// view and its state are kept, and the second row does not see the first one's state.
    func testRowLocalStateIsNotCarriedToAnotherRow() throws {
        var last: Int?
        func probe(_ scope: String, bumps: Bool) -> LocalRow {
            LocalRow(scope: scope, bumps: bumps) { last = $0 }
        }
        let scene = try XCTUnwrap(UIApplication.shared.connectedScenes.compactMap { $0 as? UIWindowScene }.first)
        let window = UIWindow(windowScene: scene)
        window.frame = CGRect(x: 0, y: 0, width: 390, height: 200)
        let hosting = UIHostingController(rootView: probe("m1", bumps: true))
        window.rootViewController = hosting
        window.isHidden = false
        self.window = window
        RunLoop.main.run(until: Date().addingTimeInterval(0.3))
        XCTAssertEqual(last, 1, "the first row's state")
        hosting.rootView = probe("m2", bumps: false)
        RunLoop.main.run(until: Date().addingTimeInterval(0.3))
        XCTAssertEqual(last, 0, "the same view drawing another row starts from its initial value")
    }
}
