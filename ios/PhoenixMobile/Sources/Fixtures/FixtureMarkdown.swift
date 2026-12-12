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
                ForEach(Self.shown, id: \.id) { sample in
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

    /// Shows only the right-to-left sample.
    static let rightToLeftFlag = "-fixture-markdown-rtl"

    private static var shown: [(id: String, source: String)] {
        ProcessInfo.processInfo.arguments.contains(rightToLeftFlag) ? [("rtl", rightToLeft)] : samples
    }

    /// Right-to-left blocks beside left-to-right ones.
    private static let rightToLeft = """
        # כותרת בעברית

        ## An English heading

        שלום עולם. זו פסקה בעברית שנמשכת על פני כמה שורות, כדי שאפשר יהיה לראות את היישור לצד ימין.

        An English paragraph, long enough that it wraps onto a second line against the left edge.

        مرحبا بالعالم. هذه فقرة باللغة العربية.

        שלום and some English words in a Hebrew paragraph.

        English first, then שלום in the middle.

        - פריט ראשון ברשימה
        - An English item
        - פריט שלישי

        | שם | name | ערך |
        |---|---|---|
        | שלום | hello | 12 |
        | עולם | world | 3 |

        ```swift
        let greeting = "שלום" // code stays left to right
        ```
        """

    static let samples: [(id: String, source: String)] = [
        ("text", text),
        ("tables", tables),
        ("disclosures", disclosures),
    ]

    private static let text = """
        # Deploy report

        First paragraph with **bold**, _emphasis_, ***both***, ~~struck~~, `inline code` and a [link](https://example.com/x). It wraps over several lines so that spacing shows.

        Second line  
        after a hard break. Bare https://example.com/y and http://localhost:8031.

        Cited: [the plan](@conv:123e4567-e89b-12d3-a456-426614174000), [its first answer](@transcript:fixture-conv#message-m1) and [the review](/c/review).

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

    private static let tables = """
        Alignment and kinds:

        | Left | Center | Right | Plain |
        |:-----|:------:|------:|-------|
        | a | b | 1 | short |
        | longer words here | c | 23,456 | `code` |
        | **bold** _em_ | [link](https://x.y) | 7% | ~~struck~~ |

        | Path | Required right | Current situation |
        |---|---|---|
        | `/Users/scottopell` | Traverse/search | **Blocked** by your home’s `750` permissions |
        | `.phoenix-ide` | Traverse/search | Already allowed by `755` |
        | `prod.log` | Read | Already allowed by `644` |

        | Component | State | Evidence | Notes |
        |---|---|---|---|
        | transcript-row | streaming | sequence-000184 | Long descriptive value that should remain available by scrolling horizontally |
        | markdown-renderer | finalized | viewport-375-touch | Additional content across all columns |
        | table-scroll-region | reachable | final-column-marker | The last cell must be reachable without widening the page |

        | A | B |
        |---|---|
        | 1 |
        | 2 | 3 | extra |

        | Only header |
        |---|

        After the tables.
        """

    private static let disclosures = """
        <details><summary>Closed, with *emphasis* and `code`</summary>

        Hidden until opened.

        </details>

        <details open><summary>Open</summary>

        Body text with a [reference][r].

        - item

        </details>

        [r]: https://example.com
        """
}
#endif
