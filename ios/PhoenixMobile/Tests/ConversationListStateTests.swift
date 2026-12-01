#if DEBUG
import SwiftUI
import XCTest
@testable import PhoenixMobile

@MainActor
final class ConversationListStateTests: XCTestCase {
    private func resolve(
        _ mode: String?, _ type: String? = nil, requires: Bool = false
    ) -> ConversationListState {
        .resolve(presentationMode: mode, requiresAction: requires, stateType: type)
    }

    // MARK: - Mapping

    func testRequiredActionWinsOverEveryMode() {
        for mode in [nil, "", "idle", "working", "needs_action", "error", "done", "future"] {
            XCTAssertEqual(resolve(mode, "idle", requires: true), .needsYou, mode ?? "nil")
        }
    }

    func testPresentModeDecidesAndNeverFallsBackToState() {
        let modes: [(String, ConversationListState)] = [
            ("idle", .idle), ("working", .working), ("needs_action", .needsYou),
            ("error", .error), ("done", .done), ("future_mode", .unknown),
        ]
        for (mode, expected) in modes {
            for type in [nil, "idle", "error", "tool_executing", "terminal"] {
                XCTAssertEqual(resolve(mode, type), expected, "\(mode) / \(type ?? "nil")")
            }
        }
    }

    func testMissingModeMirrorsServerPresentationMode() {
        let types: [ConversationListState: [String]] = [
            .idle: ["idle"],
            .error: ["error", "creation_failed", "recoverable_continuation_failure"],
            .needsYou: ["awaiting_task_approval", "awaiting_user_response", "context_exhausted"],
            .done: ["creation_cancelled", "handed_off", "terminal", "completed", "failed"],
            .working: [
                "provisioning", "awaiting_llm", "llm_requesting", "seeded_llm_requesting",
                "server_overload_retrying", "tool_executing", "cancelling", "cancelling_tool",
                "awaiting_sub_agents", "cancelling_sub_agents", "awaiting_recovery",
                "awaiting_continuation",
            ],
            .unknown: ["made_up_state", ""],
        ]
        for (expected, names) in types {
            for name in names {
                XCTAssertEqual(resolve(nil, name), expected, name)
                XCTAssertEqual(resolve("", name), expected, name)
            }
        }
        XCTAssertEqual(resolve(nil, nil), .unknown)
    }

    func testContextExhaustedFollowsModeAndOtherwiseNeedsYou() {
        XCTAssertEqual(resolve("needs_action", "context_exhausted"), .needsYou)
        XCTAssertEqual(resolve("done", "context_exhausted"), .done)
        XCTAssertEqual(resolve(nil, "context_exhausted"), .needsYou)
    }

    // MARK: - Row label

    private let pr = ProductConversationPr(
        number: 7, title: "t", url: "u", display_state: .merged, base: "b", head: "h",
        feedback_status: .approved)

    func testRowLabelOrderIsStateTitleUnreadPullRequest() {
        XCTAssertEqual(
            ConversationRow.accessibilityLabel(
                state: .needsYou, title: "Fix it", unread: .newActivity, pr: pr),
            "Needs you, Fix it, New activity, PR 7, merged, feedback approved")
        XCTAssertEqual(
            ConversationRow.accessibilityLabel(
                state: .unknown, title: "Ember", unread: nil, pr: nil),
            "State unknown, Ember")
        XCTAssertEqual(
            ConversationListState.allCases.map(\.words),
            ["Working", "Needs you", "Error", "Idle", "Done", "State unknown"])
    }

