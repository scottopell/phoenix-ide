import SwiftUI
import XCTest

@testable import PhoenixMobile

/// REQ-IOS-026: the other unsent drafts of a ProductConversation are shown read-only,
/// complete, with Copy text and Discard, above a row's composer and in History.
@MainActor
final class OtherDraftsTests: XCTestCase {
    private static let automation: (get: @convention(c) () -> Int32, set: @convention(c) (Int32) -> Void)? = {
        guard let library = dlopen("/usr/lib/libAccessibility.dylib", RTLD_NOW),
              let get = dlsym(library, "_AXSAutomationEnabled"),
              let set = dlsym(library, "_AXSSetAutomationEnabled")
        else { return nil }
        return (
            unsafeBitCast(get, to: (@convention(c) () -> Int32).self),
            unsafeBitCast(set, to: (@convention(c) (Int32) -> Void).self))
    }()

    private var previousDirectory: URL!

    override func setUp() async throws {
        previousDirectory = DiskStore.baseDirectory
        DiskStore.baseDirectory = FileManager.default.temporaryDirectory
            .appendingPathComponent("phoenix-other-drafts-\(UUID().uuidString)")
        ComposerDraft.forgetStandInsForTesting()
        ComposerDraft.forgetLiveDraftsForTesting()
    }

    override func tearDown() async throws {
        ComposerDraft.forgetLiveDraftsForTesting()
        try? FileManager.default.removeItem(at: DiskStore.baseDirectory)
        DiskStore.baseDirectory = previousDirectory
    }

    private func draft(_ row: String, _ text: String, in product: String?) async -> ComposerDraft {
        let draft = ComposerDraft.shared(rowId: row)
        draft.text = text
        if let product { draft.supply(DraftRelation(product_conversation_id: product, source: .list)) }
        await draft.saveNow()
        return draft
    }

    private let anchor = DraftTextAnchor(message_id: "m", sequence_id: 1, block_index: 0, utf16_start: 0, utf16_end: 5, quotation: "Hello")

    /// Only the conversation's other non-empty drafts, stored or open; never the row's own,
    /// another conversation's, or one with no known relation.
    func testTheOtherDraftsAreTheConversationsOwn() async {
        _ = await draft("A", "the row's own", in: "P")
        _ = await draft("B", "an earlier transcript's", in: "P")
        _ = await draft("C", "another conversation's", in: "Q")
        _ = await draft("D", "no known relation", in: nil)
        _ = await draft("E", "", in: "P")
        ComposerDraft.forgetLiveDraftsForTesting()
        XCTAssertEqual(ComposerDraft.others(in: "P", excluding: "A").map(\.rowId), ["B"])
        XCTAssertEqual(ComposerDraft.others(in: "P", excluding: nil).map(\.rowId), ["A", "B"], "in History")
    }

    /// Copy text holds all of it: text, notes, the note being written and a submission.
    func testCopyTextIsComplete() async {
        let draft = await draft("B", "Please check this.", in: "P")
        XCTAssertTrue(draft.startNote(at: anchor))
        draft.editUnfinishedNote("first note")
        _ = draft.addUnfinishedNote()
        XCTAssertTrue(draft.startNote(at: anchor))
        draft.editUnfinishedNote("still writing")
        let copied = draft.copiedText
        XCTAssertTrue(copied.hasPrefix("Please check this."), copied)
        XCTAssertTrue(copied.contains("Note 1 on \u{201C}Hello\u{201D}: first note"), copied)
        XCTAssertTrue(copied.contains("Unfinished note on \u{201C}Hello\u{201D}: still writing"), copied)

        // A submission's notes are its contents too, shown and copied.
        draft.discardUnfinishedNote()
        let recorded = await draft.recordSubmission(localId: "l1")
        XCTAssertEqual(recorded, .recorded)
        XCTAssertTrue(draft.copiedText.contains("Being sent, note 1 on \u{201C}Hello\u{201D}: first note"), draft.copiedText)
        XCTAssertTrue(ReadOnlyDraftBlock.summary(draft).contains("1 note"), ReadOnlyDraftBlock.summary(draft))
    }

