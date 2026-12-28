import Foundation

/// What a creation request asks for. Encoded the same way every time, so that a
/// replay is the same request to the server.
struct CreationRequest: Codable, Equatable, Sendable {
    var request_id: String
    var cwd: String
    var objective: String
    var model: String
    /// One of the model's levels; none is the server's default.
    var effort: String?
    // owned: records saved before images had none; nil is correct, no migration owed.
    var images: [ImagePayload]?

    var body: Data? {
        let encoder = JSONEncoder()
        encoder.outputFormatting = [.sortedKeys, .withoutEscapingSlashes]
        return try? encoder.encode(self)
    }
}

/// The one creation this device is waiting for, on disk before it is first sent.
struct CreationRecord: Codable, Equatable, Sendable {
    var server: String
    var request: CreationRequest
    /// Whether it may have reached the server. Saved before it is sent.
    var sent = false
    /// Set once the server has answered for this request. It is never sent after.
    var productConversationId: String?
}

struct CreationAccepted: Decodable, Sendable {
    var request_id: String
    var product_conversation_id: String
}

/// The server's answer for a request. Kinds and statuses this client does not
/// know are "still being created".
struct CreationStatus: Decodable, Equatable, Sendable {
    var kind: String
    var request_id: String
    var product_conversation_id: String
    var transcript_row_id: String?
    var error: String?
    var allowed_actions: [String]?

    func allows(_ action: String) -> Bool { allowed_actions?.contains(action) ?? false }
}

protocol CreationAPI: Sendable {
    func createProductConversation(body: Data) async throws -> CreationAccepted
    func productCreation(requestId: String) async throws -> CreationStatus
    func cancelProductCreation(requestId: String) async throws
    func deleteProductCreation(requestId: String) async throws
    func retryProductCreationDelivery(requestId: String) async throws
}

/// Brings one creation to its end (REQ-IOS-009): the same request is sent until the
/// server has answered for it, and then only asked about.
@MainActor @Observable
final class ConversationCreation {
    enum State: Equatable {
        case none
        /// Whether the server has it is not known, or it is not finished.
        case waiting(String?)
        case failed(String)
        /// Finished: the row to open.
        case published(transcriptRowId: String)
    }

    static let storeName = "conversation-creation"
    /// 2: images and effort. A version that cannot send them must not replay the record.
    static let schemaVersion = 2

    private struct Envelope: Decodable { var payload: CreationRecord }

    /// Whether opening New has something to show.
    static var isSaved: Bool { saved != nil }

    /// A record is stored that this app cannot read, as one a newer version wrote: it may
    /// hold a request still being created.
    static var isUnreadable: Bool { !isSaved && DiskStore.names(withPrefix: storeName).contains(storeName) }

    private static var saved: CreationRecord? {
        DiskStore.loadVersioned(CreationRecord.self, name: storeName, version: schemaVersion) { stored, data in
            // A record without images and effort reads as one.
            stored == 1 ? (try? JSONDecoder().decode(Envelope.self, from: data))?.payload : nil
        }
    }

    private static func save(_ record: CreationRecord) -> Bool {
        DiskStore.saveVersioned(record, name: storeName, version: schemaVersion)
    }

    private(set) var record: CreationRecord?
    private(set) var state = State.none
    private(set) var status: CreationStatus?
    /// What would be cancelled if the form were closed now.
    private(set) var isSending = false
    /// How long to wait before the next exchange: longer while nothing answers.
    private(set) var pause = 1.0
    /// Set when the form that shows this is closed: what it published is not opened then.
    @ObservationIgnored var formIsClosed = false
    @ObservationIgnored private var isBusy = false
    /// A discard is under way: it is shown, and no other exchange starts meanwhile.
    private(set) var isDiscarding = false
    /// Counts discards: an answer to an exchange started before the last one is old.
    @ObservationIgnored private var discards = 0

    /// A record of another server is shown, and never sent to this one.
    let server: String

    init(server: String) {
        self.server = server
        record = Self.saved
        if let record {
            state = .waiting(isForThisServer ? nil : "This chat is being created on \(record.server).")
        }
    }

    private var isForThisServer: Bool {
        record.map { Self.identity($0.server) == Self.identity(server) } ?? false
    }

    /// Two spellings of one address are one server. Two names of it are not.
    static func identity(_ address: String) -> String {
        guard var parts = URLComponents(string: address.trimmingCharacters(in: .whitespaces)) else { return address }
        parts.scheme = parts.scheme?.lowercased()
        parts.host = parts.host?.lowercased()
        if let port = parts.port, port == ["http": 80, "https": 443][parts.scheme ?? ""] { parts.port = nil }
        while parts.path.hasSuffix("/") { parts.path.removeLast() }
        return parts.string ?? address
    }

