# iOS: put the keyboard away from the conversation screen, without losing the tail

On the conversation screen nothing puts the keyboard away: a drag on the transcript
leaves it up, and Return in the note dock's field starts a new line. With the note
dock or the composer focused on an iPhone SE, about 130 pt of transcript is left.

## Evidence

- `.scrollDismissesKeyboard(.interactively)` on the transcript's ScrollView sets the
  UIScrollView's `keyboardDismissMode` to interactive-with-accessory (checked in a
  hosted test on Catalyst). In three simulator runs (iPhone 17 Pro and SE, fast and
  slow XCUITest drags from the transcript into the keyboard) the keyboard never went
  away, so the dismissal itself is unverified.
- With that modifier, CI failed `testAFingerHeldAtTheTailKeepsFollowing`: after a
  finger held at the tail while the reply grew, the reply's end was 248 pt below the
  view where about 45 is expected. The test passed 3/3 on a simulator without it. The
  modifier was withdrawn from the Add note PR for this.
- With the keyboard up in the follow fixture (a field added above the transcript),
  the streaming reply's end sat 345 pt from the transcript's bottom: following was
  lost when the keyboard opened, or the fixture's layout misled the measure. Not yet
  diagnosed.

## Done when

- A drag on the transcript puts the keyboard away (interactive or immediate, decided
  from what the follow tests allow), shown by a UI test that passes.
- Opening the keyboard while following keeps the reply's end in view, or the 345 pt is
  shown to be a fixture artifact.
- The follow fixture UI tests all pass with it, locally and in CI; the PR merges only
  then.
