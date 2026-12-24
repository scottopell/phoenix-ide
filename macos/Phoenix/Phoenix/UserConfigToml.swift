import Foundation

enum UserLLMAuthHeader: String, CaseIterable, Equatable, Sendable {
    case bearer = "bearer"
    case apiKey = "api_key"

    var label: String {
        switch self {
        case .bearer: "Authorization: Bearer"
        case .apiKey: "Provider default (API key header)"
        }
    }
}

struct UserLLMConfig: Equatable, Sendable {
    var apiKeyHelper: String?
    var apiKeyHelperTTLMs: UInt64?
    var authHeader: UserLLMAuthHeader?
    var defaultModel: String?
    var anthropicBaseURL: String?
    var openaiBaseURL: String?
    var openaiResponsesBaseURL: String?
    var openaiChatCompletionsBaseURL: String?
    var customHeaders: [String: String] = [:]
    var requestTags: [String: String] = [:]
    var requestModels: [String: [String: String]] = [:]

    var isEmpty: Bool {
        apiKeyHelper == nil
            && apiKeyHelperTTLMs == nil
            && authHeader == nil
            && defaultModel == nil
            && anthropicBaseURL == nil
            && openaiBaseURL == nil
            && openaiResponsesBaseURL == nil
            && openaiChatCompletionsBaseURL == nil
            && customHeaders.isEmpty
            && requestTags.isEmpty
            && requestModels.isEmpty
    }

    var configuredEndpoints: [String] {
        var names: [String] = []
        if anthropicBaseURL != nil { names.append("Anthropic") }
        if openaiResponsesBaseURL != nil { names.append("OpenAI Responses") }
        if openaiChatCompletionsBaseURL != nil { names.append("OpenAI Chat Completions") }
        if openaiBaseURL != nil { names.append("OpenAI") }
        return names
    }

    var endpointWarnings: [String] {
        let candidates: [(String, String?)] = [
            ("anthropic_base_url", anthropicBaseURL),
            ("openai_base_url", openaiBaseURL),
            ("openai_responses_base_url", openaiResponsesBaseURL),
            ("openai_chat_completions_base_url", openaiChatCompletionsBaseURL),
        ]
        var warnings: [String] = []
        for (field, value) in candidates {
            guard let value, let url = URL(string: value) else { continue }
            let trimmedPath = url.path.trimmingCharacters(in: CharacterSet(charactersIn: "/"))
            if trimmedPath.isEmpty {
                warnings.append("\(field) has no URL path — Phoenix uses exact endpoint URLs as-is.")
            }
        }
        return warnings
    }

    var summaryItems: [(label: String, value: String)] {
        var items: [(String, String)] = []
        if let helper = apiKeyHelper {
            items.append(("Auth helper", helper))
        }
        if !configuredEndpoints.isEmpty {
            items.append(("Endpoints", configuredEndpoints.joined(separator: ", ")))
        }
        if let authHeader {
            items.append(("Auth header", authHeader.label))
        }
        if let defaultModel {
            items.append(("Default model", defaultModel))
        }
        if !customHeaders.isEmpty {
            items.append(("Custom headers", "\(customHeaders.count) configured"))
        }
        if !requestTags.isEmpty {
            items.append(("Request tags", requestTags.keys.sorted().map { "\($0)=\(requestTags[$0]!)" }.joined(separator: ", ")))
        }
        let overrideCount = requestModels.values.reduce(0) { $0 + $1.count }
        if overrideCount > 0 {
            items.append(("Model aliases", "\(overrideCount) override\(overrideCount == 1 ? "" : "s")"))
        }
        return items
    }
}

struct ParsedPastedConfig: Equatable, Sendable {
    let llm: UserLLMConfig
    let warnings: [String]
}

enum UserConfigTomlError: LocalizedError, Equatable {
    case emptyInput
    case unsupportedVersion(Int)
    case staticAPIKeyNotAllowed(String)
    case unsupportedSectionInSnippet(String)
    case unknownField(section: String, key: String, line: Int)
    case invalidSyntax(line: Int, detail: String)
    case invalidValue(field: String, detail: String)
    case validationFailed(String)
    case noLLMConfiguration

    var errorDescription: String? {
        switch self {
        case .emptyInput:
            "Paste a [llm] TOML snippet to configure your auth helper and endpoints."
        case .unsupportedVersion(let v):
            "Unsupported Phoenix config version \(v); expected version = 1."
        case .staticAPIKeyNotAllowed(let key):
            "'\(key)' is not stored in config.toml. Enter static API keys in the API Keys tab so they stay in macOS Keychain."
        case .unsupportedSectionInSnippet(let section):
            "'\(section)' is not edited here — paste only the [llm] section. Any existing models, agents, tiers, access plans, routing, compaction settings, and MCP servers in config.toml are preserved automatically."
        case .unknownField(let section, let key, let line):
            "Unknown field '\(key)' in [\(section)] on line \(line)."
        case .invalidSyntax(let line, let detail):
            "TOML syntax error on line \(line): \(detail)"
        case .invalidValue(let field, let detail):
            "Invalid value for \(field): \(detail)"
        case .validationFailed(let detail):
            "Phoenix rejected the resulting config.toml: \(detail)"
        case .noLLMConfiguration:
            "No [llm] settings were found. Include an [llm] section with at least api_key_helper or an endpoint URL."
        }
    }
}

enum TomlMultilineDelimiter: Equatable {
    case basic   // """
    case literal // '''
}

struct TomlMultilineTracker {
    private(set) var activeString: TomlMultilineDelimiter?
    private(set) var bracketDepth: Int = 0
    private(set) var braceDepth: Int = 0

    var isInsideMultilineString: Bool {
        activeString != nil
    }

    var isInsideMultilineValue: Bool {
        activeString != nil || bracketDepth > 0 || braceDepth > 0
    }

    mutating func consume(line: String) {
        var index = line.startIndex
        var inSingleBasic = false
        var inSingleLiteral = false
        while index < line.endIndex {
            let ch = line[index]
            if let delimiter = activeString {
                if delimiter == .basic && ch == "\\" {
                    index = line.index(after: index)
                    if index < line.endIndex { index = line.index(after: index) }
                    continue
                }
                let quoteChar: Character = delimiter == .basic ? "\"" : "'"
                if ch == quoteChar {
                    var runEnd = index
                    var runLength = 0
                    while runEnd < line.endIndex && line[runEnd] == quoteChar {
                        runEnd = line.index(after: runEnd)
                        runLength += 1
                    }
                    if runLength >= 3 {
                        activeString = nil
                        index = runEnd
                        continue
                    }
                    index = runEnd
                    continue
                }
                index = line.index(after: index)
                continue
            }
            if inSingleBasic {
                if ch == "\\" {
                    index = line.index(after: index)
                    if index < line.endIndex { index = line.index(after: index) }
                    continue
                }
                if ch == "\"" { inSingleBasic = false }
                index = line.index(after: index)
                continue
            }
            if inSingleLiteral {
                if ch == "'" { inSingleLiteral = false }
                index = line.index(after: index)
                continue
            }
            if ch == "#" {
                break
            }
            if line[index...].hasPrefix("\"\"\"") {
                activeString = .basic
                index = line.index(index, offsetBy: 3)
                continue
            }
            if line[index...].hasPrefix("'''") {
                activeString = .literal
                index = line.index(index, offsetBy: 3)
                continue
            }
            if ch == "\"" {
                inSingleBasic = true
            } else if ch == "'" {
                inSingleLiteral = true
            } else if ch == "[" {
                bracketDepth += 1
            } else if ch == "]" {
                bracketDepth = max(0, bracketDepth - 1)
            } else if ch == "{" {
                braceDepth += 1
            } else if ch == "}" {
                braceDepth = max(0, braceDepth - 1)
            }
            index = line.index(after: index)
        }
    }
}

