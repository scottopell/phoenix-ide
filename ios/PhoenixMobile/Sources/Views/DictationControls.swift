import AVFoundation
import SwiftUI
import UniformTypeIdentifiers

struct DictationExport: FileDocument {
    static let readableContentTypes = [UTType.wav]
    let bytes: Data
    init(bytes: Data) { self.bytes = bytes }
    init(configuration: ReadConfiguration) throws { throw CocoaError(.featureUnsupported) }
    func fileWrapper(configuration: WriteConfiguration) throws -> FileWrapper {
        FileWrapper(regularFileWithContents: bytes)
    }
}

protocol DictationService: Sendable {
    var baseURL: URL { get }
    func dictationModels() async -> [DictationModel]
    @MainActor func transcribe(_ pcm: Data, model: DictationModel, whileCurrent: () -> Bool) async throws -> String
}

extension PhoenixAPI: DictationService {}

@MainActor @Observable
final class ComposerDictation {
    struct Attempt {
        let journal: DictationJournal
        let target: DictationTarget?
        var model: DictationModel { journal.info.model }
    }
    enum Phase {
        case idle, choose, requesting(Attempt)
        case recording(any DictationInput, Attempt)
        case checking(Attempt)
        case processing(Attempt)
        case retained(Attempt, reason: String, resume: Bool, gap: Bool)
        case conflict(String, Attempt)
        case error(String)
        case undo(DictationTarget, UUID)

        var attempt: Attempt? {
            switch self {
            case let .recording(_, value), let .requesting(value), let .checking(value), let .processing(value),
                 let .retained(value, _, _, _), let .conflict(_, value): value
            case .idle, .choose, .error, .undo: nil
            }
        }
    }
    private var directory: URL { DiskStore.baseDirectory.appendingPathComponent("PhoenixMobile/Dictation", isDirectory: true) }
    private(set) var saved: [DictationJournal.Info] = []
    private(set) var processedSeconds = 0
    private(set) var preview = ""
    private var owner: DictationJournal.Owner? {
        guard let api, let host else { return nil }
        return .init(server: api.baseURL, row: host.row)
    }
    private func refreshSaved() {
        saved = owner.map { DictationJournal.discover(at: directory, owner: $0) } ?? []
    }
    struct Host: Equatable {
        let row: String
        let generation: Int
        let editable: Bool
    }
    struct Caret: Equatable { let range: NSRange; let revision: UUID }
    private(set) var phase = Phase.idle
    static let preferenceKey = "phoenix.dictation.choice.v1"
    private(set) var choices: [DictationModel] = []
    private(set) var previous: DictationModel?
    var selected: DictationModel? { DictationModel.initial(choices, previous: previous) }
    var replacesEditor: Bool { phase.attempt != nil && draft?.text.isEmpty == true && !hasMarkedText }
    var exporting = false
    var exportDocument: DictationExport?
    var exportTitle = "Recording"
    var ready: Bool { !choices.isEmpty || previous != nil || !saved.isEmpty }
    private var preferenceHost: String? {
        guard let base = api?.baseURL, let name = base.host else { return nil }
        return "\(name.lowercased()):\(base.port ?? 443)\(base.path)"
    }
    private static let barCount = 48
    private(set) var levels = Array(repeating: Float(0), count: ComposerDictation.barCount)
    private(set) var seconds = 0
    var selection: Caret?
    var composing = false
    @ObservationIgnored weak var editingView: UITextView?
    var hasMarkedText: Bool { composing || editingView?.markedTextRange != nil }
    private(set) var placement: Caret?
    @ObservationIgnored private(set) var operation: Task<Void, Never>?
    @ObservationIgnored private var host: Host?
    @ObservationIgnored private var currentGeneration: (() -> Int?)?
    @ObservationIgnored private weak var session: ConversationSession?
    @ObservationIgnored private weak var draft: ComposerDraft?
    @ObservationIgnored private var api: (any DictationService)?
    private let foreground: @MainActor () -> Bool
    private let preferences: UserDefaults
    private let requestInput: @MainActor (DictationJournal) async -> (any DictationInput)?

