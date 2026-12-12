import SwiftUI
import XCTest

@testable import PhoenixMobile

/// Task 43012: an open conversation offers its earlier contexts above the live one,
/// loaded one at a time, without moving what the reader reads or counting as arrivals.
@MainActor
final class EarlierContextsTests: XCTestCase {
    private var window: UIWindow?

    override func tearDown() async throws {
        window?.isHidden = true
        window = nil
    }

    private static func message(_ id: String, _ sequence: Int, _ text: String) -> Message {
        try! JSONDecoder().decode(Message.self, from: Data(
            #"{"message_id":"\#(id)","sequence_id":\#(sequence),"message_type":"agent","content":[{"type":"text","text":"\#(text) long enough that it takes up more than a single line of the screen."}]}"#.utf8))
    }

    private static func segment(_ ordinal: Int, _ row: String, handoffTo next: String?) -> ProductConversationSegment {
        ProductConversationSegment(
            segment_ordinal: Int64(ordinal), transcript_row_id: row, slug: row, title: "Title \(row)",
            messages: (0..<3).map { message("\(row)-\($0)", $0, "Earlier \(row) \($0),") },
            handoff: next.map {
                .completed(predecessorTranscriptRowId: row, successorTranscriptRowId: $0,
                           continuationMessageId: "\(row)-2", acceptedSuccessorMessageId: "\($0)-0", summary: "Handed off from \(row).")
            })
    }

    private static let history = [
        segment(2, "live", handoffTo: nil),
        segment(0, "first", handoffTo: "second"),
        segment(1, "second", handoffTo: "live"),
    ]

    // MARK: - What is offered

    func testTheEarlierSegmentsAreThoseBeforeTheLiveRowInOrder() {
        let earlier = EarlierContexts.segments(before: "live", in: Self.history)
        XCTAssertEqual(earlier.map(\.transcript_row_id), ["first", "second"])
        XCTAssertEqual(EarlierContexts.segments(before: "unknown", in: Self.history), [], "no live row, nothing")
    }

    func testNumbersTotalsAndHandoffs() {
        var earlier = EarlierContexts(
            segments: EarlierContexts.segments(before: "live", in: Self.history), exist: true, loaded: 1, currentRowId: "live")
        XCTAssertEqual(earlier.total, 3)
        XCTAssertEqual(earlier.number(of: "second"), 2)
        XCTAssertEqual(earlier.number(of: "live"), 3)
        XCTAssertEqual(earlier.shown.map(\.transcript_row_id), ["second"], "the newest first")
        XCTAssertTrue(earlier.offersMore)
        XCTAssertEqual(earlier.handoff(into: "live")?.displaySummary, "Handed off from second.")
        XCTAssertEqual(earlier.handoff(into: "second")?.displaySummary, "Handed off from first.")
        XCTAssertNil(earlier.handoff(into: "first"))
        earlier.loaded = 2
        XCTAssertFalse(earlier.offersMore, "all shown")
        XCTAssertTrue(EarlierContexts(exist: true, currentRowId: "live").offersMore, "some exist, none read yet")
        XCTAssertFalse(EarlierContexts.none.offersMore)
    }

    // MARK: - The transcript

    @MainActor private struct Transcript {
        let controller: TranscriptCollectionController
        var view: UICollectionView { controller.collectionView }
        var messages: [Message]
        var earlier = EarlierContexts(exist: true, currentRowId: "live")

        func update() {
            controller.update(
                messages: messages, toolIndex: [:], streamingText: "", streamingRequestId: nil,
                environment: TranscriptRowEnvironment(values: EnvironmentValues(), model: nil),
                earlier: earlier)
        }

        func screenY(of row: TranscriptRow) -> CGFloat? {
            view.layoutIfNeeded()
            guard let item = controller.rowsForTesting.firstIndex(of: row) else { return nil }
            return view.cellForItem(at: IndexPath(item: item, section: 0)).map {
                $0.frame.minY - view.contentOffset.y - view.adjustedContentInset.top
            }
        }

        var endOffset: CGFloat { view.contentSize.height + view.adjustedContentInset.bottom - view.bounds.height }
        var atEnd: Bool { abs(view.contentOffset.y - endOffset) <= 1 }
    }

    private func transcript() throws -> Transcript {
        let scene = try XCTUnwrap(UIApplication.shared.connectedScenes.compactMap { $0 as? UIWindowScene }.first)
        let window = UIWindow(windowScene: scene)
        window.frame = CGRect(x: 0, y: 0, width: 390, height: 700)
        let controller = TranscriptCollectionController()
        window.rootViewController = controller
        window.isHidden = false
        self.window = window
        let transcript = Transcript(
            controller: controller, messages: (0..<40).map { Self.message("m\($0)", $0 + 1, "Message \($0),") })
        transcript.update()
        turnMainRunLoop { transcript.view.visibleCells.count > 1 && transcript.atEnd }
        var insets = transcript.view.adjustedContentInset
        var still = 0
        turnMainRunLoop {
            let now = transcript.view.adjustedContentInset
            still = now == insets ? still + 1 : 0
            insets = now
            return still >= 10 && transcript.atEnd
        }
        return transcript
    }

    private func load(_ transcript: inout Transcript, _ count: Int) {
        transcript.earlier.segments = EarlierContexts.segments(before: "live", in: Self.history)
        transcript.earlier.loaded = count
        transcript.update()
    }

    func testTheRowsAreTheLoadRowThenEachShownContextThenTheLive() throws {
        var transcript = try transcript()
        XCTAssertEqual(transcript.controller.rowsForTesting.first, .loadEarlier, "offered before any is read")
        load(&transcript, 1)
        let rows = transcript.controller.rowsForTesting
        XCTAssertEqual(Array(rows.prefix(6)), [
            .loadEarlier, .contextBoundary("second"),
            .earlierUnit("second-0"), .earlierUnit("second-1"), .earlierUnit("second-2"),
            .contextBoundary("live"),
        ])
        XCTAssertEqual(rows[6], .unit("m0"), "then the live context, unchanged")
        load(&transcript, 2)
        XCTAssertEqual(transcript.controller.rowsForTesting.first, .contextBoundary("first"), "all shown: no load row")
        transcript.earlier = .none
        transcript.update()
        XCTAssertEqual(transcript.controller.rowsForTesting.first, .unit("m0"), "a conversation not continued has none")
    }

    /// The reader reading in the middle: a context loaded above keeps the row they read
    /// where it is, and is not offered as new.
    func testLoadingAboveKeepsWhatIsReadAndIsNoArrival() throws {
        var transcript = try transcript()
        let view = transcript.view
        transcript.controller.scrollViewWillBeginDragging(view)
        for _ in 0..<10 {
            view.contentOffset.y -= 60
            transcript.controller.scrollViewDidScroll(view)
            view.layoutIfNeeded()
        }
        transcript.controller.scrollViewDidEndDragging(view, willDecelerate: false)
        turnMainRunLoop(atMost: 40) { false }
        XCTAssertEqual(transcript.controller.scroll.mode, .reading)
        let read = TranscriptRow.unit("m30")
        let before = try XCTUnwrap(transcript.screenY(of: read), "the row read is on screen")
        load(&transcript, 1)
        turnMainRunLoop(atMost: 40) { false }
        XCTAssertEqual(try XCTUnwrap(transcript.screenY(of: read)), before, accuracy: 1, "not moved")
        XCTAssertFalse(transcript.controller.placement.offersNew, "not offered as new")
        XCTAssertEqual(transcript.controller.scroll.mode, .reading)
    }

    /// At the end, a context loaded above leaves the view at the end.
    func testLoadingAtTheEndKeepsTheEnd() throws {
        var transcript = try transcript()
        load(&transcript, 1)
        XCTAssertTrue(turnMainRunLoop { transcript.atEnd }, "still at the end")
    }
}