    func testPullRequestBadgeStaysVisibleAtLargestSizeOnNarrowScreen() throws {
        let row = try XCTUnwrap(FixtureListRow.all.first { $0.cachedPr != nil })
        func render(_ pr: ProductConversationPr?) throws -> Bitmap {
            try Bitmap(
                ConversationRow(conversation: row.conversation, cachedPr: pr)
                    .frame(width: 320)
                    .frame(minHeight: 200, alignment: .top)
                    .environment(\.dynamicTypeSize, .accessibility5)
                    .background(.white),
                scale: 1)
        }
        let without = try render(nil), with = try render(row.cachedPr)
        XCTAssertEqual(with.width, 320)
        let purple = { (b: Bitmap) in
            (0..<b.width * b.height).filter { b.isPurple($0) }
        }
        XCTAssertTrue(purple(without).isEmpty)
        let badge = purple(with)
        XCTAssertGreaterThan(badge.count, 50)
        XCTAssertLessThan(try XCTUnwrap(badge.map { $0 % with.width }.max()), with.width - 1)
    }

    func testAClosedRowLooksReadWhateverItsReadState() throws {
        func render(archived: Bool?, _ state: ProductConversationReadState) throws -> [UInt8] {
            var conversation = try XCTUnwrap(FixtureListRow.all.first).conversation
            conversation.archived = archived
            return try Bitmap(
                ConversationRow(conversation: conversation, readState: state)
                    .frame(width: 320)
                    .background(.white),
                scale: 2).bytes
        }
        for state in [ProductConversationReadState.unread(.newActivity), .unread(.marked)] {
            XCTAssertEqual(try render(archived: true, state), try render(archived: true, .read))
            XCTAssertNotEqual(try render(archived: false, state), try render(archived: false, .read))
            XCTAssertNotEqual(try render(archived: nil, state), try render(archived: nil, .read))
        }
    }

    func testOnlyAClosedConversationCannotBeUnread() throws {
        var conversation = try XCTUnwrap(FixtureListRow.all.first).conversation
        for (archived, expected) in [(true, false), (false, true), (nil, true)] as [(Bool?, Bool)] {
            conversation.archived = archived
            XCTAssertEqual(conversation.canBeUnread, expected)
        }
    }

    func testAClosedRowIsNotSpokenAsUnread() throws {
        func spoken(archived: Bool?) throws -> String {
            var conversation = try XCTUnwrap(FixtureListRow.all.first { $0.id == "idle" }).conversation
            conversation.archived = archived
            return ConversationRow(conversation: conversation, readState: .unread(.newActivity)).spokenLabel
        }
        XCTAssertEqual(try spoken(archived: true), "Idle, Tidy the fixtures")
        XCTAssertEqual(try spoken(archived: false), "Idle, Tidy the fixtures, New activity")
        XCTAssertEqual(try spoken(archived: nil), "Idle, Tidy the fixtures, New activity")
    }

    func testAClosedRowHasNoReadSwipe() throws {
        func target(archived: Bool?) throws -> String? {
            var conversation = try XCTUnwrap(FixtureListRow.all.first { $0.id == "idle" }).conversation
            conversation.archived = archived
            return ConversationListView.readSwipeTarget(for: conversation)
        }
        XCTAssertNil(try target(archived: true))
        XCTAssertEqual(try target(archived: false), "pc-idle")
        XCTAssertEqual(try target(archived: nil), "pc-idle")
    }

    func testOnlyAnOpenConversationCanBeClosedFromItsRow() throws {
        func offers(
            archived: Bool?, _ action: ProductConversationCloseAction?, coordinator: Bool = false
        ) throws -> Bool {
            var conversation = try XCTUnwrap(FixtureListRow.all.first).conversation
            conversation.archived = archived
            conversation.product_close_action = action
            return ConversationListView.offersClose(for: conversation, isCoordinator: coordinator)
        }
        XCTAssertTrue(try offers(archived: false, .available))
        XCTAssertTrue(try offers(archived: nil, .available))
        XCTAssertFalse(try offers(archived: true, .available))
        XCTAssertFalse(try offers(archived: false, nil))
        XCTAssertFalse(try offers(archived: false, .available, coordinator: true))
    }

    // MARK: - Appearance

