import PhotosUI
import SwiftUI

/// Creates a conversation on the server (requires connectivity — the server
/// validates the working directory and mints the id/slug). The directory
/// field shows inline validity per the Phoenix feedback pattern.
struct NewConversationView: View {
    @Environment(AppModel.self) private var model
    @Environment(\.dismiss) private var dismiss

    @AppStorage(AppModel.lastCwdKey) private var cwd = ""
    @State private var firstMessage = ""
    /// The server's recent working directories, newest first.
    @State private var serverDirectories: [String] = []
    @State private var modelIDs: [String] = []
    @State private var selectedModel: String?
    @State private var serverDefaultModel: String?
    @State private var modelsAvailable = true
    @State private var loadingModels = false
    @State private var modelsError: String?
    @State private var cwdStatus: CwdStatus = .unknown
    @State private var errorText: String?
    @State private var validationTask: Task<Void, Never>?
    @State private var creation: ConversationCreation?
    @State private var effortLevels: [String: [String]] = [:]
    @State private var effort: String?
    @State private var images: [ImagePayload] = []
    @State private var pickerItems: [PhotosPickerItem] = []
    @State private var imageProblem: String?
    @State private var isLoadingImages = false
    /// The old attempt's text while it is in the form as it was.
    @State private var oldText: String?
    /// The draft's model, chosen once the server's models are loaded.
    @State private var draftModel: String?
    /// Whether what is typed is kept: once the form has been filled from what was
    /// stored, and not after the chat is published.
    @State private var keepsDraft = false
    @State private var draftSave: Task<Void, Never>?

    /// An attempt an earlier version saved, for an endpoint this one does not use.
    private static let oldAttemptStoreName = "pending-conversation-creation"

    private struct OldAttempt: Decodable {
        let cwd: String
        let text: String
    }

    enum CwdStatus: Equatable {
        case unknown
        case checking
        case valid(isGit: Bool)
        case invalid(String)

        /// What the server will do with a chat there. A forecast: it decides when it
        /// creates the chat.
        var forecast: String? {
            switch self {
            case .valid(isGit: true):
                "Plan first, own worktree. Starts from the default branch on origin (or local main), without changes that are not pushed there."
            case .valid(isGit: false):
                "Direct in this folder. The agent can change files here at once."
            case .unknown, .checking, .invalid:
                nil
            }
        }
    }

    /// The directories to offer, in the server's order: each once, without blanks or the
    /// one in the field, up to `limit`.
    static func recentDirectories(_ directories: [String], excluding current: String, limit: Int = 5) -> [String] {
        var seen: Set<String> = [current.trimmingCharacters(in: .whitespaces)]
        return directories
            .map { $0.trimmingCharacters(in: .whitespaces) }
            .filter { !$0.isEmpty && seen.insert($0).inserted }
            .prefix(limit)
            .map { $0 }
    }

    private var isWaiting: Bool { creation?.state.isWaiting ?? false }
    private var isSending: Bool { creation?.isSending ?? false }
    private var isPending: Bool { creation?.record != nil }

