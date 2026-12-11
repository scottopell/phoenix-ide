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

## Cause and fix attempts (2026-12-09, real app, controls first and last, in-app watchdog)

- **Cause, by elimination:** SwiftUI's `LazyVStack` under `defaultScrollAnchor(.bottom)` fails to settle its placement while an accessibility client asks for layout, and only for some row-height configurations.
  - Rows present at the first commit (a reopen from the cache): 4/4 blocked; with no anchor, 0/4.
  - Our accessibility markup is not involved: rows reduced to one plain element still blocked 8/8.
  - Grouping agent turns, halving the messages and doubling them each cleared it, only by moving the heights. It is not a size threshold.
  - Left running, it never recovered (152 s, the same placement loop in the samples).
- **Holding rows back until the first commit:** cleared the reopen (0/8), but looped the same way in the offline fixture, where rows then arrive after the first commit. Rejected.
- **Option A, branch `claude/ios-transcript-open-anchor` (local, unpushed):**
  - The anchor keeps only `.alignment` (iOS 18+), and the bridge sets the first offset once on the `UIScrollView`.
  - With `.sizeChanges` and `.alignment` kept, it cleared the real reopen (0/10) and the seeded-cache regression test, but failed 3 follow tests.
  - Two causes, found and fixed without special cases:
    1. The plain anchor never applied `.sizeChanges`; adding it moved the reader on view and queue changes. Kept only `.alignment`.
    2. A SwiftUI `proxy.scrollTo` at open stays as a target, and `HostingScrollView.updateAnimationTarget` goes back to it after the reader moves. The first offset is now set on the scroll view directly.
  - The third, `testWithATallQueueTheReplysEndIsFollowedAndNotPassed`, would need a new rule for letting go near the reply's end; stopped there.
  - Not run with only `.alignment`: the regression test, the real-app batch and the full suites.
- **Option B:** a UIKit collection-view transcript, `ios-transcript-container/plan.md` in the coordinator notes. Awaiting Scott's decision.
- **Regression test** (seeded cache, no server, watchdog) is on the A branch. It fails 3/3 on main's transcript code at the main-thread assertion.

## A second trigger: a tall row that shrinks

- Compact tool runs (REQ-IOS-030) made it visible: collapsing an opened run of seven
  calls blocked the main thread on CI. `testRunsOfToolCallsAreOneRowEach` hung after the
  tap that closes the run, with "main thread busy for 30.0s".
- Reproduced locally: the first run without load, then 2 of 4 runs under CPU load
  (six `yes` processes), each at that tap. The same device and runtime passed 4 of 4
  without load.
- Ten samples taken while the app held more than 90% CPU. The main thread is in SwiftUI's
  lazy stack in every one: `LazySubviewPlacements` 36-65 frames and `measureEstimates`
  29-39 per sample, under `ScrollViewLayout` / `placeSubviews`. The tool-run code shows
  only as `ToolRun.id.getter` (ForEach identity, 5-8 frames). `TranscriptUnit.build`,
  `ToolRun.isComplete` and the bash-outcome cache do not appear.
- So the trigger is a tall row shrinking under the bottom anchor while an accessibility
  client queries the tree, the same loop as a cached reopen. For users that means
  VoiceOver, Voice Control or Switch Control.
- Same class, not observed to block: the machine-input rows (Slice A,
  `testMachineInputsAreOneLineUntilOpened`) and a Markdown disclosure
  (`testADisclosureOpensAndCloses`) also open and close rows on the lazy stack. Both
  pass on CI and locally. Neither has been run under load or with a sampler, so
  whether they can hit the loop is untested. Their rows change height less than an
  opened tool run does.
- Closing an opened run is its own test, `testAnOpenedRunClosesAgain`. It runs with the
  main-thread watchdog on the collection transcript only, and is skipped with this task
  named on the lazy stack. Slice (c) removes the skip.
- Until slice (c): compact tool activity is off by default (`CompactToolActivity.defaultOn
  = false`), and the Settings footer says that closing an opened run can freeze the app
  with VoiceOver or Voice Control. Slice (c) checklist: set the default on when the
  collection transcript is the only one, remove the footer's warning, and remove the
  skip in `testAnOpenedRunClosesAgain`.

## Slice (c) device step: scroll hitches, both containers (ADR-370)

On a physical iPhone, Release build, the same long conversation (hundreds of messages
with tool calls) for both runs. About five minutes.

1. In Xcode: Product > Profile (Release). Choose the Animation Hitches template.
2. Edit Scheme > Profile > Arguments: add `-transcript.container collection`.
3. Record. Open the conversation, wait 3 s, then flick up hard five times in a row, to
   about 60 messages from the end. Stop recording.
4. Note from the Hitches track: the hitch count, the total hitch time (ms), and the
   device's frame interval (8.3 ms on ProMotion, 16.7 ms otherwise).
5. Change the argument to `-transcript.container stack` and repeat steps 3 and 4 with
   the same gesture.
6. The gate holds when the collection's hitch count and its total hitch time are each
   no greater than the lazy stack's. Put both sets of numbers in this task.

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

## Slice (c): the collection is the only transcript

The lazy stack, the container switch and the Settings preview are deleted, so the
loop this task measured has no container left to run in. Compact tool activity is on
by default, the Settings footer's warning is gone, and `testAnOpenedRunClosesAgain`
runs without its skip. What is left before merge is the device check: VoiceOver
(the checklist above) and the scroll-hitch comparison, which runs against the last
TestFlight build that still had both containers.
