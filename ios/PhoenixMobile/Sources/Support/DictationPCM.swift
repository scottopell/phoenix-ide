import Foundation

enum DictationModel: String, CaseIterable, Sendable, Codable {
    case turbo = "whisper-large-v3-turbo"
    case large = "whisper-large-v3"

    var name: String { self == .turbo ? "Whisper large-v3 Turbo" : "Whisper large-v3" }

    static func offered(_ ids: [String]) -> [Self] {
        allCases.filter { ids.contains($0.rawValue) }
    }

    static func remaining(_ offered: [Self], rejected: Self, status: Int) -> [Self] {
        if status == 401 || status == 403 { return [] }
        return offered.filter { $0 != rejected }
    }

    static func initial(_ models: [Self], previous: Self?) -> Self? {
        if let previous { return models.contains(previous) ? previous : nil }
        return models.count == 1 ? models.first : nil
    }
}

struct DictationPCM {
    static let limit = 60 * 16000 * 2
    private(set) var bytes = Data()
    private var energy: Float = 0
    private var meteredSamples = 0
    private var totalSamples = 0

    struct Reading {
        let bytes: Int
        let level: Float
    }

    mutating func readMeter() -> Reading {
        defer { energy = 0; meteredSamples = 0 }
        // Map -55…-9 dBFS to the visible range. No new samples is silence too.
        let power = energy / Float(max(1, meteredSamples))
        let level = power > 0 ? min(1, max(0, (10 * log10(power) + 55) / 46)) : 0
        return Reading(bytes: totalSamples * 2, level: level)
    }
    private var phase: Double = 0
    private var sum: Float = 0
    private var count: Float = 0

    mutating func drain() -> Data {
        defer { bytes = Data() }
        return bytes
    }

    mutating func append(_ samples: UnsafeBufferPointer<Float>, rate: Double, emit: ((Data) -> Void)? = nil) {
        guard rate >= 16000 else { return }
        for value in samples {
            if emit == nil && bytes.count >= Self.limit { break }
            sum += value
            count += 1
            phase += 16000
            guard phase >= rate else { continue }
            phase -= rate
            let average = min(1, max(-1, sum / count))
            energy += average * average
            meteredSamples += 1
            totalSamples += 1
            var sample = Int16((average * 32767).rounded()).littleEndian
            withUnsafeBytes(of: &sample) { bytes.append(contentsOf: $0) }
            if let emit, bytes.count >= 32000 { emit(drain()) }
            sum = 0
            count = 0
        }
    }
}

struct DictationTarget {
    let text: String
    let revision: UUID
    let range: NSRange

    init(text: String, revision: UUID, selection: NSRange?) {
        self.text = text
        self.revision = revision
        range = selection.flatMap { Range($0, in: text) == nil ? nil : $0 }
            ?? NSRange(location: text.utf16.count, length: 0)
    }

    func applying(_ transcript: String, to current: UUID, hasMarkedText: Bool) -> (text: String, caret: NSRange)? {
        guard !hasMarkedText, revision == current, let selected = Range(range, in: text) else { return nil }
        let left = String(text[..<selected.lowerBound])
        let right = String(text[selected.upperBound...])
        var words = transcript
        if let last = words.last, ".!?".contains(last), right.first == last { words.removeLast() }
        func word(_ c: Character?) -> Bool { c?.isLetter == true || c?.isNumber == true }
        if word(left.last), word(words.first) { words = " " + words }
        if word(words.last), word(right.first) { words += " " }
        return (left + words + right, NSRange(location: left.utf16.count + words.utf16.count, length: 0))
    }
}
