import CryptoKit
import Foundation
import Security

enum APIError: Error, LocalizedError {
    /// Network-level failure — no HTTP response was received. Retryable:
    /// the request may never have reached the server, and even if it did,
    /// resends are safe because every chat POST carries an idempotent
    /// `message_id`.
    case transport(underlying: Error)
    /// The server answered with a non-2xx status. Not silently retryable —
    /// the server saw the request and rejected it.
    case http(status: Int, body: String)
    case decoding(underlying: Error)
    case certificatePinMismatch
    case invalidURL
    case unexpectedDocumentResponse(String)

    var errorDescription: String? {
        switch self {
        case .transport(let e): return "Network error: \(e.localizedDescription)"
        case .http(let status, let body):
            let detail = body.prefix(200)
            return detail.isEmpty ? "Server error (HTTP \(status))" : "HTTP \(status): \(detail)"
        case .decoding(let e): return "Unexpected server response: \(e.localizedDescription)"
        case .certificatePinMismatch:
            return "The server certificate changed. Re-trust it in Settings before reconnecting."
        case .invalidURL: return "Invalid server URL"
        case .unexpectedDocumentResponse(let detail): return detail
        }
    }

    var isTransport: Bool {
        if case .transport = self { return true }
        return false
    }

    var isRetryableAggregateReconciliationFailure: Bool {
        switch self {
        case .transport, .decoding:
            return true
        case .http(let status, _):
            return status == 408 || status == 429 || status >= 500
        case .certificatePinMismatch, .invalidURL, .unexpectedDocumentResponse:
            return false
        }
    }

    var isRetryableChatDeliveryFailure: Bool {
        switch self {
        case .transport, .decoding:
            return true
        case .http, .certificatePinMismatch, .invalidURL, .unexpectedDocumentResponse:
            return false
        }
    }

    var isNotFound: Bool {
        if case .http(status: 404, body: _) = self { return true }
        return false
    }

    var isCloseAlreadyHistory: Bool {
        serverErrorType == "close_already_history"
    }

    var serverErrorType: String? {
        guard case .http(_, let body) = self,
              let data = body.data(using: .utf8),
              let payload = try? JSONDecoder().decode(ServerErrorPayload.self, from: data)
        else { return nil }
        return payload.error_type
    }

    private struct ServerErrorPayload: Decodable {
        var error_type: String?
    }

    var isPermanentStreamAuthenticationFailure: Bool {
        if case .http(let status, _) = self {
            return status == 401 || status == 403
        }
        return false
    }
}

/// Server trust handling for Phoenix's self-signed TLS posture (TLS.md):
/// CA-valid certificates pass standard evaluation untouched; when the user
/// enabled self-signed trust, a failing chain is accepted only under the
/// trust-on-first-use pin in CertPinStore (REQ-IOS-008) — never blindly,
/// because every request carries the Bearer password.
final class ServerTrustDelegate: NSObject, URLSessionTaskDelegate {
    let allowSelfSigned: Bool

    init(allowSelfSigned: Bool) {
        self.allowSelfSigned = allowSelfSigned
    }

    func urlSession(
        _ session: URLSession,
        didReceive challenge: URLAuthenticationChallenge,
        completionHandler: @escaping (URLSession.AuthChallengeDisposition, URLCredential?) -> Void
    ) {
        handle(challenge, completionHandler: completionHandler)
    }

    func urlSession(
        _ session: URLSession,
        task: URLSessionTask,
        didReceive challenge: URLAuthenticationChallenge,
        completionHandler: @escaping (URLSession.AuthChallengeDisposition, URLCredential?) -> Void
    ) {
        handle(challenge, completionHandler: completionHandler)
    }

    func urlSession(
        _ session: URLSession, task: URLSessionTask,
        willPerformHTTPRedirection response: HTTPURLResponse, newRequest request: URLRequest,
        completionHandler: @escaping (URLRequest?) -> Void
    ) {
        let path = task.originalRequest?.url?.path ?? ""
        completionHandler(path.hasSuffix(PhoenixAPI.dictationPath) ? nil : request)
    }

    private func handle(
        _ challenge: URLAuthenticationChallenge,
        completionHandler: @escaping (URLSession.AuthChallengeDisposition, URLCredential?) -> Void
    ) {
        guard challenge.protectionSpace.authenticationMethod == NSURLAuthenticationMethodServerTrust,
              let trust = challenge.protectionSpace.serverTrust
        else {
            completionHandler(.performDefaultHandling, nil)
            return
        }
        let space = challenge.protectionSpace
        let fingerprint = Self.leafFingerprint(trust)
        let existingPin = CertPinStore.evaluateExisting(
            host: space.host, port: space.port, fingerprint: fingerprint)

        // Standard trust still has to succeed (or the explicit private-chain
        // policy below must be enabled). A matching pin proves identity; it
        // does not override the user's current trust setting.
        if SecTrustEvaluateWithError(trust, nil) {
            if existingPin == .reject {
                completionHandler(.cancelAuthenticationChallenge, nil)
            } else {
                completionHandler(.useCredential, URLCredential(trust: trust))
            }
            return
        }

        guard allowSelfSigned,
              Self.isValidWhenPresentedChainIsTrusted(trust, host: space.host),
              let fingerprint
        else {
            completionHandler(.performDefaultHandling, nil)
            return
        }
        switch existingPin {
        case .reject:
            completionHandler(.cancelAuthenticationChallenge, nil)
        case .accept:
            completionHandler(.useCredential, URLCredential(trust: trust))
        case .unpinned:
            switch CertPinStore.evaluate(
                host: space.host, port: space.port, fingerprint: fingerprint)
            {
            case .accept:
                completionHandler(.useCredential, URLCredential(trust: trust))
            case .reject:
                completionHandler(.cancelAuthenticationChallenge, nil)
            }
        }
    }

