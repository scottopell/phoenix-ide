import Foundation
import SwiftUI

/// WebKit supplies model IDs and PCM, not file paths.
@MainActor
final class MacDictation {
    enum Model: String, CaseIterable, Codable, Sendable {
        case turbo = "whisper-large-v3-turbo"
        case large = "whisper-large-v3"
        case cohere = "cohere-transcribe-03-2026"
        case ggufTurbo = "whisper-large-v3-turbo-gguf"

        var label: String {
            switch self {
            case .turbo: "Whisper large-v3 Turbo"
            case .large: "Whisper large-v3"
            case .cohere: "Cohere Transcribe · English"
            case .ggufTurbo: "Whisper Turbo · GGUF"
            }
        }

        var setting: String? {
            switch self {
            case .turbo: "PHOENIX_MAC_DICTATION_MLX_TURBO_DIR"
            case .large: "PHOENIX_MAC_DICTATION_MLX_LARGE_V3_DIR"
            case .cohere, .ggufTurbo: nil
            }
        }
        var weights: String { self == .turbo ? "weights.safetensors" : "weights.npz" }
    }

    struct Runtime {
        let python: URL
        let models: [Model: URL]
        let script: URL?
        var binary = Bundle.main.bundleURL.appendingPathComponent("Contents/Helpers/phoenix_ide")

        func bundled(_ id: Model) -> Bool { id == .ggufTurbo || id == .cohere }

        func command(for id: Model) -> (URL, [String])? {
            guard let path = models[id], !bundled(id) else { return nil }
            guard let script else { return nil }
            return (python, ["-IB", script.path, path.path, id.rawValue])
        }

        static func installed() -> Self? {
            Preferences.read().runtime()
        }

        func present(_ id: Model) -> Bool {
            guard let model = models[id] else { return false }
            let files = FileManager.default
            if bundled(id) {
                return files.isExecutableFile(atPath: binary.path) && files.isReadableFile(atPath: model.path)
            }
            guard let script else { return false }
            return files.isExecutableFile(atPath: python.path) && files.isReadableFile(atPath: script.path)
                && ["config.json", id.weights].allSatisfy { files.isReadableFile(atPath: model.appendingPathComponent($0).path) }
        }
    }

    struct Preferences: Codable, Equatable {
        private static let key = "dictation.local.v1"
        var interpreter: URL
        var folders: [Model: URL]
        var enabled: Set<Model>

        static func layout(at root: URL) -> Self {
            Self(interpreter: root.appendingPathComponent("runtime/bin/python3.13"),
                 folders: [.turbo: root.appendingPathComponent("turbo"), .large: root.appendingPathComponent("large-v3")],
                 enabled: [])
        }

        static func read(defaults: UserDefaults = .standard,
                         home: URL = FileManager.default.homeDirectoryForCurrentUser,
                         environment: [String: String] = ProcessInfo.processInfo.environment) -> Self {
            var result = layout(at: home.appendingPathComponent(".local/share/phoenix-dictation"))
            if defaults.object(forKey: key) != nil {
                guard let bytes = defaults.data(forKey: key),
                      let saved = try? PropertyListDecoder().decode(Self.self, from: bytes) else { return result }
                return saved
            }
            guard let python = environment["PHOENIX_MAC_DICTATION_MLX_PYTHON"], python.hasPrefix("/") else { return result }
            result.interpreter = URL(fileURLWithPath: python)
            for id in Model.allCases {
                if let key = id.setting, let path = environment[key], path.hasPrefix("/") {
                    result.folders[id] = URL(fileURLWithPath: path)
                    result.enabled.insert(id)
                }
            }
            return result
        }

        func save(defaults: UserDefaults = .standard) throws {
            defaults.set(try PropertyListEncoder().encode(self), forKey: Self.key)
        }

        func runtime(script: URL? = Bundle.main.url(forResource: "mlx", withExtension: "py")) -> Runtime? {
            #if arch(arm64)
            if enabled.contains(where: { $0 == .turbo || $0 == .large }), script == nil || !interpreter.isFileURL { return nil }
            let models = folders.filter { enabled.contains($0.key) && $0.value.isFileURL && $0.value.path.hasPrefix("/") }
            guard !models.isEmpty, models.count == enabled.count else { return nil }
            return Runtime(python: interpreter, models: models, script: script)
            #else
            return nil
            #endif
        }
    }

