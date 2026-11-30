# ADR-309: iOS feedback starts from durable transcript annotations

- **Status:** Accepted
- **Date:** 2026-11-29
- **Affects:** REQ-IOS-010, REQ-IOS-011, REQ-IOS-024, REQ-IOS-025, REQ-IOS-026; `IosDraft`, `IosDraftSubmission`

## Context

ADR-028 through ADR-030 give the iOS companion one feedback path: notes on lines of a file in a prose reader. A UX audit of the native client found that path unbuilt. The user rated it rare on the phone, and rated annotating passages of agent replies a core journey with no iOS requirement. That journey happens both while steering a running turn and while reading with poor connectivity.

Annotation needs an exact, selectable text range. Agent prose renders as inline-only Markdown, which the user reports as a full blocker to reading. The composer draft exists only in view state, so leaving a conversation or losing the process discards it.

The web client keeps pending annotations session-local (REQ-PF-020). A phone process is suspended and killed as a matter of routine, so session-local ownership would lose notes that the user considers written.

`Outbox.enqueue` returns an entry even when its disk write fails, so acceptance into the in-memory outbox does not establish that clearing the draft is safe.

## Options considered

1. **Build the file prose reader first** (ADR-030's path). It is fully specified, but serves the rare journey and depends on grounding and file browsing.
2. **Port the web's session-local annotations.** Matches the web exactly, but loses notes and draft text when iOS ends the process.
3. **Transcript annotations in a durable draft.** Serves the core journey and survives process death. It needs a crash-safe handoff between two durable owners, the draft and the outbox.

For the handoff in option 3:

- **One combined store** makes it atomic, but rewrites queued image payloads on every draft save and couples the outbox schema to the draft's.
- **Clear the draft after enqueue** can lose content, or duplicate it, when the process dies between the two writes.
- **Record the submission in the draft first, under the outbox entry's identity.** On relaunch the outbox's contents decide whether the submission is handed off or returned to editing.

## Decision

Choose option 3, with the recorded submission. Transcript annotations are the iOS feedback path. The file prose reader and its comments (REQ-IOS-019 through REQ-IOS-021, ADR-030) keep their contract and are deferred; `ios_prose_feedback.allium` is unchanged.

A draft belongs to one transcript row for life, like the session, outbox and snapshot. Two alternatives were rejected. A ProductConversation key is unknown to the session, because conversation payloads do not carry that identity; the key a draft received would depend on when the list loaded, and a composer choosing between two keys could switch while the user types. Moving a draft to the ProductConversation once its identity is known needs a second crash-safe handoff, with merging, renumbering and waiting states. Instead, the other non-empty drafts of a ProductConversation are shown read-only beside the composer, or in History, with their text copyable and their images shareable. Unresolved queue entries of rows whose composer is not shown appear in the same place, because a row's outbox would otherwise have no view after a continuation or Close.

Delivery waits until the outbox write and then the removal of the recorded submission are both durable. No entry can therefore be delivered, reconciled and pruned while a draft still claims its contents. When the draft's storage refuses the recorded submission, the send is refused and nothing is enqueued.

Each entry made from a recorded submission is marked until the server accepts it. Withholding is decided from that mark, not from the draft, so an unreadable or newer draft file cannot let the launch sweep deliver words that a later version would restore for editing. A delivery attempt loads the draft itself, so a queued message never waits for its conversation to be opened. Symmetrically, a send is refused while the outbox is unreadable, and Close is blocked while a submission is unresolved.

Deletion resolves every known row first and removes the draft files durably before it removes the relations that identify those rows, so an interrupted deletion can be retried. A row id used in place of a missing ProductConversation identity is never evidence that a ProductConversation is owned or was deleted. Cached data cannot show which identities are stand-ins, and a migrated root's real identity equals its row id, so the source of each relation is stored. The relation is also stored with the draft, because a list refresh forgets a deleted conversation before its drafts are removed. Lists omit conversations still being provisioned, so omission counts as deletion only for a relation that a list supplied.

A draft is one file. Saving text rewrites its staged images, up to the 20 MB attachment budget; saves are coalesced rather than splitting the file, because splitting it would make recording a submission non-atomic. Drafts are excluded from device backup, since restoring an old recorded submission could return words that were already sent.

Refusing and withholding sends delays a send on a device whose storage is failing, in exchange for never sending or restoring the same words twice.

The presentation matches the web's compact layout (ADR-305, REQ-PF-018, REQ-PF-019): a dock to write a note, one chip, one sheet, stable numbers, in-flight notes open read-only, and the same protection against a repeated tap. Native differences are the system selection and edit menu as entry point, the editor pushed inside the one sheet instead of replacing it, and durable ownership. Sent text follows the web's formatter so the agent receives one format.

A note anchors to a message, a text block and a UTF-16 range of that block's rendered text, plus the exact quotation. The quotation is the authority for what is sent; the range only locates the passage. Anchors need no WorkScope or revision binding, because a finalized message is not a mutable file.

The conversation list keeps its order and sections. The state indicator carries shape as well as color, rather than adding a "needs you" section. It shows no reason, because the list data carries none.

## Consequences

- **Positive:** The core feedback journey works offline, mid-turn and across process death, through the existing delivery path.
- **Negative:** The draft becomes a second durable store with its own schema, deletion fence and recovery rule. Only one submission can be unresolved at a time, so a send whose storage write keeps failing blocks the next one.
- **Negative:** iOS and web differ: notes written on the web do not survive a reload, and notes do not move between devices.
- **Negative:** An entry whose draft cannot be read stays queued until a version that can read it is installed, or the user clears local data.
- **Negative:** A draft does not follow a continuation. It stays with its row and is shown as a block on the next one; its images must be attached again.
- **Negative:** A draft whose row is deleted elsewhere while its relation is unknown stays on the device, unsent, until sign-out or clearing local data.
- **Negative:** While a draft file cannot be read, its conversation cannot be closed from the device, and an in-memory draft replaces it until the process ends.
- **Neutral:** No server, wire or database change. File-prose feedback remains specified and unscheduled.

## References

- [ADR-030](030_ios-prose-review-authority-survives-composer-handoff.md), [ADR-305](305_compact-annotations-use-a-chip-and-sheet.md)
- `specs/ios_client/requirements.md`, `specs/ios_client/ios_draft.allium`
- `specs/prose-feedback/requirements.md`, REQ-PF-018 through REQ-PF-020
- `formatAnnotatedMessage`, `formatInlineReaction`, `Outbox`, `VersionedDiskWriter`