    /// SHA-256 over the leaf certificate's DER bytes, lowercase hex.
    private static func leafFingerprint(_ trust: SecTrust) -> String? {
        guard let chain = SecTrustCopyCertificateChain(trust) as? [SecCertificate],
              let leaf = chain.first
        else { return nil }
        let der = SecCertificateCopyData(leaf) as Data
        return SHA256.hash(data: der).map { String(format: "%02x", $0) }.joined()
    }

    /// Re-evaluate the server-presented chain with its last certificate as a
    /// local trust anchor. This isolates the intended private/self-signed-root
    /// exception while retaining SSL hostname, validity-period, and key-usage
    /// checks. An expired or wrong-host certificate therefore cannot become
    /// trusted merely because the user enabled private-certificate support.
    private static func isValidWhenPresentedChainIsTrusted(_ trust: SecTrust, host: String) -> Bool {
        guard let chain = SecTrustCopyCertificateChain(trust) as? [SecCertificate],
              let anchor = chain.last
        else { return false }

        var candidate: SecTrust?
        let status = SecTrustCreateWithCertificates(
            chain as CFArray,
            SecPolicyCreateSSL(true, host as CFString),
            &candidate)
        guard status == errSecSuccess, let candidate else { return false }
        guard SecTrustSetAnchorCertificates(candidate, [anchor] as CFArray) == errSecSuccess,
              SecTrustSetAnchorCertificatesOnly(candidate, true) == errSecSuccess
        else { return false }
        return SecTrustEvaluateWithError(candidate, nil)
    }
}

/// Delegate wrapper for read-only document requests that preserves the server's
/// TLS/TOFU pin delegate while refusing HTTP redirects so proxy SSO redirects
/// are never followed silently or treated as document responses.
private final class RedirectRejectingTrustDelegate: NSObject, URLSessionTaskDelegate {
    private let trustDelegate: ServerTrustDelegate

    init(trustDelegate: ServerTrustDelegate) {
        self.trustDelegate = trustDelegate
    }

    func urlSession(
        _ session: URLSession,
        didReceive challenge: URLAuthenticationChallenge,
        completionHandler: @escaping (URLSession.AuthChallengeDisposition, URLCredential?) -> Void
    ) {
        trustDelegate.urlSession(session, didReceive: challenge, completionHandler: completionHandler)
    }

    func urlSession(
        _ session: URLSession,
        task: URLSessionTask,
        didReceive challenge: URLAuthenticationChallenge,
        completionHandler: @escaping (URLSession.AuthChallengeDisposition, URLCredential?) -> Void
    ) {
        trustDelegate.urlSession(session, task: task, didReceive: challenge, completionHandler: completionHandler)
    }

    func urlSession(
        _ session: URLSession,
        task: URLSessionTask,
        willPerformHTTPRedirection response: HTTPURLResponse,
        newRequest request: URLRequest,
        completionHandler: @escaping (URLRequest?) -> Void
    ) {
        completionHandler(nil)
    }
}

/// REST client for the Phoenix API. Non-browser clients authenticate with
/// `Authorization: Bearer <password>`; the phoenix-auth cookie is a
/// browser-only session token, not a client credential.
struct PhoenixAPI: Sendable {
    let baseURL: URL
    let password: String?
    private let trustDelegate: ServerTrustDelegate
    private let session: URLSession
    /// Long-lived session for SSE: effectively no per-request deadline; the
    /// idle timeout covers gaps between events (the server keep-alives).
    private let streamSession: URLSession

    init?(
        baseURL: URL,
        password: String?,
        allowSelfSigned: Bool,
        configuration: URLSessionConfiguration = .default
    ) {
        guard password?.isEmpty != false || baseURL.scheme?.lowercased() == "https" else {
            return nil
        }
        self.baseURL = baseURL
        self.password = password

        let delegate = ServerTrustDelegate(allowSelfSigned: allowSelfSigned)
        self.trustDelegate = delegate

        let config = configuration
        config.timeoutIntervalForRequest = 30
        config.waitsForConnectivity = false
        self.session = URLSession(configuration: config, delegate: delegate, delegateQueue: nil)

        let streamConfig = URLSessionConfiguration.default
        // timeoutIntervalForRequest is an idle timeout for streaming bodies
        // (it resets whenever bytes arrive). The server sends SSE keep-alive
        // comments every 15 s, so 45 s of silence means the connection is dead.
        streamConfig.timeoutIntervalForRequest = 45
        streamConfig.timeoutIntervalForResource = .infinity
        streamConfig.waitsForConnectivity = false
        self.streamSession = URLSession(
            configuration: streamConfig, delegate: delegate, delegateQueue: nil)
    }

