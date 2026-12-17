import Darwin
import Foundation
import Network

struct ManagedProcessResult: Sendable {
    let exitCode: Int32
    let stdout: Data
    let stderr: Data
}

typealias ManagedProcessRunner = @Sendable (URL, [String]) async throws -> ManagedProcessResult

enum ManagedProcess {
    private static let captureLimit = 256 * 1024

    static func run(_ executable: URL, _ arguments: [String]) async throws -> ManagedProcessResult {
        let timeout: Duration = switch arguments.prefix(2) {
        case ["launchd", "restart"]: .seconds(120)
        case ["launchd", "inspect"]: .seconds(10)
        default: .seconds(5)
        }
        return try await run(executable, arguments, timeout: timeout)
    }

    static func run(_ executable: URL, _ arguments: [String], timeout: Duration) async throws -> ManagedProcessResult {
        try Task.checkCancellation()
        let stdout = Pipe()
        let stderr = Pipe()
        let stdoutFD = stdout.fileHandleForReading.fileDescriptor
        let stderrFD = stderr.fileHandleForReading.fileDescriptor
        for fd in [stdoutFD, stderrFD] {
            guard fcntl(fd, F_SETFL, O_NONBLOCK) != -1 else { throw POSIXError(.EIO) }
        }
        let process = Process()
        process.executableURL = executable
        process.arguments = arguments
        process.standardInput = FileHandle.nullDevice
        process.standardOutput = stdout
        process.standardError = stderr
        let deadline = ContinuousClock.now + timeout
        try process.run()
        defer {
            if process.isRunning { _ = kill(process.processIdentifier, SIGKILL) }
        }
        try stdout.fileHandleForWriting.close()
        try stderr.fileHandleForWriting.close()

        var output = Data()
        var diagnostics = Data()
        var stdoutOpen = true
        var stderrOpen = true
        var buffer = [UInt8](repeating: 0, count: 8192)
        while true {
            try Task.checkCancellation()
            guard ContinuousClock.now < deadline else { throw ManagedLaunchdError.processTimedOut }
            let readStdout = stdoutOpen ? try drain(stdoutFD, into: &output, buffer: &buffer) : 0
            guard output.count <= captureLimit else { throw ManagedLaunchdError.invalidResponse }
            let readStderr = stderrOpen ? try drain(stderrFD, into: &diagnostics, buffer: &buffer) : 0
            stdoutOpen = readStdout != 0
            stderrOpen = readStderr != 0
            if !stdoutOpen && !stderrOpen && !process.isRunning {
                let exitCode = process.terminationReason == .exit ? process.terminationStatus : -process.terminationStatus
                return ManagedProcessResult(exitCode: exitCode, stdout: output, stderr: diagnostics)
            }
            if readStdout <= 0 && readStderr <= 0 {
                try await Task.sleep(for: .milliseconds(10))
            }
        }
    }

    private static func drain(_ fd: Int32, into capture: inout Data, buffer: inout [UInt8]) throws -> Int {
        // A descendant retaining a write end must not keep the caller waiting on EOF.
        let count = Darwin.read(fd, &buffer, buffer.count)
        if count > 0 {
            capture.append(contentsOf: buffer.prefix(min(count, captureLimit + 1 - capture.count)))
        } else if count < 0 && errno != EAGAIN && errno != EWOULDBLOCK && errno != EINTR {
            throw POSIXError(.EIO)
        }
        return count
    }
}

struct VerifiedLocalLaunchAgent: Equatable, Sendable {
    let binaryURL: URL
    let configURL: URL
    let configExists: Bool
    let origin: PhoenixOrigin
    let pid: Int32
    let build: BuildInfo
    let socketActivated: Bool
}

enum ManagedLaunchdError: LocalizedError, Equatable {
    case executableUnavailable
    case legacyCLI
    case processTimedOut
    case invalidCandidatePath
    case validatorDidNotComplete
    case validationFailed(String)
    case restartHandoffUnknown
    case statusUnavailable
    case unsupportedSchema(Int)
    case invalidResponse
    case invalidTransactionID
    case transactionMismatch
    case notLoopback
    case originMismatch
    case agentNotRunning
    case deploymentUnavailable
    case deploymentNotLocal
    case deploymentNotLaunchdManaged
    case buildMismatch
    case socketActivationMismatch

