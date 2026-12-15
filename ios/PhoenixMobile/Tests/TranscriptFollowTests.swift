import SwiftUI
import XCTest

@testable import PhoenixMobile

/// Where the transcript is while a reply arrives (REQ-IOS-028).
@MainActor
final class TranscriptFollowTests: XCTestCase {
    @Observable
    final class Model {
        var text: String
        var height: CGFloat = 500
        /// Messages that arrived after the first 30.
        var arrived = 0
        /// Messages that arrived after the reply started, without ending it.
        var duringReply: [Message] = []
        var startedAfter: Int64?
        /// The reply's own message, once it ended.
        var finished: [Message] = []
        init(_ text: String) { self.text = text }
    }

    private static func message(_ index: Int) -> Message {
        try! JSONDecoder().decode(Message.self, from: Data(
            #"{"message_id":"f\#(index)","sequence_id":\#(index + 1),"message_type":"agent","content":[{"type":"text","text":"Message \#(index), long enough that it takes up more than a single line of the screen."}]}"#.utf8))
    }

    private struct Screen: View {
        let model: Model
        let messages: [Message]
        let session: ConversationSession?
        var body: some View {
            ConversationTranscriptView(
                messages: messages + (0..<model.arrived).map { TranscriptFollowTests.message(30 + $0) } + model.finished
                    + model.duringReply,
                toolIndex: [:], streamingText: model.text,
                streamingRequestId: "follow", outboxSession: session,
                streamStartSequence: model.startedAfter)
                .frame(width: 390, height: model.height)
                .frame(height: 600, alignment: .top)
        }
    }

    private var window: UIWindow?

    private func settle(_ seconds: TimeInterval = 0.4) {
        RunLoop.main.run(until: Date().addingTimeInterval(seconds))
        window?.rootViewController?.view.layoutIfNeeded()
    }

    private func transcript(_ model: Model, _ session: ConversationSession? = nil) throws -> UIScrollView {
        let messages = try (0..<30).map { index in
            try JSONDecoder().decode(Message.self, from: Data(
                #"{"message_id":"f\#(index)","sequence_id":\#(index + 1),"message_type":"agent","content":[{"type":"text","text":"Message \#(index), long enough that it takes up more than a single line of the screen."}]}"#.utf8))
        }
        let scene = try XCTUnwrap(UIApplication.shared.connectedScenes.compactMap { $0 as? UIWindowScene }.first)
        let window = UIWindow(windowScene: scene)
        window.frame = CGRect(x: 0, y: 0, width: 390, height: 600)
        window.rootViewController = UIHostingController(rootView: Screen(model: model, messages: messages, session: session))
        window.isHidden = false
        self.window = window
        settle(0.8)
        func all(_ view: UIView) -> [UIView] { [view] + view.subviews.flatMap { all($0) } }
        return try XCTUnwrap(all(window).compactMap { $0 as? UIScrollView }
            .filter { !($0 is UITextView) }.max { $0.contentSize.height < $1.contentSize.height })
    }

    /// How far the streaming text's end is below the transcript's edge, once it is drawn.
    private func below(_ view: UIScrollView) throws -> CGFloat {
        try XCTUnwrap(replyEndBelow(view), "the reply's text is drawn")
    }

    /// The reply's text view, if drawn.
    private func replyText(_ view: UIScrollView) -> UITextView? {
        func all(_ view: UIView) -> [UIView] { [view] + view.subviews.flatMap { all($0) } }
        // On screen: a container may keep a row it reuses, hidden.
        func shown(_ view: UIView) -> Bool {
            var next: UIView? = view
            while let each = next {
                if each.isHidden || each.alpha == 0 { return false }
                next = each.superview
            }
            return true
        }
        let replies = all(view).compactMap { $0 as? UITextView }.filter {
            $0.window != nil && ($0.text.hasPrefix("Start.") || $0.text.hasPrefix("The first words"))
        }
        // One on screen first: a reused cell may hold an earlier reply's text, hidden.
        return replies.first(where: shown) ?? replies.first
    }

    /// How far the reply's text ends below the transcript's edge, if it is drawn.
    private func replyEndBelow(_ view: UIScrollView) -> CGFloat? {
        replyText(view).map { $0.convert($0.bounds, to: view).maxY - view.bounds.maxY }
    }

    /// Turns the run loop until the transcript has laid out what it was given: the reply's
    /// text shows `words`, and the offset and content height held for three turns.
    private func settled(_ view: UIScrollView, showing words: String? = nil) {
        var last: CGPoint?
        var still = 0
        let done = turnMainRunLoop(atMost: 1000) {
            if let words, !(replyText(view)?.text.contains(words) ?? false) {
                still = 0
                return false
            }
            let now = CGPoint(x: view.contentOffset.y, y: view.contentSize.height)
            still = last.map { abs($0.x - now.x) < 0.5 && abs($0.y - now.y) < 0.5 } == true ? still + 1 : 0
            last = now
            return still >= 3
        }
        XCTAssertTrue(done, "the transcript settled")
    }

    /// The reader moves the transcript, as with a finger; where it stops is decided once
    /// the run loop has run. On the collection, the gesture is told by the scroll view's
    /// delegate, as UIKit tells it.
    private func read(_ move: () -> Void) {
        guard let controller = TranscriptCollectionController.current, let view = controller.collectionView else {
            return XCTFail("the transcript is drawn")
        }
        controller.scrollViewWillBeginDragging(view)
        move()
        controller.scrollViewDidScroll(view)
        controller.scrollViewDidEndDragging(view, willDecelerate: false)
    }

    /// The reply grows `times` times. With `view`, each growth is waited for until it is
    /// drawn and the transcript is still; without, for a quarter second.
    private func grow(_ model: Model, _ times: Int = 6, in view: UIScrollView? = nil) {
        for index in 0..<times {
            let words = "number \(index), and wrap onto another line"
            model.text += " more words that arrive, " + words
            if let view {
                // The reply's text may show the end of an earlier growth with the same
                // words: the count of them says this one is drawn.
                let count = model.text.components(separatedBy: words).count - 1
                var last: CGPoint?
                var still = 0
                let done = turnMainRunLoop(atMost: 1000) {
                    guard let text = replyText(view)?.text, text.components(separatedBy: words).count - 1 >= count else {
                        still = 0
                        return false
                    }
                    let now = CGPoint(x: view.contentOffset.y, y: view.contentSize.height)
                    still = last.map { abs($0.x - now.x) < 0.5 && abs($0.y - now.y) < 0.5 } == true ? still + 1 : 0
                    last = now
                    return still >= 3
                }
                XCTAssertTrue(done, "growth \(index) is drawn and the transcript is still")
            } else {
                settle(0.25)
            }
        }
    }

    /// A drag on the transcript into the keyboard puts it away, as Messages does.
    func testTheTranscriptPutsTheKeyboardAwayInteractively() throws {
        let view = try transcript(Model("Start."))
        XCTAssertTrue([.interactive, .interactiveWithAccessory].contains(view.keyboardDismissMode), "\(view.keyboardDismissMode.rawValue)")
    }

    /// With VoiceOver, its reader moves the transcript without a gesture, which does not
    /// stop the follow: so what arrives is not shown by moving there, and the reader is
    /// not taken back.
    func testWithVoiceOverAMoveWithoutAGestureIsNotTakenBack() throws {
        ConversationTranscriptView.Seen.voiceOverRunningForTesting = true
        defer { ConversationTranscriptView.Seen.voiceOverRunningForTesting = nil }
        let model = Model("Start.")
        let view = try transcript(model)
        grow(model, 3)
        view.contentOffset.y -= 300
        settle()
        let place = view.contentOffset.y
        grow(model)
        XCTAssertEqual(view.contentOffset.y, place, accuracy: 2, "a reply that grows")
        model.arrived += 1
        settle()
        XCTAssertEqual(view.contentOffset.y, place, accuracy: 2, "a message that arrives")
    }

    func testAtTheBottomItFollowsWhatArrives() throws {
        let model = Model("Start.")
        let view = try transcript(model)
        XCTAssertLessThan(try below(view), 1)
        grow(model)
        XCTAssertLessThan(try below(view), 1)
    }

    func testAReplyThatStartsIsShown() throws {
        let model = Model("")
        let view = try transcript(model)
        model.text = "The first words of a reply."
        settle()
        XCTAssertLessThan(try below(view), 1)
        grow(model)
        XCTAssertLessThan(try below(view), 1)
    }

    func testAReaderFarUpIsNotMoved() throws {
        let model = Model("Start.")
        let view = try transcript(model)
        for up in [400, 900, 1_500] as [CGFloat] {
            read { view.contentOffset.y = max(0, view.contentOffset.y - up) }
            settle()
            // A container that draws only rows near the view has not drawn the reply at all.
            if let below = replyEndBelow(view) { XCTAssertGreaterThan(below, 200, "at \(up)") }
            let place = view.contentOffset.y
            grow(model, 3)
            XCTAssertEqual(view.contentOffset.y, place, accuracy: 2, "at \(up)")
        }
    }

    /// A message's text in the middle of the view, and where it is in the view. A
    /// container may change the offset to keep what is shown in place, as rows above are
    /// sized: what is read is the text, not the offset.
    private func readText(_ view: UIScrollView) -> (text: String, y: CGFloat)? {
        func all(_ view: UIView) -> [UIView] { [view] + view.subviews.flatMap { all($0) } }
        let middle = view.bounds.midY
        let texts = all(view).compactMap { $0 as? UITextView }.filter { $0.window != nil && $0.text.hasPrefix("Message ") }
        guard let text = texts.min(by: { abs($0.convert($0.bounds, to: view).midY - middle) < abs($1.convert($1.bounds, to: view).midY - middle) })
        else { return nil }
        return (text.text, text.convert(text.bounds, to: view).minY - view.bounds.minY)
    }

    private func y(of text: String, in view: UIScrollView) -> CGFloat? {
        func all(_ view: UIView) -> [UIView] { [view] + view.subviews.flatMap { all($0) } }
        return all(view).compactMap { $0 as? UITextView }.first { $0.window != nil && $0.text == text }
            .map { $0.convert($0.bounds, to: view).minY - view.bounds.minY }
    }

    func testABubbleThatComesBackIntoViewMovesNothing() throws {
        let model = Model("Start.")
        let view = try transcript(model)
        grow(model, 12)
        let bottom = view.contentOffset.y
        read { view.contentOffset.y = 0 }
        settle()
        model.text += " and a few more words that arrive meanwhile, over several lines of the bubble"
        settle()
        var read: (text: String, y: CGFloat)?
        self.read {
            view.contentOffset.y = bottom - 250
            view.layoutIfNeeded()
            read = readText(view)
        }
        settle()
        let shown = try XCTUnwrap(read, "a message is in view")
        XCTAssertEqual(try XCTUnwrap(y(of: shown.text, in: view)), shown.y, accuracy: 2, "what is read stays where it is")
    }

    func testAReaderInsideALongReplyIsNotMoved() throws {
        let model = Model("Start.")
        let view = try transcript(model)
        grow(model, 12)
        read { view.contentOffset.y -= 200 }
        settle()
        let place = view.contentOffset.y
        grow(model, 4)
        XCTAssertEqual(view.contentOffset.y, place, accuracy: 2)
    }

    /// A reply that ends leaves a reader inside it where they were: its own message takes
    /// the streaming row's place.
    func testAReplyThatEndsLeavesAReaderInsideItInPlace() throws {
        let model = Model("Start.")
        let view = try transcript(model)
        grow(model, 30)
        read { view.contentOffset.y -= 150 }
        settle()
        let before = try XCTUnwrap(replyText(view)).convert(try XCTUnwrap(replyText(view)).bounds, to: view).minY
            - view.contentOffset.y
        let text = model.text
        model.finished = [try JSONDecoder().decode(Message.self, from: Data(
            #"{"message_id":"reply","sequence_id":100,"message_type":"agent","content":[{"type":"text","text":"\#(text)"}]}"#.utf8))]
        model.text = ""
        settle(0.8)
        let reply = try XCTUnwrap(replyText(view), "the reply's message is drawn")
        let after = reply.convert(reply.bounds, to: view).minY - view.contentOffset.y
        XCTAssertEqual(after, before, accuracy: 2, "the reply's text did not move")
    }

    /// A reader far above the reply keeps what they read when it ends, though a message
    /// that arrived during it moves above it.
    func testAReplyThatEndsLeavesAReaderFarAboveInPlace() throws {
        let model = Model("Start.")
        let view = try transcript(model)
        grow(model, 30)
        model.startedAfter = 30
        model.duringReply = [try JSONDecoder().decode(Message.self, from: Data(
            #"{"message_id":"other","sequence_id":90,"message_type":"user","content":{"text":"Sent from another device, long enough to take a line or two of the screen when it is drawn."}}"#.utf8))]
        settle()
        read { view.contentOffset.y = 200 }
        settle()
        let place = view.contentOffset.y
        let text = model.text
        model.finished = [try JSONDecoder().decode(Message.self, from: Data(
            #"{"message_id":"reply","sequence_id":100,"message_type":"agent","content":[{"type":"text","text":"\#(text)"}]}"#.utf8))]
        model.text = ""
        settle(0.8)
        XCTAssertEqual(view.contentOffset.y, place, accuracy: 2, "the history being read did not move")
    }

    func testAReaderWhoReturnsToTheBottomIsFollowedAgain() throws {
        let model = Model("Start.")
        let view = try transcript(model)
        read { view.contentOffset.y -= 1_500 }
        settle()
        for _ in 0..<40 where replyEndBelow(view).map({ $0 > 0 }) ?? true {
            let step = min(replyEndBelow(view) ?? 200, 200)
            read { view.contentOffset.y += step }
            settle(0.05)
        }
        settle()
        XCTAssertLessThan(try below(view), 1)
        grow(model)
        XCTAssertLessThan(try below(view), 1)
    }

    /// It grows downwards from where the user tapped. At the very bottom the scroll
    /// view keeps the bottom in view by itself, so this is a little above.
    func testOpeningADisclosureNearTheBottomMovesNothing() throws {
        let body = String(repeating: "A long body that is hidden at first. ", count: 30)
        let source = "Start.\n\n<details><summary>S</summary>\n\n\(body)\n\n</details>"
        let content = MarkdownContent(ordinal: 0, document: MarkdownParser.parse(source))
        guard case .summary = content.rows[1].kind else { return XCTFail("summary") }
        let view = try transcript(Model(source))
        read { view.contentOffset.y -= 60 }
        settle()
        let place = view.contentOffset.y
        let key = MarkdownExpansion.key(
            content.rows[1], messageID: MarkdownExpansion.streamingID("follow"))
        MarkdownExpansion.shared.set(key, open: true)
        settle()
        XCTAssertEqual(view.contentOffset.y, place, accuracy: 2)
        XCTAssertGreaterThan(view.contentSize.height, view.bounds.maxY + 300, "it did open")
        MarkdownExpansion.shared.set(key, open: false)
    }

    // MARK: - Queued messages

    private func session() -> ConversationSession {
        DiskStore.baseDirectory = FileManager.default.temporaryDirectory
            .appendingPathComponent("phoenix-follow-\(UUID().uuidString)")
        return ConversationSession(
            conversationId: "c-follow",
            api: PhoenixAPI(
                baseURL: URL(string: "https://phoenix.invalid")!, password: nil, allowSelfSigned: false)!,
            connectivity: ConnectivityMonitor())
    }

    private func queue(_ session: ConversationSession, _ count: Int, _ name: String = "queued") async {
        for index in 0..<count { _ = await session.outbox.enqueue(text: "\(name) \(index)") }
    }

    func testWhatWasJustSentIsShownAlsoFarUp() async throws {
        let session = session()
        // Few enough that the reply is still on screen at the bottom, where it is drawn.
        await queue(session, 3)
        let view = try transcript(Model("Start."), session)
        read { view.contentOffset.y -= 900 }
        settle()
        let place = view.contentOffset.y
        await queue(session, 1, "sent")
        settle()
        XCTAssertGreaterThan(view.contentOffset.y, place + 700)
        XCTAssertLessThan(try below(view), 0)
    }

    /// With one or two queued, the end of the reply and what was sent both fit: the
    /// reply's end is kept the queue's height above the edge, so that the queue stays
    /// in view.
    func testAtTheEndOneOrTwoQueuedStayInViewAsTheReplyGrows() async throws {
        for count in [1, 2] {
            let session = session()
            await queue(session, count)
            let model = Model("Start.")
            let view = try transcript(model, session)
            for round in 0..<10 {
                model.text += " more words that arrive, number \(round), and wrap onto another line"
                settled(view, showing: "number \(round), and wrap")
                XCTAssertLessThan(try below(view), -30, "\(count) queued, round \(round): the queue is below the edge")
                XCTAssertGreaterThan(try below(view), -200, "\(count) queued, round \(round): not left behind")
            }
        }
    }

    /// A queue that grows past half the view while a reply streams: from then on the
    /// reply's end is followed for the rest of that reply, also when it shrinks again.
    func testAQueueThatGrowsPastHalfIsNotFollowedAgainInThatReply() async throws {
        let session = session()
        await queue(session, 1)
        let model = Model("Start.")
        let view = try transcript(model, session)
        grow(model, 3, in: view)
        XCTAssertLessThan(try below(view), -30)
        await queue(session, 12, "more")
        settled(view)
        // What was sent is shown; the reader goes back to where the reply ends.
        for _ in 0..<80 where replyEndBelow(view).map({ $0 < -10 }) ?? true {
            read { view.contentOffset.y -= 40 }
            settled(view)
        }
        settled(view)
        grow(model, 3, in: view)
        XCTAssertEqual(try below(view), 0, accuracy: 25, "the reply's end, not the queue's")
        for id in session.outbox.visibleEntries.map(\.localId).dropFirst() { await session.outbox.dismiss(id) }
        settled(view)
        // In view, so that its height is known to be small again: moved there as a layout
        // would, not by the reader, whose finger let go at the tail would be followed back.
        view.contentOffset.y += 80
        settled(view)
        XCTAssertLessThan(try below(view), -30)
        grow(model, 4, in: view)
        XCTAssertEqual(try below(view), 0, accuracy: 25, "still the reply's end")

        // The next reply starts over.
        model.text = ""
        settled(view)
        model.text = "Start."
        settled(view)
        grow(model, 6, in: view)
        XCTAssertLessThan(try below(view), -30, "the next reply keeps the short queue in view")
    }

    /// A smaller view, by rotation or the keyboard, follows the reply's end while the
    /// queue takes more than half of it, and the end again once the view is larger.
    func testAViewThatBecomesSmallerAndLargerAgainSwitchesBack() async throws {
        let session = session()
        await queue(session, 3)
        let model = Model("Start.")
        let view = try transcript(model, session)
        grow(model, 2, in: view)
        XCTAssertLessThan(try below(view), -30, "the queue in view")
        model.height = 260
        settled(view)
        grow(model, 3, in: view)
        XCTAssertEqual(try below(view), 0, accuracy: 25, "too small for the queue: the reply's end")
        model.height = 500
        settled(view)
        grow(model, 3, in: view)
        XCTAssertLessThan(try below(view), -30, "large again: the queue in view")
    }

    func testNothingMovesWhenAQueuedMessageLeavesOrIsRetried() async throws {
        let session = session()
        await queue(session, 6)
        let view = try transcript(Model("Start."), session)
        read { view.contentOffset.y -= 900 }
        settle()
        let place = view.contentOffset.y
        let ids = session.outbox.visibleEntries.map(\.localId)
        session.outbox.markFailed(ids[0], error: "no")
        session.outbox.retry(ids[0])
        await session.outbox.dismiss(ids[5])
        settle()
        XCTAssertEqual(session.outbox.visibleEntries.count, 5)
        XCTAssertEqual(view.contentOffset.y, place, accuracy: 2)
    }

    /// The reply grows into the space below it, and then its end is kept in view. The
    /// queued messages are pushed down, and are not scrolled to.
    /// A tall message that arrived during the reply is drawn below it and counted with
    /// what is queued: the reply's end is followed, not the end of that message.
    func testATallMessageBelowTheReplyIsCountedAsWhatFollowsIt() throws {
        let model = Model("Start.")
        model.startedAfter = 30
        let view = try transcript(model)
        XCTAssertLessThan(try below(view), 1)
        let long = String(repeating: "A long message from another device that wraps onto many lines. ", count: 40)
        model.duringReply = [try JSONDecoder().decode(Message.self, from: Data(
            #"{"message_id":"during","sequence_id":31,"message_type":"user","content":{"text":"\#(long)"}}"#.utf8))]
        settle()
        grow(model, 4)
        XCTAssertEqual(try below(view), 0, accuracy: 25, "the reply's end, not the message's below it")
    }

    /// A short message that arrived during the reply stays in view below it as it grows,
    /// as what is queued does.
    func testAShortMessageBelowTheReplyStaysInViewAsItGrows() throws {
        let model = Model("Start.")
        model.startedAfter = 30
        let view = try transcript(model)
        model.duringReply = [try agentRow("during", 31, "Sent from another device.")]
        settle()
        grow(model, 6)
        func all(_ view: UIView) -> [UIView] { [view] + view.subviews.flatMap { all($0) } }
        let message = try XCTUnwrap(all(view).compactMap { $0 as? UITextView }.first { $0.window != nil && $0.text.hasPrefix("Sent from another") },
                                    "drawn")
        let frame = message.convert(message.bounds, to: view)
        XCTAssertLessThanOrEqual(frame.maxY, view.bounds.maxY + 1, "in view below the reply: \(frame.maxY - view.bounds.maxY)")
        XCTAssertLessThan(try below(view), 0, "the reply's end above it")
    }

    private func agentRow(_ id: String, _ sequence: Int, _ text: String) throws -> Message {
        // Drawn as an agent's text, which the test can find; for where rows go, any row does.
        try JSONDecoder().decode(Message.self, from: Data(
            #"{"message_id":"\#(id)","sequence_id":\#(sequence),"message_type":"agent","content":[{"type":"text","text":"\#(text)"}]}"#.utf8))
    }

    /// The height of what arrived during a reply goes when the reply ends: the next
    /// reply keeps a short message that arrives during it in view.
    func testThePreviousReplysRowsDoNotMakeTheNextOneFollowItsEnd() throws {
        let model = Model("Start.")
        model.startedAfter = 30
        let view = try transcript(model)
        let long = String(repeating: "A long message from another device that wraps onto many lines. ", count: 40)
        model.duringReply = [try agentRow("tall", 31, long)]
        settle()
        model.text = ""
        settle()
        model.text = "The first words of the next reply."
        model.startedAfter = 31
        settle()
        model.duringReply.append(try agentRow("short", 32, "Sent from another device."))
        settle()
        grow(model, 6)
        func all(_ view: UIView) -> [UIView] { [view] + view.subviews.flatMap { all($0) } }
        let short = try XCTUnwrap(all(view).compactMap { $0 as? UITextView }.first { $0.window != nil && $0.text.hasPrefix("Sent from another") }, "drawn")
        XCTAssertLessThanOrEqual(short.convert(short.bounds, to: view).maxY, view.bounds.maxY + 1, "in view below the reply")
    }

    func testWithATallQueueTheReplysEndIsFollowedAndNotPassed() async throws {
        let session = session()
        await queue(session, 14)
        let model = Model("Start.")
        let view = try transcript(model, session)
        // Up until the bubble's end is below the bottom edge, then down past it: a
        // reader who comes back near the reply's end follows it.
        for _ in 0..<80 where replyEndBelow(view).map({ $0 < 40 }) ?? true {
            read { view.contentOffset.y -= 40 }
            settled(view)
        }
        settled(view)
        let back = try below(view) + 80
        read { view.contentOffset.y += back }
        settled(view)
        XCTAssertEqual(try below(view), -80, accuracy: 10)
        let place = view.contentOffset.y
        grow(model, 1, in: view)
        XCTAssertEqual(view.contentOffset.y, place, accuracy: 2, "it grows into free space")
        grow(model, 14, in: view)
        XCTAssertGreaterThan(view.contentOffset.y, place + 20)
        XCTAssertEqual(try below(view), 0, accuracy: 25, "the bubble's end, not the queue's")
    }

    /// The reply's end exactly at the bottom edge: the first growth is followed to the
    /// reply's end, not to the end of the queue below it.
    func testWithATallQueueAReplyEndingAtTheEdgeIsFollowedAndNotPassed() async throws {
        let session = session()
        await queue(session, 14)
        let model = Model("Start.")
        let view = try transcript(model, session)
        for _ in 0..<80 where replyEndBelow(view).map({ $0 < 40 }) ?? true {
            read { view.contentOffset.y -= 40 }
            settled(view)
        }
        settled(view)
        // Back down as a reader does, in steps, the last of which puts the reply's end
        // at the edge: each is a move at the tail, not only the last.
        while try below(view) > 10 {
            read { view.contentOffset.y += 10 }
            settled(view)
        }
        let last = try below(view)
        read { view.contentOffset.y += last }
        settled(view)
        XCTAssertEqual(try below(view), 0, accuracy: 2)
        for round in 0..<4 {
            grow(model, 1, in: view)
            XCTAssertEqual(try below(view), 0, accuracy: 25, "round \(round): the bubble's end, not the queue's")
        }
        // Followed to the reply's end each time, and nothing moves the view again once
        // the layout has settled.
        let follows = ConversationTranscriptView.replyEndFollowsForTesting
        for round in 0..<12 {
            grow(model, 1, in: view)
            XCTAssertEqual(try below(view), 0, accuracy: 25, "round \(round)")
            let place = view.contentOffset.y
            settled(view)
            XCTAssertEqual(view.contentOffset.y, place, accuracy: 0.5, "round \(round): moved again")
        }
        let followed = ConversationTranscriptView.replyEndFollowsForTesting - follows
        XCTAssertGreaterThan(followed, 0)
    }

    /// With a queue taller than half the view, the reply's end is followed above it. A
    /// reader who drags down into the queue reads it, is not pulled back to the reply as
    /// it grows, and is offered what arrives.
    func testDraggingDownIntoATallQueueReadsIt() async throws {
        let session = session()
        await queue(session, 14)
        let model = Model("Start.")
        let view = try transcript(model, session)
        for _ in 0..<80 where replyEndBelow(view).map({ $0 < 40 }) ?? true {
            read { view.contentOffset.y -= 40 }
            settled(view)
        }
        settled(view)
        let last = try below(view)
        read { view.contentOffset.y += last }
        settled(view)
        grow(model, 2, in: view)
        XCTAssertEqual(try below(view), 0, accuracy: 25, "the reply's end is followed")
        read { view.contentOffset.y += 250 }
        settled(view)
        let place = view.contentOffset.y
        for index in 0..<2 {
            model.text += " more words that arrive, number \(index), and wrap onto another line"
            settled(view)
        }
        XCTAssertEqual(view.contentOffset.y, place, accuracy: 2, "not pulled back to the reply")
        let controller = try XCTUnwrap(TranscriptCollectionController.current)
        XCTAssertEqual(controller.scroll.mode, .reading)
    }

    func testReadingTheQueueBelowTheReplyIsNotMoved() async throws {
        let session = session()
        let model = Model("Start.")
        await queue(session, 40)
        let view = try transcript(model, session)
        settled(view)
        // The bubble's end is above the top edge, and this is not the very bottom.
        read { view.contentOffset.y -= 300 }
        settled(view)
        let before = try picture(of: view)
        XCTAssertFalse(try isBlank(before), "something is drawn to compare")
        // The reply is off screen: it need not be drawn as it grows, so each growth is
        // waited for until the transcript is still.
        for index in 0..<4 {
            model.text += " more words that arrive, number \(index), and wrap onto another line"
            settled(view)
        }
        // What the reader sees, not the offset: rows sized late above the view move it.
        XCTAssertEqual(try picture(of: view), before, "the queue on screen moved")
    }

    /// Whether every pixel of a picture is the same.
    private func isBlank(_ picture: Data) throws -> Bool {
        let image = try XCTUnwrap(UIImage(data: picture)?.cgImage)
        let width = image.width, height = image.height
        var pixels = [UInt32](repeating: 0, count: width * height)
        let drawn = pixels.withUnsafeMutableBytes { buffer -> Bool in
            guard let context = CGContext(
                data: buffer.baseAddress, width: width, height: height, bitsPerComponent: 8,
                bytesPerRow: width * 4, space: CGColorSpaceCreateDeviceRGB(),
                bitmapInfo: CGImageAlphaInfo.premultipliedLast.rawValue)
            else { return false }
            context.draw(image, in: CGRect(x: 0, y: 0, width: width, height: height))
            return true
        }
        XCTAssertTrue(drawn)
        return pixels.allSatisfy { $0 == pixels[0] }
    }

    /// What the view shows, as pixels.
    private func picture(of view: UIScrollView) throws -> Data {
        let window = try XCTUnwrap(view.window)
        // Without the scroll indicator, which moves as the content grows.
        var frame = view.convert(view.bounds, to: window)
        frame.size.width -= 16
        let format = UIGraphicsImageRendererFormat()
        format.scale = 1
        let image = UIGraphicsImageRenderer(bounds: frame, format: format).image { _ in
            window.drawHierarchy(in: window.bounds, afterScreenUpdates: true)
        }
        return try XCTUnwrap(image.pngData())
    }

    func testAMessageThatArrivesLeavesAReaderInPlace() throws {
        let model = Model("Start.")
        let view = try transcript(model)
        read { view.contentOffset.y -= 600 }
        settle()
        let place = view.contentOffset.y
        model.arrived += 1
        settle()
        XCTAssertEqual(view.contentOffset.y, place, accuracy: 2)
        model.text = ""
        settle()
        XCTAssertEqual(view.contentOffset.y, place, accuracy: 2, "a reply that finishes")
        model.text = "A new reply."
        settle()
        XCTAssertEqual(view.contentOffset.y, place, accuracy: 2, "a reply that starts")
    }

    /// tasks/42014: a message that does not end the reply is drawn above it, and a
    /// reader inside the reply is moved.
    func testAMessageAboveTheReplyLeavesAReaderInsideItInPlace() throws {
        let model = Model("Start.")
        let view = try transcript(model)
        grow(model, 30)
        read { view.contentOffset.y -= 150 }
        settle()
        func all(_ view: UIView) -> [UIView] { [view] + view.subviews.flatMap { all($0) } }
        let reply = try XCTUnwrap(all(view).compactMap { $0 as? UITextView }.first {
            $0.window != nil && $0.text.hasPrefix("Start.")
        })
        XCTAssertLessThan(reply.convert(reply.bounds, to: view).minY, view.bounds.minY, "the reply's start is above the view")
        let place = try below(view)
        model.arrived += 1
        settle()
        let options = XCTExpectedFailure.Options()
        options.isStrict = false
        try XCTExpectFailure("A row inserted above the reply moves a reader inside it: tasks/42014", options: options) {
            XCTAssertEqual(try below(view), place, accuracy: 2, "the reply did not move")
        }
    }

    func testAMessageThatArrivesAtTheTailIsShown() throws {
        let model = Model("Start.")
        let view = try transcript(model)
        model.text = ""
        model.arrived += 2
        settle()
        func all(_ view: UIView) -> [UIView] { [view] + view.subviews.flatMap { all($0) } }
        let last = all(view).compactMap { $0 as? UITextView }.first {
            $0.window != nil && $0.text.hasPrefix("Message 31")
        }
        let end = try XCTUnwrap(last, "the last message is drawn").convert(last!.bounds, to: view).maxY
        XCTAssertEqual(end, view.bounds.maxY, accuracy: 30, "its end is at the bottom edge")
    }

    func testTheBottomStaysInViewWhenTheKeyboardTakesSpace() throws {
        let model = Model("Start.")
        let view = try transcript(model)
        grow(model, 3)
        model.height = 260
        settle()
        XCTAssertLessThan(try below(view), 1)
        grow(model, 3)
        XCTAssertLessThan(try below(view), 1)
    }
}
