import Foundation
import Combine
import Darwin

struct FailureState: Equatable {
    let version: VersionInfo?
    let message: String
    let suggestedOrigin: PhoenixOrigin?

    init(version: VersionInfo?, message: String, suggestedOrigin: PhoenixOrigin? = nil) {
        self.version = version
        self.message = message
        self.suggestedOrigin = suggestedOrigin
    }
}

struct ConnectionLogBuffer: Equatable {
    static let oversizedRecordMarker = "[TRUNCATED oversized log record]"

    private(set) var completeLines: [String] = []
    private(set) var pendingBytes = Data()
    private(set) var discardingOversizedRecord = false
    let maxLines: Int
    let maxRecordBytes: Int

    init(maxLines: Int = 80, maxRecordBytes: Int = 64 * 1024) {
        self.maxLines = maxLines
        self.maxRecordBytes = maxRecordBytes
    }

    var pendingFragment: String {
        String(decoding: pendingBytes, as: UTF8.self)
    }

    mutating func append(_ data: Data, redact: (String) -> String) -> [String] {
        guard !data.isEmpty else { return [] }

        var emitted: [String] = []
        for byte in data {
            if discardingOversizedRecord {
                if byte == 0x0A {
                    emitted.append(Self.oversizedRecordMarker)
                    discardingOversizedRecord = false
                }
                continue
            }
            if byte == 0x0A {
                var normalized = pendingBytes
                pendingBytes.removeAll(keepingCapacity: true)
                if normalized.last == 0x0D { normalized.removeLast() }
                emitted.append(redact(String(decoding: normalized, as: UTF8.self)))
            } else if pendingBytes.count < maxRecordBytes {
                pendingBytes.append(byte)
            } else {
                pendingBytes.removeAll(keepingCapacity: true)
                discardingOversizedRecord = true
            }
        }

        if !emitted.isEmpty {
            completeLines.append(contentsOf: emitted)
            if completeLines.count > maxLines {
                completeLines = Array(completeLines.suffix(maxLines))
            }
        }
        return emitted
    }

    mutating func appendDiagnosticLine(_ line: String) {
        completeLines.append(line)
        if completeLines.count > maxLines {
            completeLines = Array(completeLines.suffix(maxLines))
        }
    }

    mutating func flushPending(redact: (String) -> String) -> String? {
        if discardingOversizedRecord {
            discardingOversizedRecord = false
            pendingBytes.removeAll(keepingCapacity: true)
            completeLines.append(Self.oversizedRecordMarker)
            if completeLines.count > maxLines { completeLines = Array(completeLines.suffix(maxLines)) }
            return Self.oversizedRecordMarker
        }
        guard !pendingBytes.isEmpty else { return nil }
        let redacted = redact(String(decoding: pendingBytes, as: UTF8.self))
        pendingBytes.removeAll(keepingCapacity: true)
        completeLines.append(redacted)
        if completeLines.count > maxLines {
            completeLines = Array(completeLines.suffix(maxLines))
        }
        return redacted
    }
}

enum ServerIdentityError: Error, Equatable {
    case tls(String)
    case wrongService(String)
    case unavailable(String)
    case redirected(String)
}

struct IdentityHTTPStatusError: LocalizedError, Equatable {
    let statusCode: Int

    var errorDescription: String? { "Phoenix identity endpoint returned HTTP \(statusCode)." }
}

func classifyServerIdentityError(_ error: Error) -> ServerIdentityError {
    if let identity = error as? ServerIdentityError {
        return identity
    }
    if let urlError = error as? URLError, isCertificateURLError(urlError.code) {
        return .tls(urlError.localizedDescription)
    }
    if let decoding = error as? DecodingError {
        return .wrongService(String(describing: decoding))
    }
    if let status = error as? IdentityHTTPStatusError,
       status.statusCode == 404 || status.statusCode == 405 {
        return .wrongService(status.localizedDescription)
    }
    return .unavailable(error.localizedDescription)
}

final class RedirectRejectingURLSessionDelegate: NSObject, URLSessionTaskDelegate {
    private let expectedOrigin: PhoenixOrigin

    init(expectedOrigin: PhoenixOrigin) {
        self.expectedOrigin = expectedOrigin
    }

    func urlSession(
        _ session: URLSession,
        task: URLSessionTask,
        willPerformHTTPRedirection response: HTTPURLResponse,
        newRequest request: URLRequest,
        completionHandler: @escaping (URLRequest?) -> Void
    ) {
        guard let redirectedURL = request.url else {
            completionHandler(nil)
            return
        }
        if expectedOrigin.exactlyMatches(redirectedURL) {
            completionHandler(request)
        } else {
            completionHandler(nil)
        }
    }
}

func isCertificateURLError(_ code: URLError.Code) -> Bool {
    switch code {
    case .secureConnectionFailed,
         .serverCertificateHasBadDate,
         .serverCertificateUntrusted,
         .serverCertificateHasUnknownRoot,
         .serverCertificateNotYetValid,
         .clientCertificateRejected,
         .clientCertificateRequired:
        true
    default:
        false
    }
}

@MainActor
struct ConnectionErrorViewModel: Equatable {
    let message: String
    let allowsReconnect: Bool
    let suggestedOrigin: PhoenixOrigin?

    init(message: String, allowsReconnect: Bool, suggestedOrigin: PhoenixOrigin? = nil) {
        self.message = message
        self.allowsReconnect = allowsReconnect
        self.suggestedOrigin = suggestedOrigin
    }
}

@MainActor
enum ConnectionState: Equatable {
    case stopped
    case resolving
    case startingSidecar
    case identityVerified(VersionInfo)
    case authenticationRequired(VersionInfo)
    case verifyingDeployment(VersionInfo)
    case ready(VersionInfo, DeploymentInfo)
    case stopping
    case restarting
    case unavailable(FailureState)
    case tlsFailure(FailureState)
    case wrongService(FailureState)
    case failed(FailureState)

    var displayName: String {
        switch self {
        case .stopped: "Stopped"
        case .resolving: "Connecting"
        case .startingSidecar: "Starting bundled Phoenix"
        case .identityVerified: "Phoenix found"
        case .authenticationRequired: "Sign in required"
        case .verifyingDeployment: "Verifying deployment"
        case .ready: "Ready"
        case .stopping: "Stopping"
        case .restarting: "Restarting"
        case .unavailable: "Unavailable"
        case .tlsFailure: "TLS trust failure"
        case .wrongService: "Wrong service"
        case .failed: "Failed"
        }
    }

    var canDisplayWebView: Bool {
        switch self {
        case .identityVerified, .authenticationRequired, .ready: true
        default: false
        }
    }

    var failureViewModel: ConnectionErrorViewModel? {
        switch self {
        case .failed(let failure), .unavailable(let failure), .tlsFailure(let failure), .wrongService(let failure):
            return ConnectionErrorViewModel(
                message: failure.message,
                allowsReconnect: true,
                suggestedOrigin: failure.suggestedOrigin
            )
        default:
            return nil
        }
    }