    var errorDescription: String? {
        switch self {
        case .executableUnavailable: "The installed Phoenix server executable is unavailable."
        case .legacyCLI: "Upgrade the local Phoenix server to edit its configuration or restart it here."
        case .processTimedOut: "The installed Phoenix server command did not respond in time."
        case .invalidCandidatePath: "The Phoenix validator needs a local candidate file."
        case .validatorDidNotComplete: "The installed Phoenix config validator did not complete."
        case .validationFailed(let diagnostic): diagnostic
        case .restartHandoffUnknown: "Phoenix could not confirm whether launchd accepted the restart. Check its status before trying again."
        case .statusUnavailable: "Phoenix could not read the status of this restart transaction."
        case .unsupportedSchema: "The installed Phoenix server returned an unsupported launchd response version."
        case .invalidResponse: "The installed Phoenix server did not return usable launchd information."
        case .invalidTransactionID, .transactionMismatch: "The installed Phoenix server did not identify the requested restart transaction."
        case .notLoopback: "Only a loopback connection can manage the local Phoenix server."
        case .originMismatch: "This connection does not match the local LaunchAgent’s origin."
        case .agentNotRunning: "The local Phoenix LaunchAgent is not loaded and running with a verified identity."
        case .deploymentUnavailable: "Authenticated deployment information is unavailable for this connection."
        case .deploymentNotLocal: "Phoenix does not report this connection as local."
        case .deploymentNotLaunchdManaged: "This connection does not report a launchd-managed installation."
        case .buildMismatch: "The connected server’s build differs from the local LaunchAgent’s build."
        case .socketActivationMismatch: "The connected server and local LaunchAgent do not both report socket activation."
        }
    }
}

struct LaunchdInspection: Decodable, Sendable {
    private struct ConfigFile: Decodable, Sendable {
        let path: String
        let exists: Bool
    }

    fileprivate let ok: Bool
    private let label: String
    private let loaded: Bool
    private let state: String?
    private let pid: Int32?
    private let binaryPath: String?
    private let configTOML: ConfigFile?
    private let reportedOrigin: String?
    private let runtimeIdentity: BuildInfo?
    private let socketActivated: Bool?

    private enum CodingKeys: String, CodingKey {
        case ok, label, loaded, state, pid
        case reportedOrigin = "origin"
        case binaryPath = "binary_path"
        case configTOML = "config_toml"
        case runtimeIdentity = "runtime"
        case socketActivated = "socket_activated"
    }

    func verify(origin: PhoenixOrigin, deployment: DeploymentInfo?) throws -> VerifiedLocalLaunchAgent {
        guard Self.isLoopback(origin) else { throw ManagedLaunchdError.notLoopback }
        guard label == "com.phoenix-ide.server", loaded, state == "running" || state == "active", let pid, pid > 0,
              let runtimeIdentity, Self.isCompleteBuild(runtimeIdentity) else {
            throw ManagedLaunchdError.agentNotRunning
        }
        guard let reportedOrigin, let inspectedOrigin = try? PhoenixOrigin(reportedOrigin),
              Self.isLoopback(inspectedOrigin), inspectedOrigin == origin else {
            throw ManagedLaunchdError.originMismatch
        }
        guard let binaryPath, let binaryURL = Self.fileURL(binaryPath),
              let configTOML, let configURL = Self.fileURL(configTOML.path) else {
            throw ManagedLaunchdError.invalidResponse
        }
        guard let deployment else { throw ManagedLaunchdError.deploymentUnavailable }
        guard deployment.localAccess else { throw ManagedLaunchdError.deploymentNotLocal }
        guard deployment.installationOwnership == .launchdManaged else {
            throw ManagedLaunchdError.deploymentNotLaunchdManaged
        }
        guard deployment.build == runtimeIdentity else { throw ManagedLaunchdError.buildMismatch }
        guard socketActivated == true, deployment.network.socketActivated else {
            throw ManagedLaunchdError.socketActivationMismatch
        }
        guard ok else { throw ManagedLaunchdError.invalidResponse }
        return VerifiedLocalLaunchAgent(
            binaryURL: binaryURL, configURL: configURL, configExists: configTOML.exists,
            origin: origin, pid: pid, build: runtimeIdentity, socketActivated: true
        )
    }

    private static func fileURL(_ path: String) -> URL? {
        guard path.hasPrefix("/"), path.count > 1, !path.hasSuffix("/"), !path.utf8.contains(0) else { return nil }
        return URL(fileURLWithPath: path, isDirectory: false)
    }

