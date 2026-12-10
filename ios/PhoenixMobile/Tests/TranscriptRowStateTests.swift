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
            .environment(\.transcriptRowState, store))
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
}
