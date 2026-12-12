import Foundation
import XCTest

@testable import PhoenixMobile

private final class ContinuationProtocol: URLProtocol {
    static var captured: [URLRequest] = []
    /// The action requests captured, without the reads of the product conversation.
    static var actions: [URLRequest] {
        captured.filter { $0.url?.path.hasPrefix("/api/product-conversations/") != true }
    }
    /// Answers to the action requests, in order; the last is repeated.
    static var answers: [(status: Int, body: String)] = []
    /// The answer to every read of the product conversation, which a session makes on its
    /// own and so is kept apart from the actions' answers.
    static var snapshot: (status: Int, body: String) = (404, "{}")

    override class func canInit(with request: URLRequest) -> Bool {
        request.url?.host == "continuation-protocol.invalid"
    }

    override class func canonicalRequest(for request: URLRequest) -> URLRequest { request }

    override func startLoading() {
        Self.captured.append(request)
        let answer = request.url?.path.hasPrefix("/api/product-conversations/") == true
            ? Self.snapshot
            : Self.answers.count > 1 ? Self.answers.removeFirst() : Self.answers[0]
        let response = HTTPURLResponse(
            url: request.url!, statusCode: answer.status,
            httpVersion: nil, headerFields: ["Content-Type": "application/json"])!
        client?.urlProtocol(self, didReceive: response, cacheStoragePolicy: .notAllowed)
        client?.urlProtocol(self, didLoad: Data(answer.body.utf8))
        client?.urlProtocolDidFinishLoading(self)
    }

    override func stopLoading() {}
}

