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
