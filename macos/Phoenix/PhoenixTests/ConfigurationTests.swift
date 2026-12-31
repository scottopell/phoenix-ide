import XCTest
import Darwin
@testable import PhoenixMacCore

private extension Array where Element == String {
    func withCStringArray<Result>(_ body: ([UnsafeMutablePointer<CChar>?]) -> Result) -> Result {
        let storage = map { strdup($0) }
        defer { storage.forEach { free($0) } }
        return body(storage + [nil])
    }
}

private final class ScriptedSecretStore: SecretStore, PackagedSidecarSecretProvider {
    enum ReadStep {
        case succeed(String?)
        case fail(KeychainError)
    }

    enum WriteStep {
        case succeed(ProviderSecret)
        case fail(ProviderSecret, KeychainError)

        var secret: ProviderSecret {
            switch self {
            case .succeed(let secret), .fail(let secret, _): secret
            }
        }
    }

    private(set) var values: [ProviderSecret: String?]
    private var scriptedReads: [ProviderSecret: [ReadStep]]
    private var scriptedWrites: [WriteStep]

    init(
        values: [ProviderSecret: String?] = [:],
        scriptedReads: [ProviderSecret: [ReadStep]] = [:],
        scriptedWrites: [WriteStep] = []
    ) {
        self.values = Dictionary(uniqueKeysWithValues: ProviderSecret.allCases.map { secret in
            (secret, values[secret] ?? nil)
        })
        self.scriptedReads = scriptedReads
        self.scriptedWrites = scriptedWrites
    }

    func read(_ secret: ProviderSecret) throws -> String? {
        if var steps = scriptedReads[secret], !steps.isEmpty {
            let step = steps.removeFirst()
            scriptedReads[secret] = steps
            switch step {
            case .succeed(let value):
                return value
            case .fail(let error):
                throw error
            }
        }
        return values[secret] ?? nil
    }

    func write(_ value: String, for secret: ProviderSecret) throws {
        if !scriptedWrites.isEmpty {
            let step = scriptedWrites.removeFirst()
            precondition(step.secret == secret, "Expected scripted write for \(step.secret), got \(secret)")
            switch step {
            case .succeed:
                break
            case .fail(_, let error):
                throw error
            }
        }
        let trimmed = value.trimmingCharacters(in: .whitespacesAndNewlines)
        values[secret] = trimmed.isEmpty ? nil : trimmed
    }

    func processEnvironment() throws -> [String: String] {
        Dictionary(uniqueKeysWithValues: ProviderSecret.allCases.compactMap { secret in
            guard let value = values[secret] ?? nil else { return nil }
            return (secret.environmentKey, value)
        })
    }

    func sidecarEnvironment() throws -> [String: String] {
        try processEnvironment()
    }
}

final class ConfigurationTests: XCTestCase {
    func testOriginNormalizesAndMatchesExactEffectiveOrigin() throws {
        let origin = try PhoenixOrigin("HTTPS://Example.COM/")
        XCTAssertTrue(origin.exactlyMatches(try XCTUnwrap(URL(string: "https://example.com/path"))))
        XCTAssertTrue(origin.exactlyMatches(try XCTUnwrap(URL(string: "https://EXAMPLE.com:443/other"))))
        XCTAssertFalse(origin.exactlyMatches(try XCTUnwrap(URL(string: "https://example.com.evil.test/"))))
        XCTAssertFalse(origin.exactlyMatches(try XCTUnwrap(URL(string: "http://example.com/"))))
        XCTAssertFalse(origin.exactlyMatches(try XCTUnwrap(URL(string: "https://example.com:8443/"))))
        let ipv6 = try PhoenixOrigin("https://[::1]:8031")
        XCTAssertTrue(ipv6.exactlyMatches(try XCTUnwrap(URL(string: "https://[0:0:0:0:0:0:0:1]:8031/"))))
        XCTAssertEqual(ipv6.canonicalStorageKey, "https://::1:8031")
    }

    func testOriginRejectsValuesThatAreNotCanonicalOrigins() {
        for invalid in [
            "example.com",
            "ftp://example.com",
            "https://user:password@example.com",
            "https://example.com/a/path",
            "https://example.com?query=1",
            "https://example.com/#fragment",
            "https://example.com:0",
            "https://example.com:65536",
        ] {
            XCTAssertThrowsError(try PhoenixOrigin(invalid), invalid)
        }
    }

    func testSecurityOriginURLBuilderBracketsIPv6Hosts() throws {
        let built = try XCTUnwrap(PhoenixWebViewPolicy.url(for: SecurityOriginDescriptor(scheme: "https", host: "::1", port: 8031)))
        XCTAssertEqual(built.absoluteString, "https://[::1]:8031")
    }

    func testSecurityOriginURLBuilderTreatsWebKitZeroPortAsOmitted() throws {
        let built = try XCTUnwrap(PhoenixWebViewPolicy.url(
            for: SecurityOriginDescriptor(scheme: "https", host: "phoenix.example.test", port: 0)
        ))
        XCTAssertEqual(built.absoluteString, "https://phoenix.example.test")
        XCTAssertEqual(
            PhoenixWebViewPolicy.notificationDecision(
                for: SecurityOriginDescriptor(scheme: "https", host: "phoenix.example.test", port: 0),
                expectedOrigin: try PhoenixOrigin("https://phoenix.example.test")
            ),
            .grant
        )
    }

    func testMediaCapturePolicyAllowsOnlyExactOriginMicrophone() throws {
        let expected = try PhoenixOrigin("https://[::1]:8031")
        let descriptor = SecurityOriginDescriptor(scheme: "https", host: "::1", port: 8031)
        XCTAssertEqual(
            PhoenixWebViewPolicy.mediaCaptureDecision(for: descriptor, captureType: .microphone, expectedOrigin: expected),
            .grant
        )
        XCTAssertEqual(
            PhoenixWebViewPolicy.mediaCaptureDecision(for: descriptor, captureType: .camera, expectedOrigin: expected),
            .deny
        )
        XCTAssertEqual(
            PhoenixWebViewPolicy.mediaCaptureDecision(for: descriptor, captureType: .cameraAndMicrophone, expectedOrigin: expected),
            .deny
        )
        XCTAssertEqual(
            PhoenixWebViewPolicy.mediaCaptureDecision(
                for: SecurityOriginDescriptor(scheme: "https", host: "example.com", port: 8031),
                captureType: .microphone,
                expectedOrigin: expected
            ),
            .deny
        )
    }

    func testNotificationPolicyRequiresExactVerifiedOrigin() throws {
        let expected = try PhoenixOrigin("https://phoenix.example.test")
        XCTAssertEqual(
            PhoenixWebViewPolicy.notificationDecision(
                for: SecurityOriginDescriptor(scheme: "https", host: "phoenix.example.test", port: 443),
                expectedOrigin: expected
            ),
            .grant
        )
        XCTAssertEqual(
            PhoenixWebViewPolicy.notificationDecision(
                for: SecurityOriginDescriptor(scheme: "https", host: "other.example.test", port: 443),
                expectedOrigin: expected
            ),
            .deny
        )
    }

    func testPopupPolicyKeepsSameOriginAndAboutBlankManaged() throws {
        let expected = try PhoenixOrigin("https://phoenix.example.test")
        XCTAssertEqual(
            PhoenixWebViewPolicy.popupDecision(
                requestURL: URL(string: "about:blank"),
                sourceURL: URL(string: "https://phoenix.example.test/login"),
                expectedOrigin: expected
            ),
            .allowManagedChild
        )
        XCTAssertEqual(
            PhoenixWebViewPolicy.popupDecision(
                requestURL: URL(string: "https://phoenix.example.test/auth/popup"),
                sourceURL: URL(string: "https://phoenix.example.test/login"),
                expectedOrigin: expected
            ),
            .allowManagedChild
        )
    }

    func testPopupPolicyRejectsAboutBlankFromUntrustedSource() throws {
        let expected = try PhoenixOrigin("https://phoenix.example.test")
        XCTAssertEqual(
            PhoenixWebViewPolicy.popupDecision(
                requestURL: URL(string: "about:blank"),
                sourceURL: URL(string: "https://other.example.test"),
                expectedOrigin: expected
            ),
            .cancel
        )
        XCTAssertEqual(
            PhoenixWebViewPolicy.popupDecision(
                requestURL: URL(string: "about:blank"),
                sourceURL: nil,
                expectedOrigin: expected
            ),
            .cancel
        )
    }

    func testPopupPolicyExternalizesOnlySafeCrossOriginURLs() throws {
        let expected = try PhoenixOrigin("https://phoenix.example.test")
        XCTAssertEqual(
            PhoenixWebViewPolicy.popupDecision(
                requestURL: URL(string: "https://accounts.example.com/oauth"),
                sourceURL: URL(string: "https://phoenix.example.test/login"),
                expectedOrigin: expected
            ),
            .externalize
        )
        XCTAssertEqual(
            PhoenixWebViewPolicy.popupDecision(
                requestURL: URL(string: "file:///tmp/secret"),
                sourceURL: URL(string: "https://phoenix.example.test/login"),
                expectedOrigin: expected
            ),
            .cancel
        )
    }

    func testAuthPopupNavigationExternalizesOAuthToDefaultBrowser() throws {
        let expected = try PhoenixOrigin("https://phoenix.example.test")
        XCTAssertEqual(PhoenixWebViewPolicy.popupNavigationDecision(URL(string: "https://accounts.example.test/oauth")!, expectedOrigin: expected), .externalize)
        XCTAssertEqual(PhoenixWebViewPolicy.popupNavigationDecision(URL(string: "about:blank")!, expectedOrigin: expected), .allowManagedChild)
        XCTAssertEqual(PhoenixWebViewPolicy.popupNavigationDecision(URL(string: "https://phoenix.example.test/oauth/callback")!, expectedOrigin: expected), .allowManagedChild)
        XCTAssertEqual(PhoenixWebViewPolicy.popupNavigationDecision(URL(string: "mailto:help@example.test")!, expectedOrigin: expected), .externalize)
        XCTAssertEqual(PhoenixWebViewPolicy.popupNavigationDecision(URL(string: "file:///tmp/secret")!, expectedOrigin: expected), .cancel)
    }

    func testNavigationResponsePolicyNeverDisplaysOffOriginPrimaryContent() throws {
        let expected = try PhoenixOrigin("https://phoenix.example.test")
        let external = URL(string: "https://accounts.example.test/oauth")!

        XCTAssertEqual(
            PhoenixNavigationResponsePolicy.decide(role: .primary, responseURL: external, canShowMIMEType: true, expectedOrigin: expected),
            .cancel
        )
        XCTAssertEqual(
            PhoenixNavigationResponsePolicy.decide(role: .primary, responseURL: external, canShowMIMEType: false, expectedOrigin: expected),
            .cancel
        )
        XCTAssertEqual(
            PhoenixNavigationResponsePolicy.decide(role: .primary, responseURL: expected.url(path: "/app"), canShowMIMEType: true, expectedOrigin: expected),
            .allow
        )
    }

    func testNavigationResponsePolicyExternalizesOnlySafeOffOriginPopupResponses() throws {
        let expected = try PhoenixOrigin("https://phoenix.example.test")
        let oauth = URL(string: "https://accounts.example.test/oauth")!

        XCTAssertEqual(
            PhoenixNavigationResponsePolicy.decide(role: .authPopup, responseURL: oauth, canShowMIMEType: true, expectedOrigin: expected),
            .externalize(oauth)
        )
        XCTAssertEqual(
            PhoenixNavigationResponsePolicy.decide(role: .authPopup, responseURL: URL(string: "file:///tmp/secret"), canShowMIMEType: true, expectedOrigin: expected),
            .cancel
        )
        XCTAssertEqual(
            PhoenixNavigationResponsePolicy.decide(role: .authPopup, responseURL: expected.url(path: "/export"), canShowMIMEType: false, expectedOrigin: expected),
            .cancel
        )
        XCTAssertEqual(
            PhoenixNavigationResponsePolicy.decide(role: .childWindow, responseURL: expected.url(path: "/export"), canShowMIMEType: false, expectedOrigin: expected),
            .cancel
        )
        XCTAssertEqual(
            PhoenixNavigationResponsePolicy.decide(role: .primary, responseURL: expected.url(path: "/export"), canShowMIMEType: false, expectedOrigin: expected),
            .download
        )
        XCTAssertEqual(
            PhoenixNavigationResponsePolicy.decide(role: .childWindow, responseURL: oauth, canShowMIMEType: true, expectedOrigin: expected),
            .externalize(oauth)
        )
    }

    func testChildWindowRoleProtectsOAuthPopupAndAvoidsMislabelingGeneralSameOriginWindows() throws {
        let expected = try PhoenixOrigin("https://phoenix.example.test:8031")

        XCTAssertEqual(
            PhoenixWebViewPolicy.childWindowRole(
                requestURL: URL(string: "about:blank"),
                expectedOrigin: expected
            ),
            .authPopup
        )
        XCTAssertEqual(BrowserSurfaceRole.authPopup.initialWindowTitle, "Phoenix Sign In")
        XCTAssertEqual(
            PhoenixWebViewPolicy.childWindowRole(
                requestURL: URL(string: "https://phoenix.example.test:8031/codex/login"),
                expectedOrigin: expected
            ),
            .authPopup
        )
        XCTAssertEqual(
            PhoenixWebViewPolicy.childWindowRole(
                requestURL: URL(string: "https://phoenix.example.test:8031/api/mcp/oauth/start"),
                expectedOrigin: expected
            ),
            .authPopup
        )
        XCTAssertEqual(
            PhoenixWebViewPolicy.childWindowRole(
                requestURL: URL(string: "https://phoenix.example.test:8031/preview/Users/example/doc.html"),
                expectedOrigin: expected
            ),
            .childWindow
        )
        XCTAssertEqual(
            PhoenixWebViewPolicy.childWindowRole(
                requestURL: URL(string: "blob:https://phoenix.example.test:8031/58cff20d-81c3-4655-b9d8-61fe615bda28"),
                expectedOrigin: expected
            ),
            .childWindow
        )
        XCTAssertEqual(
            PhoenixWebViewPolicy.childWindowRole(
                requestURL: URL(string: "https://phoenix.example.test:8031/c/alpha"),
                expectedOrigin: expected
            ),
            .childWindow
        )
        XCTAssertEqual(BrowserSurfaceRole.childWindow.initialWindowTitle, "Phoenix")
    }

    func testPopupAndExternalizePoliciesRejectFileCustomCredentialAndSchemelessURLs() throws {
        let expected = try PhoenixOrigin("https://phoenix.example.test:8031")
        let source = URL(string: "https://phoenix.example.test:8031/global/coordinator")!

        let blocked = [
            "file:///Users/example/.phoenix-ide/coordinator/evidence/example/design.md",
            "file:///Users/example/.phoenix-ide/coordinator/evidence/example/permissions.md",
            "javascript:alert(1)",
            "data:text/html,unsafe",
            "phoenix://conversation/58cff20d-81c3-4655-b9d8-61fe615bda28",
            "vscode://file/workspace/src/main.rs",
            "https://user:secret@example.com/private",
            "/relative/without/scheme",
        ]
        for raw in blocked {
            let url = try XCTUnwrap(URL(string: raw))
            XCTAssertFalse(PhoenixWebViewPolicy.safeToExternalize(url), "expected not externalizable: \(raw)")
            XCTAssertEqual(
                PhoenixWebViewPolicy.popupDecision(requestURL: url, sourceURL: source, expectedOrigin: expected),
                .cancel,
                "expected popup cancel: \(raw)"
            )
            XCTAssertEqual(
                PhoenixWebViewPolicy.popupNavigationDecision(url, expectedOrigin: expected),
                .cancel,
                "expected popup navigation cancel: \(raw)"
            )
        }

        let peer = try XCTUnwrap(URL(string: "https://peer.example.test:8031/c/alpha"))
        XCTAssertEqual(
            PhoenixWebViewPolicy.popupDecision(requestURL: peer, sourceURL: source, expectedOrigin: expected),
            .externalize
        )
    }

    func testCanDownloadAllowsExactOriginAndTrustedBlobOnly() throws {
        let expected = try PhoenixOrigin("https://phoenix.example.test:8031")
        XCTAssertTrue(PhoenixWebViewPolicy.canDownload(
            URL(string: "https://phoenix.example.test:8031/api/conversations/1/svg-artifacts/2/download")!,
            expectedOrigin: expected
        ))
        XCTAssertTrue(PhoenixWebViewPolicy.canDownload(
            URL(string: "blob:https://phoenix.example.test:8031/58cff20d-81c3-4655-b9d8-61fe615bda28")!,
            expectedOrigin: expected
        ))
        XCTAssertFalse(PhoenixWebViewPolicy.canDownload(
            URL(string: "blob:https://other.example.test:8031/58cff20d-81c3-4655-b9d8-61fe615bda28")!,
            expectedOrigin: expected
        ))
        XCTAssertFalse(PhoenixWebViewPolicy.canDownload(
            URL(string: "file:///Users/example/.phoenix-ide/coordinator/evidence/example/design.md")!,
            expectedOrigin: expected
        ))
    }

    func testDownloadPolicyAcceptsOnlyUnshowableResponsesFromExactConfiguredOrigin() throws {
        let expected = try PhoenixOrigin("https://phoenix.example.test")

        XCTAssertTrue(PhoenixDownloadPolicy.shouldAccept(
            responseURL: URL(string: "https://phoenix.example.test/files/report.pdf"),
            canShowMIMEType: false,
            expectedOrigin: expected
        ))
        XCTAssertFalse(PhoenixDownloadPolicy.shouldAccept(
            responseURL: URL(string: "https://external.example.test/report.pdf"),
            canShowMIMEType: false,
            expectedOrigin: expected
        ))
        XCTAssertFalse(PhoenixDownloadPolicy.shouldAccept(
            responseURL: URL(string: "https://phoenix.example.test/files/report.pdf"),
            canShowMIMEType: true,
            expectedOrigin: expected
        ))
        XCTAssertFalse(PhoenixDownloadPolicy.shouldAccept(
            responseURL: nil,
            canShowMIMEType: false,
            expectedOrigin: expected
        ))
    }

    func testDownloadNamingSanitizesDangerousSuggestedNames() {
        XCTAssertEqual(PhoenixDownloadNaming.sanitizedFilename(" ../../quarterly?.pdf "), "____quarterly_.pdf")
        XCTAssertEqual(PhoenixDownloadNaming.sanitizedFilename("   "), "download")
        XCTAssertEqual(PhoenixDownloadNaming.sanitizedFilename("report\u{0000}.csv"), "report_.csv")
    }

    func testDownloadNamingBoundsUTF8ComponentWithExtensionAndCollisionRoom() {
        let overlong = String(repeating: "🦊", count: 100) + ".archive.tar.gz"
        let sanitized = PhoenixDownloadNaming.sanitizedFilename(overlong)
        let collided = PhoenixDownloadNaming.collisionSafeFilename(sanitized, collisionIndex: 9_223_372_036_854_775_807)

        XCTAssertLessThanOrEqual(sanitized.utf8.count, PhoenixDownloadNaming.maximumComponentBytes - PhoenixDownloadNaming.reservedCollisionSuffixBytes)
        XCTAssertLessThanOrEqual(collided.utf8.count, PhoenixDownloadNaming.maximumComponentBytes)
        XCTAssertTrue(collided.hasSuffix(" (9223372036854775807).gz"))
        XCTAssertNotNil(collided.data(using: .utf8))
    }

    func testDownloadNamingPicksCollisionSafeSuffixWithoutOverwriting() {
        let directory = URL(fileURLWithPath: "/tmp/downloads", isDirectory: true)
        let existing: Set<String> = ["report.pdf", "report 2.pdf", "report 3.pdf"]
        let destination = PhoenixDownloadNaming.uniqueDestination(
            in: directory,
            suggestedFilename: "report.pdf",
            fileExists: { existing.contains($0.lastPathComponent) }
        )
        XCTAssertEqual(destination.lastPathComponent, "report 4.pdf")
    }

    func testLoadRejectsMissingBundledPortByUsingDefaultOnlyWhenPreferenceAbsent() throws {
        let suite = "ConfigurationStore.load.default-port.\(UUID().uuidString)"
        let defaults = UserDefaults(suiteName: suite)!
        defer { defaults.removePersistentDomain(forName: suite) }
        defaults.set(ServerModeKind.bundled.rawValue, forKey: PreferenceKey.serverMode)

        let persistence = SettingsPersistence(defaults: defaults, keychain: ScriptedSecretStore(), bundle: .main)
        let loaded = persistence.loadConnectionDraft()

        XCTAssertTrue(loaded.hasSavedModeSelection)
        XCTAssertEqual(loaded.draft.mode, .bundled)
        XCTAssertEqual(loaded.draft.bundledPort, ConfigurationStore.defaultBundledPort)
    }

