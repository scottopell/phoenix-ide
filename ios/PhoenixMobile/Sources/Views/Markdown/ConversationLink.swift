import Foundation

/// A link into Phoenix from conversation Markdown: the web's in-app paths, which the
/// Markdown parser also makes of `@conv:` and `@transcript:` citations. Opened in the
/// app, not in a browser.
struct ConversationLink: Equatable {
    enum Destination: Equatable {
        /// `/c/<ref>`, `/product-conversations/<ref>`, `/chains/<ref>`: a conversation,
        /// named by its id, its slug or its Product Conversation.
        case conversation(String)
        /// `source_transcript=<id>`: exactly that transcript.
        case transcript(String)
        /// `/global` without a pinned transcript: the current coordinator.
        case coordinator
        /// `#message-<id>`: jump within the currently viewed conversation.
        case currentConversationMessage(String)
        /// Exact allowlisted non-conversation Phoenix web-only SPA route, opened only
        /// via an explicit user-confirmed same-origin web handoff (no credential synthesis).
        case webOnlyRoute(String)
    }

    let destination: Destination
    /// From `#message-<id>`: where in the transcript it opens.
    let messageID: String?
    /// From `source_tool=<id>`: the call in that message it opens.
    var toolCallID: String?

    init(destination: Destination, messageID: String?, toolCallID: String? = nil) {
        self.destination = destination
        self.messageID = messageID
        self.toolCallID = toolCallID
    }

    /// Nil for a URL that is not one of the supported in-app conversation paths.
    /// Accepts relative Phoenix paths and absolute URLs whose scheme, host, effective
    /// port, and optional base path exactly match `serverURL`. Peer and unrelated
    /// origins, credential-bearing URLs, and non-conversation routes always return nil.
    init?(url: URL, serverURL: URL? = nil) {
        let components: URLComponents
        let path: String
        if url.scheme == nil && url.host == nil {
            guard let parsed = URLComponents(url: url, resolvingAgainstBaseURL: false) else { return nil }
            if parsed.percentEncodedPath.isEmpty, parsed.percentEncodedQuery == nil, let fragment = parsed.fragment {
                let id = String(fragment.dropFirst("message-".count))
                guard fragment.hasPrefix("message-"), Self.isOpaque(id) else { return nil }
                destination = .currentConversationMessage(id)
                messageID = id
                toolCallID = nil
                return
            }
            components = parsed
            path = parsed.percentEncodedPath
        } else {
            guard let serverURL,
                  Self.matchesExactOrigin(url, serverURL: serverURL),
                  let parsed = URLComponents(url: url, resolvingAgainstBaseURL: false),
                  let stripped = Self.stripBasePath(from: parsed.percentEncodedPath, serverURL: serverURL)
            else { return nil }
            components = parsed
            path = stripped
        }
        guard path.hasPrefix("/"), !path.hasPrefix("//") else { return nil }
        if let webRoute = Self.allowlistedWebOnlyRoute(path: path, components: components) {
            destination = .webOnlyRoute(webRoute)
            messageID = nil
            toolCallID = nil
            return
        }
        var segments = path.dropFirst().split(separator: "/", omittingEmptySubsequences: false).map(String.init)
        if segments.count > 1, segments.last == "" { segments.removeLast() }
        let named = { (segment: String) -> String? in
            guard let decoded = segment.removingPercentEncoding,
                  !decoded.isEmpty, decoded != ".", decoded != ".." else { return nil }
            return decoded
        }
        let tools = (components.queryItems ?? []).filter { $0.name == "source_tool" }
        guard tools.count <= 1 else { return nil }
        if let tool = tools.first {
            guard let value = tool.value, Self.isOpaque(value) else { return nil }
            toolCallID = value
        }
        let pins = (components.queryItems ?? []).filter { $0.name == "source_transcript" }
        let pin: String?
        switch pins.count {
        case 0: pin = nil
        case 1:
            guard let value = pins[0].value, Self.isOpaque(value) else { return nil }
            pin = value
        default: return nil
        }
        switch (segments.first, segments.count) {
        case ("c", 2), ("product-conversations", 2), ("chains", 2):
            guard let reference = named(segments[1]) else { return nil }
            destination = pin.map(Destination.transcript) ?? .conversation(reference)
        case ("transcript", 1):
            guard let pin else { return nil }
            destination = .transcript(pin)
        case ("global", 1):
            destination = pin.map(Destination.transcript) ?? .coordinator
        case ("global", 2):
            // `/global/<ref>` names a coordinator transcript, as the web's route does.
            guard let reference = named(segments[1]) else { return nil }
            destination = .transcript(pin ?? reference)
        default:
            return nil
        }
        // `fragment` is already decoded, once.
        if let fragment = components.fragment {
            let id = String(fragment.dropFirst("message-".count))
            guard fragment.hasPrefix("message-"), Self.isOpaque(id) else { return nil }
            messageID = id
        } else {
            messageID = nil
        }
    }

