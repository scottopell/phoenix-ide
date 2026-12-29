import Foundation

/// Only the installed interpreter and bundled worker receive a request. No paths come from WebKit.
@MainActor
final class MacDictation {
    enum Model: String, CaseIterable {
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
            #if arch(arm64)
            let env = ProcessInfo.processInfo.environment
            guard let python = env["PHOENIX_MAC_DICTATION_MLX_PYTHON"], python.hasPrefix("/"),
                  let script = Bundle.main.url(forResource: "mlx", withExtension: "py") else { return nil }
            var models: [Model: URL] = [:]
            for model in Model.allCases {
                if let path = env[model.setting], path.hasPrefix("/") { models[model] = URL(fileURLWithPath: path) }
            }
            guard !models.isEmpty else { return nil }
            return Self(python: URL(fileURLWithPath: python), models: models, script: script)
            #else
            return nil
            #endif
        }

        func present(_ id: Model) -> Bool {
            guard let model = models[id] else { return false }
            let files = FileManager.default
            return files.isExecutableFile(atPath: python.path) && files.isReadableFile(atPath: script.path)
                && ["config.json", id.weights].allSatisfy { files.isReadableFile(atPath: model.appendingPathComponent($0).path) }
        }
    }

    enum Failure: Error { case unavailable, invalid, busy }
    let runtime: Runtime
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
                _ = try await run(id: UUID(), model: model, pcm: Data())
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
