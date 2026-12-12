import SwiftUI
import XCTest

@testable import PhoenixMobile

/// REQ-IOS-030: an agent message with prose and tool calls keeps its prose and draws its calls
/// as chips, each with how it ended; a bash chip keeps the command, the status, the duration
/// and the last lines of output.
final class AgentTurnTests: XCTestCase {
    private var turns: [AgentTurn] {
        TranscriptUnit.build(FixtureScenario.agentTurnMessages, compact: true).compactMap {
            if case .agentTurn(let turn) = $0 { return turn } else { return nil }
        }
    }

    func testEachMessageWithProseAndCallsIsOneTurnWithItsResults() {
        let units = TranscriptUnit.build(FixtureScenario.agentTurnMessages, compact: true)
        XCTAssertEqual(units.count, 3, "the prompt and two turns")
        XCTAssertEqual(turns.map { $0.calls.map(\.id) }, [["c1", "c2", "c3"], ["c4", "c5"]])
        XCTAssertEqual(turns.map { $0.results.count }, [3, 2])
        XCTAssertTrue(units[1].contains("m-turn-4"), "a result inside the turn")
    }

    func testHowEachCallEnded() {
        XCTAssertEqual(turns[0].outcome("c1"), .done)
        XCTAssertEqual(turns[0].outcome("c2"), .done)
        XCTAssertEqual(turns[0].outcome("c3"), .failed, "exit 65, without the error mark")
        XCTAssertEqual(turns[1].outcome("c5"), .underWay, "still running")
    }

    func testABashChipKeepsCommandStatusDurationAndTail() {
        let call = turns[0].calls[2]
        let chip = BashChip(block: call.block, result: turns[0].results["c3"], outcome: .failed, open: false) {}
        XCTAssertEqual(chip.status, "exited 65")
        XCTAssertEqual(chip.duration, "41.2 s")
        XCTAssertEqual(chip.tail.count, BashChip.tailLines)
        XCTAssertEqual(chip.tail.last.map(String.init), "** TEST FAILED **")
        XCTAssertTrue(chip.spoken.hasPrefix("bash, "), chip.spoken)
        XCTAssertTrue(chip.spoken.hasSuffix(chip.tail.map(String.init).joined(separator: "\n")), "the shown output is spoken: \(chip.spoken)")
        let running = BashChip(block: turns[1].calls[1].block, result: turns[1].results["c5"], outcome: .underWay, open: false) {}
        XCTAssertEqual(running.status, "running")
        XCTAssertEqual(running.duration, "12.0 s", "a running command's time is how long it was waited on")
    }

    func testAChipNamesWhatTheCallWasGiven() {
        XCTAssertEqual(ToolChip.summary(.object(["path": .string("Sources/Store/DraftStore.swift")])), "Sources/Store/DraftStore.swift")
        XCTAssertEqual(ToolChip.summary(.object(["b": .string("second"), "a": .string("first")])), "first")
        XCTAssertEqual(ToolChip.summary(nil), "no input")
        XCTAssertEqual(ToolChip.summary(.object([:])), "no input", "never a blank summary")
        let one = JSONValue.object(["tasks": .array([.object(["task": .string("Fix the login flow")])])])
        XCTAssertEqual(ToolChip.summary(one), "Fix the login flow")
        let three = JSONValue.object(["tasks": .array(["Audit specs", "Write tests", "Review"].map { .object(["task": .string($0)]) })])
        XCTAssertEqual(ToolChip.summary(three), "Audit specs +2", "spawn_agents: the first task, and how many more")
        let nested = JSONValue.object(["options": .object(["depth": .number(2), "target": .string("api")]), "count": .number(3)])
        XCTAssertEqual(ToolChip.summary(nested), "api", "the first string, depth first")
        XCTAssertEqual(ToolChip.summary(.object(["a": .number(1), "b": .bool(true)])), "2 fields", "no string at all")
    }