    /// A draft that learns its relation tells the views showing other drafts to read them
    /// again, so it appears during the visit, not only on the next.
    func testALearnedRelationIsAnnounced() async {
        let draft = await draft("B", "placed later", in: nil)
        XCTAssertTrue(ComposerDraft.others(in: "P", excluding: "A").isEmpty)
        let before = DraftRelations.shared.version
        ComposerDraft.supply(["B": "P"], source: .lookup)
        XCTAssertGreaterThan(DraftRelations.shared.version, before)
        XCTAssertEqual(ComposerDraft.others(in: "P", excluding: "A").map(\.rowId), ["B"])
        _ = draft
    }

    /// Discard empties the draft, and is refused while a submission is being handed on.
    func testDiscardIsRefusedWithASubmission() async {
        let draft = await draft("B", "to drop", in: "P")
        XCTAssertTrue(draft.discard())
        XCTAssertTrue(draft.stored.isEmpty)
        draft.text = "to send"
        let recorded = await draft.recordSubmission(localId: "l1")
        XCTAssertEqual(recorded, .recorded)
        XCTAssertFalse(draft.discard(), "its submission is not the reader's to drop")
        XCTAssertEqual(draft.submission?.text, "to send")
    }

    /// A Discard whose removal fails is not treated as done: the draft stays shown, as not
    /// deleted, until a retry removes it.
    func testAFailedDiscardStaysShownUntilRetried() async throws {
        let draft = await draft("B", "to drop", in: "P")
        let folder = DiskStore.baseDirectory.appendingPathComponent("PhoenixMobile", isDirectory: true)
        try FileManager.default.setAttributes([.posixPermissions: 0o555], ofItemAtPath: folder.path)
        defer { try? FileManager.default.setAttributes([.posixPermissions: 0o755], ofItemAtPath: folder.path) }
        XCTAssertTrue(draft.discard())
        await draft.saveNow()
        XCTAssertEqual(draft.durability, .unsaved, "the file could not be removed")
        XCTAssertEqual(ComposerDraft.others(in: "P", excluding: nil).map(\.rowId), ["B"], "so it is still shown")
        try FileManager.default.setAttributes([.posixPermissions: 0o755], ofItemAtPath: folder.path)
        await draft.saveNow()
        XCTAssertEqual(draft.durability, .saved)
        XCTAssertTrue(ComposerDraft.others(in: "P", excluding: nil).isEmpty, "removed, it is gone")
    }

