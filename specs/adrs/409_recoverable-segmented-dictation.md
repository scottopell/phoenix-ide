# ADR-409: Journal foreground speech on the capture device and process bounded segments

- **Status:** Accepted; supersedes the volatile buffer, fixed recording length and live-mode confirmation in ADR-408
- **Date:** 2026-12-30
- **Affects:** REQ-VOICE-001–013, REQ-IOS-032

## Context

A single message can take tens of minutes to dictate. A short request bound protects a transcription worker, but applying that bound to a recording discards an important use case. A network failure, suspension or slow worker must not lose the beginning of a take. A live preview must not put provisional text in the draft.

## Options considered

1. Keep the whole clip in memory and raise every timeout. Memory grows with duration, reload loses speech and retry repeats all work.
2. Stream unconditionally. This exposes audio to the connected host before Stop and excludes batch-only engines.
3. Journal local audio and process a sequence of bounded batch requests. This requires explicit deletion and recovery semantics, but works on installed engines without adding host storage or moving audio between destinations.

## Decision

Choose the third approach. Keep one owner of a take at a time. Identify chunks by contiguous sample positions. Prefer speech pauses rather than exact time boundaries. Retry the same uncommitted range, not the completed prefix. Keep an explicit marker for any part the user chooses to leave unrecognized. Require review for forced cuts, incomplete storage and recovered drafts.

Show destination and model inline rather than adding transmission confirmations. Only the selected local engine may preview a buffered take before Stop. Browser-managed live speech is a separate explicit choice, not a fallback. No background recording or automatic resumption.

## Consequences

PCM requires about 1.92 MB per minute before storage overhead. Browser storage can be cleared or evicted. A crash can lose the tail not yet committed; the microphone cannot replay it. The app should preserve and offer the saved prefix, not promise lossless recovery of unseen input. Client storage is local to its browser origin and device; it is not a server recording archive. A timeout after dispatch may repeat inference, but never inserts a duplicate response. A changed local runtime requires an explicit new recovery action; it cannot inherit a pending request.
