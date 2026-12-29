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

    func testClipLimit() {
        var pcm = DictationPCM()
        let block = Array(repeating: Float(-1), count: 16_000)
        for _ in 0...60 { block.withUnsafeBufferPointer { pcm.append($0, rate: 16_000) } }
        XCTAssertEqual(pcm.bytes.count, 1_920_000)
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
