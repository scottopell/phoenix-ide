# iOS: reopening a long cached conversation freezes the main thread

Reopening the 484-message seeded dev conversation `fixture-heavy-prod-shape`
(back, then open again, so the session and its messages are cached) freezes the
app permanently: the main thread never returns from one layout pass inside the
navigation push transition (`_UINavigationParallaxTransition` ->
`layoutBelowIfNeeded` -> `_UIHostingView.layoutSubviews` -> SwiftUI
`ViewGraphRootValueUpdater.render`, AttributeGraph updates; almost no samples in
app code). Rows seq 475-483 keep reappearing (`onAppear` repeatedly): the
transcript's LazyVStack layout does not converge.

- 4 of 4 runs on iPhone 17 Pro simulator, signed debug build, against this
  worktree's dev server; also on `0663bd2f7` (main before #1441), so not the
  native tool cards.
- The first open of the same conversation does not freeze; drags scroll it.
- Diagnosis notes and the open-short half: task 26007.

## To find

1. Introducing commit: scripted repro (open, back, open; a UI query timing out
   is the hang) across iOS history, wide probes first, then bisect.
2. Which row content keeps the layout from converging (rows 475-483 of the
   seeded shape: prose with a table and a code block, bash calls, generic results).
3. Whether it needs the cached second open, or any open whose 484 messages are
   all present at the first layout.

Report the commit or row kind before fixing.

## Findings (2026-12-09)

- **Not a regression in Dec 1-3, and not cache-dependent.** A bisect between
  `faa229dfc` and `2b5c22adb` was noise: rechecked with each launch resetting app
  state, every commit back to `faa229dfc` (before the Markdown rows) blocks on some
  runs and not others, roughly half overall, and blocks on the first open from an
  empty cache as well as on the reopen.
- **Not reproduced by content alone.** The real 484 messages, loaded from a file
  into `ConversationTranscriptView` and pushed as the app pushes, never blocked in
  28 opens across 7 variants (all, last page, without tables, without code blocks,
  without both, without tool rows, first lines only).
- **Only with an accessibility client querying.** With an in-app heartbeat (100 ms
  main-run-loop timer, background watchdog logging the gap):
  - real app launched by `simctl launch`, opening and reopening the conversation by
    launch argument: 0 of 6 runs blocked, largest gap 0.6 s;
  - same, with accessibility automation switched on in-process
    (`_AXSSetAutomationEnabled`) but no client: 0 of 4 blocked, largest gap 0.6 s;
  - same build driven by XCUITest (which snapshots the accessibility tree): 3 of 3
    blocked, no heartbeat ticks for about 158 s, until the test ended the app.
- The earlier `sample` (task 26007 notes) shows the block inside one layout pass of
  the push transition (`_UIHostingView.layoutSubviews` -> SwiftUI
  `ViewGraphRootValueUpdater.render`, AttributeGraph updates), with rows 475-483
  reappearing. Which of our views an accessibility query makes the lazy stack lay out
  is not identified yet.
- Kept at p1, not p0: a real main-thread block, so far seen only with an
  accessibility client querying the tree. On device that would be VoiceOver, Voice
  Control or Switch Control; not yet reproduced with them.

## Next

1. VoiceOver on in the simulator (or a minimal accessibility client that asks for
   the transcript's elements), the same launch-argument open, heartbeat as measure.
2. If it blocks: `sample` during the block to find which view's accessibility
   children or custom actions (raw menu, Add note, rotor) are built per row.

Probe code (never pushed): branch `probe/ios-freeze` (file fixture, heartbeat,
launch-argument open, accessibility switch).

## The collection transcript (ADR-370), first numbers

- Seeded-cache watchdog test, same harness, 3 runs each:
  - new container (`-transcript.container collection`): passes 3 of 3;
  - main's container at 0abef3468 (test added, transcript view unchanged): fails 3 of 3.
- An accessibility query builds 15 cells at 51 messages and 15 at 484.
- Observation, not a fix: with the flag off, main's lazy stack sits inside the
  container switch (`if TranscriptContainer.usesCollection … else …`). Wrapped like
  that, it passes the seeded test 3 of 3. This fits the earlier finding that any change
  to the view's structure or heights moves SwiftUI off the configuration that doesn't
  converge. Nothing relies on it, and the block is not kept on the flag-off path for a
  control's sake.
