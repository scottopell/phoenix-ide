import SwiftUI
import XCTest

@testable import PhoenixMobile

/// A user message is read by paragraph. Each paragraph is its own text and
/// its own element, after the sender header; the bubble is drawn as one text of the whole
/// message would draw it, and lays out in a fraction of that text's time.
@MainActor
final class UserMessageParagraphTests: XCTestCase {
    private static let automation: (get: @convention(c) () -> Int32, set: @convention(c) (Int32) -> Void)? = {
        guard let library = dlopen("/usr/lib/libAccessibility.dylib", RTLD_NOW),
              let get = dlsym(library, "_AXSAutomationEnabled"),
              let set = dlsym(library, "_AXSSetAutomationEnabled")
        else { return nil }
        return (
            unsafeBitCast(get, to: (@convention(c) () -> Int32).self),
            unsafeBitCast(set, to: (@convention(c) (Int32) -> Void).self))
    }()

    private var window: UIWindow!

    override func setUp() async throws {
        let scene = try XCTUnwrap(UIApplication.shared.connectedScenes.compactMap { $0 as? UIWindowScene }.first)
        window = UIWindow(windowScene: scene)
        window.frame = CGRect(x: 0, y: 0, width: 390, height: 800)
        window.rootViewController = UIViewController()
        window.isHidden = false
    }

    override func tearDown() async throws {
        window.isHidden = true
        window = nil
    }

    private static let words = ["phoenix", "runtime", "state", "message", "stream", "context", "render", "profile",
                                "deterministic", "fixture", "markdown", "token", "conversation", "agent", "tool"]

    private static func message(words count: Int, paragraphs: Int, salt: Int) -> String {
        let per = count / paragraphs
        return (0..<paragraphs).map { p in
            "salt\(salt)p\(p) " + (0..<per).map { words[($0 + p + salt) % words.count] }.joined(separator: " ") + "."
        }.joined(separator: "\n\n")
    }

    /// The bubble as one text of the whole message, as it was drawn before.
    private struct OneText: View {
        let text: String
        var body: some View {
            HStack {
                Spacer(minLength: 40)
                VStack(alignment: .trailing, spacing: 4) {
                    InputOriginHeader(origin: .userApi)
                    Text(text)
                        .font(.body)
                        .padding(10)
                        .background(Color.accentColor)
                        .foregroundStyle(Color.white)
                        .clipShape(RoundedRectangle(cornerRadius: 12))
                }
            }
        }
    }

    private func bubble(_ text: String) -> AnyView {
        AnyView(UserMessageView(content: .object(["text": .string(text)]), origin: .userApi).environment(TranscriptRowState()))
    }

    private func host(_ view: AnyView) -> UIHostingController<AnyView> {
        let host = UIHostingController(rootView: view)
        host.safeAreaRegions = []
        window.rootViewController?.addChild(host)
        window.rootViewController?.view.addSubview(host.view)
        return host
    }

    private func remove(_ host: UIHostingController<AnyView>) {
        host.view.removeFromSuperview()
        host.removeFromParent()
    }

    private func height(_ view: AnyView) -> CGFloat {
        let host = host(view)
        defer { remove(host) }
        return host.sizeThatFits(in: CGSize(width: 366, height: CGFloat.greatestFiniteMagnitude)).height
    }

    /// First layout and draw, in milliseconds.
    private func firstLayout(_ view: AnyView) -> Double {
        func display(_ layer: CALayer) {
            layer.displayIfNeeded()
            for sublayer in layer.sublayers ?? [] { display(sublayer) }
        }
        let start = CACurrentMediaTime()
        let host = host(view)
        let size = host.sizeThatFits(in: CGSize(width: 366, height: CGFloat.greatestFiniteMagnitude))
        host.view.frame = CGRect(x: 0, y: 0, width: 366, height: min(size.height, 1600))
        host.view.layoutIfNeeded()
        display(host.view.layer)
        CATransaction.flush()
        let ms = (CACurrentMediaTime() - start) * 1000
        remove(host)
        return ms
    }

