import Foundation
import XCTest

@testable import PhoenixMobile

/// Serves older-message slices, holding each response until the test lets it go.
private final class OlderProtocol: URLProtocol {
    static var requested: [URL] = []
    static var body = Data()
    static let gate = DispatchSemaphore(value: 0)

    override class func canInit(with request: URLRequest) -> Bool {
        request.url?.host == "older-protocol.invalid"
    }

    override class func canonicalRequest(for request: URLRequest) -> URLRequest { request }

    override func startLoading() {
        Self.requested.append(request.url!)
        Self.gate.wait()
        let response = HTTPURLResponse(
            url: request.url!, statusCode: 200, httpVersion: nil, headerFields: ["Content-Type": "application/json"])!
        client?.urlProtocol(self, didReceive: response, cacheStoragePolicy: .notAllowed)
        client?.urlProtocol(self, didLoad: Self.body)
        client?.urlProtocolDidFinishLoading(self)
    }

    override func stopLoading() {}
}

/// Loading a transcript's older messages: what a reconnect or a changed generation does to
/// a load still out, and what is known once the start is reached.
@MainActor
final class OlderMessagesLoadTests: XCTestCase {
    override func setUp() async throws {
        OlderProtocol.requested = []
        DiskStore.baseDirectory = FileManager.default.temporaryDirectory
            .appendingPathComponent("phoenix-older-\(UUID().uuidString)")
    }

    private func message(_ sequence: Int) -> Message {
        try! JSONDecoder().decode(Message.self, from: Data(
            #"{"message_id":"m\#(sequence)","sequence_id":\#(sequence),"message_type":"agent","content":[]}"#.utf8))
    }

    private func slice(_ range: ClosedRange<Int>, generation: Int64 = 1, older: Bool) -> Data {
        let messages = range.map { #"{"message_id":"m\#($0)","sequence_id":\#($0),"message_type":"agent","content":[]}"# }
        return Data(#"{"messages":[\#(messages.joined(separator: ","))],"tombstones":[],"transcript_generation":\#(generation),"server_message_tail":null,"has_older_messages":\#(older)}"#.utf8)
    }

    private func makeSession() throws -> ConversationSession {
        let configuration = URLSessionConfiguration.ephemeral
        configuration.protocolClasses = [OlderProtocol.self]
        let api = try XCTUnwrap(PhoenixAPI(
            baseURL: URL(string: "https://older-protocol.invalid")!, password: nil,
            allowSelfSigned: false, configuration: configuration))
        return ConversationSession(conversationId: "c", api: api, connectivity: ConnectivityMonitor())
    }

    private func initTail(_ session: ConversationSession, _ range: ClosedRange<Int>, generation: Int64 = 1) throws {
        let conversation = try JSONDecoder().decode(Conversation.self, from: Data(#"{"id":"c"}"#.utf8))
        var snapshot = PhoenixEvent.InitSnapshot(
            conversation: conversation, messages: range.map(message), agentWorking: false, presentationMode: "idle",
            lastSequenceId: Int64(range.upperBound), pendingAnchorSequenceId: Int64(range.upperBound),
            pendingEvents: [], pendingTruncated: false)
        snapshot.transcriptGeneration = generation
        snapshot.transcriptCoverage = .tail
        session.receive(.initSnapshot(snapshot))
    }

    private func waitForRequest(_ count: Int) async {
        for _ in 0..<200 where OlderProtocol.requested.count < count {
            try? await Task.sleep(for: .milliseconds(10))
        }
    }

    /// A citation counts a window only when its load starts; a second look while it is
    /// on its way starts nothing.
    func testALoadStartsOnceAndIsUnderWayAtOnce() async throws {
        let session = try makeSession()
        try initTail(session, 50...99)
        OlderProtocol.body = slice(0...49, older: false)
        XCTAssertTrue(session.startLoadingOlder())
        XCTAssertEqual(session.olderMessages.status, .loading)
        XCTAssertFalse(session.startLoadingOlder(), "already under way")
        await waitForRequest(1)
        OlderProtocol.gate.signal()
        for _ in 0..<200 where session.olderMessages.status == .loading {
            try await Task.sleep(for: .milliseconds(10))
        }
        XCTAssertEqual(session.messages.map(\.sequence_id).min(), 0)
        XCTAssertEqual(OlderProtocol.requested.count, 1, "one request")
    }

    func testALoadWhoseWindowWasReplacedIsDropped() async throws {
        let session = try makeSession()
        try initTail(session, 50...99)
        OlderProtocol.body = slice(0...49, older: false)
        let load = Task { await session.loadOlder() }
        await waitForRequest(1)
        // A reconnect brings a newer tail that does not reach what was loaded.
        try initTail(session, 100...150)
        OlderProtocol.gate.signal()
        await load.value
        XCTAssertEqual(session.messages.map(\.sequence_id).min(), 100, "nothing spliced across the gap")
        XCTAssertTrue(session.olderMessages.available, "the new window still has older messages")
        XCTAssertEqual(session.olderMessages.status, .ready)
    }

    func testAGenerationChangeLeavesRetry() async throws {
        let session = try makeSession()
        try initTail(session, 50...99, generation: 1)
        OlderProtocol.body = slice(0...49, generation: 2, older: false)
        let load = Task { await session.loadOlder() }
        await waitForRequest(1)
        OlderProtocol.gate.signal()
        await load.value
        XCTAssertEqual(session.messages.map(\.sequence_id).min(), 50)
        XCTAssertTrue(session.olderMessages.available)
        XCTAssertEqual(session.olderMessages.status, .failed, "the reader can retry")
    }

    func testATranscriptReadToItsStartStaysSoAcrossAReconnect() async throws {
        let session = try makeSession()
        try initTail(session, 50...99)
        OlderProtocol.body = slice(0...49, older: false)
        let load = Task { await session.loadOlder() }
        await waitForRequest(1)
        OlderProtocol.gate.signal()
        await load.value
        XCTAssertEqual(session.messages.count, 100)
        XCTAssertFalse(session.olderMessages.available)
        // A reconnect's tail overlaps what is here: the start is still the start.
        try initTail(session, 60...100)
        XCTAssertEqual(session.messages.map(\.sequence_id).min(), 0)
        XCTAssertFalse(session.olderMessages.available, "nothing older to load again")
    }
}
