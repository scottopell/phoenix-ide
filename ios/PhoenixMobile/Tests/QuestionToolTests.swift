import XCTest

@testable import PhoenixMobile

/// The question tools in the transcript: asks joined to what settled them by identity only.
final class QuestionToolTests: XCTestCase {
    private let messages = FixtureScenario.questionMessages

    func testAnAskIsSettledOnlyByTheMessageThatNamesIt() {
        let settlements = QuestionSettlements(messages)
        func status(_ ask: String, _ call: String) -> QuestionStatus {
            QuestionStatus(settlements: settlements, askMessageID: ask)
        }
        guard case .answered(let text) = status("m-ask-answered", "q-answered") else { return XCTFail("answered") }
        XCTAssertTrue(text.contains("\"SQLite\""))
        XCTAssertEqual(status("m-ask-dismissed", "q-dismissed"), .dismissed)
        XCTAssertEqual(status("m-ask-refused", "q-refused"), .failed)
        XCTAssertEqual(status("m-ask-waiting", "q-waiting"), .waiting)
        // Drawn apart from its transcript, an ask is not known to be settled.
        XCTAssertEqual(QuestionStatus(settlements: settlements, askMessageID: nil), .waiting)
    }

    func testAnAnswerWithoutItsResolutionDoesNotSettleAnAsk() {
        var unlinked = messages
        if let index = unlinked.firstIndex(where: { $0.message_id == "m-answer-1" }) {
            unlinked[index].question_resolution = nil
        }
        XCTAssertEqual(
            QuestionStatus(settlements: QuestionSettlements(unlinked), askMessageID: "m-ask-answered"),
            .waiting)
    }