    /// Whether a non-in-app URL is safe to hand to iOS `.systemAction`.
    /// Rejects scheme-less URLs, `file://`, custom schemes, and credential-bearing URLs.
    static func shouldOpenExternally(_ url: URL) -> Bool {
        guard let scheme = url.scheme?.lowercased(),
              ["http", "https", "mailto"].contains(scheme),
              url.user == nil, url.password == nil else { return false }
        if scheme == "http" || scheme == "https" {
            return url.host?.isEmpty == false
        }
        return true
    }

    /// Resolve a relative in-app Phoenix route (starting with `/`) against the
    /// configured server URL (preserving any reverse-proxy base path prefix on
    /// `serverURL`) for Copy/Share or explicit same-origin web handoff. Never
    /// synthesizes credentials and never turns workspace file paths into web URLs.
    static func shareableURL(for url: URL, serverURL: URL?) -> URL {
        guard url.scheme == nil, url.host == nil,
              let relative = URLComponents(url: url, resolvingAgainstBaseURL: false),
              relative.percentEncodedPath.hasPrefix("/")
        else { return url }
        return resolveRootRelativePath(relative, serverURL: serverURL) ?? url
    }

    /// Build the exact same-origin browser URL for an allowlisted web-only SPA route.
    static func webHandoffURL(for route: String, serverURL: URL?) -> URL? {
        guard route.hasPrefix("/"), !route.hasPrefix("//"),
              let relative = URLComponents(string: route),
              relative.scheme == nil, relative.host == nil
        else { return nil }
        return resolveRootRelativePath(relative, serverURL: serverURL)
    }

    private static func resolveRootRelativePath(_ relative: URLComponents, serverURL: URL?) -> URL? {
        guard let serverURL,
              serverURL.user == nil, serverURL.password == nil,
              let scheme = serverURL.scheme?.lowercased(),
              scheme == "http" || scheme == "https",
              serverURL.host?.isEmpty == false,
              var base = URLComponents(url: serverURL, resolvingAgainstBaseURL: false)
        else { return nil }
        let basePath = base.percentEncodedPath.hasSuffix("/")
            ? String(base.percentEncodedPath.dropLast())
            : base.percentEncodedPath
        base.percentEncodedPath = basePath + relative.percentEncodedPath
        base.percentEncodedQuery = relative.percentEncodedQuery
        base.percentEncodedFragment = relative.percentEncodedFragment
        return base.url
    }

    /// Exact allowlist of non-conversation Phoenix web-only SPA routes aligned with
    /// `crates/phoenix-ide/src/api/spa_routes.rs` plus `/s/<token>`.
    private static func allowlistedWebOnlyRoute(path: String, components: URLComponents) -> String? {
        let canonicalPath: String
        if path == "/" {
            canonicalPath = "/"
        } else {
            var segments = path.dropFirst().split(separator: "/", omittingEmptySubsequences: false).map(String.init)
            if segments.count > 1, segments.last == "" { segments.removeLast() }
            let isAllowed: Bool
            switch segments {
            case ["new"], ["terminal"], ["about"], ["usage"],
                 ["codex", "login"],
                 ["settings", "llm-language"], ["settings", "slack"], ["settings", "mcp"]:
                isAllowed = true
            case let parts where parts.count == 2 && parts[0] == "s":
                if let decoded = parts[1].removingPercentEncoding,
                   !decoded.isEmpty, decoded != ".", decoded != ".." {
                    isAllowed = true
                } else {
                    isAllowed = false
                }
            default:
                isAllowed = false
            }
            guard isAllowed else { return nil }
            canonicalPath = "/" + segments.joined(separator: "/")
        }
        var out = canonicalPath
        if let query = components.percentEncodedQuery {
            out += "?\(query)"
        }
        if let fragment = components.percentEncodedFragment {
            out += "#\(fragment)"
        }
        return out
    }

    private static func matchesExactOrigin(_ candidate: URL, serverURL: URL) -> Bool {
        guard candidate.user == nil, candidate.password == nil,
              let candidateScheme = candidate.scheme?.lowercased(),
              let serverScheme = serverURL.scheme?.lowercased(),
              (candidateScheme == "http" || candidateScheme == "https"),
              candidateScheme == serverScheme,
              let candidateHost = candidate.host?.lowercased(),
              let serverHost = serverURL.host?.lowercased(),
              !candidateHost.isEmpty,
              candidateHost == serverHost else { return false }
        return effectivePort(for: candidate, scheme: candidateScheme)
            == effectivePort(for: serverURL, scheme: serverScheme)
    }