    /// Drawn above a composer: one block per other draft, its text read by VoiceOver,
    /// with Copy text and Discard; Discard unavailable while a submission is under way.
    func testTheBlocksAreDrawnWithTheirActions() async throws {
        _ = await draft("A", "the row's own", in: "P")
        let earlier = await draft("B", "an earlier transcript's draft", in: "P")
        let sending = await draft("C", "being sent now", in: "P")
        _ = await sending.recordSubmission(localId: "l1")
        let previous = Self.automation?.get() ?? 0
        Self.automation?.set(1)
        defer { Self.automation?.set(previous) }
        let scene = try XCTUnwrap(UIApplication.shared.connectedScenes.compactMap { $0 as? UIWindowScene }.first)
        let window = UIWindow(windowScene: scene)
        window.frame = CGRect(x: 0, y: 0, width: 390, height: 800)
        // Above a composer the blocks take the room they need, within the cap: the
        // composer below them is pushed down by about their height.
        let above = UIHostingController(rootView: VStack(spacing: 0) {
            OtherDrafts(drafts: ComposerDraft.others(in: "P", excluding: "A"), maxHeight: 600)
            Text("composer").frame(maxWidth: .infinity, minHeight: 44).accessibilityIdentifier("composer")
            Spacer(minLength: 0)
        }
        .environment(TranscriptRowState()))
        window.rootViewController = above
        window.isHidden = false
        RunLoop.main.run(until: Date().addingTimeInterval(0.8))
        let composerTop = try XCTUnwrap(elements(above.view).first { $0.identifier == "composer" }).object.accessibilityFrame.minY
            - window.convert(CGPoint.zero, to: nil).y
        XCTAssertGreaterThan(composerTop, 150, "the blocks have their height above the composer")
        XCTAssertLessThan(composerTop, 650, "and no more than the cap")
        // The same blocks as History draws them, walked as an assistive client reads them.
        // (SwiftUI's scroll view does not expose these blocks to this walk.)
        let host = UIHostingController(rootView: OtherDrafts(drafts: ComposerDraft.others(in: "P", excluding: "A"))
            .environment(TranscriptRowState()))
        window.rootViewController = host
        window.isHidden = false
        defer { window.isHidden = true }
        RunLoop.main.run(until: Date().addingTimeInterval(0.6))
        var found: [(label: String, identifier: String, enabled: Bool)] = []
        func walk(_ object: NSObject) {
            if object.isAccessibilityElement {
                let identifier = object.responds(to: NSSelectorFromString("accessibilityIdentifier"))
                    ? (object.value(forKey: "accessibilityIdentifier") as? String ?? "") : ""
                found.append((object.accessibilityLabel ?? "", identifier, !object.accessibilityTraits.contains(.notEnabled)))
                return
            }
            var children = (object.accessibilityElements as? [NSObject]) ?? []
            let count = object.accessibilityElementCount()
            if children.isEmpty, count != NSNotFound, count > 0 {
                children = (0..<count).compactMap { object.accessibilityElement(at: $0) as? NSObject }
            }
            children.forEach(walk)
            if children.isEmpty { (object as? UIView)?.subviews.forEach(walk) }
        }
        // The blocks take their height once measured: a few layout passes after showing.
        for _ in 0..<30 {
            found = []
            walk(host.view)
            if found.contains(where: { $0.label == "an earlier transcript's draft" }) { break }
            RunLoop.main.run(until: Date().addingTimeInterval(0.1))
        }
        let labels = found.map(\.label)
        XCTAssertTrue(labels.contains("an earlier transcript's draft"), labels.description)
        XCTAssertTrue(labels.contains("Being sent: being sent now"), labels.description)
        XCTAssertFalse(labels.contains("the row's own"), "the row's own draft is in its composer")
        let discards = found.filter { $0.identifier == "otherDraft.discard" }
        XCTAssertEqual(discards.count, 2)
        XCTAssertEqual(discards.filter(\.enabled).count, 1, "unavailable with a submission")
        XCTAssertEqual(found.filter { $0.identifier == "otherDraft.copy" }.count, 2)

        // Discarded, its block goes at once, and History, reading the drafts anew, has none.
        XCTAssertTrue(earlier.discard())
        RunLoop.main.run(until: Date().addingTimeInterval(0.4))
        found = []
        walk(host.view)
        XCTAssertFalse(found.map(\.label).contains("an earlier transcript's draft"), "gone from the conversation")
        XCTAssertEqual(found.filter { $0.identifier == "otherDraft.discard" }.count, 1)
        XCTAssertEqual(ComposerDraft.others(in: "P", excluding: nil).map(\.rowId), ["A", "C"], "and from History")
        await earlier.saveNow()
        ComposerDraft.forgetLiveDraftsForTesting()
        XCTAssertEqual(ComposerDraft.others(in: "P", excluding: nil).map(\.rowId), ["A", "C"], "after a relaunch too")
    }