    init(preferences: UserDefaults = .standard,
         foreground: @escaping @MainActor () -> Bool = { UIApplication.shared.applicationState == .active },
         requestInput: @escaping @MainActor (DictationJournal) async -> (any DictationInput)? = { journal in
             guard await AVAudioApplication.requestRecordPermission(), !Task.isCancelled else { return nil }
             return DictationCapture(journal: journal)
         }) {
        self.foreground = foreground
        self.preferences = preferences
        self.requestInput = requestInput
    }

    var active: Bool {
        switch phase { case .idle, .undo: false; default: true }
    }
    var destination: String {
        guard let base = api?.baseURL, let name = base.host else { return "Phoenix" }
        return name + (base.port.map { ":\($0)" } ?? "")
    }
    var currentOwner: Bool {
        guard let host, let draft, let session else { return false }
        return host.row == draft.rowId && host.generation == currentGeneration?() && session.draft === draft
    }
    private var editableOwner: Bool {
        currentOwner && host?.editable == true && session?.acceptsChatMessage == true && draft?.submission == nil
    }
    var valid: Bool { discardRequest == nil && editableOwner }

    func connect(_ host: Host, api: (any DictationService)?, currentGeneration: @escaping () -> Int?,
                 session: ConversationSession, draft: ComposerDraft) async {
        guard !Task.isCancelled else { return }
        disconnect()
        guard let api else { return }
        self.host = host
        self.draft = draft
        self.currentGeneration = currentGeneration
        self.session = session
        self.api = api
        if host.editable, let saved = preferences.dictionary(forKey: Self.preferenceKey) as? [String: String],
           saved["host"] == preferenceHost, let name = saved["model"] {
            previous = DictationModel(rawValue: name)
        }
        refreshSaved()
        guard host.editable else { return }
        let available = await api.dictationModels()
        guard !Task.isCancelled, self.host == host, self.session === session, editableOwner else { return }
        choices = available
    }

    func disconnect() {
        dismissDiscard()
        keep()
        operation?.cancel()
        operation = nil
        phase = .idle
        saved = []
        exporting = false
        exportDocument = nil
        choices = []
        previous = nil
        host = nil
        currentGeneration = nil
        session = nil
        selection = nil
        placement = nil
        api = nil
    }

    private func halt() {
        operation?.cancel()
        operation = nil
        if case let .recording(capture, _) = phase { capture.stop() }
    }

    func escape() {
        if discardRequest != nil { dismissDiscard() }
        else if active { keep() }
    }

    private func keep() {
        guard discardRequest == nil else { return }
        halt()
        let journal = phase.attempt?.journal
        phase = .idle
        preview = ""
        guard let journal, journal.bytes == 0 else { refreshSaved(); return }
        if finishIfEmpty(journal) { return }
        operation = Task { [weak self] in
            await journal.drained()
            // A new recording can cancel the UI update, not the old file's cleanup.
            let empty = journal.bytes == 0
            if empty { try? journal.discard() }
            guard !Task.isCancelled, let self, self.currentOwner, self.owner == journal.info.owner else { return }
            self.refreshSaved()
            if empty, journal.failed, case .idle = self.phase { self.phase = .error(Self.noAudioSaved) }
        }
    }

    struct DiscardRequest: Identifiable {
        let id = UUID()
        let journal: DictationJournal
    }
    private(set) var discardRequest: DiscardRequest?

    func requestDiscard(saved info: DictationJournal.Info? = nil) {
        guard currentOwner, discardRequest == nil else { return }
        let journal: DictationJournal
        if let info {
            guard case .choose = phase, info.owner == owner, saved.contains(info) else { return }
            halt()
            do { journal = try DictationJournal(recover: info, at: directory) }
            catch { phase = .error("Recording unavailable or in use. Try again."); return }
        } else {
            switch phase {
            case .recording, .processing: interrupt()
            case let .requesting(attempt):
                halt()
                phase = .retained(attempt, reason: "Recording paused", resume: !attempt.journal.failed, gap: false)
            case let .checking(attempt):
                halt()
                phase = .retained(attempt, reason: "Transcription paused", resume: false, gap: false)
            default: break
            }
            guard let attempt = phase.attempt else { return }
            journal = attempt.journal
        }
        if journal.hasAudio { discardRequest = DiscardRequest(journal: journal) }
        else { remove(journal) }
    }

