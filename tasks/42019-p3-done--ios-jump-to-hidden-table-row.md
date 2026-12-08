# iOS: a jump cannot reach a passage in a table row the transcript does not draw

A large table is drawn in part (`MarkdownTable.bounded`: at most about 100 rows, fewer
for wide tables, and a total budget of text). A note on a cell in a row beyond that
part cannot be brought into view by Jump to passage: no text view draws the row, and
the table's Show all sheet shows the table as plain text without block indexes, so it
cannot open on the passage either. Jump closes the notes sheet and nothing is shown.

Seen while making jumps reach passages past a block's drawn prefix (42005d, #1378).

## Done when

- A jump to a passage in a row beyond the drawn part brings that passage into view,
  for example by drawing the rows around it or by a Show all view of the table that
  keeps block indexes, and highlights it.
- Or, until then, Jump says that the passage is in a part of the table that is not
  shown, and keeps the notes sheet open, as for a passage that is gone.