    /// Only once the server has answered: until then, the same request again is the
    /// only way to learn whether there is a chat.
    var canStopShowing: Bool {
        guard let record else { return false }
        return record.productConversationId != nil || !isForThisServer
    }

    var canDiscard: Bool {
        status.map { $0.allows("cancel") || $0.allows("delete") } ?? false
    }

    /// Whether its contents may be sent again as another request: the server offers that,
    /// or has not answered for it.
    var canEditAgain: Bool {
        status.map { $0.allows("start_over") } ?? true
    }

    /// The chat was created and its first message was not delivered, and the server can
    /// deliver it again.
    var canRetryDelivery: Bool {
        state.isFailed && status?.allows("retry_delivery") == true
    }

    /// Asks the server to deliver the first message again, then follows the chat as before.
    /// Whatever the answer, the request is then asked about: a retry whose answer was lost
    /// may have been taken, and a refused one says what the server has instead.
    func retryDelivery(_ api: CreationAPI) async {
        guard !isDiscarding, !isBusy, let record, isForThisServer, canRetryDelivery else { return }
        isBusy = true
        defer { isBusy = false }
        let note: String?
        do {
            try await api.retryProductCreationDelivery(requestId: record.request.request_id)
            note = nil
        } catch {
            note = Self.words(error)
        }
        guard isCurrent(record) else { return }
        pause = 1
        state = .waiting(note)
    }

    /// False when it could not be saved, and so was not sent.
    func start(_ request: CreationRequest) -> Bool {
        guard record == nil else { return false }
        let new = CreationRecord(server: server, request: request)
        // From here until the chat is published or discarded, New's draft is what was
        // sent: a rejection, a failure or editing again leaves it (REQ-IOS-009).
        keepAsDraft(request)
        guard Self.save(new) else { return false }
        record = new
        pause = 1
        state = .waiting(nil)
        return true
    }

    /// One exchange with the server. Call again, after a pause, while `waiting`.
    func step(_ api: CreationAPI) async {
        guard !isBusy, !isDiscarding, let record, isForThisServer else { return }
        isBusy = true
        pause = min(pause * 2, 30)
        defer { isBusy = false }
        let discards = self.discards
        if record.productConversationId == nil {
            if record.sent, await ask(api, record, discards) { return }
            guard discards == self.discards else { return }
            await send(api, record, discards)
        } else {
            _ = await ask(api, record, discards)
        }
    }

    /// Whether there is nothing to send: the server knows the request, or could not
    /// be asked.
    /// An answer to an exchange that a discard has overtaken is dropped.
    private func ask(_ api: CreationAPI, _ record: CreationRecord, _ discards: Int) async -> Bool {
        do {
            let answer = try await api.productCreation(requestId: record.request.request_id)
            guard isCurrent(record), discards == self.discards else { return true }
            guard answer.request_id == record.request.request_id,
                  record.productConversationId == nil
                    || record.productConversationId == answer.product_conversation_id
            else {
                state = .waiting("The server answered for another request. Checking again.")
                return true
            }
            pause = 2
            accept(answer.product_conversation_id)
            show(answer)
            return true
        } catch let error as APIError where error.isNotFound {
            guard isCurrent(record), discards == self.discards else { return true }
            guard record.productConversationId != nil else { return false }
            status = nil
            state = .failed("This chat was removed on the server.")
            return true
        } catch {
            guard isCurrent(record), discards == self.discards else { return true }
            state = .waiting(Self.words(error))
            return true
        }
    }

    private func send(_ api: CreationAPI, _ record: CreationRecord, _ discards: Int) async {
        let wasSent = record.sent
        guard let body = record.request.body, update({ $0.sent = true }) else {
            state = .waiting("This chat could not be saved on this device. Free storage and try again.")
            return
        }
        isSending = true
        defer { isSending = false }
        do {
            let accepted = try await api.createProductConversation(body: body)
            guard isCurrent(record), discards == self.discards else { return }
            guard accepted.request_id == record.request.request_id else {
                state = .waiting("The server answered for another request. Checking again.")
                return
            }
            pause = 1
            accept(accepted.product_conversation_id)
            state = .waiting(nil)
        } catch {
            isSending = false
            guard isCurrent(record), discards == self.discards else { return }
            // It says that the server has this identifier, so ask what for.
            if case .http(status: 409, _) = error as? APIError, await ask(api, record, discards) { return }
            guard isCurrent(record), discards == self.discards else { return }
            if Self.rejects(error, wasSent: wasSent) {
                forget()
                state = .failed(Self.words(error))
            } else {
                state = .waiting(Self.words(error))
            }
        }
    }

