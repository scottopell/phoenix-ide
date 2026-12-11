# iOS: with a tall queue, the reply's-end correction is undone by the bottom anchor

Follow-up to 42012 (`tasks/42012-p2-done--…`, merged in #1409). The fix for 42012
follows the reply's end with `proxy.scrollTo("streaming", anchor: .bottom)` and,
after the layout, corrects the offset from where the bubble was drawn when that
scroll landed at the content's end (it does when the scroll also corrects the lazy
stack's estimate of the rows above).

## Mechanism

`.defaultScrollAnchor(.bottom)` also applies to content-size changes: it keeps the
distance to the content's end that SwiftUI last knew (42014's spike notes). The
correction is a UIKit `contentOffset` change, which SwiftUI does not take into its
own scroll state. After `scrollTo` landed at the end, SwiftUI's distance is 0, so on
the next content-size change it puts the view back at the end, past the reply,
with no move of the transcript's under way (probe: offset 5748 -> 7654.5 with the
content 7922 -> 8175, own moves 0).

Seen once reader detection works in hosted tests (42022): in Mac Catalyst
full-class runs, `testWithATallQueueAReplyEndingAtTheEdgeIsFollowedAndNotPassed`
fails (passes alone), which also likely explains #1409's first hosted CI failure.
Not fixed by: a second `scrollTo` after the layout, or deferring the first
`scrollTo` until after the commit; both still land at the end.

## First: does it reach users? (decides priority)

Reproduce in a real tall-queue reply on the iPhone simulator (fixture UI test or a
live server) and, if possible, a device: reply's end at the bottom edge, more than
half the view queued below, the reply keeps growing. If the view ends at the
queue's end, this goes ahead of 42021; if it only shows in Catalyst full-class
runs, 42021 first.

## Fix direction, and its risk

`ScrollPosition` (iOS 18) with `.scrollPosition($position)` and
`position.scrollTo(y:)` would move the view through SwiftUI's own scroll state, so
the size-change anchor would start from the corrected distance. That is the
difference from 42014, where `scrollPosition(id:anchor:)` only names a row to keep
and changed nothing measurable. Verify that premise in a spike before building on
it: after `scrollTo(y:)`, a content-size change keeps the reply's end at the edge.
If it does not, the remaining direction is following without the size-change
anchor (anchor only for the initial offset, all following by the transcript's own
scrolls), which 42014 found destabilizes following; that replaces the scroll
approach and needs a decision first. No timer or retry as a safety net.

## Done when

- The priority check above is answered and recorded here.
- With a tall queue, a reply ending at the edge stays followed over many growths
  in full-class hosted runs on Catalyst and the simulator, and in the fixture UI
  tests.

## Priority check: answered

On the iPhone 17 Pro simulator (iOS 26.5), with 42022's working reader detection,
five full-class runs of TranscriptFollowTests failed twice, both in
`testAQueueThatGrowsPastHalfIsNotFollowedAgainInThatReply` ("still the reply's end":
-96, the view at the content's end past the reply; and 50, then "the next reply
keeps the short queue in view": 89). Not Catalyst-only: this goes ahead of 42021.
Not yet checked on a device or with a live server.

## Diagnosis (in-memory trace, dumped only on failure)

- `testAQueueThatGrowsPastHalfIsNotFollowedAgainInThatReply`, the simulator and CI
  failure (1 in 8 simulator runs): not the bottom anchor. A false reader: SwiftUI
  moved the offset for the shrinking queue before reporting the content's size, the
  bridge took it for the reader's and stopped following, and the test's own return
  was then ignored against a stale size. Fixed in #1431 (the bridge observes sizes
  and decides moves without a gesture after the commit).
- `testWithATallQueueAReplyEndingAtTheEdgeIsFollowedAndNotPassed`: the bottom-anchor
  jump described above, seen only in Mac Catalyst full-class runs so far; it did not
  fail in 8 simulator full-class runs. What remains of this task is that case.

## Closed with the lazy stack (ADR-370 slice c)

The mechanism is `.defaultScrollAnchor(.bottom)` undoing a UIKit offset correction.
The collection transcript has no bottom anchor: one owner places the offset after a
layout pass. The tall-queue reply's-end cases run there in
`testWithATallQueueAReplyEndingAtTheEdgeIsFollowedAndNotPassed`,
`testWithATallQueueTheReplysEndIsFollowedAndNotPassed` and
`testDraggingDownIntoATallQueueReadsIt`.
