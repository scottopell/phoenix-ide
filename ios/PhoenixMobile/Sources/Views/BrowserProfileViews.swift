import SwiftUI

/// What a `browser_profile` action found, in the words and figures the web's
/// `buildBrowserProfileVisibleText` gives it. Nil for an action, or a payload, it does
/// not know: the shared browser card shows that.
struct ProfileSummary: Equatable {
    let headline: String
    let lines: [String]
    let failed: Bool

    init?(action: String, displayData: JSONValue?, text: String, isError: Bool) {
        guard let data = displayData, case .object = data else { return nil }
        if isError, action != "run_scenario" { return nil }
        switch action {
        case "run_scenario": self.init(scenario: data, failed: isError)
        case "heap_snapshot": self.init(heap: data)
        case "metrics": self.init(metrics: data)
        case "cpu_stop", "cpu_summary": self.init(cpu: data)
        case "trace_stop": self.init(trace: data)
        default: return nil
        }
    }

    private init(headline: String, lines: [String], failed: Bool = false) {
        self.headline = headline
        self.lines = lines.filter { !$0.isEmpty }
        self.failed = failed
    }

    private struct Metric {
        let key: String
        let label: String
        let unit: String
        let counts: (JSONValue) -> Bool
    }

    private static let scenarioMetrics: [Metric] = [
        Metric(key: "script_ms", label: "script", unit: "ms") { _ in true },
        Metric(key: "wall_ms", label: "wall", unit: "ms") { $0["wall_ms"] != .null && $0["wall_ms"] != nil },
        Metric(key: "long_tasks", label: "long tasks", unit: "") { _ in true },
        Metric(key: "dom_nodes", label: "DOM nodes", unit: "") { _ in true },
        Metric(key: "js_heap_used", label: "JS heap", unit: "B") { $0["gc_ran"]?.boolValue == true },
        Metric(key: "react_actual_ms", label: "React actual", unit: "ms") { $0["react_status"]?.stringValue == "measured" },
        Metric(key: "react_commits", label: "React commits", unit: "") { _ in true },
    ]

    private init?(scenario data: JSONValue, failed: Bool) {
        let outcome = data["outcome"]?.stringValue ?? "unknown"
        // A failed run that is not blocked failed after measuring (cleanup): its
        // diagnostic is the result text, which the error card shows.
        if failed, outcome != "blocked" { return nil }
        let samples = data["raw_samples"]?.arrayValue ?? []
        let warnings = data["methodology_warnings"]?.arrayValue?.compactMap(\.stringValue) ?? []
        var lines: [String] = []
        if let requested = data["requested_runs"]?.numberValue { lines.append("\(samples.count)/\(BrowserAction.number(requested)) runs") }
        if let warmup = data["warmup"]?.numberValue, warmup > 0 { lines.append("+\(BrowserAction.number(warmup)) warmup discarded") }
        if !warnings.isEmpty { lines.append("\(warnings.count) warning\(warnings.count == 1 ? "" : "s")") }
        if let blocked = data["blocked_step"]?.stringValue { lines.append("Blocked step: \(blocked)") }
        lines += warnings
        for metric in Self.scenarioMetrics {
            let values = samples.map { sample -> Double? in
                metric.counts(sample) ? sample[metric.key]?.numberValue.flatMap { $0.isFinite ? $0 : nil } : nil
            }
            let measured = values.compactMap { $0 }
            guard let low = measured.min(), let high = measured.max() else { continue }
            let last = values.last.flatMap { $0 }.map { Self.value($0, metric.unit) } ?? "—"
            lines.append("\(metric.label): min \(Self.value(low, metric.unit)) · max \(Self.value(high, metric.unit)) · last \(last)")
        }
        if let path = data["samples_path"]?.stringValue { lines.append("Raw samples written to \(path)") }
        let headline = outcome == "completed" ? "✓ completed" : outcome == "blocked" ? "✗ blocked" : outcome
        self.init(headline: headline, lines: lines, failed: failed || outcome == "blocked")
    }

    private init?(heap data: JSONValue) {
        guard let baseline = data["baseline"]?.stringValue else { return nil }
        let nodes = data["node_count_delta"]?.numberValue ?? 0
        let size = data["self_size_delta_bytes"]?.numberValue ?? 0
        let detachedBefore = data["detached_dom_nodes"]?["baseline"]?.numberValue ?? 0
        let detachedAfter = data["detached_dom_nodes"]?["post"]?.numberValue ?? 0
        self.init(headline: "heap diff", lines: [
            baseline,
            data["post"]?.stringValue ?? "",
            "nodes \(Self.signed(nodes))",
            "self size \(Self.signedBytes(size))",
            "detached DOM \(BrowserAction.number(detachedBefore)) → \(BrowserAction.number(detachedAfter)) (\(Self.signed(detachedAfter - detachedBefore)))",
            data["retained_size_approximate"]?.boolValue == true
                ? "retained size approximated by the self size delta" : "",
        ])
    }

    private init?(metrics data: JSONValue) {
        guard let metrics = data["metrics"]?.objectValue else { return nil }
        self.init(headline: "metrics", lines: metrics.keys.sorted().compactMap { name in
            guard let value = metrics[name]?.numberValue, value.isFinite else { return nil }
            return "\(name) \(Self.metricValue(name, value))"
        })
    }

