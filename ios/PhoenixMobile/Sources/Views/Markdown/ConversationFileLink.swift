import Foundation

/// A recognized workspace, worktree, or Coordinator-home file link target emitted by
/// `phoenix-markdown`, with optional `:line[:col]`, `:line-end`, `#Lline`, or `#Lline-Lend`
/// anchor. Never matches URLs with a scheme (such as `file://` or `https://`).
struct ConversationFileTarget: Equatable, Hashable, Identifiable {
    let rawPath: String
    let line: Int?
    let endLine: Int?

    var id: String { displayString }

    var displayString: String {
        guard let line else { return rawPath }
        if let endLine, endLine > line {
            return "\(rawPath):\(line)-\(endLine)"
        }
        return "\(rawPath):\(line)"
    }

    init(rawPath: String, line: Int? = nil, endLine: Int? = nil) {
        self.rawPath = rawPath
        self.line = line
        self.endLine = endLine
    }

    init?(url: URL) {
        guard url.scheme == nil,
              url.host == nil,
              let components = URLComponents(url: url, resolvingAgainstBaseURL: false),
              components.query == nil
        else { return nil }

        let rawPathWithColon = components.path
        guard !rawPathWithColon.isEmpty,
              !rawPathWithColon.hasPrefix("//"),
              !rawPathWithColon.contains("\\")
        else { return nil }

        let hashLines: (Int, Int?)?
        if let fragment = components.fragment {
            guard let parsed = Self.parseLineHash(fragment) else { return nil }
            hashLines = parsed
        } else {
            hashLines = nil
        }

        guard let (corePath, colonLines) = Self.splitColonLineSuffix(rawPathWithColon) else {
            return nil
        }
        if hashLines != nil && colonLines != nil {
            return nil
        }
        guard !corePath.contains(":"),
              Self.isValidFilePathCore(corePath)
        else { return nil }

        let resolvedLines = colonLines ?? hashLines
        self.rawPath = corePath
        self.line = resolvedLines?.0
        self.endLine = resolvedLines?.1
    }

    private static let allowedExtensions: Set<String> = [
        "md", "markdown", "rs", "ts", "tsx", "js", "jsx", "py", "go", "json", "yaml", "yml",
        "toml", "txt", "css", "scss", "html", "htm", "vue", "svelte", "sh", "bash", "sql",
        "graphql", "proto", "xml", "ini", "env", "conf", "cfg", "lock", "c", "h", "cpp", "hpp",
        "java", "kt", "swift", "rb", "php", "ex", "exs", "hs", "ml", "zig", "scala", "mod",
        "sum", "png", "jpg", "jpeg", "gif", "svg", "webp", "ico", "bmp", "tiff", "tif",
    ]

    private static let knownExtensionlessFiles: Set<String> = [
        "Makefile", "Dockerfile", "Justfile", "README", "LICENSE",
        "Gemfile", "Rakefile", ".gitignore", ".gitattributes", ".dockerignore", ".editorconfig",
    ]

    private static let excludedAbsoluteNamespaces: Set<String> = [
        "api", "preview", "assets", "share", "s", "c",
        "product-conversations", "chains", "global", "transcript",
    ]

    private static func isPathChar(_ scalar: UnicodeScalar) -> Bool {
        guard scalar.isASCII else { return false }
        let v = scalar.value
        return (v >= 0x30 && v <= 0x39)
            || (v >= 0x41 && v <= 0x5A)
            || (v >= 0x61 && v <= 0x7A)
            || v == 0x5F || v == 0x2E || v == 0x2D
    }

    private static func parsePositiveLine(_ value: Substring) -> Int? {
        guard !value.isEmpty, value.unicodeScalars.allSatisfy({ $0.isASCII && $0.value >= 0x30 && $0.value <= 0x39 }),
              let number = Int(value), number > 0
        else { return nil }
        return number
    }

    private static func parseLineHash(_ fragment: String) -> (Int, Int?)? {
        guard fragment.hasPrefix("L") else { return nil }
        let rest = fragment.dropFirst()
        if let dash = rest.firstIndex(of: "-") {
            let startStr = rest[..<dash]
            var endStr = rest[rest.index(after: dash)...]
            if endStr.hasPrefix("L") { endStr = endStr.dropFirst() }
            guard let start = parsePositiveLine(startStr),
                  let end = parsePositiveLine(endStr),
                  end >= start
            else { return nil }
            return (start, end)
        }
        guard let start = parsePositiveLine(rest) else { return nil }
        return (start, nil)
    }

    private static func splitColonLineSuffix(_ value: String) -> (String, (Int, Int?)?)? {
        guard let colon = value.firstIndex(of: ":") else {
            return (value, nil)
        }
        let path = String(value[..<colon])
        let suffix = value[value.index(after: colon)...]
        guard !suffix.isEmpty else { return nil }
        if let secondColon = suffix.firstIndex(of: ":") {
            let lineStr = suffix[..<secondColon]
            let colStr = suffix[suffix.index(after: secondColon)...]
            guard let line = parsePositiveLine(lineStr),
                  parsePositiveLine(colStr) != nil
            else { return nil }
            return (path, (line, nil))
        }
        if let dash = suffix.firstIndex(of: "-") {
            let startStr = suffix[..<dash]
            let endStr = suffix[suffix.index(after: dash)...]
            guard let start = parsePositiveLine(startStr),
                  let end = parsePositiveLine(endStr),
                  end >= start
            else { return nil }
            return (path, (start, end))
        }
        guard let line = parsePositiveLine(suffix) else { return nil }
        return (path, (line, nil))
    }

