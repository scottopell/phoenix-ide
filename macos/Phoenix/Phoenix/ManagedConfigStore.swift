import Darwin
import Foundation

struct ManagedConfigDocument: Sendable {
    let text: String
    let url: URL
    fileprivate let target: ConfigTarget
    fileprivate let file: ConfigFileStamp?

    var resolvedURL: URL {
        target.missing.reduce(target.parent) { $0.appendingPathComponent($1, isDirectory: true) }
            .appendingPathComponent(target.name, isDirectory: false)
    }
}

enum ManagedConfigStoreError: LocalizedError, Equatable {
    case changed
    case notRegularFile
    case invalidUTF8
    case invalidTOMLStructure
    case staticAPIKey

    var errorDescription: String? {
        switch self {
        case .changed: "config.toml or its location changed outside Phoenix. Reload the file before saving."
        case .notRegularFile: "The verified config.toml path does not point to a regular file."
        case .invalidUTF8: "config.toml is not valid UTF-8."
        case .invalidTOMLStructure: "Could not check the TOML keys. Correct the TOML structure and try again."
        case .staticAPIKey: "Static API keys cannot be saved in config.toml. Use an environment variable or a credential helper instead."
        }
    }
}

enum ManagedConfigStore {
    static func load(at url: URL, exists: Bool) throws -> ManagedConfigDocument {
        let target = try ConfigTarget.resolve(url)
        let result = try target.read()
        guard (result != nil) == exists, try ConfigTarget.resolve(url) == target else {
            throw ManagedConfigStoreError.changed
        }
        let bytes = result?.bytes ?? Data()
        let text = String(decoding: bytes, as: UTF8.self)
        guard bytes.elementsEqual(text.utf8) else { throw ManagedConfigStoreError.invalidUTF8 }
        return ManagedConfigDocument(text: text, url: url, target: target, file: result?.stamp)
    }

    static func save(
        _ text: String,
        replacing document: ManagedConfigDocument,
        validate: @Sendable (URL) async throws -> Void,
        recheck: @Sendable () async throws -> Void
    ) async throws -> ManagedConfigDocument {
        try checkKeys(text)
        try requireUnchanged(document, at: document.target)
        let data = Data(text.utf8)
        let temp = try makeValidationDirectory()
        defer { try? FileManager.default.removeItem(at: temp) }
        let candidate = temp.appendingPathComponent("config.toml")
        let tempDir = try ConfigDirectory(temp)
        _ = try tempDir.createFile(named: candidate.lastPathComponent, bytes: data)
        try await validate(candidate)
        try await recheck()
        try Task.checkCancellation()
        try requireUnchanged(document, at: document.target)

        let parent = try document.target.openParent(createMissing: true)
        let stageName = ".phoenix-config-\(UUID().uuidString)"
        let stage = try parent.createFile(named: stageName, bytes: data)
        var installed = false
        defer { if !installed { _ = unlinkat(parent.fd, stageName, 0) } }
        let target = ConfigTarget(parent: parent.url, identity: parent.identity, missing: [], name: document.target.name)
        try requireUnchanged(document, at: target)
        try Task.checkCancellation()

        let status = if document.file == nil {
            renameatx_np(parent.fd, stageName, parent.fd, target.name, UInt32(RENAME_EXCL))
        } else {
            renameat(parent.fd, stageName, parent.fd, target.name)
        }
        if status != 0 {
            let code = errno
            if code == EEXIST || code == ENOENT { throw ManagedConfigStoreError.changed }
            throw configPOSIXError(code)
        }

        installed = true
        // rename can change the staged inode's ctime; read the installed stamp.
        let stamp = (try? ConfigFileStamp(statForDescriptor(stage.handle.fileDescriptor))) ?? stage.stamp
        return ManagedConfigDocument(text: text, url: document.url, target: target, file: stamp)
    }

    private static func requireUnchanged(_ document: ManagedConfigDocument, at expected: ConfigTarget) throws {
        let current: ConfigTarget
        let existing: (stamp: ConfigFileStamp, bytes: Data)?
        do {
            current = try ConfigTarget.resolve(document.url)
            guard current == expected else { throw ManagedConfigStoreError.changed }
            existing = try current.read()
        } catch {
            throw ManagedConfigStoreError.changed
        }
        guard existing?.stamp == document.file,
              existing.map({ $0.bytes.elementsEqual(document.text.utf8) }) ?? document.text.isEmpty else {
            throw ManagedConfigStoreError.changed
        }
    }