    func testLoadCandidateRejectsExplicitBundledPortZero() {
        XCTAssertThrowsError(
            try ConfigurationStore.loadCandidate(
                kind: .bundled,
                attachedOrigin: ConfigurationStore.defaultAttachedOrigin,
                bundledPort: 0,
                developmentBinaryOverride: "/bin/sh",
                rustLogLevel: "phoenix_ide=info"
            )
        ) { error in
            XCTAssertEqual(error as? ConfigurationError, .invalidPort)
        }
    }

    func testLoadCandidateRejectsRemoteCleartextAttachedOrigin() {
        XCTAssertThrowsError(
            try ConfigurationStore.loadCandidate(
                kind: .attached,
                attachedOrigin: "http://phoenix.example.test:8031",
                bundledPort: ConfigurationStore.defaultBundledPort,
                developmentBinaryOverride: "",
                rustLogLevel: "phoenix_ide=info"
            )
        ) { error in
            XCTAssertEqual(error as? ConfigurationError, .invalidAttachedCleartextOrigin)
        }
    }

    func testConnectionDraftRedactsSecretsButPreservesSavedMode() throws {
        let suite = "SettingsPersistence.connection-load.\(UUID().uuidString)"
        let defaults = UserDefaults(suiteName: suite)!
        defer { defaults.removePersistentDomain(forName: suite) }
        defaults.set(ServerModeKind.bundled.rawValue, forKey: PreferenceKey.serverMode)
        defaults.set(9420, forKey: PreferenceKey.bundledPort)
        let keychain = ScriptedSecretStore(values: [
            .anthropicAPIKey: "anthropic-secret",
            .openAIAPIKey: "openai-secret",
        ])
        let persistence = SettingsPersistence(defaults: defaults, keychain: keychain, bundle: .main)

        let loaded = persistence.loadConnectionDraft()

        XCTAssertTrue(loaded.hasSavedModeSelection)
        XCTAssertEqual(loaded.draft.mode, .bundled)
        XCTAssertEqual(loaded.draft.bundledPort, 9420)
        XCTAssertEqual(loaded.draft.anthropicKey, "")
        XCTAssertEqual(loaded.draft.openAIKey, "")
    }

    func testPersistedSnapshotMarksAttachedSecretsUnloadedInsteadOfEmpty() throws {
        let suite = "SettingsPersistence.snapshot.attached-unloaded.\(UUID().uuidString)"
        let defaults = UserDefaults(suiteName: suite)!
        defer { defaults.removePersistentDomain(forName: suite) }
        defaults.set(ServerModeKind.attached.rawValue, forKey: PreferenceKey.serverMode)
        let keychain = ScriptedSecretStore(values: [
            .anthropicAPIKey: "preserved-secret",
            .openAIAPIKey: "other-secret",
        ])
        let persistence = SettingsPersistence(defaults: defaults, keychain: keychain, bundle: .main)

        let snapshot = try persistence.persistedSnapshot()

        XCTAssertEqual(snapshot.secrets[.anthropicAPIKey], .unloaded)
        XCTAssertEqual(snapshot.secrets[.openAIAPIKey], .unloaded)
    }

    func testBundledApplyPreservesUnloadedSecretWhenDraftLeavesFieldBlank() throws {
        let suite = "SettingsPersistence.persist.unloaded-secret.\(UUID().uuidString)"
        let defaults = UserDefaults(suiteName: suite)!
        defer { defaults.removePersistentDomain(forName: suite) }
        let keychain = ScriptedSecretStore(values: [
            .anthropicAPIKey: "preserved-secret",
            .openAIAPIKey: nil,
        ])
        let persistence = SettingsPersistence(defaults: defaults, keychain: keychain, bundle: .main)
        let previous = PersistedSettingsSnapshot(
            preferences: PersistedPreferenceSnapshot(
                serverMode: ServerModeKind.attached.rawValue,
                attachedOrigin: ConfigurationStore.defaultAttachedOrigin,
                bundledPort: ConfigurationStore.defaultBundledPort,
                developmentBinaryOverride: try bundledExecutableFixture(),
                rustLogLevel: "phoenix_ide=info"
            ),
            secrets: [
                .anthropicAPIKey: .unloaded,
                .openAIAPIKey: .unloaded,
            ]
        )
        var draft = previous.draft()
        draft.mode = .bundled
        draft.bundledPort = 8420
        draft.developmentBinaryOverride = try bundledExecutableFixture()
        draft.anthropicKey = ""
        draft.openAIKey = "new-openai"

        let result = try persistence.persist(draft: draft, appliedSnapshot: previous)

        XCTAssertEqual(try keychain.read(.anthropicAPIKey), "preserved-secret")
        XCTAssertEqual(try keychain.read(.openAIAPIKey), "new-openai")
        XCTAssertEqual(result.persistedSnapshot.secrets[.anthropicAPIKey], .unloaded)
        XCTAssertEqual(result.persistedSnapshot.secrets[.openAIAPIKey], .loaded("new-openai"))
    }

    func testConfigurationStoreLoadRejectsMissingSavedMode() {
        let suite = "ConfigurationStore.load.missing-mode.\(UUID().uuidString)"
        let defaults = UserDefaults(suiteName: suite)!
        defer { defaults.removePersistentDomain(forName: suite) }

        XCTAssertThrowsError(try ConfigurationStore.load(bundle: .main, defaults: defaults)) { error in
            XCTAssertEqual(error as? ConfigurationError, .missingModeSelection)
        }
    }

    func testInvalidSavedModeDoesNotReadKeychain() {
        let suite = "SettingsPersistence.invalid-mode-no-keychain.\(UUID().uuidString)"
        let defaults = UserDefaults(suiteName: suite)!
        defer { defaults.removePersistentDomain(forName: suite) }
        defaults.set("removed-mode", forKey: PreferenceKey.serverMode)
        let keychain = ScriptedSecretStore(scriptedReads: [
            .anthropicAPIKey: [.fail(.status(errSecInteractionNotAllowed))],
            .openAIAPIKey: [.fail(.status(errSecInteractionNotAllowed))],
        ])
        let persistence = SettingsPersistence(defaults: defaults, keychain: keychain, bundle: .main)

        XCTAssertNoThrow(try persistence.loadDraft())
        XCTAssertFalse(persistence.loadConnectionDraft().hasSavedModeSelection)
    }

    func testSettingsPersistenceTreatsInvalidSavedModeAsUnselected() {
        let suite = "SettingsPersistence.invalid-mode.\(UUID().uuidString)"
        let defaults = UserDefaults(suiteName: suite)!
        defer { defaults.removePersistentDomain(forName: suite) }
        defaults.set("removed-mode", forKey: PreferenceKey.serverMode)
        let persistence = SettingsPersistence(defaults: defaults, keychain: ScriptedSecretStore(), bundle: .main)

        XCTAssertFalse(persistence.loadConnectionDraft().hasSavedModeSelection)
    }

    func testSettingsPersistenceLoadsUnselectedFirstRunWithoutPersistedMode() throws {
        let suite = "SettingsPersistence.load.\(UUID().uuidString)"
        let defaults = UserDefaults(suiteName: suite)!
        defer { defaults.removePersistentDomain(forName: suite) }
        let persistence = SettingsPersistence(defaults: defaults, keychain: KeychainStore(service: "test.settings.load"), bundle: .main)

        let loaded = try persistence.loadDraft()
        XCTAssertFalse(loaded.hasSavedModeSelection)
        XCTAssertNil(loaded.draft.mode)
        XCTAssertEqual(loaded.draft.attachedOrigin, ConfigurationStore.defaultAttachedOrigin)
        XCTAssertEqual(loaded.draft.bundledPort, ConfigurationStore.defaultBundledPort)
    }

    func testSettingsPersistenceUnselectedDraftDoesNotReadKeychain() {
        let suite = "SettingsPersistence.load.failure.\(UUID().uuidString)"
        let defaults = UserDefaults(suiteName: suite)!
        defer { defaults.removePersistentDomain(forName: suite) }
        let keychain = ScriptedSecretStore(scriptedReads: [
            .anthropicAPIKey: [.fail(.status(errSecInteractionNotAllowed))]
        ])
        let persistence = SettingsPersistence(defaults: defaults, keychain: keychain, bundle: .main)

        XCTAssertNoThrow(try persistence.loadDraft())
    }

    func testSettingsPersistencePersistsOnlyOnApply() throws {
        let suite = "SettingsPersistence.persist.\(UUID().uuidString)"
        let defaults = UserDefaults(suiteName: suite)!
        defer { defaults.removePersistentDomain(forName: suite) }
        let keychain = ScriptedSecretStore(values: [
            .anthropicAPIKey: "old-anthropic"
        ])
        let persistence = SettingsPersistence(defaults: defaults, keychain: keychain, bundle: .main)
        var draft = SettingsDraft.defaults
        draft.mode = .attached
        draft.attachedOrigin = "https://phoenix.example.test:8031"
        draft.rustLogLevel = "phoenix_ide=debug"
        draft.anthropicKey = "anthropic-secret"

        XCTAssertNil(defaults.object(forKey: PreferenceKey.serverMode))
        XCTAssertNil(defaults.object(forKey: PreferenceKey.attachedOrigin))

        let persisted = try persistence.persist(draft: draft)
        guard case .attached(let attached) = persisted.candidate else {
            return XCTFail("expected attached candidate")
        }
        XCTAssertEqual(attached.origin.description, "https://phoenix.example.test:8031")
        XCTAssertEqual(defaults.string(forKey: PreferenceKey.serverMode), ServerModeKind.attached.rawValue)
        XCTAssertEqual(defaults.string(forKey: PreferenceKey.attachedOrigin), "https://phoenix.example.test:8031")
        XCTAssertEqual(defaults.string(forKey: PreferenceKey.rustLogLevel), "phoenix_ide=debug")
        XCTAssertEqual(try keychain.read(.anthropicAPIKey), "old-anthropic")
        XCTAssertTrue(persisted.summary.savedSecrets.isEmpty)
        XCTAssertTrue(persisted.summary.deletedSecrets.isEmpty)
        XCTAssertTrue(persisted.summary.requiresReconnect)
    }

    func testSettingsPersistenceBundledApplyWritesConfiguredSecrets() throws {
        let suite = "SettingsPersistence.persist.bundled.\(UUID().uuidString)"
        let defaults = UserDefaults(suiteName: suite)!
        defer { defaults.removePersistentDomain(forName: suite) }
        let service = "test.settings.persist.bundled.\(UUID().uuidString)"
        let keychain = KeychainStore(service: service)
        for secret in ProviderSecret.allCases { try? keychain.write("", for: secret) }
        let persistence = SettingsPersistence(defaults: defaults, keychain: keychain, bundle: .main)
        var draft = SettingsDraft.defaults
        draft.mode = .bundled
        draft.bundledPort = 8420
        draft.developmentBinaryOverride = try bundledExecutableFixture()
        draft.rustLogLevel = "phoenix_ide=debug"
        draft.anthropicKey = "anthropic-secret"

        let persisted = try persistence.persist(draft: draft)
        guard case .bundled(let bundled) = persisted.candidate else {
            return XCTFail("expected bundled candidate")
        }
        XCTAssertEqual(bundled.origin.description, "http://127.0.0.1:8420")
        XCTAssertEqual(defaults.string(forKey: PreferenceKey.serverMode), ServerModeKind.bundled.rawValue)
        XCTAssertEqual(defaults.object(forKey: PreferenceKey.bundledPort) as? Int, 8420)
        XCTAssertEqual(defaults.string(forKey: PreferenceKey.rustLogLevel), "phoenix_ide=debug")
        XCTAssertEqual(try keychain.read(.anthropicAPIKey), "anthropic-secret")
        XCTAssertEqual(persisted.summary.savedSecrets, [.anthropicAPIKey])
        XCTAssertTrue(persisted.summary.requiresReconnect)
        for secret in ProviderSecret.allCases { try? keychain.write("", for: secret) }
    }

    private func bundledExecutableFixture() throws -> String {
        "/bin/sh"
    }

    func testSettingsPersistenceRejectsApplyWithoutChoosingMode() {
        let suite = "SettingsPersistence.persist.missing-mode.\(UUID().uuidString)"
        let defaults = UserDefaults(suiteName: suite)!
        defer { defaults.removePersistentDomain(forName: suite) }
        let persistence = SettingsPersistence(defaults: defaults, keychain: KeychainStore(service: "test.settings.missing.mode"), bundle: .main)

        XCTAssertThrowsError(try persistence.persist(draft: .defaults)) { error in
            XCTAssertEqual(error as? ConfigurationError, .missingModeSelection)
        }
    }

    func testBundledApplyPreservesUntouchedUnloadedSecrets() throws {
        let suite = "SettingsPersistence.persist.preserve-unloaded.\(UUID().uuidString)"
        let defaults = UserDefaults(suiteName: suite)!
        defer { defaults.removePersistentDomain(forName: suite) }
        let keychain = ScriptedSecretStore(
            values: [.anthropicAPIKey: "kept-anthropic", .openAIAPIKey: "kept-openai"],
            scriptedWrites: [
                .fail(.anthropicAPIKey, .status(errSecInteractionNotAllowed)),
            ]
        )
        let persistence = SettingsPersistence(defaults: defaults, keychain: keychain, bundle: .main)
        var draft = SettingsDraft.defaults
        draft.mode = .bundled
        draft.developmentBinaryOverride = "/bin/sh"
        let previous = PersistedSettingsSnapshot(
            preferences: PersistedPreferenceSnapshot(
                serverMode: ServerModeKind.bundled.rawValue,
                attachedOrigin: draft.attachedOrigin,
                bundledPort: draft.bundledPort,
                developmentBinaryOverride: draft.developmentBinaryOverride,
                rustLogLevel: draft.rustLogLevel
            ),
            secrets: [.anthropicAPIKey: .preserveUnloaded, .openAIAPIKey: .preserveUnloaded]
        )

        let result = try persistence.persist(draft: draft, appliedSnapshot: previous)

        XCTAssertEqual(try keychain.read(.anthropicAPIKey), "kept-anthropic")
        XCTAssertEqual(try keychain.read(.openAIAPIKey), "kept-openai")
        XCTAssertEqual(result.persistedSnapshot.secrets[.anthropicAPIKey], .unloaded)
        XCTAssertEqual(result.persistedSnapshot.secrets[.openAIAPIKey], .unloaded)
    }

    func testSettingsPersistenceRollsBackPreferencesAndSecretsWhenSecondSecretWriteFails() throws {
        let suite = "SettingsPersistence.persist.rollback-second-write.\(UUID().uuidString)"
        let defaults = UserDefaults(suiteName: suite)!
        defer { defaults.removePersistentDomain(forName: suite) }
        defaults.set(ServerModeKind.bundled.rawValue, forKey: PreferenceKey.serverMode)
        defaults.set("https://before.example.test", forKey: PreferenceKey.attachedOrigin)
        defaults.set(9420, forKey: PreferenceKey.bundledPort)
        defaults.set(try bundledExecutableFixture(), forKey: PreferenceKey.bundledDevelopmentBinary)
        defaults.set("phoenix_ide=info", forKey: PreferenceKey.rustLogLevel)
        let keychain = ScriptedSecretStore(values: [
            .anthropicAPIKey: "old-anthropic",
            .openAIAPIKey: "old-openai",
        ], scriptedWrites: [
            .succeed(.anthropicAPIKey),
            .fail(.openAIAPIKey, .status(errSecInteractionNotAllowed)),
            .succeed(.anthropicAPIKey),
            .succeed(.openAIAPIKey),
        ])
        let persistence = SettingsPersistence(defaults: defaults, keychain: keychain, bundle: .main)
        var draft = SettingsDraft.defaults
        draft.mode = .bundled
        draft.attachedOrigin = "https://after.example.test"
        draft.bundledPort = 9999
        draft.developmentBinaryOverride = try bundledExecutableFixture()
        draft.rustLogLevel = "phoenix_ide=debug"
        draft.anthropicKey = "new-anthropic"
        draft.openAIKey = "new-openai"

        XCTAssertThrowsError(try persistence.persist(draft: draft)) { error in
            guard let keychainError = error as? KeychainError else {
                return XCTFail("expected keychain error, got \(error)")
            }
            XCTAssertEqual(keychainError, .status(errSecInteractionNotAllowed))
        }

        XCTAssertEqual(defaults.string(forKey: PreferenceKey.serverMode), ServerModeKind.bundled.rawValue)
        XCTAssertEqual(defaults.string(forKey: PreferenceKey.attachedOrigin), "https://before.example.test")
        XCTAssertEqual(defaults.object(forKey: PreferenceKey.bundledPort) as? Int, 9420)
        XCTAssertEqual(defaults.string(forKey: PreferenceKey.bundledDevelopmentBinary), try bundledExecutableFixture())
        XCTAssertEqual(defaults.string(forKey: PreferenceKey.rustLogLevel), "phoenix_ide=info")
        XCTAssertEqual(try keychain.read(.anthropicAPIKey), "old-anthropic")
        XCTAssertEqual(try keychain.read(.openAIAPIKey), "old-openai")
    }

    func testSettingsPersistenceRollsBackDeleteThenWriteFailure() throws {
        let suite = "SettingsPersistence.persist.rollback-delete-write.\(UUID().uuidString)"
        let defaults = UserDefaults(suiteName: suite)!
        defer { defaults.removePersistentDomain(forName: suite) }
        defaults.set(ServerModeKind.bundled.rawValue, forKey: PreferenceKey.serverMode)
        defaults.set(8420, forKey: PreferenceKey.bundledPort)
        defaults.set(try bundledExecutableFixture(), forKey: PreferenceKey.bundledDevelopmentBinary)
        let keychain = ScriptedSecretStore(values: [
            .anthropicAPIKey: "old-anthropic",
            .openAIAPIKey: "old-openai",
        ], scriptedWrites: [
            .succeed(.anthropicAPIKey),
            .fail(.openAIAPIKey, .status(errSecInteractionNotAllowed)),
            .succeed(.anthropicAPIKey),
            .succeed(.openAIAPIKey),
        ])
        let persistence = SettingsPersistence(defaults: defaults, keychain: keychain, bundle: .main)
        var draft = SettingsDraft.defaults
        draft.mode = .bundled
        draft.bundledPort = 8420
        draft.developmentBinaryOverride = try bundledExecutableFixture()
        draft.anthropicKey = ""
        draft.openAIKey = "new-openai"

        XCTAssertThrowsError(try persistence.persist(draft: draft))
        XCTAssertEqual(try keychain.read(.anthropicAPIKey), "old-anthropic")
        XCTAssertEqual(try keychain.read(.openAIAPIKey), "old-openai")
    }

    func testSettingsPersistenceRollbackRestoresEveryTouchedSecretAfterAttachedToBundledFailure() throws {
        let suite = "SettingsPersistence.persist.rollback-attached-to-bundled.\(UUID().uuidString)"
        let defaults = UserDefaults(suiteName: suite)!
        defer { defaults.removePersistentDomain(forName: suite) }
        defaults.set(ServerModeKind.attached.rawValue, forKey: PreferenceKey.serverMode)
        defaults.set("https://before.example.test", forKey: PreferenceKey.attachedOrigin)
        let keychain = ScriptedSecretStore(values: [
            .anthropicAPIKey: "preserved-anthropic",
            .openAIAPIKey: nil,
        ], scriptedWrites: [
            .succeed(.openAIAPIKey),
            .fail(.anthropicAPIKey, .status(errSecInteractionNotAllowed)),
            .succeed(.anthropicAPIKey),
            .succeed(.openAIAPIKey),
        ])
        let persistence = SettingsPersistence(defaults: defaults, keychain: keychain, bundle: .main)
        let previous = PersistedSettingsSnapshot(
            preferences: PersistedPreferenceSnapshot(
                serverMode: ServerModeKind.attached.rawValue,
                attachedOrigin: "https://before.example.test",
                bundledPort: ConfigurationStore.defaultBundledPort,
                developmentBinaryOverride: "",
                rustLogLevel: "phoenix_ide=info"
            ),
            secrets: [
                .anthropicAPIKey: .preserveUnloaded,
                .openAIAPIKey: .unloaded,
            ]
        )
        var draft = SettingsDraft.defaults
        draft.mode = .bundled
        draft.attachedOrigin = "https://after.example.test"
        draft.bundledPort = 8420
        draft.developmentBinaryOverride = try bundledExecutableFixture()
        draft.anthropicKey = ""
        draft.openAIKey = "new-openai"

        XCTAssertThrowsError(try persistence.persist(draft: draft, appliedSnapshot: previous))
        XCTAssertEqual(try keychain.read(.anthropicAPIKey), "preserved-anthropic")
        XCTAssertNil(try keychain.read(.openAIAPIKey))
    }

