import Foundation

/// What a creation request asks for. Encoded the same way every time, so that a
/// replay is the same request to the server.
struct CreationRequest: Codable, Equatable, Sendable {
    var request_id: String
    var cwd: String
    var objective: String
    var model: String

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

    private(set) var record: CreationRecord?
    private(set) var state = State.none
    private(set) var status: CreationStatus?
    @ObservationIgnored private var isBusy = false

    /// A record of another server is shown, and never sent to this one.
    let server: String

    init(server: String) {
        self.server = server
        record = DiskStore.load(CreationRecord.self, name: Self.storeName)
        if let record {
            state = .waiting(isForThisServer ? nil : "This chat is being created on \(record.server).")
        }
    }

    private var isForThisServer: Bool { record?.server == server }

    /// Only once the server has answered: until then, the same request again is the
    /// only way to learn whether there is a chat.
    var canStopShowing: Bool {
        guard let record else { return false }
        return record.productConversationId != nil || !isForThisServer
    }

    var canDiscard: Bool {
        status.map { $0.allows("cancel") || $0.allows("delete") } ?? false
    }

    /// False when it could not be saved, and so was not sent.
    func start(_ request: CreationRequest) -> Bool {
        guard record == nil else { return false }
        let new = CreationRecord(server: server, request: request)
        guard DiskStore.save(new, name: Self.storeName) else { return false }
        record = new
        state = .waiting(nil)
        return true
    }

    /// One exchange with the server. Call again, after a pause, while `waiting`.
    func step(_ api: CreationAPI) async {
        guard !isBusy, let record, isForThisServer else { return }
        isBusy = true
        defer { isBusy = false }
        if record.productConversationId == nil {
            if record.sent, await ask(api, record) { return }
            await send(api, record)
        } else {
            _ = await ask(api, record)
        }
    }

    /// Whether there is nothing to send: the server knows the request, or could not
    /// be asked.
    private func ask(_ api: CreationAPI, _ record: CreationRecord) async -> Bool {
        do {
            let answer = try await api.productCreation(requestId: record.request.request_id)
            guard isCurrent(record) else { return true }
            guard answer.request_id == record.request.request_id,
                  record.productConversationId == nil
                    || record.productConversationId == answer.product_conversation_id
            else {
                state = .waiting("The server answered for another request. Checking again.")
                return true
            }
            accept(answer.product_conversation_id)
            show(answer)
            return true
        } catch let error as APIError where error.isNotFound {
            guard isCurrent(record) else { return true }
            guard record.productConversationId != nil else { return false }
            status = nil
            state = .failed("This chat was removed on the server.")
            return true
        } catch {
            guard isCurrent(record) else { return true }
            state = .waiting(Self.words(error))
            return true
        }
    }

    private func send(_ api: CreationAPI, _ record: CreationRecord) async {
        let wasSent = record.sent
        guard let body = record.request.body, update({ $0.sent = true }) else {
            state = .waiting("This chat could not be saved on this device. Free storage and try again.")
            return
        }
        do {
            let accepted = try await api.createProductConversation(body: body)
            guard isCurrent(record) else { return }
            guard accepted.request_id == record.request.request_id else {
                state = .waiting("The server answered for another request. Checking again.")
                return
            }
            accept(accepted.product_conversation_id)
            state = .waiting(nil)
        } catch {
            guard isCurrent(record) else { return }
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
        case .transport, .decoding, nil:
            return false
        }
    }

    private func show(_ answer: CreationStatus) {
        if answer.kind == "published", let row = answer.transcript_row_id {
            forget()
            state = .published(transcriptRowId: row)
            return
        }
        status = answer
        switch answer.kind {
        case "failed" where answer.allows("start_over"), "cancelled":
            state = .failed(answer.error ?? (answer.kind == "cancelled"
                ? "The chat was discarded." : "The chat could not be created."))
        default:
            state = .waiting(answer.error)
        }
    }

    /// Cancels what is being created, or deletes what failed. Whether that is done is
    /// for the server to say.
    func discard(_ api: CreationAPI) async {
        guard !isBusy, let record, isForThisServer, let status, canDiscard else { return }
        isBusy = true
        defer { isBusy = false }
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
                state = .none
            } else {
                state = .waiting(nil)
            }
        } catch let error as APIError where deletes && error.isNotFound {
            guard isCurrent(record) else { return }
            forget()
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
        forget()
        state = .none
        return request
    }

    func stopShowing() {
        guard canStopShowing else { return }
        forget()
        state = .none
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
        guard DiskStore.save(new, name: Self.storeName) else { return false }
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