    private func request(path: String, query: [URLQueryItem] = []) throws -> URLRequest {
        guard var components = URLComponents(
            url: baseURL.appendingPathComponent(path), resolvingAgainstBaseURL: false)
        else { throw APIError.invalidURL }
        if !query.isEmpty { components.queryItems = query }
        guard let url = components.url else { throw APIError.invalidURL }
        var req = URLRequest(url: url)
        if let password, !password.isEmpty {
            req.setValue("Bearer \(password)", forHTTPHeaderField: "Authorization")
        }
        return req
    }

    private func send<T: Decodable>(_ req: URLRequest, as type: T.Type) async throws -> T {
        let data: Data
        let response: URLResponse
        if req.url?.path.hasSuffix(Self.dictationPath) == true { try Task.checkCancellation() }
        do {
            (data, response) = try await session.data(for: req, delegate: trustDelegate)
        } catch {
            if hasCertificatePinMismatch {
                throw APIError.certificatePinMismatch
            }
            throw APIError.transport(underlying: error)
        }
        guard let http = response as? HTTPURLResponse else {
            throw APIError.transport(underlying: URLError(.badServerResponse))
        }
        guard (200..<300).contains(http.statusCode) else {
            throw APIError.http(
                status: http.statusCode,
                body: String(data: data, encoding: .utf8) ?? "")
        }
        do {
            return try JSONDecoder().decode(type, from: data)
        } catch {
            throw APIError.decoding(underlying: error)
        }
    }

    private var hasCertificatePinMismatch: Bool {
        guard let host = baseURL.host else { return false }
        return CertPinStore.hasMismatch(
            host: host, port: baseURL.port ?? (baseURL.scheme == "https" ? 443 : 80))
    }

    private func get<T: Decodable>(
        _ path: String, query: [URLQueryItem] = [], as type: T.Type
    ) async throws -> T {
        try await send(request(path: path, query: query), as: type)
    }

    private func post<T: Decodable>(
        _ path: String, body: [String: Any], as type: T.Type
    ) async throws -> T {
        var req = try request(path: path)
        req.httpMethod = "POST"
        req.setValue("application/json", forHTTPHeaderField: "Content-Type")
        req.httpBody = try JSONSerialization.data(withJSONObject: body)
        return try await send(req, as: type)
    }

    private func patch<T: Decodable>(
        _ path: String, body: [String: Any], as type: T.Type
    ) async throws -> T {
        var req = try request(path: path)
        req.httpMethod = "PATCH"
        req.setValue("application/json", forHTTPHeaderField: "Content-Type")
        req.httpBody = try JSONSerialization.data(withJSONObject: body)
        return try await send(req, as: type)
    }

    // MARK: - Endpoints

    func authStatus() async throws -> AuthStatusResponse {
        try await get("api/auth/status", as: AuthStatusResponse.self)
    }

    struct ConversationListPage: Sendable {
        var conversations: [Conversation]
        /// Keyed by ProductConversation aggregate identity.
        var readStates: [String: ProductConversationReadState]
        /// Keyed by ProductConversation aggregate identity; absent when the
        /// work scope has no cached PR.
        var cachedPrs: [String: ProductConversationPr]
        var coordinator: CoordinatorListEntry?
    }

    func listConversationPage() async throws -> ConversationListPage {
        conversationListPage(try await listProductConversations())
    }

    func conversationListPage(
        _ response: ProductConversationListResponse
    ) -> ConversationListPage {
        ConversationListPage(
            conversations: response.product_conversations.map(productConversationListRowToConversation),
            readStates: Dictionary(
                response.product_conversations.map { ($0.product_conversation_id, $0.read_state) },
                uniquingKeysWith: { _, latest in latest }),
            cachedPrs: Dictionary(
                response.product_conversations.compactMap { row in
                    row.cached_pr.map { (row.product_conversation_id, $0) }
                },
                uniquingKeysWith: { _, latest in latest }),
            coordinator: response.coordinator)
    }



    /// The working directories of recent conversations that still exist on the server,
    /// most recent first: what the web's directory picker offers.
    func recentDirectories() async throws -> [String] {
        try await get("api/recent-management-root-suggestions", as: RecentDirectorySuggestions.self).paths
    }

    func listProductConversations() async throws -> ProductConversationListResponse {
        try await get("api/product-conversations", as: ProductConversationListResponse.self)
    }