    var body: some View {
        NavigationStack {
            Form {
                if let creation {
                    CreationSection(creation: creation, api: model.api, onEdit: edit, onDiscarded: discarded)
                }
                Section("Working directory") {
                    HStack(spacing: 6) {
                        cwdIndicator
                        TextField("/path/on/server", text: $cwd)
                            .textInputAutocapitalization(.never)
                            .autocorrectionDisabled()
                            .font(.body.monospaced())
                            .disabled(isPending)
                            .accessibilityIdentifier("newConversation.cwd")
                    }
                    if let forecast = cwdStatus.forecast {
                        Text(forecast)
                            .font(.caption)
                            .foregroundStyle(.secondary)
                            .accessibilityIdentifier("newConversation.forecast")
                    }
                    if case .invalid(let reason) = cwdStatus {
                        Text(reason)
                            .font(.caption)
                            .foregroundStyle(.red)
                    }
                    if !isPending {
                        ForEach(Self.recentDirectories(serverDirectories, excluding: cwd), id: \.self) { directory in
                            Button { cwd = directory } label: {
                                Label(directory, systemImage: "clock.arrow.circlepath")
                                    .font(.callout.monospaced())
                                    .lineLimit(1)
                                    .truncationMode(.head)
                            }
                            .accessibilityHint("Uses this working directory")
                            .accessibilityIdentifier("newConversation.recentDirectory")
                        }
                    }
                }

                if !modelIDs.isEmpty {
                    Section("Model") {
                        Picker("Model", selection: $selectedModel) {
                            if let serverDefaultModel {
                                Text("Server default (\(serverDefaultModel))")
                                    .tag(String?.some(serverDefaultModel))
                            }
                            ForEach(modelIDs, id: \.self) { id in
                                if id != serverDefaultModel {
                                    Text(id).tag(String?.some(id))
                                }
                            }
                        }
                        .disabled(isPending)
                        .accessibilityIdentifier("newConversation.model")
                    }
                }
                if !modelsAvailable {
                    Section {
                        Label("No model is configured on this server.", systemImage: "xmark.circle.fill")
                            .foregroundStyle(.red)
                            .font(.callout)
                    }
                }
                if let modelsError {
                    Section {
                        Label(modelsError, systemImage: "xmark.circle.fill")
                            .foregroundStyle(.red)
                            .font(.callout)
                        Button("Retry loading models") {
                            Task { await loadModels() }
                        }
                        .disabled(loadingModels)
                    }
                }

                if let selectedModel, let levels = effortLevels[selectedModel], !levels.isEmpty {
                    Section("Effort") {
                        Picker("Effort", selection: $effort) {
                            Text("Default").tag(String?.none)
                            ForEach(levels, id: \.self) { level in
                                Text(level == "none" ? "No reasoning" : level.capitalized)
                                    .tag(String?.some(level))
                            }
                        }
                        .disabled(isPending)
                        .accessibilityIdentifier("newConversation.effort")
                    }
                }

                Section("First message") {
                    TextField("What should the agent do?", text: $firstMessage, axis: .vertical)
                        .lineLimit(3...10)
                        .disabled(isPending)
                        .accessibilityIdentifier("newConversation.message")
                    if !images.isEmpty {
                        ScrollView(.horizontal, showsIndicators: false) {
                            HStack(spacing: 6) {
                                ForEach(Array(images.enumerated()), id: \.offset) { index, image in
                                    Base64ImageView(base64: image.data)
                                        .accessibilityLabel("Image \(index + 1)")
                                        .frame(height: 56)
                                        .clipShape(RoundedRectangle(cornerRadius: 8))
                                        .overlay(alignment: .topTrailing) {
                                            if !isPending {
                                                Button { images.remove(at: index) } label: {
                                                    Image(systemName: "xmark.circle.fill")
                                                        .foregroundStyle(.white, .black.opacity(0.6))
                                                }
                                                .accessibilityLabel("Remove image \(index + 1)")
                                            }
                                        }
                                }
                            }
                        }
                    }
                    PhotosPicker(
                        selection: $pickerItems,
                        maxSelectionCount: max(1, ImageProcessing.maxAttachments - images.count),
                        matching: .images
                    ) {
                        Label(isLoadingImages ? "Adding images…" : "Add images", systemImage: "photo.badge.plus")
                    }
                    .disabled(isPending || isLoadingImages || images.count >= ImageProcessing.maxAttachments)
                    .accessibilityIdentifier("newConversation.images")
                    if let imageProblem {
                        Text(imageProblem).font(.caption).foregroundStyle(.red)
                    }
                }

                if let errorText {
                    Section {
                        Label(errorText, systemImage: "xmark.circle.fill")
                            .foregroundStyle(.red)
                            .font(.callout)
                    }
                }
            }
            .navigationTitle("New Conversation")
            .navigationBarTitleDisplayMode(.inline)
            // Closing now would cancel the request. It ends by itself, at its timeout.
            .interactiveDismissDisabled(isSending)
            .toolbar {
                ToolbarItem(placement: .cancellationAction) {
                    Button("Cancel") { dismiss() }
                        .disabled(isSending)
                }
                ToolbarItem(placement: .confirmationAction) {
                    Button(isWaiting ? "Creating…" : "Create") { create() }
                    .disabled(!canCreate)
                    .accessibilityIdentifier("newConversation.create")
                }
            }
            .onChange(of: firstMessage) { _, text in
                if let oldText, text != oldText { forgetOldAttempt() }
            }
            .onChange(of: selectedModel) { _, id in
                effort = Self.keptEffort(effort, levels: id.flatMap { effortLevels[$0] } ?? [])
            }
            .onChange(of: pickerItems) { _, items in
                guard !items.isEmpty else { return }
                isLoadingImages = true
                Task {
                    let (loaded, problem) = await ImageProcessing.load(items, after: images)
                    images += loaded
                    imageProblem = problem
                    pickerItems = []
                    isLoadingImages = false
                }
            }
            .onChange(of: cwd) { _, newValue in
                scheduleValidation(newValue)
            }
            .onChange(of: draft) { scheduleDraftSave() }
            .onAppear { creation?.formIsClosed = false }
            .onDisappear {
                creation?.formIsClosed = true
                saveDraft()
            }
            .task {
                restore()
                if !cwd.isEmpty { scheduleValidation(cwd) }
                async let directories: Void = loadRecentDirectories()
                await loadModels()
                await directories
            }
            .task(id: isWaiting ? creation?.record?.request.request_id : nil) { await follow() }
        }
    }

