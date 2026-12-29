import SwiftUI
import UIKit

/// Request created strictly on explicit user tap of an eligible workspace or
/// Coordinator-home file link inside an active conversation. Never auto-fetched on render.
struct DocumentSheetRequest: Identifiable, Equatable {
    let id = UUID()
    let target: ConversationFileTarget
    let activeRoot: String?
    let unconfirmedReason: String?
}

/// Minimal tap-only, read-only sheet for viewing an authorized server document
/// (workspace, worktree, or Coordinator-home evidence file) on iOS/iPadOS.
/// Never a general file browser; every initial and relative sibling path is
/// strictly contained inside `activeRoot` before `/api/files/read` is called.
struct DocumentSheetView: View {
    @Environment(AppModel.self) private var model
    @Environment(\.dismiss) private var dismiss

    let request: DocumentSheetRequest
    let onOpenConversationLink: (URL) -> Void

    private struct HistoryEntry: Identifiable, Equatable {
        let id = UUID()
        let target: ConversationFileTarget
        let resolution: RootBoundPathResolution
    }

    private enum LoadState: Equatable {
        case loading
        case text(content: String, category: String)
        case image(UIImage)
        case unavailable(title: String, message: String)
    }

    @State private var history: [HistoryEntry]
    @State private var loadState: LoadState = .loading
    @State private var showMarkdownSource = false

    init(request: DocumentSheetRequest, onOpenConversationLink: @escaping (URL) -> Void) {
        self.request = request
        self.onOpenConversationLink = onOpenConversationLink
        let resolution: RootBoundPathResolution
        if let reason = request.unconfirmedReason {
            resolution = .unavailable(title: "Workspace root unconfirmed", message: reason)
        } else {
            resolution = RootBoundPathResolution.resolve(request.target, activeRoot: request.activeRoot)
        }
        _history = State(initialValue: [HistoryEntry(target: request.target, resolution: resolution)])
    }

    private var current: HistoryEntry {
        history.last ?? HistoryEntry(
            target: request.target,
            resolution: .unavailable(title: "Document unavailable", message: "No document selected.")
        )
    }

    private var currentAbsolutePath: String? {
        if case .resolved(let absolutePath, _) = current.resolution { return absolutePath }
        return nil
    }

    private var navigationTitleText: String {
        switch current.resolution {
        case .resolved(_, let displayPath):
            return displayPath.split(separator: "/").last.map(String.init) ?? displayPath
        case .unavailable:
            return current.target.rawPath.split(separator: "/").last.map(String.init) ?? "Document"
        }
    }

    private var subtitlePath: String? {
        guard case .resolved(_, let displayPath) = current.resolution else { return nil }
        guard let line = current.target.line else { return displayPath }
        if let endLine = current.target.endLine, endLine > line {
            return "\(displayPath):\(line)-\(endLine)"
        }
        return "\(displayPath):\(line)"
    }

