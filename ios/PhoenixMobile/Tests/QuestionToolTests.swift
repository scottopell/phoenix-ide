import XCTest

@testable import PhoenixMobile

/// The question tools in the transcript: asks joined to what settled them by identity only.
final class QuestionToolTests: XCTestCase {
    private let messages = FixtureScenario.questionMessages

    func testAnAskIsSettledOnlyByTheMessageThatNamesIt() {
        let settlements = QuestionSettlements(messages)
        func status(_ ask: String, _ call: String) -> QuestionStatus {
            QuestionStatus(settlements: settlements, askMessageID: ask, callID: call)
        }
        guard case .answered(let text) = status("m-ask-answered", "q-answered") else { return XCTFail("answered") }
        XCTAssertTrue(text.contains("\"SQLite\""))
        XCTAssertEqual(status("m-ask-dismissed", "q-dismissed"), .dismissed)
        XCTAssertEqual(status("m-ask-refused", "q-refused"), .failed)
        XCTAssertEqual(status("m-ask-waiting", "q-waiting"), .waiting)
        // Drawn apart from its transcript, an ask is not known to be settled.
        XCTAssertEqual(QuestionStatus(settlements: settlements, askMessageID: nil, callID: nil), .waiting)
    }

    func testAnAnswerWithoutItsResolutionDoesNotSettleAnAsk() {
        var unlinked = messages
        if let index = unlinked.firstIndex(where: { $0.message_id == "m-answer-1" }) {
            unlinked[index].question_resolution = nil
        }
        XCTAssertEqual(
            QuestionStatus(settlements: QuestionSettlements(unlinked), askMessageID: "m-ask-answered", callID: "q-answered"),
            .waiting)
    }

    func testAnUnknownOutcomeDecodesAndSettlesNothing() throws {
        let message = try JSONDecoder().decode(Message.self, from: Data(#"""
            {"message_id":"m","sequence_id":1,"message_type":"user","content":{"text":"x"},
             "question_resolution":{"ask_message_id":"m-ask","outcome":"superseded"}}
            """#.utf8))
        XCTAssertEqual(message.question_resolution, QuestionResolution(ask_message_id: "m-ask", outcome: nil))
        XCTAssertEqual(QuestionStatus(settlements: QuestionSettlements([message]), askMessageID: "m-ask", callID: nil), .waiting)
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