    private static func effectivePort(for url: URL, scheme: String) -> Int {
        if let port = url.port { return port }
        return scheme == "https" ? 443 : 80
    }

    private static func stripBasePath(from percentEncodedPath: String, serverURL: URL) -> String? {
        let baseRaw = URLComponents(url: serverURL, resolvingAgainstBaseURL: false)?.percentEncodedPath ?? ""
        let trimmedBase = baseRaw.hasSuffix("/") ? String(baseRaw.dropLast()) : baseRaw
        if trimmedBase.isEmpty {
            return percentEncodedPath.isEmpty ? "/" : percentEncodedPath
        }
        guard percentEncodedPath == trimmedBase || percentEncodedPath.hasPrefix(trimmedBase + "/") else {
            return nil
        }
        let remainder = String(percentEncodedPath.dropFirst(trimmedBase.count))
        return remainder.isEmpty ? "/" : remainder
    }

    /// The web's `isOpaqueReferenceId`: not empty, with no space or `#`.
    private static func isOpaque(_ value: String) -> Bool {
        !value.isEmpty && !value.contains("#") && !value.unicodeScalars.contains { CharacterSet.whitespacesAndNewlines.contains($0) }
    }
}

/// A message a link opened a transcript at, until that transcript's view shows it.
struct LinkedMessage: Equatable {
    /// The destination that shows it: a history and a transcript can share an id.
    let route: ConversationRoute
    var conversationId: String { route.id }
    let messageID: String
    /// The call in that message the link opens, if it names one.
    var toolCallID: String?
    var token = UUID()

    enum Place: Equatable {
        case loaded
        /// The transcript is live and does not have it: it is older than what is loaded.
        case earlierThanLoaded
        case notYet
    }

    static let earlierThanLoaded = "The cited message is earlier than what's loaded here."

    /// How far back a citation is looked for before the reader is told it is earlier.
    static let maxPages = 5
    static let maxMessages = 1_000

    enum Step: Equatable {
        case jump
        /// Load the window before the first loaded message, and look again.
        case loadOlder
        /// A window is on its way.
        case wait
        /// Older than what is loaded, and not looked for further.
        case earlierThanLoaded
    }

    /// What to do for a cited message, given what this citation has loaded so far.
    static func step(
        _ place: Place, older: OlderMessages, pagesLoaded: Int, messagesLoaded: Int
    ) -> Step {
        switch place {
        case .loaded: return .jump
        case .notYet:
            // Before the snapshot it is not known to be missing. A search that has begun and
            // lost the live transcript (offline) ends once no window is on its way.
            return pagesLoaded > 0 && older.status != .loading ? .earlierThanLoaded : .wait
        case .earlierThanLoaded:
            if older.status == .loading { return .wait }
            guard older.available, older.status == .ready,
                  pagesLoaded < maxPages, messagesLoaded < maxMessages
            else { return .earlierThanLoaded }
            return .loadOlder
        }
    }

    /// Next action when a cited message is not in the live transcript's loaded window
    /// and older pages of the live transcript are exhausted.
    enum EarlierContextAction: Equatable {
        /// Found in `segments[segmentIndex]`; reveal `neededLoaded` newest earlier segments
        /// and jump to that exact historical segment.
        case revealAndJump(neededLoaded: Int, segmentRowID: String)
        /// Earlier continuation segments have not been fetched yet; load product history before rejecting.
        case loadEarlierHistory
        /// A continuation history fetch is already in flight; wait for it to settle.
        case wait
        /// Continuation history was already consulted (or cannot be revealed / none can exist)
        /// and the message is unavailable.
        case notFound
    }

    static func earlierContextAction(
        messageID: String,
        segments: [ProductConversationSegment],
        canLoadEarlierHistory: Bool,
        canRevealEarlierRows: Bool = true,
        isLoadingEarlier: Bool,
        hasCheckedEarlierHistory: Bool
    ) -> EarlierContextAction {
        guard canRevealEarlierRows else { return .notFound }
        if let segmentIndex = segments.firstIndex(where: { segment in
            segment.messages.contains(where: { $0.message_id == messageID })
        }) {
            // `segments` is oldest-first and `EarlierContexts.shown` takes `.suffix(loaded)`.
            return .revealAndJump(
                neededLoaded: segments.count - segmentIndex,
                segmentRowID: segments[segmentIndex].transcript_row_id
            )
        }
        if isLoadingEarlier {
            return .wait
        }
        if segments.isEmpty && canLoadEarlierHistory && !hasCheckedEarlierHistory {
            return .loadEarlierHistory
        }
        return .notFound
    }

    static func place(_ messageID: String, in messages: [Message], live: Bool) -> Place {
        if messages.contains(where: { $0.message_id == messageID }) { return .loaded }
        return live ? .earlierThanLoaded : .notYet
    }
}
