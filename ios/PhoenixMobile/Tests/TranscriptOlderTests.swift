import SwiftUI
import XCTest

@testable import PhoenixMobile

/// Older messages loaded above the first one: the reader keeps what they read, and they
/// are not new.
@MainActor
final class TranscriptOlderTests: XCTestCase {
    private static func message(_ index: Int) -> Message {
        try! JSONDecoder().decode(Message.self, from: Data(
            #"{"message_id":"m\#(index)","sequence_id":\#(index),"message_type":"agent","content":[{"type":"text","text":"Message \#(index), long enough to take more than one line of the screen when drawn here."}]}"#.utf8))
    }

    private func update(_ controller: TranscriptCollectionController, _ range: ClosedRange<Int>, older: OlderMessages) {
        controller.update(
            messages: range.map(Self.message), toolIndex: [:], streamingText: "", streamingRequestId: nil,
            environment: TranscriptRowEnvironment(values: EnvironmentValues(), model: nil), compact: true,
            older: older)
    }

    func testOlderMessagesKeepTheReadersPlaceAndAreNotNew() throws {
        let scene = try XCTUnwrap(UIApplication.shared.connectedScenes.compactMap { $0 as? UIWindowScene }.first)
        let window = UIWindow(windowScene: scene)
        window.frame = CGRect(x: 0, y: 0, width: 390, height: 700)
        let controller = TranscriptCollectionController()
        let follow = TranscriptFollowState()
        controller.follow = follow
        window.rootViewController = controller
        window.isHidden = false
        defer { window.isHidden = true }
        var loads = 0
        controller.update(
            messages: (50...99).map(Self.message), toolIndex: [:], streamingText: "", streamingRequestId: nil,
            environment: TranscriptRowEnvironment(values: EnvironmentValues(), model: nil), compact: true,
            older: OlderMessages(available: true), loadOlder: { loads += 1 })
        RunLoop.main.run(until: Date().addingTimeInterval(0.8))
        XCTAssertEqual(controller.rowsForTesting.first, .loadOlder)

        // The reader goes to the top, where the load row asks for more.
        let view = try XCTUnwrap(controller.collectionView)
        view.setContentOffset(CGPoint(x: 0, y: -view.adjustedContentInset.top), animated: false)
        RunLoop.main.run(until: Date().addingTimeInterval(0.8))
        XCTAssertGreaterThan(loads, 0, "reaching the load row loads")

        let read = try XCTUnwrap(controller.rowsForTesting.firstIndex(of: .unit("m50")))
        let path = IndexPath(item: read, section: 0)
        let before = try XCTUnwrap(view.layoutAttributesForItem(at: path)).frame.minY - view.contentOffset.y

        update(controller, 0...99, older: OlderMessages(available: false))
        RunLoop.main.run(until: Date().addingTimeInterval(0.8))
        let moved = try XCTUnwrap(controller.rowsForTesting.firstIndex(of: .unit("m50")))
        let after = try XCTUnwrap(view.layoutAttributesForItem(at: IndexPath(item: moved, section: 0))).frame.minY - view.contentOffset.y
        XCTAssertEqual(after, before, accuracy: 1, "the message read stays where it was")
        XCTAssertFalse(controller.rowsForTesting.contains(.loadOlder), "nothing older is left")
        XCTAssertFalse(follow.offersNew, "older messages are not new ones")
    }
}