    var versionInfo: VersionInfo? {
        switch self {
        case .identityVerified(let value), .authenticationRequired(let value), .verifyingDeployment(let value): value
        case .ready(let value, _): value
        case .failed(let failure), .unavailable(let failure), .tlsFailure(let failure), .wrongService(let failure): failure.version
        default: nil
        }
    }

    var deploymentInfo: DeploymentInfo? {
        switch self {
        case .ready(_, let deployment): deployment
        default: nil
        }
    }
}

struct ServerStatusSnapshot {
    let state: ConnectionState
    let mode: ServerModeKind?
    let origin: String?
    let version: String?
    let gitSHA: String?
    let ownership: String?
    let bindAddress: String?
    let tlsEnabled: Bool?
    let socketActivated: Bool?
    let localAccess: Bool?
    let instanceID: String?
    let processID: Int32?
    let executablePath: String?
    let databasePath: String?
    let userConfigPath: String?
    let phoenixLogPath: String?
    let fatalLogPath: String?
    let logPath: String?
    let recentLogLines: [String]
}

private struct LaunchedBundledInstance {
    let configuration: BundledServerConfiguration
    let instanceID: UUID
}

func deploymentMatchesBundledInstance(_ deployment: DeploymentInfo?, instanceID: UUID?) -> Bool {
    guard let instanceID,
          let reported = deployment?.instanceID.flatMap(UUID.init(uuidString:)) else { return false }
    return reported == instanceID
}

actor SidecarLogRecorder {
    struct Snapshot: Equatable {
        let logAppend: Data
        let recentLines: [String]
    }

    nonisolated static func defaultRedact(_ line: String) -> String {
        let sensitiveNames = [
            "ANTHROPIC_API_KEY", "OPENAI_API_KEY", "PHOENIX_PASSWORD", "secret",
            "authorization", "bearer", "token", "api_key", "apikey", "password",
        ]
        let lowercased = line.lowercased()
        guard sensitiveNames.contains(where: { lowercased.contains($0.lowercased()) }) else { return line }
        if let separator = line.firstIndex(where: { $0 == "=" || $0 == ":" }) {
            return String(line[...separator]) + " [REDACTED]"
        }
        return "[REDACTED sensitive log line]"
    }

    private let writer: RollingLogWriter?
    private let snapshotSink: @Sendable ([String]) async -> Void
    private let maxPendingChunks: Int
    private let exactSecretValues: [String]
    private var buffer = ConnectionLogBuffer()
    private var pendingChunks: [Data] = []
    private var droppedChunkCount = 0
    private var operation: UUID?
    private var discardUntilRecordBoundary = false

    init(
        writer: RollingLogWriter? = nil,
        maxPendingChunks: Int = 32,
        exactSecretValues: [String] = [],
        snapshotSink: @escaping @Sendable ([String]) async -> Void = { _ in }
    ) {
        self.writer = writer
        self.maxPendingChunks = max(1, maxPendingChunks)
        self.exactSecretValues = exactSecretValues.filter { !$0.isEmpty }
        self.snapshotSink = snapshotSink
    }

    func reset(operation: UUID) async {
        self.operation = operation
        pendingChunks.removeAll(keepingCapacity: true)
        droppedChunkCount = 0
        discardUntilRecordBoundary = false
        buffer = ConnectionLogBuffer()
        if let writer {
            _ = try? writer.openForAppend()
        }
        await snapshotSink(buffer.completeLines)
    }

    func enqueue(_ data: Data, operation: UUID) {
        guard self.operation == operation, !data.isEmpty else { return }
        if pendingChunks.count >= maxPendingChunks {
            pendingChunks.removeFirst(pendingChunks.count - maxPendingChunks + 1)
            droppedChunkCount += 1
            discardUntilRecordBoundary = true
        }
        pendingChunks.append(data)
    }

    func noteDroppedChunks(_ count: Int, operation: UUID) {
        guard self.operation == operation, count > 0 else { return }
        droppedChunkCount += count
        discardUntilRecordBoundary = true
    }

    func drain(operation: UUID) async -> [Snapshot] {
        guard self.operation == operation else { return [] }
        var snapshots: [Snapshot] = []
        while !pendingChunks.isEmpty {
            var chunk = pendingChunks.removeFirst()
            if discardUntilRecordBoundary {
                guard let newline = chunk.firstIndex(of: 0x0A) else { continue }
                chunk.removeSubrange(...newline)
                discardUntilRecordBoundary = false
            }
            if droppedChunkCount > 0 {
                let droppedLine = droppedChunkCount == 1
                    ? "[Phoenix dropped 1 sidecar log chunk before recording]"
                    : "[Phoenix dropped \(droppedChunkCount) sidecar log chunks before recording]"
                let droppedData = Data((droppedLine + "\n").utf8)
                let writeFailure = appendToLogFailure(droppedData)
                buffer.appendDiagnosticLine(droppedLine)
                if let writeFailure { buffer.appendDiagnosticLine(writeFailure) }
                await snapshotSink(buffer.completeLines)
                snapshots.append(Snapshot(logAppend: droppedData, recentLines: buffer.completeLines))
                droppedChunkCount = 0
            }
            let emitted = buffer.append(chunk, redact: redact)
            guard !emitted.isEmpty else { continue }
            let append = Data((emitted.joined(separator: "\n") + "\n").utf8)
            if let writeFailure = appendToLogFailure(append) {
                buffer.appendDiagnosticLine(writeFailure)
            }
            let lines = buffer.completeLines
            await snapshotSink(lines)
            snapshots.append(Snapshot(logAppend: append, recentLines: lines))
        }
        return snapshots
    }

    func finishPending(operation: UUID) async -> Snapshot? {
        guard self.operation == operation else { return nil }
        _ = await drain(operation: operation)
        if droppedChunkCount > 0 {
            let droppedLine = droppedChunkCount == 1
                ? "[Phoenix dropped 1 sidecar log chunk before recording]"
                : "[Phoenix dropped \(droppedChunkCount) sidecar log chunks before recording]"
            let droppedData = Data((droppedLine + "\n").utf8)
            let writeFailure = appendToLogFailure(droppedData)
            buffer.appendDiagnosticLine(droppedLine)
            if let writeFailure { buffer.appendDiagnosticLine(writeFailure) }
            droppedChunkCount = 0
            await snapshotSink(buffer.completeLines)
            return Snapshot(logAppend: droppedData, recentLines: buffer.completeLines)
        }
        guard let flushed = buffer.flushPending(redact: redact) else { return nil }
        let append = Data((flushed + "\n").utf8)
        if let writeFailure = appendToLogFailure(append) {
            buffer.appendDiagnosticLine(writeFailure)
        }
        let lines = buffer.completeLines
        await snapshotSink(lines)
        return Snapshot(logAppend: append, recentLines: lines)
    }

    private func redact(_ line: String) -> String {
        var redacted = Self.defaultRedact(line)
        for secret in exactSecretValues {
            redacted = redacted.replacingOccurrences(of: secret, with: "[REDACTED]")
        }
        return redacted
    }

    private func appendToLogFailure(_ data: Data) -> String? {
        do {
            try appendToLog(data)
            return nil
        } catch {
            return "[Phoenix could not write launcher log: \(error.localizedDescription)]"
        }
    }

    private func appendToLog(_ data: Data) throws {
        guard let writer, !data.isEmpty else { return }
        _ = try writer.append(data)
    }
}