    func testProseWithoutCallsAndThinkAloneAreNotTurns() throws {
        let think = try JSONDecoder().decode(Message.self, from: Data(#"""
            {"message_id":"t","sequence_id":1,"message_type":"agent","content":[{"type":"text","text":"Hm."},{"type":"tool_use","id":"t1","name":"think","input":{"thoughts":"x"}}]}
            """#.utf8))
        XCTAssertNil(AgentTurn(think))
        XCTAssertNil(AgentTurn(FixtureScenario.toolRunMessages[1]), "prose alone")
    }

    func testWithTheSwitchOffTheCallsAreCards() {
        XCTAssertTrue(TranscriptUnit.build(FixtureScenario.agentTurnMessages, compact: false).allSatisfy {
            if case .message = $0 { return true } else { return false }
        })
    }

    private func message(_ json: String) throws -> Message {
        try JSONDecoder().decode(Message.self, from: Data(json.utf8))
    }

    /// A running command's chip takes the last state its handle reported: a later wait that
    /// saw it exit settles it, and a chip for a wait names the operation and the handle.
    func testALaterWaitSettlesARunningChip() throws {
        let messages = [
            try message(#"{"message_id":"a","sequence_id":1,"message_type":"agent","content":[{"type":"text","text":"Testing."},{"type":"tool_use","id":"b1","name":"bash","input":{"cmd":"make test"}}]}"#),
            try message(#"{"message_id":"ar","sequence_id":2,"message_type":"tool","content":{"tool_use_id":"b1","content":"{\"status\":\"still_running\",\"handle\":\"h-9\",\"waited_ms\":5000,\"lines\":[]}"}}"#),
            try message(#"{"message_id":"w","sequence_id":3,"message_type":"agent","content":[{"type":"text","text":"Waiting."},{"type":"tool_use","id":"b2","name":"bash","input":{"op":"wait","handle":"h-9"}}]}"#),
            try message(#"{"message_id":"wr","sequence_id":4,"message_type":"tool","content":{"tool_use_id":"b2","content":"{\"status\":\"exited\",\"handle\":\"h-9\",\"exit_code\":65,\"duration_ms\":9000,\"lines\":[\"** TEST FAILED **\"]}"}}"#),
        ]
        let turns = TranscriptUnit.build(messages, compact: true).compactMap {
            if case .agentTurn(let turn) = $0 { return turn } else { return nil }
        }
        XCTAssertEqual(turns.count, 2)
        XCTAssertEqual(turns[0].outcome("b1"), .failed, "the wait saw it exit 65")
        XCTAssertEqual(turns[1].outcome("b2"), .failed)
        let wait = BashChip(block: turns[1].calls[0].block, result: turns[1].shownResult("b2"), outcome: .failed, open: false) {}
        XCTAssertEqual(wait.command, "wait h-9")
        let run = BashChip(block: turns[0].calls[0].block, result: turns[0].shownResult("b1"), lines: turns[0].tail("b1"), outcome: .failed, open: false) {}
        XCTAssertEqual(run.command, "make test")
        XCTAssertEqual(run.status, "exited 65", "the exit the wait saw")
        XCTAssertEqual(run.duration, "9.0 s")
        XCTAssertEqual(run.tail.map(String.init), ["** TEST FAILED **"])
    }

    /// Bash reads are output windows: a read with `since` returns only what came after,
    /// so the chip's last lines follow on from those seen before, and an empty one keeps them.
    func testAChipsOutputTailFollowsIncrementalReads() throws {
        func turnsOf(_ messages: [Message]) -> [AgentTurn] {
            TranscriptUnit.build(messages, compact: true).compactMap {
                if case .agentTurn(let turn) = $0 { return turn } else { return nil }
            }
        }
        func call(_ id: String, _ seq: Int, _ input: String) throws -> Message {
            try message(#"{"message_id":"a\#(id)","sequence_id":\#(seq),"message_type":"agent","content":[{"type":"text","text":"Step."},{"type":"tool_use","id":"\#(id)","name":"bash","input":\#(input)}]}"#)
        }
        func result(_ id: String, _ seq: Int, _ body: String) throws -> Message {
            let escaped = body.replacingOccurrences(of: "\"", with: "\\\"")
            return try message(#"{"message_id":"r\#(id)","sequence_id":\#(seq),"message_type":"tool","content":{"tool_use_id":"\#(id)","content":"\#(escaped)"}}"#)
        }
        // Exited with three failure lines, then an empty incremental peek.
        let exited = turnsOf([
            try call("b1", 1, #"{"cmd":"make test"}"#),
            try result("b1", 2, #"{"status":"exited","handle":"h-1","exit_code":65,"duration_ms":9000,"lines":["one failed","two failed","** TEST FAILED **"]}"#),
            try call("b2", 3, #"{"op":"peek","handle":"h-1","since":40}"#),
            try result("b2", 4, #"{"status":"exited","handle":"h-1","exit_code":65,"duration_ms":9000,"lines":[]}"#),
        ])
        XCTAssertEqual(exited[0].tail("b1"), ["one failed", "two failed", "** TEST FAILED **"], "an empty read keeps them")
        XCTAssertEqual(exited[0].outcome("b1"), .failed)

        // Running with output, then a wait with two new lines.
        let waited = turnsOf([
            try call("c1", 1, #"{"cmd":"make build"}"#),
            try result("c1", 2, #"{"status":"still_running","handle":"h-2","waited_ms":5000,"lines":["a","b","c"]}"#),
            try call("c2", 3, #"{"op":"wait","handle":"h-2","since":3}"#),
            try result("c2", 4, #"{"status":"exited","handle":"h-2","exit_code":0,"duration_ms":7000,"lines":["d","e"]}"#),
        ])
        XCTAssertEqual(waited[0].tail("c1"), ["c", "d", "e"], "the old last line, then the two new")
        XCTAssertEqual(waited[0].outcome("c1"), .done)

        // A read without `since` is a whole window: it replaces what was seen.
        let peeked = turnsOf([
            try call("d1", 1, #"{"cmd":"make build"}"#),
            try result("d1", 2, #"{"status":"still_running","handle":"h-3","waited_ms":5000,"lines":["a","b","c"]}"#),
            try call("d2", 3, #"{"op":"peek","handle":"h-3"}"#),
            try result("d2", 4, #"{"status":"still_running","handle":"h-3","waited_ms":6000,"lines":["x","y"]}"#),
        ])
        XCTAssertEqual(peeked[0].tail("d1"), ["x", "y"])

        // With offsets, a window that overlaps what was seen takes its lines' places.
        let overlapping = turnsOf([
            try call("e1", 1, #"{"cmd":"make build"}"#),
            try result("e1", 2, #"{"status":"still_running","handle":"h-4","waited_ms":5000,"start_offset":0,"end_offset":3,"lines":["a","b","c"]}"#),
            try call("e2", 3, #"{"op":"peek","handle":"h-4","since":1}"#),
            try result("e2", 4, #"{"status":"still_running","handle":"h-4","waited_ms":6000,"start_offset":1,"end_offset":3,"lines":["b","c"]}"#),
        ])
        XCTAssertEqual(overlapping[0].tail("e1"), ["a", "b", "c"], "not c, b, c")

        // A window starting past what was seen follows it.
        let following = turnsOf([
            try call("f1", 1, #"{"cmd":"make build"}"#),
            try result("f1", 2, #"{"status":"still_running","handle":"h-5","waited_ms":5000,"start_offset":0,"end_offset":3,"lines":["a","b","c"]}"#),
            try call("f2", 3, #"{"op":"wait","handle":"h-5","since":3}"#),
            try result("f2", 4, #"{"status":"exited","handle":"h-5","exit_code":0,"duration_ms":7000,"start_offset":3,"end_offset":4,"lines":["d"]}"#),
        ])
        XCTAssertEqual(following[0].tail("f1"), ["b", "c", "d"])

        // A smaller tail read of output already seen keeps the lines before it.
        let narrowed = turnsOf([
            try call("g1", 1, #"{"cmd":"make build"}"#),
            try result("g1", 2, #"{"status":"still_running","handle":"h-6","waited_ms":5000,"start_offset":0,"end_offset":3,"lines":["a","b","c"]}"#),
            try call("g2", 3, #"{"op":"peek","handle":"h-6","lines":1}"#),
            try result("g2", 4, #"{"status":"still_running","handle":"h-6","waited_ms":6000,"start_offset":2,"end_offset":3,"lines":["c"]}"#),
        ])
        XCTAssertEqual(narrowed[0].tail("g1"), ["a", "b", "c"], "not just c")

        // A tail read past unseen lines shows only itself: nothing between is invented.
        let skipped = turnsOf([
            try call("k1", 1, #"{"cmd":"make build"}"#),
            try result("k1", 2, #"{"status":"still_running","handle":"h-7","waited_ms":5000,"start_offset":0,"end_offset":3,"lines":["a","b","c"]}"#),
            try call("k2", 3, #"{"op":"peek","handle":"h-7"}"#),
            try result("k2", 4, #"{"status":"still_running","handle":"h-7","waited_ms":9000,"start_offset":5,"end_offset":7,"lines":["x","y"]}"#),
        ])
        XCTAssertEqual(skipped[0].tail("k1"), ["x", "y"])
    }

    /// A `think` call's result arriving before another call's does not close the turn: the
    /// later result still reaches its chip, and the thought stays with the turn.
    func testAThinkResultKeepsItsTurnOpen() throws {
        let messages = [
            try message(#"{"message_id":"a","sequence_id":1,"message_type":"agent","content":[{"type":"text","text":"Reading it."},{"type":"tool_use","id":"t1","name":"think","input":{"thoughts":"x"}},{"type":"tool_use","id":"r1","name":"read_file","input":{"path":"a.swift"}}]}"#),
            try message(#"{"message_id":"tr","sequence_id":2,"message_type":"tool","content":{"tool_use_id":"t1","content":"ok"}}"#),
            try message(#"{"message_id":"rr","sequence_id":3,"message_type":"tool","content":{"tool_use_id":"r1","content":"let a = 1"}}"#),
        ]
        let units = TranscriptUnit.build(messages, compact: true)
        XCTAssertEqual(units.count, 1, "one turn, with both results")
        guard case .agentTurn(let turn) = units.first else { return XCTFail("a turn") }
        XCTAssertEqual(turn.outcome("r1"), .done, "the read's result reached its chip")
        XCTAssertEqual(turn.asides.map(\.message_id), ["tr"])
        XCTAssertTrue(units[0].contains("tr") && units[0].contains("rr"))
        XCTAssertEqual(units[0].messages.map(\.message_id), ["a", "tr", "rr"])
    }

    /// Two turns that reuse a call id keep apart what the reader opened in each: every part
    /// of a turn is scoped by its message, as a message row's are.
    @MainActor
    func testTwoTurnsReusingACallIDKeepTheirOwnDisclosure() throws {
        func turn(_ id: String) throws -> AgentTurn {
            try XCTUnwrap(AgentTurn(try message(#"{"message_id":"\#(id)","sequence_id":1,"message_type":"agent","content":[{"type":"text","text":"Run it."},{"type":"tool_use","id":"x","name":"read_file","input":{"path":"a.swift"}}]}"#)))
        }
        var first = try turn("turn-a"), second = try turn("turn-b")
        let result = try message(#"{"message_id":"rx","sequence_id":2,"message_type":"tool","content":{"tool_use_id":"x","content":"let a = 1"}}"#)
        first.results["x"] = result
        second.results["x"] = result
        let state = TranscriptRowState()
        for turn in [first, second] { state.selection(Self.chipKey(turn.agent.message_id)).selected = "x" }
        let scene = try XCTUnwrap(UIApplication.shared.connectedScenes.compactMap { $0 as? UIWindowScene }.first)
        let window = UIWindow(windowScene: scene)
        window.frame = CGRect(x: 0, y: 0, width: 390, height: 1200)
        window.rootViewController = UIHostingController(rootView: VStack {
            AgentTurnRow(turn: first, toolIndex: [:])
            AgentTurnRow(turn: second, toolIndex: [:])
        }.environment(state).frame(width: 360))
        window.isHidden = false
        defer { window.isHidden = true }
        RunLoop.main.run(until: Date().addingTimeInterval(0.3))
        let byName = Dictionary(grouping: state.keysForTesting, by: \.name)
        XCTAssertFalse(byName.isEmpty, "the opened calls read their disclosure state")
        for (name, keys) in byName {
            XCTAssertEqual(Set(keys.compactMap(\.scope.parts.first)), ["turn-a", "turn-b"], "\(name) is kept per turn")
        }
    }

    // MARK: - The open chip, kept by the transcript

    private static func chipKey(_ turn: String) -> RowPartKey {
        RowPartKey(scope: TranscriptRowScope(parts: [turn]), name: "toolChip")
    }

    private static let automation: (get: @convention(c) () -> Int32, set: @convention(c) (Int32) -> Void)? = {
        guard let library = dlopen("/usr/lib/libAccessibility.dylib", RTLD_NOW),
              let get = dlsym(library, "_AXSAutomationEnabled"),
              let set = dlsym(library, "_AXSSetAutomationEnabled") else { return nil }
        return (unsafeBitCast(get, to: (@convention(c) () -> Int32).self),
                unsafeBitCast(set, to: (@convention(c) (Int32) -> Void).self))
    }()

    /// How many opened chips a window shows, by their accessibility containers. SwiftUI
    /// makes its elements when they are asked for, so this asks for all of them.
    @MainActor
    private func openedChips(_ window: UIWindow) -> Int {
        func identifier(_ object: NSObject) -> String? {
            object.responds(to: NSSelectorFromString("accessibilityIdentifier"))
                ? object.value(forKey: "accessibilityIdentifier") as? String : nil
        }
        func walk(_ object: NSObject) -> Int {
            if let view = object as? UIView, view.isHidden { return 0 }
            let own = identifier(object) == "transcript.toolChip.opened" ? 1 : 0
            var children = (object.accessibilityElements as? [NSObject]) ?? []
            let count = object.accessibilityElementCount()
            if children.isEmpty, count != NSNotFound, count > 0 {
                children = (0..<count).compactMap { object.accessibilityElement(at: $0) as? NSObject }
            }
            if own == 1 { return 1 }
            return children.reduce(0) { $0 + walk($1) }
                + ((object as? UIView)?.subviews.reduce(0) { $0 + walk($1) } ?? 0)
        }
        // Elements are made on a later pass of the run loop.
        var found = 0
        for _ in 0..<10 {
            found = walk(window)
            if found > 0 { break }
            RunLoop.main.run(until: Date().addingTimeInterval(0.1))
        }
        return found
    }

    @MainActor
    private func transcript(_ messages: [Message]) throws -> (TranscriptCollectionController, UIWindow) {
        let scene = try XCTUnwrap(UIApplication.shared.connectedScenes.compactMap { $0 as? UIWindowScene }.first)
        let window = UIWindow(windowScene: scene)
        window.frame = CGRect(x: 0, y: 0, width: 390, height: 700)
        let controller = TranscriptCollectionController()
        window.rootViewController = controller
        window.isHidden = false
        controller.update(
            messages: messages, toolIndex: [:], streamingText: "", streamingRequestId: nil,
            environment: TranscriptRowEnvironment(values: EnvironmentValues(), model: nil), compact: true)
        RunLoop.main.run(until: Date().addingTimeInterval(0.8))
        return (controller, window)
    }

    private static func filler(_ index: Int) -> Message {
        try! JSONDecoder().decode(Message.self, from: Data(
            #"{"message_id":"f\#(index)","sequence_id":\#(100 + index),"message_type":"agent","content":[{"type":"text","text":"Filler \#(index), long enough to take more than one line of the screen when drawn."}]}"#.utf8))
    }

    /// The open chip is the transcript's: a turn scrolled out of the cells' reuse and back
    /// shows it open still; opening another chip of the turn closes the first; another
    /// conversation's transcript does not see it.
    @MainActor
    func testTheOpenChipIsKeptByItsTranscript() throws {
        let previous = Self.automation?.get() ?? 0
        Self.automation?.set(1)
        defer { Self.automation?.set(previous) }
        let messages = FixtureScenario.agentTurnMessages + (0..<80).map(Self.filler)
        let (controller, window) = try transcript(messages)
        defer { window.isHidden = true }
        let first = try XCTUnwrap(turns.first).agent.message_id
        let view = try XCTUnwrap(controller.collectionView)
        controller.scrollViewWillBeginDragging(view)
        view.contentOffset.y = -view.adjustedContentInset.top
        RunLoop.main.run(until: Date().addingTimeInterval(0.5))
        let state = controller.rowStateForTesting
        state.selection(Self.chipKey(first)).selected = "c1"
        RunLoop.main.run(until: Date().addingTimeInterval(0.5))
        XCTAssertEqual(openedChips(window), 1, "the chip is open")

        // Down past the filler, where the turn's cell is reused, and back up.
        for _ in 0..<15 {
            view.contentOffset.y += 600
            RunLoop.main.run(until: Date().addingTimeInterval(0.1))
        }
        XCTAssertEqual(openedChips(window), 0, "the turn is out of view")
        view.contentOffset.y = -view.adjustedContentInset.top
        RunLoop.main.run(until: Date().addingTimeInterval(0.6))
        XCTAssertEqual(state.selection(Self.chipKey(first)).selected, "c1")
        XCTAssertEqual(openedChips(window), 1, "drawn again, the chip is open still")

        state.selection(Self.chipKey(first)).selected = "c2"
        RunLoop.main.run(until: Date().addingTimeInterval(0.4))
        XCTAssertEqual(openedChips(window), 1, "one call open per turn")

        let (other, otherWindow) = try transcript(FixtureScenario.agentTurnMessages)
        defer { otherWindow.isHidden = true }
        XCTAssertNil(other.rowStateForTesting.selection(Self.chipKey(first)).selected, "another transcript's own state")
        XCTAssertEqual(openedChips(otherWindow), 0, "another conversation does not see it")
    }

    /// The bash chips' spoken labels in the window, as an assistive client reads them.
    @MainActor
    private func bashChipLabels(_ window: UIWindow) -> [String] {
        func walk(_ object: NSObject) -> [String] {
            if let view = object as? UIView, view.isHidden { return [] }
            if object.responds(to: NSSelectorFromString("accessibilityIdentifier")),
               object.value(forKey: "accessibilityIdentifier") as? String == "transcript.bashChip" {
                return [object.accessibilityLabel ?? ""]
            }
            var children = (object.accessibilityElements as? [NSObject]) ?? []
            let count = object.accessibilityElementCount()
            if children.isEmpty, count != NSNotFound, count > 0 {
                children = (0..<count).compactMap { object.accessibilityElement(at: $0) as? NSObject }
            }
            return children.flatMap(walk) + ((object as? UIView)?.subviews.flatMap(walk) ?? [])
        }
        var found: [String] = []
        for _ in 0..<10 {
            found = walk(window)
            if !found.isEmpty { break }
            RunLoop.main.run(until: Date().addingTimeInterval(0.1))
        }
        return found
    }

    /// A wait that arrives in a later turn settles the chip of the turn that started the
    /// command: the transcript draws that turn again, though none of its messages changed.
    @MainActor
    func testALaterWaitRedrawsTheTurnWhoseCommandItSettled() throws {
        let previous = Self.automation?.get() ?? 0
        Self.automation?.set(1)
        defer { Self.automation?.set(previous) }
        let started = [
            try message(#"{"message_id":"a","sequence_id":1,"message_type":"agent","content":[{"type":"text","text":"Testing."},{"type":"tool_use","id":"b1","name":"bash","input":{"cmd":"make test"}}]}"#),
            try message(#"{"message_id":"ar","sequence_id":2,"message_type":"tool","content":{"tool_use_id":"b1","content":"{\"status\":\"still_running\",\"handle\":\"h-9\",\"waited_ms\":5000,\"lines\":[]}"}}"#),
        ]
        let waited = [
            try message(#"{"message_id":"w","sequence_id":3,"message_type":"agent","content":[{"type":"text","text":"Waiting."},{"type":"tool_use","id":"b2","name":"bash","input":{"op":"wait","handle":"h-9"}}]}"#),
            try message(#"{"message_id":"wr","sequence_id":4,"message_type":"tool","content":{"tool_use_id":"b2","content":"{\"status\":\"exited\",\"handle\":\"h-9\",\"exit_code\":65,\"duration_ms\":9000,\"lines\":[\"** TEST FAILED **\"]}"}}"#),
        ]
        let (controller, window) = try transcript(started)
        defer { window.isHidden = true }
        let before = bashChipLabels(window)
        XCTAssertEqual(before.count, 1)
        XCTAssertTrue(before.first?.contains("running") == true, before.description)

        controller.update(
            messages: started + waited, toolIndex: [:], streamingText: "", streamingRequestId: nil,
            environment: TranscriptRowEnvironment(values: EnvironmentValues(), model: nil), compact: true)
        RunLoop.main.run(until: Date().addingTimeInterval(0.8))
        let after = bashChipLabels(window)
        let first = try XCTUnwrap(after.first { $0.contains("make test") }, after.description)
        XCTAssertTrue(first.contains("exited 65") && first.contains("9.0 s") && !first.contains("running"), "the wait saw it exit: \(first)")
        XCTAssertTrue(first.contains("** TEST FAILED **"), "its output, as the chip shows it, read with automation on: \(first)")
        XCTAssertTrue(after.contains { $0.contains("wait h-9") }, after.description)
    }
}
