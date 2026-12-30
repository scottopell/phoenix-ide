import XCTest
import UIKit
import SwiftUI
@testable import PhoenixMobile

final class DictationTests: XCTestCase {
    func testRateAndLittleEndianAcrossPartialBuffers() {
        for rate in [16_000, 44_100, 48_000] {
            var pcm = DictationPCM()
            let data = Array(repeating: Float(0.5), count: rate)
            for i in stride(from: 0, to: rate, by: 127) {
                data[i..<min(i + 127, rate)].withUnsafeBufferPointer { pcm.append($0, rate: Double(rate)) }
            }
            XCTAssertEqual(pcm.bytes.count, 32_000)
            XCTAssertEqual(pcm.bytes.prefix(2), Data([0, 64]))
        }
    }

    func testSingleRequestLimit() {
        var pcm = DictationPCM()
        let block = Array(repeating: Float(-1), count: 16_000)
        for _ in 0...60 { block.withUnsafeBufferPointer { pcm.append($0, rate: 16_000) } }
        XCTAssertEqual(pcm.bytes.count, 1_920_000)
    }

    func testLongCaptureAndRecoveryPastRequestLimit() async throws {
        let root = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        defer { try? FileManager.default.removeItem(at: root) }
        let owner = DictationJournal.Owner(server: URL(string: "https://synthetic.invalid")!, row: "first")
        var take: DictationJournal? = try DictationJournal(createAt: root, owner: owner, model: .turbo)
        let info = try XCTUnwrap(take?.info)
        try take?.beginSpan()
        XCTAssertThrowsError(try DictationJournal(recover: info, at: root))
        let other = DictationJournal.Owner(server: owner.server, row: "second")
        XCTAssertEqual(DictationJournal.discover(at: root, owner: other), [])
        let sample = Array(repeating: Float(0.5), count: 16000)
        var converter = DictationPCM()
        for i in 0..<65 {
            let journal = try XCTUnwrap(take)
            sample.withUnsafeBufferPointer { converter.append($0, rate: 16000, emit: journal.enqueue) }
            if i % 3 == 2 { await journal.drained() }
        }
        take?.endSpan()
        await take?.drained()
        XCTAssertEqual(take?.bytes, 65 * 32000)
        XCTAssertTrue(converter.bytes.isEmpty)
        let first = try await XCTUnwrap(take).part(at: 0)
        XCTAssertTrue(first.forced)
        let result = DictationJournal.Result(start: 0, end: first.end, text: "first", review: true)
        try take?.save(result)
        XCTAssertThrowsError(try take?.save(result))
        take = nil
        let recovered = try DictationJournal(recover: info, at: root)
        XCTAssertFalse(recovered.failed)
        XCTAssertEqual(try recovered.result(at: 0), result)
        var offset = first.end
        while offset < recovered.bytes {
            let next = try await recovered.part(at: offset)
            XCTAssertLessThanOrEqual(next.pcm.count, 25 * 32000)
            let retry = try await recovered.part(at: offset)
            XCTAssertEqual(retry.pcm, next.pcm)
            offset = next.end
        }
        XCTAssertEqual(offset, 65 * 32000)
        let wave = try await recovered.wave(part: 0)
        XCTAssertEqual(wave.prefix(4), Data("RIFF".utf8))
        XCTAssertEqual(wave.count, 44 + 65 * 32000)
        XCTAssertEqual(wave[44], 0)
        XCTAssertEqual(wave[45], 64)
        try recovered.discard()
        XCTAssertEqual(DictationJournal.discover(at: root, owner: owner), [])
    }

