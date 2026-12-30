import XCTest
@testable import PhoenixMacCore

@MainActor
final class MacDictationTests: XCTestCase {
    func testLateGenerationCannotReopenAReplacedOrDismantledDocument() async throws {
        let first = NSObject(), second = NSObject()
        let old = PrimaryDocument(navigation: first)
        var current: PrimaryDocument? = old
        XCTAssertTrue(old.matches(first))
        current = PrimaryDocument(navigation: second)
        let next = try XCTUnwrap(current)
        XCTAssertFalse(next.matches(first))
        XCTAssertFalse(old.identify("stale", current: current))
        XCTAssertFalse(next.acceptReport("stale", sequence: 100))
        XCTAssertTrue(next.identify("new", current: current))
        XCTAssertTrue(next.acceptReport("new", sequence: 1))
        next.authorizeSpeech(sequence: 1, ownerVerified: true)
        let grant = try XCTUnwrap(next.speechGrant(for: "new"))
        XCTAssertFalse(old.identify("stale", current: current))
        XCTAssertFalse(next.identify("stale", current: current))
        XCTAssertFalse(next.acceptReport("new", sequence: 1))
        XCTAssertTrue(next.grant === grant)
        XCTAssertNil(next.speechGrant(for: "stale"))
        current = nil
        XCTAssertFalse(old.identify("stale", current: current))
        XCTAssertFalse(current?.grant === grant)
    }

    func testAuthenticationLossAndDocumentRestoreCannotReviveQueuedSpeech() async throws {
        let first = PrimaryDocument(navigation: NSObject())
        XCTAssertTrue(first.identify("page", current: first))
        XCTAssertTrue(first.acceptReport("page", sequence: 1))
        first.authorizeSpeech(sequence: 1, ownerVerified: true)
        let queued = try XCTUnwrap(first.speechGrant(for: "page"))
        XCTAssertTrue(first.acceptReport("page", sequence: 2))
        first.revokeSpeech()
        XCTAssertNil(first.speechGrant(for: "page"))
        XCTAssertFalse(first.acceptReport("page", sequence: 1))
        XCTAssertTrue(first.acceptReport("page", sequence: 3))
        first.authorizeSpeech(sequence: 3, ownerVerified: true)
        XCTAssertFalse(first.grant === queued)
        let restored = PrimaryDocument(navigation: NSObject())
        XCTAssertTrue(restored.identify("page", current: restored))
        XCTAssertNil(restored.speechGrant(for: "page"))
        XCTAssertTrue(restored.acceptReport("page", sequence: 4))
        restored.authorizeSpeech(sequence: 4, ownerVerified: true)
        XCTAssertFalse(restored.grant === queued)
    }

    func testDeepLinkAuthenticationLossRetiresDocumentBeforeReloadCommits() async throws {
        let state = PrimaryNavigation()
        state.commit(NSObject())
        let old = try XCTUnwrap(state.document)
        XCTAssertTrue(old.identify("old", current: state.document))
        XCTAssertTrue(old.acceptReport("old", sequence: 1))
        old.authorizeSpeech(sequence: 1, ownerVerified: true)
        let job = try XCTUnwrap(old.grant)
        let decision = DeepLinkValidationOutcome.evaluate(.authenticationRequired)
        if decision.shouldClearAuthenticationGate { state.retire() }
        XCTAssertNil(state.document)
        XCTAssertNil(old.grant)
        XCTAssertFalse(state.document?.acceptReport("old", sequence: 2) == true)
        XCTAssertFalse(state.document?.grant === job)
        XCTAssertFalse(old.identify("old", current: state.document))
    }

