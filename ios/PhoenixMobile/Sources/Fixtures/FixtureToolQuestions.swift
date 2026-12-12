#if DEBUG
import SwiftUI

/// The question tools' fixture: asks answered, answered with the user's own words,
/// dismissed, waiting and refused, and each coordinator question tool's result.
extension FixtureScenario {
    static var questionsScenario: FixtureScenario {
        FixtureScenario(
            id: .questions,
            title: "Questions",
            summary: "ask_user_question in each state, and post, list, withdraw and answer_conversation_question results.",
            screen: .init(
                title: "Questions",
                isOnline: true,
                cacheNote: nil,
                connectionNote: nil,
                storageWarning: nil,
                messages: questionMessages,
                toolIndex: ConversationSession.toolUseIndex(questionMessages),
                streamingText: "",
                statePayload: .object(["type": .string("idle")]),
                presentationMode: "idle",
                requiresAction: false,
                bannerStyle: .info,
                bannerTitle: "Questions fixture",
                bannerDetail: "Each question as the server records it.",
                accessibilityID: "fixture.footer.questions"))
    }

    private static func option(_ label: String, _ description: String) -> JSONValue {
        .object(["label": .string(label), "description": .string(description)])
    }

    private static func ask(_ question: String, header: String, multi: Bool = false, _ options: [JSONValue]) -> JSONValue {
        .object([
            "question": .string(question), "header": .string(header),
            "multiSelect": .bool(multi), "options": .array(options),
        ])
    }

    private static let storeQuestion = ask("Which store should drafts use?", header: "Store", [
        option("SQLite", "One file, queried in place."),
        option("JSON files", "One file per draft."),
    ])
    private static let platformQuestion = ask("Which platforms ship first?", header: "Platforms", multi: true, [
        option("iPhone", "The phone app."),
        option("iPad", "The tablet layout."),
        option("Mac", "Catalyst."),
    ])

    static var questionMessages: [Message] {
        var sequence: Int64 = 0
        func message(
            _ id: String, _ type: String, _ content: JSONValue, display: JSONValue? = nil,
            resolution: QuestionResolution? = nil
        ) -> Message {
            sequence += 1
            var message = Message(
                message_id: id, conversation_id: "fixture-conv", sequence_id: sequence, message_type: type,
                content: content, display_data: display, created_at: "2025-01-02T03:04:15Z")
            message.question_resolution = resolution
            return message
        }
        func call(_ id: String, _ name: String, _ input: JSONValue) -> JSONValue {
            .array([.object(["type": .string("tool_use"), "id": .string(id), "name": .string(name), "input": input])])
        }
        func result(_ id: String, _ text: String, error: Bool = false) -> JSONValue {
            var value: [String: JSONValue] = ["tool_use_id": .string(id), "content": .string(text)]
            if error { value["is_error"] = .bool(true) }
            return .object(value)
        }
        return [
            message("m-ask-answered", "agent", call("q-answered", "ask_user_question", .object(["questions": .array([storeQuestion])]))),
            message("m-answer-1", "user", .object(["text": .string("Here are my answers:\n\"Which store should drafts use?\" = \"SQLite\"")]),
                    resolution: QuestionResolution(ask_message_id: "m-ask-answered", outcome: "answered")),
            message("m-ask-own", "agent", call("q-own", "ask_user_question", .object(["questions": .array([platformQuestion])]))),
            message("m-answer-2", "user", .object(["text": .string("Here are my answers:\n\"Which platforms ship first?\" = \"iPhone, Mac, Vision Pro later\" user notes: Mac only if Catalyst holds up")]),
                    resolution: QuestionResolution(ask_message_id: "m-ask-own", outcome: "answered")),
            message("m-ask-dismissed", "agent", call("q-dismissed", "ask_user_question", .object(["questions": .array([storeQuestion])]))),
            message("m-dismissal", "system", .object(["text": .string("The user dismissed the questions.")]),
                    display: .object(["hidden": .bool(true)]),
                    resolution: QuestionResolution(ask_message_id: "m-ask-dismissed", outcome: "dismissed")),
            message("m-ask-refused", "agent", call("q-refused", "ask_user_question", .object(["questions": .array([])]))),
            message("m-refusal", "tool", result("q-refused", "ask_user_question needs 1-4 questions.", error: true)),
            message("m-post", "agent", call("q-post", "post_user_question", .object(["questions": .array([storeQuestion])]))),
            message("m-post-result", "tool", result("q-post", #"{"request_id":"req-7f3a","status":"posted","next":"Keep working."}"#)),
            message("m-list", "agent", call("q-list", "list_user_questions", .object([:]))),
            message("m-list-result", "tool", result("q-list", #"{"open_questions":[{"request_id":"req-7f3a","asked_at":"2025-01-02T03:04:15+00:00","questions":[{"header":"Store","question":"Which store should drafts use?","options":["SQLite","JSON files"]}]}]}"#)),
            message("m-withdraw", "agent", call("q-withdraw", "withdraw_user_question", .object(["request_id": .string("req-7f3a")]))),
            message("m-withdraw-result", "tool", result("q-withdraw", #"{"request_id":"req-7f3a","status":"withdrawn"}"#)),
            message("m-answer-tool", "agent", call("q-answer", "answer_conversation_question", .object([
                "transcript_id": .string("row-review"), "request_id": .string("req-91c0"),
                "answers": .object(["Which store should drafts use?": .string("SQLite")]),
                "notes": .object(["Which store should drafts use?": .string("Settled by the plan's Authority.")]),
            ]))),
            message("m-answer-tool-result", "tool", result("q-answer", #"{"transcript_id":"row-review","request_id":"req-91c0","status":"answered"}"#)),
            message("m-ask-waiting", "agent", call("q-waiting", "ask_user_question", .object(["questions": .array([storeQuestion, platformQuestion])]))),
        ]
    }
}
#endif
