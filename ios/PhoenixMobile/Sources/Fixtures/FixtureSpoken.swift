#if DEBUG
import SwiftUI
import UIKit

/// What VoiceOver would stop at, read inside the app: a UI test's own tree also
/// lists elements that VoiceOver skips.
enum FixtureSpoken {
    static let flag = "-fixture-spoken"

    @MainActor
    static func labels() -> [String] {
        let windows = UIApplication.shared.connectedScenes
            .compactMap { $0 as? UIWindowScene }.flatMap(\.windows)
        var found: [String] = []
        var seen = Set<ObjectIdentifier>()
        func visit(_ object: NSObject) {
            guard seen.insert(ObjectIdentifier(object)).inserted,
                  !object.accessibilityElementsHidden else { return }
            if let view = object as? UIView, view.isHidden { return }
            if object.isAccessibilityElement {
                var stop = "\(object.accessibilityLabel ?? "")|\(object.accessibilityValue ?? "")"
                    .replacingOccurrences(of: "\n", with: "\u{23CE}")
                if object.accessibilityTraits.contains(.header) { stop += "|header" }
                if object.accessibilityTraits.contains(.link) { stop += "|link" }
                found.append(stop)
                return
            }
            if let elements = object.accessibilityElements {
                for case let element as NSObject in elements { visit(element) }
            } else {
                let count = object.accessibilityElementCount()
                if count > 0, count < 10_000 {
                    for index in 0..<count {
                        if let element = object.accessibilityElement(at: index) as? NSObject {
                            visit(element)
                        }
                    }
                }
            }
            if (object as? MarkdownTextView)?.ownsSpeech == true { return }
            if let view = object as? UIView {
                for subview in view.subviews { visit(subview) }
            }
        }
        for window in windows { visit(window) }
        return found
    }
}

/// Shows `FixtureSpoken.labels()` to a UI test, beside a row whose marker is a
/// text that is only hidden, as a control for what each way of looking finds.
struct FixtureSpokenPanel: View {
    @State private var spoken = ""

    static let samples = """
        - [only](https://x.y/a)
        - [x] [done](https://x.y/b)
        - [ ] open
        - part [linked](https://x.y/c) text
        - hard  \n  break

        3. [third](https://x.y/d)

        > [quoted](https://x.y/e)

        ## Plain

        ## Go [here](https://x.y/f)

        - ***

        | Name | Link |
        |---|---|
        | a | [cell](https://x.y/g) |
        | b | go [there](https://x.y/h) now |

        - | H |
          |---|
          | v |

        <details><summary>Summary of it</summary>

        not shown

        </details>

        <details open><summary>See [that](https://x.y/i) first</summary>

        shown

        </details>
        """

    /// The code is the last row, so it is drawn as text that still grows.
    static let arriving = "- ```\n  let a"

    var body: some View {
        VStack(alignment: .leading) {
            Button("Read") { spoken = FixtureSpoken.labels().joined(separator: "\n") }
                .accessibilityIdentifier("fixture.spoken.read")
            Text(spoken.isEmpty ? "unread" : "read")
                .accessibilityIdentifier("fixture.spoken")
                .accessibilityValue(spoken)
            HStack(alignment: .top, spacing: 0) {
                Text("‣").lineLimit(1).fixedSize().padding(.trailing, 6)
                    .frame(minWidth: 24, alignment: .trailing)
                    .accessibilityHidden(true)
                SelectableTextBlock(
                    text: MarkdownText(string: "control row"), role: MarkdownRole(kind: .body),
                    label: "Bullet")
            }
            .accessibilityElement(children: .contain)
            HStack {
                Text("⁃")
                Text("shown control")
            }
            Text("samples begin")
            MarkdownView(content: MarkdownMessage.contents([(0, Self.samples)])[0])
            MarkdownView(
                content: MarkdownContent(ordinal: 0, document: MarkdownParser.parse(Self.arriving)),
                isStreaming: true)
            Text("samples end")
        }
    }
}
#endif