enum UserConfigTomlParser {
    private static let allowedLLMScalarKeys: Set<String> = [
        "api_key_helper",
        "api_key_helper_ttl_ms",
        "auth_header",
        "default_model",
        "anthropic_base_url",
        "openai_base_url",
        "openai_responses_base_url",
        "openai_chat_completions_base_url",
    ]
    private static let allowedRequestModelRoutes: Set<String> = [
        "anthropic",
        "openai_responses",
        "openai_chat_completions",
    ]

    static func stripPastedCodeFences(_ raw: String) -> String {
        var text = raw
            .replacingOccurrences(of: "\r\n", with: "\n")
            .replacingOccurrences(of: "\r", with: "\n")
            .trimmingCharacters(in: .whitespacesAndNewlines)

        // Strip outer markdown code fences (e.g. ```toml ... ``` from Slack)
        if text.hasPrefix("```") {
            var lines = text.components(separatedBy: "\n")
            if lines.count >= 2 {
                lines.removeFirst()
                if let last = lines.last, last.trimmingCharacters(in: .whitespaces).hasPrefix("```") {
                    lines.removeLast()
                }
                text = lines.joined(separator: "\n").trimmingCharacters(in: .whitespacesAndNewlines)
            }
        }
        return text
    }

    static func repairSmartQuoteDelimiters(_ text: String) -> String {
        var result = ""
        var activeMultiline: TomlMultilineDelimiter?
        var inDouble = false
        var inSingle = false
        var index = text.startIndex
        while index < text.endIndex {
            let ch = text[index]
            if let delimiter = activeMultiline {
                if delimiter == .basic && ch == "\\" {
                    result.append(ch)
                    index = text.index(after: index)
                    if index < text.endIndex {
                        result.append(text[index])
                        index = text.index(after: index)
                    }
                    continue
                }
                let quoteChar: Character = delimiter == .basic ? "\"" : "'"
                if ch == quoteChar {
                    var runEnd = index
                    var runLength = 0
                    while runEnd < text.endIndex && text[runEnd] == quoteChar {
                        runEnd = text.index(after: runEnd)
                        runLength += 1
                    }
                    result.append(contentsOf: text[index..<runEnd])
                    if runLength >= 3 {
                        activeMultiline = nil
                    }
                    index = runEnd
                    continue
                }
                result.append(ch)
                index = text.index(after: index)
                continue
            }
            if inDouble {
                if ch == "\\" {
                    result.append(ch)
                    index = text.index(after: index)
                    if index < text.endIndex {
                        result.append(text[index])
                        index = text.index(after: index)
                    }
                    continue
                }
                if ch == "\"" { inDouble = false }
                result.append(ch)
                index = text.index(after: index)
                continue
            }
            if inSingle {
                if ch == "'" { inSingle = false }
                result.append(ch)
                index = text.index(after: index)
                continue
            }
            if text[index...].hasPrefix("\"\"\"") {
                activeMultiline = .basic
                result.append("\"\"\"")
                index = text.index(index, offsetBy: 3)
                continue
            }
            if text[index...].hasPrefix("'''") {
                activeMultiline = .literal
                result.append("'''")
                index = text.index(index, offsetBy: 3)
                continue
            }
            switch ch {
            case "\"":
                inDouble = true
                result.append("\"")
            case "'":
                inSingle = true
                result.append("'")
            case "\u{201C}", "\u{201D}":
                result.append("\"")
            case "\u{2018}", "\u{2019}":
                result.append("'")
            default:
                result.append(ch)
            }
            index = text.index(after: index)
        }
        return result
    }

    static func normalizePastedSnippet(_ raw: String) -> String {
        repairSmartQuoteDelimiters(stripPastedCodeFences(raw))
    }

    static func parseSnippet(_ raw: String) throws -> ParsedPastedConfig {
        let unfenced = stripPastedCodeFences(raw)
        let llm: UserLLMConfig
        do {
            llm = try parseLLM(unfenced, allowSharedConfigSections: false)
        } catch let initialError {
            let repaired = repairSmartQuoteDelimiters(unfenced)
            guard repaired != unfenced else {
                throw initialError
            }
            llm = try parseLLM(repaired, allowSharedConfigSections: false)
        }
        guard !llm.isEmpty else {
            throw UserConfigTomlError.noLLMConfiguration
        }
        return ParsedPastedConfig(
            llm: llm,
            warnings: llm.endpointWarnings
        )
    }

    static func extractLLMConfig(fromSharedDocument content: String) throws -> UserLLMConfig? {
        let normalizedLineEndings = content
            .replacingOccurrences(of: "\r\n", with: "\n")
            .replacingOccurrences(of: "\r", with: "\n")
        guard !normalizedLineEndings.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty else {
            return nil
        }
        let llm = try parseLLM(normalizedLineEndings, allowSharedConfigSections: true)
        return llm.isEmpty ? nil : llm
    }