    func getConversation(id: String, afterSequence: Int64 = 0) async throws
        -> ConversationWithMessagesResponse
    {
        var query: [URLQueryItem] = []
        if afterSequence > 0 {
            query.append(URLQueryItem(name: "after_sequence", value: String(afterSequence)))
        }
        return try await get(
            "api/conversations/\(id)", query: query,
            as: ConversationWithMessagesResponse.self)
    }

    /// The aligned window of messages before `beforeSequence`, oldest first.
    func getMessages(conversationId: String, before beforeSequence: Int64, limit: Int) async throws -> MessageSlice {
        try await get(
            "api/conversations/\(conversationId)/messages",
            query: [
                URLQueryItem(name: "before_message_sequence", value: String(beforeSequence)),
                URLQueryItem(name: "limit", value: String(limit)),
            ],
            as: MessageSlice.self)
    }

    func getProductConversation(
        reference: String,
        before: String? = nil,
        messageLimit: Int? = nil
    ) async throws -> ProductConversationSnapshot {
        var query: [URLQueryItem] = []
        if let before, !before.isEmpty {
            query.append(URLQueryItem(name: "before", value: before))
        }
        if let messageLimit {
            query.append(URLQueryItem(name: "message_limit", value: String(messageLimit)))
        }
        return try await get(
            "api/product-conversations/\(reference)", query: query,
            as: ProductConversationSnapshot.self)
    }

    func productConversationListRowToConversation(_ row: ProductConversationListRow) -> Conversation {
        let closeAction: ProductConversationCloseAction? = switch row.lifecycle {
        case .open(let closeAction): closeAction
        case .history: nil
        }
        let (presentationMode, requiresAction): (String?, Bool?) = switch row.presentation {
        case .needsAction:
            ("needs_action", true)
        case .state(_, let presentationMode):
            (presentationMode, false)
        }

        return Conversation(
            id: row.latest_transcript_row_id,
            product_conversation_id: row.product_conversation_id,
            chain_root_id: row.canonical_root.transcript_row_id == row.latest_transcript_row_id
                ? nil
                : row.canonical_root.transcript_row_id,
            slug: row.canonical_root.slug,
            title: row.canonical_root.title,
            model: nil,
            cwd: nil,
            created_at: nil,
            updated_at: row.updated_at,
            message_count: nil,
            state: nil,
            state_updated_at: nil,
            branch_name: nil,
            task_title: nil,
            archived: row.lifecycle == .history,
            product_close_action: closeAction,
            project_name: nil,
            conv_mode_label: nil,
            presentation_mode: presentationMode,
            requires_action: requiresAction,
            transcript_generation: nil,
            runtime_role: nil,
            identity_source: Conversation.listIdentitySource)
    }

    /// Idempotent by `messageId`: the server returns success without a
    /// duplicate when the same id is resent, which makes offline retries safe.
    func sendChat(conversationId: String, text: String, images: [ImagePayload], messageId: String)
        async throws -> ChatResponse
    {
        try await post(
            "api/conversations/\(conversationId)/chat",
            body: [
                "text": text,
                "message_id": messageId,
                "images": images.map { ["data": $0.data, "media_type": $0.media_type] },
                "user_agent": "PhoenixMobile-iOS",
            ],
            as: ChatResponse.self)
    }

    func reconcileAcceptedMessages(conversationId: String, messageIds: [String]) async throws
        -> ReconcileAcceptedMessagesResponse
    {
        try await post(
            "api/conversations/\(conversationId)/messages/reconcile",
            body: ["message_ids": messageIds],
            as: ReconcileAcceptedMessagesResponse.self)
    }

    func createProductConversation(body: Data) async throws -> CreationAccepted {
        var req = try request(path: "api/product-conversations/new")
        req.httpMethod = "POST"
        req.setValue("application/json", forHTTPHeaderField: "Content-Type")
        req.httpBody = body
        return try await send(req, as: CreationAccepted.self)
    }

    func productCreation(requestId: String) async throws -> CreationStatus {
        try await get("api/product-conversations/creation/\(requestId)", as: CreationStatus.self)
    }

    func cancelProductCreation(requestId: String) async throws {
        _ = try await post(
            "api/product-conversations/creation/\(requestId)/cancel", body: [:], as: JSONValue.self)
    }

    func retryProductCreationDelivery(requestId: String) async throws {
        _ = try await post(
            "api/product-conversations/creation/\(requestId)/retry-delivery", body: [:], as: JSONValue.self)
    }

    func deleteProductCreation(requestId: String) async throws {
        var req = try request(path: "api/product-conversations/creation/\(requestId)")
        req.httpMethod = "DELETE"
        _ = try await send(req, as: JSONValue.self)
    }

    /// Takes a message queued for after the current turn out of the queue. The server
    /// answers success also when it is no longer queued.
    func withdrawSteeringMessage(conversationId: String, messageId: String) async throws {
        var req = try request(path: "api/conversations/\(conversationId)/steering-queue/\(messageId)")
        req.httpMethod = "DELETE"
        _ = try await send(req, as: JSONValue.self)
    }