    func testSettingsPersistenceDoesNotPerformFalliblePostWriteKeychainRead() throws {
        let suite = "SettingsPersistence.persist.no-post-read.\(UUID().uuidString)"
        let defaults = UserDefaults(suiteName: suite)!
        defer { defaults.removePersistentDomain(forName: suite) }
        let store = ScriptedSecretStore(scriptedReads: [
            .anthropicAPIKey: [.succeed(nil), .fail(.status(errSecInteractionNotAllowed))],
            .openAIAPIKey: [.succeed(nil), .fail(.status(errSecInteractionNotAllowed))],
        ])
        let persistence = SettingsPersistence(defaults: defaults, keychain: store, bundle: .main)
        var draft = SettingsDraft.defaults
        draft.mode = .attached
        draft.attachedOrigin = "https://phoenix.example.test:8031"

        let result = try persistence.persist(draft: draft)
        XCTAssertEqual(result.persistedSnapshot.preferences.serverMode, ServerModeKind.attached.rawValue)
        XCTAssertEqual(result.persistedSnapshot.secrets[.anthropicAPIKey], .unloaded)
        XCTAssertEqual(result.persistedSnapshot.secrets[.openAIAPIKey], .unloaded)
    }

    func testSettingsPersistenceSurfacesRollbackFailureAsCompoundError() throws {
        let suite = "SettingsPersistence.persist.rollback-compound.\(UUID().uuidString)"
        let defaults = UserDefaults(suiteName: suite)!
        defer { defaults.removePersistentDomain(forName: suite) }
        defaults.set(ServerModeKind.bundled.rawValue, forKey: PreferenceKey.serverMode)
        defaults.set("https://before.example.test", forKey: PreferenceKey.attachedOrigin)
        defaults.set(8420, forKey: PreferenceKey.bundledPort)
        defaults.set(try bundledExecutableFixture(), forKey: PreferenceKey.bundledDevelopmentBinary)
        let failingWriteStore = ScriptedSecretStore(values: [
            .anthropicAPIKey: "old-anthropic",
            .openAIAPIKey: "old-openai",
        ], scriptedWrites: [
            .succeed(.anthropicAPIKey),
            .fail(.openAIAPIKey, .status(errSecInteractionNotAllowed)),
            .fail(.anthropicAPIKey, .status(errSecInteractionNotAllowed)),
            .succeed(.openAIAPIKey),
        ])
        let persistence = SettingsPersistence(defaults: defaults, keychain: failingWriteStore, bundle: .main)
        let snapshot = PersistedSettingsSnapshot(
            preferences: PersistedPreferenceSnapshot(
                serverMode: ServerModeKind.bundled.rawValue,
                attachedOrigin: "https://before.example.test",
                bundledPort: 8420,
                developmentBinaryOverride: try bundledExecutableFixture(),
                rustLogLevel: nil
            ),
            secrets: [
                .anthropicAPIKey: .loaded("old-anthropic"),
                .openAIAPIKey: .loaded("old-openai"),
            ]
        )
        var draft = SettingsDraft.defaults
        draft.mode = .bundled
        draft.attachedOrigin = "https://after.example.test"
        draft.bundledPort = 8420
        draft.developmentBinaryOverride = try bundledExecutableFixture()
        draft.anthropicKey = "new-anthropic"
        draft.openAIKey = "new-openai"

        XCTAssertThrowsError(try persistence.persist(draft: draft, appliedSnapshot: snapshot)) { error in
            guard case .applyFailedWithRollbackFailure(let cause, let rollbackFailure) = error as? SettingsPersistenceError else {
                return XCTFail("expected compound rollback failure, got \(error)")
            }
            XCTAssertEqual(cause as? KeychainError, .status(errSecInteractionNotAllowed))
            let compound = try? XCTUnwrap(rollbackFailure as? RollbackFailure)
            XCTAssertEqual(compound?.errors.count, 1)
            XCTAssertEqual(compound?.errors.first as? KeychainError, .status(errSecInteractionNotAllowed))
        }
    }

    func testSettingsPersistenceReconnectSummaryUsesExplicitPriorAppliedSnapshot() throws {
        let suite = "SettingsPersistence.persist.prior-applied-summary.\(UUID().uuidString)"
        let defaults = UserDefaults(suiteName: suite)!
        defer { defaults.removePersistentDomain(forName: suite) }
        defaults.set(ServerModeKind.attached.rawValue, forKey: PreferenceKey.serverMode)
        defaults.set("https://stale.example.test", forKey: PreferenceKey.attachedOrigin)
        let keychain = ScriptedSecretStore(values: [
            .anthropicAPIKey: "current-secret"
        ])
        let persistence = SettingsPersistence(defaults: defaults, keychain: keychain, bundle: .main)
        let priorAppliedSnapshot = PersistedSettingsSnapshot(
            preferences: PersistedPreferenceSnapshot(
                serverMode: ServerModeKind.attached.rawValue,
                attachedOrigin: "https://current.example.test",
                bundledPort: ConfigurationStore.defaultBundledPort,
                developmentBinaryOverride: "",
                rustLogLevel: "phoenix_ide=info"
            ),
            secrets: [
                .anthropicAPIKey: .loaded("current-secret"),
                .openAIAPIKey: .unloaded,
            ]
        )
        var draft = priorAppliedSnapshot.draft()
        draft.mode = .attached

        let result = try persistence.persist(draft: draft, appliedSnapshot: priorAppliedSnapshot)

        XCTAssertFalse(result.summary.requiresReconnect)
    }

    func testBundledSecretDeletionMarksSummaryWithoutChangingOtherSettings() throws {
        let suite = "SettingsPersistence.persist.bundle-secret-delete-summary.\(UUID().uuidString)"
        let defaults = UserDefaults(suiteName: suite)!
        defer { defaults.removePersistentDomain(forName: suite) }
        let keychain = ScriptedSecretStore(values: [
            .anthropicAPIKey: "old-secret",
            .openAIAPIKey: "unchanged-openai",
        ])
        let persistence = SettingsPersistence(defaults: defaults, keychain: keychain, bundle: .main)
        let previous = PersistedSettingsSnapshot(
            preferences: PersistedPreferenceSnapshot(
                serverMode: ServerModeKind.bundled.rawValue,
                attachedOrigin: ConfigurationStore.defaultAttachedOrigin,
                bundledPort: 8420,
                developmentBinaryOverride: try bundledExecutableFixture(),
                rustLogLevel: "phoenix_ide=info"
            ),
            secrets: [
                .anthropicAPIKey: .loaded("old-secret"),
                .openAIAPIKey: .unloaded,
            ]
        )
        var draft = previous.draft()
        draft.mode = .bundled
        draft.developmentBinaryOverride = try bundledExecutableFixture()
        draft.anthropicKey = ""

        let result = try persistence.persist(draft: draft, appliedSnapshot: previous)

        XCTAssertTrue(result.summary.requiresReconnect)
        XCTAssertEqual(result.summary.deletedSecrets, [.anthropicAPIKey])
        XCTAssertTrue(result.summary.changedBundledSecrets)
        XCTAssertEqual(try keychain.read(.openAIAPIKey), "unchanged-openai")
    }

    func testAttachedPersistSkipsKeychainReadsAndWrites() throws {
        let suite = "SettingsPersistence.persist.attached-skips-keychain.\(UUID().uuidString)"
        let defaults = UserDefaults(suiteName: suite)!
        defer { defaults.removePersistentDomain(forName: suite) }
        defaults.set(ServerModeKind.attached.rawValue, forKey: PreferenceKey.serverMode)
        defaults.set("https://before.example.test", forKey: PreferenceKey.attachedOrigin)
        let keychain = ScriptedSecretStore(
            scriptedReads: [
                .anthropicAPIKey: [.fail(.status(errSecInteractionNotAllowed))],
                .openAIAPIKey: [.fail(.status(errSecInteractionNotAllowed))],
            ],
            scriptedWrites: [
                .fail(.anthropicAPIKey, .status(errSecInteractionNotAllowed))
            ]
        )
        let persistence = SettingsPersistence(defaults: defaults, keychain: keychain, bundle: .main)
        var draft = SettingsDraft.defaults
        draft.mode = .attached
        draft.attachedOrigin = "https://after.example.test"
        draft.anthropicKey = "should-not-touch-keychain"

        let result = try persistence.persist(draft: draft)

        XCTAssertEqual(result.candidate.kind, .attached)
        XCTAssertTrue(result.summary.savedSecrets.isEmpty)
        XCTAssertTrue(result.summary.deletedSecrets.isEmpty)
    }

    func testPersistedSnapshotSkipsKeychainWhenSavedModeIsAttached() throws {
        let suite = "SettingsPersistence.snapshot.attached-skips-keychain.\(UUID().uuidString)"
        let defaults = UserDefaults(suiteName: suite)!
        defer { defaults.removePersistentDomain(forName: suite) }
        defaults.set(ServerModeKind.attached.rawValue, forKey: PreferenceKey.serverMode)
        let keychain = ScriptedSecretStore(
            scriptedReads: [
                .anthropicAPIKey: [.fail(.status(errSecInteractionNotAllowed))],
                .openAIAPIKey: [.fail(.status(errSecInteractionNotAllowed))],
            ]
        )
        let persistence = SettingsPersistence(defaults: defaults, keychain: keychain, bundle: .main)

        let snapshot = try persistence.persistedSnapshot()

        XCTAssertEqual(snapshot.secrets[.anthropicAPIKey], .unloaded)
        XCTAssertEqual(snapshot.secrets[.openAIAPIKey], .unloaded)
    }

    func testReopenDecisionShowsMainWindowOnlyWhenHidden() {
        XCTAssertTrue(ReopenDecision.shouldShowMainWindow(mainWindowIsVisible: false))
        XCTAssertFalse(ReopenDecision.shouldShowMainWindow(mainWindowIsVisible: true))
    }

    func testFirstRunDecisionOpensSettingsOnlyWithoutSavedMode() {
        XCTAssertTrue(FirstRunDecision.shouldOpenSettings(hasSavedModeSelection: false))
        XCTAssertFalse(FirstRunDecision.shouldOpenSettings(hasSavedModeSelection: true))
    }

    func testSidecarPackagingValidationRequiresExactIdentityName() {
        let mismatch = SidecarPackagingValidation.validatePackagedSidecar(
            helperExists: true,
            actualArchitectures: ["arm64"],
            requiredArchitectures: ["arm64"],
            actualSigningIdentity: "Developer ID Application: Other",
            expectedSigning: .identity("Developer ID Application: Phoenix")
        )
        XCTAssertTrue(mismatch.signingMismatch)
    }

    func testSidecarPackagingValidationRequiresHelperArchitecturesAndExpectedSigning() {
        let ok = SidecarPackagingValidation.validatePackagedSidecar(
            helperExists: true,
            actualArchitectures: ["arm64", "x86_64"],
            requiredArchitectures: ["arm64"],
            actualSigningIdentity: "Developer ID Application: Phoenix",
            expectedSigning: .identity("Developer ID Application: Phoenix")
        )
        XCTAssertTrue(ok.helperExists)
        XCTAssertEqual(ok.missingArchitectures, [])
        XCTAssertFalse(ok.signingMismatch)

        let bad = SidecarPackagingValidation.validatePackagedSidecar(
            helperExists: false,
            actualArchitectures: ["arm64"],
            requiredArchitectures: ["arm64", "x86_64"],
            actualSigningIdentity: nil,
            expectedSigning: .adHoc
        )
        XCTAssertFalse(bad.helperExists)
        XCTAssertEqual(bad.missingArchitectures, ["x86_64"])
        XCTAssertTrue(bad.signingMismatch)
    }

    func testDefaultAttachedOriginUsesHTTPForLoopbackProduction() {
        XCTAssertEqual(ConfigurationStore.defaultAttachedOrigin, "http://localhost:8031")
    }

    func testBundledEnvironmentIsLoopbackTLSOffAndPrivate() throws {
        let root = URL(fileURLWithPath: "/tmp/Phoenix Tests")
        let configuration = BundledServerConfiguration(
            origin: try PhoenixOrigin("http://127.0.0.1:8420"),
            executableURL: root.appendingPathComponent("phoenix_ide"),
            runtimeRootURL: root,
            dataDirectoryURL: root.appendingPathComponent(".phoenix-ide"),
            databaseURL: root.appendingPathComponent(".phoenix-ide/phoenix.db"),
            phoenixLogURL: root.appendingPathComponent(".phoenix-ide/phoenix.log"),
            fatalLogURL: root.appendingPathComponent(".phoenix-ide/phoenix-fatal.log"),
            launcherLogURL: root.appendingPathComponent(".phoenix-ide/launcher.log"),
            ownerLockURL: root.appendingPathComponent("owner.lock"),
            rustLogLevel: "phoenix_ide=debug"
        )
        XCTAssertEqual(configuration.publicEnvironment["PHOENIX_BIND_ADDR"], "127.0.0.1")
        XCTAssertNil(configuration.publicEnvironment["HOME"])
        XCTAssertEqual(configuration.publicEnvironment["CODEX_HOME"], "/tmp/Phoenix Tests/.codex")
        XCTAssertEqual(configuration.publicEnvironment["PHOENIX_DATA_DIR"], "/tmp/Phoenix Tests/.phoenix-ide")
        XCTAssertEqual(configuration.publicEnvironment["PHOENIX_STATE_DIR"], "/tmp/Phoenix Tests/.phoenix-ide")
        XCTAssertEqual(configuration.publicEnvironment["PHOENIX_TMP_DIR"], "/tmp/Phoenix Tests/tmp/phoenix-ide")
        XCTAssertEqual(configuration.publicEnvironment["PHOENIX_TLS"], "off")
        XCTAssertEqual(configuration.publicEnvironment["PHOENIX_PORT"], "8420")
        XCTAssertEqual(configuration.publicEnvironment["PHOENIX_DB_PATH"], "/tmp/Phoenix Tests/.phoenix-ide/phoenix.db")
        XCTAssertEqual(configuration.publicEnvironment["PHOENIX_LOG_FILE"], "/tmp/Phoenix Tests/.phoenix-ide/phoenix.log")
        XCTAssertEqual(configuration.publicEnvironment["PHOENIX_FATAL_LOG_FILE"], "/tmp/Phoenix Tests/.phoenix-ide/phoenix-fatal.log")
        XCTAssertEqual(configuration.publicEnvironment["PHOENIX_LOG_STDOUT"], "false")
        XCTAssertNil(configuration.publicEnvironment["ANTHROPIC_API_KEY"])
        XCTAssertNil(configuration.publicEnvironment["PHOENIX_PASSWORD"])
    }

    func testBundledPathsKeepOwnerLockOutsidePhoenixDataDir() throws {
        let bundle = Bundle.main
        let candidate = try ConfigurationStore.loadCandidate(
            kind: .bundled,
            attachedOrigin: ConfigurationStore.defaultAttachedOrigin,
            bundledPort: 8420,
            developmentBinaryOverride: "/bin/sh",
            rustLogLevel: "phoenix_ide=info",
            bundle: bundle
        )
        guard case .bundled(let configuration) = candidate else {
            return XCTFail("Expected bundled configuration")
        }
        XCTAssertEqual(configuration.ownerLockURL.deletingLastPathComponent(), configuration.runtimeRootURL)
        XCTAssertEqual(configuration.dataDirectoryURL.deletingLastPathComponent(), configuration.runtimeRootURL)
        XCTAssertEqual(configuration.launcherLogURL.lastPathComponent, "launcher.log")
        XCTAssertEqual(configuration.phoenixLogURL.lastPathComponent, "phoenix.log")
        XCTAssertEqual(configuration.fatalLogURL.lastPathComponent, "phoenix-fatal.log")
    }