    private static func parseLLM(_ input: String, allowSharedConfigSections: Bool) throws -> UserLLMConfig {
        let trimmedInput = input.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmedInput.isEmpty else {
            throw UserConfigTomlError.emptyInput
        }

        var llm = UserLLMConfig()
        var currentSection: Section = .root
        var sawExplicitSection = false
        var multiline = TomlMultilineTracker()
        var bufferedStatementLines: [String]?
        var bufferedStatementStartLine = 1

        let lines = input.components(separatedBy: "\n")

        func processStatement(_ statement: String, lineNumber: Int) throws {
            let cleaned = stripComment(statement).trimmingCharacters(in: .whitespacesAndNewlines)
            guard let (rawKeyPath, rawValue) = splitKeyValue(cleaned) else {
                throw UserConfigTomlError.invalidSyntax(line: lineNumber, detail: "expected 'key = value'")
            }

            let keySegments = try parseKeyPath(rawKeyPath, line: lineNumber)
            guard !keySegments.isEmpty else {
                throw UserConfigTomlError.invalidSyntax(line: lineNumber, detail: "empty key")
            }

            if case .root = currentSection {
                if keySegments == ["version"] {
                    let version = try parseInt(rawValue, field: "version", line: lineNumber)
                    guard version == 1 else {
                        throw UserConfigTomlError.unsupportedVersion(version)
                    }
                    return
                }
                if let first = keySegments.first, ["models", "agents", "tiers", "access", "routing", "compaction", "mcp_servers"].contains(first) {
                    if allowSharedConfigSections {
                        return
                    }
                    throw UserConfigTomlError.unsupportedSectionInSnippet(first)
                }
                if keySegments == ["llm"] {
                    let entries = try parseInlineTableEntries(rawValue, field: "llm", line: lineNumber)
                    for entry in entries {
                        try applyLLMKeyPath(entry.segments, rawValue: entry.rawValue, into: &llm, line: lineNumber)
                    }
                    return
                }
                // Allow bare [llm] snippets without an explicit [llm] header
                if !sawExplicitSection, let first = keySegments.first,
                   allowedLLMScalarKeys.contains(first) || first == "custom_headers" || first == "request_tags" || first == "request_models" || first == "anthropic_api_key" || first == "openai_api_key" {
                    try applyLLMKeyPath(keySegments, rawValue: rawValue, into: &llm, line: lineNumber)
                    return
                }
                if keySegments.first == "llm", keySegments.count >= 2 {
                    try applyLLMKeyPath(Array(keySegments.dropFirst()), rawValue: rawValue, into: &llm, line: lineNumber)
                    return
                }
                throw UserConfigTomlError.unknownField(section: "root", key: keySegments.joined(separator: "."), line: lineNumber)
            }

            switch currentSection {
            case .llm:
                try applyLLMKeyPath(keySegments, rawValue: rawValue, into: &llm, line: lineNumber)
            case .llmCustomHeaders:
                guard keySegments.count == 1 else {
                    throw UserConfigTomlError.invalidSyntax(line: lineNumber, detail: "header name must be a single key")
                }
                try insertCustomHeader(rawKey: keySegments[0], rawValue: rawValue, into: &llm, line: lineNumber)
            case .llmRequestTags:
                guard keySegments.count == 1 else {
                    throw UserConfigTomlError.invalidSyntax(line: lineNumber, detail: "tag key must be a single key")
                }
                try insertRequestTag(rawKey: keySegments[0], rawValue: rawValue, into: &llm, line: lineNumber)
            case .llmRequestModels(let route):
                guard keySegments.count == 1 else {
                    throw UserConfigTomlError.invalidSyntax(line: lineNumber, detail: "model ID must be a single key (quote IDs containing '/' or '.')")
                }
                try insertRequestModel(route: route, rawModelID: keySegments[0], rawValue: rawValue, into: &llm, line: lineNumber)
            case .llmRequestModelsRoot:
                try applyLLMKeyPath(["request_models"] + keySegments, rawValue: rawValue, into: &llm, line: lineNumber)
            case .root, .other:
                return
            }
        }

        for (zeroIndex, rawLine) in lines.enumerated() {
            let lineNumber = zeroIndex + 1

            if multiline.isInsideMultilineValue {
                multiline.consume(line: rawLine)
                if bufferedStatementLines != nil {
                    bufferedStatementLines?.append(rawLine)
                    if !multiline.isInsideMultilineValue, let buffered = bufferedStatementLines {
                        bufferedStatementLines = nil
                        try processStatement(buffered.joined(separator: "\n"), lineNumber: bufferedStatementStartLine)
                    }
                }
                continue
            }

            let cleaned = stripComment(rawLine).trimmingCharacters(in: .whitespaces)
            if cleaned.isEmpty { continue }

            if cleaned.hasPrefix("[[") {
                guard cleaned.hasSuffix("]]") else {
                    throw UserConfigTomlError.invalidSyntax(line: lineNumber, detail: "unterminated array table header")
                }
                let header = String(cleaned.dropFirst(2).dropLast(2)).trimmingCharacters(in: .whitespaces)
                let segments = try parseKeyPath(header, line: lineNumber)
                sawExplicitSection = true
                if !allowSharedConfigSections {
                    throw UserConfigTomlError.unsupportedSectionInSnippet(segments.first ?? header)
                }
                currentSection = .other(header)
                continue
            }

            if cleaned.hasPrefix("[") {
                guard cleaned.hasSuffix("]") else {
                    throw UserConfigTomlError.invalidSyntax(line: lineNumber, detail: "unterminated table header")
                }
                let header = String(cleaned.dropFirst().dropLast()).trimmingCharacters(in: .whitespaces)
                sawExplicitSection = true
                let parsedSection = try parseSectionHeader(header, line: lineNumber)
                if case .other(let name) = parsedSection, !allowSharedConfigSections {
                    let segments = (try? parseKeyPath(name, line: lineNumber)) ?? [name]
                    throw UserConfigTomlError.unsupportedSectionInSnippet(segments.first ?? name)
                }
                currentSection = parsedSection
                continue
            }

            // Skip unrelated shared-config sections (e.g. [agents.*], [tiers.*], [[models]], [access.*], [routing])
            // without rejecting multiline arrays, inline tables, or multiline strings inside them.
            if case .other = currentSection {
                multiline.consume(line: rawLine)
                continue
            }

            multiline.consume(line: rawLine)
            if multiline.isInsideMultilineValue {
                bufferedStatementLines = [rawLine]
                bufferedStatementStartLine = lineNumber
                continue
            }

            try processStatement(rawLine, lineNumber: lineNumber)
        }

        if bufferedStatementLines != nil || multiline.isInsideMultilineValue {
            throw UserConfigTomlError.invalidSyntax(line: bufferedStatementStartLine, detail: "unterminated multiline value")
        }

        return llm
    }

    static func serializeLLMBlock(_ llm: UserLLMConfig) -> String {
        guard !llm.isEmpty else { return "" }
        var lines: [String] = ["[llm]"]
        if let helper = llm.apiKeyHelper {
            lines.append("api_key_helper = \(quoteString(helper))")
        }
        if let ttl = llm.apiKeyHelperTTLMs {
            lines.append("api_key_helper_ttl_ms = \(ttl)")
        }
        if let authHeader = llm.authHeader {
            lines.append("auth_header = \(quoteString(authHeader.rawValue))")
        }
        if let defaultModel = llm.defaultModel {
            lines.append("default_model = \(quoteString(defaultModel))")
        }
        if let url = llm.anthropicBaseURL {
            lines.append("anthropic_base_url = \(quoteString(url))")
        }
        if let url = llm.openaiBaseURL {
            lines.append("openai_base_url = \(quoteString(url))")
        }
        if let url = llm.openaiResponsesBaseURL {
            lines.append("openai_responses_base_url = \(quoteString(url))")
        }
        if let url = llm.openaiChatCompletionsBaseURL {
            lines.append("openai_chat_completions_base_url = \(quoteString(url))")
        }

        if !llm.customHeaders.isEmpty {
            lines.append("")
            lines.append("[llm.custom_headers]")
            for key in llm.customHeaders.keys.sorted() {
                lines.append("\(formatKey(key)) = \(quoteString(llm.customHeaders[key]!))")
            }
        }
        if !llm.requestTags.isEmpty {
            lines.append("")
            lines.append("[llm.request_tags]")
            for key in llm.requestTags.keys.sorted() {
                lines.append("\(formatKey(key)) = \(quoteString(llm.requestTags[key]!))")
            }
        }
        for route in llm.requestModels.keys.sorted() {
            guard let mapping = llm.requestModels[route], !mapping.isEmpty else { continue }
            lines.append("")
            lines.append("[llm.request_models.\(formatKey(route))]")
            for modelID in mapping.keys.sorted() {
                lines.append("\(formatKey(modelID)) = \(quoteString(mapping[modelID]!))")
            }
        }
        return lines.joined(separator: "\n") + "\n"
    }

    private enum Section {
        case root
        case llm
        case llmCustomHeaders
        case llmRequestTags
        case llmRequestModelsRoot
        case llmRequestModels(String)
        case other(String)
    }