    func cancel(conversationId: String) async throws -> CancelResponse {
        try await post(
            "api/conversations/\(conversationId)/cancel", body: [:], as: CancelResponse.self)
    }

    func markProductConversationRead(
        productConversationId: String, advance: ProductConversationReadAdvance
    ) async throws -> ProductConversationReadState {
        try await post(
            "api/product-conversations/\(productConversationId)/read",
            body: ["kind": advance.rawValue],
            as: ProductConversationReadState.self)
    }

    func markProductConversationUnread(productConversationId: String) async throws
        -> ProductConversationReadState
    {
        try await post(
            "api/product-conversations/\(productConversationId)/unread",
            body: [:],
            as: ProductConversationReadState.self)
    }

    func renameProductConversation(reference: String, title: String) async throws
        -> ProductConversationListRow
    {
        try await patch(
            "api/product-conversations/\(reference)/title",
            body: ["title": title],
            as: ProductConversationListRow.self)
    }

    func regenerateProductConversationName(reference: String) async throws
        -> ProductConversationListRow
    {
        try await post(
            "api/product-conversations/\(reference)/regenerate-name",
            body: [:],
            as: ProductConversationListRow.self)
    }

    func closeProductConversation(reference: String) async throws {
        struct SuccessResponse: Codable { var success: Bool? }
        _ = try await post(
            "api/product-conversations/\(reference)/close", body: [:], as: SuccessResponse.self)
    }

    func confirmCloseStopWork(conversationId: String, attemptId: String) async throws {
        struct SuccessResponse: Codable { var success: Bool? }
        _ = try await post(
            "api/conversations/\(conversationId)/close/confirm-stop-work",
            body: ["attempt_id": attemptId],
            as: SuccessResponse.self)
    }

    func confirmCloseLossRetirement(
        conversationId: String,
        attemptId: String,
        inspection: ProductConversationCloseInspection
    ) async throws {
        struct SuccessResponse: Codable { var success: Bool? }
        _ = try await post(
            "api/conversations/\(conversationId)/close/confirm-loss-retirement",
            body: [
                "attempt_id": attemptId,
                "inspection_generation": inspection.generation,
                "inspection_fingerprint": inspection.fingerprint,
            ],
            as: SuccessResponse.self)
    }

    func cancelClose(conversationId: String, attemptId: String) async throws {
        struct SuccessResponse: Codable { var success: Bool? }
        _ = try await post(
            "api/conversations/\(conversationId)/close/cancel-before-retirement",
            body: ["attempt_id": attemptId],
            as: SuccessResponse.self)
    }

    func retryCloseRetirement(conversationId: String, attemptId: String) async throws {
        struct SuccessResponse: Codable { var success: Bool? }
        _ = try await post(
            "api/conversations/\(conversationId)/close/retry-retirement",
            body: ["attempt_id": attemptId],
            as: SuccessResponse.self)
    }

    func archive(conversationId: String) async throws {
        struct OkResponse: Codable { var ok: Bool? }
        _ = try await post(
            "api/conversations/\(conversationId)/archive", body: [:], as: OkResponse.self)
    }

    /// Clears a user-resumable error state. The server responds 409 when
    /// the error is not dismissable or the conversation isn't errored.
    /// What `continue` answered: the continuation, and whether its opening handoff was
    /// sent (`accepted`), an earlier request made it (`already_exists`), or it exists but
    /// its opening was not sent (`dispatch_failed`).
    struct ContinuationResult: Decodable, Equatable {
        var conversation_id: String
        var status: String
        var error: String?
    }

    /// Creates the context continuation with `handoff` as its opening. `messageID` makes a
    /// repeated request the same request.
    func continueConversation(
        conversationId: String, handoff: String, summaryMessageID: String?, messageID: String
    ) async throws -> ContinuationResult {
        var body: [String: Any] = ["handoff": handoff, "message_id": messageID, "user_agent": "Phoenix iOS"]
        if let summaryMessageID { body["source"] = ["kind": "summary", "message_id": summaryMessageID] }
        return try await post(
            "api/conversations/\(conversationId)/continue", body: body, as: ContinuationResult.self)
    }

    /// Sends the saved opening handoff of this conversation's continuation again, after it
    /// was not sent.
    func retryContinuationOpening(conversationId: String) async throws -> ContinuationResult {
        try await post(
            "api/conversations/\(conversationId)/retry-continuation-opening", body: [:],
            as: ContinuationResult.self)
    }

    /// Generates the continuation summary again after it failed.
    func triggerContinuation(conversationId: String) async throws {
        struct SuccessResponse: Codable { var success: Bool? }
        _ = try await post(
            "api/conversations/\(conversationId)/trigger-continuation", body: [:], as: SuccessResponse.self)
    }

    func dismissError(conversationId: String) async throws {
        struct SuccessResponse: Codable { var success: Bool? }
        _ = try await post(
            "api/conversations/\(conversationId)/dismiss-error", body: [:],
            as: SuccessResponse.self)
    }

    // Task approval (awaiting_task_approval): the server 400s when the
    // conversation isn't in that state — e.g. another client decided first.