    func dismissDiscard() { discardRequest = nil }

    func confirmDiscard(_ request: DiscardRequest) {
        guard discardRequest?.id == request.id, currentOwner, owner == request.journal.info.owner else { return }
        dismissDiscard()
        remove(request.journal)
    }

    private func remove(_ journal: DictationJournal) {
        if phase.attempt?.journal === journal {
            operation?.cancel()
            operation = nil
            phase = .idle
            preview = ""
        }
        do { try journal.discard() }
        catch { phase = .error("Could not delete the recording. Retry from saved recordings.") }
        refreshSaved()
    }

    func exportCount(_ info: DictationJournal.Info) -> Int {
        guard case .choose = phase, info.owner == owner,
              let journal = try? DictationJournal(recover: info, at: directory) else { return 0 }
        return (journal.bytes + DictationJournal.exportBytes - 1) / DictationJournal.exportBytes
    }

    func export(_ info: DictationJournal.Info, part: Int) {
        guard case .choose = phase, currentOwner, discardRequest == nil, info.owner == owner else { return }
        operation?.cancel()
        operation = Task { [weak self] in
            guard let self, !Task.isCancelled else { return }
            do {
                let journal = try DictationJournal(recover: info, at: self.directory)
                let data = try await journal.wave(part: part)
                guard case .choose = self.phase, !Task.isCancelled, self.currentOwner, self.owner == info.owner else { return }
                self.exportDocument = DictationExport(bytes: data)
                self.exportTitle = "Recording-part-\(part + 1)"
                self.exporting = true
            } catch {
                if case .choose = self.phase, !Task.isCancelled { self.phase = .error("Export unavailable. Audio kept.") }
            }
        }
    }

    func recover(_ info: DictationJournal.Info) {
        guard case .choose = phase, currentOwner, discardRequest == nil, info.owner == owner else { return }
        do {
            let journal = try DictationJournal(recover: info, at: directory)
            guard valid, choices.contains(info.model) else { return }
            submit(Attempt(journal: journal, target: nil))
        } catch { phase = .error("Recording unavailable or in use. Try again.") }
    }

    func checkModels() {
        guard case .choose = phase, valid, let api else { return }
        operation?.cancel()
        operation = Task { [weak self] in
            let refreshed = await api.dictationModels()
            guard !Task.isCancelled, let self, self.editableOwner, case .choose = self.phase else { return }
            self.choices = refreshed
        }
    }

    func choose() {
        guard ready, currentOwner, !active, !hasMarkedText else { return }
        refreshSaved()
        phase = .choose
    }

    private func target(_ draft: ComposerDraft) -> DictationTarget {
        DictationTarget(text: draft.text, revision: draft.textRevision,
                        selection: selection?.revision == draft.textRevision ? selection?.range : nil)
    }

    func select(_ choice: DictationModel?) {
        guard case .choose = phase, valid, let choice, choices.contains(choice) else { return }
        remember(choice)
    }

    private func remember(_ choice: DictationModel) {
        guard let preferenceHost else { return }
        previous = choice
        preferences.set(["host": preferenceHost, "model": choice.rawValue], forKey: Self.preferenceKey)
    }

    func record() {
        switch phase {
        case .idle, .undo, .choose: break
        default: return
        }
        guard valid, !hasMarkedText, let draft, let owner, preferenceHost != nil else { return }
        guard let selected else { choose(); return }
        do {
            let journal = try DictationJournal(createAt: directory, owner: owner, model: selected)
            remember(selected)
            listen(Attempt(journal: journal, target: target(draft)), resuming: false)
        } catch { phase = .error("Cannot save audio on this device. Check available storage.") }
    }

    func resume() {
        guard valid, case let .retained(attempt, _, true, _) = phase else { return }
        listen(attempt, resuming: true)
    }

