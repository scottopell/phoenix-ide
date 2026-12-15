# iOS: sent text stays in the composer until the reply streams

Reported from TestFlight: after tapping Send, the sent text stays in the message field until the agent's reply starts streaming.

## Ruled out

- **Clearing waits on the network:** no. `ConversationSession.sendDraft` clears the draft once the message is durably queued on the device (`enqueueDurably`, then the submission moves to clearing), before any request to the server.
- **Simulator, XCUITest typing:** no repro on main (3f26894e8), iPhone 17 Pro, against the dev server. The field was empty at the first sample, 0.55 s after Send, while the agent was already working.
- **Simulator, real software keyboard:** no repro, with keys tapped one at a time so autocorrect and QuickType are active.
  - Send tapped with an inline autocorrect pending ("wit" with "with" offered): the field was empty by 0.46 s.
  - Send tapped right after accepting a QuickType suggestion: the field was empty by 0.42 s.
  - In both cases it stayed empty for the 12 s sampled.

## Blocked on

A repro on a device. Still untried: dictation, a hardware keyboard, and real-device timing. A device step was added to the device checklist. If it reproduces, the likely fix is to commit the field's pending text before clearing it, or to clear through the text view rather than only through the binding.

## Fixed by analysis

Sending while a turn runs (a steering message) left the words in the field until a chain of main-actor hops reached `recordSubmission`: the tap's Task, `sendDraft`, then the row's handoff gate. Each hop waited behind the stream's SSE and layout work. Send now moves the words into the submission inside the tap handler (`takeDraftForSend`), before any wait. Only the write and the queueing are awaited (`sendTaken`). The field is also made anew on each send, keeping focus. See `DraftSubmissionTests.testSendEmptiesTheDraftBeforeAnyWait`.