    func testJournalChoosesAPauseNotTheNominalBoundary() async throws {
        let root = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        defer { try? FileManager.default.removeItem(at: root) }
        let owner = DictationJournal.Owner(server: URL(string: "https://synthetic.invalid")!, row: "thread")
        let take = try DictationJournal(createAt: root, owner: owner, model: .large)
        for n in 0..<25 {
            take.enqueue(Data(repeating: n == 21 ? 0 : 30, count: 32000))
            if n % 3 == 2 { await take.drained() }
        }
        await take.drained()
        let cut = try await take.part(at: 0)
        XCTAssertFalse(cut.forced)
        XCTAssertTrue((21 * 32000..<22 * 32000).contains(cut.end))
        take.enqueue(Data(count: 32002))
        XCTAssertTrue(take.failed)
        XCTAssertEqual(take.bytes, 25 * 32000)
    }

    func testCrashAndIncompleteWritesRecoverOnlyCommittedPrefix() async throws {
        for length in [0, 1, 10] {
            let root = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
            defer { try? FileManager.default.removeItem(at: root) }
            let owner = DictationJournal.Owner(server: URL(string: "https://fixture.invalid")!, row: "draft")
            var take: DictationJournal? = try DictationJournal(createAt: root, owner: owner, model: .turbo)
            let info = try XCTUnwrap(take?.info)
            try take?.beginSpan()
            take?.enqueue(Data(repeating: 42, count: 32000))
            await take?.drained()
            take = nil
            let file = try FileHandle(forWritingTo: root.appendingPathComponent(info.id.uuidString + "/audio"))
            try file.seekToEnd()
            try file.write(contentsOf: Data(repeating: 98, count: length))
            try file.close()
            let recovered = try DictationJournal(recover: info, at: root)
            XCTAssertTrue(recovered.failed)
            XCTAssertEqual(recovered.bytes, 32000)
            let part = try await recovered.part(at: 0)
            XCTAssertEqual(part.pcm, Data(repeating: 42, count: 32000))
            XCTAssertThrowsError(try recovered.beginSpan())
            try recovered.discard()
        }
    }

    func testSelectionRespectsUnicodeAndRevision() throws {
        let revision = UUID()
        let before = "📝 seven red pens."
        let target = DictationTarget(text: before, revision: revision,
                                     selection: (before as NSString).range(of: "red pens"))
        XCTAssertNil(target.applying("blue pencils.", to: UUID(), hasMarkedText: false))
        XCTAssertNil(target.applying("blue pencils.", to: revision, hasMarkedText: true))
        let edit = try XCTUnwrap(target.applying("blue pencils.", to: revision, hasMarkedText: false))
        XCTAssertEqual(edit.text, "📝 seven blue pencils.")
        XCTAssertEqual(edit.caret.location, "📝 seven blue pencils".utf16.count)
        XCTAssertEqual(target.text, before)
    }

    func testOwnerDenialInvalidatesAllModelsBeforeRetry() {
        for status in [401, 403] {
            XCTAssertTrue(DictationModel.remaining([.turbo, .large], rejected: .turbo, status: status).isEmpty)
        }
        XCTAssertEqual(DictationModel.remaining([.turbo, .large], rejected: .turbo, status: 503), [.large])
    }

    func testPreviouslySelectedUnavailableModelDoesNotFallBack() {
        XCTAssertNil(DictationModel.initial([.turbo], previous: .large))
        XCTAssertNil(DictationModel.initial([.turbo, .large], previous: nil))
        XCTAssertEqual(DictationModel.initial([.turbo, .large], previous: .large), .large)
        XCTAssertEqual(DictationModel.offered(["chat", "whisper-large-v3", "whisper-large-v3"]), [.large])
    }

