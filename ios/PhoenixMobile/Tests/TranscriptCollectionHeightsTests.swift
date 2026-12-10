import SwiftUI
import XCTest

@testable import PhoenixMobile

/// The collection transcript (ADR-370) keeps a height only for a row it still draws.
@MainActor
final class TranscriptCollectionHeightsTests: XCTestCase {
    private var window: UIWindow?

    override func tearDown() async throws {
        window?.isHidden = true
        window = nil
    }

    private static func message(_ index: Int) -> Message {
        try! JSONDecoder().decode(Message.self, from: Data(
            #"{"message_id":"h\#(index)","sequence_id":\#(index + 1),"message_type":"agent","content":[{"type":"text","text":"Message \#(index), long enough that it takes up more than a single line of the screen."}]}"#.utf8))
    }

    func testARowThatLeavesTheTranscriptLeavesNoHeight() throws {
        let scene = try XCTUnwrap(UIApplication.shared.connectedScenes.compactMap { $0 as? UIWindowScene }.first)
        let window = UIWindow(windowScene: scene)
        window.frame = CGRect(x: 0, y: 0, width: 390, height: 700)
        let controller = TranscriptCollectionController()
        window.rootViewController = controller
        window.isHidden = false
        self.window = window
        let environment = TranscriptRowEnvironment(values: EnvironmentValues(), model: nil)
        controller.update(messages: (0..<30).map(Self.message), toolIndex: [:], streamingText: "a reply",
                          streamingRequestId: "r", environment: environment)
        turnMainRunLoop { controller.rowsWithHeights.contains(.streaming) && controller.rowsWithHeights.contains(.unit("h29")) }
        XCTAssertTrue(controller.rowsWithHeights.contains(.streaming), "the streaming row was sized")
        XCTAssertTrue(controller.rowsWithHeights.contains(.unit("h29")), "the last message was sized")

        let kept = (20..<25).map(Self.message)
        controller.update(messages: kept, toolIndex: [:], streamingText: "", streamingRequestId: nil, environment: environment)
        let drawn = Set(kept.map { TranscriptRow.unit($0.message_id) })
        turnMainRunLoop { controller.rowsWithHeights.isSubset(of: drawn) && !controller.rowsWithHeights.isEmpty }
        XCTAssertTrue(controller.rowsWithHeights.isSubset(of: drawn),
                      "heights only for rows still drawn: \(controller.rowsWithHeights.subtracting(drawn))")
    }
}
