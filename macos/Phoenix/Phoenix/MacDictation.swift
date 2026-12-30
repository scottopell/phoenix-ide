import Foundation
import SwiftUI

/// Only the installed interpreter and bundled worker receive a request. No paths come from WebKit.
@MainActor
final class MacDictation {
    enum Model: String, CaseIterable, Codable {
        case turbo = "whisper-large-v3-turbo"
        case large = "whisper-large-v3"

        var setting: String {
            switch self {
            case .turbo: "PHOENIX_MAC_DICTATION_MLX_TURBO_DIR"
            case .large: "PHOENIX_MAC_DICTATION_MLX_LARGE_V3_DIR"
            }
        }
        var weights: String { self == .turbo ? "weights.safetensors" : "weights.npz" }
    }

    struct Runtime {
        let python: URL
        let models: [Model: URL]
        let script: URL

        static func installed() -> Self? {
            Preferences.read().runtime()
        }

        func present(_ id: Model) -> Bool {
            guard let model = models[id] else { return false }
            let files = FileManager.default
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
                if let path = environment[id.setting], path.hasPrefix("/") {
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
            guard let script, interpreter.isFileURL, interpreter.path.hasPrefix("/") else { return nil }
            let models = folders.filter { enabled.contains($0.key) && $0.value.isFileURL && $0.value.path.hasPrefix("/") }
            guard !models.isEmpty else { return nil }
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
    private var checked: Set<Model> = []
    private var discovery: Task<[String], Never>?

    init(runtime: Runtime) { self.runtime = runtime }

    func cancel(_ id: UUID? = nil) {
        if id == nil { discovery?.cancel(); discovery = nil }
        guard let job = active, id == nil || id == job.id else { return }
        active = nil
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
            guard !checked.contains(model), active == nil else { continue }
            do {
                let response = try await run(id: UUID(), model: model, pcm: Data())
                guard response == "loaded:\(model.rawValue)\n" else { continue }
                checked.insert(model)
            } catch { continue }
        }
        return Model.allCases.filter(checked.contains).map(\.rawValue)
    }

    func transcribe(id: UUID, model: Model, payload: String) async throws -> String {
        guard checked.contains(model), runtime.present(model) else { throw Failure.unavailable }
        guard payload.utf8.count <= 2_560_000, let pcm = Data(base64Encoded: payload),
              !pcm.isEmpty, pcm.count <= 1_920_000, pcm.count.isMultiple(of: 2) else { throw Failure.invalid }
        return try await run(id: id, model: model, pcm: pcm)
    }

    private func run(id: UUID, model: Model, pcm: Data) async throws -> String {
        guard let directory = runtime.models[model] else { throw Failure.unavailable }
        guard active == nil else { throw Failure.busy }
        let home = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        try FileManager.default.createDirectory(at: home, withIntermediateDirectories: false,
                                                attributes: [.posixPermissions: 0o700])
        defer { try? FileManager.default.removeItem(at: home) }
        let process = Process()
        let input = Pipe(), output = Pipe()
        process.executableURL = runtime.python
        process.arguments = ["-IB", runtime.script.path, directory.path, model.rawValue]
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
    @State private var draft = MacDictation.Preferences.read()
    @State private var saved = MacDictation.Preferences.read()
    @State private var checked: Set<String>?
    @State private var probe: MacDictation?
    @State private var message: String?

    var body: some View {
        Form {
            Section("This Mac") {
                Text("Use local models when connected to a remote Phoenix server. Audio stays on this Mac. Server models are configured on the host.")
                    .font(.callout).foregroundStyle(.secondary)
                pathRow("MLX Python", path: draft.interpreter, folder: false) { draft.interpreter = $0 }
                ForEach(MacDictation.Model.allCases, id: \.self) { id in
                    VStack(alignment: .leading) {
                        HStack {
                            Toggle(id == .turbo ? "Whisper large-v3 Turbo" : "Whisper large-v3", isOn: Binding(
                                get: { draft.enabled.contains(id) },
                                set: { enabled in
                                    if enabled { draft.enabled.insert(id) } else { draft.enabled.remove(id) }
                                }))
                            Spacer()
                            if draft.enabled.contains(id) {
                                Text(status(id)).font(.caption).foregroundStyle(.secondary)
                            }
                        }
                        pathRow("Snapshot", path: draft.folders[id], folder: true) { draft.folders[id] = $0 }
                    }
                }
            }
            Section {
                Text("Select a trusted Python environment with mlx-whisper installed. Checking loads the selected local weights without recording or downloading anything.")
                    .font(.caption).foregroundStyle(.secondary)
                if let message { Text(message).font(.callout) }
                HStack {
                    Button("Use standard paths") {
                        draft = .layout(at: FileManager.default.homeDirectoryForCurrentUser.appendingPathComponent(".local/share/phoenix-dictation"))
                    }
                    Spacer()
                    if probe != nil { ProgressView().controlSize(.small) }
                    Button(draft.enabled.isEmpty ? "Turn off" : "Check and save") { apply() }
                        .buttonStyle(.borderedProminent)
                        .disabled(draft.enabled.isEmpty && saved.enabled.isEmpty && draft == saved)
                }
            }
        }
        .formStyle(.grouped)
        .disabled(probe != nil)
        .onChange(of: draft) { _, _ in checked = nil; message = nil }
        .onDisappear { probe?.cancel(); probe = nil; draft = saved }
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
        guard let runtime = draft.runtime() else { message = "Requires an Apple Silicon Mac and the packaged MLX worker."; return }
        let engine = MacDictation(runtime: runtime)
        checked = nil
        message = nil
        probe = engine
        Task {
            let usable = Set(await engine.available())
            guard probe === engine else { return }
            probe = nil
            checked = usable
            guard usable == Set(draft.enabled.map(\.rawValue)) else {
                message = "Not saved. Check the Python and snapshot paths, or turn off models that could not load."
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