    private func listen(_ original: Attempt, resuming: Bool) {
        halt()
        phase = .requesting(original)
        let requestInput = self.requestInput
        operation = Task { [weak self] in
            let input = await requestInput(original.journal)
            guard !Task.isCancelled, let self, self.valid else { return }
            await original.journal.drained()
            guard !Task.isCancelled, self.valid else { return }
            if resuming, self.finishIfEmpty(original.journal) { return }
            guard let capture = input, self.foreground(), !original.journal.failed else {
                self.inputFailed(original, resuming: resuming)
                return
            }
            do { try capture.start() } catch {
                capture.stop()
                self.inputFailed(original, resuming: resuming)
                return
            }
            let prefix = original.journal.bytes
            self.seconds = prefix / DictationJournal.bytesPerSecond
            if !resuming { self.levels = Array(repeating: 0, count: Self.barCount) }
            self.phase = .recording(capture, original)
            self.operation = Task { [weak self] in
                while !Task.isCancelled {
                    do { try await Task.sleep(for: .milliseconds(80)) } catch { return }
                    guard !Task.isCancelled, let self else { return }
                    guard self.valid else { self.keep(); return }
                    if !capture.running || original.journal.failed { self.interrupt(); return }
                    let reading = capture.readMeter()
                    let seconds = (prefix + reading.bytes) / DictationJournal.bytesPerSecond
                    if self.seconds != seconds { self.seconds = seconds }
                    self.levels = Array(self.levels.dropFirst()) + [reading.level]
                }
            }
        }
    }

    private func inputFailed(_ attempt: Attempt, resuming: Bool) {
        if resuming || attempt.journal.hasAudio {
            phase = .retained(attempt, reason: "Input unavailable. Earlier audio kept.", resume: !attempt.journal.failed, gap: false)
        } else {
            keep()
            phase = .error("Microphone unavailable. Check Settings → Phoenix and your input device.")
        }
    }

    func interrupt() {
        switch phase {
        case .requesting: keep()
        case let .processing(attempt):
            halt()
            phase = .retained(attempt, reason: "Transcription paused", resume: false, gap: false)
        case .recording: pause()
        default: break
        }
    }

    private static let noAudioSaved = "No audio was saved. Check device storage before recording again."

    private func finishIfEmpty(_ journal: DictationJournal) -> Bool {
        guard !journal.hasAudio else { return false }
        if discardRequest?.journal === journal { dismissDiscard() }
        remove(journal)
        if journal.failed { phase = .error(Self.noAudioSaved) }
        return true
    }

    func pause() {
        guard case let .recording(_, original) = phase else { return }
        halt()
        let journal = original.journal
        if finishIfEmpty(journal) { return }
        phase = .retained(original, reason: "Recording paused", resume: !journal.failed, gap: false)
        operation = Task { [weak self] in
            await journal.drained()
            guard !Task.isCancelled, let self, self.currentOwner else { return }
            if self.finishIfEmpty(journal) { return }
            self.seconds = journal.bytes / DictationJournal.bytesPerSecond
            if journal.failed {
                self.phase = .retained(original, reason: "Recording interrupted", resume: false, gap: false)
            }
        }
    }

    func stop() {
        guard case let .recording(_, original) = phase else { return }
        guard valid else { keep(); return }
        halt()
        if finishIfEmpty(original.journal) { return }
        submit(original)
    }

    func retry(markGap: Bool = false) {
        guard valid, case let .retained(original, _, _, gap) = phase, !markGap || gap else { return }
        if !choices.contains(original.model) {
            guard let api else { return }
            operation?.cancel()
            phase = .checking(original)
            operation = Task { [weak self] in
                let models = await api.dictationModels()
                guard !Task.isCancelled, let self, self.valid else { return }
                self.choices = models
                self.phase = .retained(original, reason: models.contains(original.model)
                    ? "Model available. Retry to continue." : "Model unavailable. Audio kept.", resume: false, gap: gap)
            }
            return
        }
        submit(original, markGap: markGap)
    }