    static func isLoopback(_ origin: PhoenixOrigin) -> Bool {
        let host = URLComponents(url: origin.url, resolvingAgainstBaseURL: false)?.host
        if LoopbackAddressPolicy.allowsCleartextAttachedOrigin(host: host) { return true }
        return host.flatMap { IPv6Address($0.trimmingCharacters(in: CharacterSet(charactersIn: "[]"))) }?.isLoopback == true
    }

    fileprivate static func isCompleteBuild(_ build: BuildInfo) -> Bool {
        !build.version.isEmpty && build.gitSHA.utf8.count == 40 && build.gitSHA.utf8.allSatisfy {
            (48...57).contains($0) || (97...102).contains($0)
        }
    }
}

enum LaunchdRestartState: String, Decodable, Equatable, Sendable {
    case preparing, prepared, restarting, committed, unresolved
    case rejectedConcurrent = "rejected_concurrent"
    case preconditionFailed = "precondition_failed"
    case restartFailed = "restart_failed"
}

struct LaunchdRestartHandoff: Equatable, Sendable {
    let transactionID: String
    let state: LaunchdRestartState
    let expectedBuild: BuildInfo?
    let previousPID: Int32?
}

struct LaunchdRestartStatus: Equatable, Sendable {
    let transactionID: String
    let state: LaunchdRestartState
    let expectedBuild: BuildInfo?
    let previousPID: Int32?
    let runningPID: Int32?
}

struct ManagedLaunchdCLI: Sendable {
    private struct Schema: Decodable {
        let schemaVersion: Int
        enum CodingKeys: String, CodingKey { case schemaVersion = "schema_version" }
    }

    private struct CommandError: Decodable {
        let code: String
    }

    private struct RestartReport: Decodable {
        let ok: Bool
        let transactionID: String
        let state: LaunchdRestartState
        let statusPath: String
        let helperLabel: String?
        let expected: BuildInfo?
        let previousPID: Int32?
        let error: CommandError?

        enum CodingKeys: String, CodingKey {
            case ok, state, expected, error
            case transactionID = "transaction_id"
            case statusPath = "status_path"
            case helperLabel = "helper_label"
            case previousPID = "previous_pid"
        }
    }

    private struct StatusReport: Decodable {
        let ok: Bool
        let transaction: StatusTransaction?
        let terminal: Bool?
        let unresolved: Bool
        let activeRestartClaim: String?
        let error: CommandError?

        enum CodingKeys: String, CodingKey {
            case ok, transaction, terminal, unresolved, error
            case activeRestartClaim = "active_restart_claim"
        }
    }

    private struct StatusTransaction: Decodable {
        let transactionID: String
        let state: LaunchdRestartState
        let sourceKind: String
        let expectedVersion: String?
        let expectedGitSHA: String?
        let previousPID: Int32?
        let runningPID: Int32?

        enum CodingKeys: String, CodingKey {
            case state
            case transactionID = "transaction_id"
            case sourceKind = "source_kind"
            case expectedVersion = "expected_version"
            case expectedGitSHA = "expected_git_sha"
            case previousPID = "previous_pid"
            case runningPID = "running_pid"
        }

        var expectedBuild: BuildInfo? {
            guard let expectedVersion, let expectedGitSHA else { return nil }
            let build = BuildInfo(version: expectedVersion, gitSHA: expectedGitSHA)
            return LaunchdInspection.isCompleteBuild(build) ? build : nil
        }
    }

    static var installedBinaryURL: URL {
        FileManager.default.homeDirectoryForCurrentUser
            .appendingPathComponent(".phoenix-ide", isDirectory: true)
            .appendingPathComponent("phoenix-ide", isDirectory: false)
    }

    private let runner: ManagedProcessRunner

    init(runner: @escaping ManagedProcessRunner = ManagedProcess.run) {
        self.runner = runner
    }

    func inspect(using executable: URL? = nil) async throws -> LaunchdInspection {
        let result = try await invoke(executable ?? Self.installedBinaryURL, ["launchd", "inspect", "--json"])
        if Self.isLegacy(result) { throw ManagedLaunchdError.legacyCLI }
        let inspection = try Self.decode(LaunchdInspection.self, from: result.stdout)
        guard Self.matchesExit(inspection.ok, result) else { throw ManagedLaunchdError.invalidResponse }
        return inspection
    }