    func testAnUnknownOutcomeDecodesAndSettlesNothing() throws {
        let message = try JSONDecoder().decode(Message.self, from: Data(#"""
            {"message_id":"m","sequence_id":1,"message_type":"user","content":{"text":"x"},
             "question_resolution":{"ask_message_id":"m-ask","outcome":"superseded"}}
            """#.utf8))
        XCTAssertEqual(
            message.question_resolution, QuestionResolution(ask_message_id: "m-ask", outcome: .unknown("superseded")))
        XCTAssertEqual(QuestionStatus(settlements: QuestionSettlements([message]), askMessageID: "m-ask"), .waiting)
        // A cached transcript writes the message back, and reads it again as it was.
        let reread = try JSONDecoder().decode(Message.self, from: JSONEncoder().encode(message))
        XCTAssertEqual(reread, message)
        let written = try JSONSerialization.jsonObject(with: JSONEncoder().encode(message)) as? [String: Any]
        XCTAssertEqual((written?["question_resolution"] as? [String: Any])?["outcome"] as? String, "superseded")
    }

    func testAnAnswerThatDoesNotReadMarksNoOption() throws {
        let question = try XCTUnwrap(UserQuestion.parse(.object([
            "question": .string("Q?"), "header": .string(""),
            "options": .array([.object(["label": .string("A")]), .object(["label": .string("B")])]),
        ])))
        for text in ["I'll go with A", "\"Q?\" = A", "\"Other?\" = \"A\"", ""] {
            XCTAssertNil(QuestionUseCard.choice(for: question, status: .answered(text)), text)
        }
        XCTAssertEqual(QuestionUseCard.choice(for: question, status: .answered("\"Q?\" = \"A\""))?.labels, ["A"])
        XCTAssertNil(QuestionUseCard.choice(for: question, status: .waiting))
    }

    func testARefusalBelongsToItsOwnAskWhenACallIdIsReused() throws {
        var messages = messages
        // A later ask reuses the refused ask's call id, and is answered.
        let refused = try XCTUnwrap(messages.first { $0.message_id == "m-ask-refused" })
        var again = refused
        again.message_id = "m-ask-again"
        again.sequence_id = 100
        var answer = try XCTUnwrap(messages.first { $0.message_id == "m-answer-1" })
        answer.message_id = "m-answer-again"
        answer.sequence_id = 101
        answer.question_resolution = QuestionResolution(ask_message_id: "m-ask-again", outcome: .answered)
        messages += [again, answer]
        let settlements = QuestionSettlements(messages)
        XCTAssertEqual(QuestionStatus(settlements: settlements, askMessageID: "m-ask-refused"), .failed)
        guard case .answered = QuestionStatus(settlements: settlements, askMessageID: "m-ask-again") else {
            return XCTFail("the later ask is answered")
        }
    }

    func testEachTranscriptsRefusalsStayItsOwn() throws {
        func agent(_ id: String, _ sequence: Int, call: String) throws -> Message {
            try JSONDecoder().decode(Message.self, from: Data(#"""
                {"message_id":"\#(id)","sequence_id":\#(sequence),"message_type":"agent",
                 "content":[{"type":"tool_use","id":"\#(call)","name":"ask_user_question","input":{"questions":[]}}]}
                """#.utf8))
        }
        let refusal = try JSONDecoder().decode(Message.self, from: Data(
            #"{"message_id":"r","sequence_id":20,"message_type":"tool","content":{"tool_use_id":"q","content":"no","is_error":true}}"#.utf8))
        // Context A: ask at 10, refused at 20. Context B: an ask reusing the id at 15.
        let settlements = QuestionSettlements(transcripts: [[try agent("a-ask", 10, call: "q"), refusal], [try agent("b-ask", 15, call: "q")]])
        XCTAssertEqual(QuestionStatus(settlements: settlements, askMessageID: "a-ask"), .failed)
        XCTAssertEqual(QuestionStatus(settlements: settlements, askMessageID: "b-ask"), .waiting)
    }

    func testAMultilineAnswerIsReadWhole() {
        let text = "Here are my answers:\n\"Q?\" = \"first line\nsecond line\" user notes: n\n\"R?\" = \"A\""
        XCTAssertEqual(QuestionSettlements.answer(to: "Q?", in: text), "first line\nsecond line")
        XCTAssertEqual(QuestionSettlements.answer(to: "R?", in: text), "A")
        XCTAssertEqual(QuestionSettlements.answer(to: "Q?", in: "\"Q?\" = \"one\ntwo\""), "one\ntwo")
    }

    @MainActor
    func testAnAnswerArrivingLiveSettlesItsAsk() throws {
        DiskStore.baseDirectory = FileManager.default.temporaryDirectory
            .appendingPathComponent("phoenix-question-tests-\(UUID().uuidString)")
        let session = ConversationSession(
            conversationId: "fixture-conv",
            api: PhoenixAPI(baseURL: URL(string: "https://phoenix.invalid")!, password: nil, allowSelfSigned: false)!,
            connectivity: ConnectivityMonitor())
        let ask = try XCTUnwrap(messages.first { $0.message_id == "m-ask-answered" })
        let conversation = try JSONDecoder().decode(Conversation.self, from: Data(#"{"id":"fixture-conv"}"#.utf8))
        session.receive(.initSnapshot(.init(
            conversation: conversation, messages: [ask], agentWorking: false, presentationMode: "idle",
            lastSequenceId: 1, pendingAnchorSequenceId: 1, pendingEvents: [], pendingTruncated: false)))
        XCTAssertEqual(QuestionStatus(settlements: session.questionSettlements, askMessageID: "m-ask-answered"), .waiting)
        var answer = try XCTUnwrap(messages.first { $0.message_id == "m-answer-1" })
        answer.sequence_id = 2
        session.receive(.message(seq: 2, message: answer))
        guard case .answered = QuestionStatus(settlements: session.questionSettlements, askMessageID: "m-ask-answered") else {
            return XCTFail("a live answer settles its ask")
        }
    }

    func testALabelWithACommaStaysOneChoice() {
        let question = UserQuestion(
            question: "Which?", header: "",
            options: [.init(label: "Read, write", description: ""), .init(label: "Search", description: "")],
            multiSelect: true)
        let answer = QuestionAnswers.encode(
            questions: [question], selections: ["Which?": ["Read, write", "Search"]], otherTexts: [:])?["Which?"]
        XCTAssertEqual(answer, "Read, write, Search")
        let both = QuestionSettlements.chosen(question, answer: "Read, write, Search")
        XCTAssertEqual(both.labels, ["Read, write", "Search"])
        XCTAssertNil(both.own)
        let withOwn = QuestionSettlements.chosen(question, answer: "Read, write, my own, words")
        XCTAssertEqual(withOwn.labels, ["Read, write"])
        XCTAssertEqual(withOwn.own, "my own, words")
        let prefixed = UserQuestion(
            question: "P?", header: "",
            options: [.init(label: "Read", description: ""), .init(label: "Read, write", description: "")],
            multiSelect: true)
        XCTAssertEqual(QuestionSettlements.chosen(prefixed, answer: "Read, write").labels, ["Read, write"])
        XCTAssertEqual(QuestionSettlements.chosen(prefixed, answer: "Read, Read, write").labels, ["Read", "Read, write"])
        // The web writes the chosen labels in click order.
        let web = UserQuestion(
            question: "W?", header: "",
            options: [.init(label: "A", description: ""), .init(label: "B", description: "")], multiSelect: true)
        let clicked = QuestionSettlements.chosen(web, answer: "B, A")
        XCTAssertEqual(clicked.labels, ["A", "B"])
        XCTAssertNil(clicked.own)
        XCTAssertEqual(QuestionSettlements.chosen(web, answer: "B, mine").own, "mine")
    }

    func testWhatWasChosenIsReadFromTheAnswerLine() throws {
        let store = try XCTUnwrap(UserQuestion.parse(.object([
            "question": .string("Q?"), "header": .string(""),
            "options": .array([.object(["label": .string("A")]), .object(["label": .string("B")])]),
        ])))
        let multi = UserQuestion(question: "M?", header: "", options: store.options, multiSelect: true)
        let text = "Here are my answers:\n\"Q?\" = \"B\" selected preview:\ncode\n\"M?\" = \"A, mine\" user notes: n"
        XCTAssertEqual(QuestionSettlements.answer(to: "Q?", in: text), "B")
        XCTAssertEqual(QuestionSettlements.answer(to: "M?", in: text), "A, mine")
        XCTAssertNil(QuestionSettlements.answer(to: "Other?", in: text))
        XCTAssertEqual(QuestionSettlements.chosen(store, answer: "B").labels, ["B"])
        XCTAssertEqual(QuestionSettlements.chosen(store, answer: "free text").own, "free text")
        let both = QuestionSettlements.chosen(multi, answer: "A, mine")
        XCTAssertEqual(both.labels, ["A"])
        XCTAssertEqual(both.own, "mine")
    }

    func testProvenanceFormattedAnswersAreReadForPresetsCustomAndMultiline() throws {
        let single = try XCTUnwrap(UserQuestion.parse(.object([
            "question": .string("Which library?"), "header": .string("Deps"),
            "options": .array([.object(["label": .string("lodash")]), .object(["label": .string("date-fns")])]),
        ])))
        let multi = UserQuestion(
            question: "Which ops?", header: "Ops",
            options: [.init(label: "Read, write", description: ""), .init(label: "Search", description: "")],
            multiSelect: true)
        let text = """
        Here are my answers:
        Agent question (Deps): "Which library?"
        User selected preset: "lodash"
        Agent-authored option preview:
        code preview
        User-written note: only for dates

        Agent question (Ops): "Which ops?"
        User selected presets: "Read, write", "Search"
        User-written answer: "my own, words"

        Agent question: "Notes?"
        User-written answer: "first line
        second line"
        User-written note: keep it short

        Note: Preset options and previews are agent-authored; selecting a preset confirms the chosen option, not incidental caveats or unrequested safeguards in agent-authored text. Only user-written answers and notes are the user's own words.
        """
        XCTAssertEqual(QuestionSettlements.answer(to: "Which library?", in: text), "lodash")
        XCTAssertEqual(QuestionUseCard.choice(for: single, status: .answered(text))?.labels, ["lodash"])
        XCTAssertNil(QuestionUseCard.choice(for: single, status: .answered(text))?.own)

        let multiChoice = try XCTUnwrap(QuestionUseCard.choice(for: multi, status: .answered(text)))
        XCTAssertEqual(multiChoice.labels, ["Read, write", "Search"])
        XCTAssertEqual(multiChoice.own, "my own, words")

        XCTAssertEqual(QuestionSettlements.answer(to: "Notes?", in: text), "first line\nsecond line")

        let coordinatorText = """
        The Coordinator answered your questions for the user:
        Agent question (Deps): "Which library?"
        Coordinator selected preset: "date-fns"
        Coordinator-written note: per user preference
        """
        XCTAssertEqual(QuestionSettlements.answer(to: "Which library?", in: coordinatorText), "date-fns")
    }

    func testProvenancePreservesEmbeddedQuotesInPresetLabelsAndOtherOnlyProvenance() throws {
        let quotedLabel = #"Use "a", "b""#
        let single = UserQuestion(
            question: "Which syntax?", header: "Syntax",
            options: [.init(label: quotedLabel, description: ""), .init(label: "Plain", description: "")],
            multiSelect: false)
        let multi = UserQuestion(
            question: "Which modes?", header: "Modes",
            options: [.init(label: quotedLabel, description: ""), .init(label: "Plain", description: "")],
            multiSelect: true)

        // Singular preset containing `", "` stays intact without splitting.
        let singleText = """
        Here are my answers:
        Agent question (Syntax): "Which syntax?"
        User selected preset: "Use "a", "b""
        """
        XCTAssertEqual(QuestionSettlements.answer(to: "Which syntax?", in: singleText), quotedLabel)
        let singleChoice = try XCTUnwrap(QuestionUseCard.choice(for: single, status: .answered(singleText)))
        XCTAssertEqual(singleChoice.labels, [quotedLabel])
        XCTAssertNil(singleChoice.own)

        // Multi-select plural presets where one label contains `", "` selects both cleanly.
        let pluralText = """
        Here are my answers:
        Agent question (Modes): "Which modes?"
        User selected presets: "Use "a", "b"", "Plain"
        """
        let pluralChoice = try XCTUnwrap(QuestionUseCard.choice(for: multi, status: .answered(pluralText)))
        XCTAssertEqual(pluralChoice.labels, [quotedLabel, "Plain"])
        XCTAssertNil(pluralChoice.own)

        // Multi-select preset with embedded `", "` plus custom Other text preserves both.
        let mixedText = """
        Here are my answers:
        Agent question (Modes): "Which modes?"
        User selected preset: "Use "a", "b""
        User-written answer: "custom fallback"
        """
        let mixedChoice = try XCTUnwrap(QuestionUseCard.choice(for: multi, status: .answered(mixedText)))
        XCTAssertEqual(mixedChoice.labels, [quotedLabel])
        XCTAssertEqual(mixedChoice.own, "custom fallback")

        // Other-only answer whose text matches a preset label stays own answer, not selected preset.
        let otherOnlyText = """
        Here are my answers:
        Agent question (Syntax): "Which syntax?"
        User-written answer: "Plain"
        """
        let otherOnlyChoice = try XCTUnwrap(QuestionUseCard.choice(for: single, status: .answered(otherOnlyText)))
        XCTAssertTrue(otherOnlyChoice.labels.isEmpty)
        XCTAssertEqual(otherOnlyChoice.own, "Plain")
    }

    func testCoordinatorQuestionResults() {
        XCTAssertEqual(
            QuestionToolResult(toolName: "post_user_question", text: #"{"request_id":"r","status":"posted","next":"x"}"#),
            .status(requestID: "r", status: "posted"))
        XCTAssertEqual(
            QuestionToolResult(toolName: "withdraw_user_question", text: #"{"request_id":"r","status":"withdrawn"}"#)?.summary,
            "Withdrawn")
        guard case .open(let open) = QuestionToolResult(
            toolName: "list_user_questions",
            text: #"{"open_questions":[{"request_id":"r","asked_at":"t","questions":[{"header":"H","question":"Q?","options":["A","B"]}]}]}"#)
        else { return XCTFail("open") }
        XCTAssertEqual(open.first?.questions.first?.options, ["A", "B"])
        XCTAssertEqual(QuestionToolResult(toolName: "list_user_questions", text: #"{"open_questions":[]}"#)?.summary, "No open questions")
        XCTAssertNil(QuestionToolResult(toolName: "post_user_question", text: "question not posted: x"))
        XCTAssertNil(QuestionToolResult(toolName: "think", text: #"{"request_id":"r","status":"posted"}"#))
    }

    func testWhichCardsDrawTheQuestionTools() {
        let index = ConversationSession.toolUseIndex(messages)
        for message in messages where message.message_type == "tool" {
            let toolUse = message.content["tool_use_id"]?.stringValue.flatMap { index[$0] }
            let card = ToolResultCard(content: message.content, toolUse: toolUse, displayData: nil)
            switch (toolUse?.name, card) {
            case ("ask_user_question", .generic), (_, .questionTool): break
            default: XCTFail("\(message.message_id) drew \(card)")
            }
        }
        for message in messages where message.message_type == "agent" {
            let block = message.content.arrayValue![0]
            switch (block["name"]?.stringValue, ToolCallCard(block)) {
            case ("ask_user_question", .question(posted: false)), ("post_user_question", .question(posted: true)),
                 ("answer_conversation_question", .answerQuestion), ("list_user_questions", .generic),
                 ("withdraw_user_question", .generic):
                break
            default: XCTFail("\(message.message_id)")
            }
        }
    }
}