    var body: some View {
        NavigationStack {
            Group {
                switch loadState {
                case .loading:
                    ProgressView("Loading document…")
                        .frame(maxWidth: .infinity, maxHeight: .infinity)
                case .text(let content, let category):
                    textContent(content: content, category: category)
                case .image(let uiImage):
                    ScrollView([.vertical, .horizontal]) {
                        Image(uiImage: uiImage)
                            .resizable()
                            .scaledToFit()
                            .padding()
                    }
                    .frame(maxWidth: .infinity, maxHeight: .infinity)
                case .unavailable(let title, let message):
                    ContentUnavailableView(
                        title,
                        systemImage: "doc.questionmark",
                        description: Text(message)
                    )
                }
            }
            .navigationTitle(navigationTitleText)
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .cancellationAction) {
                    if history.count > 1 {
                        Button("Back") {
                            history.removeLast()
                        }
                    }
                }
                ToolbarItemGroup(placement: .primaryAction) {
                    if case .text(_, let category) = loadState, category == "markdown" {
                        Button(showMarkdownSource ? "Rendered" : "Source") {
                            showMarkdownSource.toggle()
                        }
                    }
                    Button("Done") { dismiss() }
                }
            }
            .safeAreaInset(edge: .top, spacing: 0) {
                if let subtitlePath {
                    HStack(spacing: 6) {
                        Image(systemName: "doc.text")
                            .font(.caption2)
                            .foregroundStyle(.secondary)
                        Text(subtitlePath)
                            .font(.caption2.monospaced())
                            .foregroundStyle(.secondary)
                            .lineLimit(1)
                            .truncationMode(.middle)
                        Spacer(minLength: 0)
                    }
                    .padding(.horizontal, 14)
                    .padding(.vertical, 6)
                    .background(.bar)
                    .overlay(alignment: .bottom) { Divider() }
                }
            }
            .task(id: current.id) {
                await loadCurrentDocument()
            }
        }
    }

    @ViewBuilder
    private func textContent(content: String, category: String) -> some View {
        if category == "markdown" && !showMarkdownSource {
            ScrollView {
                MarkdownView(content: MarkdownContent(ordinal: 0, document: MarkdownParser.parse(content)))
                    .padding(14)
                    .environment(\.openURL, OpenURLAction { url in
                        handleInDocumentURL(url)
                    })
            }
        } else {
            DocumentLineView(
                content: content,
                highlightStart: current.target.line,
                highlightEnd: current.target.endLine ?? current.target.line
            )
        }
    }

    private func handleInDocumentURL(_ url: URL) -> OpenURLAction.Result {
        if let sibling = ConversationFileTarget(url: url) {
            let resolution = RootBoundPathResolution.resolve(
                sibling,
                activeRoot: request.activeRoot,
                relativeToDocument: currentAbsolutePath
            )
            history.append(HistoryEntry(target: sibling, resolution: resolution))
            return .handled
        }
        let serverURL = URL(string: model.serverURLString)
        if ConversationLink(url: url, serverURL: serverURL) != nil {
            dismiss()
            onOpenConversationLink(url)
            return .handled
        }
        return ConversationLink.shouldOpenExternally(url) ? .systemAction : .discarded
    }

    /// Whether an async load completion or error belongs to the still-active document entry
    /// and was not produced by task/URLSession cancellation (for example, when the user hits
    /// Back while a sibling document is still loading).
    nonisolated static func shouldPublishLoadResult(
        requestedEntryID: UUID,
        currentEntryID: UUID,
        isCancelled: Bool,
        error: Error? = nil
    ) -> Bool {
        guard !isCancelled, requestedEntryID == currentEntryID else { return false }
        if let error {
            if error is CancellationError { return false }
            if (error as? URLError)?.code == .cancelled { return false }
            if case .transport(let underlying) = error as? APIError,
               underlying is CancellationError || (underlying as? URLError)?.code == .cancelled {
                return false
            }
        }
        return true
    }

    private func loadCurrentDocument() async {
        let requestedEntry = current
        showMarkdownSource = requestedEntry.target.line != nil
        switch requestedEntry.resolution {
        case .unavailable(let title, let message):
            loadState = .unavailable(title: title, message: message)
            return
        case .resolved(let absolutePath, _):
            guard let activeRoot = request.activeRoot,
                  let normalizedRoot = RootBoundPathResolution.normalizeAbsolutePosixPath(activeRoot)
            else {
                loadState = .unavailable(
                    title: "Workspace root unavailable",
                    message: "No confirmed active workspace root is available for this conversation."
                )
                return
            }
            guard let api = model.api else {
                loadState = .unavailable(
                    title: "Server not configured",
                    message: "Configure and sign in to your Phoenix server to read workspace documents."
                )
                return
            }
            guard model.connectivity.isOnline else {
                loadState = .unavailable(
                    title: "Offline",
                    message: "Reconnect to your Phoenix server to load this document."
                )
                return
            }
            loadState = .loading
            do {
                let response = try await api.readFile(path: absolutePath, cwd: normalizedRoot)
                guard Self.shouldPublishLoadResult(
                    requestedEntryID: requestedEntry.id,
                    currentEntryID: current.id,
                    isCancelled: Task.isCancelled
                ) else { return }
                switch response {
                case .text(let content, _, let category):
                    showMarkdownSource = (category == "markdown" && requestedEntry.target.line != nil)
                    loadState = .text(content: content, category: category)
                case .image(_, let previewURL):
                    let data = try await api.readPreviewImageData(previewURL: previewURL)
                    guard Self.shouldPublishLoadResult(
                        requestedEntryID: requestedEntry.id,
                        currentEntryID: current.id,
                        isCancelled: Task.isCancelled
                    ) else { return }
                    if let uiImage = UIImage(data: data) {
                        loadState = .image(uiImage)
                    } else {
                        loadState = .unavailable(
                            title: "Unable to display image",
                            message: "The server returned image data that iOS could not decode."
                        )
                    }
                }
            } catch let error as APIError {
                guard Self.shouldPublishLoadResult(
                    requestedEntryID: requestedEntry.id,
                    currentEntryID: current.id,
                    isCancelled: Task.isCancelled,
                    error: error
                ) else { return }
                loadState = Self.mapAPIError(error)
            } catch {
                guard Self.shouldPublishLoadResult(
                    requestedEntryID: requestedEntry.id,
                    currentEntryID: current.id,
                    isCancelled: Task.isCancelled,
                    error: error
                ) else { return }
                loadState = .unavailable(
                    title: "Unable to load document",
                    message: error.localizedDescription
                )
            }
        }
    }

    private static func mapAPIError(_ error: APIError) -> LoadState {
        switch error {
        case .http(let status, let body):
            switch status {
            case 401, 403:
                return .unavailable(
                    title: "Authentication required",
                    message: "Sign in to your Phoenix server in Settings to read workspace documents."
                )
            case 404:
                return .unavailable(
                    title: "Document not found",
                    message: "This file does not exist on the server or is not permitted by the server's file-reading allowlist."
                )
            case 400, 413:
                let detail = Self.extractErrorMessage(from: body)
                return .unavailable(
                    title: "Document cannot be displayed",
                    message: detail ?? "This file is binary, a directory, or exceeds the 10 MB viewer limit."
                )
            default:
                return .unavailable(
                    title: "Server error (HTTP \(status))",
                    message: Self.extractErrorMessage(from: body) ?? "The server could not read this file."
                )
            }
        case .certificatePinMismatch:
            return .unavailable(
                title: "Certificate changed",
                message: error.localizedDescription
            )
        case .transport:
            return .unavailable(
                title: "Connection failed",
                message: "Could not reach your Phoenix server to read this document."
            )
        case .unexpectedDocumentResponse(let detail):
            return .unavailable(
                title: "Unexpected server response",
                message: detail
            )
        case .decoding, .invalidURL:
            return .unavailable(
                title: "Unable to load document",
                message: error.localizedDescription
            )
        }
    }

    private static func extractErrorMessage(from body: String) -> String? {
        guard let data = body.data(using: .utf8),
              let object = try? JSONSerialization.jsonObject(with: data) as? [String: Any],
              let message = object["error"] as? String,
              !message.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
        else { return nil }
        return message
    }
}