struct BundledReconnectQueue {
    struct PendingRequest: Equatable {
        let candidate: ServerMode
        let forceRestart: Bool
    }

    private(set) var latestRequest: PendingRequest?
    private(set) var stopScheduled = false

    mutating func request(_ request: PendingRequest) -> Bool {
        latestRequest = request
        guard !stopScheduled else { return false }
        stopScheduled = true
        return true
    }

    mutating func takeAfterStop() -> PendingRequest? {
        stopScheduled = false
        defer { latestRequest = nil }
        return latestRequest
    }

    mutating func cancel() {
        stopScheduled = false
        latestRequest = nil
    }
}

struct RollingLogWriter {
    let url: URL
    let maxBytes: Int64

    func openForAppend(fileManager: FileManager = .default) throws -> FileHandle {
        if !fileManager.fileExists(atPath: url.path) {
            fileManager.createFile(atPath: url.path, contents: nil)
        }
        let sourceSize = ((try? fileManager.attributesOfItem(atPath: url.path)[.size]) as? NSNumber)?.intValue ?? 0
        let existing = try readBoundedSource()
        let bounded = boundedTail(of: existing)
        if sourceSize != bounded.count || bounded != existing {
            try bounded.write(to: url, options: .atomic)
        }
        let handle = try FileHandle(forWritingTo: url)
        try handle.seekToEnd()
        return handle
    }

    func append(_ data: Data) throws -> FileHandle? {
        guard !data.isEmpty else { return nil }
        let existing = try readBoundedSource()
        var combined = existing
        combined.append(data)
        let bounded = boundedTail(of: combined)
        try bounded.write(to: url, options: .atomic)
        let handle = try FileHandle(forWritingTo: url)
        try handle.seekToEnd()
        return handle
    }

    func rewriteBoundedTail(fileManager: FileManager = .default) throws -> Data {
        boundedTail(of: try readBoundedSource())
    }

    private func readBoundedSource() throws -> Data {
        guard FileManager.default.fileExists(atPath: url.path) else { return Data() }
        let handle = try FileHandle(forReadingFrom: url)
        defer { try? handle.close() }
        let size = try handle.seekToEnd()
        let readLimit = UInt64(max(1, maxBytes)) * 2
        let offset = size > readLimit ? size - readLimit : 0
        try handle.seek(toOffset: offset)
        var data = try handle.read(upToCount: Int(min(readLimit, UInt64(Int.max)))) ?? Data()
        if offset > 0, let firstNewline = data.firstIndex(of: 0x0A) {
            data.removeSubrange(...firstNewline)
        }
        return data
    }

    static func boundedTail(_ data: Data, maxBytes: Int64) -> Data {
        Self(url: URL(fileURLWithPath: "/dev/null"), maxBytes: maxBytes).boundedTail(of: data)
    }

    private func boundedTail(of data: Data) -> Data {
        guard maxBytes > 0, data.count > maxBytes else { return data }

        let recordBounds = LogRecordBounds(maxRecordBytes: Int(maxBytes))
        let newline = UInt8(0x0A)
        var lines: [Data] = []
        var start = data.startIndex
        while let newlineIndex = data[start...].firstIndex(of: newline) {
            let line = Data(data[start...newlineIndex])
            lines.append(recordBounds.boundedRecord(line))
            start = data.index(after: newlineIndex)
        }
        if start < data.endIndex {
            let fragment = Data(data[start...])
            lines.append(recordBounds.boundedRecord(fragment))
        }

        guard !lines.isEmpty else { return recordBounds.boundedRecord(data) }

        var kept: [Data] = []
        var total = 0
        for line in lines.reversed() {
            if kept.isEmpty {
                kept.append(line)
                total += line.count
                continue
            }
            guard total + line.count <= maxBytes else { break }
            kept.append(line)
            total += line.count
        }
        return kept.reversed().reduce(into: Data()) { $0.append($1) }
    }
}

final class SidecarOutputPump: @unchecked Sendable {
    private let lock = NSLock()
    private var chunks: [Data] = []
    private var dropped = 0
    private var draining = false
    private var finished = false
    private var prepared = false
    private var completionWaiters: [CheckedContinuation<Void, Never>] = []
    private let maxChunks: Int
    private let recorder: SidecarLogRecorder
    private let operation: UUID

    init(recorder: SidecarLogRecorder, operation: UUID, maxChunks: Int = 32) {
        self.recorder = recorder
        self.operation = operation
        self.maxChunks = maxChunks
    }

    func offer(_ data: Data) {
        lock.lock()
        guard !finished else {
            lock.unlock()
            return
        }
        if chunks.count >= maxChunks {
            chunks.removeFirst()
            dropped += 1
        }
        chunks.append(data)
        let shouldStart = !draining
        draining = true
        lock.unlock()
        if shouldStart { Task { await drain() } }
    }

    func finish() {
        lock.lock()
        finished = true
        let shouldStart = !draining
        draining = true
        lock.unlock()
        if shouldStart { Task { await drain() } }
    }

    func waitUntilFinished() async {
        await withCheckedContinuation { continuation in
            lock.lock()
            if finished && !draining {
                lock.unlock()
                continuation.resume()
            } else {
                completionWaiters.append(continuation)
                lock.unlock()
            }
        }
    }

    private func takeNext() -> (dropped: Int, chunk: Data?, shouldFinish: Bool) {
        lock.lock()
        defer { lock.unlock() }
        let droppedNow = dropped
        dropped = 0
        let chunk = chunks.isEmpty ? nil : chunks.removeFirst()
        let shouldFinish = chunk == nil && finished
        if chunk == nil { draining = false }
        return (droppedNow, chunk, shouldFinish)
    }

    private func completeWaiters() {
        lock.lock()
        let waiters = completionWaiters
        completionWaiters.removeAll()
        draining = false
        lock.unlock()
        waiters.forEach { $0.resume() }
    }

    private func drain() async {
        if !prepared {
            await recorder.reset(operation: operation)
            prepared = true
        }
        while true {
            let next = takeNext()
            let droppedNow = next.dropped
            let chunk = next.chunk
            let shouldFinish = next.shouldFinish

            if droppedNow > 0 { await recorder.noteDroppedChunks(droppedNow, operation: operation) }
            if let chunk {
                await recorder.enqueue(chunk, operation: operation)
                _ = await recorder.drain(operation: operation)
                continue
            }
            if shouldFinish {
                _ = await recorder.finishPending(operation: operation)
                completeWaiters()
            }
            return
        }
    }
}

func logSnapshotBelongsToCurrentOperation(current: UUID?, source: UUID) -> Bool {
    current == source
}

@MainActor
private final class SidecarLogSnapshotSink {
    weak var manager: ServerManager?

    init(manager: ServerManager) {
        self.manager = manager
    }

    func publish(_ lines: [String], operation: UUID) {
        manager?.publishRecentLogLines(lines, operation: operation)
    }
}

