# ADR-350: The iOS queue latch stays view state, outside the follow state

- **Status:** Accepted
- **Date:** 2026-12-02
- **Affects:** REQ-IOS-028

## Context

The iOS transcript decides whether it follows its tail in `TranscriptScroll`, a small state type changed only by events: the reader moved, or the transcript was taken to its end. It lives in a reference box outside SwiftUI state, because writing SwiftUI state from the scroll view's geometry left the next growth unfollowed on iOS 26.2 built with the iOS 18.5 SDK.

A second rule says that once what is queued below a reply grows past half the view, only the reply's end is followed for the rest of that reply. The plan was to fold this latch into `TranscriptScroll` too.

With the latch in the box, a reader 300 pt above the end of a 40-message queue saw the transcript move as the reply grew, when an earlier test had run in the same process. Nothing in the follow code scrolled. With the latch as `@State` passed to the streaming bubble, the bubble is drawn again when the queue is first measured, and the lazy stack's height estimate comes out different (27,785 pt against 25,304 pt in the test). Without that redraw, a later correction of the estimate is applied from the offset SwiftUI last placed, and the reader's view moves. A dummy state written at the same moment and passed to the bubble made it pass. The same write, not passed to the bubble, did not.

## Options considered

1. **Latch in `TranscriptScroll`.** One place for the follow rules. Loses the redraw, and a reader inside the queue can be moved.
2. **Latch as view `@State`, passed to the bubble by value.** This shape has passed CI. Keeps the redraw. The follow rules live in two places.
3. **Keep option 1 and test with a real drag.** Might show the move is specific to the test setting the offset directly. More work, and the redraw that keeps the estimate in step would still be gone.

## Decision

Choose option 2. `TranscriptScroll` holds only whether the transcript follows. The queue latch is `@State` in `ConversationTranscriptView`, set when the queue grows past half the view during a reply, cleared when the reply changes, and passed to `StreamingBubble` as a value.

## Consequences

- Moving the latch into `TranscriptScroll` or another reference type looks like a simplification and brings the move back. `TranscriptFollowTests.testReadingTheQueueBelowTheReplyIsNotMoved` catches it when it runs after another test in the class, not alone.
- The guarantee rests on SwiftUI's lazy stack behavior, not on a documented contract. A SwiftUI change can break it in either direction.