/// Numbered monospace source viewer for non-Markdown files and line-anchored links.
private struct DocumentLineView: View {
    let content: String
    let highlightStart: Int?
    let highlightEnd: Int?

    private var lines: [String] {
        content.components(separatedBy: "\n")
    }

    private func isHighlighted(_ lineNumber: Int) -> Bool {
        guard let start = highlightStart else { return false }
        let end = max(start, highlightEnd ?? start)
        return lineNumber >= start && lineNumber <= end
    }

    var body: some View {
        let allLines = lines
        ScrollViewReader { proxy in
            ScrollView([.vertical, .horizontal]) {
                LazyVStack(alignment: .leading, spacing: 2) {
                    ForEach(Array(allLines.enumerated()), id: \.offset) { index, line in
                        let lineNumber = index + 1
                        HStack(alignment: .firstTextBaseline, spacing: 10) {
                            Text("\(lineNumber)")
                                .font(.caption.monospacedDigit())
                                .foregroundStyle(.secondary)
                                .frame(minWidth: 36, alignment: .trailing)
                            Text(verbatim: line.isEmpty ? " " : line)
                                .font(.footnote.monospaced())
                                .textSelection(.enabled)
                                .frame(maxWidth: .infinity, alignment: .leading)
                        }
                        .padding(.horizontal, 10)
                        .padding(.vertical, 1)
                        .background(isHighlighted(lineNumber) ? Color.accentColor.opacity(0.16) : Color.clear)
                        .id(lineNumber)
                    }
                }
                .padding(.vertical, 10)
            }
            .onAppear {
                if let start = highlightStart, start >= 1, start <= allLines.count {
                    proxy.scrollTo(start, anchor: .center)
                }
            }
        }
    }
}
