import Foundation
import Testing
@testable import PhoenixMacCore

struct ManagedLaunchdCLITests {
    private static let binary = URL(fileURLWithPath: "/fixture/phoenix-ide")
    private static let config = URL(fileURLWithPath: "/fixture/With Space/config.toml")
    private static let build = BuildInfo(version: "0.13.2", gitSHA: String(repeating: "a", count: 40))
    private static let transaction = "20261215T000000Z-abc12345"

    @Test func inspectionUsesBootstrapPathAndKeepsExactConfigPath() async throws {
        let cli = ManagedLaunchdCLI { executable, arguments in
            #expect(executable == ManagedLaunchdCLI.installedBinaryURL)
            #expect(arguments == ["launchd", "inspect", "--json"])
            return Self.inspection(configExists: false)
        }
        let inspection = try await cli.inspect()
        let origin = try PhoenixOrigin("https://LOCALHOST:443/")
        let agent = try inspection.verify(origin: origin, deployment: Self.deployment())

        #expect(agent.binaryURL == Self.binary)
        #expect(agent.configURL == Self.config)
        #expect(agent.configExists == false)
        #expect(agent.origin == origin)
        #expect(agent.pid == 108)
        #expect(agent.build == Self.build)
        #expect(agent.socketActivated)
    }

    @Test func inspectionUsesExplicitInstalledExecutable() async throws {
        let cli = ManagedLaunchdCLI { executable, arguments in
            #expect(executable == Self.binary)
            #expect(arguments == ["launchd", "inspect", "--json"])
            return Self.inspection(origin: "https://localhost:8031")
        }
        let inspection = try await cli.inspect(using: Self.binary)
        let agent = try inspection.verify(
            origin: PhoenixOrigin("https://localhost:8031"), deployment: Self.deployment()
        )
        #expect(agent.configExists)
    }