    /// A draft whose save failed, and one standing in for a stored draft this app cannot
    /// read, say so in their blocks, as their composers do: they may not survive a restart.
    func testAnUnsavedDraftsBlockSaysItMayBeLost() async throws {
        let folder0 = DiskStore.baseDirectory.appendingPathComponent("PhoenixMobile", isDirectory: true)
        try FileManager.default.createDirectory(at: folder0, withIntermediateDirectories: true)
        try Data("not json".utf8).write(to: folder0.appendingPathComponent(ComposerDraft.fileName(rowId: "C") + ".json"))
        let standIn = ComposerDraft.shared(rowId: "C")
        XCTAssertEqual(standIn.durability, .standIn)
        standIn.text = "held only in memory"
        standIn.supply(DraftRelation(product_conversation_id: "P", source: .list))
        let draft = await draft("B", "kept in memory", in: "P")
        let folder = DiskStore.baseDirectory.appendingPathComponent("PhoenixMobile", isDirectory: true)
        try FileManager.default.setAttributes([.posixPermissions: 0o555], ofItemAtPath: folder.path)
        defer { try? FileManager.default.setAttributes([.posixPermissions: 0o755], ofItemAtPath: folder.path) }
        draft.text = "kept in memory, edited"
        await draft.saveNow()
        XCTAssertEqual(draft.durability, .unsaved, "the file could not be written")
        let previous = Self.automation?.get() ?? 0
        Self.automation?.set(1)
        defer { Self.automation?.set(previous) }
        let scene = try XCTUnwrap(UIApplication.shared.connectedScenes.compactMap { $0 as? UIWindowScene }.first)
        let window = UIWindow(windowScene: scene)
        window.frame = CGRect(x: 0, y: 0, width: 390, height: 800)
        let host = UIHostingController(rootView: OtherDrafts(drafts: ComposerDraft.others(in: "P", excluding: "A"))
            .environment(TranscriptRowState()))
        window.rootViewController = host
        window.isHidden = false
        defer { window.isHidden = true }
        var found: [(object: NSObject, label: String, identifier: String)] = []
        for _ in 0..<30 {
            found = elements(host.view)
            if found.contains(where: { $0.label == "kept in memory, edited" }) { break }
            RunLoop.main.run(until: Date().addingTimeInterval(0.1))
        }
        XCTAssertTrue(found.contains { $0.label == "kept in memory, edited" }, found.map(\.label).description)
        XCTAssertEqual(Set(found.filter { $0.identifier == "otherDraft.notSaved" }.map(\.label)), [
            "This draft could not be saved and may not survive a restart.",
            "This draft can't be saved on this device and is lost when the app restarts.",
        ], "both blocks say so: \(found.map(\.label))")
        XCTAssertFalse(found.contains { $0.identifier == "otherDraft.retryDiscard" }, "it was not discarded")
    }

    private func elements(_ root: NSObject) -> [(object: NSObject, label: String, identifier: String)] {
        var found: [(object: NSObject, label: String, identifier: String)] = []
        func walk(_ object: NSObject) {
            if object.isAccessibilityElement {
                let identifier = object.responds(to: NSSelectorFromString("accessibilityIdentifier"))
                    ? (object.value(forKey: "accessibilityIdentifier") as? String ?? "") : ""
                found.append((object, object.accessibilityLabel ?? "", identifier))
                return
            }
            var children = (object.accessibilityElements as? [NSObject]) ?? []
            let count = object.accessibilityElementCount()
            if children.isEmpty, count != NSNotFound, count > 0 {
                children = (0..<count).compactMap { object.accessibilityElement(at: $0) as? NSObject }
            }
            children.forEach(walk)
            if children.isEmpty { (object as? UIView)?.subviews.forEach(walk) }
        }
        walk(root)
        return found
    }

