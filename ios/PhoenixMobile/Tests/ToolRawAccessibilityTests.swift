import SwiftUI
import XCTest

@testable import PhoenixMobile

/// VoiceOver reaches a card's raw call or result through custom actions.
@MainActor
final class ToolRawAccessibilityTests: XCTestCase {
    private var window: UIWindow?

    /// SwiftUI builds no accessibility elements in a process that nothing inspects:
    /// on, as for an assistive client, while each test runs.
    private static let automation: (get: @convention(c) () -> Int32, set: @convention(c) (Int32) -> Void)? = {
        guard let library = dlopen("/usr/lib/libAccessibility.dylib", RTLD_NOW),
              let get = dlsym(library, "_AXSAutomationEnabled"),
              let set = dlsym(library, "_AXSSetAutomationEnabled")
        else { return nil }
        return (
            unsafeBitCast(get, to: (@convention(c) () -> Int32).self),
            unsafeBitCast(set, to: (@convention(c) (Int32) -> Void).self))
    }()
    private var previousAutomation: Int32 = 0

    override func setUp() async throws {
        previousAutomation = Self.automation?.get() ?? 0
        Self.automation?.set(1)
    }

    override func tearDown() async throws {
        window?.isHidden = true
        window = nil
        Self.automation?.set(previousAutomation)
    }

    /// The names of the custom actions on each accessibility element drawn for `root`.
    private func actions(_ root: some View) throws -> [[String]] {
        let scene = try XCTUnwrap(UIApplication.shared.connectedScenes.compactMap { $0 as? UIWindowScene }.first)
        let window = UIWindow(windowScene: scene)
        window.frame = CGRect(x: 0, y: 0, width: 390, height: 800)
        window.rootViewController = UIHostingController(rootView: root.frame(width: 360).environment(TranscriptRowState()))
        window.isHidden = false
        self.window = window
        func elements(_ object: NSObject) -> [NSObject] {
            let children = (object as? UIView)?.subviews ?? []
            var own = (object.accessibilityElements as? [NSObject]) ?? []
            let count = object.accessibilityElementCount()
            if own.isEmpty, count != NSNotFound, count > 0 {
                own = (0..<count).compactMap { object.accessibilityElement(at: $0) as? NSObject }
            }
            return [object] + (own + children).flatMap { elements($0) }
        }
        var found: [[String]] = []
        for _ in 0..<20 {
            RunLoop.main.run(until: Date().addingTimeInterval(0.1))
            found = elements(window).filter(\.isAccessibilityElement).map { ($0.accessibilityCustomActions ?? []).map(\.name) }
            if found.contains(where: { $0.contains("Show raw") }) { break }
        }
        return found
    }

    func testACallOfItsOwnOffersItsRawToVoiceOver() throws {
        let block = JSONValue.object([
            "type": .string("tool_use"), "id": .string("t"), "name": .string("think"),
            "input": .object(["thoughts": .string("Weighing the options.")]),
        ])
        let found = try actions(ToolUseBlockView(block: block))
        XCTAssertTrue(found.contains { $0.contains("Show raw") && $0.contains("Copy raw") }, "\(found)")
        XCTAssertTrue(found.allSatisfy { Set($0).count == $0.count }, "no action twice on one element: \(found)")
    }

    func testAResultOfItsOwnOffersItsRawToVoiceOver() throws {
        let screen = try XCTUnwrap(FixtureScenario.scenario(for: .terminal).screen)
        let message = try XCTUnwrap(screen.messages.last { message in
            guard message.message_type == "tool" else { return false }
            let toolUse = message.content["tool_use_id"]?.stringValue.flatMap { screen.toolIndex[$0] }
            if case .own = ToolResultMessageView.drawing(content: message.content, toolUse: toolUse, displayData: message.display_data) { return true }
            return false
        })
        let toolUse = message.content["tool_use_id"]?.stringValue.flatMap { screen.toolIndex[$0] }
        let found = try actions(ToolResultMessageView(content: message.content, toolUse: toolUse, displayData: message.display_data))
        XCTAssertTrue(found.contains { $0.contains("Show raw") && $0.contains("Copy raw") }, "\(found)")
        XCTAssertTrue(found.allSatisfy { Set($0).count == $0.count }, "no action twice on one element: \(found)")
    }

    func testTheGenericCardOffersNoRaw() throws {
        let block = JSONValue.object([
            "type": .string("tool_use"), "id": .string("t"), "name": .string("github__create_issue"),
            "input": .object(["title": .string("x")]),
        ])
        let found = try actions(ToolUseBlockView(block: block))
        XCTAssertFalse(found.contains { $0.contains("Show raw") }, "\(found)")
    }
}
