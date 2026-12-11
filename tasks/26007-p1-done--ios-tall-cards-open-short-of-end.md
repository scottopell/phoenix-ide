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

## Diagnosis (2026-12-09, dev server, iPhone 17 Pro simulator, signed debug build)

Two separate faults; neither is introduced by the native tool cards. The transcript
scroll code (`TranscriptScroll.swift`, `ConversationTranscriptView`) is unchanged
since before #1441, and both faults show on `0663bd2f7` (main before #1441).

### 1. Opens short: a layout move is taken for a status-bar tap

Logged at first open (instrumented `TranscriptScrollBridge.offsetChanged`):

- The transcript mounts empty (content height 17, only the `bottom` spacer) while
  the first page loads. `defaultScrollAnchor(.bottom)` keeps empty content at the
  bottom through `adjustedContentInset.top`, which swings 802 -> 768 -> 633 -> 768.
- The last swing moves the offset up to exactly `-inset.top` with no gesture, while
  the end is 135 pt from the edge (> `tailDistance` 100). The non-gesture branch
  reads "a move to the top" as the reader's status-bar tap:
  `readerSettled(atTail: false)` -> mode `reading`.
- About 165 ms later the first page arrives (51 messages). `arrived` sees `reading`,
  so it offers "New messages" instead of showing the end. The view settles
  wherever the lazy stack's estimates put it: near the top of the loaded page.
- 4 of 4 instrumented runs on the current branch. One run on `0663bd2f7` opened
  two steps short of the end without the control, so the race exists there as
  well; whether the control shows depends on timing.

The gesture branch already refuses moves made while the layout changed
(`resized`); the status-bar branch does not.

### 2. Hang: the second open of the same conversation

- Going back and opening the conversation again (cached session) lands the offset
  at the end, then the main thread never returns from a single layout pass inside
  the navigation push transition: `_UINavigationParallaxTransition` ->
  `layoutBelowIfNeeded` -> `_UIHostingView.layoutSubviews` -> SwiftUI
  `ViewGraphRootValueUpdater.render`, 100% of 3 x 5 s samples. Nearly no samples
  are in app code; the time is in AttributeGraph updates.
- The rows seq 475-483 keep reappearing (`onAppear` repeatedly) as the layout
  loops: a LazyVStack layout that does not converge.
- Reproduced in 4 of 4 runs on the current branch, and on `0663bd2f7`.
- The "swipes did nothing" observation was this hang. On a first open, drags do
  scroll (logged offset 1076 -> 693).

Instrumentation patch and probe tests are kept outside the repo
(scratchpad `probe26007-instrumentation.patch`).

## Resolution (2026-12-11, main afd5bde2d, iPhone 17 Pro simulator)

Fault 1 was fixed by #1461: a move to the top without a gesture is the reader's only
once the transcript has shown its end, and not when the layout changed with it. The
transcript is now the collection transcript (ADR-370), which sizes the rows at the end
before it places the view there. Fault 2, the hang on reopening, is task 42040.

Neither repro opens short on main:

- `-fixture patch -fixture-patch-tall` (a 30-line new file, a 13-line failure and an
  8-paragraph reply under the cards) opens with the reply's last line above the composer.
- The 484-message seeded conversation opens with its last tool result above the
  composer, no "New messages" control, and the view at the end of its content.

`testTallLastRowsOpenAtTheEnd` and `testTheHeavyConversationOpensAtTheEnd`
(`PhoenixMobileFixtureUITests+OpensAtEnd.swift`) keep both.