    func testOwnershipDecoderFailsClosedForFutureKind() throws {
        let future = Data(#"{"kind":"future_manager"}"#.utf8)
        let decoded = try JSONDecoder().decode(InstallationOwnership.self, from: future)
        XCTAssertEqual(decoded, .unknown("future_manager"))
        XCTAssertFalse(decoded.grantsManagedAuthority)
        XCTAssertTrue(InstallationOwnership.launchdManaged.grantsManagedAuthority)
        XCTAssertFalse(InstallationOwnership.development.grantsManagedAuthority)
    }

    func testLegacyPlaintextSecretIsDeletedNotMigrated() {
        let suite = "ConfigurationTests.\(UUID().uuidString)"
        let defaults = UserDefaults(suiteName: suite)!
        defer { defaults.removePersistentDomain(forName: suite) }
        defaults.set("secret", forKey: PreferenceKey.legacyAnthropicAPIKey)
        ConfigurationStore.removeLegacyPlaintextSecret(defaults: defaults)
        XCTAssertNil(defaults.object(forKey: PreferenceKey.legacyAnthropicAPIKey))
    }

    func testDeepLinkValidationErrorsExplainWhyNavigationStayedPut() throws {
        let id = try XCTUnwrap(UUID(uuidString: "66a063b4-6a90-49f5-8edc-9ffa67cffcf6"))
        XCTAssertEqual(
            DeepLinkValidationError.conversationMissing(id).localizedDescription,
            "Phoenix could not find conversation 66a063b4-6a90-49f5-8edc-9ffa67cffcf6 at the configured origin."
        )
        XCTAssertEqual(
            DeepLinkValidationError.invalidHTTPStatus(500).localizedDescription,
            "Conversation deep link validation failed with HTTP status 500."
        )
    }

    func testPhoenixURLActionsOpenExistingConversationByUUIDOnly() throws {
        let id = try XCTUnwrap(UUID(uuidString: "66a063b4-6a90-49f5-8edc-9ffa67cffcf6"))
        XCTAssertEqual(
            PhoenixURLAction(url: URL(string: "phoenix://conversation/\(id.uuidString)")!),
            .conversation(.legacyTranscript(id))
        )
        XCTAssertEqual(PhoenixURLAction(url: URL(string: "phoenix://status")!), .status)
        XCTAssertEqual(PhoenixURLAction(url: URL(string: "phoenix://open")!), .open)
        XCTAssertEqual(PhoenixURLAction(url: URL(string: "phoenix://")!), .open)
        XCTAssertNil(PhoenixURLAction(url: URL(string: "phoenix://conversation/not-a-uuid")!))
        XCTAssertNil(PhoenixURLAction(url: URL(string: "phoenix://conversation/\(id)/extra")!))
        XCTAssertNil(PhoenixURLAction(url: URL(string: "phoenix://new?prompt=unsupported")!))
        XCTAssertNil(PhoenixURLAction(url: URL(string: "pa://conversation/\(id)")!))
    }

    func testPhoenixURLActionsDecodeBoundOriginAndMatchOnlyItsServer() throws {
        let id = UUID()
        let prefix = "phoenix://conversation/\(id.uuidString)?origin="
        let action = try XCTUnwrap(PhoenixURLAction(url: XCTUnwrap(URL(string: prefix + "https%3A%2F%2FPhoenix.example.test%3A8031"))))
        guard case .conversation(let target) = action else { return XCTFail("expected a bound conversation") }
        let rightServer = try PhoenixOrigin("https://phoenix.example.test:8031")
        XCTAssertEqual(target, .productConversation(id, origin: rightServer))
        XCTAssertNotNil(QueuedConversationNavigation(target: target, liveOrigin: nil, configuredOrigin: rightServer))
        for wrongServer in ["https://other.example.test:8031", "https://phoenix.example.test", "https://phoenix.example.test:8032", "http://phoenix.example.test:8031"] {
            let wrongOrigin = try PhoenixOrigin(wrongServer)
            XCTAssertNil(QueuedConversationNavigation(target: target, liveOrigin: rightServer, configuredOrigin: wrongOrigin), wrongServer)
        }
        XCTAssertNil(QueuedConversationNavigation(target: target, liveOrigin: rightServer, configuredOrigin: nil))
        XCTAssertEqual(
            PhoenixURLAction(url: try XCTUnwrap(URL(string: prefix + "https%3A%2F%2Fphoenix.example.test%3A443"))),
            .conversation(.productConversation(id, origin: try PhoenixOrigin("https://phoenix.example.test")))
        )
        XCTAssertEqual(
            PhoenixURLAction(url: try XCTUnwrap(URL(string: prefix + "http%3A%2F%2F%5B%3A%3A1%5D%3A8031"))),
            .conversation(.productConversation(id, origin: try PhoenixOrigin("http://[::1]:8031")))
        )
    }

    func testPhoenixURLActionsRejectMalformedBoundLinksWithoutLegacyFallback() throws {
        let id = UUID()
        let prefix = "phoenix://conversation/\(id.uuidString)"
        let validOrigin = "https%3A%2F%2Fphoenix.example.test"
        let invalidQueries = [
            "", "origin", "origin=", "server=\(validOrigin)", "origin=%FF", "origin=%GG",
            "origin=\(validOrigin)&origin=\(validOrigin)", "origin=\(validOrigin)&other=1",
            "origin=\(validOrigin)#", "origin=%20\(validOrigin)", "origin=\(validOrigin)%0A",
            "origin=\(validOrigin)%2F", "origin=\(validOrigin)%2Fpath",
            "origin=\(validOrigin)%3Ffield%3Dvalue", "origin=\(validOrigin)%23fragment",
            "origin=https%3A%2F%2Fuser%3Asecret%40phoenix.example.test", "origin=ftp%3A%2F%2Fphoenix.example.test",
            "origin=https%253A%252F%252Fphoenix.example.test", "origin=https%3A%2F%2F", "origin=%2F%2Fphoenix.example.test",
            "origin=\(validOrigin)%3A", "origin=\(validOrigin)%3A0", "origin=\(validOrigin)%3A65536",
            "origin=\(validOrigin)%3A99999999999999999999", "origin=\(validOrigin)%3A-1", "origin=\(validOrigin)%3Aabc",
            "origin=http%3A%2F%2F%5B%3A%3A%3A%5D",
        ]
        let malformedURLs = invalidQueries.map { "\(prefix)?\($0)" } + [
            "phoenix:/conversation/\(id)?origin=\(validOrigin)",
            "phoenix:///conversation/\(id)?origin=\(validOrigin)",
            "phoenix://?origin=\(validOrigin)",
            "phoenix://#conversation",
            "phoenix://user:secret@conversation/\(id)?origin=\(validOrigin)",
            "phoenix://conversation:443/\(id)?origin=\(validOrigin)",
            "phoenix://conversation:/\(id)?origin=\(validOrigin)",
            "\(prefix)/?origin=\(validOrigin)", "\(prefix)/extra?origin=\(validOrigin)",
            "phoenix://conversation/not-a-uuid?origin=\(validOrigin)",
        ]
        for raw in malformedURLs {
            XCTAssertNil(URL(string: raw).flatMap(PhoenixURLAction.init(url:)), raw)
        }
    }

    func testConfiguredOriginForColdLaunchUsesSavedConnectionMode() throws {
        let suite = "PhoenixTests.\(UUID().uuidString)"
        let defaults = try XCTUnwrap(UserDefaults(suiteName: suite))
        defer { defaults.removePersistentDomain(forName: suite) }
        XCTAssertThrowsError(try ConfigurationStore.configuredOrigin(defaults: defaults))
        defaults.set("https://phoenix.example.test:8031", forKey: PreferenceKey.attachedOrigin)
        defaults.set(ServerModeKind.attached.rawValue, forKey: PreferenceKey.serverMode)
        XCTAssertEqual(try ConfigurationStore.configuredOrigin(defaults: defaults), try ConfigurationStore.load(defaults: defaults).origin)
        defaults.set(ServerModeKind.bundled.rawValue, forKey: PreferenceKey.serverMode)
        defaults.set(8421, forKey: PreferenceKey.bundledPort)
        XCTAssertEqual(try ConfigurationStore.configuredOrigin(defaults: defaults), try PhoenixOrigin("http://127.0.0.1:8421"))
        defaults.set(0, forKey: PreferenceKey.bundledPort)
        XCTAssertThrowsError(try ConfigurationStore.configuredOrigin(defaults: defaults))
    }

    func testAttachedAndBundledModesExposeOnlyTheirOwnConfiguration() throws {
        let attached = ServerMode.attached(AttachedServerConfiguration(origin: try PhoenixOrigin("https://host.test")))
        XCTAssertEqual(attached.kind, .attached)
        XCTAssertEqual(attached.origin.description, "https://host.test")

        let root = URL(fileURLWithPath: "/tmp/phoenix")
        let bundledConfig = BundledServerConfiguration(
            origin: try PhoenixOrigin("http://127.0.0.1:8420"),
            executableURL: root.appendingPathComponent("phoenix_ide"),
            runtimeRootURL: root,
            dataDirectoryURL: root.appendingPathComponent(".phoenix-ide"),
            databaseURL: root.appendingPathComponent(".phoenix-ide/phoenix.db"),
            phoenixLogURL: root.appendingPathComponent(".phoenix-ide/phoenix.log"),
            fatalLogURL: root.appendingPathComponent(".phoenix-ide/phoenix-fatal.log"),
            launcherLogURL: root.appendingPathComponent(".phoenix-ide/launcher.log"),
            ownerLockURL: root.appendingPathComponent("owner.lock"),
            rustLogLevel: "info"
        )
        let bundled = ServerMode.bundled(bundledConfig)
        XCTAssertEqual(bundled.kind, .bundled)
        XCTAssertEqual(bundled.origin.description, "http://127.0.0.1:8420")
    }

    func testDeploymentInfoDecodesOptionalInstanceID() throws {
        let json = Data(#"{"build":{"version":"1.0","git_sha":"abc"},"network":{"bind_address":"127.0.0.1:8420","socket_activated":false,"tls":{"enabled":false,"mode":null}},"instance_id":"123e4567-e89b-12d3-a456-426614174000","local_access":true,"installation_ownership":{"kind":"development"}}"#.utf8)
        let deployment = try JSONDecoder().decode(DeploymentInfo.self, from: json)
        XCTAssertEqual(deployment.instanceID, "123e4567-e89b-12d3-a456-426614174000")
    }
}

@MainActor
final class ServerManagerHelpersTests: XCTestCase {
    func testLogSnapshotOperationOwnership() {
        let current = UUID()
        XCTAssertTrue(logSnapshotBelongsToCurrentOperation(current: current, source: current))
        XCTAssertFalse(logSnapshotBelongsToCurrentOperation(current: current, source: UUID()))
    }

    func testIdentityHTTPStatusClassifiesWrongEndpointSeparatelyFromOutage() {
        XCTAssertEqual(
            classifyServerIdentityError(IdentityHTTPStatusError(statusCode: 404)),
            .wrongService("Phoenix identity endpoint returned HTTP 404.")
        )
        XCTAssertEqual(
            classifyServerIdentityError(IdentityHTTPStatusError(statusCode: 405)),
            .wrongService("Phoenix identity endpoint returned HTTP 405.")
        )
        XCTAssertEqual(
            classifyServerIdentityError(IdentityHTTPStatusError(statusCode: 503)),
            .unavailable("Phoenix identity endpoint returned HTTP 503.")
        )
    }

    func testIdentityClassifierPreservesRedirectedErrors() {
        XCTAssertEqual(
            classifyServerIdentityError(ServerIdentityError.redirected("redirected elsewhere")),
            .redirected("redirected elsewhere")
        )
    }

    func testBundledReconnectQueueSchedulesOneStopAndUsesLatestCandidate() throws {
        let first = ServerMode.attached(AttachedServerConfiguration(origin: try PhoenixOrigin("https://first.example.test")))
        let latest = ServerMode.attached(AttachedServerConfiguration(origin: try PhoenixOrigin("https://latest.example.test")))
        var queue = BundledReconnectQueue()

        XCTAssertTrue(queue.request(.init(candidate: first, forceRestart: false)))
        XCTAssertFalse(queue.request(.init(candidate: latest, forceRestart: true)))
        XCTAssertEqual(queue.takeAfterStop(), .init(candidate: latest, forceRestart: true))
        XCTAssertFalse(queue.stopScheduled)
        XCTAssertNil(queue.latestRequest)
    }

    func testRollingLogWriterKeepsRecentTailWithinBound() throws {
        let directory = URL(fileURLWithPath: NSTemporaryDirectory()).appendingPathComponent(UUID().uuidString, isDirectory: true)
        try FileManager.default.createDirectory(at: directory, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: directory) }
        let url = directory.appendingPathComponent("launcher.log")
        let writer = RollingLogWriter(url: url, maxBytes: 32)
        let handle = try writer.openForAppend()
        try handle.close()

        let reopened = try XCTUnwrap(writer.append(Data("line-one\nline-two\nline-three\nline-four\n".utf8)))
        defer { try? reopened.close() }

        let logged = try String(contentsOf: url, encoding: .utf8)
        XCTAssertEqual(logged, "line-two\nline-three\nline-four\n")
        let size = try XCTUnwrap((try FileManager.default.attributesOfItem(atPath: url.path)[.size] as? NSNumber)?.intValue)
        XCTAssertLessThanOrEqual(size, 32)
    }

    func testRollingLogWriterReopenPreservesExistingBoundedTail() throws {
        let directory = URL(fileURLWithPath: NSTemporaryDirectory()).appendingPathComponent(UUID().uuidString, isDirectory: true)
        try FileManager.default.createDirectory(at: directory, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: directory) }
        let url = directory.appendingPathComponent("launcher.log")
        try Data("old-one\nold-two\nold-three\n".utf8).write(to: url)
        let writer = RollingLogWriter(url: url, maxBytes: 20)

        let handle = try writer.openForAppend()
        try handle.close()

        XCTAssertEqual(try String(contentsOf: url, encoding: .utf8), "old-two\nold-three\n")
    }

    func testRollingLogWriterReadsOnlyBoundedTailOfHugeExistingFile() throws {
        let directory = URL(fileURLWithPath: NSTemporaryDirectory()).appendingPathComponent(UUID().uuidString, isDirectory: true)
        try FileManager.default.createDirectory(at: directory, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: directory) }
        let url = directory.appendingPathComponent("launcher.log")
        let prefix = Data(repeating: 0x41, count: 1_000_000)
        var contents = prefix
        contents.append(Data("\nlast-one\nlast-two\n".utf8))
        try contents.write(to: url)
        let writer = RollingLogWriter(url: url, maxBytes: 24)

        let handle = try writer.openForAppend()
        try handle.close()

