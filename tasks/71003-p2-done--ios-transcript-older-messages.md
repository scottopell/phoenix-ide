iOS: load a transcript's older messages: a reader scrolling back past the loaded window, and a citation to an older message.

## The gap

A reader cannot scroll back past the first window of a conversation opened fresh on this device. The cause is read from the code; it has not been checked on a device.
- The stream's init sends the latest aligned window, `DEFAULT_MESSAGE_HISTORY_LIMIT` = 50 (`read_stream_init_messages_with_tail` → `get_latest_aligned_messages`), with `transcript_coverage: "tail"` when older messages exist.
- `ConversationSession.reconcileTranscript` merges a `tail` window into what the device already cached.
- The app has no request for messages before its oldest. A conversation first opened on this device shows only its last ~50 messages. One opened earlier keeps what it cached then, with a gap if it fell behind by more than a window.

That is the bigger user-facing gap. The citation case is the same problem: a `@transcript:<id>#message-<id>` link to an older message opens the transcript and says the message is earlier than what's loaded (42008, #1534).

## What to build

One older-window path serves both cases.
- **Load older:** load the window before the oldest loaded message when the reader reaches the top (`GET /api/conversations/:id/messages/around/:sequence` with `before`, or the history endpoint's `before`), and keep the reading anchor (as the transcript does for rows inserted above, ADR-370).
- **Load a cited message:** resolve the cited message id to its sequence (find the endpoint the web uses; add one if none), load around it, and jump.
- **Session model:** `ConversationSession` assumes one contiguous tail (`reconcileTranscript`, the snapshot cache, `durableMessages`, the replay floor). Model loaded windows explicitly: either one contiguous range grown backward, which the scroll-back case needs, or disjoint ranges with a visible gap, which the citation case needs if it does not load everything between.
- **Decide and record:** whether the cited-message case loads the gap down to the tail, or shows a gap row.

## Done when

- A long conversation opened fresh can be read back to its first message.
- A citation to any message in it jumps there.
- Offline, what was loaded stays readable.
- The snapshot cache persists the windows without breaking older snapshots (versioned, as `conv-*` snapshots are).

## Outcome

- Load older: the transcript loads the 50 messages before its first one as the reader reaches its top, keeping one contiguous range grown backward and the reading anchor (#1538).
- A citation to a message older than what is loaded pages back with the same path, up to 5 windows or 1,000 messages; past that, with nothing older, or when a load fails, the reader is told the message is earlier than what is loaded. No gap row: the range stays contiguous.
