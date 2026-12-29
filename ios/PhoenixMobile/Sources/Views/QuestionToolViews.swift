import SwiftUI

/// How the transcript's structured questions were settled, joined by identity only: a
/// settling message names its ask's message (`question_resolution`, REQ-AUQ-014), and a
/// failed ask has an error result for its call. An ask with neither is still waiting.
struct QuestionSettlements: Equatable {
    enum Settlement: Equatable {
        /// The settling message's text, which says what was chosen.
        case answered(String)
        case dismissed
    }

    var byAskMessage: [String: Settlement] = [:]
    /// Asks refused before they were asked, by the message that made them.
    var failedAsks: Set<String> = []

    static let none = QuestionSettlements()

    init() {}

    init(_ messages: [Message]) {
        // Each ask's call, to the message that made it, the latest for a reused id.
        var askOfCall: [String: String] = [:]
        for message in messages.sorted(by: { $0.sequence_id < $1.sequence_id }) {
            if let resolution = message.question_resolution {
                switch resolution.outcome {
                case .answered: byAskMessage[resolution.ask_message_id] = .answered(Self.text(message.content))
                case .dismissed: byAskMessage[resolution.ask_message_id] = .dismissed
                case .unknown: break
                }
            }
            if message.message_type == "agent", let blocks = message.content.arrayValue {
                for block in blocks where block["type"]?.stringValue == "tool_use"
                    && block["name"]?.stringValue == "ask_user_question"
                {
                    if let id = block["id"]?.stringValue { askOfCall[id] = message.message_id }
                }
            }
            if message.message_type == "tool" {
                let content = message.content
                let isError = content["is_error"]?.boolValue ?? (content["error"] != nil && content["error"] != .null)
                if isError, let id = content["tool_use_id"]?.stringValue, let ask = askOfCall[id] {
                    failedAsks.insert(ask)
                }
            }
        }
    }

    /// Each transcript's own, merged: a call id is a transcript's, and sequences of
    /// different transcripts interleave, so one is never read through another.
    init(transcripts: [[Message]]) {
        self = transcripts.reduce(QuestionSettlements()) { $0.merging(QuestionSettlements($1)) }
    }

    func merging(_ other: QuestionSettlements) -> QuestionSettlements {
        var merged = self
        merged.byAskMessage.merge(other.byAskMessage) { mine, _ in mine }
        merged.failedAsks.formUnion(other.failedAsks)
        return merged
    }

    private static func text(_ content: JSONValue) -> String {
        if let text = content.stringValue { return text }
        if let text = content["text"]?.stringValue { return text }
        return (content.arrayValue ?? []).compactMap { $0["text"]?.stringValue }.joined(separator: "\n")
    }

    private struct ParsedProvenance {
        var presets: [String]
        var own: String?
    }

    /// The answer given to `question`, as `render_question_answers` writes it.
    /// Reads both the provenance-labeled format (`Agent question ...: "<question>"`
    /// followed by selected preset and/or written-answer lines) and the legacy
    /// `"<question>" = "<answer>"` format for older transcripts.
    /// The answer may span lines, as a typed answer can.
    static func answer(to question: String, in text: String) -> String? {
        if let parsed = parseProvenance(to: question, in: text, knownOptions: nil) {
            var parts = parsed.presets
            if let own = parsed.own { parts.append(own) }
            return parts.joined(separator: ", ")
        }
        let prefix = "\"\(question)\" = \""
        var searchFrom = text.startIndex
        while let start = text.range(of: prefix, range: searchFrom..<text.endIndex) {
            defer { searchFrom = start.upperBound }
            // At the start of a line only.
            guard start.lowerBound == text.startIndex || text[text.index(before: start.lowerBound)] == "\n" else { continue }
            let rest = text[start.upperBound...]
            let ends = ["\" selected preview:", "\" user notes:", "\" notes:", "\"\n\""].compactMap { rest.range(of: $0)?.lowerBound }
            if let end = ends.min() { return String(rest[..<end]) }
            if rest.hasSuffix("\"") { return String(rest.dropLast()) }
        }
        return nil
    }