    private static func hasRecognizedExtension(_ filename: Substring) -> Bool {
        guard let dot = filename.lastIndex(of: ".") else { return false }
        let stem = filename[..<dot]
        let ext = filename[filename.index(after: dot)...].lowercased()
        return !stem.isEmpty && allowedExtensions.contains(ext)
    }

    private static func isValidFilePathCore(_ path: String) -> Bool {
        if path.hasPrefix("/") {
            let segments = path.dropFirst().split(separator: "/", omittingEmptySubsequences: false)
            guard segments.count >= 2 else { return false }
            guard !excludedAbsoluteNamespaces.contains(segments[0].lowercased()) else { return false }
            guard segments.allSatisfy({ seg in
                !seg.isEmpty && seg != "." && seg != ".." && seg.unicodeScalars.allSatisfy(isPathChar)
            }) else { return false }
            let last = segments[segments.count - 1]
            return hasRecognizedExtension(last) || knownExtensionlessFiles.contains(String(last))
        }
        let segments = path.split(separator: "/", omittingEmptySubsequences: false)
        guard let last = segments.last,
              !last.isEmpty, last != ".", last != "..",
              last.unicodeScalars.allSatisfy(isPathChar)
        else { return false }
        let leadingValid = segments.dropLast().allSatisfy { seg in
            !seg.isEmpty && seg.unicodeScalars.allSatisfy(isPathChar)
        }
        return leadingValid && hasRecognizedExtension(last)
    }
}

/// Lexical client-side root-bound resolution for in-conversation document links.
/// Normalizes relative and sibling paths lexically against the confirmed active
/// conversation root before any `/api/files/read` request is issued. This is a
/// lexical client check only (it cannot inspect server-side symlinks); the server's
/// `/api/files/read` independently enforces its shared instance-wide canonical
/// file-root allowlist (not per-conversation isolation).
enum RootBoundPathResolution: Equatable {
    case resolved(absolutePath: String, displayPath: String)
    case unavailable(title: String, message: String)

    static func resolve(
        _ target: ConversationFileTarget,
        activeRoot: String?,
        relativeToDocument documentPath: String? = nil
    ) -> RootBoundPathResolution {
        guard let activeRoot,
              let normalizedRoot = normalizeAbsolutePosixPath(activeRoot),
              normalizedRoot != "/"
        else {
            return .unavailable(
                title: "Workspace root unavailable",
                message: "This document cannot be opened until the conversation has a confirmed active workspace root on the server."
            )
        }

        let candidate: String
        if target.rawPath.hasPrefix("/") {
            candidate = target.rawPath
        } else if let documentPath,
                  let normalizedDoc = normalizeAbsolutePosixPath(documentPath),
                  normalizedDoc.hasPrefix(normalizedRoot + "/") {
            let parentDir: String
            if let slash = normalizedDoc.lastIndex(of: "/"), slash > normalizedDoc.startIndex {
                parentDir = String(normalizedDoc[..<slash])
            } else {
                parentDir = normalizedRoot
            }
            candidate = "\(parentDir)/\(target.rawPath)"
        } else {
            candidate = "\(normalizedRoot)/\(target.rawPath)"
        }

        guard let normalized = normalizeAbsolutePosixPath(candidate) else {
            return .unavailable(
                title: "Invalid document path",
                message: "This path could not be resolved safely inside the conversation workspace."
            )
        }

        guard normalized != normalizedRoot else {
            return .unavailable(
                title: "Directory links are unsupported",
                message: "Phoenix on iOS opens individual files only, not directories."
            )
        }

        let prefix = normalizedRoot + "/"
        guard normalized.hasPrefix(prefix) else {
            return .unavailable(
                title: "Outside workspace root",
                message: "This path resolves outside the active conversation's workspace root and cannot be opened here."
            )
        }

        let displayPath = String(normalized.dropFirst(prefix.count))
        return .resolved(absolutePath: normalized, displayPath: displayPath)
    }

    static func normalizeAbsolutePosixPath(_ raw: String) -> String? {
        guard raw.hasPrefix("/"),
              !raw.unicodeScalars.contains(where: { $0.value == 0 || CharacterSet.controlCharacters.contains($0) })
        else { return nil }
        var stack: [Substring] = []
        for part in raw.split(separator: "/", omittingEmptySubsequences: true) {
            if part == "." { continue }
            if part == ".." {
                if !stack.isEmpty { stack.removeLast() }
                continue
            }
            stack.append(part)
        }
        return stack.isEmpty ? "/" : "/" + stack.joined(separator: "/")
    }
}