    private static func parseSectionHeader(_ header: String, line: Int) throws -> Section {
        let segments = try parseKeyPath(header, line: line)
        guard let first = segments.first else {
            throw UserConfigTomlError.invalidSyntax(line: line, detail: "empty section header")
        }
        if first != "llm" {
            return .other(header)
        }
        switch segments.count {
        case 1:
            return .llm
        case 2:
            switch segments[1] {
            case "custom_headers": return .llmCustomHeaders
            case "request_tags": return .llmRequestTags
            case "request_models": return .llmRequestModelsRoot
            default:
                throw UserConfigTomlError.unknownField(section: "llm", key: segments[1], line: line)
            }
        case 3 where segments[1] == "request_models":
            let route = segments[2]
            guard allowedRequestModelRoutes.contains(route) else {
                throw UserConfigTomlError.invalidValue(field: "llm.request_models", detail: "unknown route '\(route)'")
            }
            return .llmRequestModels(route)
        default:
            throw UserConfigTomlError.unknownField(section: "llm", key: segments.dropFirst().joined(separator: "."), line: line)
        }
    }

    private static func insertCustomHeader(
        rawKey: String,
        rawValue: String,
        into llm: inout UserLLMConfig,
        line: Int
    ) throws {
        let key = rawKey.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !key.isEmpty else {
            throw UserConfigTomlError.invalidValue(field: "llm.custom_headers", detail: "header name must not be blank")
        }
        let value = try parseString(rawValue, field: "llm.custom_headers.\(key)", line: line)
        llm.customHeaders[key] = value.trimmingCharacters(in: .whitespacesAndNewlines)
    }

    private static func insertRequestTag(
        rawKey: String,
        rawValue: String,
        into llm: inout UserLLMConfig,
        line: Int
    ) throws {
        let key = rawKey.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !key.isEmpty else {
            throw UserConfigTomlError.invalidValue(field: "llm.request_tags", detail: "tag key must not be blank")
        }
        let value = try parseString(rawValue, field: "llm.request_tags.\(key)", line: line)
        llm.requestTags[key] = value.trimmingCharacters(in: .whitespacesAndNewlines)
    }

    private static func insertRequestModel(
        route: String,
        rawModelID: String,
        rawValue: String,
        into llm: inout UserLLMConfig,
        line: Int
    ) throws {
        guard allowedRequestModelRoutes.contains(route) else {
            throw UserConfigTomlError.invalidValue(field: "llm.request_models", detail: "unknown route '\(route)'")
        }
        let modelID = rawModelID.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !modelID.isEmpty else {
            throw UserConfigTomlError.invalidValue(field: "llm.request_models.\(route)", detail: "model ID must not be blank")
        }
        let target = try parseNonBlankString(rawValue, field: "llm.request_models.\(route).\(modelID)", line: line)
        var routeMap = llm.requestModels[route] ?? [:]
        routeMap[modelID] = target
        llm.requestModels[route] = routeMap
    }

    private static func applyLLMKeyPath(
        _ keySegments: [String],
        rawValue: String,
        into llm: inout UserLLMConfig,
        line: Int
    ) throws {
        guard let first = keySegments.first else { return }
        if first == "anthropic_api_key" || first == "openai_api_key" {
            throw UserConfigTomlError.staticAPIKeyNotAllowed(first)
        }

        if first == "custom_headers" {
            if keySegments.count == 1 {
                let table = try parseInlineStringTable(rawValue, field: "llm.custom_headers", line: line)
                for (k, v) in table { llm.customHeaders[k] = v }
                return
            }
            guard keySegments.count == 2 else {
                throw UserConfigTomlError.invalidSyntax(line: line, detail: "invalid custom_headers key")
            }
            try insertCustomHeader(rawKey: keySegments[1], rawValue: rawValue, into: &llm, line: line)
            return
        }

        if first == "request_tags" {
            if keySegments.count == 1 {
                let table = try parseInlineStringTable(rawValue, field: "llm.request_tags", line: line)
                for (k, v) in table { llm.requestTags[k] = v }
                return
            }
            guard keySegments.count == 2 else {
                throw UserConfigTomlError.invalidSyntax(line: line, detail: "invalid request_tags key")
            }
            try insertRequestTag(rawKey: keySegments[1], rawValue: rawValue, into: &llm, line: line)
            return
        }

        if first == "request_models" {
            if keySegments.count == 1 {
                let entries = try parseInlineTableEntries(rawValue, field: "llm.request_models", line: line)
                for entry in entries {
                    try applyLLMKeyPath(["request_models"] + entry.segments, rawValue: entry.rawValue, into: &llm, line: line)
                }
                return
            }
            if keySegments.count == 2 {
                let route = keySegments[1]
                guard allowedRequestModelRoutes.contains(route) else {
                    throw UserConfigTomlError.invalidValue(field: "llm.request_models", detail: "unknown route '\(route)'")
                }
                let table = try parseInlineStringTable(rawValue, field: "llm.request_models.\(route)", line: line)
                var routeMap = llm.requestModels[route] ?? [:]
                for (k, v) in table {
                    let trimmed = v.trimmingCharacters(in: .whitespacesAndNewlines)
                    guard !trimmed.isEmpty else {
                        throw UserConfigTomlError.invalidValue(field: "llm.request_models.\(route).\(k)", detail: "must not be blank")
                    }
                    routeMap[k] = trimmed
                }
                llm.requestModels[route] = routeMap
                return
            }
            if keySegments.count == 3 {
                try insertRequestModel(route: keySegments[1], rawModelID: keySegments[2], rawValue: rawValue, into: &llm, line: line)
                return
            }
            throw UserConfigTomlError.invalidSyntax(line: line, detail: "invalid request_models key")
        }

        guard keySegments.count == 1 else {
            throw UserConfigTomlError.unknownField(section: "llm", key: keySegments.joined(separator: "."), line: line)
        }

        switch first {
        case "api_key_helper":
            llm.apiKeyHelper = try parseNonBlankString(rawValue, field: "llm.api_key_helper", line: line)
        case "api_key_helper_ttl_ms":
            let ttl = try parseInt(rawValue, field: "llm.api_key_helper_ttl_ms", line: line)
            guard ttl > 0 else {
                throw UserConfigTomlError.invalidValue(field: "llm.api_key_helper_ttl_ms", detail: "must be greater than 0")
            }
            llm.apiKeyHelperTTLMs = UInt64(ttl)
        case "auth_header":
            let value = try parseNonBlankString(rawValue, field: "llm.auth_header", line: line)
            guard let parsed = UserLLMAuthHeader(rawValue: value.lowercased()) else {
                throw UserConfigTomlError.invalidValue(field: "llm.auth_header", detail: "expected \"bearer\" or \"api_key\"")
            }
            llm.authHeader = parsed
        case "default_model":
            llm.defaultModel = try parseNonBlankString(rawValue, field: "llm.default_model", line: line)
        case "anthropic_base_url":
            llm.anthropicBaseURL = try parseEndpointURL(rawValue, field: "llm.anthropic_base_url", line: line)
        case "openai_base_url":
            llm.openaiBaseURL = try parseEndpointURL(rawValue, field: "llm.openai_base_url", line: line)
        case "openai_responses_base_url":
            llm.openaiResponsesBaseURL = try parseEndpointURL(rawValue, field: "llm.openai_responses_base_url", line: line)
        case "openai_chat_completions_base_url":
            llm.openaiChatCompletionsBaseURL = try parseEndpointURL(rawValue, field: "llm.openai_chat_completions_base_url", line: line)
        default:
            throw UserConfigTomlError.unknownField(section: "llm", key: first, line: line)
        }
    }