    /// With the keyboard up a block is only its one-line summary, so the composer keeps
    /// the room; a tap shows the draft.
    func testWithTheKeyboardUpABlockIsItsSummary() async throws {
        let earlier = await draft("B", "an earlier transcript's draft", in: "P")
        earlier.images = [ImagePayload(data: "aGVsbG8=", media_type: "image/png")]
        await earlier.saveNow()
        let previous = Self.automation?.get() ?? 0
        Self.automation?.set(1)
        defer { Self.automation?.set(previous) }
        let scene = try XCTUnwrap(UIApplication.shared.connectedScenes.compactMap { $0 as? UIWindowScene }.first)
        let window = UIWindow(windowScene: scene)
        window.frame = CGRect(x: 0, y: 0, width: 390, height: 800)
        let host = UIHostingController(rootView: VStack(spacing: 0) {
            Color.clear
            OtherDrafts(drafts: ComposerDraft.others(in: "P", excluding: "A"), maxHeight: 600, collapsed: true)
            Text("composer").frame(maxWidth: .infinity, minHeight: 44).accessibilityIdentifier("composer")
        }
        .environment(TranscriptRowState()))
        window.rootViewController = host
        window.isHidden = false
        defer { window.isHidden = true }
        RunLoop.main.run(until: Date().addingTimeInterval(0.6))
        var found = elements(host.view)
        let summary = try XCTUnwrap(found.first { $0.identifier == "otherDraft.summary" }, found.map(\.label).description)
        XCTAssertEqual(summary.label, "Unsent draft · 1 image")
        XCTAssertFalse(found.map(\.label).contains("an earlier transcript's draft"), "only the summary")
        // It takes its summary row's height and no more: the composer follows it at once.
        let composer = try XCTUnwrap(found.first { $0.identifier == "composer" })
        let gap = composer.object.accessibilityFrame.minY - summary.object.accessibilityFrame.minY
        XCTAssertGreaterThan(gap, 30, "the summary has height")
        XCTAssertLessThan(gap, 70, "a summary row and its padding, not the draft's height: \(gap)")
        XCTAssertTrue(summary.object.accessibilityActivate())
        RunLoop.main.run(until: Date().addingTimeInterval(0.4))
        found = elements(host.view)
        XCTAssertTrue(found.map(\.label).contains("an earlier transcript's draft"), "a tap shows it")
        XCTAssertFalse(found.contains { $0.identifier == "otherDraft.summary" })
    }

    /// With the keyboard up and more than one thing to show, the block is one 44 pt row
    /// naming them all; a tap shows them.
    func testWithTheKeyboardUpSeveralAreOneRow() async throws {
        _ = await draft("B", "an earlier transcript's draft", in: "P")
        _ = await draft("C", "another earlier draft", in: "P")
        let previous = Self.automation?.get() ?? 0
        Self.automation?.set(1)
        defer { Self.automation?.set(previous) }
        let scene = try XCTUnwrap(UIApplication.shared.connectedScenes.compactMap { $0 as? UIWindowScene }.first)
        let window = UIWindow(windowScene: scene)
        window.frame = CGRect(x: 0, y: 0, width: 390, height: 800)
        let host = UIHostingController(rootView: VStack(spacing: 0) {
            Color.clear
            OtherDrafts(drafts: ComposerDraft.others(in: "P", excluding: "A"), maxHeight: 600, collapsed: true)
            Text("composer").frame(maxWidth: .infinity, minHeight: 44).accessibilityIdentifier("composer")
        }
        .environment(TranscriptRowState()))
        window.rootViewController = host
        window.isHidden = false
        defer { window.isHidden = true }
        RunLoop.main.run(until: Date().addingTimeInterval(0.6))
        var found = elements(host.view)
        let summaries = found.filter { $0.identifier == "otherDraft.summary" }
        XCTAssertEqual(summaries.map(\.label), ["2 other drafts"], "one row for both")
        let composer = try XCTUnwrap(found.first { $0.identifier == "composer" })
        let gap = composer.object.accessibilityFrame.minY - summaries[0].object.accessibilityFrame.minY
        XCTAssertLessThan(gap, 60, "one 44 pt row, not two (88 pt and more): \(gap)")
        XCTAssertTrue(summaries[0].object.accessibilityActivate())
        RunLoop.main.run(until: Date().addingTimeInterval(0.4))
        found = elements(host.view)
        XCTAssertTrue(found.map(\.label).contains("an earlier transcript's draft"), "a tap shows them")
        XCTAssertTrue(found.map(\.label).contains("another earlier draft"))
    }

    func testTheCombinedSummaryCountsEachKind() {
        XCTAssertEqual(OtherDrafts.combinedSummary([.unreadable(2)]), "2 queues unreadable")
    }
}
