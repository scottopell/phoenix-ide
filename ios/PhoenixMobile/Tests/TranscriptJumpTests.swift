import SwiftUI
import XCTest

@testable import PhoenixMobile

/// A jump to a passage brings its message's row in and puts the passage in the middle
/// of the transcript: the transcript scrolls the row in, then hands the jump to the
/// block that draws the passage, which centres it as the row is laid out.
@MainActor
final class TranscriptJumpTests: XCTestCase {
    private static let text = "Before the table.\n\n| Key | Value |\n| --- | --- |\n| one | the target cell |\n\nAfter the table there is a needle in this paragraph."

    private static var target: Message {
        let text = Self.text.replacingOccurrences(of: "\n", with: "\\n")
        return try! JSONDecoder().decode(Message.self, from: Data(
            #"{"message_id":"m-target","sequence_id":50,"message_type":"agent","content":[{"type":"text","text":"\#(text)"}]}"#.utf8))
    }

    private static func filler(_ index: Int, tall: Bool = false) -> Message {
        let text = tall
            ? String(repeating: "Filler \(index), a row many screens tall, as a long reply is. ", count: 120)
            : "Filler \(index), long enough to take more than one line of the screen when drawn."
        return try! JSONDecoder().decode(Message.self, from: Data(
            #"{"message_id":"f\#(index)","sequence_id":\#(index < 50 ? index : index + 1),"message_type":"agent","content":[{"type":"text","text":"\#(text)"}]}"#.utf8))
    }

    /// Rows many screens tall, whose heights are only estimated until they are drawn.
    private var tall = false

    private var messages: [Message] {
        (20..<50).map { Self.filler($0, tall: tall) } + [Self.target] + (50..<80).map { Self.filler($0, tall: tall) }
    }

    private func texts() -> [MarkdownText] {
        MarkdownMessage.contents(AgentMessageView.texts(Self.target.content)).flatMap(\.rows).flatMap(\.texts)
    }

    private func transcript(jump: MarkdownJump? = nil, messages: [Message]? = nil, compact: Bool = false) throws -> (TranscriptCollectionController, UIWindow) {
        let scene = try XCTUnwrap(UIApplication.shared.connectedScenes.compactMap { $0 as? UIWindowScene }.first)
        let window = UIWindow(windowScene: scene)
        window.frame = CGRect(x: 0, y: 0, width: 390, height: 700)
        let controller = TranscriptCollectionController()
        window.rootViewController = controller
        window.isHidden = false
        update(controller, jump: jump, messages: messages, compact: compact)
        RunLoop.main.run(until: Date().addingTimeInterval(0.8))
        return (controller, window)
    }

    private func update(
        _ controller: TranscriptCollectionController, jump: MarkdownJump?, messages: [Message]? = nil,
        compact: Bool = false, earlier: EarlierContexts = .none, older: OlderMessages = .none,
        onJumpFailed: @escaping (MarkdownJump) -> Void = { _ in }
    ) {
        let messages = messages ?? self.messages
        controller.update(
            messages: messages, toolIndex: ConversationSession.toolUseIndex(messages), streamingText: "", streamingRequestId: nil,
            environment: TranscriptRowEnvironment(values: EnvironmentValues(), model: nil), compact: compact,
            jump: jump, onJumpFailed: onJumpFailed, earlier: earlier, older: older)
    }

    private func all(_ view: UIView) -> [UIView] { [view] + view.subviews.flatMap { all($0) } }

    /// The passage's middle, against the middle of what the transcript shows.
    private func offCentre(_ passage: CGRect, in view: UIView, _ scroll: UIScrollView) -> CGFloat {
        view.convert(passage, to: scroll).midY - scroll.bounds.midY
    }

    func testAJumpIntoAParagraphOfARowNotOnScreenCentresThePassage() throws {
        let (controller, window) = try transcript()
        defer { window.isHidden = true }
        let scroll = try XCTUnwrap(controller.collectionView)
        func paragraph() -> MarkdownTextView? {
            all(scroll).compactMap { $0 as? MarkdownTextView }.first { $0.text.contains("needle") }
        }
        if let shown = paragraph() {
            XCTAssertFalse(scroll.bounds.intersects(shown.convert(shown.bounds, to: scroll)), "the row is not on screen")
        }
        let text = try XCTUnwrap(texts().first { $0.string.contains("needle") })
        let range = (text.string as NSString).range(of: "needle")
        update(controller, jump: MarkdownJump(messageID: "m-target", blockIndex: Int(try XCTUnwrap(text.blockIndex)), range: range))
        RunLoop.main.run(until: Date().addingTimeInterval(1))
        let view = try XCTUnwrap(paragraph(), "the row is drawn")
        let off = offCentre(view.rect(of: range), in: view, scroll)
        XCTAssertLessThan(abs(off), 2, "the passage is \(off) pt from the middle")
    }

    /// A citation names a message, not a passage: its row is brought on screen though the
    /// rows around it take their heights only as they are drawn.
    func testAJumpPastTallRowsBringsTheMessageOnScreen() throws {
        tall = true
        let (controller, window) = try transcript()
        defer { window.isHidden = true }
        let scroll = try XCTUnwrap(controller.collectionView)
        // A block it does not have: the row is placed by the scroll alone.
        update(controller, jump: MarkdownJump(
            messageID: "m-target", blockIndex: 99, range: NSRange(location: 0, length: 0)))
        RunLoop.main.run(until: Date().addingTimeInterval(1))
        let view = try XCTUnwrap(
            all(scroll).compactMap { $0 as? MarkdownTextView }.first { $0.text.contains("Before the table") },
            "the row is drawn")
        XCTAssertTrue(
            scroll.bounds.intersects(view.convert(view.bounds, to: scroll)),
            "the cited row is on screen")
    }

    /// The dev server's long conversation (`dev.py`'s heavy fixture): user messages, and agent
    /// turns of prose, a table, a code block and calls, each much taller than its estimate.
    private static func heavy(steps: Range<Int>) throws -> [Message] {
        let words = ["phoenix", "runtime", "state", "message", "stream", "context", "render", "profile", "deterministic",
                     "fixture", "markdown", "token", "conversation", "agent", "tool", "result", "baseline", "sample"]
        func prose(_ count: Int) -> String { (0..<count).map { words[$0 % words.count] }.joined(separator: " ") }
        var list: [[String: Any]] = []
        func add(_ id: String, _ type: String, _ content: Any) {
            list.append(["message_id": id, "sequence_id": list.count, "message_type": type, "content": content])
        }
        for step in steps {
            if step % 13 == 0 { add("user-\(step)", "user", ["text": "Heavy fixture user turn.\n\n" + prose(420)]) }
            let rows = (0..<(step % 11 == 0 ? 4 : 1)).map { "| sample-\($0) | \($0 * 17) | deterministic fixture row |" }
            let text = "Heavy fixture agent step \(step).\n\n\(prose(64))\n\n| metric | value | note |\n| --- | ---: | --- |\n"
                + rows.joined(separator: "\n")
                + "\n\n```ts\nexport function heavyFixture(value: string): string {\n  return value.trim().toUpperCase();\n}\n```"
            let call: [String: Any] = [
                "type": "tool_use", "id": "call-\(step)", "name": step % 3 == 0 ? "read_file" : "bash",
                "input": ["cmd": "echo heavy-\(step)", "path": "/tmp/heavy-\(step).txt"]]
            add("agent-\(step)", "agent", [["type": "text", "text": text], call])
            add("tool-\(step)", "tool", [
                "tool_use_id": "call-\(step)", "content": "Tool result \(step).\n" + prose(90), "is_error": false] as [String: Any])
        }
        return try JSONDecoder().decode([Message].self, from: JSONSerialization.data(withJSONObject: list))
    }

    /// A citation names a message, with an empty range in its first block. Its first line is
    /// centred though the rows around it are measured only as the transcript comes to them:
    /// with an agent message and its results as one turn, as the app draws them by default,
    /// and with a row for each message.
    func testACitationInALongConversationCentresTheMessagesFirstLine() throws {
        let messages = try Self.heavy(steps: 180..<233)
        for compact in [true, false] {
            // Loaded when the transcript opened, and in the window of older messages that the
            // citation itself paged in.
            for opened in [messages, Array(messages.suffix(50))] {
                let paged = opened.count < messages.count
                for step in [190, paged ? 208 : 222] {
                    let name = "step \(step), turns \(compact), paged in \(paged)"
                    let (controller, window) = try transcript(messages: opened, compact: compact)
                    defer { window.isHidden = true }
                    let scroll = try XCTUnwrap(controller.collectionView)
                    update(controller, jump: MarkdownJump(
                        messageID: "agent-\(step)", blockIndex: 0, range: NSRange(location: 0, length: 0)),
                        messages: messages, compact: compact)
                    RunLoop.main.run(until: Date().addingTimeInterval(1.2))
                    XCTAssertTrue(controller.rowsForTesting.contains(.unit("agent-\(step)")), name)
                    XCTAssertEqual(controller.rowsForTesting.contains(.unit("tool-\(step)")), !compact, "\(name): the result's own row")
                    let view = all(scroll).compactMap { $0 as? MarkdownTextView }.first { $0.text.contains("agent step \(step).") }
                    guard let view else {
                        XCTFail("\(name): the cited row is not drawn, offset \(scroll.contentOffset.y)")
                        continue
                    }
                    let off = offCentre(view.rect(of: NSRange(location: 0, length: 1)), in: view, scroll)
                    XCTAssertLessThan(abs(off), 2, "\(name): the first line is \(off) pt from the middle")
                    XCTAssertNil(controller.jumpTargetsForTesting.pendingForTesting, "\(name): the jump was taken")
                }
            }
        }
    }

    func testAJumpIntoATableCellOfARowNotOnScreenCentresThePassage() throws {
        let (controller, window) = try transcript()
        defer { window.isHidden = true }
        let scroll = try XCTUnwrap(controller.collectionView)
        func canvas() -> MarkdownTableCanvasView? {
            all(scroll).compactMap { $0 as? MarkdownTableCanvasView }.first { $0.messageID == "m-target" }
        }
        if let shown = canvas() {
            XCTAssertFalse(scroll.bounds.intersects(shown.convert(shown.bounds, to: scroll)), "the row is not on screen")
        }
        let text = try XCTUnwrap(texts().first { $0.string == "the target cell" })
        let range = (text.string as NSString).range(of: "target")
        update(controller, jump: MarkdownJump(messageID: "m-target", blockIndex: Int(try XCTUnwrap(text.blockIndex)), range: range))
        RunLoop.main.run(until: Date().addingTimeInterval(1))
        let view = try XCTUnwrap(canvas(), "the row is drawn")
        let cell = try XCTUnwrap(view.cells.first { $0.string == "the target cell" })
        let off = offCentre(cell.geometry.rect(of: range), in: view, scroll)
        XCTAssertLessThan(abs(off), 2, "the passage is \(off) pt from the middle")
    }

    /// A block that reveals at its next layout in a window, as the transcript's do.
    private final class Block: UIView, MarkdownJumpTarget {
        var messageID = "m-1"
        var inWindow = true
        private var claim: (() -> Bool)?
        /// The passages it brought into view.
        var accepted = 0

        func accept(_ jump: MarkdownJump, claim: @escaping () -> Bool) -> Bool {
            guard jump.messageID == messageID else { return false }
            self.claim = claim
            if inWindow { layOut() }
            return true
        }

        func layOut() {
            if let claim, claim() { accepted += 1 }
            claim = nil
        }
    }

    /// A jump that waits for its block is taken once: the block drawn again, or another
    /// view reused for it, does not take it again.
    func testAWaitingJumpIsTakenOnce() {
        let targets = MarkdownJumpTargets()
        targets.jump(MarkdownJump(messageID: "m-1", blockIndex: 2, range: NSRange(location: 0, length: 3)))
        let block = Block()
        targets.register(block, messageID: "m-1", blockIndex: 1)
        XCTAssertEqual(block.accepted, 0, "another block of the message")
        targets.register(block, messageID: "m-1", blockIndex: 2)
        XCTAssertEqual(block.accepted, 1)
        targets.register(block, messageID: "m-1", blockIndex: 2)
        let reused = Block()
        targets.register(reused, messageID: "m-1", blockIndex: 2)
        XCTAssertEqual(block.accepted + reused.accepted, 1, "drawn again, or reused: not again")
        XCTAssertNil(targets.pendingForTesting)
    }

    /// A jump handed to a block's old view, which is out of the window and never laid out
    /// there, waits for the view that draws the block next; the old view, laid out later,
    /// does not reveal it again.
    func testAJumpHandedToADetachedViewReachesTheNextView() {
        let targets = MarkdownJumpTargets()
        let old = Block()
        old.inWindow = false
        targets.register(old, messageID: "m-1", blockIndex: 2)
        targets.jump(MarkdownJump(messageID: "m-1", blockIndex: 2, range: NSRange(location: 0, length: 3)))
        XCTAssertEqual(old.accepted, 0)
        XCTAssertNotNil(targets.pendingForTesting, "not revealed, so still waiting")
        let current = Block()
        targets.register(current, messageID: "m-1", blockIndex: 2)
        XCTAssertEqual(current.accepted, 1, "the view that draws the row now")
        XCTAssertNil(targets.pendingForTesting)
        old.layOut()
        XCTAssertEqual(old.accepted, 0, "revealed once")
    }

    /// A jump whose message is no longer drawn is dropped: a block drawn later does not
    /// take it, and another transcript never sees it.
    func testAJumpWhoseMessageIsGoneIsDropped() throws {
        let (controller, window) = try transcript()
        defer { window.isHidden = true }
        let targets = controller.jumpTargetsForTesting
        // A block of the message that is never drawn: the jump waits.
        update(controller, jump: MarkdownJump(messageID: "m-target", blockIndex: 99, range: NSRange(location: 0, length: 1)))
        XCTAssertEqual(targets.pendingForTesting?.messageID, "m-target")
        controller.update(
            messages: messages.filter { $0.message_id != "m-target" }, toolIndex: [:], streamingText: "",
            streamingRequestId: nil, environment: TranscriptRowEnvironment(values: EnvironmentValues(), model: nil))
        XCTAssertNil(targets.pendingForTesting, "dropped with its message")
        let later = Block()
        later.messageID = "m-target"
        targets.register(later, messageID: "m-target", blockIndex: 99)
        XCTAssertEqual(later.accepted, 0)

        let (other, otherWindow) = try transcript()
        defer { otherWindow.isHidden = true }
        XCTAssertFalse(other.jumpTargetsForTesting === targets, "each transcript has its own")
        XCTAssertNil(other.jumpTargetsForTesting.pendingForTesting)
    }

    /// A citation naming a message in an earlier continuation segment scrolls the revealed
    /// `.earlierUnit` row on screen, centres its first line, and clears the pending jump target.
    func testACitationIntoAnEarlierContinuationSegmentScrollsTheHistoricalRowOnScreenAndCentresItsFirstLine() throws {
        // Place enough historical rows above `hist-0-target` so it sits well below the top inset
        // and can actually centre at `scroll.bounds.midY` without clamping at `contentOffset.y == 0`.
        let leadingFillers: [Message] = try (1...12).map { index in
            try JSONDecoder().decode(Message.self, from: Data(
                #"{"message_id":"hist-0-lead-\#(index)","sequence_id":\#(index),"message_type":"agent","content":[{"type":"text","text":"Earlier context filler \#(index), long enough to occupy multiple lines above the cited historical message."}]}"#.utf8
            ))
        }
        let histOldest = try JSONDecoder().decode(Message.self, from: Data(
            #"{"message_id":"hist-0-target","sequence_id":13,"message_type":"agent","content":[{"type":"text","text":"Historical target passage from the oldest continuation segment."}]}"#.utf8
        ))
        let histMid = try JSONDecoder().decode(Message.self, from: Data(
            #"{"message_id":"hist-1-mid","sequence_id":1,"message_type":"agent","content":[{"type":"text","text":"Middle continuation segment note."}]}"#.utf8
        ))
        let seg0 = ProductConversationSegment(
            segment_ordinal: 0, transcript_row_id: "seg-0", slug: nil, title: "First context",
            messages: leadingFillers + [histOldest, Self.filler(1)], handoff: nil
        )
        let seg1 = ProductConversationSegment(
            segment_ordinal: 1, transcript_row_id: "seg-1", slug: nil, title: "Second context",
            messages: [histMid, Self.filler(2)], handoff: nil
        )

        let (controller, window) = try transcript()
        defer { window.isHidden = true }
        let scroll = try XCTUnwrap(controller.collectionView)

        var failedJumps: [MarkdownJump] = []
        let revealed = EarlierContexts(
            segments: [seg0, seg1], exist: true, loaded: 2, status: .ready, currentRowId: "live"
        )
        update(
            controller,
            jump: MarkdownJump(
                messageID: "hist-0-target", blockIndex: 0, range: NSRange(location: 0, length: 0),
                segmentRowID: "seg-0"
            ),
            earlier: revealed,
            onJumpFailed: { failedJumps.append($0) }
        )
        RunLoop.main.run(until: Date().addingTimeInterval(1.0))

        XCTAssertTrue(failedJumps.isEmpty, "exact historical jump should succeed")
        XCTAssertTrue(controller.rowsForTesting.contains(.earlierUnit("hist-0-target")))
        let view = try XCTUnwrap(
            all(scroll).compactMap { $0 as? MarkdownTextView }
                .first { $0.text.contains("Historical target passage") },
            "the historical row is drawn on screen"
        )
        XCTAssertTrue(scroll.bounds.intersects(view.convert(view.bounds, to: scroll)))
        let off = offCentre(view.rect(of: NSRange(location: 0, length: 1)), in: view, scroll)
        XCTAssertLessThan(abs(off), 2, "the historical first line is \(off) pt from the middle")
        XCTAssertNil(controller.jumpTargetsForTesting.pendingForTesting, "the historical jump was taken")
    }

    /// A jump with an explicit `segmentRowID` never resolves to the wrong segment or a live row,
    /// and reports failure without breaking scroll placement when the target segment is unrevealed
    /// or hidden behind `.loadOlder`.
    func testAnEarlierSegmentJumpRespectsExactSegmentIdentityAndReportsFailureWhenUnavailable() throws {
        let histOldest = try JSONDecoder().decode(Message.self, from: Data(
            #"{"message_id":"hist-0-target","sequence_id":1,"message_type":"agent","content":[{"type":"text","text":"Oldest segment text."}]}"#.utf8
        ))
        let histMid = try JSONDecoder().decode(Message.self, from: Data(
            #"{"message_id":"hist-1-mid","sequence_id":1,"message_type":"agent","content":[{"type":"text","text":"Middle segment text."}]}"#.utf8
        ))
        let seg0 = ProductConversationSegment(
            segment_ordinal: 0, transcript_row_id: "seg-0", slug: nil, title: nil,
            messages: [histOldest], handoff: nil
        )
        let seg1 = ProductConversationSegment(
            segment_ordinal: 1, transcript_row_id: "seg-1", slug: nil, title: nil,
            messages: [histMid], handoff: nil
        )

        let (controller, window) = try transcript()
        defer { window.isHidden = true }

        // 1. Only seg-1 is revealed (`loaded: 1`), so a jump targeting `seg-0` fails cleanly.
        var failed: [MarkdownJump] = []
        let onlySecond = EarlierContexts(
            segments: [seg0, seg1], exist: true, loaded: 1, status: .ready, currentRowId: "live"
        )
        let unrevealedJump = MarkdownJump(
            messageID: "hist-0-target", blockIndex: 0, range: NSRange(location: 0, length: 0),
            segmentRowID: "seg-0"
        )
        update(controller, jump: unrevealedJump, earlier: onlySecond, onJumpFailed: { failed.append($0) })
        XCTAssertEqual(failed.map(\.token), [unrevealedJump.token])

        // 2. Wrong segmentRowID for an actually shown message (`hist-1-mid` lives in `seg-1`, not `seg-0`) fails closed.
        let wrongSegmentJump = MarkdownJump(
            messageID: "hist-1-mid", blockIndex: 0, range: NSRange(location: 0, length: 0),
            segmentRowID: "seg-0"
        )
        update(controller, jump: wrongSegmentJump, earlier: onlySecond, onJumpFailed: { failed.append($0) })
        XCTAssertEqual(failed.map(\.token), [unrevealedJump.token, wrongSegmentJump.token])

        // 3. Even when `loaded: 2`, if `older.available == true` hides earlierRows behind `.loadOlder`, fail closed.
        let allRevealed = EarlierContexts(
            segments: [seg0, seg1], exist: true, loaded: 2, status: .ready, currentRowId: "live"
        )
        let hiddenBehindOlderJump = MarkdownJump(
            messageID: "hist-0-target", blockIndex: 0, range: NSRange(location: 0, length: 0),
            segmentRowID: "seg-0"
        )
        update(
            controller,
            jump: hiddenBehindOlderJump,
            earlier: allRevealed,
            older: OlderMessages(available: true, status: .ready),
            onJumpFailed: { failed.append($0) }
        )
        XCTAssertEqual(
            failed.map(\.token),
            [unrevealedJump.token, wrongSegmentJump.token, hiddenBehindOlderJump.token]
        )
    }
}