    /// Whether the server certainly has no chat for this request. After an earlier
    /// send that may have arrived, only an answer about the request itself says so.
    static func rejects(_ error: Error, wasSent: Bool) -> Bool {
        switch error as? APIError {
        case .http(let status, _):
            if wasSent { return [400, 409, 422].contains(status) }
            return (400..<500).contains(status) && ![408, 425, 429].contains(status)
        case .certificatePinMismatch, .invalidURL:
            return !wasSent
        case .transport, .decoding, .unexpectedDocumentResponse, nil:
            return false
        }
    }

    private func show(_ answer: CreationStatus) {
        if answer.kind == "published", let row = answer.transcript_row_id {
            forget()
            // Sent: what New holds for this server is not to come back, form open or not.
            NewChatDraft.clear(server: server)
            state = .published(transcriptRowId: row)
            return
        }
        status = answer
        switch answer.kind {
        case "failed" where answer.allows("start_over"), "cancelled":
            state = .failed(answer.error ?? (answer.kind == "cancelled"
                ? "The chat was discarded." : "The chat could not be created."))
        case "failed" where answer.allows("retry_delivery"):
            state = .failed(answer.error ?? "The chat was created, and its first message was not delivered.")
        case "failed":
            // Final: the server will not change it, so it is not asked about again.
            state = .failed(answer.error ?? "The chat could not be created.")
        default:
            state = .waiting(answer.error)
        }
    }

    /// Cancels what is being created, or deletes what failed. Whether that is done is
    /// for the server to say.
    /// It does not wait for a status request under way: the server has answered before
    /// Discard is offered, so that request only asks, and its answer is dropped.
    func discard(_ api: CreationAPI) async {
        guard !isDiscarding, let record, isForThisServer, let status, canDiscard else { return }
        isDiscarding = true
        discards += 1
        defer { isDiscarding = false }
        let id = record.request.request_id
        let deletes = state.isFailed && status.allows("delete")
        do {
            if deletes || !status.allows("cancel") {
                try await api.deleteProductCreation(requestId: id)
            } else {
                try await api.cancelProductCreation(requestId: id)
            }
            guard isCurrent(record) else { return }
            if deletes {
                forget()
                NewChatDraft.clear(server: server)
                state = .none
            } else {
                state = .waiting(nil)
            }
        } catch let error as APIError where deletes && error.isNotFound {
            guard isCurrent(record) else { return }
            forget()
            NewChatDraft.clear(server: server)
            state = .none
        } catch {
            guard isCurrent(record) else { return }
            state = deletes ? .failed(Self.words(error)) : .waiting(Self.words(error))
        }
    }

    /// The request's contents, to be changed and sent as another request. The failed
    /// one stays on the server.
    func editAgain() -> CreationRequest? {
        guard case .failed = state, let request = record?.request else { return nil }
        keepAsDraft(request)
        forget()
        state = .none
        return request
    }

    func stopShowing() {
        guard canStopShowing else { return }
        forget()
        state = .none
    }

    /// New's draft for this server, from a request's own contents. Images are kept
    /// only in the saved request.
    private func keepAsDraft(_ request: CreationRequest) {
        NewChatDraft.save(
            NewChatDraft(cwd: request.cwd, text: request.objective, model: request.model, effort: request.effort),
            server: server)
    }

    private func isCurrent(_ old: CreationRecord) -> Bool {
        record?.request.request_id == old.request.request_id
    }

    private func accept(_ productConversationId: String) {
        _ = update { $0.productConversationId = productConversationId }
    }

    private func update(_ change: (inout CreationRecord) -> Void) -> Bool {
        guard var new = record else { return false }
        change(&new)
        guard new != record else { return true }
        guard Self.save(new) else { return false }
        record = new
        return true
    }

    private func forget() {
        record = nil
        status = nil
        DiskStore.remove(name: Self.storeName)
    }

    /// The server's own words, where it gives any.
    static func words(_ error: Error) -> String {
        if case .http(_, let body) = error as? APIError,
           let json = try? JSONDecoder().decode(JSONValue.self, from: Data(body.utf8)),
           let words = json["error"]?.stringValue {
            return words
        }
        return (error as? APIError)?.errorDescription ?? error.localizedDescription
    }
}

extension ConversationCreation.State {
    var isFailed: Bool { if case .failed = self { true } else { false } }
    var isWaiting: Bool { if case .waiting = self { true } else { false } }
}