    enum Failure: Error { case unavailable, invalid, busy }
    let runtime: Runtime
    let configurationID = UUID().uuidString
    private var active: (id: UUID, process: Process)?
    private var worker: DictationWorker?
    private var idle: Task<Void, Never>?
    var loadedProcess: Int32? { worker?.process.processIdentifier }
    var reusable: [String] { checked.filter(runtime.bundled).map(\.rawValue) }
    private var checked: Set<Model> = []
    private var discovery: Task<[String], Never>?

    init(runtime: Runtime) { self.runtime = runtime }

    func cancel(_ id: UUID? = nil) {
        if id == nil {
            discovery?.cancel()
            discovery = nil
            idle?.cancel()
            worker = nil
        }
        guard let job = active, id == nil || id == job.id else { return }
        active = nil
        if job.process === worker?.process { worker = nil; idle?.cancel() }
        if job.process.isRunning { job.process.terminate() }
    }

    func available() async -> [String] {
        if let discovery { return await discovery.value }
        let task = Task { @MainActor in
            defer { if !Task.isCancelled { discovery = nil } }
            return await probe()
        }
        discovery = task
        return await task.value
    }

    private func probe() async -> [String] {
        for model in Model.allCases {
            guard !Task.isCancelled else { return [] }
            guard runtime.present(model) else { checked.remove(model); continue }
            guard !checked.contains(model), active == nil, worker == nil else { continue }
            do {
                let response = try await run(id: UUID(), model: model, pcm: Data())
                guard response == "loaded:\(model.rawValue)\n" else { continue }
                checked.insert(model)
            } catch { continue }
        }
        return Model.allCases.filter(checked.contains).map(\.rawValue)
    }

    func end(take: UUID) {
        guard worker?.take == take else { return }
        if let job = active, worker?.process === job.process { cancel(job.id) }
        idle?.cancel()
        worker = nil
    }

    func prepare(id: UUID, take: UUID, model: Model) async throws {
        guard runtime.bundled(model), checked.contains(model), runtime.present(model) else { throw Failure.unavailable }
        _ = try await run(id: id, model: model, pcm: Data(), take: take)
    }

    func transcribe(id: UUID, model: Model, payload: String, take: UUID? = nil) async throws -> String {
        guard checked.contains(model), runtime.present(model) else { throw Failure.unavailable }
        guard payload.utf8.count <= 2_560_000, let pcm = Data(base64Encoded: payload),
              !pcm.isEmpty, pcm.count <= (model == .cohere || model == .ggufTurbo ? 800_000 : 1_920_000), pcm.count.isMultiple(of: 2) else { throw Failure.invalid }
        return try await run(id: id, model: model, pcm: pcm, take: take)
    }

    private func run(id: UUID, model: Model, pcm: Data, take: UUID? = nil) async throws -> String {
        guard active == nil else { throw Failure.busy }
        if runtime.bundled(model) {
            guard let weights = runtime.models[model] else { throw Failure.unavailable }
            idle?.cancel()
            if worker?.take != take || worker?.model != model || worker?.process.isRunning != true {
                worker = nil
                worker = try DictationWorker(binary: runtime.binary, weights: weights, model: model, take: take ?? UUID())
            }
            guard let running = worker else { throw Failure.unavailable }
            active = (id, running.process)
            let timeout = Task { [weak self] in
                do { try await Task.sleep(for: .seconds(45)) } catch { return }
                self?.cancel(id)
            }
            defer {
                timeout.cancel()
                if active?.process === running.process { active = nil }
            }
            do {
                let text = try await running.exchange(pcm)
                guard worker === running, active?.id == id else { throw Failure.unavailable }
                if let take {
                    idle = Task { [weak self] in
                        do { try await Task.sleep(for: .seconds(90)) } catch { return }
                        self?.end(take: take)
                    }
                } else { worker = nil }
                return text
            } catch {
                if worker === running { worker = nil }
                throw error
            }
        }
        worker = nil
        guard let (executable, arguments) = runtime.command(for: model) else { throw Failure.unavailable }
        let home = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        try FileManager.default.createDirectory(at: home, withIntermediateDirectories: false,
                                                attributes: [.posixPermissions: 0o700])
        defer { try? FileManager.default.removeItem(at: home) }
        let process = Process()
        let input = Pipe(), output = Pipe()
        process.executableURL = executable
        process.arguments = arguments
        process.environment = ["PATH": "/usr/bin:/bin", "HOME": home.path, "TMPDIR": home.path,
                               "NUMBA_CACHE_DIR": home.path, "HF_HUB_OFFLINE": "1",
                               "HF_HUB_DISABLE_TELEMETRY": "1", "HF_HUB_DISABLE_IMPLICIT_TOKEN": "1"]
        process.currentDirectoryURL = home
        process.standardInput = input
        process.standardOutput = output
        process.standardError = FileHandle.nullDevice
        guard fcntl(input.fileHandleForWriting.fileDescriptor, F_SETNOSIGPIPE, 1) != -1 else { throw Failure.unavailable }
        try process.run()
        active = (id, process)
        let deadline = Task { [weak self] in
            do { try await Task.sleep(for: .seconds(45)) } catch { return }
            self?.cancel(id)
        }
        defer {
            deadline.cancel()
            if active?.process === process { active = nil }
        }
        let bytes: Data? = await withCheckedContinuation { done in
            DispatchQueue.global(qos: .userInitiated).async {
                do {
                    try input.fileHandleForWriting.write(contentsOf: pcm)
                    try input.fileHandleForWriting.close()
                    let data = try output.fileHandleForReading.readToEnd() ?? Data()
                    process.waitUntilExit()
                    done.resume(returning: process.terminationStatus == 0 ? data : nil)
                } catch {
                    try? input.fileHandleForWriting.close()
                    if process.isRunning { process.terminate() }
                    done.resume(returning: nil)
                }
            }
        }
        guard active?.process === process, let bytes, bytes.count <= 65536,
              let result = String(data: bytes, encoding: .utf8) else { throw Failure.unavailable }
        return result
    }
}

