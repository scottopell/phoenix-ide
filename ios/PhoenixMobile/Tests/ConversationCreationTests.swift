import XCTest

@testable import PhoenixMobile

/// REQ-IOS-009: one request, replayed until the server has answered for it.
@MainActor
final class ConversationCreationTests: XCTestCase {
    private let request = CreationRequest(
        request_id: "r-1", cwd: "/repo", objective: "Do it", model: "m")

    override func setUp() async throws {
        DiskStore.baseDirectory = FileManager.default.temporaryDirectory
            .appendingPathComponent("phoenix-creation-\(UUID().uuidString)")
        try FileManager.default.createDirectory(
            at: DiskStore.baseDirectory, withIntermediateDirectories: true)
    }

    /// A server that keeps one job for each request id, as the real one does.
    private final class Server: CreationAPI, @unchecked Sendable {
        enum Fault { case none, lostBefore, lostAfter, http(Int), undecodable, conflictAfter }
        var duringSend: () -> Void = {}

        var faults: [Fault] = []
        var kind = "pending"
        var row: String?
        var error: String?
        var actions: [String] = []
        private(set) var jobs: [String: Data] = [:]
        private(set) var posts: [(body: Data, known: Bool)] = []
        private(set) var asked = 0
        var duringAsk: () -> Void = {}
        /// Set to hold each status answer until `release` is called.
        var holdsAnswers = false
        /// The answers held, kept on the main actor, where the test waits and releases.
        @MainActor private(set) var held: [CheckedContinuation<Void, Never>] = []
        @MainActor func release() { held.forEach { $0.resume() }; held = [] }
        private(set) var cancelled: [String] = []
        private(set) var deleted: [String] = []
        /// Answers about a request nobody made.
        var answersForAnother = false

        private func fault() -> Fault { faults.isEmpty ? .none : faults.removeFirst() }
        private let lost = APIError.transport(underlying: URLError(.timedOut))