    func testSupersededAndDismantledNavigationFailuresAreInert() async throws {
        let state = PrimaryNavigation()
        let old = NSObject(), new = NSObject(), latest = NSObject()
        state.start(old)
        state.commit(old)
        state.start(new)
        state.start(latest)
        XCTAssertFalse(state.failProvisional(new))
        state.commit(latest)
        let page = try XCTUnwrap(state.document)
        XCTAssertTrue(page.identify("latest", current: state.document))
        XCTAssertTrue(page.acceptReport("latest", sequence: 1))
        page.authorizeSpeech(sequence: 1, ownerVerified: true)
        XCTAssertFalse(state.failCommitted(old))
        XCTAssertFalse(state.failProvisional(latest))
        XCTAssertTrue(state.document === page)
        XCTAssertNotNil(page.grant)
        state.start(new)
        state.retire()
        XCTAssertFalse(state.failCommitted(latest))
        XCTAssertFalse(state.failProvisional(new))
        XCTAssertNil(page.grant)
        state.start(old)
        XCTAssertTrue(state.failProvisional(old))
        state.commit(new)
        XCTAssertTrue(state.failCommitted(new))
        XCTAssertNil(state.document)
    }

    func testCommitWithoutNavigationIdentityStillRevokesSpeech() async throws {
        let state = PrimaryNavigation()
        state.commit(NSObject())
        let page = try XCTUnwrap(state.document)
        XCTAssertTrue(page.identify("old", current: page))
        XCTAssertTrue(page.acceptReport("old", sequence: 1))
        page.authorizeSpeech(sequence: 1, ownerVerified: true)
        XCTAssertNotNil(page.grant)
        state.commit(nil)
        XCTAssertNil(state.document)
        XCTAssertNil(page.grant)
    }

    func testUnverifiedOrStaleOwnerCannotGrantSpeech() async throws {
        let page = PrimaryDocument(navigation: NSObject())
        XCTAssertTrue(page.identify("document", current: page))
        XCTAssertTrue(page.acceptReport("document", sequence: 1))
        page.authorizeSpeech(sequence: 1, ownerVerified: false)
        XCTAssertNil(page.grant)
        XCTAssertTrue(page.acceptReport("document", sequence: 2))
        page.authorizeSpeech(sequence: 1, ownerVerified: true)
        XCTAssertNil(page.grant)
        page.authorizeSpeech(sequence: 2, ownerVerified: true)
        XCTAssertNotNil(page.grant)
        XCTAssertTrue(page.acceptReport("document", sequence: 3))
        page.authorizeSpeech(sequence: 3, ownerVerified: false)
        XCTAssertNil(page.grant)
    }

    func testNativeSettingsDiscoverLocationsWithoutExecutingOrEnablingThem() async throws {
        let suite = UUID().uuidString
        let defaults = try XCTUnwrap(UserDefaults(suiteName: suite))
        defer { defaults.removePersistentDomain(forName: suite) }
        let home = URL(fileURLWithPath: "/synthetic")
        var settings = MacDictation.Preferences.read(defaults: defaults, home: home, environment: [:])
        let worker = home.appendingPathComponent("mlx.py")
        XCTAssertNil(settings.runtime(script: worker))
        XCTAssertTrue(settings.interpreter.path.hasSuffix("/runtime/bin/python3.13"))
        XCTAssertTrue(settings.folders[.turbo]?.path.hasSuffix("/turbo") == true)
        XCTAssertTrue(settings.folders[.large]?.path.hasSuffix("/large-v3") == true)
        settings.enabled = [.large]
        settings.folders[.large] = home.appendingPathComponent("custom snapshot")
        try settings.save(defaults: defaults)
        let restored = MacDictation.Preferences.read(defaults: defaults, home: home, environment: [:])
        XCTAssertEqual(restored, settings)
        XCTAssertNil(restored.runtime(script: nil))
        #if arch(arm64)
        let runtime = try XCTUnwrap(restored.runtime(script: worker))
        XCTAssertNil(runtime.models[.turbo])
        XCTAssertEqual(runtime.models[.large], settings.folders[.large])
        XCTAssertFalse(runtime.present(.large))
        #endif
    }

