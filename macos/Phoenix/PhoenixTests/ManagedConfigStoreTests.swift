import Foundation
import XCTest
@testable import PhoenixMacCore

@MainActor
final class ManagedConfigStoreTests: XCTestCase {
    private enum Failure: Error { case validator, staleCapability }

    private func scratch() throws -> URL {
        let url = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString, isDirectory: true)
        try FileManager.default.createDirectory(at: url, withIntermediateDirectories: false)
        addTeardownBlock { try FileManager.default.removeItem(at: url) }
        return url
    }

    private static nonisolated func mode(_ url: URL) throws -> Int? {
        try FileManager.default.attributesOfItem(atPath: url.path)[.posixPermissions] as? Int
    }

    private actor ValidationRecord {
        private(set) var candidate: URL?
        private(set) var calls: [String] = []

        func validated(_ url: URL) { candidate = url; calls.append("validate") }
        func rechecked() { calls.append("recheck") }
    }

    func testPreservesWholeDocumentAndRefreshesSnapshotAfterAtomicSave() async throws {
        let url = try scratch().appendingPathComponent("config.toml")
        let original = """
        # Keep these sections and their spelling verbatim.
        version = 1
        [access.gateway]
        auth = {kind = "helper", command = "read-key"}
        [routing]
        default = ["gateway"]
        [[models]]
        id = "héllo"
        [agents.notes]
        prompt = '''
        [llm]
        openai_api_key = "example in prose"
        '''
        [mcp_servers.local]
        command = "echo"
        """.replacingOccurrences(of: "\n", with: "\r\n") + "\r\n"
        let bytes = Data(original.utf8)
        try bytes.write(to: url)
        try FileManager.default.setAttributes([.posixPermissions: 0o644], ofItemAtPath: url.path)
        let document = try ManagedConfigStore.load(at: url, exists: true)
        XCTAssertEqual(document.url, url)
        XCTAssertEqual(Data(document.text.utf8), bytes)
        let record = ValidationRecord()
        let saved = try await ManagedConfigStore.save(document.text, replacing: document) { candidate in
            await record.validated(candidate)
            XCTAssertNotEqual(candidate, url)
            XCTAssertEqual(try Self.mode(candidate), 0o600)
            XCTAssertEqual(try Self.mode(candidate.deletingLastPathComponent()), 0o700)
            XCTAssertEqual(try Data(contentsOf: candidate), bytes)
            XCTAssertEqual(try Self.mode(url), 0o644)
        } recheck: {
            await record.rechecked()
        }
        let calls = await record.calls
        XCTAssertEqual(calls, ["validate", "recheck"])
        let candidate = await record.candidate
        let temp = try XCTUnwrap(candidate).deletingLastPathComponent()
        XCTAssertFalse(FileManager.default.fileExists(atPath: temp.path))
        XCTAssertEqual(try Self.mode(url), 0o600)
        XCTAssertEqual(try Data(contentsOf: url), bytes)
        XCTAssertEqual(Data(saved.text.utf8), bytes)

        let edited = original + "# second save\r\n"
        _ = try await ManagedConfigStore.save(edited, replacing: saved, validate: { _ in }, recheck: {})
        XCTAssertEqual(try Data(contentsOf: url), Data(edited.utf8))
        XCTAssertEqual(try FileManager.default.contentsOfDirectory(atPath: url.deletingLastPathComponent().path), ["config.toml"])
    }

    func testCreatesOnlyMissingDirectoriesWithPrivatePermissions() async throws {
        let root = try scratch()
        try FileManager.default.setAttributes([.posixPermissions: 0o755], ofItemAtPath: root.path)
        let nested = root.appendingPathComponent("missing/phoenix-ide")
        let url = nested.appendingPathComponent("config.toml")
        let document = try ManagedConfigStore.load(at: url, exists: false)
        XCTAssertEqual(document.text, "")
        _ = try await ManagedConfigStore.save("version = 1\n", replacing: document) { _ in
            XCTAssertFalse(FileManager.default.fileExists(atPath: nested.path))
        } recheck: {}
        XCTAssertEqual(try Self.mode(root), 0o755)
        XCTAssertEqual(try Self.mode(nested.deletingLastPathComponent()), 0o700)
        XCTAssertEqual(try Self.mode(nested), 0o700)
        XCTAssertEqual(try Self.mode(url), 0o600)
    }

    func testRejectsCredentialKeysBeforeValidationWithoutEchoingValues() async throws {
        let url = try scratch().appendingPathComponent("config.toml")
        let document = try ManagedConfigStore.load(at: url, exists: false)
        for source in [
            "[llm]\nanthropic_api_key = \"secret-marker\"",
            #""llm" . 'api_key' = "secret-marker""#,
            #"'llm' . "openai_\u0061pi_key" = "secret-marker""#,
            #"llm = { custom_headers = { "X-\u0041PI-Key" = "secret-marker" } }"#,
            #"access.gateway.auth = { kind = "helper", token = "secret-marker" }"#,
            #"access = { gateway = { headers . 'Authorization' = "secret-marker" } }"#,
            "[[models]]\n'api_key' = \"secret-marker\"",
            "[mcp_servers]\nflexible = [\n # [garbage\n [{ env = { DATADOG_API_KEY = \"secret-marker\" } }],\n]",
            #"mcp_servers = { remote = { auth.bearer = "secret-marker" } }"#,
            "[llm]\napi_key_helper = \"\" #\u{0301} [\nopenai_api_key = \"secret-marker\"",
            "[llm]\napi_key_helper = \"\"\"\nquoted text\n\"\"\"\"\" # close with two literal quotes\nopenai_api_key = \"secret-marker\"",
        ] {
            do {
                _ = try await ManagedConfigStore.save("version = 1\n" + source, replacing: document) { _ in
                    XCTFail("validator received a rejected credential")
                } recheck: {
                    XCTFail("unexpected authorization recheck")
                }
                XCTFail("credential was allowed")
            } catch {
                XCTAssertEqual(error as? ManagedConfigStoreError, .staticAPIKey)
                XCTAssertFalse(error.localizedDescription.contains("secret-marker"))
            }
        }
        XCTAssertFalse(FileManager.default.fileExists(atPath: url.path))
    }

    func testIgnoresCommentsValuesAndHelperReferences() async throws {
        let url = try scratch().appendingPathComponent("config.toml")
        let document = try ManagedConfigStore.load(at: url, exists: false)
        let text = #"""
        version = 1 # api_key = "comment"
        [llm]
        api_key_helper = 'security find-generic-password -s OPENAI_API_KEY'
        auth_header = "api_key"
        custom_headers = { "X-Org" = "x-api-key" }
        [agents.example]
        prompt = "here's api_key = \"quoted\""
        [mcp_servers.local]
        args = ["OPENAI_API_KEY", "headers", "Authorization"]
        """#
        _ = try await ManagedConfigStore.save(text, replacing: document, validate: { _ in }, recheck: {})
        XCTAssertEqual(try Data(contentsOf: url), Data(text.utf8))
    }

    func testValidatorFailureAndStaleCapabilityPreserveOriginalAndCleanUp() async throws {
        let url = try scratch().appendingPathComponent("config.toml")
        let original = Data("version = 1\n".utf8)
        try original.write(to: url)
        let document = try ManagedConfigStore.load(at: url, exists: true)
        for failure in [Failure.validator, .staleCapability] {
            let record = ValidationRecord()
            do {
                _ = try await ManagedConfigStore.save("version = 2", replacing: document) { candidate in
                    await record.validated(candidate)
                    if failure == .validator { throw Failure.validator }
                } recheck: {
                    await record.rechecked()
                    throw Failure.staleCapability
                }
                XCTFail("unexpected save")
            } catch {
                XCTAssertEqual(error as? Failure, failure)
            }
            let calls = await record.calls
            XCTAssertEqual(calls, failure == .validator ? ["validate"] : ["validate", "recheck"])
            let candidate = await record.candidate
            XCTAssertFalse(FileManager.default.fileExists(atPath: try XCTUnwrap(candidate).deletingLastPathComponent().path))
            XCTAssertEqual(try Data(contentsOf: url), original)
        }
    }

    func testOutOfBandWriteDuringValidationIsNotOverwritten() async throws {
        let url = try scratch().appendingPathComponent("config.toml")
        try Data("version = 1\n".utf8).write(to: url)
        let document = try ManagedConfigStore.load(at: url, exists: true)
        let external = Data("version = 1\n# another editor\n".utf8)
        do {
            _ = try await ManagedConfigStore.save("version = 1\n# app\n", replacing: document) { _ in
                try external.write(to: url)
            } recheck: {}
            XCTFail("unexpected save")
        } catch {
            XCTAssertEqual(error as? ManagedConfigStoreError, .changed)
        }
        XCTAssertEqual(try Data(contentsOf: url), external)
    }

    func testAbsentFileThatAppearsDuringRecheckIsNotOverwritten() async throws {
        let url = try scratch().appendingPathComponent("config.toml")
        let document = try ManagedConfigStore.load(at: url, exists: false)
        let external = Data("version = 1\n# another editor\n".utf8)
        do {
            _ = try await ManagedConfigStore.save("version = 1", replacing: document) { _ in } recheck: {
                try external.write(to: url)
            }
            XCTFail("unexpected save")
        } catch {
            XCTAssertEqual(error as? ManagedConfigStoreError, .changed)
        }
        XCTAssertEqual(try Data(contentsOf: url), external)
    }

    func testReplacesSymlinkTargetAndRejectsRetargeting() async throws {
        let root = try scratch()
        let url = root.appendingPathComponent("config.toml")
        let first = root.appendingPathComponent("first.toml")
        let second = root.appendingPathComponent("second.toml")
        let original = Data("version = 1".utf8)
        try original.write(to: first)
        try original.write(to: second)
        try FileManager.default.createSymbolicLink(atPath: url.path, withDestinationPath: "first.toml")
        let document = try ManagedConfigStore.load(at: url, exists: true)
        let edit = "version = 1\n# edit\n"
        let updated = try await ManagedConfigStore.save(edit, replacing: document, validate: { _ in }, recheck: {})
        XCTAssertEqual(try Data(contentsOf: first), Data(edit.utf8))
        XCTAssertEqual(try FileManager.default.destinationOfSymbolicLink(atPath: url.path), "first.toml")
        do {
            _ = try await ManagedConfigStore.save("version = 1\n# lost\n", replacing: updated) { _ in } recheck: {
                try FileManager.default.removeItem(at: url)
                try FileManager.default.createSymbolicLink(atPath: url.path, withDestinationPath: "second.toml")
            }
            XCTFail("unexpected save")
        } catch {
            XCTAssertEqual(error as? ManagedConfigStoreError, .changed)
        }
        XCTAssertEqual(try Data(contentsOf: first), Data(edit.utf8))
        XCTAssertEqual(try Data(contentsOf: second), original)
        XCTAssertEqual(try FileManager.default.destinationOfSymbolicLink(atPath: url.path), "second.toml")
    }

    func testAbsentTargetDoesNotFollowRetargetedParentSymlink() async throws {
        let root = try scratch()
        let left = root.appendingPathComponent("left", isDirectory: true)
        let right = root.appendingPathComponent("right", isDirectory: true)
        let link = root.appendingPathComponent("link")
        for directory in [left, right] {
            try FileManager.default.createDirectory(at: directory, withIntermediateDirectories: false)
        }
        try FileManager.default.createSymbolicLink(at: link, withDestinationURL: left)
        let url = link.appendingPathComponent("new/config.toml")
        let document = try ManagedConfigStore.load(at: url, exists: false)
        do {
            _ = try await ManagedConfigStore.save("version = 1", replacing: document) { _ in } recheck: {
                try FileManager.default.removeItem(at: link)
                try FileManager.default.createSymbolicLink(at: link, withDestinationURL: right)
            }
            XCTFail("unexpected save")
        } catch {
            XCTAssertEqual(error as? ManagedConfigStoreError, .changed)
        }
        for directory in [left, right] {
            XCTAssertEqual(try FileManager.default.contentsOfDirectory(atPath: directory.path), [])
        }
    }

    func testLoadChecksInspectedExistenceAndRejectsInvalidUTF8() throws {
        let url = try scratch().appendingPathComponent("config.toml")
        XCTAssertThrowsError(try ManagedConfigStore.load(at: url, exists: true)) {
            XCTAssertEqual($0 as? ManagedConfigStoreError, .changed)
        }
        try Data([0xFF]).write(to: url)
        XCTAssertThrowsError(try ManagedConfigStore.load(at: url, exists: false)) {
            XCTAssertEqual($0 as? ManagedConfigStoreError, .changed)
        }
        XCTAssertThrowsError(try ManagedConfigStore.load(at: url, exists: true)) {
            XCTAssertEqual($0 as? ManagedConfigStoreError, .invalidUTF8)
        }
        let withBOM = Data([0xEF, 0xBB, 0xBF]) + Data("version = 1\n".utf8)
        try withBOM.write(to: url)
        XCTAssertEqual(try Data(ManagedConfigStore.load(at: url, exists: true).text.utf8), withBOM)
    }
}
