# iOS: a max-height image thumbnail hangs the main thread in SwiftUI layout when dragged past the end (iPhone SE)

## Seen

While building the image result card (42028, #1442), the images fixture (`-fixture images`) hung the app's main thread on the iPhone SE (3rd generation) simulator, iOS 26.5. The card at the time had its thumbnails as `Base64ImageView` inside a `Button` in a horizontal `ScrollView`, sized `.frame(maxHeight: 220)`. The transcript was dragged to its end and then once more past it. XCUITest then failed with "Unable to perform work on main run loop, process main thread busy"; the app sat at 100% CPU for about 70 s.

- **Runs:** it hung in both runs that reached the end. The iPhone 17 Pro did not hang.
- **`sample` of the process:** the main thread is inside `_UIHostingView.beginTransaction` → `GraphHost.flushTransactions` → `AG::Subgraph::update` the whole time, with `PlatformViewChild.updateValue` and trait-collection updates of a platform view below it. Almost no app frames appear.

## Tried

- **A fixed thumbnail height** (`.frame(height: 160)`): no hang in 4 of 4 SE runs. #1442 ships this as a workaround for this task.
- **The existing `ImageStrip` in the generic tool result card** (the same fixture with the image card disabled), dragged 8 times past the end on SE: no hang; every UI query answered at once.
- **The user-message `ImageStrip`** in the normal fixture: the probe never found the strip on screen, so that check was not made.

## Mechanism

Unknown. A guess to test: a thumbnail whose height changes when its image decodes (a small spinner, then up to the maximum), inside a lazy stack that is bouncing at its end, makes SwiftUI re-lay out without end.

## Done when

- The mechanism is known: a minimal reproduction, or a trace naming the views in the loop.
- Every image thumbnail on iOS sizes in a way that cannot enter the loop; the user-message strip is checked on SE.
- The fixed height in `ImageResultCard` is kept or replaced on purpose.

## Resolution (2026-12-11, iPhone SE (3rd generation) simulator, iOS 26.5)

Not reproduced. A local probe put `ImageResultCard`'s thumbnails back to
`.frame(maxHeight: 220)` and ran `testImageResultsCaptureEachAppearance`, which drags the
images fixture to its end and past it in light and dark:

- on main 2417c6bbd (the collection transcript): 2 of 2 runs passed, no hang;
- on e7307c29e, the commit before #1487, where the fixture still drew the lazy stack:
  2 of 2 runs passed, no hang.

So the loop is not reproducible today with either container, and its mechanism stays
unknown. The fixed height in `ImageResultCard` is kept on purpose: a thumbnail has one
height whether its image has decoded or not, so the card does not change size when the
image arrives. The user-message strip was not checked on SE.