    func testTurnOffPersistsOverLaunchEnvironmentAndDoesNotChangeHost() async throws {
        let suite = UUID().uuidString
        let defaults = try XCTUnwrap(UserDefaults(suiteName: suite))
        defer { defaults.removePersistentDomain(forName: suite) }
        defaults.set("station.invalid", forKey: PreferenceKey.attachedOrigin)
        let environment = ["PHOENIX_MAC_DICTATION_MLX_PYTHON": "/fixture/python",
                           "PHOENIX_MAC_DICTATION_MLX_TURBO_DIR": "/fixture/snapshot",
                           "PHOENIX_MAC_DICTATION_MLX_LARGE_V3_DIR": "relative",
                           "PHOENIX_DICTATION_MLX_LARGE_V3_DIR": "/host/ignored"]
        var loaded = MacDictation.Preferences.read(defaults: defaults, environment: environment)
        XCTAssertEqual(loaded.enabled, [.turbo])
        loaded.enabled = []
        try loaded.save(defaults: defaults)
        let saved = MacDictation.Preferences.read(defaults: defaults, environment: environment)
        XCTAssertTrue(saved.enabled.isEmpty)
        XCTAssertNil(saved.runtime(script: URL(fileURLWithPath: "/fixture/mlx.py")))
        XCTAssertEqual(defaults.string(forKey: PreferenceKey.attachedOrigin), "station.invalid")
    }

    func testSaveWhileDocumentLoadsRevokesOldAndUnpinnedAttempts() async {
        let state = PrimaryNavigation()
        XCTAssertTrue(state.permits(nil, current: "first"))
        state.configurationChanged()
        state.commit(NSObject())
        guard let page = state.document else { return XCTFail("no document") }
        XCTAssertTrue(page.identify("doc", current: page))
        XCTAssertTrue(page.acceptReport("doc", sequence: 1))
        page.authorizeSpeech(sequence: 1, ownerVerified: true)
        XCTAssertFalse(state.permits("first", current: "second"))
        XCTAssertFalse(state.permits(nil, current: "second"))
        XCTAssertTrue(state.permits("second", current: "second"))
        state.configurationChanged()
        XCTAssertNil(page.grant)
        state.retire()
        state.commit(NSObject())
        XCTAssertFalse(state.permits(nil, current: "third"))
        XCTAssertFalse(state.permits("second", current: "third"))
        XCTAssertTrue(state.permits("third", current: "third"))
    }

    func testZeroExitWithoutWorkerAcknowledgmentDoesNotPassProbe() async throws {
        let root = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        try FileManager.default.createDirectory(at: root, withIntermediateDirectories: false)
        defer { try? FileManager.default.removeItem(at: root) }
        for file in ["weights.npz", "config.json", "mlx.py"] { try Data().write(to: root.appendingPathComponent(file)) }
        let runtime = MacDictation.Runtime(python: URL(fileURLWithPath: "/usr/bin/true"),
            models: [.large: root], script: root.appendingPathComponent("mlx.py"))
        XCTAssertTrue(runtime.present(.large))
        let result = await MacDictation(runtime: runtime).available()
        XCTAssertTrue(result.isEmpty)
    }

    func testAbsentRuntimeDoesNotAuthorizeAudio() async {
        let absent = URL(fileURLWithPath: "/missing/phoenix-dictation-test")
        let engine = MacDictation(runtime: .init(python: absent, models: [.turbo: absent], script: absent))
        let ready = await engine.available()
        XCTAssertTrue(ready.isEmpty)
        do {
            _ = try await engine.transcribe(id: UUID(), model: .turbo, payload: "AAA=")
            XCTFail("An unconfigured Mac must not accept a clip")
        } catch MacDictation.Failure.unavailable {} catch { XCTFail("Wrong error") }
    }