    private init?(cpu data: JSONValue) {
        guard let summary = data["cpu_summary"], let bySelf = summary["top_by_self"]?.arrayValue else { return nil }
        let unit = summary["hitcount_fallback"]?.boolValue == true ? "hits" : "ms"
        func rows(_ entries: [JSONValue]) -> [String] {
            entries.compactMap { entry in
                guard let label = entry["label"]?.stringValue, let value = entry["value"]?.numberValue,
                      let percent = entry["percent"]?.numberValue
                else { return nil }
                return String(format: "%.1f%@  %.1f%%  ", value, unit, percent) + label
            }
        }
        let selfRows = rows(bySelf)
        guard !selfRows.isEmpty else { return nil }
        let totalRows = rows(summary["top_by_total"]?.arrayValue ?? [])
        var lines = [
            summary["hitcount_fallback"]?.boolValue == true
                ? "hitCount fallback: relative weight only"
                : summary["total"]?.numberValue.map { String(format: "sampled %.1f ms", $0) } ?? "",
            summary["path"]?.stringValue ?? "",
            "Top by self time",
        ] + selfRows
        if !totalRows.isEmpty { lines += ["Top by total time"] + totalRows }
        self.init(headline: "CPU profile", lines: lines)
    }

    private init?(trace data: JSONValue) {
        guard let trace = data["trace"] else { return nil }
        let tasks = (trace["long_tasks"]?.arrayValue ?? []).compactMap { task -> String? in
            guard let name = task["name"]?.stringValue, let ms = task["ms"]?.numberValue else { return nil }
            return String(format: "%.1f ms  ", ms) + name
        }
        var lines: [String] = []
        if let events = trace["event_count"]?.numberValue { lines.append("\(BrowserAction.number(events)) events") }
        if let count = trace["long_task_count"]?.numberValue {
            let total = trace["long_task_total_ms"]?.numberValue.map { String(format: " (%.1f ms total)", $0) } ?? ""
            lines.append("\(BrowserAction.number(count)) long task\(count == 1 ? "" : "s")\(total)")
        }
        if trace["timed_out"]?.boolValue == true { lines.append("timed out: partial trace") }
        if let path = trace["path"]?.stringValue { lines.append(path) }
        lines += tasks.isEmpty ? ["No long tasks (>50 ms) recorded."] : tasks
        self.init(headline: "trace", lines: lines)
    }

    static func value(_ value: Double, _ unit: String) -> String {
        switch unit {
        case "B": return bytes(value)
        case "ms": return String(format: "%.1f ms", value)
        default: return value == value.rounded() ? BrowserAction.number(value) : String(format: "%.1f", value)
        }
    }

    static func bytes(_ value: Double) -> String {
        if abs(value) >= 1_048_576 { return String(format: "%.1f MB", value / 1_048_576) }
        if abs(value) >= 1_024 { return String(format: "%.1f KB", value / 1_024) }
        return "\(BrowserAction.number(value)) B"
    }

    static func signed(_ value: Double) -> String { value > 0 ? "+" + BrowserAction.number(value) : BrowserAction.number(value) }

    static func signedBytes(_ value: Double) -> String {
        value > 0 ? "+" + bytes(value) : value < 0 ? "-" + bytes(-value) : bytes(value)
    }

    static func metricValue(_ name: String, _ value: Double) -> String {
        if name.hasSuffix("Size") { return bytes(value) }
        if name.hasSuffix("Duration") || name.hasSuffix("Time") { return String(format: "%.3f s", value) }
        return value == value.rounded() ? BrowserAction.number(value) : String(format: "%.3f", value)
    }
}

/// A profile action's result: its headline, then its figures, collapsed past a few.
struct ProfileResultCard: View {
    let summary: ProfileSummary
    @RowOpen("profileResult") private var expanded: Bool

    static let collapsedLines = 6

    var body: some View {
        let shown = expanded ? summary.lines : Array(summary.lines.prefix(Self.collapsedLines))
        VStack(alignment: .leading, spacing: 4) {
            HStack(spacing: 6) {
                Image(systemName: "gauge.with.dots.needle.33percent")
                    .foregroundStyle(summary.failed ? Color.red : Color.secondary)
                Text(summary.headline)
                    .font(.caption.weight(.semibold))
                    .foregroundStyle(summary.failed ? Color.red : Color.primary)
                Spacer(minLength: 4)
                ToolCopyButton(label: "Copy the figures", text: ([summary.headline] + summary.lines).joined(separator: "\n"))
            }
            ForEach(Array(shown.enumerated()), id: \.offset) { _, line in
                Text(line)
                    .font(.caption.monospaced())
                    .foregroundStyle(.secondary)
                    .lineLimit(2)
                    .truncationMode(.middle)
            }
            if summary.lines.count > Self.collapsedLines {
                Button(expanded ? "Show less" : "Show all \(summary.lines.count) lines") {
                    withAnimation(.easeInOut(duration: 0.15)) { expanded.toggle() }
                }
                .font(.caption)
                .frame(minHeight: 44)
                .accessibilityIdentifier("tool.profile.expand")
            }
        }
        .accessibilityElement(children: .contain)
        .accessibilityIdentifier("tool.profile.result")
    }
}
