# ADR-370: The iOS transcript is a UIKit collection view with one owner of its offset

- **Status:** Accepted
- **Date:** 2026-12-10
- **Affects:** REQ-IOS-028, REQ-IOS-010, REQ-IOS-031; supersedes ADR-351's mechanism (its view-state latch has no lazy-stack redraw to keep in step)

## Context

The iOS transcript is a SwiftUI `ScrollView` with a `LazyVStack` and `.defaultScrollAnchor(.bottom)`. Following the tail, keeping a reader in place and opening at the end are layered on top. The lazy stack estimates the heights of rows it hasn't drawn, and re-estimates them as rows come into view. We can neither read those estimates nor set them, and the bottom anchor moves the view by them.

Six defects so far have come from that:

- **42012:** a tall queue's follow passed the reply's end at the bottom edge. It was fixed with a `scrollTo` plus an offset correction after layout.
- **42014:** a message inserted above the reply moved a reader inside it. It was fixed by drawing such messages below the reply until it ends.
- **42023 (open):** the bottom anchor undoes 42012's correction on the next size change, because SwiftUI doesn't take a UIKit offset change into its own scroll state.
- **#1431 / 42022:** "who moved the view" is inferred from KVO on the offset. Only a gesture, or reaching the top, counts as the reader's, with rules for layout-driven moves.
- **#1461 / 26007:** an empty transcript pinned to the bottom by its insets read as a status-bar tap at open. It was fixed with a shown-at-end latch.
- **ADR-351:** the queue latch must stay view state, passed to the streaming bubble, because redrawing the bubble keeps the lazy stack's estimate in step. Without the redraw, a later estimate correction moves the reader.

And one main-thread block:

- **42040 (p0):** opening a conversation blocks the main thread for good while an accessibility client asks for layout. SwiftUI's lazy stack never settles its placement (`LazySubviewPlacements` / `measureEstimates` in every sample). The measurements, real app, controls first and last, in-app watchdog:
  - Rows present at the first commit (a reopen from the cache): blocked 4/4. With no anchor: 0/4.
  - Our own accessibility markup reduced to one element per row: still 8/8.
  - Halving, doubling or grouping the rows each cleared it, only by moving the heights. It is not a size threshold.
  - Left running, it never recovered (152 s).
  - A seeded-cache UI test with a main-thread watchdog fails 3/3 on today's container.

## Options considered

1. **Keep the SwiftUI anchor and add special cases.** Each defect above was one; 42040 would be the seventh. They rest on undocumented lazy-stack behavior and break in either direction with SwiftUI changes.
2. **Split the anchor's roles (iOS 18+): keep `.alignment`, drop `.initialOffset`, set the first offset ourselves.**
   - It cleared 42040: real reopen 0/10 with controls, and the regression test passes.
   - Its cost in the follow tests:
     - Keeping `.sizeChanges` added pinning the plain anchor never applied.
     - A SwiftUI `scrollTo` target stays and is gone back to after the reader moves (`HostingScrollView.updateAnimationTarget`).
     - The tall-queue reply end needed a new rule; stopped there.
   - It also isn't available on iOS 17.
3. **Hold rows back until the first commit.** It cleared the reopen (0/8), but the same placement loop appeared in the offline fixture, where rows then arrive after the first commit. It moves the trigger rather than removing it.
4. **A UIKit `UICollectionView` with self-sizing cells and our own offset.**
   - Heights we measure and cache, so estimates are ours and stable.
   - The offset is set in one place.
   - Who moved the view is told by `UIScrollViewDelegate` (`scrollViewWillBeginDragging`, `…DidEndDragging`, `…DidEndDecelerating`, `scrollViewDidScrollToTop`), not inferred.
   - Rows stay SwiftUI views, hosted in cells.
5. **A flipped scroll view** (rotated so the newest row is the natural top). It avoids estimating above the tail, but every gesture, the indicator, accessibility order and text selection are flipped, and the follow rules must be rewritten anyway.

## Decision

Option 4. The transcript is a `UICollectionView` in a `UIViewControllerRepresentable`:

- **Layout:** a one-column list layout, and a diffable data source keyed by message id. The rows are the transcript units, then the streaming reply, then the arrived-during-reply rows and the queue below.
- **Cells:** each cell hosts today's SwiftUI row view in a `UIHostingController` that is a child of the transcript's controller. The cell is given only the environment values its rows read, plus `AppModel`; appearance, text size and layout direction come from its traits. Two alternatives were measured and rejected:
  - `UIHostingConfiguration`: each row reaches assistive clients as one opaque node, with no text.
  - Replacing the hosted view's whole environment (`.environment(\.self, …)`): every row's text is hidden from assistive clients.