    private var canCreate: Bool {
        if isPending { return false }
        if !model.connectivity.isOnline { return false }
        if isLoadingImages { return false }
        if firstMessage.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty, images.isEmpty { return false }
        guard !loadingModels, modelsError == nil,
              modelsAvailable, let selectedModel, modelIDs.contains(selectedModel) else {
            return false
        }
        if case .valid = cwdStatus { return true }
        return false
    }

    @ViewBuilder
    private var cwdIndicator: some View {
        switch cwdStatus {
        case .unknown:
            Image(systemName: "questionmark.circle").foregroundStyle(.secondary)
        case .checking:
            ProgressView().controlSize(.small)
        case .valid(let isGit):
            Image(systemName: isGit ? "checkmark.seal.fill" : "checkmark.circle.fill")
                .foregroundStyle(.green)
        case .invalid:
            Image(systemName: "xmark.circle.fill").foregroundStyle(.red)
        }
    }

    private func scheduleValidation(_ path: String) {
        validationTask?.cancel()
        let trimmed = path.trimmingCharacters(in: .whitespaces)
        guard !trimmed.isEmpty else {
            cwdStatus = .unknown
            return
        }
        cwdStatus = .checking
        validationTask = Task {
            // Debounce keystrokes.
            try? await Task.sleep(for: .milliseconds(400))
            guard !Task.isCancelled, let api = model.api else { return }
            do {
                let result = try await api.validateCwd(path: trimmed)
                guard !Task.isCancelled else { return }
                cwdStatus = result.valid
                    ? .valid(isGit: result.is_git ?? false)
                    : .invalid(result.error ?? "Not a usable directory")
            } catch {
                guard !Task.isCancelled else { return }
                cwdStatus = .invalid(
                    (error as? APIError)?.errorDescription ?? error.localizedDescription)
            }
        }
    }

    private var draft: NewChatDraft {
        Self.draft(cwd: cwd, text: firstMessage, selectedModel: selectedModel, restoredModel: draftModel, effort: effort)
    }

    /// The restored model stands until the server's models are loaded and one is chosen:
    /// closing the form before then, or after they could not be loaded, keeps it.
    static func draft(
        cwd: String, text: String, selectedModel: String?, restoredModel: String?, effort: String?
    ) -> NewChatDraft {
        NewChatDraft(cwd: cwd, text: text, model: selectedModel ?? restoredModel, effort: effort)
    }

    /// Kept a moment after the last change, and when the form closes. While a request
    /// is saved, the request holds it instead.
    private func scheduleDraftSave() {
        guard keepsDraft, !isPending else { return }
        draftSave?.cancel()
        draftSave = Task {
            try? await Task.sleep(for: .milliseconds(500))
            guard !Task.isCancelled else { return }
            saveDraft()
        }
    }

    private func saveDraft() {
        guard keepsDraft, !isPending else { return }
        draftSave?.cancel()
        NewChatDraft.save(draft, server: model.serverURLString)
    }

    /// The user discarded the chat, and the creation its draft: the form empties too.
    private func discarded() {
        draftSave?.cancel()
        firstMessage = ""
        images = []
    }

    private func create() {
        guard let creation, let selectedModel else { return }
        let request = Self.request(
            cwd: cwd, message: firstMessage, model: selectedModel, effort: effort, images: images)
        guard creation.start(request) else {
            errorText = "This chat could not be saved on this device. Free storage and try again."
            return
        }
        errorText = nil
        forgetOldAttempt()
    }

    /// Once the text is sent or changed it is not to come back; until then it is not to be lost.
    private func forgetOldAttempt() {
        oldText = nil
        DiskStore.remove(name: Self.oldAttemptStoreName)
    }

    /// Runs while this sheet is open. What is not finished goes on when it is opened
    /// again: the server, or the saved record, has it.
    private func follow() async {
        guard let creation, creation.record != nil else { return }
        while !Task.isCancelled, creation.state.isWaiting {
            if let api = model.api, model.connectivity.isOnline { await creation.step(api) }
            // Not the task's cancellation: publishing clears what the task is keyed on, and
            // so cancels it.
            if creation.formIsClosed { return }
            if case .published(let row) = creation.state {
                keepsDraft = false
                draftSave?.cancel()
                NewChatDraft.clear(server: model.serverURLString)
                model.pendingOpenConversationId = row
                dismiss()
                return
            }
            guard creation.state.isWaiting else { return }
            try? await Task.sleep(for: .seconds(creation.pause))
        }
    }

    private func edit(_ request: CreationRequest) {
        cwd = request.cwd
        firstMessage = request.objective
        if modelIDs.contains(request.model) { selectedModel = request.model }
        effort = Self.keptEffort(request.effort, levels: effortLevels[request.model] ?? [])
        images = request.images ?? []
    }