    private func submit(_ original: Attempt, markGap: Bool = false) {
        guard valid, let api, owner == original.journal.info.owner else { keep(); return }
        operation?.cancel()
        if original.target == nil { seconds = original.journal.bytes / DictationJournal.bytesPerSecond }
        phase = .processing(original)
        processedSeconds = 0
        preview = ""
        operation = Task { [weak self] in
            let journal = original.journal
            await journal.drained()
            guard !Task.isCancelled, let self, self.valid else { return }
            if original.target != nil, self.finishIfEmpty(journal) { return }
            self.seconds = journal.bytes / DictationJournal.bytesPerSecond
            var offset = 0
            var parts = [String]()
            var requiresReview = journal.failed || original.target == nil
            var skip = markGap
            do {
                while offset < journal.bytes {
                    try Task.checkCancellation()
                    let result: DictationJournal.Result
                    if let previous = try journal.result(at: offset) { result = previous }
                    else {
                        let part = try await journal.part(at: offset)
                        guard !Task.isCancelled, self.valid, self.owner == journal.info.owner else { return }
                        let text: String
                        if skip {
                            text = "[Review audio \(part.start / DictationJournal.bytesPerSecond)–\(part.end / DictationJournal.bytesPerSecond)s]"
                        } else {
                            text = try await api.transcribe(part.pcm, model: original.model) {
                                guard !Task.isCancelled, self.valid, case let .processing(active) = self.phase else { return false }
                                return active.journal === journal && self.foreground()
                            }
                        }
                        guard !Task.isCancelled, self.valid else { return }
                        result = .init(start: offset, end: part.end, text: text, review: part.forced || skip)
                        try journal.save(result)
                        skip = false
                    }
                    requiresReview = requiresReview || result.review
                    parts.append(result.text)
                    offset = result.end
                    self.processedSeconds = offset / DictationJournal.bytesPerSecond
                    self.preview = String(result.text.suffix(140))
                }
                let text = parts.joined(separator: " ")
                guard !text.isEmpty else { self.phase = .retained(original, reason: "No saved speech.", resume: false, gap: false); return }
                if let target = original.target, !requiresReview { self.apply(text, at: target, attempt: original) }
                else { self.phase = .conflict(text, original) }
            } catch {
                guard !Task.isCancelled, self.valid else { return }
                if case APIError.http(status: 422, body: _) = error {
                    self.phase = .retained(original, reason: "No speech recognized in this part.", resume: false, gap: true)
                } else if case let APIError.http(status, _) = error, [401, 403, 404, 503].contains(status) {
                    self.choices = DictationModel.remaining(self.choices, rejected: original.model, status: status)
                    self.phase = .retained(original, reason: "Model unavailable. Audio kept.", resume: false, gap: false)
                } else {
                    self.phase = .retained(original, reason: "Could not finish. Saved on this device.", resume: false, gap: false)
                }
            }
        }
    }

    func insertHere() {
        guard valid, !hasMarkedText, case let .conflict(text, attempt) = phase, let draft else { return }
        apply(text, at: target(draft), attempt: attempt)
    }

    private func apply(_ text: String, at original: DictationTarget, attempt: Attempt) {
        guard valid, let draft, draft.submission == nil else { keep(); return }
        guard let edit = original.applying(text, to: draft.textRevision, hasMarkedText: hasMarkedText) else {
            phase = .conflict(text, attempt)
            return
        }
        draft.text = edit.text
        placement = Caret(range: edit.caret, revision: draft.textRevision)
        selection = placement
        phase = .undo(original, draft.textRevision)
        Task { [weak self] in
            await draft.saveNow()
            if draft.durability == .saved { try? attempt.journal.discard() }
            self?.refreshSaved()
        }
    }

    func undo() {
        guard valid, !hasMarkedText, let draft, case let .undo(original, revision) = phase,
              draft.textRevision == revision else { return }
        draft.text = original.text
        placement = Caret(range: original.range, revision: draft.textRevision)
        selection = placement
        phase = .idle
    }
}

struct DictationControls: View {
    @Bindable var voice: ComposerDictation
    let draft: ComposerDraft
    let availableHeight: CGFloat
    @Environment(\.horizontalSizeClass) private var widthClass
    @Environment(\.accessibilityReduceMotion) private var reduceMotion