    func testEveryIndicatorHasADistinctSilhouette() throws {
        for size in [DynamicTypeSize.large, .accessibility5] {
            var masks: [(String, [Bool])] = []
            func add(_ name: String, _ view: some View) throws {
                let bitmap = try Bitmap(
                    view.foregroundStyle(.black)
                        .tint(.black)
                        .frame(width: 80, height: 80)
                        .background(.white)
                        .environment(\.dynamicTypeSize, size),
                    scale: 3)
                let mask = bitmap.darkMask
                XCTAssertTrue(mask.contains(true), "\(name) rendered nothing")
                masks.append((name, mask))
            }
            for state in ConversationListState.allCases {
                try add(state.rawValue, StateSymbol(state: state))
            }
            try add("unread", UnreadDot(reason: .newActivity))
            try add("marked", UnreadDot(reason: .marked))
            for i in masks.indices {
                for j in masks.indices where j > i {
                    let pairs = zip(masks[i].1, masks[j].1)
                    let both = pairs.filter { $0 && $1 }.count
                    let either = pairs.filter { $0 || $1 }.count
                    XCTAssertLessThanOrEqual(
                        Double(both) / Double(max(either, 1)), 0.70,
                        "\(masks[i].0) vs \(masks[j].0) at \(size)")
                }
            }
        }
    }

    func testEveryStateColorHasThreeToOneContrast() {
        for style in [UIUserInterfaceStyle.light, .dark] {
            let traits = UITraitCollection(userInterfaceStyle: style)
            let background = luminance(UIColor.systemBackground.resolvedColor(with: traits))
            for state in ConversationListState.allCases {
                let color = luminance(state.color.resolvedColor(with: traits))
                let ratio = (max(color, background) + 0.05) / (min(color, background) + 0.05)
                XCTAssertGreaterThanOrEqual(ratio, 3, "\(state) in style \(style.rawValue)")
            }
        }
    }

    private func luminance(_ color: UIColor) -> Double {
        var r: CGFloat = 0, g: CGFloat = 0, b: CGFloat = 0, a: CGFloat = 0
        color.getRed(&r, green: &g, blue: &b, alpha: &a)
        func linear(_ c: CGFloat) -> Double {
            c <= 0.03928 ? Double(c) / 12.92 : pow((Double(c) + 0.055) / 1.055, 2.4)
        }
        return 0.2126 * linear(r) + 0.7152 * linear(g) + 0.0722 * linear(b)
    }
}

/// RGBA pixels of a SwiftUI view rendered off screen.
@MainActor
struct Bitmap {
    let width: Int
    let height: Int
    let bytes: [UInt8]

    init(_ view: some View, scale: CGFloat) throws {
        let renderer = ImageRenderer(content: view)
        renderer.scale = scale
        let image = try XCTUnwrap(renderer.cgImage)
        width = image.width
        height = image.height
        var data = [UInt8](repeating: 255, count: image.width * image.height * 4)
        let drawn = data.withUnsafeMutableBytes { buffer -> Bool in
            guard let context = CGContext(
                data: buffer.baseAddress, width: image.width, height: image.height,
                bitsPerComponent: 8, bytesPerRow: image.width * 4,
                space: CGColorSpaceCreateDeviceRGB(),
                bitmapInfo: CGImageAlphaInfo.premultipliedLast.rawValue)
            else { return false }
            context.draw(image, in: CGRect(x: 0, y: 0, width: image.width, height: image.height))
            return true
        }
        XCTAssertTrue(drawn)
        bytes = data
    }

    var darkMask: [Bool] {
        (0..<width * height).map { bytes[$0 * 4] < 128 }
    }

    func isPurple(_ index: Int) -> Bool {
        let r = Int(bytes[index * 4]), g = Int(bytes[index * 4 + 1]), b = Int(bytes[index * 4 + 2])
        return b - g > 60 && r - g > 30
    }
}
#endif
