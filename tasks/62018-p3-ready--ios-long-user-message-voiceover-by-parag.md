A long user message is one VoiceOver element whose label is the whole text. `UserMessageView` is `.accessibilityElement(children: .combine)`. VoiceOver reads a pasted document of thousands of words as one utterance, and a swipe moves past all of it in one step, with no line or paragraph navigation.

## Options

- **An element per paragraph** in the bubble, in reading order. The first carries the sender header.
- **Reading content** (`UIAccessibilityReadingContent`), so VoiceOver can read and move line by line within the one element. This needs line geometry, which a SwiftUI `Text` does not expose. It would mean drawing the text with TextKit, as `MarkdownTextGeometry` does for tables.

## Not a drawing problem: measured, do not investigate again

Hosted measurement, with no XCUITest, optimized build, iPhone 17 Pro simulator. The collection transcript held the user message and a short reply. The offset moved 60 pt per display frame from the end to the top.

| User message | Accessibility automation | First layout | Frames | Dropped | Worst gap | One accessibility walk |
|---|---|---|---|---|---|---|
| 3,000 words (13,326 pt) | off | 99.0 ms | 211 | 0 | 16.7 ms | 1.0 ms |
| 3,000 words | on | 37.8 ms | 211 | 0 | 16.7 ms | 7.7 ms (2 elements) |
| 12,000 words (52,926 pt) | off | 103.0 ms | 871 | 0 | 16.7 ms | 3.5 ms |
| 12,000 words | on | 92.9 ms | 871 | 0 | 16.7 ms | 7.3 ms (2 elements) |

The app scrolls such a bubble, which is past the 16,384 px layer limit, without a dropped frame. The 60–90 s waits that XCUITest shows after the first drags through it are XCUITest's own idle and snapshot waits, not the app.