    func approveTask(
        conversationId: String,
        handoff: TaskApprovalHandoff
    ) async throws {
        struct ApprovalResponse: Codable { var success: Bool? }
        _ = try await post(
            "api/conversations/\(conversationId)/approve-task",
            body: ["handoff": handoff.rawValue],
            as: ApprovalResponse.self)
    }

    func rejectTask(conversationId: String) async throws {
        struct SuccessResponse: Codable { var success: Bool? }
        _ = try await post(
            "api/conversations/\(conversationId)/reject-task", body: [:],
            as: SuccessResponse.self)
    }

    func sendTaskFeedback(conversationId: String, annotations: String) async throws {
        struct SuccessResponse: Codable { var success: Bool? }
        _ = try await post(
            "api/conversations/\(conversationId)/task-feedback",
            body: ["annotations": annotations],
            as: SuccessResponse.self)
    }

    // Question response (awaiting_user_response): the server 409s when the
    // conversation isn't in that state — e.g. answered from another client.

    func respondToQuestion(
        conversationId: String,
        requestId: String?,
        answers: [String: String],
        annotations: [String: QuestionAnnotation] = [:]
    ) async throws {
        struct SuccessResponse: Codable { var success: Bool? }
        var body: [String: Any] = ["answers": answers]
        if let requestId { body["request_id"] = requestId }
        if !annotations.isEmpty { body["annotations"] = annotations.mapValues(\.wire) }
        _ = try await post(
            "api/conversations/\(conversationId)/respond",
            body: body,
            as: SuccessResponse.self)
    }

    func dismissQuestion(conversationId: String, requestId: String?) async throws {
        struct SuccessResponse: Codable { var success: Bool? }
        var body: [String: Any] = [:]
        if let requestId { body["request_id"] = requestId }
        _ = try await post(
            "api/conversations/\(conversationId)/dismiss-question", body: body,
            as: SuccessResponse.self)
    }

    func getCoordinatorProjection() async throws -> Conversation {
        try await get("api/global/coordinator", as: ConversationResponse.self).conversation
    }

    /// Get-or-create the fleet Coordinator's writable transcript row. The
    /// list surface is aggregate-keyed, but live Coordinator transcript work
    /// still uses the ordinary conversation endpoints.
    func ensureCoordinator() async throws -> Conversation {
        try await post("api/global/coordinator", body: [:], as: ConversationResponse.self)
            .conversation
    }

    private func validateStatus(_ response: URLResponse, data: Data) throws {
        guard let http = response as? HTTPURLResponse else {
            throw APIError.transport(underlying: URLError(.badServerResponse))
        }
        guard (200..<300).contains(http.statusCode) else {
            throw APIError.http(
                status: http.statusCode,
                body: String(data: data, encoding: .utf8) ?? "")
        }
    }

    func validateCwd(path: String) async throws -> ValidateCwdResponse {
        try await get(
            "api/validate-cwd",
            query: [URLQueryItem(name: "path", value: path)],
            as: ValidateCwdResponse.self)
    }

    static let dictationPath = "/api/dictation"

    func dictationModels() async -> [DictationModel] {
        struct Capability: Decodable { let models: [String] }
        guard password?.isEmpty == false, var req = try? request(path: Self.dictationPath) else { return [] }
        req.cachePolicy = .reloadIgnoringLocalCacheData
        // Serial cold probes have a 45-second limit per model.
        req.timeoutInterval = 45 * Double(DictationModel.allCases.count) + 10
        let data = try? await send(req, as: Capability.self)
        return DictationModel.offered(data?.models ?? [])
    }

    @MainActor
    func transcribe(_ pcm: Data, model: DictationModel, whileCurrent: () -> Bool) async throws -> String {
        struct Transcript: Decodable { let text: String }
        guard password?.isEmpty == false, !pcm.isEmpty, pcm.count.isMultiple(of: 2),
              pcm.count <= DictationPCM.limit else { throw APIError.invalidURL }
        var req = try request(path: Self.dictationPath, query: [URLQueryItem(name: "model", value: model.rawValue)])
        req.httpMethod = "POST"
        req.httpBody = pcm
        req.timeoutInterval = 60
        req.setValue("application/octet-stream", forHTTPHeaderField: "Content-Type")
        try Task.checkCancellation()
        guard whileCurrent() else { throw CancellationError() }
        let result = try await send(req, as: Transcript.self)
        let text = result.text.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !text.isEmpty else { throw APIError.http(status: 422, body: "") }
        return text
    }

    func models() async throws -> ModelsResponse {
        try await get("api/models", as: ModelsResponse.self)
    }

    // MARK: - SSE

    /// Requests from now on use new connections: the network has changed, or may have
    /// while the app was suspended, and an idle connection does not notice.
    func abandonConnections() {
        session.flush {}
        streamSession.flush {}
    }

