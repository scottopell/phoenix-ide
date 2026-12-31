import Foundation
import Darwin

/// A take owns an exclusive lock on its audio file. The writer never recreates a
/// removed directory, including when the owner signs out with pending writes.
final class DictationJournal: @unchecked Sendable {
    struct Owner: Codable, Equatable {
        let server: URL
        let row: String
    }
    struct Info: Codable, Equatable, Identifiable {
        let id: UUID
        let owner: Owner
        let model: DictationModel
        let created: Date
    }
    struct Result: Codable, Equatable {
        let start: Int
        let end: Int
        let text: String
        let review: Bool
    }
    struct Part {
        let start: Int
        let pcm: Data
        let forced: Bool
        var end: Int { start + pcm.count }
    }
    enum Failure: Error { case busy, corrupt, storage }
    static let bytesPerSecond = 32_000
    private static let options: Data.WritingOptions = [.atomic, .completeFileProtectionUnlessOpen]
    let info: Info
    private let directory: URL
    private let file: FileHandle
    private let queue = DispatchQueue(label: "phoenix.dictation.journal", qos: .userInitiated)
    private let lock = NSLock()
    private var failure = false
    private var pending = 0
    private struct Prefix: Codable {
        let bytes: Int
        let complete: Bool
    }
    private var committed: Int
    var failed: Bool { lock.withLock { failure } }
    var bytes: Int { lock.withLock { committed } }
    var hasAudio: Bool { lock.withLock { committed > 0 || pending > 0 } }

    static func discover(at root: URL, owner: Owner) -> [Info] {
        let children = (try? FileManager.default.contentsOfDirectory(at: root, includingPropertiesForKeys: nil)) ?? []
        return children.compactMap { folder -> Info? in
            guard let id = UUID(uuidString: folder.lastPathComponent),
                  let raw = try? Data(contentsOf: folder.appendingPathComponent("info")),
                  let info = try? PropertyListDecoder().decode(Info.self, from: raw),
                  info.id == id, info.owner == owner else { return nil }
            return info
        }.sorted { $0.created > $1.created }
    }

    convenience init(createAt root: URL, owner: Owner, model: DictationModel) throws {
        let info = Info(id: UUID(), owner: owner, model: model, created: Date())
        var directory = root.appendingPathComponent(info.id.uuidString, isDirectory: true)
        try FileManager.default.createDirectory(at: directory, withIntermediateDirectories: true,
            attributes: [.posixPermissions: 0o700, .protectionKey: FileProtectionType.completeUnlessOpen])
        do {
            var attributes = URLResourceValues()
            attributes.isExcludedFromBackup = true
            try directory.setResourceValues(attributes)
            try Data().write(to: directory.appendingPathComponent("audio"), options: Self.options)
            try PropertyListEncoder().encode(Prefix(bytes: 0, complete: true))
                .write(to: directory.appendingPathComponent("prefix"), options: Self.options)
            try PropertyListEncoder().encode(info).write(to: directory.appendingPathComponent("info"), options: Self.options)
            try self.init(recover: info, at: root)
        } catch {
            try? FileManager.default.removeItem(at: directory)
            throw error
        }
    }

    init(recover info: Info, at root: URL) throws {
        self.info = info
        directory = root.appendingPathComponent(info.id.uuidString, isDirectory: true)
        let raw = try Data(contentsOf: directory.appendingPathComponent("info"))
        guard try PropertyListDecoder().decode(Info.self, from: raw) == info else { throw Failure.corrupt }
        file = try FileHandle(forUpdating: directory.appendingPathComponent("audio"))
        guard flock(file.fileDescriptor, LOCK_EX | LOCK_NB) == 0 else { throw Failure.busy }
        let prefix = try PropertyListDecoder().decode(Prefix.self, from: Data(contentsOf: directory.appendingPathComponent("prefix")))
        let length = try file.seekToEnd()
        guard prefix.bytes >= 0, prefix.bytes.isMultiple(of: 2), length >= UInt64(prefix.bytes) else { throw Failure.corrupt }
        committed = prefix.bytes
        failure = !prefix.complete || length != UInt64(prefix.bytes)
    }

    private func checkpoint(_ bytes: Int, complete: Bool) throws {
        try PropertyListEncoder().encode(Prefix(bytes: bytes, complete: complete))
            .write(to: directory.appendingPathComponent("prefix"), options: Self.options)
    }

    func beginSpan() throws {
        guard !failed else { throw Failure.storage }
        try checkpoint(bytes, complete: false)
    }

    func endSpan() {
        queue.async { [self] in
            guard !failed else { return }
            do { try checkpoint(bytes, complete: true) }
            catch { lock.withLock { failure = true } }
        }
    }

