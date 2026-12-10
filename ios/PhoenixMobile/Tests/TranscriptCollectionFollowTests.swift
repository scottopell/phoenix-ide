import SwiftUI
import XCTest

@testable import PhoenixMobile

/// Following on the collection transcript (REQ-IOS-028, ADR-370), told by the scroll
/// view's delegate: the reader's gestures, not where the view is, decide.
@MainActor
final class TranscriptCollectionFollowTests: XCTestCase {
    private var window: UIWindow?

    override func tearDown() async throws {
        window?.isHidden = true
        window = nil
    }

    private static func message(_ index: Int, _ text: String = "long enough that it takes up more than a single line of the screen.") -> Message {
        try! JSONDecoder().decode(Message.self, from: Data(
            #"{"message_id":"f\#(index)","sequence_id":\#(index + 1),"message_type":"agent","content":[{"type":"text","text":"Message \#(index), \#(text)"}]}"#.utf8))
    }

    @MainActor private struct Transcript {
        let controller: TranscriptCollectionController
        var view: UICollectionView { controller.collectionView }
        var messages: [Message]
        var reply = ""
        var request = "r"
        var start: Int64?

        func update() {
            controller.update(
                messages: messages, toolIndex: [:], streamingText: reply, streamingRequestId: reply.isEmpty ? nil : request,
                environment: TranscriptRowEnvironment(values: EnvironmentValues(), model: nil), streamStartSequence: start)
        }

        /// A row in the middle of the view and where it is below the view's safe top, which
        /// the window's safe area can move after the view is first laid out.
        func readRow() -> (item: Int, y: CGFloat)? {
            let middle = view.contentOffset.y + view.bounds.height / 2
            guard let cell = view.visibleCells.min(by: { abs($0.frame.midY - middle) < abs($1.frame.midY - middle) }),
                  let path = view.indexPath(for: cell) else { return nil }
            return (path.item, cell.frame.minY - view.contentOffset.y - view.adjustedContentInset.top)
        }

        /// Where row `item` is on screen, if drawn.
        func screenY(_ item: Int) -> CGFloat? {
            view.layoutIfNeeded()
            return view.cellForItem(at: IndexPath(item: item, section: 0)).map {
                $0.frame.minY - view.contentOffset.y - view.adjustedContentInset.top
            }
        }

        var endOffset: CGFloat { view.contentSize.height + view.adjustedContentInset.bottom - view.bounds.height }
        var atEnd: Bool { abs(view.contentOffset.y - endOffset) <= 1 }
    }

    private func transcript(_ count: Int = 40, reply: String = "The reply starts here.") throws -> Transcript {
        let scene = try XCTUnwrap(UIApplication.shared.connectedScenes.compactMap { $0 as? UIWindowScene }.first)
        let window = UIWindow(windowScene: scene)
        window.frame = CGRect(x: 0, y: 0, width: 390, height: 700)
        let controller = TranscriptCollectionController()
        window.rootViewController = controller
        window.isHidden = false
        self.window = window
        var transcript = Transcript(controller: controller, messages: (0..<count).map { Self.message($0) })
        transcript.reply = reply
        transcript.update()
        turnMainRunLoop { transcript.view.visibleCells.count > 1 && transcript.atEnd }
        // The window's safe area arrives after its first layout: wait until the insets hold,
        // as they do in the app before a reader touches the transcript.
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

    /// The reader drags by `distance` points toward the start (negative: toward the end)
    /// and lets go.
    private func drag(_ transcript: Transcript, by distance: CGFloat) {
        let view = transcript.view
        transcript.controller.scrollViewWillBeginDragging(view)
        for _ in 0..<10 {
            view.contentOffset.y -= distance / 10
            transcript.controller.scrollViewDidScroll(view)
            view.layoutIfNeeded()
        }
        transcript.controller.scrollViewDidEndDragging(view, willDecelerate: false)
        // The rows the drag brought into view are sized: let that layout finish.
        var last = transcript.readRow()
        turnMainRunLoop(atMost: 100) {
            let now = transcript.readRow()
            defer { last = now }
            return now?.item == last?.item && now?.y == last?.y && now != nil
        }
    }

    private func grow(_ transcript: inout Transcript, lines: Int = 3) {
        for line in 0..<lines { transcript.reply += "\n\nA line \(line) of the reply, long enough to wrap onto a second line here." }
        transcript.update()
    }

    func testAGrowingReplyIsFollowed() throws {
        var transcript = try transcript()
        grow(&transcript)
        XCTAssertTrue(turnMainRunLoop { transcript.atEnd }, "followed as it grows")
    }

    func testAReaderWhoDragsBackReadsAndIsNotMoved() throws {
        var transcript = try transcript()
        drag(transcript, by: 300)
        XCTAssertEqual(transcript.controller.scroll.mode, .reading)
        let read = try XCTUnwrap(transcript.readRow())
        grow(&transcript)
        turnMainRunLoop(atMost: 50) { false }
        XCTAssertEqual(try XCTUnwrap(transcript.screenY(read.item)), read.y, accuracy: 1, "not moved while reading")
    }

    func testBackAtTheTailTheReaderFollowsAgain() throws {
        var transcript = try transcript()
        drag(transcript, by: 300)
        drag(transcript, by: transcript.view.contentOffset.y - transcript.endOffset)
        XCTAssertEqual(transcript.controller.scroll.mode, .following)
        grow(&transcript)
        XCTAssertTrue(turnMainRunLoop { transcript.atEnd }, "followed again")
    }

    func testWhatArrivesWhileReadingIsOfferedAndTheOfferShowsIt() throws {
        var transcript = try transcript()
        drag(transcript, by: 300)
        let read = try XCTUnwrap(transcript.readRow())
        transcript.messages.append(Self.message(100))
        transcript.reply = ""
        transcript.update()
        XCTAssertTrue(transcript.controller.follow.offersNew, "offered")
        turnMainRunLoop(atMost: 50) { false }
        XCTAssertEqual(try XCTUnwrap(transcript.screenY(read.item)), read.y, accuracy: 1, "nothing moved")
        transcript.controller.follow.showNew()
        XCTAssertTrue(turnMainRunLoop { transcript.atEnd }, "the offer shows the end")
        XCTAssertFalse(transcript.controller.follow.offersNew, "and goes")
        XCTAssertEqual(transcript.controller.scroll.mode, .following)
    }

    /// What arrived during the reply is drawn below it; taller than half the view, the
    /// reply's end is followed above it, not the transcript's end.
    func testAboveATallBelowTheReplysEndIsFollowed() throws {
        var transcript = try transcript()
        transcript.start = Int64(transcript.messages.count)
        transcript.messages += (200..<215).map { Self.message($0) }
        transcript.update()
        // The opening ends with the reader's first touch; the transcript's end is not the tail.
        drag(transcript, by: 0)
        grow(&transcript, lines: 6)
        let view = transcript.view
        func replyEndBelow() -> CGFloat? {
            guard let cell = view.visibleCells.first(where: { cell in
                guard let path = view.indexPath(for: cell) else { return false }
                return path.item == transcript.messages.count - 15
            }) else { return nil }
            return cell.frame.maxY - (view.contentOffset.y + view.bounds.height - view.adjustedContentInset.bottom)
        }
        XCTAssertTrue(turnMainRunLoop { (replyEndBelow().map { abs($0) <= 20 }) ?? false },
                      "the reply's end at the bottom edge: \(String(describing: replyEndBelow()))")
        XCTAssertFalse(transcript.atEnd, "not the transcript's end")
    }

    /// "New messages" is the reader's own request: it shows the end also under VoiceOver,
    /// which only stops what arrives from moving the view.
    func testNewMessagesShowsTheEndUnderVoiceOver() throws {
        ConversationTranscriptView.Seen.voiceOverRunningForTesting = true
        defer { ConversationTranscriptView.Seen.voiceOverRunningForTesting = nil }
        var transcript = try transcript()
        drag(transcript, by: 300)
        transcript.messages.append(Self.message(100))
        transcript.update()
        XCTAssertTrue(transcript.controller.follow.offersNew, "offered")
        transcript.controller.follow.showNew()
        XCTAssertTrue(turnMainRunLoop { transcript.atEnd }, "shown")
    }

    /// A reply that starts while the reader reads is offered, as a message is.
    func testAReplyThatStartsWhileReadingIsOffered() throws {
        var transcript = try transcript(reply: "")
        drag(transcript, by: 300)
        XCTAssertFalse(transcript.controller.follow.offersNew)
        transcript.reply = "The first words of a reply."
        transcript.update()
        XCTAssertTrue(transcript.controller.follow.offersNew, "offered")
    }

    /// Let go near the tail with nothing laid out meanwhile: the reader's place is kept,
    /// not snapped back to the end.
    func testLettingGoNearTheTailKeepsThePlace() throws {
        let transcript = try transcript()
        drag(transcript, by: 50)
        XCTAssertEqual(transcript.controller.scroll.mode, .following, "near the tail")
        let read = try XCTUnwrap(transcript.readRow())
        turnMainRunLoop(atMost: 30) { false }
        XCTAssertEqual(try XCTUnwrap(transcript.screenY(read.item)), read.y, accuracy: 1, "kept where it was let go")
        XCTAssertFalse(transcript.atEnd)
    }

    /// At another text size, rows are sized again and the end is kept in view.
    func testATextSizeChangeKeepsTheEndInView() throws {
        var transcript = try transcript()
        grow(&transcript)
        XCTAssertTrue(turnMainRunLoop { transcript.atEnd }, "followed")
        let content = transcript.view.contentSize.height
        transcript.controller.traitOverrides.preferredContentSizeCategory = .accessibilityExtraLarge
        XCTAssertTrue(turnMainRunLoop { transcript.view.contentSize.height > content + 100 }, "sized again")
        // Until the rows are sized: the content's height unchanged for ten turns.
        var last = transcript.view.contentSize.height
        var still = 0
        turnMainRunLoop {
            let now = transcript.view.contentSize.height
            still = abs(now - last) < 0.5 ? still + 1 : 0
            last = now
            return still >= 10
        }
        // As they are sized, not later when something else happens to follow.
        XCTAssertTrue(turnMainRunLoop(atMost: 5) { transcript.atEnd },
                      "still at the end: offset \(transcript.view.contentOffset.y), end \(transcript.endOffset)")
    }

    /// A parse of the reply that lands after the view was placed for another reason (here
    /// the view's size) is growth of the reply, and is followed.
    func testAParseThatLandsAfterAPlacementIsFollowed() throws {
        var transcript = try transcript()
        grow(&transcript)
        XCTAssertTrue(turnMainRunLoop { transcript.atEnd })
        // Two quick tokens: the second parse waits for the stream's next turn.
        grow(&transcript, lines: 1)
        grow(&transcript, lines: 4)
        // Placed again by a smaller view before that parse is drawn.
        window?.frame.size.height -= 40
        window?.layoutIfNeeded()
        transcript.view.layoutIfNeeded()
        let placed = transcript.view.contentSize.height
        XCTAssertTrue(turnMainRunLoop { transcript.view.contentSize.height > placed + 50 }, "the waiting parse is drawn")
        // Followed as it is drawn, not later when something else happens to follow.
        XCTAssertTrue(turnMainRunLoop(atMost: 5) { transcript.atEnd },
                      "the parse that landed later is followed: offset \(transcript.view.contentOffset.y), end \(transcript.endOffset)")
    }

    /// Turns until the content's height has held for ten turns: the rows are sized.
    private func untilSized(_ transcript: Transcript) {
        var last = transcript.view.contentSize.height
        var still = 0
        turnMainRunLoop {
            let now = transcript.view.contentSize.height
            still = abs(now - last) < 0.5 ? still + 1 : 0
            last = now
            return still >= 10
        }
    }

    /// "New messages" shows the end of a long message that arrived off screen, once its
    /// row is sized, not where its estimate ended.
    func testNewMessagesShowsTheEndOfALongMessage() throws {
        var transcript = try transcript()
        drag(transcript, by: 1_500)
        transcript.messages.append(Self.message(100, String(repeating: "A long message that wraps onto many lines. ", count: 60)))
        transcript.reply = ""
        transcript.update()
        XCTAssertTrue(transcript.controller.follow.offersNew)
        transcript.controller.follow.showNew()
        untilSized(transcript)
        XCTAssertTrue(turnMainRunLoop(atMost: 5) { transcript.atEnd },
                      "the end: offset \(transcript.view.contentOffset.y), end \(transcript.endOffset)")
    }

    /// Pulled past the bottom and let go: a bounce, not the reader leaving the tail.
    func testPullingPastTheBottomKeepsFollowing() throws {
        let transcript = try transcript()
        drag(transcript, by: -150)
        XCTAssertEqual(transcript.controller.scroll.mode, .following)
    }

    /// A parse that left the reply's height as it was, then a disclosure the reader opens:
    /// the opening moves nothing.
    func testADisclosureOpenedAfterAParseMovesNothing() throws {
        let body = String(repeating: "A long body that is hidden at first. ", count: 30)
        let source = "Start.\n\n<details><summary>S</summary>\n\n\(body)\n\n</details>"
        var transcript = try transcript(reply: source)
        grow(&transcript)
        untilSized(transcript)
        // The same height: a few letters on the last line.
        transcript.reply += " ok"
        transcript.update()
        untilSized(transcript)
        // Followed at the end, and nothing touched: the reader taps the disclosure.
        let place = transcript.view.contentOffset.y
        let content = MarkdownContent(ordinal: 0, document: MarkdownParser.parse(transcript.reply))
        guard let summary = content.rows.first(where: { if case .summary = $0.kind { true } else { false } }) else {
            return XCTFail("a summary")
        }
        let key = MarkdownExpansion.key(summary, messageID: MarkdownExpansion.streamingID(transcript.request))
        MarkdownExpansion.shared.set(key, open: true)
        defer { MarkdownExpansion.shared.set(key, open: false) }
        untilSized(transcript)
        XCTAssertEqual(transcript.view.contentOffset.y, place, accuracy: 2, "the opening moved nothing")
    }

    /// Another reply ends what the one before latched: a short message below the new
    /// reply is kept in view with it.
    func testAnotherReplyStartsOverWithWhatIsBelowIt() throws {
        var transcript = try transcript()
        transcript.start = Int64(transcript.messages.count)
        transcript.messages += (200..<215).map { Self.message($0) }
        transcript.update()
        drag(transcript, by: 0)
        grow(&transcript, lines: 6)
        XCTAssertTrue(turnMainRunLoop { !transcript.atEnd }, "the first reply's end is followed, above what is below it")
        // The next reply, straight after: what arrived is above it now, and one short
        // message arrives below it.
        transcript.request = "r2"
        transcript.reply = "The next reply."
        // Started after all that is drawn: only what arrives now is below it.
        transcript.start = 300
        transcript.messages.append(Self.message(300, "short"))
        transcript.update()
        for _ in 0..<3 { grow(&transcript, lines: 2) }
        untilSized(transcript)
        XCTAssertTrue(turnMainRunLoop(atMost: 5) { transcript.atEnd }, "the short message below is in view")
    }
}