struct ConnectionOperationAuthority {
    private(set) var id = UUID()

    mutating func replace() -> UUID {
        id = UUID()
        return id
    }

    mutating func invalidate(_ operation: UUID) -> Bool {
        guard operation == id else { return false }
        id = UUID()
        return true
    }
}

final class BundledOwnerLease {
    private(set) var descriptor: Int32?

    private init(descriptor: Int32) {
        self.descriptor = descriptor
    }

    static func acquire(_ url: URL, ownerPID: Int32 = ProcessInfo.processInfo.processIdentifier) throws -> BundledOwnerLease {
        let descriptor = open(url.path, O_RDWR | O_CREAT | O_NOFOLLOW, S_IRUSR | S_IWUSR)
        guard descriptor >= 0 else { throw ConfigurationError.bundledDataInUse }
        var metadata = stat()
        guard fstat(descriptor, &metadata) == 0, (metadata.st_mode & S_IFMT) == S_IFREG else {
            close(descriptor)
            throw ConfigurationError.bundledDataInUse
        }
        guard flock(descriptor, LOCK_EX | LOCK_NB) == 0 else {
            close(descriptor)
            throw ConfigurationError.bundledDataInUse
        }
        ftruncate(descriptor, 0)
        let bytes = Array("\(ownerPID)\n".utf8)
        _ = bytes.withUnsafeBytes { write(descriptor, $0.baseAddress, $0.count) }
        return BundledOwnerLease(descriptor: descriptor)
    }

    func childStandardInput() -> FileHandle? {
        guard let descriptor else { return nil }
        return FileHandle(fileDescriptor: descriptor, closeOnDealloc: false)
    }

    func closeLauncherReferenceWithoutUnlock() {
        guard let descriptor else { return }
        close(descriptor)
        self.descriptor = nil
    }

    func release() {
        guard let descriptor else { return }
        flock(descriptor, LOCK_UN)
        close(descriptor)
        self.descriptor = nil
    }

    deinit {
        release()
    }
}

@MainActor
final class ServerManager: ObservableObject {
    @Published private(set) var state: ConnectionState = .stopped
    @Published private(set) var mode: ServerMode?
    @Published private(set) var webOrigin: PhoenixOrigin?
    @Published private(set) var recentLogLines: [String] = []

    private var process: Process?
    private var outputPump: SidecarOutputPump?
    private var outputPipe: Pipe?
    private var exitDrainInProgress = false
    private var readinessTask: Task<Void, Never>?
    private var launchPreparationTask: Task<Void, Never>?
    private var stopDeadline: DispatchSourceTimer?
    private var stopCompletions: [() -> Void] = []
    private var bundledReconnectQueue = BundledReconnectQueue()
    private var terminationInProgress = false
    private var ownerLease: BundledOwnerLease?
    private lazy var logSnapshotSink = SidecarLogSnapshotSink(manager: self)
    struct ConnectionOperationToken: Equatable, Hashable {
        fileprivate let id: UUID
    }

    private var operationAuthority = ConnectionOperationAuthority()
    private var logPublicationOperation: UUID?
    private var launchedBundledInstance: LaunchedBundledInstance?
    private let keychain: any PackagedSidecarSecretProvider
    private let managedCLI: ManagedLaunchdCLI

    struct ManagedEditor {
        let id = UUID()
        let operation: ConnectionOperationToken
        let agent: VerifiedLocalLaunchAgent
        let document: ManagedConfigDocument
    }

    @Published private(set) var managedEditor: ManagedEditor?
    @Published private(set) var managedReadOnlyReason: String?
    @Published private(set) var managedFeedback: String?
    @Published private(set) var managedRestartProgress: ManagedRestart.Progress?
    @Published private(set) var managedBusy = false
    @Published private(set) var managedPendingConfig: URL?
    var fetchManagedDeployment: (@MainActor (PhoenixOrigin, ConnectionOperationToken) async throws -> DeploymentInfo)?
    private var managedEditorRequest = UUID()
    private var managedReconnectOrigin: PhoenixOrigin?
    private var managedReconnectDeployment: (VersionInfo, DeploymentInfo)?

    init(
        keychain: any PackagedSidecarSecretProvider = KeychainStore(),
        managedCLI: ManagedLaunchdCLI = ManagedLaunchdCLI()
    ) {
        self.keychain = keychain
        self.managedCLI = managedCLI
        ConfigurationStore.removeLegacyPlaintextSecret()
    }

    var currentOperationToken: ConnectionOperationToken { ConnectionOperationToken(id: operationAuthority.id) }

    func connect() {
        guard !managedBusy else { return }
        connectSelected()
    }

    private func connectSelected(forcedMode: ServerMode? = nil) {
        guard !terminationInProgress else { return }
        resetBrowserOwnedStateForOperationTransition()
        bundledReconnectQueue.cancel()
        launchPreparationTask?.cancel()
        launchPreparationTask = nil
        readinessTask?.cancel()
        let operation = operationAuthority.replace()
        logPublicationOperation = nil
        do {
            let selected = try forcedMode ?? ConfigurationStore.load()
            mode = selected
            webOrigin = selected.origin
            switch selected {
            case .attached:
                state = .resolving
                readinessTask = Task { [weak self] in
                    await self?.verifyIdentity(for: selected, operation: operation, allowIntermediateFailureState: true)
                }
            case .bundled(let configuration):
                prepareAndStartBundled(configuration, operation: operation)
            }
        } catch {
            state = .failed(FailureState(version: currentVersion, message: error.localizedDescription))
        }
    }

    func reconnect() {
        guard !managedBusy else { return }
        do {
            let candidate = try ConfigurationStore.load()
            let request = ServerReconnectRequest.evaluate(
                currentMode: mode,
                currentState: state,
                candidate: candidate,
                changedBundledSecrets: false,
                intent: .statusReconnect
            )
            try reconnect(request)
        } catch {
            state = .failed(FailureState(version: currentVersion, message: error.localizedDescription))
        }
    }

    func reconnect(to candidate: ServerMode) throws {
        let request = ServerReconnectRequest.evaluate(
            currentMode: mode,
            currentState: state,
            candidate: candidate,
            changedBundledSecrets: false
        )
        try reconnect(request)
    }

    func reconnect(_ request: ServerReconnectRequest) throws {
        guard !managedBusy, request.requiresReconnect else { return }
        switch mode {
        case .bundled?:
            transitionFromBundled(to: request)
        default:
            mode = request.candidate
            webOrigin = request.candidate.origin
            if request.forceRestart {
                stop(completion: { [weak self] in self?.connect() }, isTransitionStop: true)
            } else {
                connect()
            }
        }
    }

    fileprivate func publishRecentLogLines(_ lines: [String], operation: UUID) {
        guard logSnapshotBelongsToCurrentOperation(current: logPublicationOperation, source: operation) else { return }
        recentLogLines = lines
    }

    func showFailure(message: String) {
        resetBrowserOwnedStateForOperationTransition()
        state = .failed(FailureState(version: currentVersion, message: message))
    }