    var body: some View {
        Group {
            if voice.active {
                let limit = max(112, availableHeight * 0.56)
                let takeHeight: CGFloat = widthClass == .regular ? 112 : 160
                ScrollView {
                    VStack(alignment: .leading, spacing: 6) {
                        panel
                    }
                    .frame(maxWidth: .infinity, alignment: .leading)
                    .padding(.horizontal, 12)
                    .padding(.vertical, 8)
                }
                .scrollBounceBehavior(.basedOnSize)
                .frame(maxWidth: 720, minHeight: voice.phase.attempt == nil ? nil : min(limit, takeHeight),
                       maxHeight: limit, alignment: .top)
                .fixedSize(horizontal: false, vertical: true)
                .background(Color(.secondarySystemGroupedBackground), in: RoundedRectangle(cornerRadius: 18))
                .overlay(RoundedRectangle(cornerRadius: 18).strokeBorder(.quaternary))
                .padding(.horizontal, 10)
                .padding(.top, 8)
                .padding(.bottom, voice.replacesEditor ? 8 : 0)
                .accessibilityElement(children: .contain)
                .accessibilityAction(.escape, voice.escape)
            } else if case let .undo(_, revision) = voice.phase, draft.textRevision == revision {
                Button("Undo dictation", systemImage: "arrow.uturn.backward", action: voice.undo)
                    .disabled(voice.hasMarkedText).frame(minHeight: 44)
            }
        }
        .font(.callout)
        .onChange(of: announcement) { _, message in
            if let message, voice.discardRequest == nil { AccessibilityNotification.Announcement(message).post() }
        }
        .alert("Discard recording?", isPresented: Binding(
            get: { voice.discardRequest != nil }, set: { if !$0 { voice.dismissDiscard() } }),
            presenting: voice.discardRequest) { request in
                Button("Keep audio", role: .cancel, action: voice.dismissDiscard).keyboardShortcut(.defaultAction)
                Button("Discard", role: .destructive) { voice.confirmDiscard(request) }
            } message: { request in
                Text("This deletes the \(request.journal.info.model.name) recording from \(request.journal.info.created.formatted(date: .abbreviated, time: .standard)) and any transcript on this device. Your draft won’t change.")
            }
        .fileExporter(isPresented: $voice.exporting, document: voice.exportDocument, contentType: .wav,
                      defaultFilename: voice.exportTitle) { _ in voice.exportDocument = nil }
        .onReceive(NotificationCenter.default.publisher(for: AVAudioSession.interruptionNotification)) { _ in voice.interrupt() }
    }

    private var announcement: String? {
        switch voice.phase {
        case .recording: "Recording. Stop and transcribe adds editable text without sending."
        case .processing: "Transcribing"
        case let .retained(_, reason, _, _): reason
        case .conflict: "Review transcript before inserting"
        case let .error(message): message
        case .undo: "Dictation added to draft"
        default: nil
        }
    }

