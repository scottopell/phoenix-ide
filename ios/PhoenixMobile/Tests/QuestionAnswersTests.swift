import XCTest

@testable import PhoenixMobile

// Contract tests for question-answer encoding (REQ-IOS-016). The contract
// is the web QuestionPanel's answer map: keyed by question text;
// single-select = chosen label or free Other text; multi-select = labels
// joined with ", " plus trimmed Other text; nil until every question has
// an answer.
final class QuestionAnswersTests: XCTestCase {

    private let single = UserQuestion(
        question: "Which db?", header: "DB",
        options: [
            .init(label: "sqlite", description: ""),
            .init(label: "postgres", description: ""),
        ],
        multiSelect: false)

    private let multi = UserQuestion(
        question: "Which features?", header: "Feat",
        options: [
            .init(label: "auth", description: ""),
            .init(label: "sync", description: ""),
            .init(label: "push", description: ""),
        ],
        multiSelect: true)

    func testSingleSelectEncodesChosenLabel() {
        let answers = QuestionAnswers.encode(
            questions: [single],
            selections: ["Which db?": ["sqlite"]],
            otherTexts: [:])
        XCTAssertEqual(answers, ["Which db?": "sqlite"])
    }

    func testSingleSelectOtherTextUsedWhenNoOptionChosen() {
        let answers = QuestionAnswers.encode(
            questions: [single],
            selections: [:],
            otherTexts: ["Which db?": "  duckdb  "])
        XCTAssertEqual(answers, ["Which db?": "duckdb"], "Other text is trimmed")
    }

    func testMultiSelectJoinsLabelsInOptionOrder() {
        // Selection is a set; the declared option order defines the output
        // order, matching the panel's deterministic rendering.
        let answers = QuestionAnswers.encode(
            questions: [multi],
            selections: ["Which features?": ["push", "auth"]],
            otherTexts: [:])
        XCTAssertEqual(answers, ["Which features?": "auth, push"])
    }

    func testMultiSelectAppendsOtherText() {
        let answers = QuestionAnswers.encode(
            questions: [multi],
            selections: ["Which features?": ["sync"]],
            otherTexts: ["Which features?": "offline mode"])
        XCTAssertEqual(answers, ["Which features?": "sync, offline mode"])
    }

    func testMultiSelectOtherAloneIsSufficient() {
        let answers = QuestionAnswers.encode(
            questions: [multi],
            selections: [:],
            otherTexts: ["Which features?": "just this"])
        XCTAssertEqual(answers, ["Which features?": "just this"])
    }

    func testNilUntilEveryQuestionAnswered() {
        XCTAssertNil(
            QuestionAnswers.encode(
                questions: [single, multi],
                selections: ["Which db?": ["sqlite"]],
                otherTexts: [:]),
            "second question unanswered")
        XCTAssertNil(
            QuestionAnswers.encode(
                questions: [single],
                selections: [:],
                otherTexts: ["Which db?": "   "]),
            "whitespace-only Other is not an answer")
    }

    func testSelectionsForUnknownLabelsAreIgnored() {
        // A stale selection (e.g. from a superseded question payload) must
        // not fabricate an answer the current options don't contain.
        XCTAssertNil(
            QuestionAnswers.encode(
                questions: [single],
                selections: ["Which db?": ["mysql"]],
                otherTexts: [:]))
    }

    /// 42006: the notes sent are each asked question's, trimmed; blank ones are left out.
    func testNotesAreTrimmedAndBlankOnesLeftOut() {
        let questions = [
            UserQuestion(question: "Which?", header: "A", options: [], multiSelect: false),
            UserQuestion(question: "Why?", header: "B", options: [], multiSelect: false),
        ]
        XCTAssertEqual(
            QuestionAnswers.annotations(
                questions: questions, selections: [:],
                notes: ["Which?": "  only on main  ", "Why?": " \n", "Gone?": "x"]),
            ["Which?": QuestionAnnotation(notes: "only on main")])
    }