    func testCohereUsesBundledWorkerWithoutMLX() async throws {
        let root = URL(fileURLWithPath: "/fixture")
        var settings = MacDictation.Preferences.layout(at: root)
        settings.enabled = [.cohere]
        let script = root.appendingPathComponent("mlx.py")
        XCTAssertNil(settings.runtime(script: script))
        settings.folders[.cohere] = root.appendingPathComponent("model.gguf")
        #if arch(arm64)
        let runtime = try XCTUnwrap(settings.runtime(script: nil))
        XCTAssertTrue(runtime.bundled(.cohere))
        XCTAssertTrue(runtime.bundled(.ggufTurbo))
        XCTAssertNil(runtime.command(for: .cohere))
        XCTAssertTrue(runtime.binary.path.hasSuffix("/Contents/Helpers/phoenix_ide"))
        XCTAssertNil(runtime.command(for: .turbo))
        XCTAssertFalse(runtime.present(.cohere))
        #endif
    }

    func testCatalogReusesPinnedHuggingFaceBlobAndOnlyInstallsValidUserDownload() throws {
        let root = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        defer { try? FileManager.default.removeItem(at: root) }
        let hub = root.appendingPathComponent("cache")
        let catalog = SpeechCatalog(home: root, environment: ["HF_HUB_CACHE": hub.path])
        let entry = SpeechCatalog.Entry(id: .cohere, repo: "demo", revision: String(repeating: "a", count: 40),
            file: "weights.gguf", bytes: 3, digest: "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad")
        let folder = hub.appendingPathComponent("models--handy-computer--demo/snapshots/" + entry.revision)
        try FileManager.default.createDirectory(at: folder, withIntermediateDirectories: true)
        let link = folder.appendingPathComponent(entry.file)
        let blob = hub.appendingPathComponent("blob")
        try Data("abc".utf8).write(to: blob)
        try FileManager.default.createSymbolicLink(at: link, withDestinationURL: blob)
        XCTAssertEqual(catalog.find(entry), link)
        try FileManager.default.createDirectory(at: catalog.directory, withIntermediateDirectories: true)
        let stale = catalog.directory.appendingPathComponent(entry.file)
        try Data("bad".utf8).write(to: stale)
        XCTAssertEqual(try catalog.verified(entry, preferred: stale), link)
        try Data("x".utf8).write(to: stale)
        XCTAssertEqual(catalog.find(entry), link)
        let temporary = root.appendingPathComponent("download")
        try Data("xyz".utf8).write(to: temporary)
        XCTAssertThrowsError(try catalog.install(entry, from: temporary))
        XCTAssertEqual(catalog.find(entry), link)
        try Data("abc".utf8).write(to: temporary)
        let local = try catalog.install(entry, from: temporary)
        XCTAssertEqual(catalog.find(entry), local)
        XCTAssertEqual(try Data(contentsOf: local), Data("abc".utf8))
        XCTAssertEqual(try Data(contentsOf: blob), Data("abc".utf8))
    }

