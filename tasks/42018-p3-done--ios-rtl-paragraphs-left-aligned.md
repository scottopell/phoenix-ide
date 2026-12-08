# iOS: right-to-left paragraphs render left-aligned in the Markdown view

A paragraph written right to left, such as `שלום עולם`, is laid out right to left in
`SelectableTextBlock` (its glyphs have bidi level 1) but sits against the text view's
left edge: the paragraph style's alignment is `.natural` with a `.natural` writing
direction, and the text view resolves natural alignment as left-to-right. A reader of
Hebrew or Arabic expects the paragraph against the right edge.

Seen while placing annotation numbers on right-to-left passages (42005c); the numbers
themselves are placed correctly either way.

## Done when

- A right-to-left paragraph, heading, list item and table cell are drawn against the
  right edge, and a left-to-right one against the left, in the transcript and in the
  Show all sheet.
- Mixed paragraphs follow their first strong character, as the web does.
- Measured widths and the existing layout tests (`MarkdownLayoutTests`) still hold,
  and annotation badges stay beside their passages.