/// Continuing a context-exhausted conversation (71006).
@MainActor
final class ContinuationTests: XCTestCase {
    override func setUp() {
        ContinuationProtocol.captured = []
        ContinuationProtocol.answers = [(404, #"{"error":"not stubbed"}"#)]
        ContinuationProtocol.snapshot = (404, #"{"error":"not stubbed"}"#)
        DiskStore.baseDirectory = FileManager.default.temporaryDirectory
            .appendingPathComponent("phoenix-continuation-\(UUID().uuidString)")
    }

    private func session(continuedIn: String? = nil) throws -> ConversationSession {
        let configuration = URLSessionConfiguration.ephemeral
        configuration.protocolClasses = [ContinuationProtocol.self]
        let api = try XCTUnwrap(PhoenixAPI(
            baseURL: URL(string: "https://continuation-protocol.invalid")!,
            password: nil, allowSelfSigned: false, configuration: configuration))
        let session = ConversationSession(conversationId: "c", api: api, connectivity: ConnectivityMonitor())
        let conversation = try JSONDecoder().decode(
            Conversation.self,
            from: Data((continuedIn.map { #"{"id":"c","slug":"c","continued_in_conv_id":"\#($0)","state":{"type":"context_exhausted","summary":"the handoff"}}"# }
                ?? #"{"id":"c","slug":"c","state":{"type":"context_exhausted","summary":"the handoff"}}"#).utf8))
        let summary = try JSONDecoder().decode(
            Message.self,
            from: Data(#"{"message_id":"summary-1","sequence_id":1,"message_type":"continuation","content":{"text":"the handoff"}}"#.utf8))
        session.showLiveWithoutServer()
        session.receive(.initSnapshot(.init(
            conversation: conversation, messages: [summary], agentWorking: false,
            presentationMode: "needs_action", lastSequenceId: 1,
            pendingAnchorSequenceId: 0, pendingEvents: [], pendingTruncated: false)))
        return session
    }

    private func body(_ request: URLRequest) throws -> [String: Any] {
        var data = request.httpBody ?? Data()
        if data.isEmpty, let stream = request.httpBodyStream {
            stream.open()
            defer { stream.close() }
            var buffer = [UInt8](repeating: 0, count: 4096)
            while stream.hasBytesAvailable {
                let count = stream.read(&buffer, maxLength: buffer.count)
                if count <= 0 { break }
                data.append(buffer, count: count)
            }
        }
        return try XCTUnwrap(JSONSerialization.jsonObject(with: data) as? [String: Any])
    }

    private func tap(_ session: ConversationSession) async throws {
        let task = try XCTUnwrap(session.perform(
            .continueConversation(handoff: "the handoff", summaryMessageID: session.continuationSummaryMessageID),
            current: try XCTUnwrap(session.current)))
        await task.value
    }

    func testATapAfterALostAnswerIsTheSameRequestAndTheContinuationOpens() async throws {
        ContinuationProtocol.answers = [
            (500, #"{"error":"gateway"}"#),
            (200, #"{"conversation_id":"next","status":"accepted"}"#),
        ]
        let session = try session()
        try await tap(session)
        XCTAssertNotNil(session.lastErrorToast)
        XCTAssertNil(session.continuedInto)
        session.clearErrorToast()
        try await tap(session)
        XCTAssertEqual(session.takeContinuation(), "next")
        XCTAssertNil(session.continuedInto, "taken once")

        let sent = try ContinuationProtocol.actions.map(body)
        XCTAssertEqual(sent.count, 2)
        XCTAssertEqual(sent[0]["message_id"] as? String, sent[1]["message_id"] as? String)
        XCTAssertEqual(sent[0]["handoff"] as? String, "the handoff")
        XCTAssertEqual((sent[0]["source"] as? [String: Any])?["message_id"] as? String, "summary-1")
        XCTAssertEqual(ContinuationProtocol.actions[0].url?.path, "/api/conversations/c/continue")

        try await tap(session)
        let third = try body(ContinuationProtocol.actions[2])
        XCTAssertNotEqual(third["message_id"] as? String, sent[0]["message_id"] as? String, "a new continuation is a new request")
    }

    func testAnEarlierRequestsContinuationOpens() async throws {
        ContinuationProtocol.answers = [(200, #"{"conversation_id":"earlier","status":"already_exists"}"#)]
        let session = try session()
        try await tap(session)
        XCTAssertEqual(session.takeContinuation(), "earlier")
    }

    func testAnOpeningNotSentSaysSoAndKeepsTheRequest() async throws {
        ContinuationProtocol.answers = [
            (200, #"{"conversation_id":"next","status":"dispatch_failed","error":"opening not sent"}"#),
            (200, #"{"conversation_id":"next","status":"accepted"}"#),
        ]
        let session = try session()
        try await tap(session)
        XCTAssertEqual(session.lastErrorToast, "opening not sent")
        XCTAssertNil(session.continuedInto)
        XCTAssertNil(session.actionInFlight)
        session.clearErrorToast()
        try await tap(session)
        XCTAssertEqual(session.takeContinuation(), "next")
        let sent = try ContinuationProtocol.actions.map(body)
        XCTAssertEqual(sent[0]["message_id"] as? String, sent[1]["message_id"] as? String)
    }

    /// The continuation exists but its opening was not sent: its link does not hide that,
    /// and its saved handoff can be sent again.
    func testAnOpeningNotSentCanBeSentAgain() async throws {
        ContinuationProtocol.answers = [
            (200, #"{"conversation_id":"next","status":"dispatch_failed","error":"opening not sent"}"#),
            (200, #"{"conversation_id":"next","status":"accepted"}"#),
        ]
        let session = try session()
        try await tap(session)
        // The server publishes the link before it sends the opening.
        session.receive(.conversationUpdate(seq: 2, conversation: .object(["continued_in_conv_id": .string("next")])))
        XCTAssertTrue(session.continuationOpeningPending)
        XCTAssertEqual(
            StateDetail.resolve(
                state: session.typedState, presentationMode: "done", agentWorking: false, payload: nil,
                continuedIn: session.conversation?.continued_in_conv_id,
                openingPending: session.continuationOpeningPending),
            .card(.continuationOpeningPending("next")))
        session.clearErrorToast()
        let retry = try XCTUnwrap(session.perform(.retryContinuationOpening(predecessor: "c"), current: try XCTUnwrap(session.current)))
        await retry.value
        XCTAssertEqual(ContinuationProtocol.actions.last?.url?.path, "/api/conversations/c/retry-continuation-opening")
        XCTAssertFalse(session.continuationOpeningPending)
        XCTAssertEqual(session.takeContinuation(), "next")
    }

    /// After a relaunch, with no answer in this session, the product conversation says the
    /// opening was not sent: the card offers to send it again.
    func testAnOpeningTheServerReadsAsNotSentOffersRetry() async throws {
        let opening = #"{"status":"pending","edge":{"product_conversation_id":"pc","predecessor_transcript_row_id":"c","successor_transcript_row_id":"next","continuation_message_id":"open-1"},"client_turn_key":"k","opening_authority":"generated_predecessor_context"}"#
        ContinuationProtocol.snapshot = (200, #"{"product_conversation_id":"pc","close":null,"canonical_route":"/product-conversations/pc","requested_transcript_row_id":"c","canonical_root":{"transcript_row_id":"c","slug":"c","title":"C"},"ordinary_lifecycle":"open","latest_transcript_row_id":"next","writable_transcript_row_id":"next","updated_at":"2025-01-02T03:04:05Z","presentation":{"kind":"state","display_name":"C","presentation_mode":"idle"},"work_identity":null,"source":null,"chain_qa_compatibility":null,"segments":[],"before":null,"has_older":false,"latest_opening":"# + opening + "}")
        let session = try session(continuedIn: "next")
        for _ in 0..<200 where !session.continuationOpeningPending {
            try await Task.sleep(for: .milliseconds(10))
        }
        XCTAssertTrue(session.continuationOpeningPending)
        XCTAssertTrue(ContinuationProtocol.captured.contains { $0.url?.path == "/api/product-conversations/c" })
        XCTAssertEqual(
            StateDetail.resolve(
                state: session.typedState, presentationMode: "done", agentWorking: false, payload: nil,
                continuedIn: session.conversation?.continued_in_conv_id,
                openingPending: session.continuationOpeningPending),
            .card(.continuationOpeningPending("next")))
    }

    /// A retry whose answer was lost had sent the opening: the next retry is refused, and the
    /// server's read of the opening clears the card.
    func testARetryRefusedAfterALostAnswerReadsTheOpeningAgain() async throws {
        let accepted = #"{"status":"accepted","edge":{"product_conversation_id":"pc","predecessor_transcript_row_id":"c","successor_transcript_row_id":"next","continuation_message_id":"open-1"},"accepted_message_id":"m","opening_authority":"generated_predecessor_context","presentation":"boundary"}"#
        let snapshot = #"{"product_conversation_id":"pc","close":null,"canonical_route":"/product-conversations/pc","requested_transcript_row_id":"c","canonical_root":{"transcript_row_id":"c","slug":"c","title":"C"},"ordinary_lifecycle":"open","latest_transcript_row_id":"next","writable_transcript_row_id":"next","updated_at":"2025-01-02T03:04:05Z","presentation":{"kind":"state","display_name":"C","presentation_mode":"idle"},"work_identity":null,"source":null,"chain_qa_compatibility":null,"segments":[],"before":null,"has_older":false,"latest_opening":"# + accepted + "}"
        ContinuationProtocol.answers = [
            (200, #"{"conversation_id":"next","status":"dispatch_failed","error":"opening not sent"}"#),
            (409, #"{"error":"continuation_opening_not_pending"}"#),
        ]
        ContinuationProtocol.snapshot = (200, snapshot)
        let session = try session()
        try await tap(session)
        XCTAssertTrue(session.continuationOpeningPending)
        session.clearErrorToast()
        let retry = try XCTUnwrap(session.perform(.retryContinuationOpening(predecessor: "c"), current: try XCTUnwrap(session.current)))
        await retry.value
        for _ in 0..<200 where session.continuationOpeningPending {
            try await Task.sleep(for: .milliseconds(10))
        }
        XCTAssertFalse(session.continuationOpeningPending, "the server read the opening as sent")
    }

    /// Read while another client was still sending the opening: a later read sees it sent.
    func testAPendingOpeningIsReadAgainUntilItIsSent() async throws {
        ConversationSession.openingRereadDelays = [.milliseconds(50), .milliseconds(50)]
        defer { ConversationSession.openingRereadDelays = [.seconds(2), .seconds(5), .seconds(15), .seconds(30), .seconds(60)] }
        func snapshot(_ status: String) -> String {
            let opening = status == "pending"
                ? #"{"status":"pending","edge":{"product_conversation_id":"pc","predecessor_transcript_row_id":"c","successor_transcript_row_id":"next","continuation_message_id":"open-1"},"client_turn_key":"k","opening_authority":"generated_predecessor_context"}"#
                : #"{"status":"accepted","edge":{"product_conversation_id":"pc","predecessor_transcript_row_id":"c","successor_transcript_row_id":"next","continuation_message_id":"open-1"},"accepted_message_id":"m","opening_authority":"generated_predecessor_context","presentation":"boundary"}"#
            return #"{"product_conversation_id":"pc","close":null,"canonical_route":"/product-conversations/pc","requested_transcript_row_id":"c","canonical_root":{"transcript_row_id":"c","slug":"c","title":"C"},"ordinary_lifecycle":"open","latest_transcript_row_id":"next","writable_transcript_row_id":"next","updated_at":"2025-01-02T03:04:05Z","presentation":{"kind":"state","display_name":"C","presentation_mode":"idle"},"work_identity":null,"source":null,"chain_qa_compatibility":null,"segments":[],"before":null,"has_older":false,"latest_opening":"# + opening + "}"
        }
        ContinuationProtocol.snapshot = (200, snapshot("pending"))
        let session = try session(continuedIn: "next")
        session.start()
        for _ in 0..<200 where !session.continuationOpeningPending {
            try await Task.sleep(for: .milliseconds(10))
        }
        XCTAssertTrue(session.continuationOpeningPending, "read while it was on its way")
        ContinuationProtocol.snapshot = (200, snapshot("accepted"))
        for _ in 0..<200 where session.continuationOpeningPending {
            try await Task.sleep(for: .milliseconds(10))
        }
        XCTAssertFalse(session.continuationOpeningPending, "read again once sent")
    }

    /// Re-reads end when the view closes, and do not outlast the last wait.
    func testPendingReadsStopWhenTheViewCloses() async throws {
        ConversationSession.openingRereadDelays = [.milliseconds(50), .milliseconds(50), .milliseconds(50)]
        defer { ConversationSession.openingRereadDelays = [.seconds(2), .seconds(5), .seconds(15), .seconds(30), .seconds(60)] }
        let pending = #"{"status":"pending","edge":{"product_conversation_id":"pc","predecessor_transcript_row_id":"c","successor_transcript_row_id":"next","continuation_message_id":"open-1"},"client_turn_key":"k","opening_authority":"generated_predecessor_context"}"#
        ContinuationProtocol.snapshot = (200, #"{"product_conversation_id":"pc","close":null,"canonical_route":"/product-conversations/pc","requested_transcript_row_id":"c","canonical_root":{"transcript_row_id":"c","slug":"c","title":"C"},"ordinary_lifecycle":"open","latest_transcript_row_id":"next","writable_transcript_row_id":"next","updated_at":"2025-01-02T03:04:05Z","presentation":{"kind":"state","display_name":"C","presentation_mode":"idle"},"work_identity":null,"source":null,"chain_qa_compatibility":null,"segments":[],"before":null,"has_older":false,"latest_opening":"# + pending + "}")
        func reads() -> Int { ContinuationProtocol.captured.filter { $0.url?.path == "/api/product-conversations/c" }.count }

        let open = try session(continuedIn: "next")
        open.start()
        try await Task.sleep(for: .milliseconds(600))
        XCTAssertEqual(reads(), 4, "the first read and one after each wait, then none")

        ContinuationProtocol.captured = []
        let closing = try session(continuedIn: "next")
        closing.start()
        for _ in 0..<100 where reads() == 0 { try await Task.sleep(for: .milliseconds(5)) }
        closing.closeView()
        try await Task.sleep(for: .milliseconds(300))
        XCTAssertEqual(reads(), 1, "no read after the view closed")
    }

    /// Reopened from the list, the continuation itself opens: its stream says its opening was
    /// not sent, it offers to send it again for the conversation it continues, and the
    /// opening message's acceptance settles it.
    func testAContinuationWhoseOpeningWasNotSentOffersRetryFromItself() async throws {
        let edge = #"{"product_conversation_id":"pc","predecessor_transcript_row_id":"c","successor_transcript_row_id":"next","continuation_message_id":"open-1"}"#
        let pending = try JSONDecoder().decode(ContinuationOpening.self, from: Data(
            #"{"status":"pending","edge":\#(edge),"client_turn_key":"k","opening_authority":"generated_predecessor_context"}"#.utf8))
        let accepted = try JSONDecoder().decode(ContinuationOpening.self, from: Data(
            #"{"status":"accepted","edge":\#(edge),"accepted_message_id":"open-1","opening_authority":"generated_predecessor_context","presentation":"boundary"}"#.utf8))
        let configuration = URLSessionConfiguration.ephemeral
        configuration.protocolClasses = [ContinuationProtocol.self]
        let api = try XCTUnwrap(PhoenixAPI(
            baseURL: URL(string: "https://continuation-protocol.invalid")!,
            password: nil, allowSelfSigned: false, configuration: configuration))
        let session = ConversationSession(conversationId: "next", api: api, connectivity: ConnectivityMonitor())
        let conversation = try JSONDecoder().decode(
            Conversation.self, from: Data(#"{"id":"next","slug":"next","state":{"type":"idle"}}"#.utf8))
        session.showLiveWithoutServer()
        session.receive(.initSnapshot(.init(
            conversation: conversation, messages: [], agentWorking: false,
            presentationMode: "idle", lastSequenceId: 1,
            pendingAnchorSequenceId: 0, pendingEvents: [], pendingTruncated: false, opening: pending)))
        XCTAssertEqual(session.openingRetryPredecessor, "c")
        XCTAssertEqual(
            StateDetail.resolve(
                state: session.typedState, presentationMode: "idle", agentWorking: false, payload: nil,
                ownOpeningPending: true),
            .card(.continuationOpeningPending("")))

        ContinuationProtocol.answers = [(200, #"{"conversation_id":"next","status":"accepted"}"#)]
        let retry = try XCTUnwrap(session.perform(
            .retryContinuationOpening(predecessor: "c"), current: try XCTUnwrap(session.current)))
        await retry.value
        XCTAssertEqual(ContinuationProtocol.actions.last?.url?.path, "/api/conversations/c/retry-continuation-opening")
        XCTAssertNil(session.openingRetryPredecessor)
        XCTAssertNil(session.continuedInto, "nothing to open: this is the continuation")

        // Accepted elsewhere instead: the opening message says so.
        session.receive(.initSnapshot(.init(
            conversation: conversation, messages: [], agentWorking: false,
            presentationMode: "idle", lastSequenceId: 1,
            pendingAnchorSequenceId: 0, pendingEvents: [], pendingTruncated: false, opening: pending)))
        XCTAssertEqual(session.openingRetryPredecessor, "c")
        let message = try JSONDecoder().decode(Message.self, from: Data(
            #"{"message_id":"open-1","sequence_id":2,"message_type":"user","content":{"text":"handoff"}}"#.utf8))
        session.receive(.message(seq: 2, message: message, opening: accepted))
        XCTAssertNil(session.openingRetryPredecessor)
    }

    func testTheStreamDecodesTheOpening() throws {
        let frame = SSEFrame(event: "message", data: #"{"sequence_id":2,"message":{"message_id":"open-1","sequence_id":2,"message_type":"user","content":{"text":"h"}},"opening":{"status":"accepted","edge":{"product_conversation_id":"pc","predecessor_transcript_row_id":"c","successor_transcript_row_id":"next","continuation_message_id":"open-1"},"accepted_message_id":"open-1","opening_authority":"user_authorized_instruction","presentation":"boundary"}}"#)
        guard case .message(_, _, let opening) = try XCTUnwrap(PhoenixEvent.decode(frame: frame)) else {
            return XCTFail("a message")
        }
        guard case .accepted(let edge) = try XCTUnwrap(opening) else { return XCTFail("accepted") }
        XCTAssertEqual(edge.predecessor_transcript_row_id, "c")
    }

    func testAnAcceptedOpeningIsALink() throws {
        let opening = try JSONDecoder().decode(ContinuationOpening.self, from: Data(
            #"{"status":"accepted","edge":{"product_conversation_id":"pc","predecessor_transcript_row_id":"c","successor_transcript_row_id":"next","continuation_message_id":"open-1"},"accepted_message_id":"m","opening_authority":"generated_predecessor_context","presentation":"boundary"}"#.utf8))
        XCTAssertFalse(opening.isPending(after: "c"))
        XCTAssertEqual(try JSONDecoder().decode(ContinuationOpening.self, from: Data(#"{"status":"later"}"#.utf8)), .unknown("later"))
    }

    func testRetrySummaryAsksForItAgain() async throws {
        ContinuationProtocol.answers = [(200, #"{"success":true}"#)]
        let session = try session()
        let task = try XCTUnwrap(session.perform(.retryContinuationSummary, current: try XCTUnwrap(session.current)))
        await task.value
        XCTAssertEqual(ContinuationProtocol.actions.first?.url?.path, "/api/conversations/c/trigger-continuation")
    }

    /// Continued from another client while open here: the card offers the continuation.
    func testAContinuationMadeElsewhereReachesTheOpenSession() throws {
        let session = try session()
        session.receive(.conversationUpdate(seq: 2, conversation: .object(["continued_in_conv_id": .string("elsewhere")])))
        XCTAssertEqual(session.conversation?.continued_in_conv_id, "elsewhere")
        XCTAssertEqual(
            StateDetail.resolve(
                state: session.typedState, presentationMode: "needs_action", agentWorking: false, payload: nil,
                continuedIn: session.conversation?.continued_in_conv_id),
            .openConversation("elsewhere"))
    }

    func testAContextExhaustedConversationShowsItsHandoff() throws {
        let session = try session()
        XCTAssertNotNil(session.current)
        let detail = StateDetail.resolve(
            state: session.typedState, presentationMode: "needs_action", agentWorking: false, payload: nil)
        XCTAssertEqual(detail, .card(.continuation(summary: "the handoff")))
    }
}
