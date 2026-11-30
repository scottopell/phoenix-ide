# iOS: durable composer draft (audit Phase 1a)

Typed text and staged photos live in `ConversationView` view state, so going back or losing the app discards them. Implement REQ-IOS-026 and `specs/ios_client/ios_draft.allium` (ADR-309), without the annotation UI.

## Scope
- New `Store/DraftStore.swift` on `VersionedDiskWriter`, keyed by `Conversation.aggregateIdentity`. `ComposerView` and `ConversationView` bind to it.
- Recorded submission, delivery gate, relaunch recovery. `Outbox.enqueue` must report whether its write succeeded.
- `VersionedDiskSink.save` returns true for superseded writes and cannot tell them from real ones: receipts need the written revision.
- `OutboxEntry` gains an additive optional draft identity, kept until server acceptance. Both `ConversationSession.drainOutbox` and `AppModel.drainPersistedOutboxes` withhold an entry that names an unread draft or an unresolved submission.
- Close and archive (`requireEmptyAggregateOutboxes`, `beginArchiving`) also block on a draft submission.
- Text saves are coalesced, because each one rewrites staged images (up to 20 MB). Files are excluded from backup and readable after first unlock.
- Sign-out and clear-cache confirmations in Settings name unsent drafts.
- Removal and fence on permanent deletion (every path through `removeProductHistoryLocally`, with or without a draft), sign-out and cache clearing. Transcript-row draft moves to the ProductConversation when its identity appears.
- The stored schema includes annotations and the unfinished note from the start, empty until the annotation task, so that task needs no migration.

## Coordination
PR 745 edits `ConversationView.swift`, `ConversationSession.swift` and `AppModel.swift`. Whichever lands second rebases.

## Done when
- Contract tests cover save and restore, newer-version fence, every write failure and process death point of the handoff, unreadable outbox, additions made during a submission, and deletion rejecting a late save.
- Delivery gate: draft unreadable or newer with a readable outbox, in an open conversation and in the launch sweep; the entry shows its reason; a missing draft releases it; acceptance clears the identity; memory-only entries carry none.
- Unreadable or newer outbox: a send is refused with the draft kept; an existing submission is shown read-only, its text can be copied, and it is decided once readable.
- Recovery runs once per process: reopening a conversation whose entry is only in memory never returns it to editing.
- Move: both drafts populated, both with unfinished notes, numbers kept and appended, blocked by a submission on either side, and process death before and after each write appends once.
- Close and archive are blocked by a submission on any transcript; chat refused between record and enqueue returns the contents.
- Stored number high-water mark survives removal and relaunch, and restarts at 1 when empty.
- Superseded and failed writes never count as receipts. Over-budget returned images block the send. Read-only drafts reject edits.
- A UI test types, navigates back, reopens and finds the text, and again after relaunch.
