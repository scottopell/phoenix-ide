The first layout of an agent row costs about 20 ms in either transcript container (the lazy stack and the collection, ADR-370), which drops about one frame per new row in a fast scroll. Almost all of it is creating and laying out the row's text views, not parsing or building text: those are cached per source and per text (`MarkdownMessage`, `MarkdownTextCache`).

## Profile (optimized build, simulator, median of 15)

Columns: parse, build and measure the text, views and layout, the same row in the lazy stack (ms), then the text views drawn.

| Row | Parse | Text | Views and layout | Lazy stack | Text views |
|---|---|---|---|---|---|
| Paragraph, 10 words | 0.05 | 0.35 | 4.47 | 6.01 | 1 |
| Paragraph, 64 words | 0.07 | 0.39 | 5.33 | 7.05 | 1 |
| Paragraph, 620 words | 0.19 | 2.55 | 11.71 | 12.89 | 1 |
| Heading and 64 words | 0.06 | 1.01 | 6.61 | 8.17 | 2 |
| Code block | 0.05 | 0.01 | 7.28 | 7.92 | 2 |
| Table, one row | 0.05 | 0.77 | 15.99 | 17.01 | 6 |
| Heavy-fixture agent row: heading, 64 words, table, code | 0.08 | ~0 | 23.18 | 23.30 | 9 |

- **Fixed cost per text view:** about 2.5–4.5 ms each. The cost grows with the text's length only for long text: 620 words cost 11.7 ms against 5.3 ms for 64.
- **Tables:** one text view per cell, so a one-row table makes 6 and costs 16 ms.
- **Code block:** 2 text views. Find out what the second one is.

The probe that measured this is `TranscriptRowProfileTests`, on the local branch `probe-row-profile` (not pushed).

## Proposed

- Fewer text views per block: a table draws its cells without a text view per cell, and a code block uses one if the second is a label.
- A structural test bounds the text views each block draws (for example, a table at most one, whatever its cells). Times are only logged.

## A fix must keep

- Selection within a cell, and Add note on a selection.
- Jump to a table row (#1436).
- Horizontal scroll of a wide table.
- VoiceOver reading the cells as cells.

## Order

After ADR-370's slice (c). It is a smoothness improvement to a cost both containers already pay.

## Drawn tables

The drawn-table change draws a table's cells without text views.

| Table (rows x cols) | Before: first layout + draw (ms) | After: first layout + draw (ms) |
|---|---|---|
| 21x4 | 171 | 26 |
| 100x4 | 970 | 104 |

At 100x4, all 400 cells' TextKit stacks are still built when the table is laid out, and all 100 row views are drawn at the first commit, whether or not they are on screen. Medians at 100x4:

| Stage | Cold (ms) | Warm (ms) |
|---|---|---|
| Layout, including the table layout's first measurement | 64 | 24 |
| Draw | 39 | 39 |

## Follow-up

**Decision: not yet.** The trigger is real conversations with tables of more than about 30 rows, or a frame-time trace that shows them.

What a 100x4 table still costs, measured part by part (cold medians, optimized build, simulator):

| Part | Cost | Depends on |
|---|---|---|
| Measure every cell for the table layout | 40 ms | every row; free once cached |
| Build every cell's TextKit stack | 13 ms | 0.13 ms a row |
| Draw | 39 ms | 0.39 ms a row |
| The rest | 11 ms | the table as a whole |

Building stacks and drawing only near the viewport would take 100x4 from about 104 to 70 ms cold, and from 63 to 27 ms warm. It needs the canvas to track its visible rect, which is KVO on the transcript's and the table's scroll offsets.

Build and draw only the rows near the viewport. That means a TextKit stack and a drawn row only for the rows on screen and a screen beyond, made as the table or the transcript scrolls. Accessibility frames and jumps would then have to make a row's stacks on demand.
