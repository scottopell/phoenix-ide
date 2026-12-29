import AVFoundation
import SwiftUI

@MainActor @Observable
final class ComposerDictation {
    struct Attempt {
        let model: DictationModel
        let target: DictationTarget
    }
    enum Phase {
        case idle, choose, requesting
        case recording(DictationCapture, Attempt)
        case processing
        case retained(Data, Attempt, interrupted: Bool)
        case conflict(String)
        case error(String)
        case undo(DictationTarget, UUID)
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
    var ready: Bool { !choices.isEmpty || previous != nil }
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
    var valid: Bool {
        guard let host, let model, let draft, let session else { return false }
        return host.row == draft.rowId && host.generation == model.apiGeneration && host.editable
            && session.draft === draft && session.acceptsChatMessage && draft.submission == nil
    }

    func connect(_ host: Host, model: AppModel, session: ConversationSession, draft: ComposerDraft) async {
        guard !Task.isCancelled else { return }
        disconnect()
        guard host.editable, let api = model.api else { return }
        self.host = host
        self.draft = draft
        self.model = model
        self.session = session
        self.api = api
        let available = await api.dictationModels()
        guard !Task.isCancelled, self.host == host, valid else { return }
        choices = available
        if let saved = UserDefaults.standard.dictionary(forKey: Self.preferenceKey) as? [String: String],
           saved["host"] == preferenceHost, let name = saved["model"] {
            previous = DictationModel(rawValue: name)
        }
    }

    func disconnect() {
        cancel()
        choices = []
        previous = nil
        selected = nil
        host = nil
        session = nil
        selection = nil
        placement = nil
        api = nil
    }

    func cancel() {
        operation?.cancel()
        operation = nil
        if case let .recording(capture, _) = phase { capture.stop() }
        phase = .idle
    }

    func choose() {
        guard ready, valid, !active, !hasMarkedText else { return }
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
        let original = Attempt(model: selected, target: target(draft))
        previous = selected
        UserDefaults.standard.set(["host": preferenceHost, "model": selected.rawValue], forKey: Self.preferenceKey)
        phase = .requesting
        operation = Task { [weak self] in
            let allowed = await AVAudioApplication.requestRecordPermission()
            guard !Task.isCancelled, let self, self.valid else { return }
            guard allowed else { self.phase = .error("Allow microphone access in Settings → Phoenix."); return }
            guard UIApplication.shared.applicationState == .active else { self.cancel(); return }
            let capture = DictationCapture()
            do { try capture.start() } catch {
                capture.stop()
                self.phase = .error("Microphone unavailable. Check the input device.")
                return
            }
            self.seconds = 0
            self.levels = Array(repeating: 0, count: 28)
            self.phase = .recording(capture, original)
            let start = ContinuousClock.now
            while !Task.isCancelled {
                do { try await Task.sleep(for: .milliseconds(80)) } catch { return }
                guard self.valid else { self.cancel(); return }
                self.seconds = Int(start.duration(to: .now).components.seconds)
                if !capture.running || self.seconds >= 60 { self.interrupt(); return }
                self.levels.removeFirst()
                self.levels.append(capture.level.squareRoot())
            }
        }
    }

    func interrupt() {
        if case .requesting = phase { cancel() } else { stop(interrupted: true) }
    }

    func stop(interrupted: Bool = false) {
        guard case let .recording(capture, original) = phase else { return }
        operation?.cancel()
        let pcm = capture.stop()
        guard !pcm.isEmpty else { phase = .error("No audio captured."); return }
        if interrupted { retain(pcm, original, interrupted: true) }
        else { submit(pcm, original) }
    }

    private func retain(_ pcm: Data, _ original: Attempt, interrupted: Bool) {
        phase = .retained(pcm, original, interrupted: interrupted)
        operation = Task { [weak self] in
            do { try await Task.sleep(for: .seconds(120)) } catch { return }
            self?.phase = .error("Recording expired. Record again.")
        }
    }

    func retry() {
        guard case let .retained(pcm, original, _) = phase else { return }
        operation?.cancel()
        submit(pcm, original)
    }

    private func submit(_ pcm: Data, _ original: Attempt) {
        guard valid, let api else { cancel(); return }
        phase = .processing
        operation = Task { [weak self] in
            do {
                let text = try await api.transcribe(pcm, model: original.model) {
                    guard let self, self.valid, case .processing = self.phase else { return false }
                    return true
                }
                guard !Task.isCancelled, let self, self.valid else { return }
                if !self.choices.contains(original.model) { self.choices.append(original.model) }
                self.apply(text, at: original.target)
            } catch {
                guard !Task.isCancelled, let self, self.valid else { return }
                if case APIError.http(status: 422, body: _) = error {
                    self.phase = .error("No speech detected. Record again.")
                } else {
                    if case let APIError.http(status, _) = error, [401, 403, 404, 503].contains(status) {
                        self.choices.removeAll { $0 == original.model }
                    }
                    self.retain(pcm, original, interrupted: false)
                }
            }
        }
    }

    func insertHere() {
        guard !hasMarkedText, case let .conflict(text) = phase, let draft else { return }
        apply(text, at: target(draft))
    }

    private func apply(_ text: String, at original: DictationTarget) {
        guard valid, let draft, draft.submission == nil else { cancel(); return }
        guard let edit = original.applying(text, to: draft.textRevision, hasMarkedText: hasMarkedText) else {
            phase = .conflict(text)
            return
        }
        draft.text = edit.text
        placement = Caret(range: edit.caret, revision: draft.textRevision)
        selection = placement
        phase = .undo(original, draft.textRevision)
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
    let voice: ComposerDictation
    let draft: ComposerDraft
    var body: some View {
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
                    .disabled(voice.selected == nil || voice.hasMarkedText)
            case .requesting: Text("Waiting for microphone…")
            case .recording:
                Text(String(format: "%d:%02d", voice.seconds / 60, voice.seconds % 60)).monospacedDigit()
                    .accessibilityLabel("Recording, \(voice.seconds) seconds")
                HStack(spacing: 1) {
                    ForEach(voice.levels.indices, id: \.self) { i in
                        Capsule().fill(.tint).frame(height: 2 + 24 * CGFloat(voice.levels[i]))
                    }
                }.frame(height: 28).accessibilityHidden(true)
                Button("Stop", systemImage: "stop.fill") { voice.stop() }
                    .accessibilityLabel("Stop recording").buttonStyle(.borderedProminent)
            case .processing: ProgressView("Transcribing on \(voice.destination)…")
            case let .retained(_, _, interrupted):
                Text(interrupted ? "Recording interrupted. Kept for 2 min." : "Transcription failed. Kept for 2 min.")
                Button(interrupted ? "Transcribe" : "Retry", action: voice.retry)
            case let .conflict(text):
                Text("Draft changed: \(text)").lineLimit(3)
                Button("Insert here", action: voice.insertHere).disabled(voice.hasMarkedText)
            case let .error(message): Text(message)
            case let .undo(_, revision):
                if draft.textRevision == revision { Button("Undo dictation", action: voice.undo).disabled(voice.hasMarkedText).frame(minHeight: 44) }
            }
        }
        .font(.callout)
        .padding(.horizontal, 10)
        .onReceive(NotificationCenter.default.publisher(for: AVAudioSession.interruptionNotification)) { _ in voice.interrupt() }
    }
}
