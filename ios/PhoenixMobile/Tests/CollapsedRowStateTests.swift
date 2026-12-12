import SwiftUI
import XCTest

@testable import PhoenixMobile

/// A collapsed row (a machine input, or a run of tool activity) is opened in the
/// transcript's row state: it stays open when its cell is reused, another transcript does
/// not see it, and a jump into a collapsed run opens it.
@MainActor
final class CollapsedRowStateTests: XCTestCase {
    private static let automation: (get: @convention(c) () -> Int32, set: @convention(c) (Int32) -> Void)? = {
        guard let library = dlopen("/usr/lib/libAccessibility.dylib", RTLD_NOW),
              let get = dlsym(library, "_AXSAutomationEnabled"),
              let set = dlsym(library, "_AXSSetAutomationEnabled")
        else { return nil }
        return (
            unsafeBitCast(get, to: (@convention(c) () -> Int32).self),
            unsafeBitCast(set, to: (@convention(c) (Int32) -> Void).self))
    }()

    override func setUp() {
        super.setUp()
        let previous = Self.automation?.get() ?? 0
        Self.automation?.set(1)
        addTeardownBlock { @MainActor in Self.automation?.set(previous) }
    }

    private static func filler(_ index: Int) -> Message {
        try! JSONDecoder().decode(Message.self, from: Data(
            #"{"message_id":"f\#(index)","sequence_id":\#(1000 + index),"message_type":"agent","content":[{"type":"text","text":"Filler \#(index), long enough to take more than one line of the screen when drawn."}]}"#.utf8))
    }

    private func transcript(_ messages: [Message], jump: MarkdownJump? = nil) throws -> (TranscriptCollectionController, UIWindow) {
        let scene = try XCTUnwrap(UIApplication.shared.connectedScenes.compactMap { $0 as? UIWindowScene }.first)
        let window = UIWindow(windowScene: scene)
        window.frame = CGRect(x: 0, y: 0, width: 390, height: 700)
        let controller = TranscriptCollectionController()
        window.rootViewController = controller
        window.isHidden = false
        update(controller, messages, jump: jump)
        RunLoop.main.run(until: Date().addingTimeInterval(0.8))
        return (controller, window)
    }

    private func update(_ controller: TranscriptCollectionController, _ messages: [Message], jump: MarkdownJump?) {
        controller.update(
            messages: messages, toolIndex: [:], streamingText: "", streamingRequestId: nil,
            environment: TranscriptRowEnvironment(values: EnvironmentValues(), model: nil), compact: true, jump: jump)
    }

    /// How many elements with an identifier ending in ".body" the window shows: the
    /// bodies of open collapsed rows. Elements are made on a later pass of the run loop.
    private func openBodies(_ window: UIWindow, _ identifier: String) -> Int {
        func walk(_ object: NSObject) -> Int {
            if let view = object as? UIView, view.isHidden { return 0 }
            if object.responds(to: NSSelectorFromString("accessibilityIdentifier")),
               object.value(forKey: "accessibilityIdentifier") as? String == identifier { return 1 }
            var children = (object.accessibilityElements as? [NSObject]) ?? []
            let count = object.accessibilityElementCount()
            if children.isEmpty, count != NSNotFound, count > 0 {
                children = (0..<count).compactMap { object.accessibilityElement(at: $0) as? NSObject }
            }
            return children.reduce(0) { $0 + walk($1) } + ((object as? UIView)?.subviews.reduce(0) { $0 + walk($1) } ?? 0)
        }
        var found = 0
        for _ in 0..<10 {
            found = walk(window)
            if found > 0 { break }
            RunLoop.main.run(until: Date().addingTimeInterval(0.1))
        }
        return found
    }

    func testAJumpIntoACollapsedRunOpensIt() throws {
        let messages = FixtureScenario.toolRunMessages + (0..<40).map(Self.filler)
        let (controller, window) = try transcript(messages)
        defer { window.isHidden = true }
        XCTAssertFalse(controller.rowStateForTesting.isOpen(.collapsed("m-run-3")))
        update(controller, messages, jump: MarkdownJump(messageID: "m-run-9", blockIndex: 0, range: NSRange(location: 0, length: 1)))
        RunLoop.main.run(until: Date().addingTimeInterval(0.8))
        XCTAssertTrue(controller.rowStateForTesting.isOpen(.collapsed("m-run-3")), "opened by the jump, in the transcript's state")
        XCTAssertGreaterThan(openBodies(window, "transcript.toolRun.body"), 0, "and drawn open")
    }

    func testAJumpToATurnsToolResultOpensItsCall() throws {
        let turn = try JSONDecoder().decode(Message.self, from: Data(#"""
            {"message_id":"m-turn","sequence_id":1,"message_type":"agent","content":[
             {"type":"text","text":"Reading the store."},
             {"type":"tool_use","id":"c-read","name":"read_file","input":{"path":"Store.swift"}},
             {"type":"tool_use","id":"c-search","name":"search","input":{"pattern":"x"}}]}
            """#.utf8))
        let read = try JSONDecoder().decode(Message.self, from: Data(
            #"{"message_id":"m-read","sequence_id":2,"message_type":"tool","content":{"tool_use_id":"c-read","content":"1 let x"}}"#.utf8))
        let search = try JSONDecoder().decode(Message.self, from: Data(
            #"{"message_id":"m-search","sequence_id":3,"message_type":"tool","content":{"tool_use_id":"c-search","content":"No matches found."}}"#.utf8))
        let messages = [turn, read, search] + (0..<40).map(Self.filler)
        let (controller, window) = try transcript(messages)
        defer { window.isHidden = true }
        XCTAssertNil(controller.rowStateForTesting.selection(.turnCall("m-turn")).selected)
        update(controller, messages, jump: MarkdownJump(messageID: "m-search", blockIndex: 0, range: NSRange(location: 0, length: 0)))
        RunLoop.main.run(until: Date().addingTimeInterval(0.8))
        XCTAssertEqual(controller.rowStateForTesting.selection(.turnCall("m-turn")).selected, "c-search")
        XCTAssertGreaterThan(openBodies(window, "transcript.toolChip.opened"), 0, "and drawn open")
    }

    func testAJumpToATurnNamingACallOpensThatCall() throws {
        let turn = try JSONDecoder().decode(Message.self, from: Data(#"""
            {"message_id":"m-turn","sequence_id":1,"message_type":"agent","content":[
             {"type":"text","text":"Reading the store."},
             {"type":"tool_use","id":"c-read","name":"read_file","input":{"path":"Store.swift"}},
             {"type":"tool_use","id":"c-search","name":"search","input":{"pattern":"x"}}]}
            """#.utf8))
        let messages = [turn] + (0..<40).map(Self.filler)
        let (controller, window) = try transcript(messages)
        defer { window.isHidden = true }
        update(controller, messages, jump: MarkdownJump(
            messageID: "m-turn", blockIndex: 0, range: NSRange(location: 0, length: 0), toolCallID: "c-read"))
        RunLoop.main.run(until: Date().addingTimeInterval(0.8))
        XCTAssertEqual(controller.rowStateForTesting.selection(.turnCall("m-turn")).selected, "c-read")
    }

    func testAJumpToACollapsedInputOpensIt() throws {
        let inputs = FixtureScenario.machineInputMessages
        let target = try XCTUnwrap(inputs.first { $0.inputOrigin == .systemGenerated })
        let messages = inputs + (0..<40).map(Self.filler)
        let (controller, window) = try transcript(messages)
        defer { window.isHidden = true }
        XCTAssertFalse(controller.rowStateForTesting.isOpen(.collapsed(target.message_id)))
        update(controller, messages, jump: MarkdownJump(
            messageID: target.message_id, blockIndex: 0, range: NSRange(location: 0, length: 0)))
        RunLoop.main.run(until: Date().addingTimeInterval(0.8))
        XCTAssertTrue(controller.rowStateForTesting.isOpen(.collapsed(target.message_id)), "the cited input is shown")
    }

    func testAnOpenedInputIsKeptByItsTranscript() throws {
        let inputs = FixtureScenario.machineInputMessages
        let messages = inputs + (0..<80).map(Self.filler)
        let (controller, window) = try transcript(messages)
        defer { window.isHidden = true }
        let view = try XCTUnwrap(controller.collectionView)
        controller.scrollViewWillBeginDragging(view)
        view.contentOffset.y = -view.adjustedContentInset.top
        RunLoop.main.run(until: Date().addingTimeInterval(0.5))
        let state = controller.rowStateForTesting
        for input in inputs { state.set(.collapsed(input.message_id), open: true) }
        RunLoop.main.run(until: Date().addingTimeInterval(0.5))
        XCTAssertGreaterThan(openBodies(window, "message.systemInput.body"), 0, "an input is open")

        // Down past the filler, where the inputs' cells are reused, and back up.
        for _ in 0..<15 {
            view.contentOffset.y += 600
            RunLoop.main.run(until: Date().addingTimeInterval(0.1))
        }
        view.contentOffset.y = -view.adjustedContentInset.top
        RunLoop.main.run(until: Date().addingTimeInterval(0.6))
        XCTAssertGreaterThan(openBodies(window, "message.systemInput.body"), 0, "drawn again, it is open still")

        let (other, otherWindow) = try transcript(messages)
        defer { otherWindow.isHidden = true }
        XCTAssertFalse(inputs.contains { other.rowStateForTesting.isOpen(.collapsed($0.message_id)) }, "another transcript's own state")
        XCTAssertEqual(openBodies(otherWindow, "message.systemInput.body"), 0)
    }
}
