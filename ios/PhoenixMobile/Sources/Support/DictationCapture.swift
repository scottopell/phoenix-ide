import AVFoundation
import Foundation

private final class CaptureBuffer: @unchecked Sendable {
    private let lock = NSLock()
    private var pcm = DictationPCM()
    private var closed = false
    let journal: DictationJournal
    init(journal: DictationJournal) { self.journal = journal }

    func consume(_ audio: AVAudioPCMBuffer, at rate: Double) {
        guard let input = audio.floatChannelData?[0] else { return }
        lock.withLock {
            guard !closed else { return }
            pcm.append(UnsafeBufferPointer(start: input, count: Int(audio.frameLength)), rate: rate, emit: journal.enqueue)
        }
    }

    func readMeter() -> DictationPCM.Reading { lock.withLock { pcm.readMeter() } }
    func finish() {
        lock.withLock {
            guard !closed else { return }
            closed = true
            journal.enqueue(pcm.drain())
            journal.endSpan()
        }
    }
}

@MainActor
protocol DictationInput: AnyObject {
    var running: Bool { get }
    func start() throws
    func readMeter() -> DictationPCM.Reading
    func stop()
}

@MainActor
final class DictationCapture: DictationInput {
    private let audio = AVAudioSession.sharedInstance()
    private let engine = AVAudioEngine()
    private let buffer: CaptureBuffer
    init(journal: DictationJournal) { buffer = CaptureBuffer(journal: journal) }
    private var tapped = false
    func readMeter() -> DictationPCM.Reading { buffer.readMeter() }
    var running: Bool { engine.isRunning }

    func start() throws {
        try buffer.journal.beginSpan()
        try audio.setCategory(.record, mode: .measurement)
        try audio.setActive(true)
        let input = engine.inputNode
        let format = input.outputFormat(forBus: 0)
        guard format.channelCount > 0, format.sampleRate >= 16000,
              format.commonFormat == .pcmFormatFloat32, !format.isInterleaved else {
            throw CocoaError(.featureUnsupported)
        }
        let rate = format.sampleRate
        input.installTap(onBus: 0, bufferSize: 1024, format: format) { [buffer] frame, _ in
            buffer.consume(frame, at: rate)
        }
        tapped = true
        try engine.start()
    }

    func stop() {
        engine.stop()
        if tapped { engine.inputNode.removeTap(onBus: 0); tapped = false }
        try? audio.setActive(false, options: .notifyOthersOnDeactivation)
        buffer.finish()
    }
}