    /// The audio tap hands off at most four seconds, never a task per sample.
    func enqueue(_ data: Data) {
        guard !data.isEmpty else { return }
        let accepted = lock.withLock {
            guard !failure, data.count.isMultiple(of: 2), data.count <= Self.bytesPerSecond,
                  pending + data.count <= Self.bytesPerSecond * 4 else { failure = true; return false }
            pending += data.count
            return true
        }
        guard accepted else { return }
        queue.async { [self] in
            defer { lock.withLock { pending -= data.count } }
            guard !failed else { return }
            let offset = bytes
            do {
                try file.seek(toOffset: UInt64(offset))
                try file.write(contentsOf: data)
                try file.synchronize()
                try checkpoint(offset + data.count, complete: false)
                lock.withLock { committed += data.count }
            } catch {
                try? file.truncate(atOffset: UInt64(offset))
                lock.withLock { failure = true }
            }
        }
    }

    func drained() async {
        await withCheckedContinuation { done in queue.async { done.resume() } }
    }

    func discard() throws {
        // endSpan can still be replacing the checkpoint even for a zero-byte take.
        try queue.sync { try FileManager.default.removeItem(at: directory) }
    }

    func result(at offset: Int) throws -> Result? {
        let path = directory.appendingPathComponent("result-\(offset)")
        guard FileManager.default.fileExists(atPath: path.path) else { return nil }
        let result = try PropertyListDecoder().decode(Result.self, from: Data(contentsOf: path))
        guard result.start == offset, result.end > offset, result.end <= bytes,
              result.end.isMultiple(of: 2) else { throw Failure.corrupt }
        return result
    }

    func save(_ result: Result) throws {
        guard try self.result(at: result.start) == nil, result.end > result.start, result.end <= bytes else { throw Failure.corrupt }
        try PropertyListEncoder().encode(result).write(to: directory.appendingPathComponent("result-\(result.start)"), options: Self.options)
    }

    static let exportBytes = 300 * bytesPerSecond

    func wave(part: Int) async throws -> Data {
        try await withCheckedThrowingContinuation { done in
            queue.async { [self] in
                do {
                    guard part >= 0, part <= bytes / Self.exportBytes else { throw Failure.corrupt }
                    let offset = part * Self.exportBytes
                    let length = min(Self.exportBytes, bytes - offset)
                    guard length > 0 else { throw Failure.corrupt }
                    try file.seek(toOffset: UInt64(offset))
                    guard let samples = try file.read(upToCount: length), samples.count == length else { throw Failure.corrupt }
                    var wav = Data("RIFF".utf8)
                    func append<T: FixedWidthInteger>(_ n: T) {
                        var value = n.littleEndian
                        withUnsafeBytes(of: &value) { wav.append(contentsOf: $0) }
                    }
                    append(UInt32(36 + length))
                    wav.append(Data("WAVEfmt ".utf8))
                    append(UInt32(16)); append(UInt16(1)); append(UInt16(1))
                    append(UInt32(16000)); append(UInt32(Self.bytesPerSecond))
                    append(UInt16(2)); append(UInt16(16))
                    wav.append(Data("data".utf8)); append(UInt32(length)); wav.append(samples)
                    done.resume(returning: wav)
                } catch { done.resume(throwing: error) }
            }
        }
    }

    func part(at offset: Int) async throws -> Part {
        try await withCheckedThrowingContinuation { done in
            queue.async { [self] in
                do {
                    let size = min(Self.bytesPerSecond * 25, bytes - offset)
                    guard offset >= 0, size > 0, size.isMultiple(of: 2) else { throw Failure.corrupt }
                    try file.seek(toOffset: UInt64(offset))
                    guard let data = try file.read(upToCount: size), data.count == size else { throw Failure.corrupt }
                    let cut = Self.boundary(data)
                    done.resume(returning: Part(start: offset, pcm: data.prefix(cut.count), forced: cut.forced))
                } catch { done.resume(throwing: error) }
            }
        }
    }

    private static func boundary(_ data: Data) -> (count: Int, forced: Bool) {
        guard data.count >= 25 * bytesPerSecond else { return (data.count, false) }
        return data.withUnsafeBytes { raw in
            var best: Int?
            var lowest = Int64.max
            var fallback = 20 * bytesPerSecond
            var quiet = 0
            for index in stride(from: 16 * bytesPerSecond, to: data.count, by: 640) {
                var energy: Int64 = 0
                for i in stride(from: index, to: index + 640, by: 2) {
                    let value = Int64(Int16(littleEndian: raw.loadUnaligned(fromByteOffset: i, as: Int16.self)))
                    energy += value * value
                }
                if energy < lowest { lowest = energy; fallback = index + 320 }
                quiet = energy <= 90 * 90 * 320 ? quiet + 1 : 0
                let middle = index + 640 - 4800
                if quiet >= 15 && abs(20 * bytesPerSecond - middle) < (best.map { abs(20 * bytesPerSecond - $0) } ?? Int.max) { best = middle }
            }
            return (best ?? fallback, best == nil)
        }
    }
}