    private func openBytes(
        for request: URLRequest, within deadline: TimeInterval
    ) async throws -> (URLSession.AsyncBytes, URLResponse) {
        let streamSession = streamSession, delegate = trustDelegate
        return try await Deadline.race(
            within: deadline,
            onTimeout: { streamSession.flush {} },
            discardingLate: { bytes, _ in bytes.task.cancel() }
        ) {
            try await streamSession.bytes(for: request, delegate: delegate)
        }
    }

    /// The list stream, whose first event is the list (REQ-IOS-005).
    func openProductConversationEventStream(
        within deadline: TimeInterval
    ) async throws -> URLSession.AsyncBytes {
        var req = try request(path: "api/product-conversations/events")
        req.setValue("text/event-stream", forHTTPHeaderField: "Accept")
        // Also the limit between bytes once it streams, so not below that one.
        req.timeoutInterval = max(45, deadline)
        let (bytes, response): (URLSession.AsyncBytes, URLResponse)
        do {
            (bytes, response) = try await openBytes(for: req, within: deadline)
        } catch {
            if hasCertificatePinMismatch { throw APIError.certificatePinMismatch }
            throw APIError.transport(underlying: error)
        }
        guard let http = response as? HTTPURLResponse else {
            throw APIError.transport(underlying: URLError(.badServerResponse))
        }
        guard http.statusCode == 200 else {
            throw APIError.http(status: http.statusCode, body: "")
        }
        return bytes
    }

    /// Read one server-allowlisted workspace or Coordinator-home document via
    /// `GET /api/files/read`. Called only on explicit user tap, never on render.
    /// Rejects redirects, cross-origin responses, and non-JSON responses (such as
    /// reverse-proxy HTML sign-in pages) so they are never treated as documents.
    func readFile(path: String, cwd: String) async throws -> ReadFileResponse {
        var req = try request(
            path: "api/files/read",
            query: [
                URLQueryItem(name: "path", value: path),
                URLQueryItem(name: "cwd", value: cwd),
            ]
        )
        req.setValue("application/json", forHTTPHeaderField: "Accept")
        let (data, _) = try await sendDocumentRequest(
            req,
            expectedPathPrefix: "/api/files/read",
            expectedContent: .json
        )
        do {
            return try JSONDecoder().decode(ReadFileResponse.self, from: data)
        } catch {
            throw APIError.decoding(underlying: error)
        }
    }

    /// Fetch authenticated preview image bytes returned by `ReadFileResponse.image`.
    /// Accepts only server-relative `/preview/...` paths on the configured origin,
    /// rejecting redirects, cross-origin responses, and non-image responses.
    func readPreviewImageData(previewURL: String) async throws -> Data {
        guard previewURL.hasPrefix("/preview/"),
              !previewURL.hasPrefix("//"),
              let parsed = URLComponents(string: previewURL),
              parsed.scheme == nil,
              parsed.host == nil,
              parsed.percentEncodedPath.hasPrefix("/preview/")
        else {
            throw APIError.invalidURL
        }
        guard var base = URLComponents(url: baseURL, resolvingAgainstBaseURL: false) else {
            throw APIError.invalidURL
        }
        let basePath = base.percentEncodedPath.hasSuffix("/")
            ? String(base.percentEncodedPath.dropLast())
            : base.percentEncodedPath
        base.percentEncodedPath = basePath + parsed.percentEncodedPath
        base.percentEncodedQuery = parsed.percentEncodedQuery
        guard let url = base.url else { throw APIError.invalidURL }
        var req = URLRequest(url: url)
        req.setValue("image/*", forHTTPHeaderField: "Accept")
        if let password, !password.isEmpty {
            req.setValue("Bearer \(password)", forHTTPHeaderField: "Authorization")
        }
        let (data, _) = try await sendDocumentRequest(
            req,
            expectedPathPrefix: "/preview/",
            expectedContent: .image
        )
        guard data.count <= 10 * 1024 * 1024 else {
            throw APIError.http(status: 413, body: "Image too large (max 10MB)")
        }
        return data
    }

    enum ExpectedDocumentContent {
        case json
        case image
    }

    private func sendDocumentRequest(
        _ req: URLRequest,
        expectedPathPrefix: String,
        expectedContent: ExpectedDocumentContent
    ) async throws -> (Data, HTTPURLResponse) {
        let delegate = RedirectRejectingTrustDelegate(trustDelegate: trustDelegate)
        let data: Data
        let response: URLResponse
        do {
            (data, response) = try await session.data(for: req, delegate: delegate)
        } catch {
            if Task.isCancelled || error is CancellationError || (error as? URLError)?.code == .cancelled {
                throw CancellationError()
            }
            if hasCertificatePinMismatch {
                throw APIError.certificatePinMismatch
            }
            throw APIError.transport(underlying: error)
        }
        guard let http = response as? HTTPURLResponse else {
            throw APIError.transport(underlying: URLError(.badServerResponse))
        }
        try Self.validateDocumentResponse(
            http,
            bodyData: data,
            expectedBaseURL: baseURL,
            expectedPathPrefix: expectedPathPrefix,
            expectedContent: expectedContent
        )
        return (data, http)
    }