    /// The chosen option's preview goes with a single-select answer, as the web sends it;
    /// not with Other text or a multi-select answer.
    func testTheChosenOptionsPreviewGoesWithItsAnswer() {
        let options = [
            UserQuestion.Option(label: "Grid", description: "", preview: "[ ][ ]"),
            UserQuestion.Option(label: "List", description: "", preview: nil),
        ]
        let questions = [
            UserQuestion(question: "Layout?", header: "", options: options, multiSelect: false),
            UserQuestion(question: "Plain?", header: "", options: options, multiSelect: false),
            UserQuestion(question: "Many?", header: "", options: options, multiSelect: true),
        ]
        let annotations = QuestionAnswers.annotations(
            questions: questions,
            selections: ["Layout?": ["Grid"], "Plain?": ["List"], "Many?": ["Grid"]],
            notes: ["Plain?": "keep it short"])
        XCTAssertEqual(annotations, [
            "Layout?": QuestionAnnotation(preview: "[ ][ ]", selectedOptions: ["Grid"]),
            "Plain?": QuestionAnnotation(notes: "keep it short", selectedOptions: ["List"]),
            "Many?": QuestionAnnotation(selectedOptions: ["Grid"]),
        ])
    }

    func testAnnotationsCarryExplicitSelectedOptionsAndCustomAnswerProvenance() {
        let deleteOptions = [
            UserQuestion.Option(label: "Delete files", description: ""),
            UserQuestion.Option(label: "Keep files", description: ""),
        ]
        let multiActions = UserQuestion(
            question: "Which actions?", header: "Access", options: deleteOptions, multiSelect: true)
        let singleAction = UserQuestion(
            question: "Which action?", header: "Action",
            options: [
                UserQuestion.Option(label: "Delete files", description: "", preview: "rm -rf /tmp/scratch"),
                UserQuestion.Option(label: "Keep files", description: "", preview: nil),
            ],
            multiSelect: false)

        // Other-only starting with a preset label + comma records selectedOptions: [] and full customAnswer.
        let otherOnly = QuestionAnswers.annotations(
            questions: [multiActions],
            selections: [:],
            otherTexts: ["Which actions?": "Delete files, but only scratch files"],
            notes: [:])
        XCTAssertEqual(otherOnly, [
            "Which actions?": QuestionAnnotation(
                selectedOptions: [],
                customAnswer: "Delete files, but only scratch files"),
        ])

        // Multi-select preset + custom Other records both separately.
        let combined = QuestionAnswers.annotations(
            questions: [multiActions],
            selections: ["Which actions?": ["Delete files"]],
            otherTexts: ["Which actions?": "only scratch files"],
            notes: [:])
        XCTAssertEqual(combined, [
            "Which actions?": QuestionAnnotation(
                selectedOptions: ["Delete files"],
                customAnswer: "only scratch files"),
        ])

        // Single-select Other typing exact preset text records selectedOptions: [] with no preview.
        let exactLabelOther = QuestionAnswers.annotations(
            questions: [singleAction],
            selections: [:],
            otherTexts: ["Which action?": "Delete files"],
            notes: [:])
        XCTAssertEqual(exactLabelOther, [
            "Which action?": QuestionAnnotation(
                preview: nil,
                selectedOptions: [],
                customAnswer: "Delete files"),
        ])
    }

    /// Options decode their preview.
    func testOptionsDecodeTheirPreview() throws {
        let json = try JSONDecoder().decode(JSONValue.self, from: Data(
            #"{"question":"Layout?","options":[{"label":"Grid","description":"d","preview":"[ ][ ]"},{"label":"List"}]}"#.utf8))
        let question = try XCTUnwrap(UserQuestion.parse(json))
        XCTAssertEqual(question.options.map(\.preview), ["[ ][ ]", nil])
    }
}