    /// Direct choice extraction for provenance-formatted answers, preserving both
    /// embedded `", "` sequences in option labels and explicit Other-only provenance.
    static func provenanceChoice(for question: UserQuestion, in text: String) -> (labels: Set<String>, own: String?)? {
        let optionLabels = question.options.map(\.label)
        guard let parsed = parseProvenance(to: question.question, in: text, knownOptions: optionLabels) else {
            return nil
        }
        let known = Set(optionLabels)
        return (Set(parsed.presets.filter(known.contains)), parsed.own)
    }

    /// Parse `"<l1>", "<l2>", ...` using known option labels when available (longest
    /// unused label first) so labels containing literal `", "` stay intact.
    private static func parsePluralPresets(_ quotedLine: Substring, knownOptions: [String]?) -> [String]? {
        guard quotedLine.hasPrefix("\"") && quotedLine.hasSuffix("\"") && quotedLine.count >= 2 else {
            return nil
        }
        if let knownOptions, !knownOptions.isEmpty {
            var rest = quotedLine
            var parsed: [String] = []
            var used: Set<String> = []
            while !rest.isEmpty {
                let fits = knownOptions.filter { label in
                    guard !used.contains(label) else { return false }
                    let quoted = "\"\(label)\""
                    return rest == quoted || rest.hasPrefix(quoted + ", ")
                }
                guard let label = fits.max(by: { $0.count < $1.count }) else { break }
                parsed.append(label)
                used.insert(label)
                let quoted = "\"\(label)\""
                rest = rest == quoted ? "" : rest.dropFirst(quoted.count + 2)
            }
            if rest.isEmpty && !parsed.isEmpty {
                return parsed
            }
        }
        let inner = quotedLine.dropFirst().dropLast()
        return inner.components(separatedBy: "\", \"")
    }

    private static func parseProvenance(
        to question: String,
        in text: String,
        knownOptions: [String]?
    ) -> ParsedProvenance? {
        let needle = ": \"\(question)\"\n"
        var searchFrom = text.startIndex
        while let match = text.range(of: needle, range: searchFrom..<text.endIndex) {
            defer { searchFrom = match.upperBound }
            let lineStart = text[..<match.lowerBound].lastIndex(of: "\n").map { text.index(after: $0) } ?? text.startIndex
            let headerPrefix = text[lineStart..<match.lowerBound]
            let isQuestionLine = headerPrefix == "Agent question"
                || (headerPrefix.hasPrefix("Agent question (") && headerPrefix.hasSuffix(")"))
            guard isQuestionLine else { continue }

            var rest = text[match.upperBound...]
            var presets: [String] = []
            var own: String?

            let singularPrefixes = [
                "User selected preset: ",
                "Coordinator selected preset: ",
            ]
            let pluralPrefixes = [
                "User selected presets: ",
                "Coordinator selected presets: ",
            ]
            if let prefix = singularPrefixes.first(where: { rest.hasPrefix($0) }) {
                let afterPrefix = rest.dropFirst(prefix.count)
                let lineEnd = afterPrefix.firstIndex(of: "\n") ?? afterPrefix.endIndex
                let quotedLine = afterPrefix[..<lineEnd]
                if quotedLine.hasPrefix("\"") && quotedLine.hasSuffix("\"") && quotedLine.count >= 2 {
                    // Singular preset: never split on `", "` so embedded quotes stay verbatim.
                    presets.append(String(quotedLine.dropFirst().dropLast()))
                }
                rest = lineEnd < afterPrefix.endIndex ? afterPrefix[afterPrefix.index(after: lineEnd)...] : ""
            } else if let prefix = pluralPrefixes.first(where: { rest.hasPrefix($0) }) {
                let afterPrefix = rest.dropFirst(prefix.count)
                let lineEnd = afterPrefix.firstIndex(of: "\n") ?? afterPrefix.endIndex
                let quotedLine = afterPrefix[..<lineEnd]
                if let parsed = parsePluralPresets(quotedLine, knownOptions: knownOptions) {
                    presets.append(contentsOf: parsed)
                }
                rest = lineEnd < afterPrefix.endIndex ? afterPrefix[afterPrefix.index(after: lineEnd)...] : ""
            }

            let customPrefixes = [
                "User-written answer: \"",
                "Coordinator-written answer: \"",
            ]
            if let prefix = customPrefixes.first(where: { rest.hasPrefix($0) }) {
                let afterPrefix = rest.dropFirst(prefix.count)
                let ends = [
                    "\"\nAgent-authored option preview:",
                    "\"\nUser-written note: ",
                    "\"\nCoordinator-written note: ",
                    "\"\n\nAgent question",
                    "\"\n\nNote: ",
                ].compactMap { afterPrefix.range(of: $0)?.lowerBound }
                if let end = ends.min() {
                    own = String(afterPrefix[..<end])
                } else if afterPrefix.hasSuffix("\"") {
                    own = String(afterPrefix.dropLast())
                }
            }

            if !presets.isEmpty || own != nil {
                return ParsedProvenance(presets: presets, own: own)
            }
        }
        return nil
    }