    func validateConfig(using executable: URL, candidate: URL) async throws {
        guard candidate.isFileURL, candidate.path.hasPrefix("/"), !candidate.hasDirectoryPath,
              !candidate.path.utf8.contains(0) else { throw ManagedLaunchdError.invalidCandidatePath }
        let result = try await invoke(executable, ["--validate-user-config", candidate.path])
        if Self.isLegacy(result) { throw ManagedLaunchdError.legacyCLI }
        switch result.exitCode {
        case 0: return
        case 1: throw ManagedLaunchdError.validationFailed(Self.validationDiagnostic(result.stderr, candidate: candidate))
        default: throw ManagedLaunchdError.validatorDidNotComplete
        }
    }

    func restart(using executable: URL) async throws -> LaunchdRestartHandoff {
        try Task.checkCancellation()
        guard Self.isExecutablePath(executable) else { throw ManagedLaunchdError.executableUnavailable }
        let result: ManagedProcessResult
        do {
            result = try await invoke(executable, ["launchd", "restart", "--json"])
        } catch {
            throw ManagedLaunchdError.restartHandoffUnknown
        }
        if Self.isLegacy(result) { throw ManagedLaunchdError.legacyCLI }
        guard let report = try? Self.decode(RestartReport.self, from: result.stdout),
              Self.validTransactionID(report.transactionID), Self.matchesExit(report.ok, result),
              report.statusPath.hasPrefix("/"), !report.statusPath.utf8.contains(0) else {
            throw ManagedLaunchdError.restartHandoffUnknown
        }
        if report.ok {
            guard report.state == .prepared, report.error == nil,
                  let helperLabel = report.helperLabel, !helperLabel.isEmpty,
                  let expected = report.expected, LaunchdInspection.isCompleteBuild(expected),
                  let previousPID = report.previousPID, previousPID > 0 else {
                throw ManagedLaunchdError.restartHandoffUnknown
            }
            return LaunchdRestartHandoff(
                transactionID: report.transactionID, state: .prepared, expectedBuild: expected, previousPID: previousPID
            )
        }
        guard report.error != nil, report.helperLabel == nil, report.expected == nil, report.previousPID == nil else {
            throw ManagedLaunchdError.restartHandoffUnknown
        }
        let state: LaunchdRestartState
        switch report.state {
        case .rejectedConcurrent, .preconditionFailed: state = report.state
        case .preparing: state = .unresolved
        default: throw ManagedLaunchdError.restartHandoffUnknown
        }
        return LaunchdRestartHandoff(
            transactionID: report.transactionID, state: state, expectedBuild: nil, previousPID: nil
        )
    }

    func status(using executable: URL, transactionID: String) async throws -> LaunchdRestartStatus {
        guard Self.validTransactionID(transactionID) else { throw ManagedLaunchdError.invalidTransactionID }
        let result = try await invoke(executable, ["launchd", "status", "--transaction", transactionID, "--json"])
        if Self.isLegacy(result) { throw ManagedLaunchdError.legacyCLI }
        let report = try Self.decode(StatusReport.self, from: result.stdout)
        guard Self.matchesExit(report.ok, result) else { throw ManagedLaunchdError.invalidResponse }
        if !report.ok {
            guard report.transaction == nil, report.terminal == nil,
                  let error = report.error, ["transaction_not_found", "status_unreadable"].contains(error.code) else {
                throw ManagedLaunchdError.invalidResponse
            }
            guard report.unresolved else { throw ManagedLaunchdError.statusUnavailable }
            guard report.activeRestartClaim == transactionID else { throw ManagedLaunchdError.invalidResponse }
            return LaunchdRestartStatus(
                transactionID: transactionID, state: .unresolved, expectedBuild: nil, previousPID: nil, runningPID: nil
            )
        }
        guard let transaction = report.transaction, let terminal = report.terminal, !report.unresolved,
              report.error == nil, transaction.sourceKind == "installed_restart" else {
            throw ManagedLaunchdError.invalidResponse
        }
        guard transaction.transactionID == transactionID else { throw ManagedLaunchdError.transactionMismatch }
        switch transaction.state {
        case .committed:
            guard terminal, transaction.expectedBuild != nil,
                  let previousPID = transaction.previousPID, previousPID > 0,
                  let runningPID = transaction.runningPID, runningPID > 0, runningPID != previousPID else {
                throw ManagedLaunchdError.invalidResponse
            }
        case .preparing, .prepared, .restarting:
            guard !terminal else { throw ManagedLaunchdError.invalidResponse }
        case .rejectedConcurrent, .preconditionFailed, .restartFailed:
            guard terminal else { throw ManagedLaunchdError.invalidResponse }
        case .unresolved:
            throw ManagedLaunchdError.invalidResponse
        }
        return LaunchdRestartStatus(
            transactionID: transaction.transactionID, state: transaction.state, expectedBuild: transaction.expectedBuild,
            previousPID: transaction.previousPID, runningPID: transaction.runningPID
        )
    }