    private static func parseEndpointURL(_ rawValue: String, field: String, line: Int) throws -> String {
        let value = try parseNonBlankString(rawValue, field: field, line: line)
        guard let components = URLComponents(string: value),
              let scheme = components.scheme?.lowercased(),
              scheme == "http" || scheme == "https",
              components.host?.isEmpty == false else {
            throw UserConfigTomlError.invalidValue(field: field, detail: "must be a valid http:// or https:// URL")
        }
        return value
    }

    private static func parseNonBlankString(_ rawValue: String, field: String, line: Int) throws -> String {
        let value = try parseString(rawValue, field: field, line: line)
            .trimmingCharacters(in: .whitespacesAndNewlines)
        guard !value.isEmpty else {
            throw UserConfigTomlError.invalidValue(field: field, detail: "must not be blank")
        }
        return value
    }

    private static func parseInt(_ rawValue: String, field: String, line: Int) throws -> Int {
        let trimmed = rawValue.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty,
              !trimmed.hasPrefix("_"),
              !trimmed.hasSuffix("_"),
              !trimmed.contains("__") else {
            throw UserConfigTomlError.invalidValue(field: field, detail: "expected an integer on line \(line)")
        }
        let cleaned = trimmed.replacingOccurrences(of: "_", with: "")
        let parsed: Int?
        if cleaned.hasPrefix("0x") {
            let digits = String(cleaned.dropFirst(2))
            parsed = (!digits.isEmpty && !trimmed.hasPrefix("0x_")) ? Int(digits, radix: 16) : nil
        } else if cleaned.hasPrefix("0o") {
            let digits = String(cleaned.dropFirst(2))
            parsed = (!digits.isEmpty && !trimmed.hasPrefix("0o_")) ? Int(digits, radix: 8) : nil
        } else if cleaned.hasPrefix("0b") {
            let digits = String(cleaned.dropFirst(2))
            parsed = (!digits.isEmpty && !trimmed.hasPrefix("0b_")) ? Int(digits, radix: 2) : nil
        } else {
            parsed = Int(cleaned, radix: 10)
        }
        guard let value = parsed else {
            throw UserConfigTomlError.invalidValue(field: field, detail: "expected an integer on line \(line)")
        }
        return value
    }

    private static func parseString(_ rawValue: String, field: String, line: Int) throws -> String {
        let trimmed = rawValue.trimmingCharacters(in: .whitespacesAndNewlines)
        if trimmed.hasPrefix("'''") {
            guard trimmed.count >= 6, trimmed.hasSuffix("'''") else {
                throw UserConfigTomlError.invalidSyntax(line: line, detail: "unterminated multiline literal string for \(field)")
            }
            var inner = String(trimmed.dropFirst(3).dropLast(3))
            if inner.hasPrefix("\n") {
                inner.removeFirst()
            }
            return inner
        }
        if trimmed.hasPrefix("\"\"\"") {
            guard trimmed.count >= 6, trimmed.hasSuffix("\"\"\"") else {
                throw UserConfigTomlError.invalidSyntax(line: line, detail: "unterminated multiline basic string for \(field)")
            }
            var inner = String(trimmed.dropFirst(3).dropLast(3))
            if inner.hasPrefix("\n") {
                inner.removeFirst()
            }
            return try decodeBasicStringBody(inner, allowLineEndingBackslash: true, field: field, line: line)
        }
        if trimmed.hasPrefix("'") {
            guard trimmed.count >= 2, trimmed.hasSuffix("'") else {
                throw UserConfigTomlError.invalidSyntax(line: line, detail: "unterminated single-quoted string for \(field)")
            }
            return String(trimmed.dropFirst().dropLast())
        }
        guard trimmed.hasPrefix("\""), trimmed.count >= 2, trimmed.hasSuffix("\"") else {
            throw UserConfigTomlError.invalidSyntax(line: line, detail: "expected quoted string for \(field)")
        }
        return try decodeBasicStringBody(
            String(trimmed.dropFirst().dropLast()),
            allowLineEndingBackslash: false,
            field: field,
            line: line
        )
    }

    private static func decodeBasicStringBody(
        _ inner: String,
        allowLineEndingBackslash: Bool,
        field: String,
        line: Int
    ) throws -> String {
        var result = ""
        var index = inner.startIndex
        while index < inner.endIndex {
            let ch = inner[index]
            if ch == "\\" {
                let next = inner.index(after: index)
                guard next < inner.endIndex else {
                    throw UserConfigTomlError.invalidSyntax(line: line, detail: "dangling escape in \(field)")
                }
                let escaped = inner[next]
                if allowLineEndingBackslash && (escaped == "\n" || escaped == " " || escaped == "\t") {
                    var scan = next
                    var sawNewline = false
                    while scan < inner.endIndex {
                        let ws = inner[scan]
                        if ws == "\n" {
                            sawNewline = true
                            scan = inner.index(after: scan)
                        } else if ws == " " || ws == "\t" {
                            scan = inner.index(after: scan)
                        } else {
                            break
                        }
                    }
                    if sawNewline {
                        index = scan
                        continue
                    }
                }
                switch escaped {
                case "\"": result.append("\"")
                case "\\": result.append("\\")
                case "b": result.append("\u{0008}")
                case "f": result.append("\u{000C}")
                case "n": result.append("\n")
                case "r": result.append("\r")
                case "t": result.append("\t")
                case "u", "U":
                    let hexCount = (escaped == "u") ? 4 : 8
                    let hexStart = inner.index(after: next)
                    guard let hexEnd = inner.index(hexStart, offsetBy: hexCount, limitedBy: inner.endIndex) else {
                        throw UserConfigTomlError.invalidSyntax(line: line, detail: "incomplete unicode escape in \(field)")
                    }
                    let hexSlice = String(inner[hexStart..<hexEnd])
                    guard hexSlice.count == hexCount,
                          let scalarValue = UInt32(hexSlice, radix: 16),
                          let scalar = UnicodeScalar(scalarValue) else {
                        throw UserConfigTomlError.invalidSyntax(line: line, detail: "invalid unicode escape \\\(escaped)\(hexSlice) in \(field)")
                    }
                    result.append(Character(scalar))
                    index = hexEnd
                    continue
                default:
                    throw UserConfigTomlError.invalidSyntax(line: line, detail: "unsupported escape \\\(escaped) in \(field)")
                }
                index = inner.index(after: next)
            } else {
                result.append(ch)
                index = inner.index(after: index)
            }
        }
        return result
    }