    /// The labels of `question` its answer chose; any other text is an answer of the
    /// user's own.
    static func chosen(_ question: UserQuestion, answer: String) -> (labels: Set<String>, own: String?) {
        let labels = Set(question.options.map(\.label))
        if labels.contains(answer) { return ([answer], nil) }
        guard question.multiSelect else { return ([], answer) }
        // The answer is the chosen labels joined by ", ", in the options' order from this
        // app and in click order from the web, then the user's own text. Labels are matched
        // whole, so one with a comma stays one.
        var rest = Substring(answer)
        var chosen: Set<String> = []
        // At each step, the longest label not yet taken that the answer goes on with, whole.
        while !rest.isEmpty {
            let fits = question.options.map(\.label).filter { label in
                !chosen.contains(label) && (rest == label || rest.hasPrefix(label + ", "))
            }
            guard let label = fits.max(by: { $0.count < $1.count }) else { break }
            chosen.insert(label)
            rest = rest == label ? "" : rest.dropFirst(label.count + 2)
        }
        return (chosen, rest.isEmpty ? nil : String(rest))
    }
}

private struct QuestionSettlementsKey: EnvironmentKey {
    static let defaultValue = QuestionSettlements.none
}

extension EnvironmentValues {
    var questionSettlements: QuestionSettlements {
        get { self[QuestionSettlementsKey.self] }
        set { self[QuestionSettlementsKey.self] = newValue }
    }
}

/// Where an ask stands.
enum QuestionStatus: Equatable {
    case waiting
    case answered(String)
    case dismissed
    case failed

    init(settlements: QuestionSettlements, askMessageID: String?) {
        guard let askMessageID else { self = .waiting; return }
        switch settlements.byAskMessage[askMessageID] {
        case .answered(let text): self = .answered(text)
        case .dismissed: self = .dismissed
        case nil: self = settlements.failedAsks.contains(askMessageID) ? .failed : .waiting
        }
    }

    var label: String {
        switch self {
        case .waiting: "Waiting for an answer"
        case .answered: "Answered"
        case .dismissed: "Dismissed without an answer"
        case .failed: "Not asked: the questions were refused"
        }
    }
}

/// An ask_user_question or post_user_question call: its questions and options, and for
/// an ask, where it stands and what was chosen. The answer's own message is drawn as it is.
struct QuestionUseCard: View {
    let block: JSONValue
    /// The message the call is in; nil where it is drawn apart from its transcript.
    let messageID: String?
    /// A post's answer comes later, in a message of its own: its card says it was posted.
    let posted: Bool
    @Environment(\.questionSettlements) private var settlements

    private var questions: [UserQuestion] {
        (block["input"]?["questions"]?.arrayValue ?? []).compactMap(UserQuestion.parse)
    }

