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