    @Test(arguments: [
        ("https://phoenix.example", ManagedLaunchdError.notLoopback),
        ("http://localhost", .originMismatch),
        ("https://localhost:8031", .originMismatch),
        ("https://127.0.0.1", .originMismatch),
    ]) func requiresExactLoopbackOrigin(rawOrigin: String, error: ManagedLaunchdError) async throws {
        let inspection = try await Self.fixtureCLI(Self.inspection()).inspect()
        let origin = try PhoenixOrigin(rawOrigin)
        #expect(throws: error) {
            try inspection.verify(origin: origin, deployment: Self.deployment())
        }
    }

    @Test func requiresFreshAuthenticatedDeploymentEvidence() async throws {
        let inspection = try await Self.fixtureCLI(Self.inspection()).inspect()
        let origin = try PhoenixOrigin("https://localhost")
        let mismatched: [(DeploymentInfo?, ManagedLaunchdError)] = [
            (nil, .deploymentUnavailable),
            (Self.deployment(localAccess: false), .deploymentNotLocal),
            (Self.deployment(owner: .development), .deploymentNotLaunchdManaged),
            (Self.deployment(build: BuildInfo(version: Self.build.version, gitSHA: String(repeating: "b", count: 40))), .buildMismatch),
            (Self.deployment(build: BuildInfo(version: "0.13.1", gitSHA: Self.build.gitSHA)), .buildMismatch),
            (Self.deployment(socketActivated: false), .socketActivationMismatch),
        ]
        for (evidence, error) in mismatched {
            #expect(throws: error) { try inspection.verify(origin: origin, deployment: evidence) }
        }
    }

    @Test func refusesUnloadedWrongOrUnidentifiedAgent() async throws {
        let origin = try PhoenixOrigin("https://localhost")
        let results = [
            Self.inspection(label: "com.other.server"),
            Self.inspection(ok: false, exitCode: 1, loaded: false, pid: "null"),
            Self.inspection(pid: "0"),
            Self.inspection(sha: "short-sha"),
        ]
        for result in results {
            let inspection = try await Self.fixtureCLI(result).inspect()
            #expect(throws: ManagedLaunchdError.agentNotRunning) {
                try inspection.verify(origin: origin, deployment: Self.deployment())
            }
        }
    }

    @Test func refusesRelativeConfigPathAndUnactivatedSocket() async throws {
        let origin = try PhoenixOrigin("https://localhost")
        let relative = try await Self.fixtureCLI(Self.inspection(configPath: "config.toml")).inspect()
        #expect(throws: ManagedLaunchdError.invalidResponse) {
            try relative.verify(origin: origin, deployment: Self.deployment())
        }
        let inactive = try await Self.fixtureCLI(Self.inspection(ok: false, exitCode: 1, socketActivated: false)).inspect()
        #expect(throws: ManagedLaunchdError.socketActivationMismatch) {
            try inactive.verify(origin: origin, deployment: Self.deployment(socketActivated: false))
        }
    }

    @Test func recognizesOnlyKnownLegacyParserResponse() async {
        let legacy = Self.response("", exitCode: 1, stderr: #"Error: "usage: phoenix_ide [--migrate-only]""# + "\n")
        await #expect(throws: ManagedLaunchdError.legacyCLI) {
            try await Self.fixtureCLI(legacy).inspect()
        }
        for bad in [Self.response("not JSON"), Self.response("{}", exitCode: 1, stderr: "unknown command"), Self.response("{\"schema_version\":1}")] {
            await #expect(throws: ManagedLaunchdError.invalidResponse) {
                try await Self.fixtureCLI(bad).inspect()
            }
        }
        await #expect(throws: ManagedLaunchdError.unsupportedSchema(2)) {
            try await Self.fixtureCLI(Self.response("{\"schema_version\":2}")).inspect()
        }
        let missing = ManagedLaunchdCLI { _, _ in throw CocoaError(.fileNoSuchFile) }
        await #expect(throws: ManagedLaunchdError.executableUnavailable) {
            try await missing.inspect()
        }
    }

    @Test func restartHandoffAndStatusUseExactTransport() async throws {
        let cli = ManagedLaunchdCLI { executable, arguments in
            #expect(executable == Self.binary)
            if arguments == ["launchd", "restart", "--json"] {
                return Self.handoffReport("prepared")
            }
            #expect(arguments == ["launchd", "status", "--transaction", Self.transaction, "--json"])
            return Self.statusReport("committed", terminal: true, runningPID: "110")
        }
        let handoff = try await cli.restart(using: Self.binary)
        #expect(handoff.state == .prepared)
        #expect(handoff.transactionID == Self.transaction)
        #expect(handoff.previousPID == 108)
        #expect(handoff.expectedBuild == Self.build)

        let status = try await cli.status(using: Self.binary, transactionID: handoff.transactionID)
        #expect(status.state == .committed)
        #expect(status.expectedBuild == Self.build)
        #expect(status.previousPID == 108)
        #expect(status.runningPID == 110)
    }

    @Test func failsClosedWhenInspectionIsNotOKOrDisagreesWithExit() async throws {
        let failed = try await Self.fixtureCLI(Self.inspection(ok: false, exitCode: 1)).inspect()
        #expect(throws: ManagedLaunchdError.invalidResponse) {
            try failed.verify(origin: PhoenixOrigin("https://localhost"), deployment: Self.deployment())
        }
        for result in [Self.inspection(ok: false), Self.inspection(exitCode: 1)] {
            await #expect(throws: ManagedLaunchdError.invalidResponse) {
                try await Self.fixtureCLI(result).inspect()
            }
        }
    }

    @Test(arguments: [LaunchdRestartState.rejectedConcurrent, .preconditionFailed])
    func keepsStructuredNonzeroHandoffFailure(state: LaunchdRestartState) async throws {
        let result = Self.handoffReport(state.rawValue, ok: false, exitCode: 1)
        let handoff = try await Self.fixtureCLI(result).restart(using: Self.binary)
        #expect(handoff.state == state)
        #expect(handoff.transactionID == Self.transaction)
        #expect(handoff.expectedBuild == nil)
        #expect(handoff.previousPID == nil)
    }

    @Test func ambiguousHandoffIsNotAConfirmedRejection() async throws {
        let indeterminate = Self.handoffReport("preparing", ok: false, exitCode: 1)
        let handoff = try await Self.fixtureCLI(indeterminate).restart(using: Self.binary)
        #expect(handoff.state == .unresolved)
        #expect(handoff.transactionID == Self.transaction)

        for result in [
            Self.response("", exitCode: 1),
            Self.handoffReport("prepared", exitCode: 1),
            Self.handoffReport("prepared", expectedSHA: "short"),
            Self.handoffReport("restart_failed", ok: false, exitCode: 1),
        ] {
            await #expect(throws: ManagedLaunchdError.restartHandoffUnknown) {
                try await Self.fixtureCLI(result).restart(using: Self.binary)
            }
        }
        let timedOut = ManagedLaunchdCLI { _, _ in throw ManagedLaunchdError.processTimedOut }
        await #expect(throws: ManagedLaunchdError.restartHandoffUnknown) {
            try await timedOut.restart(using: Self.binary)
        }
        await #expect(throws: ManagedLaunchdError.processTimedOut) {
            try await timedOut.inspect(using: Self.binary)
        }
    }

    @Test(arguments: [LaunchdRestartState.rejectedConcurrent, .preconditionFailed, .restartFailed])
    func statusExitZeroMeansReadableNotSuccessful(state: LaunchdRestartState) async throws {
        let readable = Self.statusReport(state.rawValue, terminal: true)
        let status = try await Self.fixtureCLI(readable).status(using: Self.binary, transactionID: Self.transaction)
        #expect(status.state == state)
    }

    @Test(arguments: [LaunchdRestartState.preparing, .prepared, .restarting])
    func readsNonterminalStatus(state: LaunchdRestartState) async throws {
        let readable = Self.statusReport(state.rawValue, terminal: false)
        let status = try await Self.fixtureCLI(readable).status(using: Self.binary, transactionID: Self.transaction)
        #expect(status.state == state)
    }

    @Test(arguments: ["transaction_not_found", "status_unreadable"])
    func unresolvedMeansMissingOrUnreadableStatusWithMatchingClaim(code: String) async throws {
        let unresolved = Self.statusLookupFailure(code, unresolved: true)
        let status = try await Self.fixtureCLI(unresolved).status(using: Self.binary, transactionID: Self.transaction)
        #expect(status.state == .unresolved)
        #expect(status.transactionID == Self.transaction)

        let unavailable = Self.statusLookupFailure(code, unresolved: false)
        await #expect(throws: ManagedLaunchdError.statusUnavailable) {
            try await Self.fixtureCLI(unavailable).status(using: Self.binary, transactionID: Self.transaction)
        }
    }

    @Test func unknownOrUnboundStatusCannotClaimCommit() async {
        let mismatch = Self.fixtureCLI(Self.statusReport("committed", terminal: true, transactionID: "different", runningPID: "110"))
        await #expect(throws: ManagedLaunchdError.transactionMismatch) {
            try await mismatch.status(using: Self.binary, transactionID: Self.transaction)
        }
        let statuses = [
            Self.statusReport("committed", terminal: true, runningPID: "108"),
            Self.statusReport("committed", terminal: true),
            Self.statusReport("committed", terminal: false, runningPID: "110"),
            Self.statusReport("committed", terminal: true, exitCode: 1, runningPID: "110"),
            Self.statusReport("restart_failed", terminal: false),
            Self.statusReport("restarting", terminal: true),
            Self.statusReport("committed", terminal: true, runningPID: "110", sourceKind: "deploy"),
            Self.statusReport("unknown", terminal: true),
            Self.statusReport("unresolved", terminal: true),
        ]
        for result in statuses {
            await #expect(throws: ManagedLaunchdError.invalidResponse) {
                try await Self.fixtureCLI(result).status(using: Self.binary, transactionID: Self.transaction)
            }
        }
        let noInvocation = ManagedLaunchdCLI { _, _ in
            Issue.record("Invalid transaction IDs must not reach the process runner")
            return Self.response("")
        }
        await #expect(throws: ManagedLaunchdError.invalidTransactionID) {
            try await noInvocation.status(using: Self.binary, transactionID: "../restart")
        }
    }

    @Test func validatorUsesExactCandidatePathAndIgnoresWarningsOnSuccess() async throws {
        let cli = ManagedLaunchdCLI { executable, arguments in
            #expect(executable == Self.binary)
            #expect(arguments == ["--validate-user-config", Self.config.path])
            return Self.response("", stderr: "WARN: ignored retired model")
        }
        try await cli.validateConfig(using: Self.binary, candidate: Self.config)
    }

    @Test func validationRejectionOmitsCandidateTextEvenFromTheFirstLine() async {
        let secret = "fixture-token-not-for-display"
        let response = Self.response(secret, exitCode: 1, stderr: """
        \(Self.config.path): Invalid Phoenix config: unknown field `\(secret)`
        8 | api_key = "\(secret)"
        """)
        await #expect(throws: ManagedLaunchdError.validationFailed("Phoenix rejected config.toml. Check the TOML syntax and field names and types.")) {
            try await Self.fixtureCLI(response).validateConfig(using: Self.binary, candidate: Self.config)
        }
        let unknown = Self.response(secret, exitCode: 1, stderr: String(repeating: secret, count: 1000))
        await #expect(throws: ManagedLaunchdError.validationFailed("Phoenix rejected config.toml. Check the settings you changed.")) {
            try await Self.fixtureCLI(unknown).validateConfig(using: Self.binary, candidate: Self.config)
        }
    }

    @Test func validatorReportsOnlyTheSafeLineNumberFromAnMCPDiagnostic() async {
        let failure = Self.response("", exitCode: 1, stderr: "Invalid Phoenix TOML or mcp_servers table at \(Self.config.path):42")
        await #expect(throws: ManagedLaunchdError.validationFailed("Check the TOML syntax or mcp_servers table at line 42.")) {
            try await Self.fixtureCLI(failure).validateConfig(using: Self.binary, candidate: Self.config)
        }
    }

    @Test func processRunnerCapturesBothStreamsAndTimesOut() async throws {
        let shell = URL(fileURLWithPath: "/bin/sh")
        let result = try await ManagedProcess.run(shell, ["-c", "printf output; printf diagnostic >&2; exit 7"], timeout: .seconds(2))
        #expect(result.exitCode == 7)
        #expect(result.stdout == Data("output".utf8))
        #expect(result.stderr == Data("diagnostic".utf8))

        let signalled = try await ManagedProcess.run(shell, ["-c", "kill -HUP $$"], timeout: .seconds(2))
        #expect(signalled.exitCode != 1)

        let head = URL(fileURLWithPath: "/usr/bin/head")
        await #expect(throws: ManagedLaunchdError.invalidResponse) {
            try await ManagedProcess.run(head, ["-c", "262145", "/dev/zero"], timeout: .seconds(2))
        }

        let sleep = URL(fileURLWithPath: "/bin/sleep")
        await #expect(throws: ManagedLaunchdError.processTimedOut) {
            try await ManagedProcess.run(sleep, ["2"], timeout: .milliseconds(100))
        }
    }

    private static func fixtureCLI(_ result: ManagedProcessResult) -> ManagedLaunchdCLI {
        ManagedLaunchdCLI { _, _ in result }
    }

    private static func inspection(
        ok: Bool = true, exitCode: Int32 = 0,
        label: String = "com.phoenix-ide.server", loaded: Bool = true, pid: String = "108",
        origin: String = "https://localhost:443", configPath: String = config.path, configExists: Bool = true,
        sha: String = build.gitSHA, socketActivated: Bool = true
    ) -> ManagedProcessResult {
        let runtime = loaded ? #"{"version":"\#(build.version)","git_sha":"\#(sha)"}"# : "null"
        let problem = loaded ? "not_restartable" : "not_loaded"
        return response("""
        {
          "schema_version": 1, "ok": \(ok), "label": "\(label)", "loaded": \(loaded), "pid": \(pid),
          "state": \(loaded ? #""running""# : "null"), "keep_alive": true,
          "binary_path": "\(binary.path)", "origin": "\(origin)",
          "plist_path": "/fixture/com.phoenix-ide.server.plist",
          "config_toml": {"path": "\(configPath)", "exists": \(configExists)},
          "runtime": \(runtime), "socket_activated": \(loaded ? String(socketActivated) : "null"),
          "problems": \(ok ? "[]" : #"[{"code":"\#(problem)","message":"fixture problem"}]"#)
        }
        """, exitCode: exitCode)
    }

    private static func deployment(
        localAccess: Bool = true, owner: InstallationOwnership = .launchdManaged,
        build: BuildInfo = build, socketActivated: Bool = true
    ) -> DeploymentInfo {
        DeploymentInfo(
            build: build,
            network: NetworkInfo(bindAddress: "127.0.0.1:443", socketActivated: socketActivated, tls: TLSInfo(enabled: true, mode: nil)),
            instanceID: nil, localAccess: localAccess, installationOwnership: owner
        )
    }

    private static func handoffReport(
        _ state: String, ok: Bool = true, exitCode: Int32 = 0, expectedSHA: String = build.gitSHA
    ) -> ManagedProcessResult {
        let expected = ok ? #"{"version":"\#(build.version)","git_sha":"\#(expectedSHA)"}"# : "null"
        let code = state == "rejected_concurrent" ? "concurrent_operation" : "internal"
        let error = ok ? "null" : #"{"code":"\#(code)","message":"fixture failure"}"#
        return response("""
        {
          "schema_version": 1, "ok": \(ok), "transaction_id": "\(transaction)", "state": "\(state)",
          "status_path": "/fixture/\(transaction)/status.json", "error": \(error),
          "helper_label": \(ok ? #""com.phoenix-ide.restart.fixture""# : "null"),
          "previous_pid": \(ok ? "108" : "null"), "expected": \(expected)
        }
        """, exitCode: exitCode)
    }

    private static func statusReport(
        _ state: String, terminal: Bool, exitCode: Int32 = 0, transactionID: String = transaction,
        runningPID: String = "null", sourceKind: String = "installed_restart"
    ) -> ManagedProcessResult {
        response("""
        {
          "schema_version": 1, "ok": true, "terminal": \(terminal), "unresolved": false,
          "active_restart_claim": null, "active_deploy_claim": null, "deploy": null, "error": null,
          "transaction": {
            "transaction_id": "\(transactionID)", "state": "\(state)", "source_kind": "\(sourceKind)",
            "expected_version": "\(build.version)", "expected_git_sha": "\(build.gitSHA)",
            "previous_pid": 108, "running_pid": \(runningPID), "failure": null,
            "created_at": "2026-12-15T00:00:00Z", "updated_at": "2026-12-15T00:00:01Z"
          }
        }
        """, exitCode: exitCode)
    }

    private static func statusLookupFailure(_ code: String, unresolved: Bool) -> ManagedProcessResult {
        response("""
        {
          "schema_version": 1, "ok": false, "terminal": null, "unresolved": \(unresolved),
          "active_restart_claim": \(unresolved ? #""\#(transaction)""# : "null"),
          "active_deploy_claim": null, "deploy": null, "transaction": null,
          "error": {"code": "\(code)", "message": "fixture failure"}
        }
        """, exitCode: 1)
    }

    private static func response(_ stdout: String, exitCode: Int32 = 0, stderr: String = "") -> ManagedProcessResult {
        ManagedProcessResult(exitCode: exitCode, stdout: Data(stdout.utf8), stderr: Data(stderr.utf8))
    }
}