        XCTAssertEqual(try String(contentsOf: url, encoding: .utf8), "last-one\nlast-two\n")
        XCTAssertLessThanOrEqual((try Data(contentsOf: url)).count, 24)
    }

    func testRollingLogWriterPreservesWholeRedactedLineWhenItFitsBound() {
        let data = Data(("prefix\n[REDACTED sensitive log line]\nnext\n").utf8)
        let bounded = RollingLogWriter.boundedTail(data, maxBytes: 64)
        let logged = String(decoding: bounded, as: UTF8.self)

        XCTAssertEqual(logged, "prefix\n[REDACTED sensitive log line]\nnext\n")
        XCTAssertFalse(logged.hasPrefix("\n"))
    }

    func testRollingLogWriterHardBoundsOversizedNewlineDelimitedRecord() {
        let oversized = String(repeating: "A", count: 80)
        let data = Data(("keep\n\(oversized)\nnext\n").utf8)

        let bounded = RollingLogWriter.boundedTail(data, maxBytes: 32)
        let logged = String(decoding: bounded, as: UTF8.self)

        XCTAssertEqual(logged, "next\n")
    }

    func testRollingLogWriterHardBoundsOversizedNewlineFreeRecord() {
        let oversized = Data(String(repeating: "B", count: 90).utf8)
        let bounded = RollingLogWriter.boundedTail(oversized, maxBytes: 24)

        XCTAssertEqual(String(decoding: bounded, as: UTF8.self), String(repeating: "B", count: 24))
    }

    func testCertificateClassifierCoversFullCertificateFamily() {
        let codes: [URLError.Code] = [
            .secureConnectionFailed,
            .serverCertificateHasBadDate,
            .serverCertificateUntrusted,
            .serverCertificateHasUnknownRoot,
            .serverCertificateNotYetValid,
            .clientCertificateRejected,
            .clientCertificateRequired,
        ]
        for code in codes {
            XCTAssertTrue(isCertificateURLError(code), "Expected \(code) to be classified as certificate related")
            let classified = classifyServerIdentityError(URLError(code))
            guard case .tls = classified else {
                return XCTFail("Expected tls classification for \(code), got \(classified)")
            }
        }
        XCTAssertFalse(isCertificateURLError(.timedOut))
    }

    func testLogBufferBuffersPartialLinesUntilNewlineAndFlushesOnExit() {
        var buffer = ConnectionLogBuffer(maxLines: 4)
        let redact: (String) -> String = { line in line.replacingOccurrences(of: "secret=abc", with: "secret= [REDACTED]") }

        XCTAssertEqual(buffer.append(Data("first\nsecret=abc".utf8), redact: redact), ["first"])
        XCTAssertEqual(buffer.completeLines, ["first"])
        XCTAssertEqual(buffer.pendingFragment, "secret=abc")

        XCTAssertEqual(buffer.append(Data("\nsecond\nthird".utf8), redact: redact), ["secret= [REDACTED]", "second"])
        XCTAssertEqual(buffer.completeLines, ["first", "secret= [REDACTED]", "second"])
        XCTAssertEqual(buffer.flushPending(redact: redact), "third")
        XCTAssertEqual(buffer.completeLines, ["first", "secret= [REDACTED]", "second", "third"])
        XCTAssertNil(buffer.flushPending(redact: redact))
    }

    func testLogBufferRedactsSensitiveKeySplitAcrossChunks() {
        var buffer = ConnectionLogBuffer(maxLines: 4)
        let redact: (String) -> String = { line in
            let lowercased = line.lowercased()
            guard lowercased.contains("authorization") else { return line }
            if let separator = line.firstIndex(of: ":") {
                return String(line[...separator]) + " [REDACTED]"
            }
            return "[REDACTED sensitive log line]"
        }

        XCTAssertEqual(buffer.append(Data("Authoriz".utf8), redact: redact), [])
        XCTAssertEqual(buffer.pendingFragment, "Authoriz")

        XCTAssertEqual(buffer.append(Data("ation: bearer abc123\n".utf8), redact: redact), ["Authorization: [REDACTED]"])
        XCTAssertEqual(buffer.completeLines, ["Authorization: [REDACTED]"])
        XCTAssertEqual(buffer.pendingFragment, "")
    }

    func testLogBufferRetainsSplitMultibyteUTF8ScalarUntilFramed() {
        var buffer = ConnectionLogBuffer(maxLines: 4)
        let redact: (String) -> String = { $0 }
        let emoji = "🙂"
        let emojiBytes = Array(emoji.utf8)

        XCTAssertEqual(buffer.append(Data([emojiBytes[0], emojiBytes[1]]), redact: redact), [])
        XCTAssertEqual(buffer.pendingFragment, "�")

        XCTAssertEqual(buffer.append(Data([emojiBytes[2], emojiBytes[3], 0x0A]), redact: redact), [emoji])
        XCTAssertEqual(buffer.completeLines, [emoji])
        XCTAssertEqual(buffer.pendingFragment, "")
    }

    func testLogBufferHardBoundsOversizedAndNewlineFreeRecords() {
        var buffer = ConnectionLogBuffer(maxLines: 4, maxRecordBytes: 8)
        let secret = Data("ANTHROPIC_API_KEY=super-secret-without-newline".utf8)

        XCTAssertEqual(buffer.append(secret, redact: { $0 }), [])
        XCTAssertLessThanOrEqual(buffer.pendingBytes.count, 8)
        XCTAssertTrue(buffer.discardingOversizedRecord)
        XCTAssertEqual(buffer.flushPending(redact: { $0 }), ConnectionLogBuffer.oversizedRecordMarker)
        XCTAssertFalse(buffer.completeLines.joined().contains("super-secret"))

        let emitted = buffer.append(Data("123456789-too-long\nnormal\n".utf8), redact: { $0 })
        XCTAssertEqual(emitted, [ConnectionLogBuffer.oversizedRecordMarker, "normal"])
    }

    func testLogBufferPreservesNonUTF8BytesLossilyWithoutDroppingLine() {
        var buffer = ConnectionLogBuffer(maxLines: 4)
        let redact: (String) -> String = { $0 }
        let emitted = buffer.append(Data([0x66, 0x6F, 0x80, 0x6F, 0x0A]), redact: redact)

        XCTAssertEqual(emitted, ["fo�o"])
        XCTAssertEqual(buffer.completeLines, ["fo�o"])
        XCTAssertEqual(buffer.pendingFragment, "")
    }

    func testSidecarLogRecorderPublishesOnlyFramedRecentLines() async {
        let recorder = SidecarLogRecorder()
        let operation = UUID()
        await recorder.reset(operation: operation)

        await recorder.enqueue(Data("alpha\nsecret=abc".utf8), operation: operation)
        let first = await recorder.drain(operation: operation).last
        XCTAssertEqual(first?.recentLines, ["alpha"])
        XCTAssertEqual(String(decoding: first?.logAppend ?? Data(), as: UTF8.self), "alpha\n")

        await recorder.enqueue(Data("\nbeta\n".utf8), operation: operation)
        let second = await recorder.drain(operation: operation).last
        XCTAssertEqual(second?.recentLines, ["alpha", "secret= [REDACTED]", "beta"])
        XCTAssertEqual(String(decoding: second?.logAppend ?? Data(), as: UTF8.self), "secret= [REDACTED]\nbeta\n")

        let eof = await recorder.finishPending(operation: operation)
        XCTAssertNil(eof)
    }

    func testSidecarLogRecorderIgnoresStaleOperationEOF() async {
        let recorder = SidecarLogRecorder()
        let old = UUID()
        let current = UUID()
        await recorder.reset(operation: old)
        await recorder.enqueue(Data("old-partial".utf8), operation: old)
        await recorder.reset(operation: current)
        await recorder.enqueue(Data("new-partial".utf8), operation: current)

        let staleEOF = await recorder.finishPending(operation: old)
        XCTAssertNil(staleEOF)
        let currentEOF = await recorder.finishPending(operation: current)
        XCTAssertEqual(String(decoding: currentEOF?.logAppend ?? Data(), as: UTF8.self), "new-partial\n")
    }

    func testSidecarLogRecorderBoundsIngressAndReportsDroppedChunks() async {
        let recorder = SidecarLogRecorder(maxPendingChunks: 2)
        let operation = UUID()
        await recorder.reset(operation: operation)

        await recorder.enqueue(Data("secret=prefix".utf8), operation: operation)
        await recorder.enqueue(Data("tail-without-boundary".utf8), operation: operation)
        await recorder.enqueue(Data("discarded-tail\nthird\n".utf8), operation: operation)

        let snapshots = await recorder.drain(operation: operation)
        XCTAssertEqual(
            snapshots.map { String(decoding: $0.logAppend, as: UTF8.self) },
            [
                "[Phoenix dropped 1 sidecar log chunk before recording]\n",
                "third\n",
            ]
        )
        XCTAssertEqual(
            snapshots.last?.recentLines,
            ["[Phoenix dropped 1 sidecar log chunk before recording]", "third"]
        )
        XCTAssertFalse(snapshots.map { String(decoding: $0.logAppend, as: UTF8.self) }.joined().contains("tail-without-boundary"))
    }

    func testWebViewNavigationFailureDecisionIgnoresOnlyCanceledLoads() {
        XCTAssertFalse(WebViewNavigationFailureDecision.shouldReport(
            NSError(domain: NSURLErrorDomain, code: NSURLErrorCancelled)
        ))
        XCTAssertTrue(WebViewNavigationFailureDecision.shouldReport(
            NSError(domain: NSURLErrorDomain, code: NSURLErrorCannotConnectToHost)
        ))
        XCTAssertTrue(WebViewNavigationFailureDecision.shouldReport(
            NSError(domain: "PhoenixTests", code: NSURLErrorCancelled)
        ))
    }

    func testDownloadDestinationReservationStateAvoidsConcurrentCollisionsAndReleasesPaths() {
        let directory = URL(fileURLWithPath: "/tmp/downloads", isDirectory: true)
        var state = DownloadDestinationReservationState()
        let first = state.reserveDestination(in: directory, suggestedFilename: "report.pdf") { _ in false }
        let second = state.reserveDestination(in: directory, suggestedFilename: "report.pdf") { _ in false }

        XCTAssertEqual(first.lastPathComponent, "report.pdf")
        XCTAssertEqual(second.lastPathComponent, "report (1).pdf")

        state.release(first)
        let reused = state.reserveDestination(in: directory, suggestedFilename: "report.pdf") { url in
            url.path == second.path
        }
        XCTAssertEqual(reused.lastPathComponent, "report.pdf")
    }

    func testDownloadDestinationReservationStateNormalizesCaseAndUnicode() {
        let directory = URL(fileURLWithPath: "/tmp/downloads", isDirectory: true)
        var state = DownloadDestinationReservationState()
        let first = state.reserveDestination(in: directory, suggestedFilename: "RÉSUMÉ.pdf") { _ in false }
        let second = state.reserveDestination(in: directory, suggestedFilename: "re\u{301}sume\u{301}.pdf") { _ in false }

        XCTAssertEqual(first.lastPathComponent, "RÉSUMÉ.pdf")
        XCTAssertEqual(second.lastPathComponent, "re\u{301}sume\u{301} (1).pdf")

        state.release(first)
        let reused = state.reserveDestination(in: directory, suggestedFilename: "résumé.pdf") { _ in false }
        XCTAssertEqual(reused.lastPathComponent, "résumé.pdf")
    }

    func testDownloadDestinationReservationStateReleasesSupersededReservation() {
        let directory = URL(fileURLWithPath: "/tmp/downloads", isDirectory: true)
        var state = DownloadDestinationReservationState()
        let first = state.reserveDestination(in: directory, suggestedFilename: "report.pdf") { _ in false }
        let second = state.reserveDestination(in: directory, suggestedFilename: "report.pdf") { _ in false }

        state.release(first)
        let reused = state.reserveDestination(in: directory, suggestedFilename: "report.pdf") { url in
            url.path == second.path
        }

        XCTAssertEqual(reused.lastPathComponent, "report.pdf")
    }

    func testExactConnectionOperationInvalidationRejectsSuspendedLaunchResult() {
        var authority = ConnectionOperationAuthority()
        let launchOperation = authority.id

        XCTAssertTrue(authority.invalidate(launchOperation))
        XCTAssertNotEqual(authority.id, launchOperation)
        XCTAssertFalse(authority.invalidate(launchOperation))
    }

    func testExitedLaunchKeepsLogPublicationAuthorityUntilEOFDrainCompletes() {
        var verificationAuthority = ConnectionOperationAuthority()
        let launchOperation = verificationAuthority.id
        let logPublicationOperation: UUID? = launchOperation

        XCTAssertTrue(verificationAuthority.invalidate(launchOperation))
        XCTAssertFalse(logSnapshotBelongsToCurrentOperation(
            current: verificationAuthority.id,
            source: launchOperation
        ))
        XCTAssertTrue(logSnapshotBelongsToCurrentOperation(
            current: logPublicationOperation,
            source: launchOperation
        ))
        XCTAssertFalse(logSnapshotBelongsToCurrentOperation(
            current: logPublicationOperation,
            source: UUID()
        ))
    }

    @MainActor
    func testWebKitStoragePartitionsAttachedAndBundledAuthorityAtIdenticalOrigin() {
        let attachedOrigin = try! PhoenixOrigin("https://phoenix.example.test:8031")
        let otherOrigin = try! PhoenixOrigin("https://phoenix.example.test:8032")
        let attached = WebKitStoragePartition(serverMode: .attached, origin: attachedOrigin)
        let otherAttached = WebKitStoragePartition(serverMode: .attached, origin: otherOrigin)
        let bundled = WebKitStoragePartition(serverMode: .bundled, origin: attachedOrigin)

        XCTAssertNotNil(attached.dataStore.identifier)
        XCTAssertNotEqual(attached.dataStore.identifier, otherAttached.dataStore.identifier)
        XCTAssertEqual(bundled.dataStore.identifier, WebKitStoragePartition.bundledPersistentIdentifier)
        XCTAssertNotEqual(attached.dataStore, bundled.dataStore)
        XCTAssertTrue(attached.dataStore.isPersistent)
        XCTAssertTrue(bundled.dataStore.isPersistent)
    }

    func testConnectionStateFailureVersionSurvivesPreservedStop() {
        let version = VersionInfo(version: "1.2.3", gitSHA: "abc123")
        let failure = FailureState(version: version, message: "Bundled Phoenix did not become ready. Open Connection Status to locate the app-owned log.")
        let state = ConnectionState.failed(failure)

        XCTAssertEqual(state.versionInfo, version)
        XCTAssertEqual(state.failureViewModel?.message, failure.message)
    }

    func testLegacyPlaintextSecretDeletesLegacyPreferenceDomain() {
        let currentSuite = "ConfigurationTests.current.\(UUID().uuidString)"
        let legacySuite = "com.scottopell.pa"
        let current = UserDefaults(suiteName: currentSuite)!
        let legacy = UserDefaults(suiteName: legacySuite)!
        defer {
            current.removePersistentDomain(forName: currentSuite)
            legacy.removeObject(forKey: PreferenceKey.legacyAnthropicAPIKey)
            legacy.synchronize()
        }

        current.set("current-secret", forKey: PreferenceKey.legacyAnthropicAPIKey)
        legacy.set("legacy-secret", forKey: PreferenceKey.legacyAnthropicAPIKey)
        ConfigurationStore.removeLegacyPlaintextSecret(defaults: current)
        XCTAssertNil(current.object(forKey: PreferenceKey.legacyAnthropicAPIKey))
        XCTAssertNil(legacy.object(forKey: PreferenceKey.legacyAnthropicAPIKey))
    }

    func testBundledDeploymentMustMatchExactLaunchInstance() {
        let instanceID = UUID()
        let matching = DeploymentInfo(
            build: BuildInfo(version: "1.2.3", gitSHA: "abc123"),
            network: NetworkInfo(bindAddress: "127.0.0.1:8420", socketActivated: false, tls: TLSInfo(enabled: false, mode: nil)),
            instanceID: instanceID.uuidString,
            localAccess: true,
            installationOwnership: .development
        )
        let mismatched = DeploymentInfo(
            build: matching.build,
            network: matching.network,
            instanceID: UUID().uuidString,
            localAccess: matching.localAccess,
            installationOwnership: matching.installationOwnership
        )

        XCTAssertTrue(deploymentMatchesBundledInstance(matching, instanceID: instanceID))
        XCTAssertFalse(deploymentMatchesBundledInstance(mismatched, instanceID: instanceID))
        XCTAssertFalse(deploymentMatchesBundledInstance(nil, instanceID: instanceID))
        XCTAssertFalse(deploymentMatchesBundledInstance(matching, instanceID: nil))
    }

    func testAttachedModeAcceptsAnyValidDeploymentOwnership() throws {
        let manager = ServerManager(keychain: ScriptedSecretStore())
        let version = VersionInfo(version: "1.2.3", gitSHA: "abc123")
        let attached = ServerMode.attached(AttachedServerConfiguration(origin: try PhoenixOrigin("http://localhost:8031")))
        let ownerships: [InstallationOwnership] = [
            .launchdManaged,
            .systemdManaged,
            .bareSupervisorManaged,
            .development,
            .unmanaged("no activation evidence"),
            .ambiguous("conflicting evidence"),
            .unsupported("linux"),
            .unknown("future_managed_kind"),
        ]
        for ownership in ownerships {
            let deployment = DeploymentInfo(
                build: BuildInfo(version: version.version, gitSHA: version.gitSHA),
                network: NetworkInfo(bindAddress: "127.0.0.1:8031", socketActivated: false, tls: TLSInfo(enabled: false, mode: nil)),
                instanceID: nil,
                localAccess: true,
                installationOwnership: ownership
            )
            XCTAssertNil(manager.deploymentViolation(deployment, for: attached, version: version), "\(ownership) should be accepted in attached mode")
        }
    }

    func testConnectionReapplyUsesCurrentConfiguredWebOriginNotBindAddress() throws {
        let candidate = ServerMode.attached(AttachedServerConfiguration(origin: try PhoenixOrigin("https://phoenix.example.test:8031")))
        let version = VersionInfo(version: "1.2.3", gitSHA: "abc123")
        let deployment = DeploymentInfo(
            build: BuildInfo(version: version.version, gitSHA: version.gitSHA),
            network: NetworkInfo(bindAddress: "0.0.0.0:8031", socketActivated: false, tls: TLSInfo(enabled: true, mode: nil)),
            instanceID: nil,
            localAccess: false,
            installationOwnership: .launchdManaged
        )

        XCTAssertFalse(ConnectionReapplyDecision.evaluate(currentMode: candidate, currentState: .ready(version, deployment), candidate: candidate, intent: .applySettings).requiresReconnect)
    }

    func testServerReconnectRequestForcesRestartWhenBundledSecretsChange() throws {
        let bundled = ServerMode.bundled(BundledServerConfiguration(
            origin: try PhoenixOrigin("http://127.0.0.1:8420"),
            executableURL: URL(fileURLWithPath: "/bin/sh"),
            runtimeRootURL: URL(fileURLWithPath: "/tmp/runtime", isDirectory: true),
            dataDirectoryURL: URL(fileURLWithPath: "/tmp/runtime/.phoenix-ide", isDirectory: true),
            databaseURL: URL(fileURLWithPath: "/tmp/runtime/.phoenix-ide/phoenix.db"),
            phoenixLogURL: URL(fileURLWithPath: "/tmp/runtime/.phoenix-ide/phoenix.log"),
            fatalLogURL: URL(fileURLWithPath: "/tmp/runtime/.phoenix-ide/phoenix-fatal.log"),
            launcherLogURL: URL(fileURLWithPath: "/tmp/runtime/.phoenix-ide/launcher.log"),
            ownerLockURL: URL(fileURLWithPath: "/tmp/runtime/owner.lock"),
            rustLogLevel: "phoenix_ide=info"
        ))
        let summary = SettingsPersistenceSummary(requiresReconnect: false, savedSecrets: [.anthropicAPIKey], deletedSecrets: [])
        let bundledRequest = ServerReconnectRequest.evaluate(
            currentMode: bundled,
            currentState: .ready(
                VersionInfo(version: "1.0.0", gitSHA: "abc123"),
                DeploymentInfo(
                    build: BuildInfo(version: "1.0.0", gitSHA: "abc123"),
                    network: NetworkInfo(bindAddress: "127.0.0.1:8420", socketActivated: false, tls: TLSInfo(enabled: false, mode: nil)),
                    instanceID: UUID().uuidString,
                    localAccess: true,
                    installationOwnership: .development
                )
            ),
            candidate: bundled,
            changedBundledSecrets: summary.changedBundledSecrets
        )

        XCTAssertTrue(bundledRequest.requiresReconnect)
        XCTAssertTrue(bundledRequest.forceRestart)

        let attachedRequest = ServerReconnectRequest.evaluate(
            currentMode: .attached(AttachedServerConfiguration(origin: try PhoenixOrigin("https://phoenix.example.test"))),
            currentState: .ready(
                VersionInfo(version: "1.0.0", gitSHA: "abc123"),
                DeploymentInfo(
                    build: BuildInfo(version: "1.0.0", gitSHA: "abc123"),
                    network: NetworkInfo(bindAddress: "phoenix.example.test:443", socketActivated: false, tls: TLSInfo(enabled: true, mode: nil)),
                    instanceID: nil,
                    localAccess: false,
                    installationOwnership: .launchdManaged
                )
            ),
            candidate: .attached(AttachedServerConfiguration(origin: try PhoenixOrigin("https://phoenix.example.test"))),
            changedBundledSecrets: summary.changedBundledSecrets
        )
        XCTAssertFalse(attachedRequest.requiresReconnect)
        XCTAssertFalse(attachedRequest.forceRestart)

        let unchangedBundledRequest = ServerReconnectRequest.evaluate(
            currentMode: bundled,
            currentState: .ready(
                VersionInfo(version: "1.0.0", gitSHA: "abc123"),
                DeploymentInfo(
                    build: BuildInfo(version: "1.0.0", gitSHA: "abc123"),
                    network: NetworkInfo(bindAddress: "127.0.0.1:8420", socketActivated: false, tls: TLSInfo(enabled: false, mode: nil)),
                    instanceID: UUID().uuidString,
                    localAccess: true,
                    installationOwnership: .development
                )
            ),
            candidate: bundled,
            changedBundledSecrets: false
        )
        XCTAssertFalse(unchangedBundledRequest.forceRestart)
    }

    func testSettingsFeedbackAtomicallyReplacesOppositeOutcome() {
        let summary = SettingsPersistenceSummary(requiresReconnect: false, savedSecrets: [], deletedSecrets: [.openAIAPIKey])
        let success = SettingsFeedback.success(summary: summary)
        let failure = SettingsFeedback.failure(ConfigurationError.missingModeSelection)

        XCTAssertEqual(success.statusMessage, "Deleted cleared provider secrets from Keychain. Saved settings already match the saved configuration.")
        XCTAssertNil(success.errorMessage)
        XCTAssertNil(failure.statusMessage)
        XCTAssertNotNil(failure.errorMessage)
    }

    func testDeepLinkAuthDecisionKeepsQueuedConversationOnlyAcrossAuthenticationStop() {
        XCTAssertTrue(DeepLinkAuthDecision.shouldKeepQueuedConversationOnDeploymentAuthenticationStop(
            pendingConversationID: UUID(),
            stopWasForTransition: false
        ))
        XCTAssertFalse(DeepLinkAuthDecision.shouldKeepQueuedConversationOnDeploymentAuthenticationStop(
            pendingConversationID: UUID(),
            stopWasForTransition: true
        ))
        XCTAssertFalse(DeepLinkAuthDecision.shouldKeepQueuedConversationOnDeploymentAuthenticationStop(
            pendingConversationID: nil,
            stopWasForTransition: false
        ))
    }

    func testBundledOwnerLeaseRemainsHeldByInheritedChildDescriptor() throws {
        let root = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString, isDirectory: true)
        try FileManager.default.createDirectory(at: root, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: root) }
        let lockURL = root.appendingPathComponent("owner.lock")

        let owner = try BundledOwnerLease.acquire(lockURL, ownerPID: 4242)
        _ = try XCTUnwrap(owner.childStandardInput())
        var childPID: pid_t = 0
        var actions: posix_spawn_file_actions_t?
        XCTAssertEqual(posix_spawn_file_actions_init(&actions), 0)
        XCTAssertEqual(posix_spawn_file_actions_adddup2(&actions, owner.descriptor!, STDIN_FILENO), 0)
        defer { posix_spawn_file_actions_destroy(&actions) }
        let executable = "/bin/sleep"
        let arguments = ["sleep", "0.2"]
        let spawnResult = arguments.withCStringArray { argv in
            posix_spawn(&childPID, executable, &actions, nil, argv, environ)
        }
        XCTAssertEqual(spawnResult, 0)
        XCTAssertGreaterThan(childPID, 0)

        owner.closeLauncherReferenceWithoutUnlock()
        XCTAssertThrowsError(try BundledOwnerLease.acquire(lockURL))

        var status: Int32 = 0
        XCTAssertEqual(waitpid(childPID, &status, 0), childPID)
        let replacement = try BundledOwnerLease.acquire(lockURL)
        replacement.release()
    }

    func testBundledOwnerLeaseNormalReleaseAllowsNextOwner() throws {
        let root = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString, isDirectory: true)
        try FileManager.default.createDirectory(at: root, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: root) }
        let lockURL = root.appendingPathComponent("owner.lock")

        let owner = try BundledOwnerLease.acquire(lockURL)
        owner.release()
        let replacement = try BundledOwnerLease.acquire(lockURL)
        replacement.release()
    }

    func testBundledReconnectQueueCanBeCancelled() throws {
        let candidate = ServerMode.attached(AttachedServerConfiguration(origin: try PhoenixOrigin("https://phoenix.example.test:8031")))
        var queue = BundledReconnectQueue()
        XCTAssertTrue(queue.request(.init(candidate: candidate, forceRestart: false)))

        queue.cancel()

        XCTAssertFalse(queue.stopScheduled)
        XCTAssertNil(queue.latestRequest)
        XCTAssertNil(queue.takeAfterStop())
    }

    func testDeepLinkValidationOutcomeRetainsQueuedConversationAcrossAuthenticationChallenge() {
        XCTAssertEqual(
            DeepLinkValidationOutcome.evaluate(.authenticationRequired),
            DeepLinkValidationOutcome(
                shouldClearAuthenticationGate: true,
                shouldRetainPendingConversation: true,
                shouldReenterAuthentication: true
            )
        )
        XCTAssertEqual(
            DeepLinkValidationOutcome.evaluate(.invalidHTTPStatus(401)),
            DeepLinkValidationOutcome(
                shouldClearAuthenticationGate: true,
                shouldRetainPendingConversation: true,
                shouldReenterAuthentication: true
            )
        )
        XCTAssertEqual(
            DeepLinkValidationOutcome.evaluate(.invalidHTTPStatus(500)),
            DeepLinkValidationOutcome(
                shouldClearAuthenticationGate: false,
                shouldRetainPendingConversation: false,
                shouldReenterAuthentication: false
            )
        )
    }

    func testBrowserOwnedSurfacesCloseWheneverConnectionStopsDisplayingWebView() {
        XCTAssertTrue(BrowserSurfaceOwnershipDecision.shouldCloseOwnedSurfaces(
            hasBrowserOperation: true,
            stateCanDisplayWebView: false
        ))
        XCTAssertFalse(BrowserSurfaceOwnershipDecision.shouldCloseOwnedSurfaces(
            hasBrowserOperation: true,
            stateCanDisplayWebView: true
        ))
        XCTAssertFalse(BrowserSurfaceOwnershipDecision.shouldCloseOwnedSurfaces(
            hasBrowserOperation: false,
            stateCanDisplayWebView: false
        ))
    }

    func testQueuedDeepLinkAuthorityBindsLegacyLinkToItsFirstSelectedOrigin() throws {
        let first = try PhoenixOrigin("https://first.example.test")
        let second = try PhoenixOrigin("https://second.example.test")
        var queued = try XCTUnwrap(QueuedConversationNavigation(target: .legacyTranscript(UUID()), liveOrigin: nil, configuredOrigin: nil))
        XCTAssertNil(queued.validationOrigin(liveOrigin: first, configuredOrigin: nil, authenticatedPage: first.url))
        XCTAssertTrue(queued.reconcile(liveOrigin: first, configuredOrigin: nil))
        XCTAssertEqual(queued.validationOrigin(liveOrigin: first, configuredOrigin: nil, authenticatedPage: first.url), first)
        XCTAssertTrue(queued.reconcile(liveOrigin: first, configuredOrigin: nil))
        XCTAssertFalse(queued.reconcile(liveOrigin: second, configuredOrigin: nil))
        XCTAssertNil(queued.validationOrigin(liveOrigin: second, configuredOrigin: nil, authenticatedPage: second.url))
    }

    func testDeploymentBridgeResponseRequiresExactFinalOrigin() throws {
        let origin = try PhoenixOrigin("https://phoenix.example.test")
        XCTAssertTrue(DeploymentBridgeResponseDecision.accepts(
            responseURL: "https://phoenix.example.test/api/deployment",
            expectedOrigin: origin
        ))
        XCTAssertTrue(DeploymentBridgeResponseDecision.accepts(
            responseURL: "https://phoenix.example.test:443/api/deployment",
            expectedOrigin: origin
        ))
        XCTAssertFalse(DeploymentBridgeResponseDecision.accepts(
            responseURL: "https://evil.example.test/api/deployment",
            expectedOrigin: origin
        ))
        XCTAssertFalse(DeploymentBridgeResponseDecision.accepts(responseURL: nil, expectedOrigin: origin))
    }

    func testQueuedDeepLinkValidationRejectsStaleResultsEvenForSameUUID() throws {
        let id = UUID()
        let origin = try PhoenixOrigin("https://phoenix.example.test:8031")
        let target = ConversationDeepLink.productConversation(id, origin: origin)
        let first = try XCTUnwrap(QueuedConversationNavigation(target: target, liveOrigin: origin, configuredOrigin: origin))
        let latest = try XCTUnwrap(QueuedConversationNavigation(target: target, liveOrigin: origin, configuredOrigin: origin))
        XCTAssertFalse(first.isCurrent(latest))
        XCTAssertTrue(latest.isCurrent(latest))
        XCTAssertFalse(latest.isCurrent(nil))
    }

    func testBoundDeepLinkWaitsForLiveConnectionAndDropsOnConfigurationChange() throws {
        let old = try PhoenixOrigin("https://old.example.test")
        let saved = try PhoenixOrigin("https://new.example.test")
        let target = ConversationDeepLink.productConversation(UUID(), origin: saved)
        var queued = try XCTUnwrap(QueuedConversationNavigation(target: target, liveOrigin: old, configuredOrigin: saved))
        XCTAssertTrue(queued.reconcile(liveOrigin: old, configuredOrigin: saved))
        XCTAssertNil(queued.validationOrigin(liveOrigin: old, configuredOrigin: saved, authenticatedPage: old.url))
        XCTAssertNil(queued.validationOrigin(liveOrigin: saved, configuredOrigin: saved, authenticatedPage: old.url))
        XCTAssertNil(queued.validationOrigin(liveOrigin: saved, configuredOrigin: saved, authenticatedPage: nil))
        XCTAssertEqual(queued.validationOrigin(liveOrigin: saved, configuredOrigin: saved, authenticatedPage: saved.url), saved)
        // A settings save can invalidate the request before the live connection changes.
        XCTAssertNil(queued.validationOrigin(liveOrigin: saved, configuredOrigin: old, authenticatedPage: saved.url))
        XCTAssertFalse(queued.reconcile(liveOrigin: saved, configuredOrigin: old))
    }

    func testConnectionReapplySkipsOnlyHealthyMatchingConnection() throws {
        let candidate = ServerMode.attached(AttachedServerConfiguration(origin: try PhoenixOrigin("https://phoenix.example.test:8031")))
        let version = VersionInfo(version: "1.2.3", gitSHA: "abc123")
        let healthyDeployment = DeploymentInfo(
            build: BuildInfo(version: version.version, gitSHA: version.gitSHA),
            network: NetworkInfo(bindAddress: "phoenix.example.test:8031", socketActivated: false, tls: TLSInfo(enabled: true, mode: nil)),
            instanceID: nil,
            localAccess: false,
            installationOwnership: .launchdManaged
        )
        let wrongOriginDeployment = DeploymentInfo(
            build: healthyDeployment.build,
            network: NetworkInfo(bindAddress: "other.example.test:8031", socketActivated: false, tls: TLSInfo(enabled: true, mode: nil)),
            instanceID: nil,
            localAccess: false,
            installationOwnership: .launchdManaged
        )

        XCTAssertFalse(ConnectionReapplyDecision.evaluate(currentMode: candidate, currentState: .ready(version, healthyDeployment), candidate: candidate, intent: .applySettings).requiresReconnect)
        XCTAssertFalse(ConnectionReapplyDecision.evaluate(currentMode: candidate, currentState: .ready(version, wrongOriginDeployment), candidate: candidate, intent: .applySettings).requiresReconnect)
        XCTAssertTrue(ConnectionReapplyDecision.evaluate(currentMode: candidate, currentState: .unavailable(FailureState(version: version, message: "offline")), candidate: candidate, intent: .applySettings).requiresReconnect)
        XCTAssertTrue(ConnectionReapplyDecision.evaluate(currentMode: nil, currentState: .stopped, candidate: candidate, intent: .applySettings).requiresReconnect)
        XCTAssertTrue(ConnectionReapplyDecision.evaluate(currentMode: candidate, currentState: .ready(version, healthyDeployment), candidate: candidate, intent: .statusReconnect).requiresReconnect)
    }

    func testSidecarLaunchEnvironmentAugmentsFinderPathWithoutDuplicates() {
        XCTAssertEqual(
            SidecarLaunchEnvironment.executableSearchPath(inherited: "/usr/bin:/bin"),
            "/usr/bin:/bin:/opt/homebrew/bin:/usr/local/bin:/usr/sbin:/sbin"
        )
        XCTAssertEqual(
            SidecarLaunchEnvironment.executableSearchPath(inherited: "/opt/homebrew/bin:/usr/bin:/bin"),
            "/opt/homebrew/bin:/usr/bin:/bin:/usr/local/bin:/usr/sbin:/sbin"
        )
    }

    func testSidecarLaunchEnvironmentPreservesRealUserHomeAndSafeSessionVars() {
        let environment = SidecarLaunchEnvironment.build(
            inherited: [
                "PATH": "/usr/bin",
                "TMPDIR": "/tmp/test",
                "LANG": "en_US.UTF-8",
                "HOME": "/Users/public",
                "SHELL": "/bin/zsh",
                "USER": "scott",
                "LOGNAME": "scott",
                "SSH_AUTH_SOCK": "/tmp/ssh.sock",
                "XDG_CONFIG_HOME": "/Users/public/.xdg",
                "LLM_API_KEY_HELPER": "/usr/local/bin/dd-helper",
                "LLM_API_KEY_HELPER_TTL_MS": "3600000",
                "ANTHROPIC_BASE_URL": "https://gateway.example.test/anthropic",
                "OPENAI_BASE_URL": "https://gateway.example.test/openai",
                "OPENAI_RESPONSES_BASE_URL": "https://gateway.example.test/responses",
                "OPENAI_CHAT_COMPLETIONS_BASE_URL": "https://gateway.example.test/chat",
                "LLM_CUSTOM_HEADERS": "X-Gateway-Key: gw-secret-1\\nX-Team: core",
                "LLM_REQUEST_TAGS": "env=dev,team=ide",
                "LLM_AUTH_HEADER": "bearer",
                "PHOENIX_LLM_MODELS": "[{\"id\":\"custom\"}]",
                "PHOENIX_LLM_REQUEST_MODELS": "{\"claude\":\"custom\"}",
                "DEFAULT_MODEL": "claude-sonnet-5-5",
                "SECRET_TOKEN": "nope",
            ],
            userHome: URL(fileURLWithPath: "/Users/public"),
            instanceID: UUID(uuidString: "123E4567-E89B-12D3-A456-426614174000")!,
            publicEnvironment: ["PHOENIX_DATA_DIR": "/private/phoenix-home/.phoenix-ide"],
            sidecarSecrets: ["ANTHROPIC_API_KEY": "secret"]
        )

        XCTAssertEqual(environment["HOME"], "/Users/public")
        XCTAssertEqual(environment["SHELL"], "/bin/zsh")
        XCTAssertEqual(environment["USER"], "scott")
        XCTAssertEqual(environment["LOGNAME"], "scott")
        XCTAssertEqual(environment["SSH_AUTH_SOCK"], "/tmp/ssh.sock")
        XCTAssertEqual(environment["XDG_CONFIG_HOME"], "/Users/public/.xdg")
        XCTAssertEqual(environment["LLM_API_KEY_HELPER"], "/usr/local/bin/dd-helper")
        XCTAssertEqual(environment["LLM_API_KEY_HELPER_TTL_MS"], "3600000")
        XCTAssertEqual(environment["ANTHROPIC_BASE_URL"], "https://gateway.example.test/anthropic")
        XCTAssertEqual(environment["OPENAI_BASE_URL"], "https://gateway.example.test/openai")
        XCTAssertEqual(environment["OPENAI_RESPONSES_BASE_URL"], "https://gateway.example.test/responses")
        XCTAssertEqual(environment["OPENAI_CHAT_COMPLETIONS_BASE_URL"], "https://gateway.example.test/chat")
        XCTAssertEqual(environment["LLM_CUSTOM_HEADERS"], "X-Gateway-Key: gw-secret-1\\nX-Team: core")
        XCTAssertEqual(environment["LLM_REQUEST_TAGS"], "env=dev,team=ide")
        XCTAssertEqual(environment["LLM_AUTH_HEADER"], "bearer")
        XCTAssertEqual(environment["PHOENIX_LLM_MODELS"], "[{\"id\":\"custom\"}]")
        XCTAssertEqual(environment["PHOENIX_LLM_REQUEST_MODELS"], "{\"claude\":\"custom\"}")
        XCTAssertEqual(environment["DEFAULT_MODEL"], "claude-sonnet-5-5")
        XCTAssertNil(environment["SECRET_TOKEN"])
        XCTAssertEqual(environment["ANTHROPIC_API_KEY"], "secret")

        let redactedValues = SidecarLaunchEnvironment.sensitiveValuesForRedaction(
            environment: environment,
            sidecarSecrets: ["ANTHROPIC_API_KEY": "secret"]
        )
        XCTAssertTrue(redactedValues.contains("secret"))
        XCTAssertTrue(redactedValues.contains("gw-secret-1"))
        XCTAssertTrue(redactedValues.contains("core"))
    }

    func testDeepLinkValidationAndNavigationUseTheRightIDNamespace() throws {
        let id = try XCTUnwrap(UUID(uuidString: "66a063b4-6a90-49f5-8edc-9ffa67cffcf6"))
        let uuid = id.uuidString.lowercased()
        let origin = try PhoenixOrigin("https://phoenix.example.test:8031")
        let legacy = ConversationDeepLink.legacyTranscript(id)
        let product = ConversationDeepLink.productConversation(id, origin: origin)
        let cases = [
            (legacy, "/api/conversations/\(uuid)/route", "/c/\(uuid)?source_transcript=\(uuid)", "id", "product_conversation_id"),
            (product, "/api/product-conversations/\(uuid)?message_limit=1", "/c/\(uuid)", "product_conversation_id", "transcript_row_id"),
        ]
        for (target, validationPath, navigationPath, idField, otherField) in cases {
            let routeURL = target.validationURL(at: origin).absoluteString
            XCTAssertEqual(routeURL, origin.description + validationPath)
            XCTAssertEqual(target.navigationURL(at: origin).absoluteString, origin.description + navigationPath)
            func response(_ body: [String: Any], finalURL: String) -> [String: Any] {
                ["status": 200, "body": body, "finalURL": finalURL]
            }
            let wrongID = UUID().uuidString.lowercased()
            let body = [idField: uuid, otherField: wrongID]
            XCTAssertNoThrow(try target.validateResponse(response(body, finalURL: routeURL), at: origin))
            XCTAssertThrowsError(try target.validateResponse(response([idField: wrongID, otherField: uuid], finalURL: routeURL), at: origin))
            XCTAssertThrowsError(try target.validateResponse(response([otherField: uuid], finalURL: routeURL), at: origin))
            XCTAssertThrowsError(try target.validateResponse(response(body, finalURL: "https://other.example.test" + validationPath), at: origin))
        }
    }

    func testLoopbackAddressPolicyAllowsAllLoopbackOrigins() {
        XCTAssertTrue(LoopbackAddressPolicy.allowsCleartextAttachedOrigin(host: "localhost"))
        XCTAssertTrue(LoopbackAddressPolicy.allowsCleartextAttachedOrigin(host: "127.0.0.1"))
        XCTAssertTrue(LoopbackAddressPolicy.allowsCleartextAttachedOrigin(host: "127.99.4.5"))
        XCTAssertTrue(LoopbackAddressPolicy.allowsCleartextAttachedOrigin(host: "::1"))
        XCTAssertFalse(LoopbackAddressPolicy.allowsCleartextAttachedOrigin(host: "128.0.0.1"))
        XCTAssertFalse(LoopbackAddressPolicy.allowsCleartextAttachedOrigin(host: "example.com"))
    }

    func testLoopbackAddressPolicyAcceptsBundledBindAddressesByParsedHost() {
        XCTAssertTrue(LoopbackAddressPolicy.bundledBindAddressIsLoopback("127.0.0.2:8420"))
        XCTAssertTrue(LoopbackAddressPolicy.bundledBindAddressIsLoopback("[::1]:8420"))
        XCTAssertFalse(LoopbackAddressPolicy.bundledBindAddressIsLoopback("192.168.1.10:8420"))
    }

    func testUserConfigTomlParsesSlackFencedSmartQuotedSnippetAndRoundTrips() throws {
        let slackPaste = """
        ```toml
        [llm]
        api_key_helper = “ddtool auth token --scope ai”
        api_key_helper_ttl_ms = 3_600_000
        auth_header = “bearer”
        default_model = “google/gemini-4-neon”
        anthropic_base_url = “https://gateway.example.test/anthropic/v1/messages”
        openai_chat_completions_base_url = “https://gateway.example.test/openai/v1/chat/completions”

        [llm.custom_headers]
        X-Org = “eng”

        [llm.request_tags]
        team = “ide”

        [llm.request_models.openai_chat_completions]
        “google/gemini-4-neon” = “google/gemini-4-neon”
        ```
        """

        let parsed = try UserConfigTomlParser.parseSnippet(slackPaste)
        XCTAssertEqual(parsed.llm.apiKeyHelper, "ddtool auth token --scope ai")
        XCTAssertEqual(parsed.llm.apiKeyHelperTTLMs, 3_600_000)
        XCTAssertEqual(parsed.llm.authHeader, .bearer)
        XCTAssertEqual(parsed.llm.defaultModel, "google/gemini-4-neon")
        XCTAssertEqual(parsed.llm.anthropicBaseURL, "https://gateway.example.test/anthropic/v1/messages")
        XCTAssertEqual(parsed.llm.openaiChatCompletionsBaseURL, "https://gateway.example.test/openai/v1/chat/completions")
        XCTAssertEqual(parsed.llm.customHeaders, ["X-Org": "eng"])
        XCTAssertEqual(parsed.llm.requestTags, ["team": "ide"])
        XCTAssertEqual(parsed.llm.requestModels["openai_chat_completions"]?["google/gemini-4-neon"], "google/gemini-4-neon")
        XCTAssertTrue(parsed.warnings.isEmpty)

        let serialized = UserConfigTomlParser.serializeLLMBlock(parsed.llm)
        let reparsed = try UserConfigTomlParser.parseSnippet(serialized)
        XCTAssertEqual(reparsed.llm, parsed.llm)
    }

    func testUserConfigTomlAcceptsBareLLMKeysAndInlineTablesAndWarnsOnPathlessURL() throws {
        let snippet = """
        api_key_helper = "my-helper"
        openai_chat_completions_base_url = "https://gateway.example.test"
        custom_headers = { X-Team = "core", "X-Env" = "dev" }
        request_tags = { service = "phoenix" }
        """
        let parsed = try UserConfigTomlParser.parseSnippet(snippet)
        XCTAssertEqual(parsed.llm.apiKeyHelper, "my-helper")
        XCTAssertEqual(parsed.llm.customHeaders, ["X-Team": "core", "X-Env": "dev"])
        XCTAssertEqual(parsed.llm.requestTags, ["service": "phoenix"])
        XCTAssertEqual(parsed.warnings.count, 1)
    }

    func testUserConfigTomlRejectsStaticAPIKeysUnknownFieldsAndInvalidValues() {
        XCTAssertThrowsError(try UserConfigTomlParser.parseSnippet("[llm]\nanthropic_api_key = \"sk-ant\"")) { error in
            XCTAssertEqual(error as? UserConfigTomlError, .staticAPIKeyNotAllowed("anthropic_api_key"))
        }
        XCTAssertThrowsError(try UserConfigTomlParser.parseSnippet("[llm]\nopenai_api_key = \"sk-123\"")) { error in
            XCTAssertEqual(error as? UserConfigTomlError, .staticAPIKeyNotAllowed("openai_api_key"))
        }
        XCTAssertThrowsError(try UserConfigTomlParser.parseSnippet("[llm]\nbogus = \"x\""))
        XCTAssertThrowsError(try UserConfigTomlParser.parseSnippet("[llm]\nauth_header = \"basic\""))
        XCTAssertThrowsError(try UserConfigTomlParser.parseSnippet("[llm]\napi_key_helper_ttl_ms = 0"))
        XCTAssertThrowsError(try UserConfigTomlParser.parseSnippet("[llm]\nanthropic_base_url = \"not-a-url\""))
        XCTAssertThrowsError(try UserConfigTomlParser.parseSnippet("version = 2\n[llm]\napi_key_helper = \"x\""))
    }

    func testUserConfigStoreMergePreservesAgentsTiersAndExistingModels() throws {
        let existing = """
        version = 1

        [llm]
        api_key_helper = "old-helper"

        [[models]]
        id = "custom-model"
        backend = "openai_chat_completions"
        description = "Kept"
        context_window = 1000
        max_output_tokens = 100
        recommended = false
        supports_tool_search = false

        [agents.reviewer]
        description = "Review"
        instructions = "Find bugs"
        """
        let updated = UserLLMConfig(
            apiKeyHelper: "new-helper",
            authHeader: .bearer,
            openaiChatCompletionsBaseURL: "https://gw.example.test/v1/chat/completions"
        )
        let merged = UserConfigStore.mergeDocument(existing: existing, llm: updated)
        XCTAssertTrue(merged.contains("version = 1"))
        XCTAssertTrue(merged.contains("api_key_helper = \"new-helper\""))
        XCTAssertFalse(merged.contains("old-helper"))
        XCTAssertTrue(merged.contains("id = \"custom-model\""))
        XCTAssertTrue(merged.contains("[agents.reviewer]"))

        let tempDir = URL(fileURLWithPath: NSTemporaryDirectory()).appendingPathComponent(UUID().uuidString, isDirectory: true)
        defer { try? FileManager.default.removeItem(at: tempDir) }
        let fileURL = tempDir.appendingPathComponent("phoenix-ide/config.toml")
        try UserConfigStore.mergeAndWrite(llm: updated, to: fileURL)
        let loaded = try UserConfigStore.loadExistingLLMConfig(at: fileURL)
        XCTAssertEqual(loaded, updated)
    }

    func testLoginShellPathResolverExtractsSentinelMergesAndResolvesCommands() {
        let noisy = "Welcome to zsh!\n__PHOENIX_PATH_BEGIN__/opt/datadog/bin:/Users/test/.local/bin:/usr/bin__PHOENIX_PATH_END__\nbye\n"
        XCTAssertEqual(
            LoginShellPathResolver.extractSentinelPath(from: noisy),
            "/opt/datadog/bin:/Users/test/.local/bin:/usr/bin"
        )

        let merged = LoginShellPathResolver.mergedSearchPath(
            loginShellPath: "/opt/datadog/bin:/usr/bin",
            inheritedPath: "/usr/bin:/custom/bin",
            userHome: URL(fileURLWithPath: "/Users/test")
        )
        XCTAssertTrue(merged.hasPrefix("/opt/datadog/bin:/usr/bin:/custom/bin:/Users/test/.local/bin"))
        XCTAssertEqual(merged.split(separator: ":").filter { $0 == "/usr/bin" }.count, 1)

        let resolution = LoginShellPathResolver.resolveCommandExecutable(
            "FOO=bar ddtool auth token",
            searchPath: "/opt/datadog/bin:/usr/bin",
            userHome: URL(fileURLWithPath: "/Users/test"),
            fileExistsExecutable: { $0 == "/opt/datadog/bin/ddtool" }
        )
        XCTAssertEqual(resolution, .found(executable: "ddtool", resolvedPath: "/opt/datadog/bin/ddtool"))

        let missing = LoginShellPathResolver.resolveCommandExecutable(
            "missing-tool --flag",
            searchPath: "/usr/bin:/bin",
            userHome: URL(fileURLWithPath: "/Users/test"),
            fileExistsExecutable: { _ in false }
        )
        XCTAssertEqual(missing, .notFound(executable: "missing-tool"))

        let builtin = LoginShellPathResolver.resolveCommandExecutable(
            "echo test-token",
            searchPath: "/usr/bin:/bin",
            userHome: URL(fileURLWithPath: "/Users/test"),
            fileExistsExecutable: { _ in false }
        )
        XCTAssertEqual(builtin, .shellBuiltin("echo"))
    }

    func testAuthHelperTestRunnerVerifiesMultiLineHelperWithoutExposingCredential() async throws {
        let runner = AuthHelperTestRunner()
        runner.run(command: "printf 'Visit https://sso.example.test/login\\nsuper-secret-token-value\\n'")

        let deadline = ContinuousClock.now + .seconds(5)
        while ContinuousClock.now < deadline {
            if case .succeeded(let length, _, let lines) = runner.status {
                XCTAssertEqual(length, "super-secret-token-value".count)
                XCTAssertEqual(lines, ["Visit https://sso.example.test/login"])
                XCTAssertFalse(lines.joined(separator: "\n").contains("super-secret-token-value"))
                return
            }
            if case .failed(let message, _) = runner.status {
                XCTFail("Expected helper test to succeed, got failure: \(message)")
                return
            }
            try await Task.sleep(for: .milliseconds(25))
        }
        XCTFail("Timed out waiting for AuthHelperTestRunner; final status: \(runner.status)")
    }

    func testAuthHelperTestRunnerReportsMissingExecutableClearly() async throws {
        let runner = AuthHelperTestRunner()
        runner.run(command: "definitely-nonexistent-phoenix-helper-xyz-99999 token")

        let deadline = ContinuousClock.now + .seconds(5)
        while ContinuousClock.now < deadline {
            if case .failed(let message, _) = runner.status {
                XCTAssertTrue(message.contains("definitely-nonexistent-phoenix-helper-xyz-99999"))
                XCTAssertTrue(message.contains("not found"))
                return
            }
            try await Task.sleep(for: .milliseconds(25))
        }
        XCTFail("Timed out waiting for missing-command failure; final status: \(runner.status)")
    }

    func testAuthHelperTestRunnerAllowsShellBuiltinsAndCompoundCommands() async throws {
        let runner = AuthHelperTestRunner()
        runner.run(command: "cd \"$HOME\" && printf 'compound-shell-token\\n'")

        let deadline = ContinuousClock.now + .seconds(5)
        while ContinuousClock.now < deadline {
            if case .succeeded(let length, _, _) = runner.status {
                XCTAssertEqual(length, "compound-shell-token".count)
                return
            }
            if case .failed(let message, _) = runner.status {
                XCTFail("Expected compound shell command to succeed, got failure: \(message)")
                return
            }
            try await Task.sleep(for: .milliseconds(25))
        }
        XCTFail("Timed out waiting for compound shell helper; final status: \(runner.status)")
    }

    func testServerReconnectRequestForcesRestartWhenUserConfigChangesInBundledMode() throws {
        let bundled = ServerMode.bundled(BundledServerConfiguration(
            origin: try PhoenixOrigin("http://127.0.0.1:8420"),
            executableURL: URL(fileURLWithPath: "/bin/sh"),
            runtimeRootURL: URL(fileURLWithPath: "/tmp/runtime", isDirectory: true),
            dataDirectoryURL: URL(fileURLWithPath: "/tmp/runtime/.phoenix-ide", isDirectory: true),
            databaseURL: URL(fileURLWithPath: "/tmp/runtime/.phoenix-ide/phoenix.db"),
            phoenixLogURL: URL(fileURLWithPath: "/tmp/runtime/.phoenix-ide/phoenix.log"),
            fatalLogURL: URL(fileURLWithPath: "/tmp/runtime/.phoenix-ide/phoenix-fatal.log"),
            launcherLogURL: URL(fileURLWithPath: "/tmp/runtime/.phoenix-ide/launcher.log"),
            ownerLockURL: URL(fileURLWithPath: "/tmp/runtime/owner.lock"),
            rustLogLevel: "phoenix_ide=info"
        ))
        let ready = ConnectionState.ready(
            VersionInfo(version: "1.0.0", gitSHA: "abc123"),
            DeploymentInfo(
                build: BuildInfo(version: "1.0.0", gitSHA: "abc123"),
                network: NetworkInfo(bindAddress: "127.0.0.1:8420", socketActivated: false, tls: TLSInfo(enabled: false, mode: nil)),
                instanceID: UUID().uuidString,
                localAccess: true,
                installationOwnership: .development
            )
        )
        let request = ServerReconnectRequest.evaluate(
            currentMode: bundled,
            currentState: ready,
            candidate: bundled,
            changedBundledSecrets: false,
            changedUserConfig: true
        )
        XCTAssertTrue(request.requiresReconnect)
        XCTAssertTrue(request.forceRestart)
    }

    func testPhoenixOriginAlternateLoopbackSchemeFlipsOnlyLoopbackOrigins() throws {
        XCTAssertEqual(
            try PhoenixOrigin("http://localhost:8031").alternateLoopbackSchemeOrigin?.description,
            "https://localhost:8031"
        )
        XCTAssertEqual(
            try PhoenixOrigin("https://127.0.0.1:8031").alternateLoopbackSchemeOrigin?.description,
            "http://127.0.0.1:8031"
        )
        XCTAssertNil(try PhoenixOrigin("https://phoenix.example.test:8031").alternateLoopbackSchemeOrigin)
    }

    func testLocalDeploymentDetectorParsesLaunchdPlistPortAndTLS() throws {
        let httpsPlist = """
        <?xml version="1.0" encoding="UTF-8"?>
        <!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
        <plist version="1.0">
        <dict>
          <key>EnvironmentVariables</key>
          <dict>
            <key>PHOENIX_PORT</key>
            <string>9443</string>
            <key>PHOENIX_TLS</key>
            <string>auto</string>
          </dict>
          <key>Sockets</key>
          <dict>
            <key>Listeners</key>
            <dict>
              <key>SockServiceName</key>
              <string>9443</string>
            </dict>
          </dict>
        </dict>
        </plist>
        """
        let hint = try XCTUnwrap(LocalDeploymentDetector.parseLaunchdPlist(data: Data(httpsPlist.utf8)))
        XCTAssertEqual(hint, LaunchdPlistHint(port: 9443, tlsEnabled: true))
        XCTAssertEqual(
            LocalDeploymentDetector.candidateOrigins(hint: hint).map(\.description),
            ["https://localhost:9443", "http://localhost:9443"]
        )

        let httpHint = LaunchdPlistHint(port: 8031, tlsEnabled: false)
        XCTAssertEqual(
            LocalDeploymentDetector.candidateOrigins(hint: httpHint).map(\.description),
            ["http://localhost:8031", "https://localhost:8031"]
        )
    }

    func testUserConfigStoreMergeHandlesCommentedHeadersAndMultilineStrings() {
        let existing = """
        # version = 999
        version = 1 # schema version

        [llm] # gateway config
        api_key_helper = "old-helper"

        [llm.custom_headers] # old headers
        X-Old = "gone"

        [agents.reviewer] # keep this section
        description = "Review"
        instructions = \"\"\"
        Ignore literal bracket lines inside strings:
        [llm]
        keep_me = true
        \"\"\"
        """
        let updated = UserLLMConfig(
            apiKeyHelper: "new-helper",
            authHeader: .bearer
        )
        let merged = UserConfigStore.mergeDocument(existing: existing, llm: updated)
        XCTAssertEqual(merged.components(separatedBy: "[llm]").count - 1, 2) // new [llm] + literal inside instructions
        XCTAssertFalse(merged.contains("old-helper"))
        XCTAssertFalse(merged.contains("X-Old"))
        XCTAssertTrue(merged.contains("api_key_helper = \"new-helper\""))
        XCTAssertTrue(merged.contains("[agents.reviewer] # keep this section"))
        XCTAssertTrue(merged.contains("keep_me = true"))
        XCTAssertEqual(merged.components(separatedBy: "version = 1").count - 1, 1)
    }

    func testUserConfigStoreMergeDropsRootDottedLLMKeysAndLoadSkipsUnrelatedMultilineSections() throws {
        let dottedExisting = """
        version = 1
        llm.api_key_helper = "old-helper"
        llm.auth_header = "api_key"
        llm.custom_headers.X-Old = "gone"

        [agents.reviewer]
        description = "Review changes"
        instructions = \"\"\"
        Line one of instructions.
        [llm]
        api_key_helper = "fake-inside-string"
        Line two with no equals sign.
        \"\"\"
        execution = [
          { model = "gpt-6.2-sol", connection = "codex", reasoning_effort = "high" },
        ]
        """

        // Loading existing config must ignore multiline strings and arrays in [agents.reviewer]
        // and accurately extract the root-level dotted llm.* settings.
        let tempDir = URL(fileURLWithPath: NSTemporaryDirectory()).appendingPathComponent(UUID().uuidString, isDirectory: true)
        defer { try? FileManager.default.removeItem(at: tempDir) }
        let fileURL = tempDir.appendingPathComponent("config.toml")
        try FileManager.default.createDirectory(at: tempDir, withIntermediateDirectories: true)
        try Data(dottedExisting.utf8).write(to: fileURL)

        let loadedBefore = try XCTUnwrap(try UserConfigStore.loadExistingLLMConfig(at: fileURL))
        XCTAssertEqual(loadedBefore.apiKeyHelper, "old-helper")
        XCTAssertEqual(loadedBefore.authHeader, .apiKey)
        XCTAssertEqual(loadedBefore.customHeaders, ["X-Old": "gone"])

        // Merging a replacement [llm] table must drop the root-level dotted llm.* keys
        // so there is no duplicate `llm` declaration.
        let updated = UserLLMConfig(
            apiKeyHelper: "new-helper",
            authHeader: .bearer,
            openaiChatCompletionsBaseURL: "https://gateway.example.test/v1/chat/completions"
        )
        try UserConfigStore.mergeAndWrite(llm: updated, to: fileURL)
        let merged = try String(contentsOf: fileURL, encoding: .utf8)
        XCTAssertFalse(merged.contains("old-helper"))
        XCTAssertFalse(merged.contains("llm.api_key_helper"))
        XCTAssertFalse(merged.contains("llm.auth_header"))
        XCTAssertFalse(merged.contains("X-Old"))
        XCTAssertTrue(merged.contains("[llm]\napi_key_helper = \"new-helper\""))
        XCTAssertTrue(merged.contains("[agents.reviewer]"))
        XCTAssertTrue(merged.contains("fake-inside-string"))
        XCTAssertTrue(merged.contains("gpt-6.2-sol"))

        let loadedAfter = try XCTUnwrap(try UserConfigStore.loadExistingLLMConfig(at: fileURL))
        XCTAssertEqual(loadedAfter, updated)

        // Clearing [llm] removes the table and leaves no stale llm keys behind.
        try UserConfigStore.mergeAndWrite(llm: nil, to: fileURL)
        XCTAssertNil(try UserConfigStore.loadExistingLLMConfig(at: fileURL))
        let cleared = try String(contentsOf: fileURL, encoding: .utf8)
        XCTAssertTrue(cleared.contains("[agents.reviewer]"))
    }

    func testPendingUserConfigRestartStateSurvivesFailedApplyUntilBundledApplySucceeds() throws {
        var restartState = PendingUserConfigRestartState()
        XCTAssertFalse(restartState.shouldForceRestart(for: .bundled, tomlEdited: false))
        XCTAssertTrue(restartState.shouldForceRestart(for: .bundled, tomlEdited: true))

        // Simulate config.toml written, then persistence.persist fails (e.g. Keychain error)
        restartState.markConfigWritten()
        // On retry, tomlEdited is false because savedLlmTomlText already matches disk,
        // but pendingRestart keeps forceRestart true.
        XCTAssertTrue(restartState.shouldForceRestart(for: .bundled, tomlEdited: false))

        let bundled = ServerMode.bundled(BundledServerConfiguration(
            origin: try PhoenixOrigin("http://127.0.0.1:8420"),
            executableURL: URL(fileURLWithPath: "/bin/sh"),
            runtimeRootURL: URL(fileURLWithPath: "/tmp/runtime", isDirectory: true),
            dataDirectoryURL: URL(fileURLWithPath: "/tmp/runtime/.phoenix-ide", isDirectory: true),
            databaseURL: URL(fileURLWithPath: "/tmp/runtime/.phoenix-ide/phoenix.db"),
            phoenixLogURL: URL(fileURLWithPath: "/tmp/runtime/.phoenix-ide/phoenix.log"),
            fatalLogURL: URL(fileURLWithPath: "/tmp/runtime/.phoenix-ide/phoenix-fatal.log"),
            launcherLogURL: URL(fileURLWithPath: "/tmp/runtime/.phoenix-ide/launcher.log"),
            ownerLockURL: URL(fileURLWithPath: "/tmp/runtime/owner.lock"),
            rustLogLevel: "phoenix_ide=info"
        ))
        let ready = ConnectionState.ready(
            VersionInfo(version: "1.0.0", gitSHA: "abc123"),
            DeploymentInfo(
                build: BuildInfo(version: "1.0.0", gitSHA: "abc123"),
                network: NetworkInfo(bindAddress: "127.0.0.1:8420", socketActivated: false, tls: TLSInfo(enabled: false, mode: nil)),
                instanceID: UUID().uuidString,
                localAccess: true,
                installationOwnership: .development
            )
        )
        let retryRequest = ServerReconnectRequest.evaluate(
            currentMode: bundled,
            currentState: ready,
            candidate: bundled,
            changedBundledSecrets: false,
            changedUserConfig: restartState.shouldForceRestart(for: .bundled, tomlEdited: false)
        )
        XCTAssertTrue(retryRequest.requiresReconnect)
        XCTAssertTrue(retryRequest.forceRestart)

        // Switching to attached does not clear pending bundled restart.
        restartState.markApplyCompleted(for: .attached)
        XCTAssertTrue(restartState.shouldForceRestart(for: .bundled, tomlEdited: false))

        // Completing bundled apply clears it.
        restartState.markApplyCompleted(for: .bundled)
        XCTAssertFalse(restartState.shouldForceRestart(for: .bundled, tomlEdited: false))
    }

    func testUserConfigTomlDecodesSingleLineAndMultilineTripleQuotedStrings() throws {
        let snippet = """
        [llm]
        api_key_helper = '''ddtool auth token --scope 'ai' # not a comment''' # trailing comment
        default_model = \"\"\"google/gemini-4-neon\"\"\"
        anthropic_base_url = \"\"\"
        https://gateway.example.test/\\
          anthropic/v1/messages\"\"\"

        [llm.custom_headers]
        X-Org = '''engineering'''
        X-Multi = '''
        line-one
        line-two'''
        """
        let parsed = try UserConfigTomlParser.parseSnippet(snippet)
        XCTAssertEqual(parsed.llm.apiKeyHelper, "ddtool auth token --scope 'ai' # not a comment")
        XCTAssertEqual(parsed.llm.defaultModel, "google/gemini-4-neon")
        XCTAssertEqual(parsed.llm.anthropicBaseURL, "https://gateway.example.test/anthropic/v1/messages")
        XCTAssertEqual(parsed.llm.customHeaders["X-Org"], "engineering")
        XCTAssertEqual(parsed.llm.customHeaders["X-Multi"], "line-one\nline-two")
    }

    func testSidecarLaunchEnvironmentUsesSameFallbackPathAsHelperTestsWhenCaptureIsNil() {
        let home = URL(fileURLWithPath: "/Users/example")
        let environment = SidecarLaunchEnvironment.build(
            inherited: ["PATH": "/usr/bin:/bin"],
            userHome: home,
            instanceID: UUID(),
            publicEnvironment: [:],
            sidecarSecrets: [:],
            loginShellPath: nil
        )
        let expected = LoginShellPathResolver.mergedSearchPath(
            loginShellPath: nil,
            inheritedPath: "/usr/bin:/bin",
            userHome: home
        )
        XCTAssertEqual(environment["PATH"], expected)
        XCTAssertTrue(environment["PATH"]?.contains("/Users/example/.local/bin") == true)
        XCTAssertTrue(environment["PATH"]?.contains("/Users/example/bin") == true)
    }

    func testAuthHelperTestRunnerPreservesStandaloneDeviceCodeOnStderrWhileRunning() async throws {
        let runner = AuthHelperTestRunner()
        runner.run(command: "printf 'Open https://sso.example.test/device\\nABCD-EFGH\\n' >&2; sleep 0.25; printf 'final-secret-token\\n'")

        var sawDeviceCodeWhileRunning = false
        var sawURLWhileRunning = false
        let deadline = ContinuousClock.now + .seconds(5)
        while ContinuousClock.now < deadline {
            switch runner.status {
            case .running(let lines, let urls):
                if lines.contains("ABCD-EFGH") {
                    sawDeviceCodeWhileRunning = true
                }
                if urls.contains(URL(string: "https://sso.example.test/device")!) {
                    sawURLWhileRunning = true
                }
            case .succeeded(let length, _, _):
                XCTAssertEqual(length, "final-secret-token".count)
                XCTAssertTrue(sawDeviceCodeWhileRunning, "Standalone device code on stderr must stay visible while helper is running")
                XCTAssertTrue(sawURLWhileRunning, "Sign-in URL on stderr must be detected while helper is running")
                return
            case .failed(let message, _):
                XCTFail("Expected helper test to succeed, got failure: \(message)")
                return
            case .idle:
                break
            }
            try await Task.sleep(for: .milliseconds(20))
        }
        XCTFail("Timed out waiting for AuthHelperTestRunner; final status: \(runner.status)")
    }

    func testOnboardingAPIKeysClearsExistingAPIKeyHelperWhilePreservingOtherLLMFields() {
        let onlyHelper = UserLLMConfig(apiKeyHelper: "ddtool auth token")
        let clearedAll = OnboardingAuthHelperConflict.configAfterChoosingAPIKeys(existing: onlyHelper)
        XCTAssertTrue(clearedAll.shouldWrite)
        XCTAssertNil(clearedAll.updated)

        let helperAndEndpoint = UserLLMConfig(
            apiKeyHelper: "ddtool auth token",
            defaultModel: "claude-sonnet-5-5",
            anthropicBaseURL: "https://gateway.example.test/v1/messages"
        )
        let keptEndpoint = OnboardingAuthHelperConflict.configAfterChoosingAPIKeys(existing: helperAndEndpoint)
        XCTAssertTrue(keptEndpoint.shouldWrite)
        XCTAssertNil(keptEndpoint.updated?.apiKeyHelper)
        XCTAssertEqual(keptEndpoint.updated?.defaultModel, "claude-sonnet-5-5")
        XCTAssertEqual(keptEndpoint.updated?.anthropicBaseURL, "https://gateway.example.test/v1/messages")

        let noHelper = UserLLMConfig(defaultModel: "claude-sonnet-5-5")
        let untouched = OnboardingAuthHelperConflict.configAfterChoosingAPIKeys(existing: noHelper)
        XCTAssertFalse(untouched.shouldWrite)
    }

    func testUserConfigStoreMergeAndWritePropagatesUnreadableExistingFileWithoutOverwriting() throws {
        let tempDir = URL(fileURLWithPath: NSTemporaryDirectory()).appendingPathComponent(UUID().uuidString, isDirectory: true)
        try FileManager.default.createDirectory(at: tempDir, withIntermediateDirectories: true)
        let fileURL = tempDir.appendingPathComponent("config.toml")
        defer {
            try? FileManager.default.setAttributes([.posixPermissions: 0o600], ofItemAtPath: fileURL.path)
            try? FileManager.default.removeItem(at: tempDir)
        }

        let original = """
        version = 1

        [agents.reviewer]
        description = "Keep me"
        instructions = "Never silently delete me"
        """
        try Data(original.utf8).write(to: fileURL)
        try FileManager.default.setAttributes([.posixPermissions: 0o000], ofItemAtPath: fileURL.path)

        // Guard against environments running as root where mode 0000 is still readable.
        guard (try? String(contentsOf: fileURL, encoding: .utf8)) == nil else {
            return
        }

        let replacement = UserLLMConfig(apiKeyHelper: "new-helper")
        XCTAssertThrowsError(try UserConfigStore.mergeAndWrite(llm: replacement, to: fileURL))

        try FileManager.default.setAttributes([.posixPermissions: 0o600], ofItemAtPath: fileURL.path)
        let preserved = try String(contentsOf: fileURL, encoding: .utf8)
        XCTAssertEqual(preserved, original)
    }

    func testAuthHelperTestRunnerCancelTerminatesDescendantProcesses() async throws {
        let tempDir = URL(fileURLWithPath: NSTemporaryDirectory()).appendingPathComponent(UUID().uuidString, isDirectory: true)
        try FileManager.default.createDirectory(at: tempDir, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: tempDir) }
        let pidFile = tempDir.appendingPathComponent("child.pid")

        let runner = AuthHelperTestRunner()
        runner.run(command: "sleep 30 & echo $! > '\(pidFile.path)'; wait")

        var childPID: Int32?
        let waitDeadline = ContinuousClock.now + .seconds(5)
        while ContinuousClock.now < waitDeadline {
            if let text = try? String(contentsOf: pidFile, encoding: .utf8).trimmingCharacters(in: .whitespacesAndNewlines),
               let parsed = Int32(text), parsed > 0 {
                childPID = parsed
                break
            }
            try await Task.sleep(for: .milliseconds(25))
        }
        let spawnedPID = try XCTUnwrap(childPID, "Expected helper shell to spawn background child")
        XCTAssertTrue(ProcessTreeTerminator.isProcessAlive(spawnedPID))

        runner.cancel()
        await runner.waitForTeardown()

        XCTAssertFalse(ProcessTreeTerminator.isProcessAlive(spawnedPID), "Cancelling helper test must terminate descendant processes too")
    }

    func testUserConfigTomlSeparatesSharedFileExtractionFromStrictLLMSnippetPaste() throws {
        // 1. Pasted snippets with models/agents/tiers (either root assignments or table headers)
        // must be rejected explicitly rather than silently dropped or written unvalidated.
        let pastedRootModels = """
        version = 1
        models = [
          { id = "custom-model", backend = "openai_chat_completions" },
        ]

        [llm]
        api_key_helper = "ddtool auth token"
        """
        XCTAssertThrowsError(try UserConfigTomlParser.parseSnippet(pastedRootModels)) { error in
            XCTAssertEqual(error as? UserConfigTomlError, .unsupportedSectionInSnippet("models"))
        }

        let pastedMalformedModelsBlock = """
        [llm]
        api_key_helper = "ddtool auth token"

        [[models]]
        id = "new-model"
        this is not TOML
        """
        XCTAssertThrowsError(try UserConfigTomlParser.parseSnippet(pastedMalformedModelsBlock)) { error in
            XCTAssertEqual(error as? UserConfigTomlError, .unsupportedSectionInSnippet("models"))
        }

        let pastedAgentsSection = """
        [llm]
        api_key_helper = "ddtool auth token"

        [agents.reviewer]
        description = "Review"
        """
        XCTAssertThrowsError(try UserConfigTomlParser.parseSnippet(pastedAgentsSection)) { error in
            XCTAssertEqual(error as? UserConfigTomlError, .unsupportedSectionInSnippet("agents"))
        }

        // 2. Shared config.toml extraction succeeds on files with models = [], multiline models = [...],
        // [[models]], and [agents.*], while mergeDocument preserves all non-LLM sections untouched.
        let existingWithEmptyModels = """
        version = 1
        models = []

        [llm]
        api_key_helper = "ddtool auth token"
        auth_header = "bearer"
        """
        let extractedEmpty = try XCTUnwrap(try UserConfigTomlParser.extractLLMConfig(fromSharedDocument: existingWithEmptyModels))
        XCTAssertEqual(extractedEmpty.apiKeyHelper, "ddtool auth token")
        XCTAssertEqual(extractedEmpty.authHeader, .bearer)

        let existingWithMultilineModels = """
        version = 1
        models = [ # existing models array
          { id = "existing-model", backend = "openai_chat_completions", description = "Keep", context_window = 1000, max_output_tokens = 100, recommended = false, supports_tool_search = false },
        ]
        llm = {
          api_key_helper = "old-inline-helper"
        }

        [agents.reviewer]
        description = "Review"
        instructions = "Keep"
        """
        let merged = UserConfigStore.mergeDocument(
            existing: existingWithMultilineModels,
            llm: UserLLMConfig(apiKeyHelper: "new-helper")
        )
        XCTAssertTrue(merged.contains("existing-model"))
        XCTAssertTrue(merged.contains("models = ["))
        XCTAssertFalse(merged.contains("old-inline-helper"))
        XCTAssertTrue(merged.contains("[llm]\napi_key_helper = \"new-helper\""))
        XCTAssertTrue(merged.contains("[agents.reviewer]"))

        let extractedAfterMerge = try XCTUnwrap(try UserConfigTomlParser.extractLLMConfig(fromSharedDocument: merged))
        XCTAssertEqual(extractedAfterMerge.apiKeyHelper, "new-helper")

        // Also verify extractLLMConfig parses the original root inline `llm = { ... }` directly BEFORE merge.
        let extractedBeforeMerge = try XCTUnwrap(try UserConfigTomlParser.extractLLMConfig(fromSharedDocument: existingWithMultilineModels))
        XCTAssertEqual(extractedBeforeMerge.apiKeyHelper, "old-inline-helper")
    }

    func testUserConfigTomlAcceptsAndPreservesOtherSharedSections() throws {
        let shared = """
        version = 1
        access.home.auth = { kind = "env", var = "ANTHROPIC_API_KEY" }
        access.home.endpoints = {
          anthropic = "https://api.anthropic.com/v1/messages",
        }
        routing = { default = ["home", "gateway"] }
        compaction.large_context_threshold = 400000
        mcp_servers.local.command = "/bin/tools"

        [llm]
        api_key_helper = "ddtool auth token"

        [access.gateway]
        auth = { kind = "helper", command = "my-auth-helper token", header = "bearer" }
        headers = { "X-Org" = "eng" }

        [access.gateway.endpoints]
        openai_chat_completions = "https://gateway.example.test/v1/chat/completions"

        [access.gateway.names]
        add_prefix = { anthropic = "anthropic/" }

        [access.gateway.connectivity_probe]
        kind = "command"
        command = "vpn-cli status --connected"

        [routing.families]
        Google = ["gateway"]

        [mcp_servers.remote]
        type = "http"
        url = "https://mcp.example/mcp"
        """
        let extracted = try XCTUnwrap(try UserConfigTomlParser.extractLLMConfig(fromSharedDocument: shared))
        XCTAssertEqual(extracted.apiKeyHelper, "ddtool auth token")
        XCTAssertTrue(extracted.customHeaders.isEmpty)

        let accessOnly = """
        version = 1

        [access.codex]
        auth = { kind = "codex_oauth" }

        [routing]
        default = ["codex"]
        """
        XCTAssertNil(try UserConfigTomlParser.extractLLMConfig(fromSharedDocument: accessOnly))

        let merged = UserConfigStore.mergeDocument(
            existing: shared,
            llm: UserLLMConfig(apiKeyHelper: "new-helper")
        )
        XCTAssertTrue(merged.contains("access.home.auth = { kind = \"env\", var = \"ANTHROPIC_API_KEY\" }"))
        XCTAssertTrue(merged.contains("  anthropic = \"https://api.anthropic.com/v1/messages\","))
        XCTAssertTrue(merged.contains("routing = { default = [\"home\", \"gateway\"] }"))
        XCTAssertTrue(merged.contains("[access.gateway]\nauth = { kind = \"helper\", command = \"my-auth-helper token\", header = \"bearer\" }"))
        XCTAssertTrue(merged.contains("[access.gateway.endpoints]\nopenai_chat_completions = \"https://gateway.example.test/v1/chat/completions\""))
        XCTAssertTrue(merged.contains("[access.gateway.names]\nadd_prefix = { anthropic = \"anthropic/\" }"))
        XCTAssertTrue(merged.contains("[access.gateway.connectivity_probe]\nkind = \"command\"\ncommand = \"vpn-cli status --connected\""))
        XCTAssertTrue(merged.contains("[routing.families]\nGoogle = [\"gateway\"]"))
        XCTAssertTrue(merged.contains("compaction.large_context_threshold = 400000"))
        XCTAssertTrue(merged.contains("mcp_servers.local.command = \"/bin/tools\""))
        XCTAssertTrue(merged.contains("[mcp_servers.remote]"))
        XCTAssertFalse(merged.contains("ddtool auth token"))
        XCTAssertTrue(merged.contains("[llm]\napi_key_helper = \"new-helper\""))
        let extractedAfterMerge = try XCTUnwrap(try UserConfigTomlParser.extractLLMConfig(fromSharedDocument: merged))
        XCTAssertEqual(extractedAfterMerge.apiKeyHelper, "new-helper")

        let mergedAccessOnly = UserConfigStore.mergeDocument(existing: accessOnly, llm: nil)
        XCTAssertTrue(mergedAccessOnly.contains("[access.codex]\nauth = { kind = \"codex_oauth\" }"))
        XCTAssertTrue(mergedAccessOnly.contains("[routing]\ndefault = [\"codex\"]"))

        for section in ["access", "routing", "compaction", "mcp_servers"] {
            let pasted = "[llm]\napi_key_helper = \"x\"\n\n[\(section).x]\nkind = \"y\"\n"
            XCTAssertThrowsError(try UserConfigTomlParser.parseSnippet(pasted)) { error in
                XCTAssertEqual(error as? UserConfigTomlError, .unsupportedSectionInSnippet(section))
            }
            let pastedRoot = "\(section).x = 1\n[llm]\napi_key_helper = \"x\"\n"
            XCTAssertThrowsError(try UserConfigTomlParser.parseSnippet(pastedRoot)) { error in
                XCTAssertEqual(error as? UserConfigTomlError, .unsupportedSectionInSnippet(section))
            }
        }
    }

    func testUserConfigTomlParsesRustValidInlineTablesUnicodeEscapesAndPreservesOnDiskCurlyQuotes() throws {
        let onDiskRootInline = """
        version = 1

        llm = {
          api_key_helper = "ddtool \\u0061uth token",
          auth_header = "bearer",
          custom_headers = {
            "X-Org" = "eng",
          },
          request_models = {
            anthropic = {
              "claude-sonnet-5-5" = "claude-sonnet-5-5",
            },
          },
        }

        [agents.reviewer]
        description = 'Don’t emit \""" inside prompts'
        instructions = "Keep curly quotes “intact”"
        """
        let extracted = try XCTUnwrap(try UserConfigTomlParser.extractLLMConfig(fromSharedDocument: onDiskRootInline))
        XCTAssertEqual(extracted.apiKeyHelper, "ddtool auth token")
        XCTAssertEqual(extracted.authHeader, .bearer)
        XCTAssertEqual(extracted.customHeaders, ["X-Org": "eng"])
        XCTAssertEqual(extracted.requestModels["anthropic"]?["claude-sonnet-5-5"], "claude-sonnet-5-5")

        let onDiskCurlyBeforeLLM = """
        version = 1

        [agents.reviewer]
        description = 'Don’t emit \""" inside prompts'

        [llm]
        api_key_helper = "ddtool auth token"
        """
        let extractedAfterCurly = try XCTUnwrap(try UserConfigTomlParser.extractLLMConfig(fromSharedDocument: onDiskCurlyBeforeLLM))
        XCTAssertEqual(extractedAfterCurly.apiKeyHelper, "ddtool auth token")

        let nestedRootModels = """
        [llm.request_models]
        openai_chat_completions = {
          "google/gemini-4-neon" = "google/gemini-4-neon",
        }
        """
        let parsedNested = try UserConfigTomlParser.parseSnippet(nestedRootModels)
        XCTAssertEqual(
            parsedNested.llm.requestModels["openai_chat_completions"]?["google/gemini-4-neon"],
            "google/gemini-4-neon"
        )
    }

    func testUserConfigTomlRejectsBlankDottedHeaderTagAndRequestModelKeys() {
        let invalidSnippets = [
            "[llm]\ncustom_headers.\"\" = \"v\"",
            "[llm]\ncustom_headers.\"   \" = \"v\"",
            "[llm]\nrequest_tags.\"\" = \"v\"",
            "[llm]\nrequest_tags.\"  \" = \"v\"",
            "[llm.request_models.anthropic]\n\"\" = \"x\"",
            "[llm.request_models.anthropic]\n\"   \" = \"x\"",
            "[llm]\nrequest_models.anthropic.\"\" = \"x\"",
            "[llm]\nrequest_models.anthropic.\"  \" = \"x\"",
        ]
        for invalid in invalidSnippets {
            XCTAssertThrowsError(try UserConfigTomlParser.parseSnippet(invalid), "Expected rejection for: \(invalid)")
        }
    }

    func testSidecarLaunchEnvironmentOmitsRelativeXDGConfigHome() {
        let env = SidecarLaunchEnvironment.build(
            inherited: ["XDG_CONFIG_HOME": ".config", "PATH": "/usr/bin"],
            userHome: URL(fileURLWithPath: "/Users/example"),
            instanceID: UUID(),
            publicEnvironment: [:],
            sidecarSecrets: [:]
        )
        XCTAssertNil(env["XDG_CONFIG_HOME"])

        let absEnv = SidecarLaunchEnvironment.build(
            inherited: ["XDG_CONFIG_HOME": "/Users/example/.xdg", "PATH": "/usr/bin"],
            userHome: URL(fileURLWithPath: "/Users/example"),
            instanceID: UUID(),
            publicEnvironment: [:],
            sidecarSecrets: [:]
        )
        XCTAssertEqual(absEnv["XDG_CONFIG_HOME"], "/Users/example/.xdg")
    }

    func testUserConfigStoreMergeAndWritePreservesSymlinkAndUpdatesTarget() throws {
        let tempDir = URL(fileURLWithPath: NSTemporaryDirectory()).appendingPathComponent(UUID().uuidString, isDirectory: true)
        try FileManager.default.createDirectory(at: tempDir, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: tempDir) }

        let dotfilesDir = tempDir.appendingPathComponent("dotfiles", isDirectory: true)
        let configDir = tempDir.appendingPathComponent("config/phoenix-ide", isDirectory: true)
        try FileManager.default.createDirectory(at: dotfilesDir, withIntermediateDirectories: true)
        try FileManager.default.createDirectory(at: configDir, withIntermediateDirectories: true)

        let targetURL = dotfilesDir.appendingPathComponent("phoenix-config.toml")
        let symlinkURL = configDir.appendingPathComponent("config.toml")
        try Data("version = 1\n\n[agents.reviewer]\ndescription = \"Keep\"\ninstructions = \"Check\"\n".utf8).write(to: targetURL)
        try FileManager.default.createSymbolicLink(at: symlinkURL, withDestinationURL: targetURL)

        try UserConfigStore.mergeAndWrite(llm: UserLLMConfig(apiKeyHelper: "ddtool auth token"), to: symlinkURL)

        let linkAttrs = try FileManager.default.attributesOfItem(atPath: symlinkURL.path)
        XCTAssertEqual(linkAttrs[.type] as? FileAttributeType, .typeSymbolicLink)
        let targetContent = try String(contentsOf: targetURL, encoding: .utf8)
        XCTAssertTrue(targetContent.contains("api_key_helper = \"ddtool auth token\""))
        XCTAssertTrue(targetContent.contains("[agents.reviewer]"))
    }

    func testAuthHelperTestRunnerFastExitAndRapidCancellationDoNotDropCredentialsOrCrash() async throws {
        let runner = AuthHelperTestRunner()

        // 1. Rapid cancel/re-run cycles must never raise NSFileHandleOperationException.
        for _ in 0..<10 {
            runner.run(command: "printf 'prompt line\\n'; sleep 0.5; printf 'tok\\n'")
            try await Task.sleep(for: .milliseconds(15))
            runner.cancel()
        }
        await runner.waitForTeardown()

        // 2. Repeated instant-exit helpers must always deliver their credential without racing EOF.
        for iteration in 0..<15 {
            let expected = "fast-secret-token-\(iteration)"
            runner.run(command: "printf '\(expected)\\n'")
            let deadline = ContinuousClock.now + .seconds(5)
            var matched = false
            while ContinuousClock.now < deadline {
                if case .succeeded(let length, _, _) = runner.status {
                    XCTAssertEqual(length, expected.count)
                    matched = true
                    break
                }
                if case .failed(let message, _) = runner.status {
                    XCTFail("Fast helper iteration \(iteration) failed unexpectedly: \(message)")
                    return
                }
                try await Task.sleep(for: .milliseconds(10))
            }
            XCTAssertTrue(matched, "Timed out on fast helper iteration \(iteration)")
        }
    }

    func testUserConfigTomlSerializesCRLFAndControlCharactersAsValidTOML() throws {
        let snippet = """
        [llm]
        api_key_helper = "ddtool auth token"

        [llm.custom_headers]
        X-CRLF = "line1\\r\\nline2"
        X-Controls = "a\\bb\\fc\\u001Bd\\u007Fe"
        """
        let parsed = try UserConfigTomlParser.parseSnippet(snippet)
        let serialized = UserConfigTomlParser.serializeLLMBlock(parsed.llm)
        XCTAssertTrue(serialized.contains("\\r\\n"), "CRLF pair must be escaped as \\r\\n, got: \(serialized)")
        XCTAssertTrue(serialized.contains("\\b"), "Backspace must be escaped as \\b")
        XCTAssertTrue(serialized.contains("\\f"), "Form feed must be escaped as \\f")
        XCTAssertTrue(serialized.contains("\\u001B"), "ESC control char must be escaped as \\u001B")
        XCTAssertTrue(serialized.contains("\\u007F"), "DEL control char must be escaped as \\u007F")
        XCTAssertFalse(serialized.unicodeScalars.contains { scalar in
            (scalar.value <= 0x1F && scalar.value != 0x0A) || scalar.value == 0x7F
        }, "Serialized TOML must not contain raw prohibited control characters")

        let roundTripped = try UserConfigTomlParser.parseSnippet(serialized)
        XCTAssertEqual(roundTripped.llm, parsed.llm)
    }

    func testOnboardingCompletionRoutesCodexChoiceToCodexLogin() throws {
        let mode = ServerMode.attached(AttachedServerConfiguration(origin: try PhoenixOrigin("http://localhost:8031")))
        XCTAssertEqual(OnboardingCompletion.forLocalProvider(.codex, mode: mode).initialPath, "/codex/login")
        XCTAssertNil(OnboardingCompletion.forLocalProvider(.authHelper, mode: mode).initialPath)
        XCTAssertNil(OnboardingCompletion.forLocalProvider(.apiKeys, mode: mode).initialPath)
    }

    func testUserConfigStoreMergeAndWriteRejectsWhenValidatorFailsAndPreservesOriginalFile() throws {
        let tempDir = URL(fileURLWithPath: NSTemporaryDirectory()).appendingPathComponent(UUID().uuidString, isDirectory: true)
        try FileManager.default.createDirectory(at: tempDir, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: tempDir) }

        let configURL = tempDir.appendingPathComponent("config.toml")
        let original = "version = 1\n\n[llm]\napi_key_helper = \"working-helper\"\n"
        try Data(original.utf8).write(to: configURL)

        let rejectingValidator = tempDir.appendingPathComponent("reject-validator.sh")
        try Data("#!/bin/sh\necho \"$2: llm.request_models: unknown model ID 'bad-model' on route 'anthropic'\" >&2\nexit 1\n".utf8).write(to: rejectingValidator)
        try FileManager.default.setAttributes([.posixPermissions: 0o755], ofItemAtPath: rejectingValidator.path)

        let badLLM = UserLLMConfig(
            apiKeyHelper: "new-helper",
            requestModels: ["anthropic": ["bad-model": "gateway-model"]]
        )
        XCTAssertThrowsError(try UserConfigStore.mergeAndWrite(llm: badLLM, to: configURL, validatorExecutableURL: rejectingValidator)) { error in
            XCTAssertTrue(error.localizedDescription.contains("unknown model ID 'bad-model'"))
        }
        XCTAssertEqual(try String(contentsOf: configURL, encoding: .utf8), original)

        let acceptingValidator = tempDir.appendingPathComponent("accept-validator.sh")
        try Data("#!/bin/sh\ntest \"$1\" = \"--validate-user-config\" && test -f \"$2\"\n".utf8).write(to: acceptingValidator)
        try FileManager.default.setAttributes([.posixPermissions: 0o755], ofItemAtPath: acceptingValidator.path)

        let goodLLM = UserLLMConfig(apiKeyHelper: "verified-helper")
        try UserConfigStore.mergeAndWrite(llm: goodLLM, to: configURL, validatorExecutableURL: acceptingValidator)
        XCTAssertTrue(try String(contentsOf: configURL, encoding: .utf8).contains("verified-helper"))
    }

    func testAuthHelperTestRunnerInvalidatesInProgressRunWhenCommandChanges() async throws {
        let runner = AuthHelperTestRunner()
        runner.run(command: "sleep 0.25; printf 'old-token\\n'")
        XCTAssertTrue(runner.matches(command: "sleep 0.25; printf 'old-token\\n'"))

        // Editing the command while the test is still running must cancel and invalidate it
        // so the original command's eventual completion never verifies the new command.
        runner.invalidateIfCommandChanged("broken-replacement-helper")
        XCTAssertEqual(runner.status, .idle)
        XCTAssertFalse(runner.matches(command: "broken-replacement-helper"))

        try await Task.sleep(for: .milliseconds(350))
        await runner.waitForTeardown()
        XCTAssertEqual(runner.status, .idle)
    }

    func testUserConfigTomlPreservesTypographicQuotesInsideAlreadyValidTOMLStrings() throws {
        let validToml = """
        [llm]
        api_key_helper = "ddtool auth token"

        [llm.custom_headers]
        X-Team = "Engineering’s “Tools”"
        """
        let parsed = try UserConfigTomlParser.parseSnippet(validToml)
        XCTAssertEqual(parsed.llm.customHeaders["X-Team"], "Engineering’s “Tools”")

        let serialized = UserConfigTomlParser.serializeLLMBlock(parsed.llm)
        let reparsed = try UserConfigTomlParser.parseSnippet(serialized)
        XCTAssertEqual(reparsed.llm.customHeaders["X-Team"], "Engineering’s “Tools”")
    }

    func testAuthHelperTestRunnerSurfacesStdoutDeviceCodeWhileRunningWithoutExposingFinalCredential() async throws {
        let runner = AuthHelperTestRunner()
        runner.run(command: "printf 'https://sso.example.test/device\\nABCD-EFGH\\n'; sleep 0.25; printf 'opaque-final-credential-999\\n'")

        var sawCodeWhileRunning = false
        var sawURLWhileRunning = false
        var leakedCredentialWhileRunning = false
        let deadline = ContinuousClock.now + .seconds(5)
        while ContinuousClock.now < deadline {
            switch runner.status {
            case .running(let lines, let urls):
                if lines.contains("ABCD-EFGH") { sawCodeWhileRunning = true }
                if urls.contains(URL(string: "https://sso.example.test/device")!) { sawURLWhileRunning = true }
                if lines.joined(separator: "\n").contains("opaque-final-credential-999") {
                    leakedCredentialWhileRunning = true
                }
            case .succeeded(let length, _, let lines):
                XCTAssertEqual(length, "opaque-final-credential-999".count)
                XCTAssertTrue(sawCodeWhileRunning, "Stdout device code must be shown while waiting for browser auth")
                XCTAssertTrue(sawURLWhileRunning, "Stdout sign-in URL must be detected while running")
                XCTAssertFalse(leakedCredentialWhileRunning)
                XCTAssertFalse(lines.joined(separator: "\n").contains("opaque-final-credential-999"))
                return
            case .failed(let message, _):
                XCTFail("Expected helper test to succeed, got failure: \(message)")
                return
            case .idle:
                break
            }
            try await Task.sleep(for: .milliseconds(20))
        }
        XCTFail("Timed out waiting for stdout device-code helper; final status: \(runner.status)")
    }

    func testUserConfigTomlAcceptsHexOctalAndBinaryIntegers() throws {
        let hexParsed = try UserConfigTomlParser.parseSnippet("[llm]\napi_key_helper = \"h\"\napi_key_helper_ttl_ms = 0x6DDD00\n")
        XCTAssertEqual(hexParsed.llm.apiKeyHelperTTLMs, 7_200_000)

        let octParsed = try UserConfigTomlParser.parseSnippet("[llm]\napi_key_helper = \"h\"\napi_key_helper_ttl_ms = 0o755\n")
        XCTAssertEqual(octParsed.llm.apiKeyHelperTTLMs, 493)

        let binParsed = try UserConfigTomlParser.parseSnippet("[llm]\napi_key_helper = \"h\"\napi_key_helper_ttl_ms = 0b1111_1010_0000\n")
        XCTAssertEqual(binParsed.llm.apiKeyHelperTTLMs, 4000)
    }
}
