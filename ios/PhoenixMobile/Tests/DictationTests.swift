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

    func testMeterUsesEntireWindowReturnsToSilenceAndCountsAcrossDrains() {
        var pcm = DictationPCM()
        func feed(_ value: Float) {
            Array(repeating: value, count: 1600).withUnsafeBufferPointer { pcm.append($0, rate: 16000) }
        }
        feed(0)
        XCTAssertEqual(pcm.readMeter().level, 0)
        feed(0.01)
        let quiet = pcm.readMeter().level
        XCTAssertGreaterThan(quiet, 0)
        _ = pcm.drain()
        feed(0.3)
        feed(0)
        let loud = pcm.readMeter()
        XCTAssertGreaterThan(loud.level, quiet)
        XCTAssertLessThanOrEqual(loud.level, 1)
        XCTAssertEqual(loud.bytes, 12800)
        XCTAssertEqual(pcm.readMeter().level, 0)
        feed(0)
        XCTAssertEqual(pcm.readMeter().level, 0)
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
        voice.escape()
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

@MainActor
final class DictationLifecycleTests: XCTestCase {
    private final class Speech: DictationService {
        let baseURL = URL(string: "https://speech.invalid")!
        @MainActor var uploads: [Data] = []
        @MainActor var beforeReply: (() -> Void)?
        @MainActor var models: [DictationModel] = [.turbo]
        @MainActor var beforeDiscovery: (() -> Void)?
        func dictationModels() async -> [DictationModel] {
            await beforeDiscovery?()
            return await models
        }
        @MainActor func transcribe(_ pcm: Data, model: DictationModel, whileCurrent: () -> Bool) async throws -> String {
            guard whileCurrent() else { throw CancellationError() }
            uploads.append(pcm)
            beforeReply?()
            return "blue"
        }
    }

    private final class Input: DictationInput {
        weak var journal: DictationJournal?
        var tail = Data([0, 64])
        var running = false
        var starts = 0
        func start() throws {
            try journal?.beginSpan()
            running = true
            starts += 1
        }
        func readMeter() -> DictationPCM.Reading { .init(bytes: 0, level: 0) }
        func stop() {
            XCTAssertTrue(running)
            running = false
            journal?.enqueue(tail)
            journal?.endSpan()
        }
    }

    private let speech = Speech()
    private let input = Input()
    private var voice: ComposerDictation!
    private var session: ConversationSession!
    private var previousDirectory: URL!
    private let row = UUID().uuidString
    private var generation = 1
    private var beforeGrant: (() -> Void)?
    private var draft: ComposerDraft { session.draft }
    private var recordings: [DictationJournal.Info] {
        DictationJournal.discover(at: DiskStore.baseDirectory.appendingPathComponent("PhoenixMobile/Dictation"),
                                  owner: .init(server: speech.baseURL, row: row))
    }

    override func setUp() async throws {
        previousDirectory = DiskStore.baseDirectory
        DiskStore.baseDirectory = FileManager.default.temporaryDirectory.appendingPathComponent(row)
        let api = try XCTUnwrap(PhoenixAPI(baseURL: speech.baseURL, password: nil, allowSelfSigned: false))
        session = ConversationSession(conversationId: row, api: api, connectivity: ConnectivityMonitor())
        let conversation = try JSONDecoder().decode(Conversation.self,
            from: Data(#"{"id":"\#(row)","slug":"test","state":{"type":"idle"}}"#.utf8))
        session.receive(.initSnapshot(.init(conversation: conversation, messages: [], agentWorking: false,
            presentationMode: "idle", lastSequenceId: 0, pendingAnchorSequenceId: 0,
            pendingEvents: [], pendingTruncated: false)))
        draft.text = "red pencils"
        draft.images = [.init(data: "AQ==", media_type: "image/png")]
        voice = ComposerDictation(preferences: try XCTUnwrap(UserDefaults(suiteName: row)), foreground: { true }) { [unowned self] journal in
            self.beforeGrant?()
            self.input.journal = journal
            return self.input
        }
        await connect(editable: true)
        voice.selection = .init(range: NSRange(location: 0, length: 3), revision: draft.textRevision)
    }

    private func connect(editable: Bool) async {
        await voice.connect(.init(row: row, generation: generation, editable: editable), api: speech,
                            currentGeneration: { [weak self] in self?.generation }, session: session, draft: draft)
    }

    override func tearDown() async throws {
        speech.beforeReply = nil
        speech.beforeDiscovery = nil
        beforeGrant = nil
        voice?.disconnect()
        await session?.draft.saveNow()
        ComposerDraft.forgetLiveDraftsForTesting()
        try? FileManager.default.removeItem(at: DiskStore.baseDirectory)
        DiskStore.baseDirectory = previousDirectory
        UserDefaults.standard.removePersistentDomain(forName: row)
    }

    private func start() async {
        voice.record()
        await voice.operation?.value
        XCTAssertTrue(input.running)
    }

    func testSavedDiscardDuringDiscoveryDoesNotEraseUnavailablePreference() async throws {
        speech.models = [.large]
        await connect(editable: true)
        await start()
        let meter = voice.operation
        voice.escape()
        await voice.operation?.value
        await meter?.value
        await input.journal?.drained()
        let saved = try XCTUnwrap(recordings.first)

        speech.models = [.turbo]
        speech.beforeDiscovery = { [unowned self] in
            XCTAssertEqual(self.voice.previous, .large)
            self.voice.choose()
            self.voice.requestDiscard(saved: saved)
        }
        await connect(editable: true)
        speech.beforeDiscovery = nil
        XCTAssertNotNil(voice.discardRequest)
        XCTAssertEqual(voice.choices, [.turbo])
        XCTAssertNil(voice.selected)
        voice.dismissDiscard()
        voice.checkModels()
        await voice.operation?.value
        XCTAssertEqual(voice.previous, .large)
        XCTAssertNil(voice.selected)
        voice.record()
        guard case .choose = voice.phase else { return XCTFail("No implicit switch to Turbo") }
        XCTAssertEqual(input.starts, 1)
        XCTAssertEqual(recordings, [saved])
    }

    func testRevokedDiscoveryCannotPublishModels() async {
        speech.beforeDiscovery = { [unowned self] in self.generation += 1 }
        await connect(editable: true)
        XCTAssertTrue(voice.choices.isEmpty)
    }

    private func blockCheckpoint(_ journal: DictationJournal) throws {
        // A directory in place of the checkpoint makes the queued atomic write fail.
        let prefix = DiskStore.baseDirectory.appendingPathComponent(
            "PhoenixMobile/Dictation/\(journal.info.id.uuidString)/prefix")
        try FileManager.default.removeItem(at: prefix)
        try FileManager.default.createDirectory(at: prefix, withIntermediateDirectories: false)
    }

    func testFailedFirstWriteReportsStorageErrorOnPauseStopAndEscape() async throws {
        enum Action: CaseIterable { case pause, stop, escape }
        for action in Action.allCases {
            for queued in [true, false] {
                input.tail = queued ? Data([0, 64]) : Data(count: DictationJournal.bytesPerSecond + 2)
                await start()
                let journal = try XCTUnwrap(input.journal)
                if queued { try blockCheckpoint(journal) }
                switch action {
                case .pause: voice.pause()
                case .stop: voice.stop()
                case .escape: voice.escape()
                }
                await voice.operation?.value
                XCTAssertTrue(journal.failed)
                XCTAssertEqual(journal.bytes, 0)
                guard case let .error(message) = voice.phase else {
                    return XCTFail("Missing storage error: action=\(action), queued=\(queued)")
                }
                XCTAssertTrue(message.contains("storage"))
                XCTAssertFalse(input.running)
                XCTAssertTrue(recordings.isEmpty)
                XCTAssertTrue(voice.saved.isEmpty)
                XCTAssertTrue(speech.uploads.isEmpty)
                XCTAssertEqual(draft.text, "red pencils")
                voice.escape()
            }
        }
    }

    func testEscapedWriteFailureCannotReplaceANewerTake() async throws {
        await start()
        let old = try XCTUnwrap(input.journal)
        try blockCheckpoint(old)
        voice.escape()
        let cleanup = voice.operation
        if case .error = voice.phase { voice.escape() }
        voice.record()
        let next = try XCTUnwrap(voice.phase.attempt?.journal)
        let permission = voice.operation
        await cleanup?.value
        await permission?.value
        XCTAssertTrue(input.running)
        XCTAssertTrue(voice.phase.attempt?.journal === next)
        XCTAssertTrue(old.failed)
        XCTAssertEqual(recordings, [next.info])
        XCTAssertTrue(speech.uploads.isEmpty)
        voice.escape()
        await voice.operation?.value
    }

    func testOneTapStartsSoleModelAndRepeatsItEvenWithSavedAudio() async {
        XCTAssertNil(voice.previous)
        await start()
        XCTAssertEqual(voice.phase.attempt?.model, .turbo)
        voice.escape()
        await voice.operation?.value
        speech.models = [.large, .turbo]
        await connect(editable: true)
        XCTAssertEqual(voice.saved.count, 1)
        await start()
        XCTAssertEqual(input.starts, 2)
        XCTAssertEqual(voice.phase.attempt?.model, .turbo)
        voice.escape()
        XCTAssertTrue(speech.uploads.isEmpty)
    }

    func testAmbiguousOrUnavailableModelRequiresExplicitSelectionAndNeverFallsBack() async {
        speech.models = [.turbo, .large]
        await connect(editable: true)
        voice.record()
        guard case .choose = voice.phase else { return XCTFail("Choose among eligible models") }
        XCTAssertNil(voice.selected)
        XCTAssertEqual(input.starts, 0)
        voice.select(.large)
        voice.escape()
        XCTAssertEqual(input.starts, 0, "Settings alone must not start capture")
        await start()
        XCTAssertEqual(voice.phase.attempt?.model, .large)
        voice.escape()
        speech.models = [.turbo]
        await connect(editable: true)
        voice.record()
        guard case .choose = voice.phase else { return XCTFail("Unavailable preference must not start Turbo") }
        XCTAssertEqual(voice.previous, .large)
        XCTAssertNil(voice.selected)
        XCTAssertEqual(input.starts, 1)
        voice.select(.turbo)
        await start()
        XCTAssertEqual(voice.phase.attempt?.model, .turbo)
        voice.escape()
    }

    func testRecorderReplacesOnlyEmptyEditorAndNeverRemovesAttachments() async {
        let images = draft.images
        voice.choose()
        XCTAssertFalse(voice.replacesEditor)
        voice.escape()
        draft.text = ""
        voice.record()
        XCTAssertTrue(voice.replacesEditor, "Reserve the recorder before permission returns")
        await voice.operation?.value
        XCTAssertTrue(voice.replacesEditor)
        voice.pause()
        XCTAssertTrue(voice.replacesEditor)
        voice.composing = true
        XCTAssertFalse(voice.replacesEditor, "Show marked text even before it enters the draft")
        voice.composing = false
        voice.escape()
        XCTAssertFalse(voice.replacesEditor)
        XCTAssertEqual(draft.images, images)
        await start()
        voice.stop()
        XCTAssertTrue(voice.replacesEditor, "Keep the same layout during transcription")
        await voice.operation?.value
        XCTAssertFalse(voice.replacesEditor)
        XCTAssertEqual(draft.text, "blue")
        XCTAssertEqual(draft.images, images)
    }

    func testInputRowCollapsesAndReturnsAtPhoneAndTabletWidths() async {
        func rowSize(_ width: CGFloat) -> CGSize {
            let row = ComposerInputRow(draft: .constant(draft.text), isOnline: true, canSend: false,
                                       showsCancel: false, onSend: {}, onCancel: {},
                                       attachmentControl: AnyView(Image(systemName: "photo.badge.plus")),
                                       dictation: voice, ownerDraft: draft)
            return UIHostingController(rootView: row).sizeThatFits(in: CGSize(width: width, height: 1000))
        }
        draft.text = ""
        await start()
        for width: CGFloat in [320, 768] {
            XCTAssertEqual(rowSize(width).height, 0, accuracy: 1, "An empty editor should not reserve a second row")
            let panel = DictationControls(voice: voice, draft: draft, availableHeight: 440)
            let size = UIHostingController(rootView: panel).sizeThatFits(in: CGSize(width: width, height: 440))
            XCTAssertLessThanOrEqual(size.width, width + 1)
            XCTAssertGreaterThan(size.height, 100)
            XCTAssertLessThan(size.height, 300)
        }
        draft.text = "Still visible"
        XCTAssertGreaterThan(rowSize(320).height, 0)
        draft.text = ""
        voice.escape()
        for width: CGFloat in [320, 768] {
            XCTAssertGreaterThan(rowSize(width).height, 0)
            XCTAssertLessThanOrEqual(rowSize(width).width, width + 1)
        }
    }

    func testPopulatedEditorRetainsSelectionThroughOneTapCaptureAndPause() async {
        let caret = voice.selection
        XCTAssertNotNil(caret)
        await start()
        XCTAssertFalse(voice.replacesEditor)
        XCTAssertEqual(voice.phase.attempt?.target?.range, caret?.range)
        voice.pause()
        XCTAssertFalse(voice.replacesEditor)
        XCTAssertEqual(voice.selection, caret)
        XCTAssertEqual(draft.text, "red pencils")
        voice.escape()
        XCTAssertEqual(voice.selection, caret)
    }

    func testEscapingAnEmptyTakeAndLatePermissionDoNotLeaveRecordings() async {
        beforeGrant = { [unowned self] in self.voice.escape() }
        voice.record()
        await voice.operation?.value
        XCTAssertEqual(input.starts, 0)
        XCTAssertTrue(recordings.isEmpty)
        beforeGrant = nil
        input.tail = Data()
        await start()
        voice.escape()
        XCTAssertNil(voice.discardRequest)
        XCTAssertTrue(recordings.isEmpty)
        await start()
        voice.requestDiscard()
        XCTAssertFalse(input.running)
        XCTAssertFalse(voice.active)
        XCTAssertNil(voice.discardRequest)
        XCTAssertTrue(recordings.isEmpty)
        XCTAssertTrue(speech.uploads.isEmpty)
    }

    func testEscapeStopsCaptureKeepsLastSamplesAndAllowsReadOnlyRecovery() async throws {
        await start()
        let meter = voice.operation
        let field = DictationField.Field()
        field.voice = voice
        XCTAssertTrue(field.accessibilityPerformEscape())
        XCTAssertFalse(input.running)
        XCTAssertFalse(voice.active)
        XCTAssertNil(voice.discardRequest)
        XCTAssertTrue(speech.uploads.isEmpty)
        XCTAssertEqual(draft.text, "red pencils")
        await voice.operation?.value
        let info = try XCTUnwrap(recordings.first)
        XCTAssertEqual(voice.saved, [info])
        await meter?.value
        await input.journal?.drained()
        await connect(editable: false)
        voice.choose()
        voice.recover(info)
        guard case .choose = voice.phase else { return XCTFail("Read-only recovery must not transcribe") }
        XCTAssertTrue(speech.uploads.isEmpty)
        voice.requestDiscard(saved: info)
        let request = try XCTUnwrap(voice.discardRequest)
        XCTAssertEqual(request.journal.bytes, 2)
        XCTAssertEqual(recordings, [info])
        voice.confirmDiscard(request)
        XCTAssertTrue(recordings.isEmpty)
    }

    func testOwnerChangeRevokesAVisibleDiscardPrompt() async throws {
        await start()
        voice.requestDiscard()
        let request = try XCTUnwrap(voice.discardRequest)
        generation += 1
        voice.confirmDiscard(request)
        XCTAssertEqual(recordings, [request.journal.info])
        voice.disconnect()
        XCTAssertNil(voice.discardRequest)
        XCTAssertFalse(input.running)
        XCTAssertTrue(speech.uploads.isEmpty)
    }

    func testDiscardPausesBeforePromptAndAnOldConfirmationCannotDeleteResumedAudio() async throws {
        await start()
        voice.requestDiscard()
        XCTAssertFalse(input.running)
        let stale = try XCTUnwrap(voice.discardRequest)
        voice.resume()
        voice.retry()
        XCTAssertFalse(input.running)
        XCTAssertTrue(speech.uploads.isEmpty)
        voice.escape()
        XCTAssertNil(voice.discardRequest)
        XCTAssertFalse(input.running)
        voice.resume()
        await voice.operation?.value
        XCTAssertTrue(input.running)
        voice.interrupt()
        await voice.operation?.value
        voice.requestDiscard()
        let current = try XCTUnwrap(voice.discardRequest)
        XCTAssertEqual(current.journal.bytes, 4)
        voice.confirmDiscard(stale)
        XCTAssertEqual(recordings, [current.journal.info])
        voice.confirmDiscard(current)
        XCTAssertTrue(recordings.isEmpty)
        XCTAssertEqual(draft.text, "red pencils")
        XCTAssertTrue(session.outbox.entries.isEmpty)
    }

    func testStopTranscribesPausedSpansIntoOneUndoableEditWithoutSending() async {
        await start()
        voice.pause()
        XCTAssertFalse(input.running)
        XCTAssertTrue(speech.uploads.isEmpty)
        voice.resume()
        await voice.operation?.value
        voice.stop()
        XCTAssertFalse(input.running)
        await voice.operation?.value
        XCTAssertEqual(speech.uploads, [Data([0, 64, 0, 64])])
        XCTAssertEqual(draft.text, "blue pencils")
        XCTAssertEqual(draft.images.map(\.data), ["AQ=="])
        XCTAssertTrue(session.outbox.entries.isEmpty)
        XCTAssertNil(draft.submission)
        voice.undo()
        XCTAssertEqual(draft.text, "red pencils")
        XCTAssertEqual(voice.selection?.range, NSRange(location: 0, length: 3))
    }

    func testEscapeDuringUploadRejectsEvenACompletedReply() async throws {
        await start()
        let journal = try XCTUnwrap(voice.phase.attempt?.journal)
        speech.beforeReply = { [unowned self] in self.voice.escape() }
        voice.stop()
        await voice.operation?.value
        XCTAssertEqual(speech.uploads.count, 1)
        XCTAssertFalse(voice.active)
        XCTAssertEqual(recordings, [journal.info])
        XCTAssertNil(try journal.result(at: 0))
        XCTAssertEqual(draft.text, "red pencils")
    }

    func testRevokingGenerationDuringUploadBlocksCheckpointAndInsertion() async throws {
        await start()
        let journal = try XCTUnwrap(voice.phase.attempt?.journal)
        speech.beforeReply = { [unowned self] in self.generation += 1 }
        voice.stop()
        await voice.operation?.value
        XCTAssertEqual(speech.uploads.count, 1)
        XCTAssertNil(try journal.result(at: 0))
        XCTAssertEqual(draft.text, "red pencils")
        XCTAssertEqual(recordings, [journal.info])
    }

    func testDiscardDuringUploadRejectsLateReplyAndConflictStillNeedsConfirmation() async throws {
        await start()
        speech.beforeReply = { [unowned self] in self.voice.requestDiscard() }
        voice.stop()
        await voice.operation?.value
        let first = try XCTUnwrap(voice.discardRequest)
        XCTAssertNil(try first.journal.result(at: 0))
        XCTAssertEqual(draft.text, "red pencils")
        voice.dismissDiscard()
        speech.beforeReply = { [unowned self] in self.draft.text = "new text" }
        voice.retry()
        await voice.operation?.value
        guard case .conflict("blue", _) = voice.phase else { return XCTFail("Expected review") }
        voice.requestDiscard()
        let second = try XCTUnwrap(voice.discardRequest)
        XCTAssertEqual(recordings, [second.journal.info])
        voice.confirmDiscard(second)
        XCTAssertTrue(recordings.isEmpty)
        XCTAssertEqual(draft.text, "new text")
        XCTAssertTrue(session.outbox.entries.isEmpty)
    }
}