    private var status: QuestionStatus {
        QuestionStatus(settlements: settlements, askMessageID: messageID)
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 8) {
            HStack(spacing: 6) {
                Image(systemName: "questionmark.bubble")
                    .foregroundStyle(.secondary)
                Text(block["name"]?.stringValue ?? "question")
                    .font(.caption.monospaced().bold())
                Spacer(minLength: 4)
                if !posted { statusLabel }
            }
            ForEach(Array(questions.enumerated()), id: \.offset) { _, question in
                questionView(question)
            }
        }
        .padding(8)
        .frame(maxWidth: .infinity, alignment: .leading)
        .background(Color(.tertiarySystemBackground))
        .overlay(RoundedRectangle(cornerRadius: 8).strokeBorder(Color(.separator), lineWidth: 0.5))
        .clipShape(RoundedRectangle(cornerRadius: 8))
        .accessibilityElement(children: .contain)
        .accessibilityIdentifier("tool.question.use")
    }

    private var statusLabel: some View {
        let (symbol, color): (String, Color) = switch status {
        case .waiting: ("hourglass", .secondary)
        case .answered: ("checkmark.circle.fill", .green)
        case .dismissed: ("xmark.circle", .secondary)
        case .failed: ("exclamationmark.triangle.fill", .red)
        }
        return Label(status.label, systemImage: symbol)
            .font(.caption2)
            .foregroundStyle(color)
            .accessibilityIdentifier("tool.question.status")
    }

    /// What the answer chose for `question`: nil unless its line reads, so nothing is
    /// marked that the answer does not say.
    static func choice(for question: UserQuestion, status: QuestionStatus) -> (labels: Set<String>, own: String?)? {
        guard case .answered(let text) = status else { return nil }
        if let provenance = QuestionSettlements.provenanceChoice(for: question, in: text) {
            return provenance
        }
        guard let answer = QuestionSettlements.answer(to: question.question, in: text) else {
            return nil
        }
        return QuestionSettlements.chosen(question, answer: answer)
    }

    @ViewBuilder
    private func questionView(_ question: UserQuestion) -> some View {
        let chosen = Self.choice(for: question, status: status)
        VStack(alignment: .leading, spacing: 4) {
            if !question.header.isEmpty {
                Text(question.header.uppercased())
                    .font(.caption2.weight(.semibold))
                    .foregroundStyle(.secondary)
            }
            Text(question.question)
                .font(.callout)
                .toolTextSelectable(question.question)
            ForEach(question.options, id: \.label) { option in
                let picked = chosen?.labels.contains(option.label) == true
                HStack(alignment: .firstTextBaseline, spacing: 6) {
                    Image(systemName: picked ? "checkmark.circle.fill" : (question.multiSelect ? "square" : "circle"))
                        .font(.caption)
                        .foregroundStyle(picked ? Color.green : Color.secondary)
                    VStack(alignment: .leading, spacing: 1) {
                        Text(option.label)
                            .font(.caption.weight(picked ? .semibold : .regular))
                        if !option.description.isEmpty {
                            Text(option.description)
                                .font(.caption2)
                                .foregroundStyle(.secondary)
                        }
                    }
                }
                .accessibilityElement(children: .combine)
                .accessibilityAddTraits(picked ? .isSelected : [])
            }
            if let own = chosen?.own {
                Label("Own answer: \(own)", systemImage: "text.bubble")
                    .font(.caption)
                    .foregroundStyle(.green)
            }
        }
    }
}

/// answer_conversation_question: the answers the Coordinator gave a watched conversation.
struct AnswerQuestionUseCard: View {
    let block: JSONValue

    var body: some View {
        let input = block["input"]
        let answers = (input?["answers"]?.objectValue ?? [:]).compactMapValues(\.stringValue).sorted { $0.key < $1.key }
        VStack(alignment: .leading, spacing: 6) {
            HStack(spacing: 6) {
                Image(systemName: "arrowshape.turn.up.left")
                    .foregroundStyle(.secondary)
                Text("answer_conversation_question")
                    .font(.caption.monospaced().bold())
                Spacer(minLength: 4)
                if let request = input?["request_id"]?.stringValue {
                    Text(request)
                        .font(.caption2.monospaced())
                        .foregroundStyle(.tertiary)
                        .lineLimit(1)
                        .truncationMode(.middle)
                }
            }
            ForEach(answers, id: \.key) { question, answer in
                VStack(alignment: .leading, spacing: 1) {
                    Text(question).font(.caption).foregroundStyle(.secondary)
                    Text(answer).font(.callout).toolTextSelectable(answer)
                    if let note = input?["notes"]?[question]?.stringValue, !note.isEmpty {
                        Text(note).font(.caption2).foregroundStyle(.secondary)
                    }
                }
                .accessibilityElement(children: .combine)
            }
        }
        .padding(8)
        .frame(maxWidth: .infinity, alignment: .leading)
        .background(Color(.tertiarySystemBackground))
        .overlay(RoundedRectangle(cornerRadius: 8).strokeBorder(Color(.separator), lineWidth: 0.5))
        .clipShape(RoundedRectangle(cornerRadius: 8))
        .accessibilityElement(children: .contain)
        .accessibilityIdentifier("tool.question.answerUse")
    }
}