    /// Verify that a document response came from the exact configured Phoenix origin
    /// and route prefix, was not redirected, and carries the expected media type
    /// (preventing proxy auth redirects or HTML sign-in pages from being treated
    /// as document content).
    static func validateDocumentResponse(
        _ http: HTTPURLResponse,
        bodyData: Data,
        expectedBaseURL: URL,
        expectedPathPrefix: String,
        expectedContent: ExpectedDocumentContent
    ) throws {
        if (300..<400).contains(http.statusCode) {
            throw APIError.unexpectedDocumentResponse(
                "The server redirected this document request (HTTP \(http.statusCode)). Sign in through your proxy or check your server settings."
            )
        }
        guard (200..<300).contains(http.statusCode) else {
            throw APIError.http(
                status: http.statusCode,
                body: String(data: bodyData, encoding: .utf8) ?? ""
            )
        }
        guard let responseURL = http.url,
              matchesExactOrigin(responseURL, expectedBaseURL),
              matchesExpectedPath(responseURL, expectedBaseURL: expectedBaseURL, prefix: expectedPathPrefix)
        else {
            throw APIError.unexpectedDocumentResponse(
                "The document response came from an unexpected origin or route and was rejected."
            )
        }
        let mediaType = Self.mediaType(from: http)
        switch expectedContent {
        case .json:
            guard let mediaType, mediaType == "application/json" || mediaType.hasSuffix("+json") else {
                throw APIError.unexpectedDocumentResponse(
                    "The server returned \(mediaType ?? "a non-JSON response") instead of a Phoenix document payload (for example, a proxy sign-in page)."
                )
            }
        case .image:
            guard let mediaType, mediaType.hasPrefix("image/") else {
                throw APIError.unexpectedDocumentResponse(
                    "The server returned \(mediaType ?? "a non-image response") instead of an image payload."
                )
            }
        }
    }

    private static func mediaType(from http: HTTPURLResponse) -> String? {
        guard let raw = http.value(forHTTPHeaderField: "Content-Type") else { return nil }
        let typePart = raw.split(separator: ";", maxSplits: 1).first?
            .trimmingCharacters(in: .whitespacesAndNewlines)
            .lowercased()
        return typePart?.isEmpty == false ? typePart : nil
    }

    private static func matchesExactOrigin(_ candidate: URL, _ expected: URL) -> Bool {
        guard let candidateScheme = candidate.scheme?.lowercased(),
              let expectedScheme = expected.scheme?.lowercased(),
              candidateScheme == expectedScheme,
              let candidateHost = candidate.host?.lowercased(),
              let expectedHost = expected.host?.lowercased(),
              !candidateHost.isEmpty,
              candidateHost == expectedHost
        else { return false }
        let candidatePort = candidate.port ?? (candidateScheme == "https" ? 443 : 80)
        let expectedPort = expected.port ?? (expectedScheme == "https" ? 443 : 80)
        return candidatePort == expectedPort
    }

    private static func matchesExpectedPath(_ candidate: URL, expectedBaseURL: URL, prefix: String) -> Bool {
        let baseRaw = URLComponents(url: expectedBaseURL, resolvingAgainstBaseURL: false)?.percentEncodedPath ?? ""
        let trimmedBase = baseRaw.hasSuffix("/") ? String(baseRaw.dropLast()) : baseRaw
        let candidatePath = URLComponents(url: candidate, resolvingAgainstBaseURL: false)?.percentEncodedPath ?? ""
        let expectedPrefix = trimmedBase + prefix
        if prefix.hasSuffix("/") {
            return candidatePath.hasPrefix(expectedPrefix)
        }
        return candidatePath == expectedPrefix || candidatePath.hasPrefix(expectedPrefix + "/")
    }

    /// Open the conversation event stream. The caller consumes raw bytes via
    /// SSEParser; each (re)connect delivers a fresh `init` snapshot including
    /// the server's replay ring, so no separate `after` bookkeeping is needed.
    func openStream(
        conversationId: String, within deadline: TimeInterval
    ) async throws -> (URLSession.AsyncBytes, HTTPURLResponse) {
        var req = try request(path: "api/conversations/\(conversationId)/stream")
        req.setValue("text/event-stream", forHTTPHeaderField: "Accept")
        // Also the limit between bytes once it streams, so not below that one.
        req.timeoutInterval = max(45, deadline)
        let (bytes, response): (URLSession.AsyncBytes, URLResponse)
        do {
            (bytes, response) = try await openBytes(for: req, within: deadline)
        } catch {
            if hasCertificatePinMismatch {
                throw APIError.certificatePinMismatch
            }
            throw APIError.transport(underlying: error)
        }
        guard let http = response as? HTTPURLResponse else {
            throw APIError.transport(underlying: URLError(.badServerResponse))
        }
        guard http.statusCode == 200 else {
            throw APIError.http(status: http.statusCode, body: "")
        }
        return (bytes, http)
    }
}

extension PhoenixAPI: CreationAPI {}
