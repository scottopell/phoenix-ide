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

    /// Nil for a URL that is not one of the web's in-app paths. An absolute URL is never
    /// one, even on this server: those are links meant for the web.
    init?(url: URL) {
        guard url.scheme == nil, url.host == nil,
              let components = URLComponents(url: url, resolvingAgainstBaseURL: false)
        else { return nil }
        let path = components.percentEncodedPath
        guard path.hasPrefix("/"), !path.hasPrefix("//") else { return nil }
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

    static func place(_ messageID: String, in messages: [Message], live: Bool) -> Place {
        if messages.contains(where: { $0.message_id == messageID }) { return .loaded }
        return live ? .earlierThanLoaded : .notYet
    }
}
