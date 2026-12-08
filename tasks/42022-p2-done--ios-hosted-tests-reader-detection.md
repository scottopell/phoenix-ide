# iOS hosted tests: reader detection is under-tested

`TranscriptScrollBridge.own` counts the transcript's own moves and takes each one
back with `DispatchQueue.main.async` twice. The hosted transcript tests that are
`async` (TranscriptFollowTests with queues, among others) run on the main actor and
wait with `RunLoop.main.run(until:)`; the main queue is not drained inside that, so
the count only grows during the test (seen as `own 4` and more in probe logs). Every
offset change the test makes itself, standing in for the reader, is then taken as
the transcript's own, and `readerSettled` / `readerLeftTail` are never reported.

## Done when

- The hosted tests drive the reader in a way the bridge sees as the reader's: wait
  so the main queue runs (for example `await Task.sleep` / `Task.yield` between
  layouts), or the bridge takes back its moves in a way the tests' run loop serves.
- A test asserts the count is back to zero after the transcript's own move settles,
  and at least one reader test fails if reader detection is removed.

## Outcome

`TranscriptScrollBridge.own` takes a move back after two Core Animation commits, in a run loop observer (and an animated one after 0.3 s by a run loop timer), which a main-actor task that runs the run loop is served by. `testAnOwnMoveIsTakenBackAndTheReaderIsSeenAfterIt` fails with the main-queue take-back; removing reader detection fails it, `testAMessageThatArrivesLeavesAReaderInPlace` and `testAReaderInsideALongReplyIsNotMoved`. Working reader detection exposed task 42023 (the bottom anchor undoes the reply's-end correction) in Mac Catalyst full-class runs.