/// What a coordinator question tool returned.
enum QuestionToolResult: Equatable {
    struct Open: Equatable {
        let requestID: String
        let askedAt: String
        let questions: [(header: String, question: String, options: [String])]

        static func == (lhs: Open, rhs: Open) -> Bool {
            lhs.requestID == rhs.requestID && lhs.askedAt == rhs.askedAt
                && lhs.questions.map(\.question) == rhs.questions.map(\.question)
                && lhs.questions.map(\.header) == rhs.questions.map(\.header)
                && lhs.questions.map(\.options) == rhs.questions.map(\.options)
        }
    }

    /// post_user_question, withdraw_user_question, answer_conversation_question: the
    /// request and what became of it.
    case status(requestID: String, status: String)
    case open([Open])

    /// Nil when the text is not the tool's result: it is shown as it is.
    init?(toolName: String, text: String) {
        guard let data = text.data(using: .utf8),
              let value = try? JSONDecoder().decode(JSONValue.self, from: data)
        else { return nil }
        switch toolName {
        case "list_user_questions":
            guard let open = value["open_questions"]?.arrayValue else { return nil }
            var questions: [Open] = []
            for item in open {
                guard let id = item["request_id"]?.stringValue,
                      let asked = item["questions"]?.arrayValue
                else { return nil }
                questions.append(Open(
                    requestID: id, askedAt: item["asked_at"]?.stringValue ?? "",
                    questions: asked.compactMap { question in
                        question["question"]?.stringValue.map { text in
                            (question["header"]?.stringValue ?? "", text,
                             question["options"]?.arrayValue?.compactMap(\.stringValue) ?? [])
                        }
                    }))
            }
            self = .open(questions)
        case "post_user_question", "withdraw_user_question", "answer_conversation_question":
            guard let id = value["request_id"]?.stringValue, let status = value["status"]?.stringValue else { return nil }
            self = .status(requestID: id, status: status)
        default:
            return nil
        }
    }

    var summary: String {
        switch self {
        case .status(_, let status):
            switch status {
            case "posted": return "Posted: the answer comes as a message of its own"
            case "withdrawn": return "Withdrawn"
            case "answered": return "Answer accepted"
            default: return status
            }
        case .open(let open):
            return open.isEmpty ? "No open questions" : "\(open.count) open \(open.count == 1 ? "question" : "questions")"
        }
    }
}

struct QuestionToolResultCard: View {
    let result: QuestionToolResult

    var body: some View {
        VStack(alignment: .leading, spacing: 6) {
            HStack(spacing: 6) {
                Image(systemName: "questionmark.bubble")
                    .foregroundStyle(.secondary)
                Text(result.summary)
                    .font(.caption)
                    .foregroundStyle(.secondary)
                Spacer(minLength: 4)
                if case .status(let id, _) = result {
                    Text(id)
                        .font(.caption2.monospaced())
                        .foregroundStyle(.tertiary)
                        .lineLimit(1)
                        .truncationMode(.middle)
                        .toolTextSelectable(id)
                }
            }
            if case .open(let open) = result {
                ForEach(open, id: \.requestID) { item in
                    VStack(alignment: .leading, spacing: 2) {
                        Text(item.requestID)
                            .font(.caption2.monospaced())
                            .foregroundStyle(.tertiary)
                        ForEach(Array(item.questions.enumerated()), id: \.offset) { _, question in
                            Text(question.question).font(.callout)
                            Text(question.options.joined(separator: " · "))
                                .font(.caption)
                                .foregroundStyle(.secondary)
                        }
                    }
                    .accessibilityElement(children: .combine)
                }
            }
        }
        .accessibilityElement(children: .contain)
        .accessibilityIdentifier("tool.question.result")
    }
}
