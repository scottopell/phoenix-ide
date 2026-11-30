# iOS: durable composer draft (audit Phase 1a)

Typed text and staged photos live in `ConversationView` view state, so going back or losing the app discards them. Implement REQ-IOS-026 and `specs/ios_client/ios_draft.allium` (ADR-309), without the annotation UI.

## Scope
- New `Store/DraftStore.swift` on `VersionedDiskWriter`, keyed by `Conversation.aggregateIdentity`. `ComposerView` and `ConversationView` bind to it.
- Recorded submission, delivery gate, relaunch recovery. `Outbox.enqueue` must report whether its write succeeded. `AppModel.drainPersistedOutboxes` must honour recorded submissions.
- Removal and fence on permanent deletion, sign-out and cache clearing. Transcript-row draft moves to the ProductConversation when its identity appears.
- The stored schema includes annotations and the unfinished note from the start, empty until the annotation task, so that task needs no migration.

## Coordination
PR 745 edits `ConversationView.swift`, `ConversationSession.swift` and `AppModel.swift`. Whichever lands second rebases.

## Done when
- Contract tests cover save and restore, newer-version fence, every write failure and process death point of the handoff, unreadable outbox, additions made during a submission, and deletion rejecting a late save.
- A UI test types, navigates back, reopens and finds the text, and again after relaunch.