    func deploymentReceived(_ deployment: DeploymentInfo, operation: ConnectionOperationToken? = nil) {
        guard operation.map({ $0.id == operationAuthority.id }) ?? true else { return }
        guard let selected = mode else { return }
        guard let version = currentVersion else { return }
        if deployment.build.version != version.version || deployment.build.gitSHA != version.gitSHA {
            managedReconnectDeployment = nil
            state = .unavailable(FailureState(
                version: version,
                message: "Phoenix restarted while its deployment was being verified. Reconnect to verify the new build."
            ))
            return
        }
        let nextState: ConnectionState
        if let violation = deploymentViolation(deployment, for: selected, version: version) {
            nextState = .failed(FailureState(version: version, message: violation))
        } else if let reconnectOrigin = managedReconnectOrigin {
            guard selected.origin == reconnectOrigin, let operation, operation == currentOperationToken else { return }
            managedReconnectDeployment = (version, deployment)
            return
        } else {
            nextState = .ready(version, deployment)
        }
        guard operation.map({ $0.id == operationAuthority.id }) ?? true else { return }
        managedReconnectDeployment = nil
        state = nextState
    }

    func deploymentRequiresAuthentication(operation: ConnectionOperationToken? = nil) {
        guard operation.map({ $0.id == operationAuthority.id }) ?? true else { return }
        guard let version = currentVersion else { return }
        managedReconnectDeployment = nil
        let nextState = ConnectionState.authenticationRequired(version)
        guard operation.map({ $0.id == operationAuthority.id }) ?? true else { return }
        state = nextState
    }

    func deploymentVerificationFailed(_ message: String, operation: ConnectionOperationToken? = nil) {
        guard operation.map({ $0.id == operationAuthority.id }) ?? true else { return }
        guard state.canDisplayWebView else { return }
        managedReconnectDeployment = nil
        let nextState = ConnectionState.unavailable(FailureState(version: currentVersion, message: message))
        guard operation.map({ $0.id == operationAuthority.id }) ?? true else { return }
        state = nextState
    }

    func stop(completion: (() -> Void)? = nil, preservedState: ConnectionState? = nil, isTransitionStop: Bool = false) {
        if let completion { stopCompletions.append(completion) }
        if !isTransitionStop, preservedState == nil { bundledReconnectQueue.cancel() }
        launchPreparationTask?.cancel()
        launchPreparationTask = nil
        readinessTask?.cancel()
        readinessTask = nil
        _ = operationAuthority.invalidate(operationAuthority.id)

        guard case .bundled = mode, let process else {
            finishStop(finalState: preservedState ?? .stopped)
            return
        }
        state = preservedState ?? .stopping
        guard process.isRunning else {
            processExited(process, operation: operationAuthority.id)
            return
        }
        process.terminate()

        let timer = DispatchSource.makeTimerSource(queue: .main)
        timer.schedule(deadline: .now() + 35)
        timer.setEventHandler { [weak process] in
            guard let process, process.isRunning else { return }
            Self.killVerifiedProcessTree(rootPID: process.processIdentifier)
        }
        stopDeadline = timer
        timer.resume()
    }

    func beginTermination() {
        terminationInProgress = true
        bundledReconnectQueue.cancel()
    }

    func statusSnapshot() -> ServerStatusSnapshot {
        let selected = mode
        let version = currentVersion
        let deployment = currentDeployment
        let bundled: BundledServerConfiguration?
        if case .bundled(let configuration) = selected { bundled = configuration } else { bundled = nil }
        return ServerStatusSnapshot(
            state: state,
            mode: selected?.kind,
            origin: selected?.origin.description,
            version: version?.version,
            gitSHA: version?.gitSHA,
            ownership: deployment?.installationOwnership.label,
            bindAddress: deployment?.network.bindAddress,
            tlsEnabled: deployment?.network.tls.enabled,
            socketActivated: deployment?.network.socketActivated,
            localAccess: deployment?.localAccess,
            instanceID: deployment?.instanceID ?? launchedBundledInstance?.instanceID.uuidString,
            processID: process?.processIdentifier,
            executablePath: bundled?.executableURL.path,
            databasePath: bundled?.databaseURL.path,
            userConfigPath: bundled == nil ? nil : UserConfigStore.configURL().path,
            phoenixLogPath: bundled?.phoenixLogURL.path,
            fatalLogPath: bundled?.fatalLogURL.path,
            logPath: bundled?.launcherLogURL.path,
            recentLogLines: recentLogLines
        )
    }

    private var currentVersion: VersionInfo? { state.versionInfo }

    private var currentDeployment: DeploymentInfo? { state.deploymentInfo }

    private var currentLogWriter: RollingLogWriter? {
        guard let configuration = launchedBundledInstance?.configuration else { return nil }
        return RollingLogWriter(
            url: configuration.launcherLogURL,
            maxBytes: BundledServerConfiguration.launcherLogMaxBytes
        )
    }

    private func resetBrowserOwnedStateForOperationTransition() {
        managedEditor = nil
        managedReadOnlyReason = nil
        if !managedBusy { managedFeedback = nil }
        recentLogLines = []
    }

    private func stopPreservingFailureState(_ failure: FailureState) {
        stop(completion: nil, preservedState: .failed(failure))
    }

    private func prepareAndStartBundled(_ configuration: BundledServerConfiguration, operation: UUID) {
        state = .startingSidecar
        recentLogLines = []
        logPublicationOperation = operation

        let inherited = ProcessInfo.processInfo.environment
        let userHome = FileManager.default.homeDirectoryForCurrentUser

        launchPreparationTask = Task { [weak self] in
            let loginShellPath = await Task.detached(priority: .userInitiated) {
                LoginShellPathResolver.captureLoginShellPath(inherited: inherited, userHome: userHome)
            }.value
            guard let self,
                  !Task.isCancelled,
                  !self.terminationInProgress,
                  self.operationAuthority.id == operation else { return }
            self.launchPreparationTask = nil
            do {
                try self.startBundled(configuration, operation: operation, loginShellPath: loginShellPath)
            } catch {
                guard self.operationAuthority.id == operation else { return }
                self.state = .failed(FailureState(version: self.currentVersion, message: error.localizedDescription))
            }
        }
    }

