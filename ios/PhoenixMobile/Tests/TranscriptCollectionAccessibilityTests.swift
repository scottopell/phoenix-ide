import SwiftUI
import XCTest

@testable import PhoenixMobile

/// The collection transcript's rows (ADR-370) are accessibility elements where they are
/// drawn, with their text: in the controller alone and inside SwiftUI, as the app hosts it.
@MainActor
final class TranscriptCollectionAccessibilityTests: XCTestCase {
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

    private static func message(_ index: Int) -> Message {
        try! JSONDecoder().decode(Message.self, from: Data(
            #"{"message_id":"a\#(index)","sequence_id":\#(index + 1),"message_type":"agent","content":[{"type":"text","text":"Message \#(index), long enough that it takes up more than a single line of the screen."}]}"#.utf8))
    }

    private func host(_ controller: UIViewController) throws {
        let scene = try XCTUnwrap(UIApplication.shared.connectedScenes.compactMap { $0 as? UIWindowScene }.first)
        let window = UIWindow(windowScene: scene)
        window.frame = CGRect(x: 0, y: 0, width: 390, height: 700)
        window.rootViewController = controller
        window.isHidden = false
        self.window = window
        controller.view.layoutIfNeeded()
        RunLoop.main.run(until: Date().addingTimeInterval(1))
    }

    /// Every accessibility element under `root`, as an assistive client finds them: a
    /// container's own list when it gives one, even an empty one, and a plain view's
    /// subviews otherwise.
    private var emptyContainers: [String] = []

    private func elements(_ root: NSObject) -> [NSObject] {
        var result: [NSObject] = []
        func walk(_ object: NSObject, _ depth: Int) {
            guard depth < 40 else { return }
            if let view = object as? UIView, view.isHidden || view.alpha == 0 { return }
            if object.isAccessibilityElement { result.append(object); return }
            let children: [Any]
            if let list = object.accessibilityElements {
                if list.isEmpty, emptyContainers.count < 12 { emptyContainers.append("\(type(of: object))") }
                children = list
            } else if object.accessibilityElementCount() != NSNotFound, object.accessibilityElementCount() > 0 {
                children = (0..<object.accessibilityElementCount()).compactMap { object.accessibilityElement(at: $0) }
            } else if let view = object as? UIView {
                children = view.subviews
            } else {
                children = []
            }
            for child in children { if let child = child as? NSObject { walk(child, depth + 1) } }
        }
        walk(root, 0)
        if !emptyContainers.isEmpty { print("empty containers: \(emptyContainers)") }
        return result
    }

    private func describe(_ found: [NSObject]) -> String {
        found.suffix(8).map { element in
            "\(type(of: element)) label '\((element.accessibilityLabel ?? "-").prefix(16))' value '\((element.accessibilityValue ?? "-").prefix(16))' "
                + "children \(element.accessibilityElements?.count ?? element.accessibilityElementCount()) \(element.accessibilityFrame.integral)"
        }.joined(separator: "; ")
    }

    private func check(_ collection: UICollectionView, _ name: String) {
        turnMainRunLoop { elements(collection).contains { ($0.accessibilityValue ?? $0.accessibilityLabel ?? "").hasPrefix("Message 29") } }
        let found = elements(collection)
        print("\(name) detail: " + describe(found))
        let texts = found.filter { ($0.accessibilityValue ?? $0.accessibilityLabel ?? "").hasPrefix("Message 29") }
        print("\(name): \(found.count) elements, last message as \(texts.count): "
              + found.suffix(6).map { "\(type(of: $0)) '\(($0.accessibilityValue ?? $0.accessibilityLabel ?? "").prefix(20))' \($0.accessibilityFrame.integral)" }.joined(separator: "; "))
        XCTAssertFalse(texts.isEmpty, "\(name): the last message's text is an element")
        let onScreen = collection.convert(collection.bounds, to: nil)
        for element in texts {
            XCTAssertTrue(onScreen.intersects(element.accessibilityFrame), "\(name): framed where it is drawn: \(element.accessibilityFrame) in \(onScreen)")
        }
    }

    func testRowsAreElementsInTheControllerAlone() throws {
        let controller = TranscriptCollectionController()
        try host(controller)
        controller.update(messages: (0..<30).map(Self.message), toolIndex: [:], streamingText: "", streamingRequestId: nil, environment: TranscriptRowEnvironment(values: EnvironmentValues(), model: nil))
        check(controller.collectionView, "controller")
    }

    func testRowsAreElementsInsideSwiftUI() throws {
        let messages = (0..<30).map(Self.message)
        let controller = UIHostingController(rootView: VStack(spacing: 0) {
            Color.clear.frame(height: 100)
            CollectionTranscript(messages: messages, toolIndex: [:], streamingText: "")
                .frame(height: 320)
            Color.clear
        })
        try host(controller)
        func all(_ view: UIView) -> [UIView] { [view] + view.subviews.flatMap { all($0) } }
        let collection = try XCTUnwrap(all(controller.view).compactMap { $0 as? UICollectionView }.first)
        check(collection, "inside SwiftUI")
    }

    /// Task 43012: the earlier contexts' rows speak as VoiceOver reads them: the load row
    /// as a button naming the context it loads, each boundary as a heading with its number
    /// and title.
    func testEarlierContextRowsSpeakTheirNumbersAsHeadings() throws {
        func segment(_ ordinal: Int, _ row: String) -> ProductConversationSegment {
            ProductConversationSegment(
                segment_ordinal: Int64(ordinal), transcript_row_id: row, slug: row, title: "Title \(row)",
                messages: [Self.message(100 + ordinal)], handoff: nil)
        }
        let controller = TranscriptCollectionController()
        try host(controller)
        controller.update(
            messages: (0..<2).map(Self.message), toolIndex: [:], streamingText: "", streamingRequestId: nil,
            environment: TranscriptRowEnvironment(values: EnvironmentValues(), model: nil),
            earlier: EarlierContexts(
                segments: [segment(0, "first"), segment(1, "second")], exist: true, loaded: 1, currentRowId: "live"))
        let collection = controller.collectionView!
        collection.contentOffset.y = -collection.adjustedContentInset.top
        func found() -> [NSObject] { elements(collection) }
        turnMainRunLoop { found().contains { $0.accessibilityLabel == "Context 2 of 3, Title second" } }
        let all = found()
        let headings = all.filter { $0.accessibilityTraits.contains(.header) }.compactMap(\.accessibilityLabel)
        XCTAssertEqual(headings, ["Context 2 of 3, Title second", "Context 3 of 3, this context"], describe(all))
        let load = all.first { ($0.accessibilityLabel ?? "").hasPrefix("Load context") }
        XCTAssertEqual(load?.accessibilityLabel, "Load context 1 of 3")
        XCTAssertTrue(load?.accessibilityTraits.contains(.button) ?? false, "the load row is a button")
    }

    /// A row drawn before the call it answers is in the tool index is drawn again once it
    /// is: the tool's own card, not the generic one.
    func testARowFollowsTheToolIndexItWasDrawnWith() throws {
        let messages = FixtureScenario.terminalMessages
        let controller = TranscriptCollectionController()
        try host(controller)
        let environment = TranscriptRowEnvironment(values: EnvironmentValues(), model: nil)
        controller.update(messages: messages, toolIndex: [:], streamingText: "", streamingRequestId: nil, environment: environment)
        turnMainRunLoop { !elements(controller.collectionView).isEmpty }
        controller.update(
            messages: messages, toolIndex: FixtureScenario.terminalToolIndex, streamingText: "",
            streamingRequestId: nil, environment: environment)
        func speaks() -> [String] {
            elements(controller.collectionView).map { ($0.accessibilityLabel ?? "") + " " + ($0.accessibilityValue ?? "") }
        }
        turnMainRunLoop { speaks().contains { $0.hasPrefix("$ ") } && !speaks().contains { $0.hasPrefix("tool result, {") } }
        let spoken = speaks()
        print("spoken rows: \(spoken)")
        XCTAssertTrue(spoken.contains { $0.hasPrefix("$ ") }, "terminal cards are drawn: \(spoken)")
        XCTAssertFalse(spoken.contains { $0.hasPrefix("tool result, {") }, "no terminal result is left as raw JSON: \(spoken)")
    }

    /// Task 43012: an earlier context's tool results are drawn by their own tools' cards,
    /// from that context's calls, though the live context's tool index has none of them.
    func testAnEarlierContextsToolResultsGetTheirCards() throws {
        let segment = ProductConversationSegment(
            segment_ordinal: 0, transcript_row_id: "first", slug: nil, title: "Terminal work",
            messages: FixtureScenario.terminalMessages, handoff: nil)
        let controller = TranscriptCollectionController()
        try host(controller)
        controller.update(
            messages: (0..<2).map(Self.message), toolIndex: [:], streamingText: "", streamingRequestId: nil,
            environment: TranscriptRowEnvironment(values: EnvironmentValues(), model: nil),
            earlier: EarlierContexts(segments: [segment], exist: true, loaded: 1, currentRowId: "live"))
        let collection = controller.collectionView!
        collection.contentOffset.y = -collection.adjustedContentInset.top
        func speaks() -> [String] {
            elements(collection).map { ($0.accessibilityLabel ?? "") + " " + ($0.accessibilityValue ?? "") }
        }
        turnMainRunLoop { speaks().contains { $0.hasPrefix("$ ") } }
        let spoken = speaks()
        XCTAssertTrue(spoken.contains { $0.hasPrefix("$ ") }, "terminal cards are drawn: \(spoken)")
        XCTAssertFalse(spoken.contains { $0.hasPrefix("tool result, {") }, "no result is left as raw JSON: \(spoken)")
    }

    /// Compact tool activity turned on with an earlier context shown: its agent turn is
    /// drawn again as a turn, with its tool chips, though the unit keeps its first id.
    func testAnEarlierContextFollowsCompactToolActivity() throws {
        let segment = ProductConversationSegment(
            segment_ordinal: 0, transcript_row_id: "first", slug: nil, title: "Turns",
            messages: FixtureScenario.agentTurnMessages, handoff: nil)
        let controller = TranscriptCollectionController()
        try host(controller)
        func update(compact: Bool) {
            controller.update(
                messages: (0..<2).map(Self.message), toolIndex: [:], streamingText: "", streamingRequestId: nil,
                environment: TranscriptRowEnvironment(values: EnvironmentValues(), model: nil), compact: compact,
                earlier: EarlierContexts(segments: [segment], exist: true, loaded: 1, currentRowId: "live"))
        }
        func chips() -> Int {
            let collection = controller.collectionView!
            collection.contentOffset.y = -collection.adjustedContentInset.top
            return elements(collection).filter {
                ($0.value(forKey: "accessibilityIdentifier") as? String)?.hasPrefix("transcript.toolChip") == true
                    || ($0.value(forKey: "accessibilityIdentifier") as? String) == "transcript.bashChip"
            }.count
        }
        update(compact: false)
        turnMainRunLoop(atMost: 60) { false }
        XCTAssertEqual(chips(), 0, "not compact: each tool call is its own row")
        update(compact: true)
        XCTAssertTrue(turnMainRunLoop { chips() > 0 }, "compact: the turn draws its tool chips")
    }

    /// After the transcript is scrolled far and back, its cells are reused for other rows:
    /// each row's text is still an element, and only for rows in view.
    func testAReusedCellSpeaksTheRowItShows() throws {
        let controller = TranscriptCollectionController()
        try host(controller)
        controller.update(messages: (0..<80).map(Self.message), toolIndex: [:], streamingText: "", streamingRequestId: nil,
                          environment: TranscriptRowEnvironment(values: EnvironmentValues(), model: nil))
        RunLoop.main.run(until: Date().addingTimeInterval(0.8))
        let view = controller.collectionView!
        controller.scrollViewWillBeginDragging(view)
        for _ in 0..<10 {
            view.contentOffset.y = max(0, view.contentOffset.y - 500)
            RunLoop.main.run(until: Date().addingTimeInterval(0.1))
        }
        for _ in 0..<4 {
            view.contentOffset.y += 400
            RunLoop.main.run(until: Date().addingTimeInterval(0.1))
        }
        func spokenRows() -> [Int] {
            elements(view).compactMap { $0.accessibilityValue }.filter { $0.hasPrefix("Message ") }
                .compactMap { Int($0.dropFirst("Message ".count).prefix { $0.isNumber }) }
        }
        turnMainRunLoop { Set(spokenRows()) == Set(view.indexPathsForVisibleItems.map(\.item)) && !spokenRows().isEmpty }
        let shown = Set(view.indexPathsForVisibleItems.map(\.item))
        let rows = spokenRows()
        print("shown \(shown.sorted()), spoken \(rows)")
        XCTAssertFalse(rows.isEmpty, "rows in view are spoken")
        XCTAssertEqual(Set(rows), shown, "each row in view is spoken, and no other")
    }

    /// Every container an assistive client passes through under `root`.
    private func allContainers(_ root: NSObject) -> [NSObject] {
        var result: [NSObject] = []
        func walk(_ object: NSObject, _ depth: Int) {
            guard depth < 40 else { return }
            if let view = object as? UIView, view.isHidden || view.alpha == 0 { return }
            result.append(object)
            if object.isAccessibilityElement { return }
            let children: [Any]
            if let list = object.accessibilityElements {
                children = list
            } else if object.accessibilityElementCount() != NSNotFound, object.accessibilityElementCount() > 0 {
                children = (0..<object.accessibilityElementCount()).compactMap { object.accessibilityElement(at: $0) }
            } else if let view = object as? UIView {
                children = view.subviews
            } else {
                children = []
            }
            for child in children { if let child = child as? NSObject { walk(child, depth + 1) } }
        }
        walk(root, 0)
        return result
    }
}
