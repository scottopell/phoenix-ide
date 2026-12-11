import SwiftUI
import XCTest

@testable import PhoenixMobile

/// A conversation opened again costs what its first open did: popping its screen releases
/// the collection transcript (ADR-370) and the hosting controllers of its rows.
@MainActor
final class TranscriptReleaseTests: XCTestCase {
    private var window: UIWindow?
    private var model: AppModel!
    private var previousDirectory: URL!
    private var previousContainer: String?
    private var previousAutomation: Int32 = 0

    /// Accessibility on, as XCUITest has it: SwiftUI builds its elements only for a client.
    private static let automation: (get: @convention(c) () -> Int32, set: @convention(c) (Int32) -> Void)? = {
        guard let library = dlopen("/usr/lib/libAccessibility.dylib", RTLD_NOW),
              let get = dlsym(library, "_AXSAutomationEnabled"),
              let set = dlsym(library, "_AXSSetAutomationEnabled")
        else { return nil }
        return (
            unsafeBitCast(get, to: (@convention(c) () -> Int32).self),
            unsafeBitCast(set, to: (@convention(c) (Int32) -> Void).self))
    }()

    override func setUp() async throws {
        previousDirectory = DiskStore.baseDirectory
        DiskStore.baseDirectory = FileManager.default.temporaryDirectory
            .appendingPathComponent("phoenix-transcript-release-\(UUID().uuidString)")
        previousContainer = UserDefaults.standard.string(forKey: TranscriptContainer.key)
        UserDefaults.standard.set(TranscriptContainer.collection, forKey: TranscriptContainer.key)
        previousAutomation = Self.automation?.get() ?? 0
        Self.automation?.set(1)
        FixtureSeededCache.seed(count: 51)
        model = AppModel()
        model.installAPIForTesting(baseURL: try XCTUnwrap(URL(string: "https://127.0.0.1:1")))
    }

    override func tearDown() async throws {
        window?.isHidden = true
        window?.rootViewController = nil
        window = nil
        model?.backgrounded()
        model = nil
        DiskStore.baseDirectory = previousDirectory
        UserDefaults.standard.set(previousContainer, forKey: TranscriptContainer.key)
        Self.automation?.set(previousAutomation)
    }

    /// Asks for every accessibility element under `root`, as an assistive client walks them,
    /// so that SwiftUI and UIKit build them.
    private func walkElements(_ root: NSObject) {
        func walk(_ object: NSObject, _ depth: Int) {
            guard depth < 60 else { return }
            if let view = object as? UIView, view.isHidden || view.alpha == 0 { return }
            if object.isAccessibilityElement { _ = object.accessibilityLabel; return }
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
    }

    /// No navigation transition is running in the window.
    private func settled(_ window: UIWindow) -> Bool {
        func all(_ controller: UIViewController) -> [UIViewController] { [controller] + controller.children.flatMap(all) }
        return window.rootViewController.map(all)?.compactMap { $0 as? UINavigationController }
            .allSatisfy { $0.transitionCoordinator == nil } ?? true
    }

    /// Five opens and pops of the seeded conversation, each walked by an accessibility
    /// client while it is shown: each pop releases that open's transcript and its rows'
    /// hosting controllers.
    func testAPoppedConversationReleasesItsTranscript() throws {
        let screen = ReleaseScreen()
        let scene = try XCTUnwrap(UIApplication.shared.connectedScenes.compactMap { $0 as? UIWindowScene }.first)
        let window = UIWindow(windowScene: scene)
        window.rootViewController = UIHostingController(rootView: ReleaseHost(screen: screen, model: model))
        window.makeKeyAndVisible()
        self.window = window
        weak var previous: TranscriptCollectionController?
        for pass in 1...5 {
            screen.path = [FixtureSeededCache.conversationId]
            weak var released: TranscriptCollectionController?
            var hostings: [WeakBox] = []
            // What the test reads is autoreleased into its own frame: drained here, so that
            // only the app's references keep the transcript.
            try autoreleasepool {
                XCTAssertTrue(turnMainRunLoop(atMost: 6000) {
                    guard let current = TranscriptCollectionController.current, current !== previous,
                          let view = current.collectionView, view.window === window, view.numberOfSections > 0
                    else { return false }
                    return view.numberOfItems(inSection: 0) > 0 && !view.visibleCells.isEmpty && settled(window)
                }, "pass \(pass): the transcript is shown")
                for _ in 0..<3 { walkElements(window) }
                let controller = try XCTUnwrap(TranscriptCollectionController.current)
                released = controller
                hostings = controller.children.map { WeakBox($0) }
                previous = controller
            }
            XCTAssertFalse(hostings.isEmpty, "pass \(pass): the rows have hosting controllers")
            screen.path = []
            XCTAssertTrue(turnMainRunLoop(atMost: 6000) { released?.collectionView?.window == nil && settled(window) },
                          "pass \(pass): the transcript left the window")
            XCTAssertTrue(turnMainRunLoop(atMost: 6000) { released == nil && hostings.allSatisfy { $0.value == nil } },
                          "pass \(pass): the popped transcript is released: controller \(released == nil ? "released" : "alive"), hostings alive \(hostings.filter { $0.value != nil }.count) of \(hostings.count)")
        }
    }
}

private final class WeakBox {
    weak var value: AnyObject?
    init(_ value: AnyObject) { self.value = value }
}

@MainActor
@Observable
private final class ReleaseScreen {
    var path: [String] = []
}

private struct ReleaseHost: View {
    @Bindable var screen: ReleaseScreen
    let model: AppModel

    var body: some View {
        NavigationStack(path: $screen.path) {
            Text("list").navigationDestination(for: String.self) { row in
                if let session = model.session(for: row) { ConversationView(session: session).id(row) }
            }
        }
        .environment(model)
    }
}
