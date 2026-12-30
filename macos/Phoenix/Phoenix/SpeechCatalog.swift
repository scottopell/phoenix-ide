import Foundation
import CryptoKit

struct SpeechCatalog: Sendable {
    struct Entry: Sendable, Identifiable {
        let id: MacDictation.Model
        let repo: String
        let revision: String
        let file: String
        let bytes: Int64
        let digest: String
        var download: URL { URL(string: "https://huggingface.co/handy-computer/\(repo)/resolve/\(revision)/\(file)")! }

        func sizeMatches(_ url: URL) -> Bool {
            let path = url.resolvingSymlinksInPath()
            guard let attrs = try? FileManager.default.attributesOfItem(atPath: path.path),
                  attrs[.type] as? FileAttributeType == .typeRegular else { return false }
            return (attrs[.size] as? NSNumber)?.int64Value == bytes
        }

        func verify(_ file: URL) throws {
            guard sizeMatches(file) else { throw CocoaError(.fileReadCorruptFile) }
            let handle = try FileHandle(forReadingFrom: file)
            defer { try? handle.close() }
            var hash = SHA256()
            while let block = try handle.read(upToCount: 1024 * 1024), !block.isEmpty {
                try Task.checkCancellation()
                hash.update(data: block)
            }
            let actual = hash.finalize().map { String(format: "%02x", $0) }.joined()
            guard actual == digest else { throw CocoaError(.fileReadCorruptFile) }
        }
    }

    static let entries = [
        Entry(id: .cohere, repo: "cohere-transcribe-03-2026-gguf", revision: "7353b6040bdc1be9e5a3823d99d5fe12afe88264",
              file: "cohere-transcribe-03-2026-Q5_K_M.gguf", bytes: 1_770_270_208,
              digest: "14d02f1ad6dd77b3a60f82639879012c3adb4fe25c50a5a47a2c4c661daf1558"),
        Entry(id: .ggufTurbo, repo: "whisper-large-v3-turbo-gguf", revision: "18ada752005f5fddef499256f9a458d0b37a203a",
              file: "whisper-large-v3-turbo-Q5_K_M.gguf", bytes: 619_628_096,
              digest: "06fc9923c09fb3ae878ea12c34d1be3ed18fad039ab14b4b045c7b6c40af56b2"),
    ]
    let directory: URL
    let hub: URL
    init(home: URL = FileManager.default.homeDirectoryForCurrentUser,
         environment: [String: String] = ProcessInfo.processInfo.environment) {
        directory = home.appendingPathComponent("Library/Application Support/Phoenix/Dictation", isDirectory: true)
        if let cache = environment["HF_HUB_CACHE"], cache.hasPrefix("/") { hub = URL(fileURLWithPath: cache) }
        else if let cache = environment["HF_HOME"], cache.hasPrefix("/") { hub = URL(fileURLWithPath: cache).appendingPathComponent("hub") }
        else { hub = home.appendingPathComponent(".cache/huggingface/hub") }
    }

    func candidates(_ entry: Entry) -> [URL] {
        let local = directory.appendingPathComponent(entry.file)
        let repo = hub.appendingPathComponent("models--handy-computer--\(entry.repo)")
        let snapshots = repo.appendingPathComponent("snapshots")
        let revisions = (try? FileManager.default.contentsOfDirectory(atPath: snapshots.path)) ?? []
        var urls = [local]
        for rev in [entry.revision] + revisions.sorted() where rev.count == 40 && rev.allSatisfy(\.isHexDigit) {
            urls.append(snapshots.appendingPathComponent(rev).appendingPathComponent(entry.file))
        }
        var seen = Set<URL>()
        return urls.filter { entry.sizeMatches($0) && seen.insert($0.resolvingSymlinksInPath()).inserted }
    }

    func find(_ entry: Entry) -> URL? { candidates(entry).first }

    func verified(_ entry: Entry, preferred: URL?) throws -> URL? {
        var seen = Set<URL>()
        for path in [preferred].compactMap({ $0 }) + candidates(entry) {
            try Task.checkCancellation()
            if !seen.insert(path.resolvingSymlinksInPath()).inserted { continue }
            do { try entry.verify(path); return path }
            catch is CancellationError { throw CancellationError() }
            catch { continue }
        }
        return nil
    }

    func install(_ entry: Entry, from temporary: URL) throws -> URL {
        try entry.verify(temporary)
        try Task.checkCancellation()
        let files = FileManager.default
        try files.createDirectory(at: directory, withIntermediateDirectories: true, attributes: [.posixPermissions: 0o700])
        let target = directory.appendingPathComponent(entry.file)
        let staging = directory.appendingPathComponent(UUID().uuidString + ".partial")
        try files.moveItem(at: temporary, to: staging)
        defer { try? files.removeItem(at: staging) }
        try Task.checkCancellation()
        if files.fileExists(atPath: target.path) {
            if (try? entry.verify(target)) != nil { return target }
            try Task.checkCancellation()
            _ = try files.replaceItemAt(target, withItemAt: staging)
        } else {
            try files.moveItem(at: staging, to: target)
        }
        return target
    }

    func download(_ entry: Entry) async throws -> URL {
        let config = URLSessionConfiguration.ephemeral
        config.httpShouldSetCookies = false
        config.httpCookieStorage = nil
        config.urlCredentialStorage = nil
        config.urlCache = nil
        let session = URLSession(configuration: config)
        defer { session.invalidateAndCancel() }
        let (temp, response) = try await session.download(from: entry.download)
        defer { try? FileManager.default.removeItem(at: temp) }
        guard let http = response as? HTTPURLResponse, http.statusCode == 200, response.url?.scheme == "https" else {
            throw URLError(.badServerResponse)
        }
        return try install(entry, from: temp)
    }
}