    private static func parseInlineTableEntries(
        _ rawValue: String,
        field: String,
        line: Int
    ) throws -> [(segments: [String], rawValue: String)] {
        let trimmed = rawValue.trimmingCharacters(in: .whitespacesAndNewlines)
        guard trimmed.hasPrefix("{"), trimmed.hasSuffix("}") else {
            throw UserConfigTomlError.invalidSyntax(line: line, detail: "expected inline table '{ ... }' for \(field)")
        }
        let body = String(trimmed.dropFirst().dropLast()).trimmingCharacters(in: .whitespacesAndNewlines)
        if body.isEmpty { return [] }
        var entries: [(segments: [String], rawValue: String)] = []
        for entry in splitTopLevel(body, delimiter: ",") {
            let trimmedEntry = entry.trimmingCharacters(in: .whitespacesAndNewlines)
            if trimmedEntry.isEmpty { continue }
            guard let (rawKey, rawVal) = splitKeyValue(trimmedEntry) else {
                throw UserConfigTomlError.invalidSyntax(line: line, detail: "expected 'key = value' inside \(field)")
            }
            let segments = try parseKeyPath(rawKey, line: line)
            guard !segments.isEmpty else {
                throw UserConfigTomlError.invalidSyntax(line: line, detail: "empty key inside \(field)")
            }
            entries.append((segments: segments, rawValue: rawVal))
        }
        return entries
    }

    private static func parseInlineStringTable(_ rawValue: String, field: String, line: Int) throws -> [String: String] {
        let entries = try parseInlineTableEntries(rawValue, field: field, line: line)
        var result: [String: String] = [:]
        for entry in entries {
            guard entry.segments.count == 1 else {
                throw UserConfigTomlError.invalidSyntax(line: line, detail: "nested keys unsupported inside \(field)")
            }
            let key = entry.segments[0].trimmingCharacters(in: .whitespacesAndNewlines)
            guard !key.isEmpty else {
                throw UserConfigTomlError.invalidValue(field: field, detail: "key must not be blank")
            }
            let val = try parseString(entry.rawValue, field: "\(field).\(key)", line: line)
            result[key] = val.trimmingCharacters(in: .whitespacesAndNewlines)
        }
        return result
    }

    static func stripComment(_ text: String) -> String {
        var result = ""
        var index = text.startIndex
        var activeMultiline: TomlMultilineDelimiter?
        var inDouble = false
        var inSingle = false
        while index < text.endIndex {
            let ch = text[index]
            if let delimiter = activeMultiline {
                if delimiter == .basic && ch == "\\" {
                    result.append(ch)
                    index = text.index(after: index)
                    if index < text.endIndex {
                        result.append(text[index])
                        index = text.index(after: index)
                    }
                    continue
                }
                let quoteChar: Character = delimiter == .basic ? "\"" : "'"
                if ch == quoteChar {
                    var runEnd = index
                    var runLength = 0
                    while runEnd < text.endIndex && text[runEnd] == quoteChar {
                        runEnd = text.index(after: runEnd)
                        runLength += 1
                    }
                    result.append(contentsOf: text[index..<runEnd])
                    if runLength >= 3 {
                        activeMultiline = nil
                    }
                    index = runEnd
                    continue
                }
                result.append(ch)
                index = text.index(after: index)
                continue
            }
            if inDouble {
                if ch == "\\" {
                    result.append(ch)
                    index = text.index(after: index)
                    if index < text.endIndex {
                        result.append(text[index])
                        index = text.index(after: index)
                    }
                    continue
                }
                if ch == "\"" { inDouble = false }
                result.append(ch)
                index = text.index(after: index)
                continue
            }
            if inSingle {
                if ch == "'" { inSingle = false }
                result.append(ch)
                index = text.index(after: index)
                continue
            }
            if text[index...].hasPrefix("\"\"\"") {
                activeMultiline = .basic
                result.append("\"\"\"")
                index = text.index(index, offsetBy: 3)
                continue
            }
            if text[index...].hasPrefix("'''") {
                activeMultiline = .literal
                result.append("'''")
                index = text.index(index, offsetBy: 3)
                continue
            }
            if ch == "\"" {
                inDouble = true
                result.append(ch)
            } else if ch == "'" {
                inSingle = true
                result.append(ch)
            } else if ch == "#" {
                while index < text.endIndex && text[index] != "\n" {
                    index = text.index(after: index)
                }
                continue
            } else {
                result.append(ch)
            }
            index = text.index(after: index)
        }
        return result
    }

    // The server still owns TOML validation. This only visits structural keys,
    // reusing the snippet scanner without running its [llm] field rules.
    static func visitDocumentKeys(_ content: String, visit: ([String]) throws -> Void) throws {
        var scalars = content.unicodeScalars[...]
        if scalars.first == "\u{FEFF}" { scalars.removeFirst() }
        // The scanner uses Character. Keep non-ASCII scalars from forming a
        // grapheme with syntax such as a comment marker or an escape delimiter.
        let source = String(String.UnicodeScalarView(scalars.map { scalar in
            if scalar.isASCII { return scalar }
            return scalar.properties.isWhitespace ? " " : "~"
        })).replacingOccurrences(of: "\r\n", with: "\n")
        let whitespace = CharacterSet.whitespacesAndNewlines
        var table: [String] = []
        var tracker = TomlMultilineTracker()
        var statement = ""
        var startLine = 1

        for (offset, line) in source.components(separatedBy: "\n").enumerated() {
            if !tracker.isInsideMultilineValue {
                let clean = stripComment(line).trimmingCharacters(in: whitespace)
                guard !clean.isEmpty else { continue }
                if clean.hasPrefix("["), clean.hasSuffix("]") {
                    let length = clean.hasPrefix("[[") && clean.hasSuffix("]]") ? 2 : 1
                    table = try parseKeyPath(String(clean.dropFirst(length).dropLast(length)), line: offset + 1)
                    try visit(table)
                    continue
                }
                startLine = offset + 1
            }
            statement += line + "\n"
            tracker.consume(line: line)
            if tracker.isInsideMultilineValue { continue }
            defer { statement = "" }
            guard let (key, value) = splitKeyValue(stripComment(statement)) else {
                throw UserConfigTomlError.invalidSyntax(line: startLine, detail: "expected 'key = value'")
            }
            let path = table + (try parseKeyPath(key, line: startLine))
            var pending = [(path, value)]
            while let (path, rawValue) = pending.popLast() {
                try visit(path)
                let value = rawValue.trimmingCharacters(in: whitespace)
                if value.hasPrefix("{") && value.hasSuffix("}") {
                    for (segments, childValue) in try parseInlineTableEntries(value, field: "inline table", line: startLine) {
                        pending.append((path + segments, childValue))
                    }
                } else if value.hasPrefix("[") && value.hasSuffix("]") {
                    for element in splitTopLevel(String(value.dropFirst().dropLast()), delimiter: ",") {
                        pending.append((path, element))
                    }
                }
            }
        }
        if tracker.isInsideMultilineValue {
            throw UserConfigTomlError.invalidSyntax(line: startLine, detail: "unterminated value")
        }
    }

    static func splitKeyValue(_ line: String) -> (String, String)? {
        var inDouble = false
        var inSingle = false
        var escaping = false
        for index in line.indices {
            let ch = line[index]
            if escaping {
                escaping = false
                continue
            }
            if inDouble {
                if ch == "\\" { escaping = true }
                else if ch == "\"" { inDouble = false }
            } else if inSingle {
                if ch == "'" { inSingle = false }
            } else {
                if ch == "\"" { inDouble = true }
                else if ch == "'" { inSingle = true }
                else if ch == "=" {
                    let key = String(line[..<index]).trimmingCharacters(in: .whitespacesAndNewlines)
                    let value = String(line[line.index(after: index)...]).trimmingCharacters(in: .whitespacesAndNewlines)
                    return (key, value)
                }
            }
        }
        return nil
    }