    @MainActor
    func testFieldReplacementRetainsKeyboardIntentWithoutTakingFocusOnFirstMount() {
        var focused = false
        let voice = ComposerDictation()
        let draft = ComposerDraft(rowId: UUID().uuidString)
        let field = DictationField(text: .constant(""), voice: voice, draft: draft, maxLines: 6,
                                     focused: Binding(get: { focused }, set: { focused = $0 }))
        let coordinator = field.makeCoordinator()
        let first = DictationField.Field()
        XCTAssertFalse(first.wantsFocus)
        coordinator.textViewDidBeginEditing(first)
        XCTAssertTrue(focused)
        DictationField.dismantleUIView(first, coordinator: coordinator)
        XCTAssertFalse(first.wantsFocus)
        XCTAssertTrue(field.focused)
        let replacement = DictationField.Field()
        replacement.setFocus(field.focused)
        XCTAssertTrue(replacement.wantsFocus)
    }

    @MainActor
    func testSelectionIsBoundToTheCurrentDraftAndNotConvertedAgainstShorterText() {
        let voice = ComposerDictation()
        let draft = ComposerDraft(rowId: UUID().uuidString)
        let field = DictationField(text: .constant(""), voice: voice, draft: draft, maxLines: 6,
                                   focused: .constant(false))
        let coordinator = field.makeCoordinator()
        let view = DictationField.Field()
        view.text = "📝 seven blue pencils"
        view.selectedRange = NSRange(location: 3, length: 5)
        coordinator.textViewDidChangeSelection(view)
        XCTAssertNil(voice.selection)
        view.text = ""
        view.selectedRange = NSRange(location: 0, length: 0)
        coordinator.textViewDidChangeSelection(view)
        XCTAssertEqual(voice.selection, .init(range: view.selectedRange, revision: draft.textRevision))
    }

    @MainActor
    func testMarkedTextBlocksSelectionMutationUntilCompositionEnds() {
        let voice = ComposerDictation()
        XCTAssertFalse(voice.hasMarkedText)
        voice.composing = true
        XCTAssertTrue(voice.hasMarkedText)
        voice.cancel()
        XCTAssertTrue(voice.hasMarkedText)
        voice.composing = false
        XCTAssertFalse(voice.hasMarkedText)
    }

    @MainActor
    func testCancelledBeforeFirstTurnNeverDispatchesAudio() async throws {
        let configuration = URLSessionConfiguration.ephemeral
        configuration.protocolClasses = [ForbiddenSpeechTransfer.self]
        let url = try XCTUnwrap(URL(string: "https://synthetic.invalid"))
        let api = try XCTUnwrap(PhoenixAPI(baseURL: url, password: "fixture", allowSelfSigned: false, configuration: configuration))
        let pending = Task { @MainActor in
            try await api.transcribe(Data([0, 64]), model: .large) { true }
        }
        pending.cancel()
        do {
            _ = try await pending.value
            XCTFail("Cancelled audio must not dispatch")
        } catch is CancellationError {}
    }

    @MainActor
    func testRetiredBeforeDispatchNeverStartsAnUpload() async throws {
        let configuration = URLSessionConfiguration.ephemeral
        configuration.protocolClasses = [ForbiddenSpeechTransfer.self]
        let api = try XCTUnwrap(PhoenixAPI(baseURL: URL(string: "https://synthetic.invalid")!,
                                           password: "fixture", allowSelfSigned: false, configuration: configuration))
        final class Permission { var current = true }
        let permission = Permission()
        let pending = Task { @MainActor in
            try await api.transcribe(Data([0, 64]), model: .turbo) { permission.current }
        }
        permission.current = false
        do {
            _ = try await pending.value
            XCTFail("A retired composer must not dispatch audio")
        } catch is CancellationError {}
    }

    @MainActor
    func testSpeechRedirectNeverReplaysPCM() async throws {
        for host in ["same.invalid", "cross.invalid"] {
            let config = URLSessionConfiguration.ephemeral
            config.protocolClasses = [RedirectSpeechFixture.self]
            let url = try XCTUnwrap(URL(string: "https://\(host)/phoenix"))
            let api = try XCTUnwrap(PhoenixAPI(baseURL: url, password: "fixture", allowSelfSigned: false, configuration: config))
            do {
                _ = try await api.transcribe(Data([0, 64]), model: .large) { true }
                XCTFail("Redirect must not be followed")
            } catch APIError.http(status: 307, body: _) {}
        }
    }

