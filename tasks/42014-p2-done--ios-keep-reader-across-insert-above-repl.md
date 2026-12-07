iOS transcript (REQ-IOS-028): a reader inside a streaming reply is moved one row down when a message that does not end the reply arrives, such as a steering message or a user message from another device. `ConversationSession.applyLive(.message)` upserts any message, appended and sorted by sequence, and only an agent message ends streaming. So the new row lands above the streaming bubble, and UIKit does not compensate an insert above the visible area. On the hosted simulator the reply moved 74 pt, one row. Locally SwiftUI compensated in that run, so how far the reader moves varies by machine.

Design: keep the first visible row in place.
- The bubble reports its top in content coordinates, as it already reports its end.
- When a message arrives while reading and the reply's top is above the view's top (the reader is inside the reply), `Seen` records the top.
- In the bubble's next drawn callback, once the inserted row is laid out, shift the offset by how far the reply's top moved. This goes through `TranscriptScrollBridge.own`, so the shift is not read as the reader's.
- If the reply's top is in view, the first visible row is above the insert, and nothing is done.

Risks to check:
1. A frame drawn with the jump before the correction, if the geometry callback runs after the frame commits.
2. An inserted row far above the view is first given an estimated height and corrected later, so a second, smaller move may show.
3. A late message with a lower sequence, inserted further up the history, is not covered.

Done when the `follow` fixture's Steer test (`testASteerAboveTheReplyLeavesTheReaderInPlace`) passes without its `XCTExpectFailure`, a hosted test covers the same, and the known gap in `specs/ios_client/executive.md` is removed.

## Findings from a first attempt (reverted)

The design above was tried and does not work as written:
- The compensation shifted the offset whenever the reply's on-screen top moved while the offset stayed the same.
- The bubble's reported on-screen top jitters between layout passes. A hosted test logged -363, 38, -436, -46 for one insert.
- SwiftUI corrects the offset by itself as the lazy stack measures rows (2686 to 2212 in the same test). The manual correction fought these, oscillated, and the test still failed.
- Without any fix, in that hosted test (reply's start above the view, one message inserted above), the reply ended 210 pt *up* from where it was, not one row down. The lazy stack's own corrections dominate, so a manual offset shift cannot be computed from the inserted row's height.

Next approach: SwiftUI's own position keeping (`scrollTargetLayout` plus `scrollPosition(id:anchor:)`), not manual offsets. The UI test now reads until the reply's start is above the view, so the done-criterion matches the design's case.

## Findings from the SwiftUI position-keeping spike (branch claude/ios-scroll-position-spike, not merged)

- **The move comes from `.defaultScrollAnchor(.bottom)`,** which also applies to content-size changes. It keeps the distance to the content's end, so a row added above shifts the reader by that row plus the 52 pt margin under the "New messages" control. The same anchor does part of the following: limited to the initial offset (`for: .initialOffset`), 17 of 18 `TranscriptFollowTests` failed.
- **Dropping the size-change anchor only while something waits below (`newBelow`):** follow tests still pass, but the hosted insert test moves the reply 388 pt *down*. On the simulator, a reply that finishes in place now moves the reader (`testWhatArrivesByItselfIsFollowedOrOffered` failed 2/2), and the Steer test still fails.
- **`scrollTargetLayout` plus `scrollPosition(id:anchor:)`** changed nothing measurable.

Stopped by the time box's rule: the spike destabilized following. A fix likely needs the follow logic to stop relying on the size-change anchor first: following done wholly by this transcript's own scrolls, and the anchor kept only for the initial offset. That is a larger change than this task.

## Also: a reply growing above a reader in the queue

`testDraggingIntoATallQueueReadsIt` (UI) first watched a queued message while the reply grew 10 times above it, with the reader inside a queue taller than half the view. The message left the screen: content growing above a reader moves them, the same family as the insert. With 3 growths the drift was too small to see. The test now checks only that the reader is not pulled back to the reply and is reading. A fix here should cover growth above the reader as well as inserts.

## Outcome

- **A1** (`Transaction.scrollContentOffsetAdjustmentBehavior = .disabled` on the insert's transaction, one hour): the move fell from 230 pt to 144 pt on an iPhone 17 Pro simulator but did not go away. The lazy stack's later height corrections are outside that transaction. Dropped.
- **A2**, built: while a reply streams, a message that arrives without ending it is drawn below the streaming reply. When the reply ends, every message is in sequence order, as on the server, after a relaunch and on the web. A reader inside the reply may see the message move above it at that moment; Scott accepted that (option 1 of 3). The session records the newest message's sequence when a reply starts (`ConversationSession.streamStartSequence`).
- The growth-above-a-reader-in-the-queue case noted above is not addressed.
