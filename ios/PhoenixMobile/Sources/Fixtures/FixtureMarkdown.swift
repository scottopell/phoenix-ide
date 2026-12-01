#if DEBUG
import SwiftUI

/// Markdown samples, drawn as the transcript draws an agent's message.
struct FixtureMarkdownScreen: View {
    var body: some View {
        ScrollView {
            VStack(alignment: .leading, spacing: 12) {
                if ProcessInfo.processInfo.arguments.contains(FixtureSpoken.flag) {
                    FixtureSpokenPanel()
                }
                ForEach(Self.samples, id: \.id) { sample in
                    AgentMessageView(
                        messageID: sample.id,
                        content: .array([
                            .object(["type": .string("text"), "text": .string(sample.source)]),
                        ]))
                        .accessibilityIdentifier("fixture.markdown.\(sample.id)")
                }
            }
            .padding(12)
        }
        .navigationTitle("Markdown")
        .navigationBarTitleDisplayMode(.inline)
        .accessibilityIdentifier("fixture.ready.markdown")
    }

    static let samples: [(id: String, source: String)] = [
        ("text", text),
    ]

    private static let text = """
        # Deploy report

        First paragraph with **bold**, _emphasis_, ***both***, ~~struck~~, `inline code` and a [link](https://example.com/x). It wraps over several lines so that spacing shows.

        Second line  
        after a hard break. Bare https://example.com/y and http://localhost:8031.

        ## Lists

        - one
        - two with `code`
          - nested
            - deeper
        - three

        3. third
        4. fourth

           second paragraph

        - [x] done task
        - [ ] open task

        ### Quote

        > Quoted text with **bold**.
        >
        > - item in a quote
        >
        > > nested quote

        ---

        ```swift
        let a = 1
        func longLine() { print("a line that is much wider than the bubble so that it has to scroll sideways") }
        ```

        #### Small heading

        <div>raw html</div>

        Text with a note[^1] and עברית עם English.

        [^1]: The note.
        """
}
#endif