    private func startBundled(_ configuration: BundledServerConfiguration, operation: UUID, loginShellPath: String?) throws {
        state = .startingSidecar
        recentLogLines = []
        logPublicationOperation = operation

        do {
            try FileManager.default.createDirectory(at: configuration.runtimeRootURL, withIntermediateDirectories: true)
            try FileManager.default.createDirectory(at: configuration.dataDirectoryURL, withIntermediateDirectories: true)
            try acquireOwnerLock(configuration.ownerLockURL)
            launchedBundledInstance = LaunchedBundledInstance(configuration: configuration, instanceID: UUID())
            let sidecarSecrets = try keychain.sidecarEnvironment()
            let inherited = ProcessInfo.processInfo.environment
            guard let instanceID = launchedBundledInstance?.instanceID else {
                throw ConfigurationError.bundledBinaryMissing
            }
            let environment = SidecarLaunchEnvironment.build(
                inherited: inherited,
                userHome: FileManager.default.homeDirectoryForCurrentUser,
                instanceID: instanceID,
                publicEnvironment: configuration.publicEnvironment,
                sidecarSecrets: sidecarSecrets,
                loginShellPath: loginShellPath
            )
            let logRecorder = SidecarLogRecorder(
                writer: currentLogWriter,
                exactSecretValues: SidecarLaunchEnvironment.sensitiveValuesForRedaction(
                    environment: environment,
                    sidecarSecrets: sidecarSecrets
                ),
                snapshotSink: { [logSnapshotSink] lines in
                    await logSnapshotSink.publish(lines, operation: operation)
                }
            )

            let launched = Process()
            launched.executableURL = configuration.executableURL
            launched.environment = environment
            launched.currentDirectoryURL = FileManager.default.homeDirectoryForCurrentUser
            launched.qualityOfService = .userInitiated
            guard let childLease = ownerLease?.childStandardInput() else {
                throw ConfigurationError.bundledDataInUse
            }
            launched.standardInput = childLease

            let pipe = Pipe()
            outputPipe = pipe
            launched.standardOutput = pipe
            launched.standardError = pipe
            let outputPump = SidecarOutputPump(recorder: logRecorder, operation: operation)
            self.outputPump = outputPump
            pipe.fileHandleForReading.readabilityHandler = { handle in
                let data = handle.availableData
                if data.isEmpty {
                    handle.readabilityHandler = nil
                    outputPump.finish()
                } else {
                    outputPump.offer(data)
                }
            }
            try launched.run()
            process = launched
            launched.terminationHandler = { [weak self] terminated in
                Task { @MainActor in self?.processExited(terminated, operation: operation) }
            }
            if !launched.isRunning {
                processExited(launched, operation: operation)
                return
            }
            readinessTask = Task { [weak self] in
                await self?.waitForBundledIdentity(operation: operation)
            }
        } catch {
            cleanupLaunchPreparationFailure()
            throw error
        }
    }

    private static func killVerifiedProcessTree(rootPID: Int32) {
        let snapshot = Process()
        snapshot.executableURL = URL(fileURLWithPath: "/bin/ps")
        snapshot.arguments = ["-axo", "pid=,ppid="]
        let pipe = Pipe()
        snapshot.standardOutput = pipe
        snapshot.standardError = FileHandle.nullDevice
        guard (try? snapshot.run()) != nil else {
            kill(rootPID, SIGKILL)
            return
        }
        let output = pipe.fileHandleForReading.readDataToEndOfFile()
        snapshot.waitUntilExit()
        let text = String(decoding: output, as: UTF8.self)
        var children: [Int32: [Int32]] = [:]
        for line in text.split(separator: "\n") {
            let fields = line.split(whereSeparator: \.isWhitespace)
            guard fields.count == 2,
                  let pid = Int32(fields[0]),
                  let parent = Int32(fields[1]) else { continue }
            children[parent, default: []].append(pid)
        }
        var ordered: [Int32] = []
        func appendDescendants(of pid: Int32) {
            for child in children[pid, default: []] {
                appendDescendants(of: child)
                ordered.append(child)
            }
        }
        appendDescendants(of: rootPID)
        ordered.forEach { kill($0, SIGKILL) }
        kill(rootPID, SIGKILL)
    }

    private func transitionFromBundled(to request: ServerReconnectRequest) {
        guard case .bundled = mode else { return }
        let pendingRequest = BundledReconnectQueue.PendingRequest(candidate: request.candidate, forceRestart: request.forceRestart)
        guard bundledReconnectQueue.request(pendingRequest) else { return }
        state = .restarting
        stop(completion: { [weak self] in
            guard let self else { return }
            guard !self.terminationInProgress else { return }
            guard let latestRequest = self.bundledReconnectQueue.takeAfterStop() else { return }
            self.mode = latestRequest.candidate
            self.webOrigin = latestRequest.candidate.origin
            self.connect()
        }, isTransitionStop: true)
    }

    private func verifyIdentity(for selected: ServerMode, operation: UUID, allowIntermediateFailureState: Bool) async {
        do {
            let version: VersionInfo = try await requestJSON(selected.origin.url(path: "/api/version"), expectedOrigin: selected.origin)
            guard operation == operationAuthority.id else { return }
            if case .bundled = selected {
                state = .verifyingDeployment(version)
                let deployment: DeploymentInfo = try await requestJSON(selected.origin.url(path: "/api/deployment"), expectedOrigin: selected.origin)
                guard operation == operationAuthority.id else { return }
                deploymentReceived(deployment, operation: ConnectionOperationToken(id: operation))
            } else {
                state = .identityVerified(version)
            }
        } catch {
            guard operation == operationAuthority.id else { return }
            if allowIntermediateFailureState {
                let classified = classifyServerIdentityError(error)
                if case .attached = selected {
                    let mismatch = await detectLoopbackSchemeMismatch(for: selected.origin, initialError: error)
                    guard operation == operationAuthority.id else { return }
                    if let mismatch {
                        applyIdentityFailure(mismatch.error, version: currentVersion, suggestedOrigin: mismatch.suggestedOrigin)
                        return
                    }
                }
                guard operation == operationAuthority.id else { return }
                applyIdentityFailure(
                    contextualizedIdentityError(classified, origin: selected.origin),
                    version: currentVersion
                )
            }
        }
    }

    private func detectLoopbackSchemeMismatch(
        for origin: PhoenixOrigin,
        initialError: Error
    ) async -> (error: ServerIdentityError, suggestedOrigin: PhoenixOrigin)? {
        guard let alternate = origin.alternateLoopbackSchemeOrigin,
              let urlError = initialError as? URLError else {
            return nil
        }
        let scheme = origin.url.scheme?.lowercased() ?? ""
        let couldBeSchemeMismatch: Bool
        if scheme == "http" {
            couldBeSchemeMismatch = [
                .networkConnectionLost,
                .badServerResponse,
                .cannotParseResponse,
                .zeroByteResource,
            ].contains(urlError.code)
        } else {
            couldBeSchemeMismatch = [
                .secureConnectionFailed,
                .networkConnectionLost,
                .badServerResponse,
            ].contains(urlError.code)
        }
        guard couldBeSchemeMismatch else { return nil }

        let outcome = await LocalDeploymentDetector.probeVersion(at: alternate, timeoutSeconds: 1.5)
        switch outcome {
        case .found(let version):
            let protocolLabel = alternate.url.scheme?.uppercased() ?? "HTTPS"
            return (
                .unavailable("Could not connect to \(origin.description). Phoenix v\(version.version) at this port is serving \(protocolLabel) — switch to \(alternate.description)."),
                alternate
            )
        case .tlsTrustFailure:
            return (
                .tls("Could not connect to \(origin.description). This port is serving HTTPS, and macOS does not yet trust its certificate. Trust the Phoenix local CA in Keychain, then switch to \(alternate.description)."),
                alternate
            )
        case .unavailable:
            return nil
        }
    }

