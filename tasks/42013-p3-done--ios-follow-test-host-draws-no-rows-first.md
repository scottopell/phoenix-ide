iOS unit tests: `TranscriptFollowTests.testReadingTheQueueBelowTheReplyIsNotMoved`, when it is the first test in the process on the simulator (iOS 26.5), shows a transcript with 40 queued messages that draws no rows at all, already at load: no text views, the offset at the bottom of an estimated 26,095 pt, the picture blank after 4 s. Main shows the same (same offset, no text views). Making the test window key and telling the scroll view's delegate about the move changed nothing. In class order, rows are drawn. In the app process, the `follow` fixture opened cold with a real outbox of 40 queued messages draws them (queued 30 to 39 on screen); there the queue is added just after the view appears, not before. The test skips, naming this task, when no rows are drawn at load. Find why the hosted transcript draws nothing in that case and remove the skip.

## Where this stands

The test no longer skips: it queues once the transcript is shown, as the app's queue is drawn, and passes when it is first in the process. `testATallQueueAtLoadIsDrawn` (fixture UI) shows that in the app a transcript first laid out with 40 queued messages draws them, on main as well.

Measured in the hosted test, first in the process with the queue there at load:
- the lazy stack estimates its content at 26,095 pt against about 5,000 real;
- the bottom anchor puts the viewport at that estimated bottom, where no row lies, so no row is realized and the estimate never corrects.

The single tall row of all that is below the reply drives the estimate.

Open: why the hosted test window behaves so while the app does not. Making the window key changed nothing. Two app-side fixes were tried and left out:
- Moving what is below the reply out of the lazy stack drew rows, but let a growing reply move a reader inside the queue.
- A `scrollTo("bottom")` on appear did not help.

## Resolution (2026-12-11)

The transcript no longer lays its rows out in a lazy stack (ADR-370): rows are cells of a collection view, so no content estimate can put the viewport where no row lies. `testReadingTheQueueBelowTheReplyIsNotMoved` queues its 40 messages before the transcript is shown again, with the workaround comment removed, and passes as the process's first test (3 of 3 runs).