        func createProductConversation(body: Data) async throws -> CreationAccepted {
            let sent = try JSONDecoder().decode(CreationRequest.self, from: body)
            await MainActor.run { duringSend() }
            posts.append((body, jobs[sent.request_id] != nil))
            let fault = fault()
            switch fault {
            case .lostBefore: throw lost
            // The server replays a request it has, so it does not find fault with it.
            case .http(let status) where !([400, 409, 422].contains(status) && jobs[sent.request_id] != nil):
                throw APIError.http(status: status, body: #"{"error":"no \#(status)"}"#)
            case .none, .lostAfter, .undecodable, .http, .conflictAfter: break
            }
            if let job = jobs[sent.request_id], job != body {
                throw APIError.http(status: 409, body: #"{"error":"conflict"}"#)
            }
            jobs[sent.request_id] = body
            if case .lostAfter = fault { throw lost }
            if case .conflictAfter = fault { throw APIError.http(status: 409, body: "") }
            if case .undecodable = fault { throw APIError.decoding(underlying: URLError(.cannotParseResponse)) }
            return CreationAccepted(request_id: answersForAnother ? "r-2" : sent.request_id, product_conversation_id: "pc")
        }

        func productCreation(requestId: String) async throws -> CreationStatus {
            asked += 1
            await MainActor.run { duringAsk() }
            if holdsAnswers {
                await withCheckedContinuation { continuation in
                    DispatchQueue.main.async { MainActor.assumeIsolated { self.held.append(continuation) } }
                }
            }
            switch fault() {
            case .lostBefore, .lostAfter: throw lost
            case .http(let status): throw APIError.http(status: status, body: "")
            case .undecodable: throw APIError.decoding(underlying: URLError(.cannotParseResponse))
            case .none, .conflictAfter: break
            }
            guard jobs[requestId] != nil else { throw APIError.http(status: 404, body: "") }
            return CreationStatus(
                kind: kind, request_id: answersForAnother ? "r-2" : requestId, product_conversation_id: "pc",
                transcript_row_id: row, error: error, allowed_actions: actions)
        }

        func cancelProductCreation(requestId: String) async throws { cancelled.append(requestId) }

        func deleteProductCreation(requestId: String) async throws {
            deleted.append(requestId)
            jobs[requestId] = nil
        }

        private(set) var redelivered: [String] = []
        var redeliveryFails = false
        /// The retry is taken, and its answer does not arrive.
        var redeliveryIsLost = false

        func retryProductCreationDelivery(requestId: String) async throws {
            redelivered.append(requestId)
            if redeliveryFails { throw APIError.http(status: 409, body: #"{"error":"not retryable now"}"#) }
            if redeliveryIsLost { throw lost }
        }

        func forget() { jobs = [:] }
    }

    private func make(server: String = "https://s") -> ConversationCreation { ConversationCreation(server: server) }

    private var stored: CreationRecord? {
        DiskStore.loadVersioned(
            CreationRecord.self, name: ConversationCreation.storeName,
            version: ConversationCreation.schemaVersion)
    }

    // MARK: - Once

    func testItIsSavedBeforeItIsSentAndOpensWhenItIsPublished() async {
        let creation = make(), server = Server()
        XCTAssertTrue(creation.start(request))
        XCTAssertEqual(stored?.request, request)
        XCTAssertEqual(stored?.sent, false)
        await creation.step(server)
        XCTAssertEqual(stored?.sent, true)
        XCTAssertEqual(stored?.productConversationId, "pc")
        XCTAssertEqual(creation.state, .waiting(nil))
        server.kind = "published"
        server.row = "row-1"
        await creation.step(server)
        XCTAssertEqual(creation.state, .published(transcriptRowId: "row-1"))
        XCTAssertNil(stored)
        XCTAssertEqual(server.posts.count, 1)
    }

    func testAnAnswerThatIsLostIsAskedForAndNotSentAgain() async {
        for fault in [Server.Fault.lostAfter, .undecodable] {
            let creation = make(), server = Server()
            server.faults = [fault]
            XCTAssertTrue(creation.start(request))
            await creation.step(server)
            XCTAssertTrue(creation.state.isWaiting)
            XCTAssertNil(creation.record?.productConversationId)
            XCTAssertFalse(creation.canStopShowing, "there may be a chat")
            await creation.step(server)
            XCTAssertEqual(creation.record?.productConversationId, "pc")
            XCTAssertTrue(creation.canStopShowing)
            XCTAssertEqual(server.posts.count, 1)
            creation.stopShowing()
            XCTAssertNil(stored)
        }
    }

    func testARequestThatDidNotArriveIsSentAgainAsItWas() async {
        let creation = make(), server = Server()
        server.faults = [.lostBefore]
        XCTAssertTrue(creation.start(request))
        await creation.step(server)
        await creation.step(server)
        XCTAssertEqual(server.posts.count, 2)
        XCTAssertEqual(server.posts[0].body, server.posts[1].body)
        XCTAssertEqual(server.jobs.count, 1)
    }

    /// The app was killed after the record was saved, before or after it was sent.
    func testARelaunchGoesOnWithTheSameRequest() async {
        for arrived in [false, true] {
            let server = Server()
            let before = make()
            XCTAssertTrue(before.start(request))
            server.faults = [arrived ? .lostAfter : .lostBefore]
            await before.step(server)
            let after = make()
            XCTAssertTrue(after.state.isWaiting)
            XCTAssertFalse(after.start(CreationRequest(
                request_id: "r-2", cwd: "/repo", objective: "Do it", model: "m")))
            await after.step(server)
            XCTAssertEqual(server.jobs.count, 1)
            XCTAssertEqual(server.posts.count, arrived ? 1 : 2)
            after.stopShowing()
            XCTAssertNil(after.record)
        }
    }

    func testARecordOfAnotherServerIsNotSent() async {
        XCTAssertTrue(make(server: "https://a").start(request))
        let other = make(server: "https://b"), server = Server()
        await other.step(server)
        XCTAssertEqual(server.posts.count + server.asked, 0)
        XCTAssertEqual(other.state, .waiting("This chat is being created on https://a."))
        XCTAssertTrue(other.canStopShowing)
    }

    // MARK: - Rejection

    func testARejectionReleasesTheFormAndSaysWhy() async {
        for status in [400, 401, 404, 405, 409, 413, 422] {
            let creation = make(), server = Server()
            server.faults = [.http(status)]
            XCTAssertTrue(creation.start(request))
            await creation.step(server)
            XCTAssertEqual(creation.state, .failed("no \(status)"))
            XCTAssertNil(creation.record)
            XCTAssertNil(stored)
        }
    }

    func testAnUncertainAnswerKeepsTheRequest() async {
        for status in [408, 425, 429, 500, 502, 503] {
            let creation = make(), server = Server()
            server.faults = [.http(status)]
            XCTAssertTrue(creation.start(request))
            await creation.step(server)
            XCTAssertTrue(creation.state.isWaiting, "\(status)")
            XCTAssertEqual(stored?.request, request)
            await creation.step(server)
            creation.stopShowing()
        }
    }

    /// An earlier send may have arrived, so "not signed in" says nothing about it.
    func testAfterASendThatMayHaveArrivedOnlyAnAnswerAboutTheRequestRejects() {
        for status in [401, 403, 404, 405, 413] {
            XCTAssertTrue(ConversationCreation.rejects(APIError.http(status: status, body: ""), wasSent: false))
            XCTAssertFalse(ConversationCreation.rejects(APIError.http(status: status, body: ""), wasSent: true))
        }
        for status in [400, 409, 422] {
            XCTAssertTrue(ConversationCreation.rejects(APIError.http(status: status, body: ""), wasSent: true))
        }
        XCTAssertTrue(ConversationCreation.rejects(APIError.certificatePinMismatch, wasSent: false))
        XCTAssertFalse(ConversationCreation.rejects(APIError.certificatePinMismatch, wasSent: true))
    }

    // MARK: - The end

    func testAFailedCreationCanBeEditedOrDiscarded() async {
        for discards in [false, true] {
            let creation = make(), server = Server()
            XCTAssertTrue(creation.start(request))
            await creation.step(server)
            server.kind = "failed"
            server.error = "origin did not answer"
            server.actions = ["delete", "start_over"]
            await creation.step(server)
            XCTAssertEqual(creation.state, .failed("origin did not answer"))
            XCTAssertTrue(creation.canDiscard)
            if discards {
                await creation.discard(server)
                XCTAssertEqual(server.deleted, ["r-1"])
            } else {
                XCTAssertEqual(creation.editAgain(), request)
                XCTAssertEqual(server.deleted, [])
            }
            XCTAssertEqual(creation.state, .none)
            XCTAssertNil(stored)
        }
    }

    /// Such an answer says nothing about this one, so nothing is adopted or opened.
    func testAnAnswerForAnotherRequestIsNotAdopted() async {
        let creation = make(), server = Server()
        server.answersForAnother = true
        server.kind = "published"
        server.row = "another"
        XCTAssertTrue(creation.start(request))
        for _ in 0..<3 {
            await creation.step(server)
            XCTAssertTrue(creation.state.isWaiting)
            XCTAssertNotNil(stored)
            XCTAssertNil(stored?.productConversationId)
        }
        server.answersForAnother = false
        server.row = "own"
        await creation.step(server)
        XCTAssertEqual(creation.state, .published(transcriptRowId: "own"))
        XCTAssertEqual(server.posts.count, 1)
    }

    func testSpellingsOfAnAddressAreOneServer() {
        for other in ["HTTPS://S.example", "https://s.example:443", "https://s.example/", " https://s.example"] {
            XCTAssertEqual(ConversationCreation.identity(other), ConversationCreation.identity("https://s.example"), other)
        }
        for other in ["http://s.example", "https://s.example:8031", "https://s.example/a", "https://t.example"] {
            XCTAssertNotEqual(ConversationCreation.identity(other), ConversationCreation.identity("https://s.example"), other)
        }
    }

    func testARecordSavedUnderAnotherSpellingGoesOn() async {
        XCTAssertTrue(make(server: "https://S.example/").start(request))
        let restored = make(server: "https://s.example"), server = Server()
        XCTAssertFalse(restored.canStopShowing)
        await restored.step(server)
        XCTAssertEqual(server.posts.count, 1)
    }

    func testARecordIsShownOutsideTheFormUntilItIsSettled() async {
        XCTAssertFalse(ConversationCreation.isSaved)
        let creation = make(), server = Server()
        XCTAssertTrue(creation.start(request))
        XCTAssertTrue(ConversationCreation.isSaved)
        await creation.step(server)
        XCTAssertTrue(ConversationCreation.isSaved)
        (server.kind, server.row) = ("published", "row")
        await creation.step(server)
        XCTAssertFalse(ConversationCreation.isSaved)
    }

    /// The form cannot be closed while it is, since that would cancel it.
    func testASendSaysThatItIsUnderWay() async {
        let creation = make(), server = Server()
        XCTAssertTrue(creation.start(request))
        XCTAssertFalse(creation.isSending)
        server.duringSend = { XCTAssertTrue(creation.isSending) }
        await creation.step(server)
        XCTAssertEqual(server.posts.count, 1)
        XCTAssertFalse(creation.isSending)
        let failing = Server()
        failing.faults = [.lostBefore]
        ConversationCreationTests.clear()
        let other = make()
        XCTAssertTrue(other.start(request))
        await other.step(failing)
        XCTAssertFalse(other.isSending, "also after a failure")
    }

    /// An identifier the server has is asked about before anything is given up.
    func testAConflictIsAskedAboutAndAdopted() async {
        let creation = make(), server = Server()
        XCTAssertTrue(creation.start(request))
        server.faults = [.conflictAfter]
        (server.kind, server.row) = ("pending", nil)
        await creation.step(server)
        XCTAssertEqual(stored?.productConversationId, "pc")
        XCTAssertTrue(creation.state.isWaiting)
        ConversationCreationTests.clear()
        let refused = make(), other = Server()
        other.duringAsk = { XCTAssertFalse(refused.isSending, "the request is not out any more") }
        XCTAssertTrue(refused.start(request))
        other.faults = [.http(409)]
        await refused.step(other)
        XCTAssertEqual(other.asked, 1)
        XCTAssertTrue(refused.state.isFailed)
        XCTAssertNil(stored)
        ConversationCreationTests.clear()
        // Not asked successfully: not given up.
        let unknown = make(), silent = Server()
        XCTAssertTrue(unknown.start(request))
        silent.faults = [.http(409), .lostBefore]
        await unknown.step(silent)
        XCTAssertTrue(unknown.state.isWaiting)
        XCTAssertNotNil(stored)
    }

    func testItAsksLessOftenWhileNothingAnswers() async {
        let creation = make(), server = Server()
        XCTAssertTrue(creation.start(request))
        XCTAssertEqual(creation.pause, 1)
        server.faults = Array(repeating: .lostBefore, count: 16)
        var pauses: [Double] = []
        for _ in 0..<7 { await creation.step(server); pauses.append(creation.pause) }
        XCTAssertEqual(pauses, [2, 4, 8, 16, 30, 30, 30])
        server.faults = []
        for _ in 0..<4 { await creation.step(server) }
        XCTAssertEqual(creation.pause, 2)
    }

    /// A newer version's record is neither read nor written over.
    func testARecordOfANewerVersionIsKept() {
        XCTAssertTrue(DiskStore.saveVersioned(
            ["a": 1], name: ConversationCreation.storeName, version: ConversationCreation.schemaVersion + 1))
        let creation = make()
        XCTAssertNil(creation.record)
        XCTAssertFalse(creation.start(request))
    }

    private static func clear() { DiskStore.remove(name: ConversationCreation.storeName) }

    /// Otherwise the form could send it a second time under another id.
    func testOnlyWhatFailedCanBeEdited() async {
        let creation = make(), server = Server()
        XCTAssertTrue(creation.start(request))
        XCTAssertNil(creation.editAgain())
        await creation.step(server)
        XCTAssertNil(creation.editAgain())
        XCTAssertNotNil(stored)
    }

    func testDiscardingWhatIsBeingCreatedCancelsIt() async {
        let creation = make(), server = Server()
        XCTAssertTrue(creation.start(request))
        await creation.step(server)
        XCTAssertFalse(creation.canDiscard, "the server has not said so")
        server.actions = ["cancel", "delete"]
        await creation.step(server)
        await creation.discard(server)
        XCTAssertEqual(server.cancelled, ["r-1"])
        XCTAssertEqual(server.deleted, [])
        XCTAssertTrue(creation.state.isWaiting, "until the server says it is cancelled")
        server.kind = "cancelled"
        server.actions = ["delete", "start_over"]
        await creation.step(server)
        XCTAssertTrue(creation.state.isFailed)
    }

    /// A chat whose first message was not delivered is retried, not made again: its
    /// request stays the same, and it is followed until it is published.
    func testAFailedDeliveryIsRetriedOnTheSameChat() async {
        let creation = make(), server = Server()
        XCTAssertTrue(creation.start(request))
        await creation.step(server)
        server.kind = "failed"
        server.error = "The first message could not be delivered."
        server.actions = ["retry_delivery"]
        await creation.step(server)
        XCTAssertEqual(creation.state, .failed("The first message could not be delivered."))
        XCTAssertTrue(creation.canRetryDelivery)
        XCTAssertFalse(creation.canDiscard)

        await creation.retryDelivery(server)

        XCTAssertEqual(server.redelivered, ["r-1"])
        XCTAssertEqual(creation.state, .waiting(nil))
        XCTAssertEqual(stored?.request, request, "the same request, not another chat")
        server.kind = "published"
        server.row = "row-1"
        server.actions = []
        await creation.step(server)
        XCTAssertEqual(creation.state, .published(transcriptRowId: "row-1"))
        XCTAssertEqual(server.posts.count, 1)
    }

    func testARefusedRetryIsShownAndOnlyAnOfferedOneIsSent() async {
        let creation = make(), server = Server()
        XCTAssertTrue(creation.start(request))
        await creation.step(server)
        // Being created: there is no delivery to retry.
        server.actions = ["cancel", "delete"]
        await creation.step(server)
        XCTAssertFalse(creation.canRetryDelivery)
        await creation.retryDelivery(server)
        XCTAssertEqual(server.redelivered, [])

        server.kind = "failed"
        server.actions = ["retry_delivery"]
        await creation.step(server)
        server.redeliveryFails = true
        await creation.retryDelivery(server)
        XCTAssertEqual(server.redelivered, ["r-1"])
        XCTAssertEqual(creation.state, .waiting("not retryable now"), "the request is asked about again")
        // Still retryable on the server: the failure and its Retry are shown again.
        await creation.step(server)
        XCTAssertTrue(creation.canRetryDelivery)
        XCTAssertTrue(creation.canStopShowing)
    }

    /// A retry whose answer was lost may have been taken: the request is asked about, and
    /// the chat it published is opened.
    func testARetryWhoseAnswerIsLostIsFollowed() async {
        let creation = make(), server = Server()
        XCTAssertTrue(creation.start(request))
        await creation.step(server)
        server.kind = "failed"
        server.actions = ["retry_delivery"]
        await creation.step(server)
        server.redeliveryIsLost = true
        await creation.retryDelivery(server)
        XCTAssertTrue(creation.state.isWaiting)
        (server.kind, server.row, server.actions) = ("published", "row-1", [])
        await creation.step(server)
        XCTAssertEqual(creation.state, .published(transcriptRowId: "row-1"))
        XCTAssertEqual(server.posts.count, 1)
    }

    /// Discard is not held up by a status request under way, and that request's answer,
    /// older than the discard, is dropped.
    func testDiscardDoesNotWaitForAStatusRequestUnderWay() async throws {
        let creation = make(), server = Server()
        XCTAssertTrue(creation.start(request))
        await creation.step(server)
        server.actions = ["cancel", "delete"]
        await creation.step(server)
        XCTAssertTrue(creation.canDiscard)
        server.holdsAnswers = true
        let poll = Task { await creation.step(server) }
        // Held, and so released below, before the discard.
        while server.held.isEmpty { await Task.yield() }
        server.error = "an answer from before the discard"
        await creation.discard(server)
        XCTAssertEqual(server.cancelled, ["r-1"], "not held up by the status request")
        XCTAssertFalse(creation.isDiscarding)
        server.release()
        await poll.value
        XCTAssertEqual(creation.state, .waiting(nil), "the older answer is dropped")
    }

    /// REQ-IOS-009: once the chat is published, what New held for the server is gone,
    /// whether or not the form is open then.
    func testPublishingClearsNewsDraft() async {
        let creation = make(), server = Server()
        NewChatDraft.save(NewChatDraft(cwd: "/repo", text: "Do it", model: "m", effort: nil), server: "https://s")
        creation.formIsClosed = true
        XCTAssertTrue(creation.start(request))
        await creation.step(server)
        server.kind = "published"
        server.row = "row-1"
        await creation.step(server)
        XCTAssertEqual(creation.state, .published(transcriptRowId: "row-1"))
        XCTAssertNil(NewChatDraft.load(server: "https://s"))
    }

    /// From Create until the chat is published or discarded, New's draft is what was
    /// sent: a rejection keeps it, and a discard clears it.
    func testNewsDraftIsWhatWasSentUntilPublishedOrDiscarded() async {
        let sent = NewChatDraft(cwd: "/repo", text: "Do it", model: "m", effort: nil)
        let rejected = make(), server = Server()
        server.faults = [.http(422)]
        XCTAssertTrue(rejected.start(request))
        XCTAssertEqual(NewChatDraft.load(server: "https://s"), sent, "saved with the request")
        await rejected.step(server)
        XCTAssertTrue(rejected.state.isFailed)
        XCTAssertNil(rejected.record, "the request is gone")
        XCTAssertEqual(NewChatDraft.load(server: "https://s"), sent, "its contents are not")

        let discarded = make(), other = Server()
        XCTAssertTrue(discarded.start(CreationRequest(request_id: "r-2", cwd: "/repo", objective: "Do it", model: "m")))
        await discarded.step(other)
        (other.kind, other.actions) = ("failed", ["start_over", "delete"])
        await discarded.step(other)
        await discarded.discard(other)
        XCTAssertNil(NewChatDraft.load(server: "https://s"), "discarded with it")
    }

    /// Taking a failed creation back to edit keeps its contents as New's draft at once.
    func testEditingAFailedCreationAgainKeepsItAsTheDraft() async {
        let creation = make(), server = Server()
        XCTAssertTrue(creation.start(request))
        await creation.step(server)
        (server.kind, server.actions, server.error) = ("failed", ["start_over", "delete"], "no room")
        await creation.step(server)
        XCTAssertTrue(creation.state.isFailed)
        XCTAssertNotNil(creation.editAgain())
        XCTAssertEqual(NewChatDraft.load(server: "https://s"),
                       NewChatDraft(cwd: "/repo", text: "Do it", model: "m", effort: nil))
    }

    /// A failure the server will not change is final: it is shown, and not asked about again.
    /// Only what the server offers is offered: no new request for a chat that exists.
    func testAFinalFailureIsShownAndNotAskedAboutAgain() async {
        for actions in [[], ["delete"]] {
            let creation = make(), server = Server()
            XCTAssertTrue(creation.start(request))
            await creation.step(server)
            server.kind = "failed"
            server.error = actions.isEmpty ? "The first message could not be delivered." : nil
            server.actions = actions
            await creation.step(server)
            XCTAssertTrue(creation.state.isFailed, "\(actions)")
            XCTAssertFalse(creation.canEditAgain, "\(actions)")
            XCTAssertFalse(creation.canRetryDelivery, "\(actions)")
            XCTAssertEqual(creation.canDiscard, !actions.isEmpty, "\(actions)")
            XCTAssertTrue(creation.canStopShowing, "\(actions)")
            if actions.isEmpty {
                XCTAssertEqual(creation.state, .failed("The first message could not be delivered."))
            }
            creation.stopShowing()
        }
    }

    /// Every other answer is one state, also one this client has never heard of.
    func testAnyOtherAnswerIsStillBeingCreated() async {
        for (kind, actions) in [
            ("pending", ["cancel"]),
            ("historical_published", []), ("something_new", ["explode"]),
        ] {
            let creation = make(), server = Server()
            XCTAssertTrue(creation.start(request))
            await creation.step(server)
            (server.kind, server.actions) = (kind, actions)
            await creation.step(server)
            XCTAssertTrue(creation.state.isWaiting, kind)
            XCTAssertTrue(creation.canStopShowing, kind)
            creation.stopShowing()
        }
    }

    func testAnAcceptedCreationThatIsGoneIsNotSentAgain() async {
        let creation = make(), server = Server()
        XCTAssertTrue(creation.start(request))
        await creation.step(server)
        server.forget()
        await creation.step(server)
        XCTAssertTrue(creation.state.isFailed)
        XCTAssertEqual(server.posts.count, 1)
        XCTAssertEqual(creation.editAgain(), request)
    }

    // MARK: - Never two chats

    /// Whatever is lost, rejected or killed: one request makes at most one job, its
    /// bytes never change, it is never sent once accepted, and a form is released
    /// only when there is no job for it.
    func testNoOrderOfFaultsMakesTwoChats() async {
        for seed in 0..<400 {
            var state = UInt64(seed) &* 0x9E37_79B9_7F4A_7C15 | 1
            func roll(_ n: Int) -> Int {
                state ^= state << 13
                state ^= state >> 7
                state ^= state << 17
                return Int(state % UInt64(n))
            }
            DiskStore.remove(name: ConversationCreation.storeName)
            let server = Server()
            var creation = make()
            XCTAssertTrue(creation.start(request))
            for _ in 0..<12 {
                let status = [400, 401, 404, 409, 429, 500, 503][roll(7)]
                let faults: [Server.Fault] = [.none, .lostBefore, .lostAfter, .undecodable, .http(status)]
                // One for the question, and one for the request that may follow it.
                server.faults = [faults[roll(5)], faults[roll(5)]]
                let accepted = creation.record?.productConversationId != nil
                let posts = server.posts.count
                await creation.step(server)
                if accepted { XCTAssertEqual(server.posts.count, posts, "seed \(seed): sent after it was accepted") }
                if creation.record == nil {
                    XCTAssertTrue(creation.state.isFailed, "seed \(seed)")
                    XCTAssertTrue(server.jobs.isEmpty, "seed \(seed): released, and there is a chat")
                    break
                }
                if roll(4) == 0 { creation = make() }
            }
            XCTAssertLessThanOrEqual(server.jobs.count, 1, "seed \(seed)")
            XCTAssertEqual(Set(server.posts.map(\.body)).count, 1, "seed \(seed)")
        }
    }

    // MARK: - The wire

    private final class Recorder: URLProtocol, @unchecked Sendable {
        nonisolated(unsafe) static var requests: [(method: String, path: String)] = []
        nonisolated(unsafe) static var answer: (Int, String) = (200, "{}")

        override class func canInit(with request: URLRequest) -> Bool { true }
        override class func canonicalRequest(for request: URLRequest) -> URLRequest { request }
        override func startLoading() {
            Self.requests.append((request.httpMethod ?? "", request.url?.path ?? ""))
            let response = HTTPURLResponse(
                url: request.url!, statusCode: Self.answer.0, httpVersion: nil, headerFields: nil)!
            client?.urlProtocol(self, didReceive: response, cacheStoragePolicy: .notAllowed)
            client?.urlProtocol(self, didLoad: Data(Self.answer.1.utf8))
            client?.urlProtocolDidFinishLoading(self)
        }
        override func stopLoading() {}
    }

    /// The Direct endpoint is never asked, whatever the server answers.
    func testOnlyProductCreationIsAskedAlsoWhenItIsRefused() async throws {
        let configuration = URLSessionConfiguration.ephemeral
        configuration.protocolClasses = [Recorder.self]
        let api = try XCTUnwrap(PhoenixAPI(
            baseURL: URL(string: "https://phoenix.invalid")!, password: nil, allowSelfSigned: false,
            configuration: configuration))
        Recorder.requests = []
        for answer in [
            (202, #"{"request_id":"r-1","product_conversation_id":"pc"}"#), (404, ""), (405, ""),
            (400, #"{"error":"no"}"#), (409, "{}"), (500, ""), (200, "<html>"),
        ] {
            Recorder.answer = answer
            let creation = make()
            XCTAssertTrue(creation.start(request))
            await creation.step(api)
            Recorder.answer = (200, #"{"kind":"published","request_id":"r-1","product_conversation_id":"pc","transcript_row_id":"t","canonical_route":"/x"}"#)
            await creation.step(api)
            if answer.0 == 202 { XCTAssertEqual(creation.state, .published(transcriptRowId: "t")) }
            DiskStore.remove(name: ConversationCreation.storeName)
        }
        try await api.cancelProductCreation(requestId: "r-1")
        try await api.deleteProductCreation(requestId: "r-1")
        try await api.retryProductCreationDelivery(requestId: "r-1")
        XCTAssertEqual(Set(Recorder.requests.map { "\($0.method) \($0.path)" }), [
            "POST /api/product-conversations/new", "GET /api/product-conversations/creation/r-1",
            "POST /api/product-conversations/creation/r-1/cancel",
            "POST /api/product-conversations/creation/r-1/retry-delivery",
            "DELETE /api/product-conversations/creation/r-1",
        ])
    }

    /// The server's own names, and nothing for what was not chosen.
    func testEffortAndImagesAreSentOnlyWhenChosen() throws {
        func keys(_ request: CreationRequest) throws -> Set<String> {
            let body = try XCTUnwrap(request.body)
            return Set(try XCTUnwrap(JSONSerialization.jsonObject(with: body) as? [String: Any]).keys)
        }
        XCTAssertEqual(try keys(request), ["request_id", "cwd", "objective", "model"])
        var chosen = request
        chosen.effort = "high"
        chosen.images = [ImagePayload(data: "AAAA", media_type: "image/jpeg")]
        XCTAssertEqual(try keys(chosen), ["request_id", "cwd", "objective", "model", "effort", "images"])
        let body = try XCTUnwrap(chosen.body)
        let json = try XCTUnwrap(JSONSerialization.jsonObject(with: body) as? [String: Any])
        XCTAssertEqual(json["effort"] as? String, "high")
        XCTAssertEqual((json["images"] as? [[String: String]])?.first, ["data": "AAAA", "media_type": "image/jpeg"])
        XCTAssertEqual(chosen.body, chosen.body, "the same bytes every time")

        let plain = NewConversationView.request(cwd: " /repo ", message: " Do it\n", model: "m", effort: nil, images: [])
        XCTAssertEqual(try keys(plain), ["request_id", "cwd", "objective", "model"])
        XCTAssertEqual([plain.cwd, plain.objective], ["/repo", "Do it"])
        let imageOnly = NewConversationView.request(
            cwd: "/repo", message: "", model: "m", effort: "low", images: chosen.images ?? [])
        XCTAssertEqual(imageOnly.images, chosen.images)
        XCTAssertEqual(imageOnly.effort, "low")
        XCTAssertNotEqual(imageOnly.request_id, plain.request_id)
    }

    /// What the previous version saved goes on as it was.
    func testARecordSavedBeforeImagesAndEffortIsRead() throws {
        let old = #"{"server":"https://s","request":{"request_id":"r-1","cwd":"/repo","objective":"Do it","model":"m"},"sent":true}"#
        let record = try JSONDecoder().decode(CreationRecord.self, from: Data(old.utf8))
        XCTAssertEqual(record.request, request)
        XCTAssertEqual(record.request.body, request.body)
    }

    /// A version 1 record, which part A wrote, goes on; part A refuses a version 2 one.
    func testARecordOfVersionOneIsReadAndVersionTwoIsWritten() throws {
        let partA = try JSONDecoder().decode(JSONValue.self, from: Data(
            #"{"server":"https://s","request":{"request_id":"r-1","cwd":"/repo","objective":"Do it","model":"m"},"sent":true}"#.utf8))
        XCTAssertTrue(DiskStore.saveVersioned(partA, name: ConversationCreation.storeName, version: 1))
        let creation = make()
        XCTAssertEqual(creation.record?.request, request)
        XCTAssertEqual(creation.record?.sent, true)
        DiskStore.remove(name: ConversationCreation.storeName)
        XCTAssertTrue(make().start(request))
        let written = try Data(contentsOf: DiskStore.baseDirectory
            .appendingPathComponent("PhoenixMobile/\(ConversationCreation.storeName).json"))
        let json = try XCTUnwrap(JSONSerialization.jsonObject(with: written) as? [String: Any])
        XCTAssertEqual(json["schema_version"] as? Int, 2)
        XCTAssertNil(DiskStore.loadVersioned(CreationRecord.self, name: ConversationCreation.storeName, version: 1),
                     "a version that knows only 1 does not read it")
    }

    func testEffortLevelsComeFromTheModelList() throws {
        let models = try JSONDecoder().decode(ModelsResponse.self, from: Data(#"""
            {"models":[
              {"id":"a","effort_capabilities":{"support":"supported","levels":["low","medium","high"],"native_default":{"known":"medium"}}},
              {"id":"b","effort_capabilities":{"support":"unknown","levels":["low"]}},
              {"id":"c","effort_capabilities":{"support":"unsupported"}},
              {"id":"d"}, "e"],
             "default":"a"}
            """#.utf8))
        XCTAssertEqual(models.effortLevels(of: "a"), ["low", "medium", "high"])
        for id in ["b", "c", "d", "e", "missing"] { XCTAssertEqual(models.effortLevels(of: id), [], id) }
        // Another model keeps a level it takes, and drops one it does not.
        XCTAssertEqual(NewConversationView.keptEffort("high", levels: ["low", "high"]), "high")
        XCTAssertNil(NewConversationView.keptEffort("xhigh", levels: ["low", "high"]))
        XCTAssertNil(NewConversationView.keptEffort("high", levels: []))
        XCTAssertNil(NewConversationView.keptEffort(nil, levels: ["low"]))
    }

    func testTheRequestSaysNothingTheServerDoesNotKnow() throws {
        let body = try XCTUnwrap(request.body)
        let json = try XCTUnwrap(JSONSerialization.jsonObject(with: body) as? [String: String])
        XCTAssertEqual(json, ["request_id": "r-1", "cwd": "/repo", "objective": "Do it", "model": "m"])
    }

    func testTheForecastSaysWhatWillHappen() {
        XCTAssertEqual(
            NewConversationView.CwdStatus.valid(isGit: true).forecast,
            "Plan first, own worktree. Starts from the default branch on origin (or local main), without changes that are not pushed there.")
        XCTAssertEqual(
            NewConversationView.CwdStatus.valid(isGit: false).forecast,
            "Direct in this folder. The agent can change files here at once.")
        for status in [NewConversationView.CwdStatus.unknown, .checking, .invalid("no")] {
            XCTAssertNil(status.forecast)
        }
    }
}
