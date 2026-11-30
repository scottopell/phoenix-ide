# Annotation design review

Annotation states are direct Ladle stories using the production conversation,
reaction pill, draft cards, source highlights, and composer. The fixtures seed
their stores and use production navigation and send actions to reach each state.
No selection, typing, or submission is needed to inspect a story.

## Capture the comparison gallery

```sh
./dev.py qa annotations
```

Requires `phoenix-browser` on PATH. The command reuses the Ladle server on
port 61123 or starts a temporary one. It captures nineteen states in light and dark themes, using the browser CLI, at seven layouts:

| Layout | Viewport | Pane | Margin |
|---|---|---|---|
| `cards` | 1600×1000 | full | cards |
| `pane-1260` | 1600×1000 | 1260px | cards |
| `pane-1259` | 1600×1000 | 1259px | gutter |
| `gutter` | 1100×800 | full | gutter |
| `no-margin` | 1280×800 | 740px | none |
| `tablet` | 1024×768 | full | none (compact) |
| `mobile` | 390×844 | full | none (compact) |

The margin is read from the slot's `data-conversation-margin`, never from a width.
The story parameter `fixturePaneWidth` limits the pane.
Each story reports readiness after its target state and layout settle.
Unexpected browser errors and horizontal document overflow fail the capture;
the failed-send story permits its intentional synthetic rejection. The writing
state checks a full-width editor on desktop and mobile, with floating action
controls grouped beneath long comments and the touch source preview above the
editor. It clicks Dismiss and Keep to verify compact confirmation, a stable top
border/width, and restored text and editor geometry. Desktop checks also shorten
and restore the comment to verify the pill returns to one row and expands again;
the empty selected state verifies the initial floating pill stays compact.
Every layout must show the note chip with the right count and a 44px target.
Layouts with a margin must show one card per placed note, or one marker per line,
and the scroll range must equal the virtualizer's extent. The editing and
focused-card states open the chip's sheet first on layouts without a margin, and the
many-annotation state opens it there to check row targets and hidden-row counts, so
those screenshots show the sheet. After its screenshot without a margin, the editing
state checks native focus return to the row, chip, and composer; the
many-annotation state repeats taps on Remove at 0–400ms for every row, checking
that each deletes one note and rows do not move. On the tablet layout the reaction pill
floats; only mobile docks it.
The focused-card state checks exact source-range correspondence, the matching
number marker, and that the card or marker stands beside its passage.

The output is ignored by Git:

- `ui/qa-artifacts/annotations/index.html` — side-by-side gallery with
  theme/state filters, full-resolution images, live story links, and composer
  height as pixels and a percentage of the viewport.
- `ui/qa-artifacts/annotations/*.png` — 266 screenshots.
- `ui/qa-artifacts/annotations/captures.json` — capture measurements.

Open the HTML file directly, or keep Ladle running with `pnpm --dir ui ladle`
and use the `Open in Ladle` URL printed by the capture command. This uses
Vite’s development-only `/@fs/` route to serve the local gallery and images.
Captures live outside `public/` so production builds do not copy them into app assets.

For a focused design edit, regenerate only the relevant states:

```sh
ANNOTATION_THEMES=light \
CAPTURE_STORIES=05-one-annotation,06-several-annotations \
./dev.py qa annotations
```

That produces fourteen screenshots and a smaller gallery. `ANNOTATION_LAYOUTS`
limits the layouts in the same way. Run the unfiltered
command again to restore the complete gallery.

## Direct stories

Ladle groups these under **Annotations**:

1. `01-empty` — ordinary draft, no annotations.
2. `02-selected` — selected source with empty reaction input.
3. `03-writing` — multiline reaction entry.
4. `04-discard` — inline Keep/Discard confirmation.
5. `05-one-annotation` — one annotation: a card or marker where there is a margin, and the chip.
6. `06-several-annotations` — three annotations.
7. `07-long-comment` — a long comment collapsed to the same compact preview.
8. `08-sending` — in-flight annotation with editing disabled.
9. `09-failed-send` — editable annotation and restored draft after rejection.
10. `10-sent` — submitted message, cleared annotations and highlights.
11. `11-two-annotations` — intermediate stack for spatial comparison with one and three.
12. `12-editing` — second annotation selected (through the popover in the gutter, through the sheet without a margin), full quotation and long comment in the modal.
13. `13-after-delete` — middle annotation deleted; surviving labels stay 1 and 3.
14. `14-many-annotations` — eight annotations, in the sheet without a margin.
15. `15-focused-annotation` — a mid-line phrase focused through its second card, its marker, or its sheet row; its exact passage is emphasized and its grouped number remains in the gutter, clear of source text.
16. `16-same-line` — three annotations on one line.
17. `17-dense-end` — eight annotations on the last lines of the transcript.
18. `18-unrendered` — one placed note, one on an unmounted row, one in unloaded history.
19. `19-popover` — the first marker's popover, in the gutter only.

## Interaction checks

```sh
LADLE_URL=http://127.0.0.1:61123/ PLAYWRIGHT_BROWSER=webkit node ui/scripts/verify-annotation-margin.mjs
```

Uses real mouse input in Chromium (the default) or WebKit against a running Ladle:
activation, selections released over the margin, drags begun on it, targets and
scroll range, streaming, alignment, reading position, out-of-view notes, styling and
contrast, keyboard order, Find, readiness, crossing 1260px, what lies under the
gutter's reach, loading older history, and the popover, including the command palette,
composer autocomplete and shortcut help opened above it (`fixtureOverlays=1`).
`VERIFY_ONLY` limits it to checks whose name contains the given text.

For example:
<http://127.0.0.1:61123/?story=annotations--06-several-annotations&mode=preview&fixtureTheme=light>

Change production styles/components, regenerate the captures, and refresh the
gallery to compare screen usage. Browser emulation supplies design snapshots;
native phone selection and keyboard acceptance remain separate manual checks.