    @ViewBuilder private var panel: some View {
        switch voice.phase {
        case .idle, .undo: EmptyView()
        case .choose:
            destination
            if let old = voice.previous, !voice.choices.contains(old) {
                Text("Unavailable: \(old.name)").font(.footnote)
            }
            if !voice.choices.isEmpty {
                adaptiveRow {
                    Picker("Dictation model", selection: Binding(get: { voice.selected }, set: voice.select)) {
                        if voice.selected == nil { Text("Choose a model").tag(nil as DictationModel?) }
                        ForEach(voice.choices, id: \.self) { model in
                            Text(model.name).tag(Optional(model))
                        }
                    }
                    .pickerStyle(.menu).frame(minHeight: 44)
                    .accessibilityHint("Audio is transcribed on \(voice.destination)")
                    primary("Record", icon: "mic.fill", action: voice.record)
                        .disabled(!voice.valid || voice.selected == nil || voice.hasMarkedText)
                }
            }
            adaptiveRow {
                if voice.choices.isEmpty && voice.valid { secondary("Check models", action: voice.checkModels) }
                if !voice.saved.isEmpty { savedMenu }
                close
            }
        case .requesting:
            busy("Waiting for microphone…")
            close
        case .recording:
            ViewThatFits(in: .horizontal) {
                HStack(spacing: 20) {
                    recordingHeader.frame(minWidth: 270)
                    recordingActions.fixedSize(horizontal: true, vertical: false)
                }
                VStack(spacing: 6) {
                    recordingHeader
                    adaptiveRow { recordingActions }
                }
            }
        case .checking:
            busy("Checking model…")
        case .processing:
            adaptiveRow {
                busy("Transcribing…")
                secondary("Pause", action: voice.interrupt)
            }
            if voice.processedSeconds > 0 {
                ProgressView(value: Double(voice.processedSeconds), total: Double(voice.seconds)) {
                    Text("\(time(voice.processedSeconds)) of \(time(voice.seconds)) transcribed")
                        .monospacedDigit().font(.footnote).foregroundStyle(.secondary)
                }
            } else {
                Text("Recording length: \(time(voice.seconds))").font(.footnote.monospacedDigit()).foregroundStyle(.secondary)
            }
        case let .retained(attempt, reason, resume, gap):
            adaptiveRow {
                Text(reason).font(.headline)
                timer
            }
            adaptiveRow {
                if voice.choices.contains(attempt.model) {
                    primary(resume ? "Transcribe" : "Retry", icon: "text.badge.checkmark") { voice.retry() }
                } else {
                    primary("Check model", icon: "arrow.clockwise") { voice.retry() }
                }
                if resume { secondary("Resume", action: voice.resume) }
                if gap { secondary("Mark gap and continue") { voice.retry(markGap: true) } }
            }
        case let .conflict(_, attempt):
            if let target = attempt.target, target.revision != draft.textRevision {
                Text("Draft changed. Select where to insert the transcript.").font(.footnote)
            }
            adaptiveRow {
                Text("Review transcript").font(.headline)
                primary("Insert here", icon: "text.insert", action: voice.insertHere)
                    .disabled(!voice.valid || voice.hasMarkedText)
                    .accessibilityHint("Inserts at the current cursor or replaces the selected text.")
            }
        case let .error(message):
            Text(message)
            close
        }
        if let attempt = voice.phase.attempt {
            if attempt.journal.failed {
                Text("Incomplete recording. Only the saved portion is available.").font(.footnote).foregroundStyle(.orange)
            }
            if case .requesting = voice.phase {
                destination
            } else {
                ViewThatFits(in: .horizontal) {
                    HStack(spacing: 16) {
                        destination
                        Spacer(minLength: 0)
                        retentionActions
                    }
                    VStack(alignment: .leading, spacing: 0) {
                        destination
                        retentionActions
                    }
                }
            }
            if case let .conflict(text, _) = voice.phase {
                Text(text).font(.body).textSelection(.enabled)
            } else if !voice.preview.isEmpty {
                Text("Latest: \(voice.preview)").lineLimit(3).foregroundStyle(.secondary)
            }
        }
    }

    private var retentionActions: some View {
        adaptiveRow {
            Text("Won’t send").font(.footnote).foregroundStyle(.secondary)
            adaptiveRow {
                secondary("Keep audio", action: voice.escape)
                    .keyboardShortcut(.cancelAction)
                    .accessibilityHint("Closes dictation and saves this recording on this device.")
                Button(role: .destructive) { voice.requestDiscard() } label: {
                    Text("Discard").frame(minWidth: 44, minHeight: 44)
                }
                .accessibilityHint("Asks before deleting this recording.")
            }
        }
    }

    private var destination: some View {
        ViewThatFits(in: .horizontal) {
            HStack(alignment: .firstTextBaseline, spacing: 6) {
                host
                if let attempt = voice.phase.attempt {
                    Text("·").accessibilityHidden(true)
                    Text(attempt.model.name)
                }
            }
            VStack(alignment: .leading, spacing: 2) {
                host
                if let attempt = voice.phase.attempt { Text(attempt.model.name) }
            }
        }
        .font(.footnote).foregroundStyle(.secondary)
        .accessibilityElement(children: .combine)
        .accessibilityHint("Transcription runs on the connected host.")
    }