    private func contextualizedIdentityError(_ error: ServerIdentityError, origin: PhoenixOrigin) -> ServerIdentityError {
        let prefix = "Could not connect to \(origin.description): "
        switch error {
        case .tls(let message):
            return .tls(message.hasPrefix("Could not connect") ? message : prefix + message)
        case .wrongService(let message):
            return .wrongService(message.hasPrefix("Could not connect") ? message : prefix + message)
        case .unavailable(let message):
            return .unavailable(message.hasPrefix("Could not connect") ? message : prefix + message)
        case .redirected(let message):
            return .redirected(message.hasPrefix("Could not connect") ? message : prefix + message)
        }
    }

    private func applyIdentityFailure(_ error: ServerIdentityError, version: VersionInfo?, suggestedOrigin: PhoenixOrigin? = nil) {
        let failure = FailureState(version: version, message: {
            switch error {
            case .tls(let message), .wrongService(let message), .unavailable(let message), .redirected(let message): return message
            }
        }(), suggestedOrigin: suggestedOrigin)
        switch error {
        case .tls:
            state = .tlsFailure(failure)
        case .wrongService:
            state = .wrongService(failure)
        case .unavailable, .redirected:
            state = .unavailable(failure)
        }
    }

    private func waitForBundledIdentity(operation: UUID) async {
        let deadline = ContinuousClock.now + .seconds(30)
        while !Task.isCancelled && ContinuousClock.now < deadline {
            guard let launchedBundledInstance else { return }
            await verifyIdentity(for: .bundled(launchedBundledInstance.configuration), operation: operation, allowIntermediateFailureState: false)
            if case .ready(_, let deployment) = state,
               deploymentMatchesBundledInstance(deployment, instanceID: launchedBundledInstance.instanceID) {
                return
            }
            guard operation == operationAuthority.id else { return }
            guard process?.isRunning == true else { return }
            try? await Task.sleep(for: .milliseconds(300))
        }
        guard operation == operationAuthority.id, process?.isRunning == true else { return }
        let failure = FailureState(version: currentVersion, message: "Bundled Phoenix did not become ready. Open Connection Status to locate the app-owned log.")
        state = .failed(failure)
        stopPreservingFailureState(failure)
    }

    private func requestJSON<T: Decodable>(_ url: URL, expectedOrigin: PhoenixOrigin) async throws -> T {
        var request = URLRequest(url: url)
        request.timeoutInterval = 5
        let delegate = RedirectRejectingURLSessionDelegate(expectedOrigin: expectedOrigin)
        let session = URLSession(configuration: .ephemeral, delegate: delegate, delegateQueue: nil)
        defer { session.invalidateAndCancel() }
        do {
            let (data, response) = try await session.data(for: request)
            guard let http = response as? HTTPURLResponse else {
                throw URLError(.badServerResponse)
            }
            guard http.statusCode == 200 else {
                throw IdentityHTTPStatusError(statusCode: http.statusCode)
            }
            guard let finalURL = response.url, finalURL == url, expectedOrigin.exactlyMatches(finalURL) else {
                throw ServerIdentityError.redirected("Phoenix identity verification redirected away from the configured origin.")
            }
            return try JSONDecoder().decode(T.self, from: data)
        } catch let error as ServerIdentityError {
            throw error
        } catch let error as IdentityHTTPStatusError {
            throw error
        } catch let error as URLError where error.code == .badServerResponse {
            throw error
        } catch {
            if let nsError = error as NSError?, nsError.domain == NSURLErrorDomain, nsError.code == URLError.cancelled.rawValue {
                throw ServerIdentityError.redirected("Phoenix identity verification redirected away from the configured origin.")
            }
            throw error
        }
    }

    func deploymentViolation(_ deployment: DeploymentInfo, for selected: ServerMode, version: VersionInfo) -> String? {
        guard deployment.build.version == version.version, deployment.build.gitSHA == version.gitSHA else {
            return "Phoenix reported conflicting build identity between /api/version and /api/deployment."
        }
        switch selected {
        case .attached:
            return nil
        case .bundled:
            guard LoopbackAddressPolicy.bundledBindAddressIsLoopback(deployment.network.bindAddress) else {
                return "Bundled Phoenix reported a non-loopback listener: \(deployment.network.bindAddress)"
            }
            guard !deployment.network.tls.enabled, !deployment.network.socketActivated else {
                return "Bundled Phoenix reported an unexpected TLS or socket-activation posture."
            }
            guard !deployment.installationOwnership.grantsManagedAuthority else {
                return "Bundled Phoenix unexpectedly claimed managed update authority."
            }
            guard deploymentMatchesLaunchedInstance(deployment) else {
                return "Bundled Phoenix responded from a different launch instance than the sidecar Phoenix.app started."
            }
            return nil
        }
    }

    private func processExited(_ terminated: Process, operation: UUID) {
        guard process === terminated else { return }
        guard !exitDrainInProgress else { return }
        exitDrainInProgress = true
        let pump = outputPump
        outputPump = nil
        if let pump {
            let readHandle = outputPipe?.fileHandleForReading
            outputPipe = nil
            readHandle?.readabilityHandler = nil
            readHandle?.closeFile()
            pump.offer(Data("[Phoenix stopped bounded sidecar output capture at process exit]\n".utf8))
            pump.finish()
            Task { @MainActor [weak self] in
                await pump.waitUntilFinished()
                self?.completeProcessExit(terminated, operation: operation)
            }
            return
        }
        completeProcessExit(terminated, operation: operation)
    }

    private func completeProcessExit(_ terminated: Process, operation: UUID) {
        guard process === terminated else { return }
        exitDrainInProgress = false
        let priorState = state
        let version = currentVersion
        let exitedCurrentOperation = operationAuthority.invalidate(operation)
        if exitedCurrentOperation {
            readinessTask?.cancel()
            readinessTask = nil
        }
        stopDeadline?.cancel()
        stopDeadline = nil
        releaseOwnerLock()
        process = nil
        launchedBundledInstance = nil

        switch priorState {
        case .stopping, .restarting:
            finishStop(finalState: .stopped)
        case .failed(let failure):
            finishStop(finalState: .failed(failure))
        default:
            let finalState: ConnectionState
            if exitedCurrentOperation {
                finalState = .failed(FailureState(version: version, message: "Bundled Phoenix exited with code \(terminated.terminationStatus). Open Connection Status to locate the app-owned log."))
            } else {
                finalState = .stopped
            }
            finishStop(finalState: finalState)
        }
    }

    private func cleanupLaunchPreparationFailure() {
        launchedBundledInstance = nil
        releaseOwnerLock()
    }

    private func deploymentMatchesLaunchedInstance(_ deployment: DeploymentInfo?) -> Bool {
        deploymentMatchesBundledInstance(deployment, instanceID: launchedBundledInstance?.instanceID)
    }

    private func finishStop(finalState: ConnectionState) {
        stopDeadline?.cancel()
        stopDeadline = nil
        process = nil
        launchedBundledInstance = nil
        releaseOwnerLock()
        state = finalState
        finishStopCallbacksOnly()
    }


    private func finishStopCallbacksOnly() {
        let callbacks = stopCompletions
        stopCompletions.removeAll()
        callbacks.forEach { $0() }
        terminationInProgress = false
    }