@MainActor
struct DictationPreferencesView: View {
    let onApplied: (MacDictation?) -> Void
    private let catalog = SpeechCatalog()
    @State private var draft = MacDictation.Preferences.read()
    @State private var saved = MacDictation.Preferences.read()
    @State private var checked: Set<String>?
    @State private var probe: MacDictation?
    @State private var message: String?
    @State private var download: Task<Void, Never>?
    @State private var downloading: MacDictation.Model?
    @State private var downloadID: UUID?
    @State private var verification: Task<[MacDictation.Model: URL], Error>?
    @State private var invalid: Set<MacDictation.Model> = []

    var body: some View {
        Form {
            Section("This Mac") {
                Text("Transcribe here while connected to a remote workspace. Audio stays on this Mac.")
                    .font(.callout).foregroundStyle(.secondary)
                ForEach(SpeechCatalog.entries) { entry in
                    let found = !invalid.contains(entry.id) && draft.folders[entry.id].map(entry.sizeMatches) == true
                    HStack {
                        Toggle(entry.id.label, isOn: enabled(entry.id))
                            .disabled(!found && !draft.enabled.contains(entry.id) || download != nil)
                        Spacer()
                        if downloading == entry.id {
                            ProgressView().controlSize(.small)
                            Button("Cancel", action: stopDownload)
                        } else if found {
                            Text(draft.enabled.contains(entry.id) ? status(entry.id) : "On disk")
                                .font(.caption).foregroundStyle(.secondary)
                        } else {
                            Button("Download · \(ByteCountFormatter.string(fromByteCount: entry.bytes, countStyle: .file))") {
                                startDownload(entry)
                            }.disabled(download != nil)
                        }
                    }
                }
                Text("Uses existing compatible models first. Download saves a verified copy from Hugging Face on this Mac.")
                    .font(.caption).foregroundStyle(.secondary)
            }
            Section {
                DisclosureGroup("Existing MLX models and custom paths") {
                    pathRow("MLX Python", path: draft.interpreter, folder: false) { draft.interpreter = $0 }
                    ForEach([MacDictation.Model.turbo, .large], id: \.self) { id in
                        Toggle(id.label + " (MLX)", isOn: enabled(id))
                        pathRow("Snapshot", path: draft.folders[id], folder: true) { draft.folders[id] = $0 }
                    }
                    ForEach(SpeechCatalog.entries) { entry in
                        pathRow(entry.id.label, path: draft.folders[entry.id], folder: false) {
                            draft.folders[entry.id] = $0
                            invalid.remove(entry.id)
                        }
                    }
                    Button("Use standard paths") {
                        draft = .layout(at: FileManager.default.homeDirectoryForCurrentUser.appendingPathComponent(".local/share/phoenix-dictation"))
                        discover()
                    }
                }.disabled(download != nil)
                if let message { Text(message).font(.callout) }
                HStack {
                    Spacer()
                    if probe != nil || verification != nil { ProgressView().controlSize(.small) }
                    Button(draft.enabled.isEmpty ? "Turn off" : "Check and save") { apply() }
                        .buttonStyle(.borderedProminent)
                        .disabled(download != nil || (draft.enabled.isEmpty && saved.enabled.isEmpty && draft == saved))
                }
            }
        }
        .formStyle(.grouped)
        .disabled(probe != nil || verification != nil)
        .onAppear { discover() }
        .onChange(of: draft) { _, _ in checked = nil; message = nil }
        .onDisappear {
            stopDownload()
            verification?.cancel()
            verification = nil
            probe?.cancel()
            probe = nil
            draft = saved
        }
    }

