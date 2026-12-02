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
