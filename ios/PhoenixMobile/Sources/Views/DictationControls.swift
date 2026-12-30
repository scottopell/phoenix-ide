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

@MainActor @Observable
final class ComposerDictation {
    struct Attempt {
        let journal: DictationJournal
        let target: DictationTarget?
        var model: DictationModel { journal.info.model }
    }
    enum Phase {
        case idle, choose, requesting(Attempt)
        case recording(DictationCapture, Attempt)
        case draining(Attempt)
        case processing(Attempt)
        case retained(Attempt, reason: String, resume: Bool, gap: Bool)
        case conflict(String, Attempt)
        case error(String)
        case undo(DictationTarget, UUID)

        var attempt: Attempt? {
            switch self {
            case let .recording(_, value), let .requesting(value), let .draining(value), let .processing(value),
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
    var selected: DictationModel?
    var exporting = false
    var exportDocument: DictationExport?
    var exportTitle = "Recording"
    var ready: Bool { !choices.isEmpty || previous != nil || !saved.isEmpty }
    private var preferenceHost: String? {
        guard let base = api?.baseURL, let name = base.host else { return nil }
        return "\(name.lowercased()):\(base.port ?? 443)\(base.path)"
    }
    private(set) var levels = Array(repeating: Float(0), count: 28)
    private(set) var seconds = 0
    var selection: Caret?
    var composing = false
    @ObservationIgnored weak var editingView: UITextView?
    var hasMarkedText: Bool { composing || editingView?.markedTextRange != nil }
    private(set) var placement: Caret?
    @ObservationIgnored private var operation: Task<Void, Never>?
    @ObservationIgnored private var host: Host?
    @ObservationIgnored private weak var model: AppModel?
    @ObservationIgnored private weak var session: ConversationSession?
    @ObservationIgnored private weak var draft: ComposerDraft?
    @ObservationIgnored private var api: PhoenixAPI?

    var active: Bool {
        switch phase { case .idle, .undo: false; default: true }
    }
    var destination: String {
        guard let base = api?.baseURL, let name = base.host else { return "Phoenix" }
        return name + (base.port.map { ":\($0)" } ?? "")
    }
    var currentOwner: Bool {
        guard let host, let model, let draft, let session else { return false }
        return host.row == draft.rowId && host.generation == model.apiGeneration && session.draft === draft
    }
    var valid: Bool {
        currentOwner && host?.editable == true && session?.acceptsChatMessage == true && draft?.submission == nil
    }

    func connect(_ host: Host, model: AppModel, session: ConversationSession, draft: ComposerDraft) async {
        guard !Task.isCancelled else { return }
        disconnect()
        guard let api = model.api else { return }
        self.host = host
        self.draft = draft
        self.model = model
        self.session = session
        self.api = api
        refreshSaved()
        guard host.editable else { return }
        let available = await api.dictationModels()
        guard !Task.isCancelled, self.host == host, valid else { return }
        choices = available
        if let saved = UserDefaults.standard.dictionary(forKey: Self.preferenceKey) as? [String: String],
           saved["host"] == preferenceHost, let name = saved["model"] {
            previous = DictationModel(rawValue: name)
        }
    }

    func disconnect() {
        keep()
        saved = []
        exporting = false
        exportDocument = nil
        choices = []
        previous = nil
        selected = nil
        host = nil
        session = nil
        selection = nil
        placement = nil
        api = nil
    }

    func keep() {
        operation?.cancel()
        operation = nil
        if case let .recording(capture, _) = phase { capture.stop() }
        phase = .idle
        preview = ""
        refreshSaved()
    }

    func cancel() {
        let journal = phase.attempt?.journal
        keep()
        do { try journal?.discard() } catch { phase = .error("Could not delete the recording. Retry from saved recordings.") }
        refreshSaved()
    }

    func exportCount(_ info: DictationJournal.Info) -> Int {
        guard case .choose = phase, info.owner == owner,
              let journal = try? DictationJournal(recover: info, at: directory) else { return 0 }
        return (journal.bytes + DictationJournal.exportBytes - 1) / DictationJournal.exportBytes
    }

    func export(_ info: DictationJournal.Info, part: Int) {
        guard case .choose = phase, currentOwner, info.owner == owner else { return }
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

    func recover(_ info: DictationJournal.Info, discard: Bool) {
        guard case .choose = phase, currentOwner, info.owner == owner else { return }
        do {
            let journal = try DictationJournal(recover: info, at: directory)
            if discard { try journal.discard(); refreshSaved(); return }
            guard valid, choices.contains(info.model) else { return }
            submit(Attempt(journal: journal, target: nil))
        } catch { phase = .error("Recording unavailable or in use. Try again.") }
    }

    func checkModels() {
        guard case .choose = phase, valid, let api else { return }
        operation?.cancel()
        operation = Task { [weak self] in
            let refreshed = await api.dictationModels()
            guard !Task.isCancelled, let self, self.valid, case .choose = self.phase else { return }
            self.choices = refreshed
            self.selected = DictationModel.initial(refreshed, previous: self.previous)
        }
    }

    func choose() {
        guard ready, currentOwner, !active, !hasMarkedText else { return }
        refreshSaved()
        selected = DictationModel.initial(choices, previous: previous)
        phase = .choose
    }

    private func target(_ draft: ComposerDraft) -> DictationTarget {
        DictationTarget(text: draft.text, revision: draft.textRevision,
                        selection: selection?.revision == draft.textRevision ? selection?.range : nil)
    }

    func record() {
        guard case .choose = phase, valid, !hasMarkedText, let draft, let selected,
              choices.contains(selected), let preferenceHost else { return }
        guard let owner else { return }
        do {
            let journal = try DictationJournal(createAt: directory, owner: owner, model: selected)
            previous = selected
            UserDefaults.standard.set(["host": preferenceHost, "model": selected.rawValue], forKey: Self.preferenceKey)
            listen(Attempt(journal: journal, target: target(draft)), resuming: false)
        } catch { phase = .error("Cannot save audio on this device. Check available storage.") }
    }

    func resume() {
        guard valid, case let .retained(attempt, _, true, _) = phase else { return }
        listen(attempt, resuming: true)
    }

    private func listen(_ original: Attempt, resuming: Bool) {
        phase = .requesting(original)
        operation = Task { [weak self] in
            let allowed = await AVAudioApplication.requestRecordPermission()
            guard !Task.isCancelled, let self, self.valid else { return }
            await original.journal.drained()
            guard !Task.isCancelled, self.valid else { return }
            guard allowed, UIApplication.shared.applicationState == .active, !original.journal.failed else {
                self.inputFailed(original, resuming: resuming)
                return
            }
            let capture = DictationCapture(journal: original.journal)
            do { try capture.start() } catch {
                capture.stop()
                self.inputFailed(original, resuming: resuming)
                return
            }
            self.seconds = original.journal.bytes / DictationJournal.bytesPerSecond
            self.levels = Array(repeating: 0, count: 28)
            self.phase = .recording(capture, original)
            let start = ContinuousClock.now
            let previous = self.seconds
            while !Task.isCancelled {
                do { try await Task.sleep(for: .milliseconds(80)) } catch { return }
                guard self.valid else { self.keep(); return }
                self.seconds = previous + Int(start.duration(to: .now).components.seconds)
                if !capture.running || original.journal.failed { self.interrupt(); return }
                self.levels.removeFirst()
                self.levels.append(capture.level.squareRoot())
            }
        }
    }

    private func inputFailed(_ attempt: Attempt, resuming: Bool) {
        if resuming {
            phase = .retained(attempt, reason: "Input unavailable. Earlier audio kept.", resume: !attempt.journal.failed, gap: false)
        } else {
            cancel()
            phase = .error("Microphone unavailable. Check Settings → Phoenix and your input device.")
        }
    }

    func interrupt() {
        switch phase {
        case .requesting: keep()
        case let .processing(attempt):
            operation?.cancel()
            phase = .retained(attempt, reason: "Transcription paused.", resume: false, gap: false)
        case .recording: stop(interrupted: true)
        default: break
        }
    }

    func stop(interrupted: Bool = false) {
        guard case let .recording(capture, original) = phase else { return }
        operation?.cancel()
        capture.stop()
        if interrupted {
            phase = .draining(original)
            operation = Task { [weak self] in
                await original.journal.drained()
                guard !Task.isCancelled, let self, self.currentOwner else { return }
                let failed = original.journal.failed
                self.phase = .retained(original, reason: failed ? "Storage interrupted. Only the saved portion is available." : "Recording paused.",
                                       resume: !failed, gap: false)
            }
        } else { submit(original) }
    }

    func retry(markGap: Bool = false) {
        guard case let .retained(original, _, _, gap) = phase, !markGap || gap else { return }
        if !choices.contains(original.model) {
            guard valid, let api else { return }
            phase = .draining(original)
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
        phase = .processing(original)
        processedSeconds = 0
        preview = ""
        operation = Task { [weak self] in
            let journal = original.journal
            await journal.drained()
            guard !Task.isCancelled, let self, self.valid else { return }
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
                                guard self.valid, case let .processing(active) = self.phase else { return false }
                                return active.journal === journal && UIApplication.shared.applicationState == .active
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
                    self.selected = nil
                    self.phase = .retained(original, reason: "Model unavailable. Audio kept.", resume: false, gap: false)
                } else {
                    self.phase = .retained(original, reason: "Could not finish. Saved on this device.", resume: false, gap: false)
                }
            }
        }
    }

    func insertHere() {
        guard !hasMarkedText, case let .conflict(text, attempt) = phase, let draft else { return }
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
    var body: some View {
        VStack(alignment: .leading, spacing: 4) {
            if let attempt = voice.phase.attempt {
                if attempt.journal.failed { Text("Incomplete recording. Only the saved portion is available.").foregroundStyle(.orange) }
                Text("Connected host (\(voice.destination)) · \(attempt.model.name)")
                    .font(.caption).foregroundStyle(.secondary).lineLimit(2)
            }
            if case .choose = voice.phase, !voice.saved.isEmpty {
                Menu("Saved recordings (\(voice.saved.count))") {
                    ForEach(voice.saved) { item in
                        Menu("\(item.created.formatted()) · \(item.model.name)") {
                            Button("Transcribe") { voice.recover(item, discard: false) }
                                .disabled(!voice.choices.contains(item.model))
                            let count = voice.exportCount(item)
                            ForEach(0..<count, id: \.self) { part in
                                Button(count == 1 ? "Export WAV" : "Export WAV · part \(part + 1)") { voice.export(item, part: part) }
                            }
                            Button("Discard", role: .destructive) { voice.recover(item, discard: true) }
                        }
                    }
                }
            }
            HStack(spacing: 8) {
                if voice.active {
                    Button("Cancel", action: voice.cancel).keyboardShortcut(.cancelAction).frame(minHeight: 44)
                }
                switch voice.phase {
                case .idle: EmptyView()
                case .choose:
                    VStack(alignment: .leading) {
                        if let old = voice.previous, !voice.choices.contains(old) {
                            Text("Unavailable: \(old.name) · \(voice.destination)").font(.caption)
                        }
                        if voice.choices.isEmpty && voice.valid {
                            Button("Check models", action: voice.checkModels)
                        }
                        if !voice.choices.isEmpty {
                            Picker("Dictation model and location", selection: Binding(
                                get: { voice.selected }, set: { voice.selected = $0 })) {
                                if voice.selected == nil { Text("Choose a model").tag(nil as DictationModel?) }
                                ForEach(voice.choices, id: \.self) { model in
                                    Text("\(model.name) · \(voice.destination)").tag(Optional(model))
                                }
                            }.pickerStyle(.menu)
                        }
                    }
                    Spacer(minLength: 0)
                    Button("Record", action: voice.record).buttonStyle(.borderedProminent)
                        .disabled(!voice.valid || voice.selected == nil || voice.hasMarkedText)
                case .requesting: Text("Waiting for microphone…")
                case .recording:
                    Text(String(format: "%d:%02d", voice.seconds / 60, voice.seconds % 60)).monospacedDigit()
                        .accessibilityLabel("Recording, \(voice.seconds) seconds")
                    HStack(spacing: 1) {
                        ForEach(voice.levels.indices, id: \.self) { i in
                            Capsule().fill(.tint).frame(height: 2 + 24 * CGFloat(voice.levels[i]))
                        }
                    }.frame(height: 28).accessibilityHidden(true)
                    Button("Pause") { voice.stop(interrupted: true) }
                    Button("Stop", systemImage: "stop.fill") { voice.stop() }
                        .accessibilityLabel("Stop recording").buttonStyle(.borderedProminent)
                case .draining: ProgressView("Checking…")
                case .processing:
                    ProgressView("\(voice.processedSeconds) / \(voice.seconds)s")
                    Button("Pause", action: voice.interrupt)
                case let .retained(attempt, reason, resume, gap):
                    VStack(alignment: .leading) {
                        Text(reason)
                        HStack {
                            if resume { Button("Resume", action: voice.resume) }
                            Button("Keep", action: voice.keep)
                            Button(voice.choices.contains(attempt.model) ? (resume ? "Transcribe" : "Retry") : "Check model") { voice.retry() }
                        }
                        if gap { Button("Mark gap and continue") { voice.retry(markGap: true) } }
                    }
                case let .conflict(text, _):
                    Text("Review: \(text)").lineLimit(3)
                    Button("Keep", action: voice.keep)
                    Button("Insert here", action: voice.insertHere).disabled(voice.hasMarkedText)
                case let .error(message): Text(message)
                case let .undo(_, revision):
                    if draft.textRevision == revision { Button("Undo dictation", action: voice.undo).disabled(voice.hasMarkedText).frame(minHeight: 44) }
                }
            }
            if case .processing = voice.phase, !voice.preview.isEmpty { Text(voice.preview).lineLimit(3) }
        }
        .font(.callout)
        .padding(.horizontal, 10)
        .fileExporter(isPresented: $voice.exporting, document: voice.exportDocument, contentType: .wav,
                      defaultFilename: voice.exportTitle) { _ in voice.exportDocument = nil }
        .onReceive(NotificationCenter.default.publisher(for: AVAudioSession.interruptionNotification)) { _ in voice.interrupt() }
    }
}