- **Heights:** each row is measured once per key and cached; the layout uses the cache, so a row not yet drawn has an estimate that does not move. The key is everything a row's height depends on: its content, the width, the Dynamic Type size, the appearance where a row's height depends on it, the compact-tool-activity switch, and the row's expansion state (machine inputs, tool runs, chips, the raw or long-command reveal). Expansion state is part of the row's identity in the data source, so a reused cell cannot show another row's state. A change of any part of the key measures that row again.
  - A cell sizes its row once through UIKit self-sizing (`preferredLayoutAttributesFitting`), and the layout takes the height in the same pass.
  - A row whose height changes after it is drawn (a reply that grows, a row that opens) is taken through the same invalidation.
  - While the end is kept, the rows that fill the view from the end are sized before the snapshot is applied, and the view is put at the end first. Applying lays the rows out at once, so this decides which cells are made: only those at the end.
- **Streaming:** the growing reply is one cell, configured once. It observes the reply's text and is never reconfigured, deleted or inserted per token. Its cell identity, its markdown parse state and a reader's selection inside it all survive. Reconfiguring it per token rebuilt the bubble from the whole reply each time: 85 ms a token at 4.7k characters, against 3 ms for the lazy stack.
- **Offset:** the controller owns the offset: open at the end, follow by the measured change below the followed row, keep a reader's place across inserts above. While the end is kept, the view goes to the end after each layout pass, one absolute target. A reader's place is kept by the invalidation context's offset adjustment, for rows wholly above the view. Several adjustments in one pass are summed by UIKit and drifted, so they are not used for the end. No timers, no main-queue hops for layout, no SwiftUI scroll target.
- **The reader:** the delegate events above. `TranscriptScroll`'s follow state machine is kept as it is.

It lands behind one flag (`TranscriptContainer.collection`), in three slices, each leaving main shippable with the flag off:

- **(a) Read-only container:** opens at its end, shows cached and live pages. No following.
- **(b) Following and the reader:**
  - the queue and streaming row, and "New messages";
  - the keyboard and rotation;
  - jumps, annotations, selection and the raw menu.
- **(c) Flag on by default:** the old container and its workarounds deleted.

## Consequences

- **Deleted in (c):**
  - the `LazyVStack` transcript and `.defaultScrollAnchor`;
  - `TranscriptScrollBridge`'s KVO, its after-commit observer and its inference rules (#1431), and the shown-at-end latch (#1461);
  - 42012's correction after layout and 42014's below-the-reply placement mechanism (the requirement stays);
  - ADR-351's redraw coupling;
  - 42023 closed by construction;
  - the 42040 block gone with the lazy stack.
- **What stays:** requirements and Allium for following (REQ-IOS-028) stay at behaviour level and change only where behaviour changes. Row views, selection (`SelectableTextBlock`), annotations, the raw menu and accessibility actions are unchanged inside cells.
- **Accessibility:** the transcript SHALL create cells for an accessibility query only for rows in or near the view: the number of cells created while an accessibility client queries the transcript is bounded by the screen, not by the conversation's length. This is the property 42040 turns on; (a) proves it with a test rather than assuming it of UIKit. VoiceOver order follows the cells. VoiceOver must be checked on a device at (b), since the simulator cannot run it.
- **Scope:** the same container serves iPhone, iPad and Mac Catalyst (42023 was Catalyst-only). iOS 17 is supported by the same container, with no fallback path.
- **Measured in (a)** (warm; the first heavy rows in a process cost 50–70 ms each to draw, once, in either container):
  - opening all 484 messages: 54 ms and 3 cells, against 40 ms for the lazy stack;
  - an accessibility query configures the rows shown plus at most three, at 51 and at 484 messages.
- **New risks:** self-sizing hosted cells must not reintroduce an estimate loop. Heights are measured once per key and cached, never measured during placement of another row. Measuring the streaming reply on each token has a cost. Measured in (a), paced at a token every 20 ms up to 4.7k characters, it matches the lazy stack's: p95 6.7 ms against 4.1 ms, main thread 13% busy against 11%.
- **Flag off:** with the flag off, the old container is main's lazy stack inside the container switch. In the seeded test it happens not to block (3 of 3 pass). Unwrapped at 0abef3468, it blocks 3 of 3. This is an observation, not a fix: it fits the finding that any change to the view's structure or heights moves SwiftUI off the configuration that doesn't converge. Nothing relies on it, and the block is not preserved on the flag-off path.
- **Tests:**
  - The follow class, the scroll tests and the fixture UI suite run against both containers until (c). In CI the watchdog test runs with the flag on only. With the flag off, the existing suites check that the transcript still opens and follows.
  - The seeded-cache watchdog test passes on the new container. That it fails on the old one is a recorded run against main's commit (0abef3468, 3 of 3), since a test in the tree cannot be made to fail on purpose.
  - The bridge's inference tests become delegate-event tests.
