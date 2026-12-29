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

    func testSyntheticLocalTranscription() async throws {
        let env = ProcessInfo.processInfo.environment
        guard let python = env["PHOENIX_TEST_MLX_PYTHON"], let model = env["PHOENIX_TEST_MLX_TURBO_DIR"],
              let worker = env["PHOENIX_TEST_MLX_WORKER"], let fixture = env["PHOENIX_TEST_SYNTHETIC_PCM"] else {
            throw XCTSkip("Requires offline MLX and synthetic speech only")
        }
        var models: [MacDictation.Model: URL] = [.turbo: URL(fileURLWithPath: model)]
        if let large = env["PHOENIX_TEST_MLX_LARGE_V3_DIR"] { models[.large] = URL(fileURLWithPath: large) }
        let runtime = MacDictation.Runtime(python: URL(fileURLWithPath: python), models: models, script: URL(fileURLWithPath: worker))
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