    private static func splitTopLevel(_ text: String, delimiter: Character) -> [String] {
        var parts: [String] = []
        var current = ""
        var activeMultiline: TomlMultilineDelimiter?
        var inDouble = false
        var inSingle = false
        var braceDepth = 0
        var bracketDepth = 0
        var index = text.startIndex
        while index < text.endIndex {
            let ch = text[index]
            if let multiline = activeMultiline {
                if multiline == .basic && ch == "\\" {
                    current.append(ch)
                    index = text.index(after: index)
                    if index < text.endIndex {
                        current.append(text[index])
                        index = text.index(after: index)
                    }
                    continue
                }
                let quoteChar: Character = multiline == .basic ? "\"" : "'"
                if ch == quoteChar {
                    var runEnd = index
                    var runLength = 0
                    while runEnd < text.endIndex && text[runEnd] == quoteChar {
                        runEnd = text.index(after: runEnd)
                        runLength += 1
                    }
                    current.append(contentsOf: text[index..<runEnd])
                    if runLength >= 3 {
                        activeMultiline = nil
                    }
                    index = runEnd
                    continue
                }
                current.append(ch)
                index = text.index(after: index)
                continue
            }
            if inDouble {
                if ch == "\\" {
                    current.append(ch)
                    index = text.index(after: index)
                    if index < text.endIndex {
                        current.append(text[index])
                        index = text.index(after: index)
                    }
                    continue
                }
                if ch == "\"" { inDouble = false }
                current.append(ch)
                index = text.index(after: index)
                continue
            }
            if inSingle {
                if ch == "'" { inSingle = false }
                current.append(ch)
                index = text.index(after: index)
                continue
            }
            if text[index...].hasPrefix("\"\"\"") {
                activeMultiline = .basic
                current.append("\"\"\"")
                index = text.index(index, offsetBy: 3)
                continue
            }
            if text[index...].hasPrefix("'''") {
                activeMultiline = .literal
                current.append("'''")
                index = text.index(index, offsetBy: 3)
                continue
            }
            if ch == "\"" {
                inDouble = true
                current.append(ch)
            } else if ch == "'" {
                inSingle = true
                current.append(ch)
            } else if ch == "{" {
                braceDepth += 1
                current.append(ch)
            } else if ch == "}" {
                braceDepth = max(0, braceDepth - 1)
                current.append(ch)
            } else if ch == "[" {
                bracketDepth += 1
                current.append(ch)
            } else if ch == "]" {
                bracketDepth = max(0, bracketDepth - 1)
                current.append(ch)
            } else if ch == delimiter && braceDepth == 0 && bracketDepth == 0 {
                parts.append(current)
                current = ""
            } else {
                current.append(ch)
            }
            index = text.index(after: index)
        }
        parts.append(current)
        return parts
    }

    static func parseKeyPath(_ raw: String, line: Int) throws -> [String] {
        let parts = splitTopLevel(raw, delimiter: ".")
        var result: [String] = []
        for part in parts {
            let trimmed = part.trimmingCharacters(in: .whitespacesAndNewlines)
            guard !trimmed.isEmpty else {
                throw UserConfigTomlError.invalidSyntax(line: line, detail: "empty key segment")
            }
            if trimmed.hasPrefix("\"") || trimmed.hasPrefix("'") {
                result.append(try parseString(trimmed, field: "key", line: line))
            } else {
                result.append(trimmed)
            }
        }
        return result
    }

    private static func formatKey(_ key: String) -> String {
        let isBare = !key.isEmpty && key.allSatisfy { $0.isASCII && ($0.isLetter || $0.isNumber || $0 == "_" || $0 == "-") }
        return isBare ? key : quoteString(key)
    }

    private static func quoteString(_ value: String) -> String {
        var out = "\""
        for scalar in value.unicodeScalars {
            switch scalar.value {
            case 0x5C: out += "\\\\"
            case 0x22: out += "\\\""
            case 0x08: out += "\\b"
            case 0x0C: out += "\\f"
            case 0x0A: out += "\\n"
            case 0x0D: out += "\\r"
            case 0x09: out += "\\t"
            case 0x00...0x07, 0x0B, 0x0E...0x1F, 0x7F:
                out += String(format: "\\u%04X", scalar.value)
            default:
                out.unicodeScalars.append(scalar)
            }
        }
        out.append("\"")
        return out
    }
}

enum UserConfigStore {
    static func configURL(
        inherited: [String: String] = ProcessInfo.processInfo.environment,
        userHome: URL = FileManager.default.homeDirectoryForCurrentUser
    ) -> URL {
        if let xdg = inherited["XDG_CONFIG_HOME"], !xdg.isEmpty, xdg.hasPrefix("/") {
            return URL(fileURLWithPath: xdg, isDirectory: true)
                .appendingPathComponent("phoenix-ide", isDirectory: true)
                .appendingPathComponent("config.toml")
        }
        return userHome
            .appendingPathComponent(".config", isDirectory: true)
            .appendingPathComponent("phoenix-ide", isDirectory: true)
            .appendingPathComponent("config.toml")
    }

    static func loadExistingLLMConfig(at url: URL = configURL()) throws -> UserLLMConfig? {
        guard FileManager.default.fileExists(atPath: url.path) else { return nil }
        let content = try String(contentsOf: url, encoding: .utf8)
        return try UserConfigTomlParser.extractLLMConfig(fromSharedDocument: content)
    }

    static func resolvedWriteURL(for url: URL, maxDepth: Int = 16) -> URL {
        let standardized = url.standardizedFileURL
        guard maxDepth > 0,
              let destination = try? FileManager.default.destinationOfSymbolicLink(atPath: standardized.path) else {
            return standardized
        }
        let target: URL
        if destination.hasPrefix("/") {
            target = URL(fileURLWithPath: destination)
        } else {
            target = standardized.deletingLastPathComponent().appendingPathComponent(destination)
        }
        return resolvedWriteURL(for: target, maxDepth: maxDepth - 1)
    }

    static func validateCandidateDocument(
        _ content: String,
        using executableURL: URL,
        inherited: [String: String] = ProcessInfo.processInfo.environment,
        timeoutSeconds: TimeInterval = 5.0
    ) throws {
        let tempDir = URL(fileURLWithPath: NSTemporaryDirectory(), isDirectory: true)
            .appendingPathComponent("phoenix-config-validate-\(UUID().uuidString)", isDirectory: true)
        try FileManager.default.createDirectory(at: tempDir, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: tempDir) }
        let tempFile = tempDir.appendingPathComponent("config.toml")
        try Data(content.utf8).write(to: tempFile, options: .atomic)
        try? FileManager.default.setAttributes([.posixPermissions: 0o600], ofItemAtPath: tempFile.path)