    private var host: some View {
        Label(voice.destination, systemImage: "desktopcomputer").lineLimit(1).truncationMode(.middle)
    }

    private var savedMenu: some View {
        Menu {
            ForEach(voice.saved) { item in
                Menu("\(item.created.formatted(date: .abbreviated, time: .standard)) · \(item.model.name)") {
                    Button("Transcribe") { voice.recover(item) }
                        .disabled(!voice.valid || !voice.choices.contains(item.model))
                    let count = voice.exportCount(item)
                    ForEach(0..<count, id: \.self) { part in
                        Button(count == 1 ? "Export WAV" : "Export WAV · part \(part + 1)") { voice.export(item, part: part) }
                    }
                    Button("Discard…", role: .destructive) { voice.requestDiscard(saved: item) }
                }
            }
        } label: {
            Label("Saved recordings (\(voice.saved.count))", systemImage: "waveform")
                .frame(minHeight: 44)
        }
    }

    @ViewBuilder private var recordingActions: some View {
        primary("Stop & transcribe", icon: "stop.fill", action: voice.stop)
            .accessibilityHint("Stops the microphone and adds editable text. Does not send a message.")
            .accessibilityIdentifier("dictation.stop")
        secondary("Pause", action: voice.pause)
    }

    private var recordingHeader: some View {
        HStack(spacing: 10) {
            Circle().fill(.red).frame(width: 9, height: 9).accessibilityHidden(true)
            ViewThatFits(in: .horizontal) {
                Text("Recording").font(.headline)
                Image(systemName: "mic.fill").accessibilityLabel("Recording")
            }
            DictationWaveform(voice: voice).frame(minWidth: 36)
            timer
        }
    }

    private var timer: some View {
        Text(time(voice.seconds)).font(.headline.monospacedDigit()).fixedSize()
            .accessibilityLabel("\(voice.seconds) seconds recorded")
            .accessibilityAddTraits(.updatesFrequently)
    }

    private func time(_ seconds: Int) -> String {
        String(format: "%02d:%02d", seconds / 60, seconds % 60)
    }

    private func busy(_ status: String) -> some View {
        HStack {
            if !reduceMotion { ProgressView().controlSize(.small).accessibilityHidden(true) }
            Text(status).font(.headline)
        }
    }

    private var close: some View {
        secondary("Close", action: voice.escape).keyboardShortcut(.cancelAction)
    }

    private func primary(_ title: String, icon: String, action: @escaping () -> Void) -> some View {
        Button(action: action) {
            Label(title, systemImage: icon).fontWeight(.semibold).frame(maxWidth: .infinity, minHeight: 30)
        }
        .buttonStyle(.borderedProminent).controlSize(.large)
    }

    private func secondary(_ title: String, action: @escaping () -> Void) -> some View {
        Button(action: action) { Text(title).frame(minWidth: 44, minHeight: 44) }
    }

    private func adaptiveRow<Content: View>(@ViewBuilder content: () -> Content) -> some View {
        ViewThatFits(in: .horizontal) {
            HStack(spacing: 14, content: content)
            VStack(alignment: .leading, spacing: 2, content: content)
        }
    }
}

private struct DictationWaveform: View {
    let voice: ComposerDictation
    @Environment(\.accessibilityReduceMotion) private var reduceMotion

    var body: some View {
        let levels = voice.levels
        GeometryReader { proxy in
            if reduceMotion {
                ProgressView(value: levels.last ?? 0).frame(maxHeight: .infinity)
                    .transaction { $0.animation = nil }
            } else {
                let count = min(levels.count, max(1, Int(proxy.size.width / 4)))
                HStack(spacing: 2) {
                    ForEach(0..<count, id: \.self) { index in
                        let level = levels[levels.count - count + index]
                        Capsule().fill(.tint).opacity(0.4 + 0.6 * Double(level))
                            .frame(height: 2 + 26 * CGFloat(level))
                    }
                }
                .frame(maxHeight: .infinity)
                .animation(.linear(duration: 0.08), value: levels)
            }
        }
        .frame(height: 28).accessibilityHidden(true)
    }
}
