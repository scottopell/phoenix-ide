# ADR-408: Dictate into a draft on an explicitly selected host

- **Status:** Accepted
- **Date:** 2026-12-28
- **Affects:** REQ-VOICE-001–011, REQ-IOS-032, REQ-IR-009

## Context

A phone can use an Apple Silicon Mac running Phoenix, while a Mac client can be connected to a CPU-only workspace. A working chat connection says nothing about speech support. The user needs to know where audio goes and retain control over what becomes a message.

## Options considered

- Browser recognition works without host setup but may transmit speech before Stop. The browser chooses the service.
- Live partial transcription gives earlier feedback but can race edits, navigation and a new recording.
- Buffer a bounded clip in the foreground and insert one final result. This works with offline batch models and lets the user cancel before transmitting audio, at the cost of waiting after Stop.

## Decision

Use buffered dictation for Phoenix models. Offer only enabled, loadable models, naming the processing location. Bind each clip and retry to that choice. Use the authenticated connected host or, in the Mac app, the separately enabled local worker. Do not infer a route from chat credentials or federation. Keep live browser recognition separate and require fresh confirmation of its different privacy behavior each time.

## Consequences

A 60-second mono clip occupies at most 1.92 MB of PCM. A short-lived offline process avoids a resident service and audio files but pays model startup latency. The host can decline concurrent work. Stop requests final text; Escape abandons dictation. A late result cannot overwrite newer work. Insertion is undoable and sending remains explicit. Cancelling after transmission cannot recall bytes already sent.
