Flaky browser QA: "Copy jumped the transcript scroller: 1483 -> 0".

Seen in the Settled reading browser QA workflow, job `delayed-image`, step "Ember tracking saved observation / 393px and desktop journeys" (Ladle story `ember-tracking-observations` / `ember-tracking-fallback`, viewport `tracking-393-dark`): https://github.com/scottopell/phoenix-ide/actions/runs/47259348062

The PR it ran on (#1398) changed no UI code, the same step passed on the commits before and after it, and it passed 3 of 3 locally with the CI environment. So the copy action in that story can reset the transcript scroller to 0 under some timing, or the capture script reads the scroll position before the copy settles.

Done when the cause is found and either the story or the capture script is fixed, or the step is shown to be stable across repeated CI runs.