    private func enabled(_ id: MacDictation.Model) -> Binding<Bool> {
        Binding(get: { draft.enabled.contains(id) }, set: { value in
            if value { draft.enabled.insert(id) } else { draft.enabled.remove(id) }
        })
    }

    private func discover() {
        for entry in SpeechCatalog.entries {
            if let file = draft.folders[entry.id], entry.sizeMatches(file) { continue }
            if let found = catalog.find(entry) { draft.folders[entry.id] = found }
        }
    }

    private func stopDownload() {
        downloadID = nil
        downloading = nil
        download?.cancel()
        download = nil
    }

    private func startDownload(_ entry: SpeechCatalog.Entry) {
        guard download == nil else { return }
        let token = UUID()
        downloadID = token
        downloading = entry.id
        message = nil
        download = Task {
            defer { if downloadID == token { downloading = nil; download = nil; downloadID = nil } }
            do {
                let file = try await catalog.download(entry)
                guard !Task.isCancelled, downloadID == token else { return }
                draft.folders[entry.id] = file
                invalid.remove(entry.id)
                draft.enabled.insert(entry.id)
            } catch {
                if downloadID == token { message = "Download failed or invalid. Check storage and connection, then retry." }
            }
        }
    }

    private func pathRow(_ title: String, path: URL?, folder: Bool, assign: @escaping (URL) -> Void) -> some View {
        LabeledContent(title) {
            Text(path?.path(percentEncoded: false) ?? "Not selected").lineLimit(1).truncationMode(.middle)
                .font(.caption).help(path?.path ?? "Not selected")
            Button("Choose…") {
                let picker = NSOpenPanel()
                picker.canChooseDirectories = folder
                picker.canChooseFiles = !folder
                picker.allowsMultipleSelection = false
                picker.showsHiddenFiles = true
                picker.resolvesAliases = false
                if picker.runModal() == .OK, let url = picker.url { assign(url) }
            }.accessibilityLabel("Choose \(title)")
        }
    }

    private func status(_ model: MacDictation.Model) -> String {
        if let checked { return checked.contains(model.rawValue) ? "Ready" : "Could not load" }
        guard draft.runtime()?.present(model) == true else { return "Files missing" }
        return probe == nil ? "Not checked" : "Checking…"
    }

    private func apply() {
        if draft.enabled.isEmpty { persist(nil); return }
        let selected = draft.enabled
        let paths = draft.folders
        let catalog = catalog
        let task = Task.detached(priority: .userInitiated) {
            var verified = [MacDictation.Model: URL]()
            for entry in SpeechCatalog.entries where selected.contains(entry.id) {
                verified[entry.id] = try catalog.verified(entry, preferred: paths[entry.id])
            }
            return verified
        }
        verification = task
        checked = nil
        message = nil
        Task {
            let validated = try? await task.value
            guard !task.isCancelled, let validated else { return }
            verification = nil
            let requested = Set(SpeechCatalog.entries.map(\.id)).intersection(selected)
            invalid = requested.subtracting(validated.keys)
            guard invalid.isEmpty else {
                message = "Not saved. No verified copy found. Download the model or choose another file."
                return
            }
            for (id, file) in validated { draft.folders[id] = file }
            guard let runtime = draft.runtime() else { message = "Choose installed models on an Apple Silicon Mac."; return }
            let engine = MacDictation(runtime: runtime)
            probe = engine
            let usable = Set(await engine.available())
            guard probe === engine else { return }
            probe = nil
            checked = usable
            guard usable == Set(draft.enabled.map(\.rawValue)) else {
                message = "Not saved. Check the executable and model paths, or turn off models that could not load."
                return
            }
            persist(engine)
        }
    }

    private func persist(_ engine: MacDictation?) {
        do {
            try draft.save()
            saved = draft
            onApplied(engine)
            message = engine == nil ? "This Mac is off." : "Saved. Choose This Mac in a connected workspace."
        } catch { message = "Could not save local dictation settings." }
    }
}
