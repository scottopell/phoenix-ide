import Foundation

/// A single running copy of the signed Phoenix sidecar, without starting a server.
/// Its caller serializes all exchanges and drops the process on timeout or invalidation.
@MainActor
final class DictationWorker {
    let process = Process()
    let model: MacDictation.Model
    let take: UUID
    private let input = Pipe()
    private let output = Pipe()
    private let home: URL
    private var ready = false

    init(binary: URL, weights: URL, model: MacDictation.Model, take: UUID) throws {
        self.model = model
        self.take = take
        home = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        try FileManager.default.createDirectory(at: home, withIntermediateDirectories: false,
                                                attributes: [.posixPermissions: 0o700])
        process.executableURL = binary
        process.arguments = ["--dictation-worker-v1", model.rawValue, weights.path]
        process.environment = ["HOME": home.path, "TMPDIR": home.path, "PATH": "/usr/bin:/bin"]
        process.currentDirectoryURL = home
        process.standardInput = input
        process.standardOutput = output
        process.standardError = FileHandle.nullDevice
        do {
            guard fcntl(input.fileHandleForWriting.fileDescriptor, F_SETNOSIGPIPE, 1) != -1 else {
                throw MacDictation.Failure.unavailable
            }
            try process.run()
        } catch {
            try? FileManager.default.removeItem(at: home)
            throw error
        }
    }

    deinit {
        if process.isRunning { process.terminate() }
        try? FileManager.default.removeItem(at: home)
    }

    func exchange(_ pcm: Data) async throws -> String {
        let reader = output.fileHandleForReading, writer = input.fileHandleForWriting
        let needsAck = !ready
        let expected = "loaded:\(model.rawValue)"
        let text: String = try await withCheckedThrowingContinuation { done in
            DispatchQueue.global(qos: .userInitiated).async {
                do {
                    if needsAck {
                        guard try Self.readReply(reader) == expected else { throw MacDictation.Failure.unavailable }
                    }
                    if pcm.isEmpty { done.resume(returning: expected + "\n"); return }
                    guard pcm.count <= 800_000, pcm.count.isMultiple(of: 2) else { throw MacDictation.Failure.invalid }
                    var size = UInt32(pcm.count).littleEndian
                    try writer.write(contentsOf: withUnsafeBytes(of: &size) { Data($0) })
                    try writer.write(contentsOf: pcm)
                    done.resume(returning: try Self.readReply(reader))
                } catch { done.resume(throwing: MacDictation.Failure.unavailable) }
            }
        }
        ready = true
        return text
    }

    nonisolated static func readReply(_ reader: FileHandle) throws -> String {
        func exact(_ size: Int) throws -> Data {
            var data = Data()
            while data.count < size {
                guard let part = try reader.read(upToCount: size - data.count), !part.isEmpty else {
                    throw MacDictation.Failure.unavailable
                }
                data.append(part)
            }
            return data
        }
        let prefix = try exact(4)
        let size = prefix.withUnsafeBytes { Int(UInt32(littleEndian: $0.loadUnaligned(as: UInt32.self))) }
        guard size <= 65536, let text = String(data: try exact(size), encoding: .utf8) else {
            throw MacDictation.Failure.unavailable
        }
        return text
    }
}