    private func handleBufferedSidecarOutput(logRecorder: SidecarLogRecorder, operation: UUID) async {
        let snapshots = await logRecorder.drain(operation: operation)
        guard let latest = snapshots.last else { return }
        publishLogSnapshot(latest)
    }

    private func handleSidecarEOF(logRecorder: SidecarLogRecorder, operation: UUID) async {
        let snapshot = await logRecorder.finishPending(operation: operation)
        publishLogSnapshot(snapshot)
    }

    @MainActor
    private func publishLogSnapshot(_ snapshot: SidecarLogRecorder.Snapshot?) {
        guard let snapshot else { return }
        recentLogLines = snapshot.recentLines
    }

    private func acquireOwnerLock(_ url: URL) throws {
        ownerLease = try BundledOwnerLease.acquire(url)
    }

    private func releaseOwnerLock() {
        ownerLease?.release()
        ownerLease = nil
    }
}


extension ServerManager {
    var managedConnectedOrigin: PhoenixOrigin? {
        guard case .attached(let configuration) = mode, currentDeployment != nil else { return nil }
        return configuration.origin
    }

    func refreshManagedEditor() async {
        guard !managedBusy else { return }
        let request = UUID()
        managedEditorRequest = request
        let operation = currentOperationToken
        managedReadOnlyReason = nil
        do {
            let agent = try await verifyManagedAgent(operation: operation)
            guard request == managedEditorRequest, !Task.isCancelled, !managedBusy else { return }
            let document = try ManagedConfigStore.load(at: agent.configURL, exists: agent.configExists)
            managedEditor = ManagedEditor(operation: operation, agent: agent, document: document)
        } catch {
            guard request == managedEditorRequest, operation == currentOperationToken,
                  !Task.isCancelled, !managedBusy else { return }
            managedEditor = nil
            managedReadOnlyReason = error.localizedDescription
        }
    }

    func saveManagedConfig(_ text: String, from editor: ManagedEditor) {
        guard !managedBusy, managedEditor?.id == editor.id, editor.operation == currentOperationToken else { return }
        managedBusy = true
        managedFeedback = nil
        Task {
            defer { managedBusy = false }
            do {
                let agent = try await verifyManagedAgent(operation: editor.operation, matching: editor.agent)
                let cli = managedCLI
                let document = try await ManagedConfigStore.save(text, replacing: editor.document) { candidate in
                    try await cli.validateConfig(using: agent.binaryURL, candidate: candidate)
                } recheck: {
                    _ = try await self.verifyManagedAgent(operation: editor.operation, matching: agent)
                }
                managedPendingConfig = agent.configURL
                // If the file was absent, both the saved document and the renewed capability now describe an existing file.
                let savedAgent = VerifiedLocalLaunchAgent(
                    binaryURL: agent.binaryURL, configURL: agent.configURL, configExists: true,
                    origin: agent.origin, pid: agent.pid, build: agent.build, socketActivated: agent.socketActivated
                )
                if editor.operation == currentOperationToken {
                    managedEditor = ManagedEditor(operation: editor.operation, agent: savedAgent, document: document)
                }
            } catch {
                managedFeedback = error.localizedDescription
            }
        }
    }

    func restartManagedServer(from editor: ManagedEditor) {
        guard !managedBusy, managedEditor?.id == editor.id, editor.operation == currentOperationToken else { return }
        managedBusy = true
        managedFeedback = nil
        Task {
            var restartStarted = false
            defer {
                managedReconnectOrigin = nil
                managedReconnectDeployment = nil
                managedRestartProgress = nil
                managedBusy = false
            }
            do {
                let agent = try await verifyManagedAgent(operation: editor.operation, matching: editor.agent)
                guard let selected = mode, selected.origin == agent.origin else { throw ManagedLaunchdError.deploymentUnavailable }
                let outcome = try await ManagedRestart.run(
                    from: agent,
                    restart: { binary in
                        restartStarted = true
                        readinessTask?.cancel()
                        _ = operationAuthority.replace()
                        resetBrowserOwnedStateForOperationTransition()
                        state = .restarting
                        return try await managedCLI.restart(using: binary)
                    },
                    status: { try await managedCLI.status(using: $0, transactionID: $1) },
                    reconnect: { _ in try await reconnectManagedServer(selected, inspecting: agent.binaryURL) },
                    progress: { managedRestartProgress = $0 }
                )
                guard let (newVersion, deployment) = managedReconnectDeployment else {
                    throw ManagedLaunchdError.deploymentUnavailable
                }
                if managedPendingConfig == outcome.agent.configURL { managedPendingConfig = nil }
                managedFeedback = "Local server restarted."
                state = .ready(newVersion, deployment)
            } catch {
                managedFeedback = error.localizedDescription
                if restartStarted {
                    let version = currentVersion
                    readinessTask?.cancel()
                    _ = operationAuthority.replace()
                    state = .unavailable(FailureState(version: version, message: error.localizedDescription))
                }
            }
        }
    }

    private func verifyManagedAgent(
        operation: ConnectionOperationToken,
        matching previous: VerifiedLocalLaunchAgent? = nil
    ) async throws -> VerifiedLocalLaunchAgent {
        guard let origin = managedConnectedOrigin, operation == currentOperationToken else {
            throw ManagedLaunchdError.deploymentUnavailable
        }
        guard LaunchdInspection.isLoopback(origin) else {
            throw ManagedLaunchdError.notLoopback
        }
        guard let fetchManagedDeployment else { throw ManagedLaunchdError.deploymentUnavailable }
        let deployment = try await fetchManagedDeployment(origin, operation)
        guard operation == currentOperationToken, managedConnectedOrigin == origin,
              deployment == currentDeployment else { throw ManagedLaunchdError.deploymentUnavailable }
        let inspection = try await managedCLI.inspect()
        guard operation == currentOperationToken, managedConnectedOrigin == origin,
              deployment == currentDeployment else { throw ManagedLaunchdError.deploymentUnavailable }
        let agent = try inspection.verify(origin: origin, deployment: deployment)
        if let previous, agent != previous { throw ManagedConfigStoreError.changed }
        return agent
    }

    private func reconnectManagedServer(_ selected: ServerMode, inspecting binary: URL) async throws -> VerifiedLocalLaunchAgent {
        managedReconnectOrigin = selected.origin
        connectSelected(forcedMode: selected)
        let operation = currentOperationToken
        let clock = ContinuousClock()
        let deadline = clock.now + .seconds(60)
        while clock.now < deadline, currentOperationToken == operation {
            if let (_, deployment) = managedReconnectDeployment {
                let inspection = try await managedCLI.inspect(using: binary)
                guard currentOperationToken == operation, state.canDisplayWebView,
                      managedReconnectDeployment?.1 == deployment else {
                    throw ManagedLaunchdError.deploymentUnavailable
                }
                return try inspection.verify(origin: selected.origin, deployment: deployment)
            }
            if state.failureViewModel != nil { throw ManagedLaunchdError.deploymentUnavailable }
            try await clock.sleep(for: .milliseconds(100))
        }
        throw ManagedLaunchdError.deploymentUnavailable
    }
}