    private func invoke(_ executable: URL, _ arguments: [String]) async throws -> ManagedProcessResult {
        guard Self.isExecutablePath(executable) else { throw ManagedLaunchdError.executableUnavailable }
        do {
            return try await runner(executable, arguments)
        } catch is CancellationError {
            throw CancellationError()
        } catch let error as ManagedLaunchdError {
            throw error
        } catch {
            throw ManagedLaunchdError.executableUnavailable
        }
    }

    private static func isExecutablePath(_ url: URL) -> Bool {
        url.isFileURL && url.path.hasPrefix("/") && !url.hasDirectoryPath && !url.path.utf8.contains(0)
    }

    private static func matchesExit(_ ok: Bool, _ result: ManagedProcessResult) -> Bool {
        result.exitCode == (ok ? 0 : 1)
    }

    private static func validationDiagnostic(_ stderr: Data, candidate: URL) -> String {
        // Rust diagnostics can echo config values, keys and whole TOML lines. Classify them
        // without including raw stderr (or stdout) in the error shown to the user.
        let lines = String(decoding: stderr.prefix(8192), as: UTF8.self).split(whereSeparator: \.isNewline)
        let path = candidate.path
        if lines.contains(where: { $0.hasPrefix("\(path): Cannot read Phoenix config:") }) {
            return "Phoenix could not read the candidate config.toml."
        }
        if lines.contains(where: { $0.hasPrefix("\(path): Unsupported Phoenix config version ") }) {
            return "Phoenix requires version = 1 in config.toml."
        }
        if lines.contains(where: { $0.hasPrefix("\(path) defines models but PHOENIX_LLM_MODELS is also set;") }) {
            return "Use either config.toml models or PHOENIX_LLM_MODELS, not both."
        }
        let mcpPrefix = "Invalid Phoenix TOML or mcp_servers table at \(path):"
        if let match = lines.first(where: { $0.hasPrefix(mcpPrefix) }),
           let line = Int(match.dropFirst(mcpPrefix.count)), (1...999_999).contains(line) {
            return "Check the TOML syntax or mcp_servers table at line \(line)."
        }
        if lines.contains(where: { $0.hasPrefix("\(path): Invalid Phoenix config:") }) {
            return "Phoenix rejected config.toml. Check the TOML syntax and field names and types."
        }
        return "Phoenix rejected config.toml. Check the settings you changed."
    }

    private static func decode<T: Decodable>(_ type: T.Type, from data: Data) throws -> T {
        let decoder = JSONDecoder()
        guard let schema = try? decoder.decode(Schema.self, from: data) else { throw ManagedLaunchdError.invalidResponse }
        guard schema.schemaVersion == 1 else { throw ManagedLaunchdError.unsupportedSchema(schema.schemaVersion) }
        guard let report = try? decoder.decode(type, from: data) else { throw ManagedLaunchdError.invalidResponse }
        return report
    }

    private static func isLegacy(_ result: ManagedProcessResult) -> Bool {
        result.exitCode == 1 && result.stdout.isEmpty
            && String(decoding: result.stderr, as: UTF8.self).trimmingCharacters(in: .newlines)
                == #"Error: "usage: phoenix_ide [--migrate-only]""#
    }

    private static func validTransactionID(_ id: String) -> Bool {
        func isASCIIAlphanumeric(_ byte: UInt8) -> Bool {
            (48...57).contains(byte) || (65...90).contains(byte) || (97...122).contains(byte)
        }
        let bytes = id.utf8
        guard let first = bytes.first, bytes.count <= 128, isASCIIAlphanumeric(first) else { return false }
        return bytes.allSatisfy { isASCIIAlphanumeric($0) || $0 == 45 || $0 == 46 || $0 == 95 }
    }
}
