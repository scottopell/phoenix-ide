import XCTest

@testable import PhoenixMobile

/// REQ-IOS-029: a machine-made input reads as one line, by the web's label and summary rules.
final class MachineInputTests: XCTestCase {
    func testASummaryIsTheTextOnOneLineCutLikeTheWeb() {
        XCTAssertEqual(MachineInput.oneLine("Sub-agent results\n\n  (2 completed)", max: 80), "Sub-agent results (2 completed)")
        let long = String(repeating: "word ", count: 30)
        let cut = MachineInput.oneLine(long, max: 80)
        XCTAssertEqual(cut.count, 80)
        XCTAssertTrue(cut.hasSuffix("…"))
        XCTAssertEqual(MachineInput.oneLine("exactly", max: 7), "exactly")
    }

    func testAnEmberTrackingObservationIsSummarizedByItsCounts() {
        let content = JSONValue.object(["text": .string(FixtureScenario.machineInputEmberText), "is_meta": .bool(true)])
        XCTAssertEqual(
            MachineInput.summary(content),
            "Ember tracking · 39 active · 2 review flagged · review: Nightly sync drops drafts")
        XCTAssertEqual(
            EmberTracking(activeCount: 3, reviewRequiredCount: 0, reviewTopic: nil).summary, "Ember tracking · 3 active")
        let legacyText = EmberTracking.legacyPrefix + String(FixtureScenario.machineInputEmberText.dropFirst(EmberTracking.prefix.count))
        XCTAssertEqual(
            MachineInput.summary(.object(["text": .string(legacyText), "is_meta": .bool(true)])),
            "Ember tracking · 39 active · 2 review flagged · review: Nightly sync drops drafts")
    }

    func testOnlyTheServersObservationIsReadAsOne() {
        let text = FixtureScenario.machineInputEmberText
        XCTAssertNil(EmberTracking(.object(["text": .string(text)])), "not meta")
        XCTAssertNil(EmberTracking(.object(["text": .string(text + "x"), "is_meta": .bool(true)])), "not JSON")
        XCTAssertNil(EmberTracking(.object(["text": .string("[Saved Ember" + text.dropFirst(12)), "is_meta": .bool(false)])))
        let summary = MachineInput.summary(.object(["text": .string(text), "is_meta": .bool(false)]))
        XCTAssertTrue(summary.hasPrefix("[Saved Ember tracking observation"), summary)
        XCTAssertEqual(summary.count, MachineInput.summaryCharacters)
    }

    func testTheTimeIsTodaysTimeOrADate() throws {
        let calendar = Calendar(identifier: .gregorian)
        let now = try XCTUnwrap(ServerTimestamp.parse("2025-01-02T15:00:00Z"))
        let today = try XCTUnwrap(MachineInput.time("2025-01-02T14:30:00Z", now: now, calendar: calendar))
        let earlier = try XCTUnwrap(MachineInput.time("2024-12-30T14:30:00Z", now: now, calendar: calendar))
        XCTAssertEqual(today, try XCTUnwrap(ServerTimestamp.parse("2025-01-02T14:30:00Z")).formatted(date: .omitted, time: .shortened))
        XCTAssertEqual(earlier, try XCTUnwrap(ServerTimestamp.parse("2024-12-30T14:30:00Z")).formatted(date: .abbreviated, time: .omitted))
        XCTAssertNil(MachineInput.time(nil))
        XCTAssertNil(MachineInput.time("not a time"))
    }
}