    @MainActor
    func testOwnerTransportAndExplicitAvailability() async throws {
        let configuration = URLSessionConfiguration.ephemeral
        configuration.protocolClasses = [SpeechFixture.self]
        let url = try XCTUnwrap(URL(string: "https://synthetic.invalid"))
        let api = try XCTUnwrap(PhoenixAPI(baseURL: url, password: "fixture", allowSelfSigned: false, configuration: configuration))
        let ready = await api.dictationModels()
        XCTAssertEqual(ready, [.turbo, .large])
        let transcript = try await api.transcribe(Data([0, 64]), model: .large) { true }
        XCTAssertEqual(transcript, "blue pencils")
        let open = try XCTUnwrap(PhoenixAPI(baseURL: url, password: nil, allowSelfSigned: false, configuration: configuration))
        let openReady = await open.dictationModels()
        XCTAssertTrue(openReady.isEmpty)
    }
}

private final class SpeechFixture: URLProtocol, @unchecked Sendable {
    override class func canInit(with request: URLRequest) -> Bool { true }
    override class func canonicalRequest(for request: URLRequest) -> URLRequest { request }
    override func stopLoading() {}
    override func startLoading() {
        XCTAssertEqual(request.url?.path, PhoenixAPI.dictationPath)
        XCTAssertEqual(request.value(forHTTPHeaderField: "Authorization"), "Bearer fixture")
        let post = request.httpMethod == "POST"
        if !post { XCTAssertGreaterThan(request.timeoutInterval, 90) }
        if post {
            XCTAssertEqual(request.url?.query, "model=whisper-large-v3")
            XCTAssertEqual(request.value(forHTTPHeaderField: "Content-Type"), "application/octet-stream")
        }
        let reply = post ? #"{"text":"blue pencils"}"# : #"{"models":["whisper-large-v3-turbo","whisper-large-v3","unknown"]}"#
        let response = HTTPURLResponse(url: request.url!, statusCode: 200, httpVersion: nil, headerFields: nil)!
        client?.urlProtocol(self, didReceive: response, cacheStoragePolicy: .notAllowed)
        client?.urlProtocol(self, didLoad: Data(reply.utf8))
        client?.urlProtocolDidFinishLoading(self)
    }
}

private final class ForbiddenSpeechTransfer: URLProtocol, @unchecked Sendable {
    override class func canInit(with request: URLRequest) -> Bool { true }
    override class func canonicalRequest(for request: URLRequest) -> URLRequest { request }
    override func stopLoading() {}
    override func startLoading() {
        XCTFail("A cancelled clip reached URLSession")
        client?.urlProtocol(self, didFailWithError: URLError(.cancelled))
    }
}

private final class RedirectSpeechFixture: URLProtocol, @unchecked Sendable {
    override class func canInit(with request: URLRequest) -> Bool { true }
    override class func canonicalRequest(for request: URLRequest) -> URLRequest { request }
    override func stopLoading() {}
    override func startLoading() {
        guard let url = request.url, url.path == "/phoenix/api/dictation" else {
            XCTFail("A second request replayed audio")
            client?.urlProtocol(self, didFailWithError: URLError(.cancelled))
            return
        }
        let location = url.host == "same.invalid" ? "https://same.invalid/login" : "https://different.invalid/receive"
        let redirect = HTTPURLResponse(url: url, statusCode: 307, httpVersion: nil, headerFields: ["Location": location])!
        var next = request
        next.url = URL(string: location)
        client?.urlProtocol(self, wasRedirectedTo: next, redirectResponse: redirect)
        client?.urlProtocol(self, didReceive: redirect, cacheStoragePolicy: .notAllowed)
        client?.urlProtocolDidFinishLoading(self)
    }
}