    private static func checkKeys(_ text: String) throws {
        do {
            try UserConfigTomlParser.visitDocumentKeys(text) { path in
                guard let last = path.last?.lowercased() else { return }
                let apiKey = last == "api_key" || last.hasSuffix("_api_key")
                let credentialHeaders = ["authorization", "proxy-authorization", "x-api-key", "api-key", "x-goog-api-key"]
                let headerMap = path.dropLast().last
                let isHeader = headerMap == "custom_headers" || headerMap == "headers"
                let header = last.trimmingCharacters(in: .whitespacesAndNewlines)
                let accessSecret = path.first == "access"
                    && (path.count == 3 || (path.count == 4 && path[2] == "auth"))
                    && ["key", "value", "token"].contains(last)
                let mcpBearer = path.count == 4 && path.first == "mcp_servers" && path[2] == "auth" && last == "bearer"
                if apiKey || (isHeader && credentialHeaders.contains(header)) || accessSecret || mcpBearer {
                    throw ManagedConfigStoreError.staticAPIKey
                }
            }
        } catch ManagedConfigStoreError.staticAPIKey {
            throw ManagedConfigStoreError.staticAPIKey
        } catch {
            // Key parser diagnostics can contain text from the document.
            throw ManagedConfigStoreError.invalidTOMLStructure
        }
    }

    private static func makeValidationDirectory() throws -> URL {
        let template = URL(fileURLWithPath: NSTemporaryDirectory(), isDirectory: true)
            .appendingPathComponent("phoenix-config-XXXXXX")
        var path = Array(template.path.utf8CString)
        guard mkdtemp(&path) != nil else { throw configPOSIXError() }
        return URL(fileURLWithFileSystemRepresentation: path, isDirectory: true, relativeTo: nil)
    }
}

fileprivate struct ConfigIdentity: Equatable, Sendable {
    let device: dev_t
    let inode: ino_t

    init(_ info: stat) {
        device = info.st_dev
        inode = info.st_ino
    }
}

fileprivate struct ConfigFileStamp: Equatable, Sendable {
    let identity: ConfigIdentity
    let size: off_t
    let modifiedSeconds: Int
    let modifiedNanos: Int
    let changedSeconds: Int
    let changedNanos: Int

    init(_ info: stat) {
        identity = ConfigIdentity(info)
        size = info.st_size
        modifiedSeconds = info.st_mtimespec.tv_sec
        modifiedNanos = info.st_mtimespec.tv_nsec
        changedSeconds = info.st_ctimespec.tv_sec
        changedNanos = info.st_ctimespec.tv_nsec
    }
}