    func testAMessageIsSplitAtBlankLinesOnly() {
        XCTAssertEqual(UserMessageView.paragraphs("One.\n\nTwo,\nstill two.\n\nThree."), ["One.", "Two,\nstill two.", "Three."])
        XCTAssertEqual(UserMessageView.paragraphs("Pasted with no blank line\nat all."), ["Pasted with no blank line\nat all."])
        XCTAssertEqual(UserMessageView.paragraphs("First.\r\n\r\nSecond,\r\nstill second."), ["First.", "Second,\nstill second."], "CRLF line ends")
        XCTAssertEqual(UserMessageView.paragraphs("One.\n \nStill one."), ["One.\n \nStill one."], "a line of spaces is not a blank line")
    }

    /// VoiceOver finds the sender, then each paragraph in order; the message's identifier
    /// is on its first paragraph only.
    func testEachParagraphIsAnElementInReadingOrder() throws {
        let previous = Self.automation?.get() ?? 0
        Self.automation?.set(1)
        defer { Self.automation?.set(previous) }
        let host = host(bubble("First paragraph.\n\nSecond, with\na line break.\n\nThird."))
        defer { remove(host) }
        host.view.frame = CGRect(x: 0, y: 0, width: 366, height: 600)
        host.view.layoutIfNeeded()
        RunLoop.main.run(until: Date().addingTimeInterval(0.2))
        var found: [(label: String, identifier: String)] = []
        func walk(_ object: NSObject) {
            if object.isAccessibilityElement {
                let identifier = object.responds(to: NSSelectorFromString("accessibilityIdentifier"))
                    ? (object.value(forKey: "accessibilityIdentifier") as? String ?? "") : ""
                found.append((object.accessibilityLabel ?? "", identifier))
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
        walk(host.view)
        XCTAssertEqual(found.map(\.label), ["User API", "First paragraph.", "Second, with\na line break.", "Third."])
        XCTAssertEqual(found.map(\.identifier).filter { $0 == "message.user" }.count, 1)
        XCTAssertEqual(found.first { $0.identifier == "message.user" }?.label, "First paragraph.")
    }

    /// Drawn as one text of the whole message draws it: the same height, blank lines and
    /// all, at sizes whose font leading is positive, zero and negative, and in bold.
    func testTheBubbleIsAsTallAsOneTextOfTheMessage() {
        let text = Self.message(words: 420, paragraphs: 6, salt: 7)
        let crlf = text.replacingOccurrences(of: "\n", with: "\r\n")
        XCTAssertEqual(height(bubble(crlf)), height(AnyView(OneText(text: crlf))), accuracy: 1, "CRLF line ends")
        for size in [DynamicTypeSize.xSmall, .large, .xxxLarge, .accessibility3, .accessibility5] {
            for weight in [LegibilityWeight.regular, .bold] {
                let sized = { (view: AnyView) in
                    AnyView(view.environment(\.dynamicTypeSize, size).environment(\.legibilityWeight, weight))
                }
                XCTAssertEqual(height(sized(bubble(text))), height(sized(AnyView(OneText(text: text)))), accuracy: 1,
                               "\(size), \(weight)")
            }
        }
    }

    /// A long message of many paragraphs lays out in well under the time of one text of it
    /// (about a quarter, measured in an optimized build).
    func testALongMessageLaysOutFasterThanOneText() {
        func median(_ make: (Int) -> AnyView) -> Double {
            _ = firstLayout(make(900_001))
            let samples = (0..<5).map { firstLayout(make(Int.random(in: 1...10_000_000) + $0)) }
            return samples.sorted()[2]
        }
        let paragraphs = median { self.bubble(Self.message(words: 12_000, paragraphs: 160, salt: $0)) }
        let one = median { AnyView(OneText(text: Self.message(words: 12_000, paragraphs: 160, salt: $0))) }
        XCTAssertLessThan(paragraphs, one * 0.6, "\(paragraphs) ms against \(one) ms")
    }
}