        let process = Process()
        process.executableURL = executableURL
        process.arguments = ["--validate-user-config", tempFile.path]
        process.standardInput = FileHandle.nullDevice
        process.standardOutput = FileHandle.nullDevice
        let stderrPipe = Pipe()
        process.standardError = stderrPipe
        var env: [String: String] = [
            "PATH": inherited["PATH"] ?? "/usr/bin:/bin:/usr/sbin:/sbin",
            "HOME": FileManager.default.homeDirectoryForCurrentUser.path,
            "TMPDIR": inherited["TMPDIR"] ?? NSTemporaryDirectory(),
        ]
        if let envModels = inherited["PHOENIX_LLM_MODELS"], !envModels.isEmpty {
            env["PHOENIX_LLM_MODELS"] = envModels
        }
        process.environment = env

        let exitSemaphore = DispatchSemaphore(value: 0)
        process.terminationHandler = { _ in exitSemaphore.signal() }

        do {
            try process.run()
        } catch {
            try? stderrPipe.fileHandleForWriting.close()
            try? stderrPipe.fileHandleForReading.close()
            throw UserConfigTomlError.validationFailed("could not run config validator: \(error.localizedDescription)")
        }

        try? stderrPipe.fileHandleForWriting.close()

        final class ErrorBox: @unchecked Sendable {
            let lock = NSLock()
            var data = Data()
            func set(_ value: Data) {
                lock.lock()
                data = value
                lock.unlock()
            }
            func get() -> Data {
                lock.lock()
                defer { lock.unlock() }
                return data
            }
        }

        let box = ErrorBox()
        let readGroup = DispatchGroup()
        readGroup.enter()
        let readHandle = stderrPipe.fileHandleForReading
        DispatchQueue.global(qos: .utility).async {
            defer {
                try? readHandle.close()
                readGroup.leave()
            }
            if let data = try? readHandle.readToEnd() {
                box.set(data)
            }
        }

        let timedOut = exitSemaphore.wait(timeout: .now() + max(0.5, timeoutSeconds)) == .timedOut
        if timedOut {
            if process.isRunning {
                process.terminate()
                if exitSemaphore.wait(timeout: .now() + 0.5) == .timedOut, process.isRunning {
                    _ = kill(process.processIdentifier, SIGKILL)
                    _ = exitSemaphore.wait(timeout: .now() + 0.5)
                }
            }
            _ = readGroup.wait(timeout: .now() + 0.5)
            throw UserConfigTomlError.validationFailed("config validation timed out.")
        }

        _ = readGroup.wait(timeout: .now() + 1.0)
        guard process.terminationStatus == 0 else {
            let rawErr = String(decoding: box.get(), as: UTF8.self)
                .trimmingCharacters(in: .whitespacesAndNewlines)
            let cleanedErr = rawErr
                .replacingOccurrences(of: "\(tempFile.path): ", with: "")
                .replacingOccurrences(of: tempFile.path, with: "config.toml")
            throw UserConfigTomlError.validationFailed(
                cleanedErr.isEmpty ? "validator exited with status \(process.terminationStatus)." : cleanedErr
            )
        }
    }

    static func mergeAndWrite(
        llm: UserLLMConfig?,
        to url: URL = configURL(),
        validatorExecutableURL: URL? = nil
    ) throws {
        // Resolve symlinked config.toml paths so atomic write updates the target
        // rather than replacing a dotfile-managed symlink inode.
        let targetURL = resolvedWriteURL(for: url)
        let existing: String
        do {
            existing = try String(contentsOf: targetURL, encoding: .utf8)
        } catch let error as NSError where
            (error.domain == NSCocoaErrorDomain && error.code == NSFileReadNoSuchFileError)
            || (error.domain == NSPOSIXErrorDomain && error.code == Int(ENOENT))
        {
            existing = ""
        }
        let merged = mergeDocument(existing: existing, llm: llm)
        if let validatorExecutableURL {
            try validateCandidateDocument(merged, using: validatorExecutableURL)
        }
        let directory = targetURL.deletingLastPathComponent()
        try FileManager.default.createDirectory(at: directory, withIntermediateDirectories: true)
        try Data(merged.utf8).write(to: targetURL, options: .atomic)
        try? FileManager.default.setAttributes([.posixPermissions: 0o600], ofItemAtPath: targetURL.path)
    }

    static func mergeDocument(
        existing: String,
        llm: UserLLMConfig?
    ) -> String {
        let lines = existing
            .replacingOccurrences(of: "\r\n", with: "\n")
            .replacingOccurrences(of: "\r", with: "\n")
            .components(separatedBy: "\n")

        var preservedHeaderLines: [String] = []
        var preservedOtherSections: [String] = []
        var hasVersionLine = false

        enum KeepMode {
            case root
            case keep
            case drop
        }

        var mode: KeepMode = .root
        var droppingRootAssignment = false
        var multiline = TomlMultilineTracker()

        for (zeroIndex, line) in lines.enumerated() {
            let lineNumber = zeroIndex + 1
            if multiline.isInsideMultilineValue {
                multiline.consume(line: line)
                if droppingRootAssignment {
                    if !multiline.isInsideMultilineValue {
                        droppingRootAssignment = false
                    }
                    continue
                }
                switch mode {
                case .root: preservedHeaderLines.append(line)
                case .keep: preservedOtherSections.append(line)
                case .drop: break
                }
                continue
            }
            droppingRootAssignment = false

            let cleaned = UserConfigTomlParser.stripComment(line).trimmingCharacters(in: .whitespaces)
            if cleaned.hasPrefix("[[") && cleaned.hasSuffix("]]") {
                mode = .keep
                preservedOtherSections.append(line)
                continue
            }
            if cleaned.hasPrefix("[") && cleaned.hasSuffix("]") {
                let inner = String(cleaned.dropFirst().dropLast()).trimmingCharacters(in: .whitespaces)
                let segments = (try? UserConfigTomlParser.parseKeyPath(inner, line: lineNumber)) ?? [inner]
                if segments.first == "llm" {
                    mode = .drop
                } else {
                    mode = .keep
                    preservedOtherSections.append(line)
                }
                continue
            }

            multiline.consume(line: line)

            switch mode {
            case .root:
                if let (rawKey, _) = UserConfigTomlParser.splitKeyValue(cleaned),
                   let segments = try? UserConfigTomlParser.parseKeyPath(rawKey, line: lineNumber) {
                    if segments == ["version"] {
                        hasVersionLine = true
                    } else if segments.first == "llm" {
                        if multiline.isInsideMultilineValue {
                            droppingRootAssignment = true
                        }
                        continue
                    }
                }
                preservedHeaderLines.append(line)
            case .keep:
                preservedOtherSections.append(line)
            case .drop:
                continue
            }
        }

        var chunks: [String] = []
        let headerText = preservedHeaderLines.joined(separator: "\n").trimmingCharacters(in: .whitespacesAndNewlines)
        if hasVersionLine {
            chunks.append(headerText)
        } else if headerText.isEmpty {
            chunks.append("version = 1")
        } else {
            chunks.append("version = 1\n\n" + headerText)
        }

        if let llm, !llm.isEmpty {
            chunks.append(UserConfigTomlParser.serializeLLMBlock(llm).trimmingCharacters(in: .whitespacesAndNewlines))
        }

        let otherText = preservedOtherSections.joined(separator: "\n").trimmingCharacters(in: .whitespacesAndNewlines)
        if !otherText.isEmpty {
            chunks.append(otherText)
        }

        return chunks.filter { !$0.isEmpty }.joined(separator: "\n\n") + "\n"
    }
}