fileprivate struct ConfigTarget: Equatable, Sendable {
    let parent: URL
    let identity: ConfigIdentity
    let missing: [String]
    let name: String

    static func resolve(_ url: URL) throws -> Self {
        guard url.isFileURL, url.path.hasPrefix("/"), !url.path.utf8.contains(0) else {
            throw ManagedConfigStoreError.notRegularFile
        }
        let location = try canonicalLocation(url)
        guard location.path != "/", !["", ".", ".."].contains(location.lastPathComponent) else {
            throw ManagedConfigStoreError.notRegularFile
        }
        var parent = location.deletingLastPathComponent()
        var missing: [String] = []
        while true {
            do {
                let directory = try ConfigDirectory(parent)
                return Self(parent: parent, identity: directory.identity, missing: missing.reversed(), name: location.lastPathComponent)
            } catch let error as POSIXError where error.code == .ENOENT {
                guard parent.path != "/" else { throw error }
                missing.append(parent.lastPathComponent)
                parent.deleteLastPathComponent()
            }
        }
    }

    private static func canonicalLocation(_ url: URL, remainingLinks: Int = 40) throws -> URL {
        if let resolved = realpath(url.path, nil) {
            defer { free(resolved) }
            return URL(fileURLWithFileSystemRepresentation: resolved, isDirectory: false, relativeTo: nil)
        }
        guard errno == ENOENT else { throw configPOSIXError() }
        let name = url.lastPathComponent
        guard !["", "/", ".", ".."].contains(name) else { throw ManagedConfigStoreError.notRegularFile }
        let parent = url.deletingLastPathComponent()
        var info = stat()
        if lstat(url.path, &info) == 0 {
            guard info.st_mode & S_IFMT == S_IFLNK, remainingLinks > 0 else {
                throw ManagedConfigStoreError.changed
            }
            let link = try FileManager.default.destinationOfSymbolicLink(atPath: url.path)
            let destination = link.hasPrefix("/") ? URL(fileURLWithPath: link) : parent.appendingPathComponent(link)
            return try canonicalLocation(destination, remainingLinks: remainingLinks - 1)
        }
        guard errno == ENOENT else { throw configPOSIXError() }
        return try canonicalLocation(parent, remainingLinks: remainingLinks).appendingPathComponent(name)
    }

    func openParent(createMissing: Bool) throws -> ConfigDirectory {
        var directory = try ConfigDirectory(parent)
        guard directory.identity == identity else { throw ManagedConfigStoreError.changed }
        if createMissing {
            for name in missing {
                guard mkdirat(directory.fd, name, 0o700) == 0 else {
                    if errno == EEXIST { throw ManagedConfigStoreError.changed }
                    throw configPOSIXError()
                }
                directory = try ConfigDirectory(directory.url.appendingPathComponent(name, isDirectory: true), relativeTo: directory)
            }
        }
        return directory
    }

    func read() throws -> (stamp: ConfigFileStamp, bytes: Data)? {
        guard missing.isEmpty else { return nil }
        let directory = try openParent(createMissing: false)
        let fd = openat(directory.fd, name, O_RDONLY | O_NOFOLLOW | O_NONBLOCK | O_CLOEXEC)
        if fd < 0 {
            if errno == ENOENT { return nil }
            if errno == ELOOP { throw ManagedConfigStoreError.changed }
            throw configPOSIXError()
        }
        let handle = FileHandle(fileDescriptor: fd, closeOnDealloc: true)
        let info = try statForDescriptor(fd)
        guard info.st_mode & S_IFMT == S_IFREG else { throw ManagedConfigStoreError.notRegularFile }
        let stamp = ConfigFileStamp(info)
        let bytes = try handle.readToEnd() ?? Data()
        var visible = stat()
        guard fstatat(directory.fd, name, &visible, AT_SYMLINK_NOFOLLOW) == 0,
              ConfigFileStamp(visible) == stamp else { throw ManagedConfigStoreError.changed }
        return (stamp, bytes)
    }
}

private final class ConfigDirectory {
    let url: URL
    let fd: Int32
    let identity: ConfigIdentity

    init(_ url: URL, relativeTo parent: ConfigDirectory? = nil) throws {
        let flags = O_RDONLY | O_DIRECTORY | O_NOFOLLOW | O_CLOEXEC
        let fd = if let parent { openat(parent.fd, url.lastPathComponent, flags) } else { open(url.path, flags) }
        guard fd >= 0 else { throw configPOSIXError() }
        do {
            identity = ConfigIdentity(try statForDescriptor(fd))
        } catch {
            _ = close(fd)
            throw error
        }
        self.url = url
        self.fd = fd
    }

    deinit { _ = close(fd) }

    func createFile(named name: String, bytes: Data) throws -> (handle: FileHandle, stamp: ConfigFileStamp) {
        let fd = openat(self.fd, name, O_WRONLY | O_CREAT | O_EXCL | O_NOFOLLOW | O_CLOEXEC, 0o600)
        guard fd >= 0 else { throw configPOSIXError() }
        let handle = FileHandle(fileDescriptor: fd, closeOnDealloc: true)
        do {
            guard fchmod(fd, 0o600) == 0 else { throw configPOSIXError() }
            try handle.write(contentsOf: bytes)
            try handle.synchronize()
            return (handle, ConfigFileStamp(try statForDescriptor(fd)))
        } catch {
            _ = unlinkat(self.fd, name, 0)
            throw error
        }
    }
}

private func statForDescriptor(_ fd: Int32) throws -> stat {
    var info = stat()
    guard fstat(fd, &info) == 0 else { throw configPOSIXError() }
    return info
}

private func configPOSIXError(_ code: Int32 = errno) -> POSIXError {
    POSIXError(POSIXError.Code(rawValue: code) ?? .EIO)
}
