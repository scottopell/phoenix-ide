# iOS: a transcript whose last rows are taller native cards can open short of its end

## Symptom

With a ~60 pt "Raw" row added under every native tool card (commit 2edcd012c on
`claude/ios-terminal-renderer`, later replaced by a long-press menu), the `patch`
fixture opened with its last message below the screen on the iPhone 17 Pro
simulator. The same screen in the #1444 capture, without those rows, opened with
the last message just above the composer. `testPatchResultsCaptureEachAppearance`
(line 20) and the terminal capture test failed on it.

## Reproduction

1. Check out 2edcd012c (or add any fixed-height row under each card in
   `ToolUseBlockView` / `ToolResultMessageView`).
2. Run `PhoenixMobileFixtureUITests/testPatchResultsCaptureEachAppearance` on an
   iPhone 17 Pro simulator, or launch the fixture `-fixture patch` and look.
3. The transcript opens with the last message off screen below.

## What is known

- Not reproduced in the app itself at the shipped card heights: against the dev
  server, a conversation ending in a 41-line read_file result, a patch diff and a
  short reply opened with the reply just above the composer (17 Pro, 2026-12-09).
- So the open-at-end positioning has a height threshold or estimate error that
  taller rows cross; cards that grow later (expanded diffs, longer outputs) may
  cross it too. Possibly related to tasks/42023 (bottom pin in a tall queue).

## Done when

The fixture with the taller rows opens at its end, with a UI test that adds
height under the last cards and asserts the last message is above the composer.

## Seen in the app (2026-12-09, iPhone 17 Pro simulator, dev server)

The seeded 484-message conversation `fixture-heavy-prod-shape` opened with the
"New messages" control showing and its last row under the composer, i.e. short of
its end, at shipped card heights. Three slow swipes down over 4.5 s left the
screen unchanged; not diagnosed whether the swipes missed or the main thread was
busy. Captures: coordinator notes folder `ios-compact-rendering/ios-density-heavy-*.png`.