    func testBundledWorkerReusesModelForOnlyOneTake() async throws {
        let env = ProcessInfo.processInfo.environment
        guard let helper = env["PHOENIX_TEST_DICTATION_BINARY"],
              let gguf = env["PHOENIX_TEST_COHERE_GGUF"], let clip = env["PHOENIX_TEST_SYNTHETIC_PCM"] else {
            throw XCTSkip("Needs an Apple Silicon server build, local GGUF and synthetic phrase")
        }
        let path = URL(fileURLWithPath: gguf)
        let entry = try XCTUnwrap(SpeechCatalog.entries.first { $0.id == .cohere })
        try entry.verify(path)
        let folder = URL(fileURLWithPath: "/missing")
        var settings = MacDictation.Preferences.layout(at: folder)
        settings.enabled = [.cohere]
        settings.folders[.cohere] = path
        var runtime = try XCTUnwrap(settings.runtime(script: nil))
        runtime.binary = URL(fileURLWithPath: helper)
        let engine = MacDictation(runtime: runtime)
        let ready = await engine.available()
        XCTAssertEqual(ready, [entry.id.rawValue])
        let take = UUID()
        try await engine.prepare(id: UUID(), take: take, model: .cohere)
        let pid = try XCTUnwrap(engine.loadedProcess)
        do {
            _ = try await engine.transcribe(id: UUID(), model: .cohere,
                payload: Data(count: 800002).base64EncodedString(), take: take)
            XCTFail("Oversized speech must not reach the worker")
        } catch MacDictation.Failure.invalid {}
        let payload = try Data(contentsOf: URL(fileURLWithPath: clip)).base64EncodedString()
        for _ in 0..<3 {
            let text = try await engine.transcribe(id: UUID(), model: .cohere, payload: payload, take: take)
            XCTAssertTrue(text.lowercased().contains("blue pencils"))
            XCTAssertEqual(engine.loadedProcess, pid)
        }
        engine.end(take: UUID())
        XCTAssertEqual(engine.loadedProcess, pid)
        engine.end(take: take)
        XCTAssertNil(engine.loadedProcess)
        try await engine.prepare(id: UUID(), take: UUID(), model: .cohere)
        XCTAssertNotEqual(engine.loadedProcess, pid)
        engine.cancel()
        XCTAssertNil(engine.loadedProcess)
    }

    func testSyntheticLocalTranscription() async throws {
        let env = ProcessInfo.processInfo.environment
        guard let python = env["PHOENIX_TEST_MLX_PYTHON"], let model = env["PHOENIX_TEST_MLX_TURBO_DIR"],
              let worker = env["PHOENIX_TEST_MLX_WORKER"], let fixture = env["PHOENIX_TEST_SYNTHETIC_PCM"] else {
            throw XCTSkip("Requires offline MLX and synthetic speech only")
        }
        var models: [MacDictation.Model: URL] = [.turbo: URL(fileURLWithPath: model)]
        if let large = env["PHOENIX_TEST_MLX_LARGE_V3_DIR"] { models[.large] = URL(fileURLWithPath: large) }
        let settings = MacDictation.Preferences(interpreter: URL(fileURLWithPath: python),
                                                folders: models, enabled: Set(models.keys))
        let runtime = try XCTUnwrap(settings.runtime(script: URL(fileURLWithPath: worker)))
        let engine = MacDictation(runtime: runtime)
        async let first = engine.available()
        async let second = engine.available()
        let (ready, overlapping) = await (first, second)
        XCTAssertEqual(Set(ready), Set(models.keys.map(\.rawValue)))
        XCTAssertEqual(overlapping, ready)
        for payload in ["", "!", "AA==", String(repeating: "A", count: 2_560_004)] {
            do {
                _ = try await engine.transcribe(id: UUID(), model: .turbo, payload: payload)
                XCTFail("Invalid PCM")
            } catch MacDictation.Failure.invalid {}
        }
        let bytes = try Data(contentsOf: URL(fileURLWithPath: fixture))
        for model in models.keys {
            let start = ContinuousClock.now
            let result = try await engine.transcribe(id: UUID(), model: model, payload: bytes.base64EncodedString())
            XCTAssertTrue(result.lowercased().contains("phoenix dictation test"))
            XCTAssertTrue(result.lowercased().contains("blue pencils"))
            print("Synthetic Mac bridge \(model.rawValue): \(start.duration(to: .now))")
        }
        let turboOnly = MacDictation(runtime: .init(python: runtime.python, models: [.turbo: URL(fileURLWithPath: model)], script: runtime.script))
        let ids = await turboOnly.available()
        XCTAssertEqual(ids, ["whisper-large-v3-turbo"])
        do {
            _ = try await turboOnly.transcribe(id: UUID(), model: .large, payload: bytes.base64EncodedString())
            XCTFail("Disabled models must not use another snapshot")
        } catch MacDictation.Failure.unavailable {}
    }
}