    static func request(
        cwd: String, message: String, model: String, effort: String?, images: [ImagePayload]
    ) -> CreationRequest {
        CreationRequest(
            request_id: UUID().uuidString.lowercased(),
            cwd: cwd.trimmingCharacters(in: .whitespaces),
            objective: message.trimmingCharacters(in: .whitespacesAndNewlines),
            model: model,
            effort: effort,
            images: images.isEmpty ? nil : images)
    }

    /// A level the model does not take is not kept: the server would refuse it.
    static func keptEffort(_ effort: String?, levels: [String]) -> String? {
        effort.flatMap { levels.contains($0) ? $0 : nil }
    }

    private func restore() {
        guard creation == nil else { return }
        let restored = ConversationCreation(server: model.serverURLString)
        creation = restored
        if let request = restored.record?.request {
            cwd = request.cwd
            firstMessage = request.objective
            effort = request.effort
            images = request.images ?? []
        } else if let old = DiskStore.load(OldAttempt.self, name: Self.oldAttemptStoreName) {
            // It may have arrived, so sending it again is for the user to decide.
            oldText = old.text
            cwd = old.cwd
            firstMessage = old.text
            errorText = "An earlier chat may have been created. Check the list before you send this again."
        } else if let saved = NewChatDraft.load(server: model.serverURLString) {
            // Every field as it was kept, an empty one too: the last directory used is
            // that of any server.
            cwd = saved.cwd
            firstMessage = saved.text
            effort = saved.effort
            draftModel = saved.model
        }
        keepsDraft = true
    }

    /// Offered only when the server answers; New works without them.
    private func loadRecentDirectories() async {
        guard let api = model.api else { return }
        do {
            serverDirectories = try await api.recentDirectories()
        } catch {
            serverDirectories = []
        }
    }

    private func loadModels() async {
        guard let api = model.api else { return }
        loadingModels = true
        modelsError = nil
        defer { loadingModels = false }
        do {
            let models = try await api.models()
            modelIDs = models.modelIDs
            effortLevels = Dictionary(uniqueKeysWithValues: models.modelIDs.map { ($0, models.effortLevels(of: $0)) })
            modelsAvailable = models.llm_configured ?? !models.modelIDs.isEmpty
            serverDefaultModel = models.default.flatMap {
                models.modelIDs.contains($0) ? $0 : nil
            }
            let wanted = creation?.record?.request.model ?? draftModel
            selectedModel = wanted.flatMap { models.modelIDs.contains($0) ? $0 : nil }
                ?? serverDefaultModel ?? models.modelIDs.first
        } catch {
            modelIDs = []
            selectedModel = nil
            modelsError = (error as? APIError)?.errorDescription ?? error.localizedDescription
        }
    }
}

/// A chat that is being created, or could not be.
private struct CreationSection: View {
    let creation: ConversationCreation
    let api: PhoenixAPI?
    let onEdit: (CreationRequest) -> Void
    let onDiscarded: () -> Void

    var body: some View {
        switch creation.state {
        case .none, .published:
            EmptyView()
        case .waiting(let note):
            Section {
                HStack(spacing: 8) {
                    ProgressView().controlSize(.small)
                    Text("Still being created. Checking.")
                }
                .accessibilityElement(children: .combine)
                .accessibilityIdentifier("newConversation.waiting")
                if let note { Text(note).font(.caption).foregroundStyle(.secondary) }
                discard
                if creation.canStopShowing {
                    Button("Stop showing") { creation.stopShowing() }
                }
            }
        case .failed(let reason):
            Section {
                Label { Text(reason) } icon: { Image(systemName: "xmark.circle.fill").accessibilityHidden(true) }
                    .foregroundStyle(.red)
                    .font(.callout)
                    .accessibilityIdentifier("newConversation.failed")
                if creation.canRetryDelivery, let api {
                    // The chat exists: another request would make a second one.
                    Button("Retry") { Task { await creation.retryDelivery(api) } }
                        .accessibilityIdentifier("newConversation.retryDelivery")
                    if creation.canStopShowing {
                        Button("Stop showing") { creation.stopShowing() }
                    }
                } else if creation.record != nil {
                    if creation.canEditAgain {
                        Button("Edit and try again") { creation.editAgain().map(onEdit) }
                    }
                    discard
                    if !creation.canEditAgain, creation.canStopShowing {
                        Button("Stop showing") { creation.stopShowing() }
                    }
                }
            }
        }
    }

    @ViewBuilder private var discard: some View {
        if creation.canDiscard, let api {
            Button(creation.isDiscarding ? "Discarding…" : "Discard", role: .destructive) {
                Task {
                    await creation.discard(api)
                    if creation.record == nil { onDiscarded() }
                }
            }
            .disabled(creation.isDiscarding)
        }
    }
}
