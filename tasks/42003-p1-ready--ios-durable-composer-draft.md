# iOS: durable composer draft (audit Phase 1a)

Typed text and staged photos live in `ConversationView` view state, so going back or losing the app discards them. Implement REQ-IOS-026 and `specs/ios_client/ios_draft.allium` (ADR-309), without the annotation UI.

## Scope
- New `Store/DraftStore.swift` on `VersionedDiskWriter`, one file per transcript row, like the outbox, with a stored Coordinator mark. `ComposerView` and `ConversationView` bind to the session's row.
- Read-only blocks for other non-empty drafts of the ProductConversation, above the composer and in `ProductHistoryView`, with Copy text, Discard and image viewing and sharing. Relations come from the list row map, cached history, or `GET /api/product-conversations/{row}`. The session never carries the identity: `init` and conversation payloads omit it.
- Recorded submission, delivery gate, relaunch recovery. `Outbox.enqueue` must report whether its write succeeded.
- `VersionedDiskSink.save` returns true for superseded writes and cannot tell them from real ones, and `remove` swallows errors: saves and removals both need receipts carrying the written revision.
- `Outbox.storageWritable` is fixed at init: reload it, or check the instance as well as the stored file, before admitting a send or deciding recovery. A successful drain write also resolves submissions.
- `OutboxEntry` gains an additive optional "from recorded draft" mark, kept until server acceptance. Both `ConversationSession.drainOutbox` and `AppModel.drainPersistedOutboxes` load the row's draft first. The sweep also visits rows that have a draft but no sendable outbox.
- Close and archive (`requireEmptyAggregateOutboxes`, `beginArchiving`) also block on a draft submission.
- Text saves are coalesced, because each one rewrites staged images (up to 20 MB). Files are excluded from backup and readable after first unlock.
- Sign-out and clear-cache confirmations in Settings name unsent drafts.
- Removal and fence on permanent deletion, by `removeProductHistoryLocally` and by the live path (`ConversationSession.handleHardDeletion` to `AppModel.handleHardDeleted`). The live path drops the session's conversation and outbox before its callback: resolve the rows and remove the draft files first.
- The same places also show visible outbox entries of known rows whose composer is not shown, with Copy text, image sharing, and Retry and Discard for failed ones.
- A draft stores its newest server-supplied relation and the source of it. `ConversationListStore.apply` drops a deleted conversation's row map before drafts are removed, so deletion and its retry read the stored relation.
- An unreadable or newer file is never written or removed by the in-memory draft that stands in for it. `VersionedDiskSink.remove` has no version check, so the store must not request it.
- `locallyOwnedOrdinaryAggregates` counts a draft only under a server-supplied ordinary relation, never under a stand-in row id and never the Coordinator's. After migration 070 a migrated root's ProductConversation id equals its row id, and `mergeAggregateProjection` stamps stand-ins, so neither equality nor a non-nil cached identity is evidence: only a stored source is.
- `NewConversationView`'s stored attempt stays separate.
- The stored schema includes annotations and the unfinished note from the start, empty until the annotation task, so that task needs no migration.

## Depends on
42007 (reconciliation deletes created conversations). It separates server-supplied identities from stand-ins, which the relations here build on.

## Coordination
PR 745 edits `ConversationView.swift`, `ConversationSession.swift` and `AppModel.swift`. Whichever lands second rebases.

## Done when
- Contract tests cover save and restore, newer-version fence, every write failure and process death point of the handoff, unreadable outbox, additions made during a submission, and deletion rejecting a late save.
- Delivery gate: draft unreadable or newer with a readable outbox, in an open conversation and in the sweep; the entry shows its reason and others still deliver; a missing draft releases it; acceptance clears the mark; unmarked entries wait only for their in-memory submission.
- Sweep: delivers without opening the conversation, with later text in the draft and with the entry's own submission; visits a draft holding a submission with a missing, empty or unsendable outbox.
- Unreadable or newer outbox: a send is refused with the draft kept; an existing submission is shown read-only, its text can be copied, and it is decided once readable.
- Recovery runs once per process: reopening a conversation whose entry is only in memory never returns it to editing.
- Unreadable or newer draft file: send, erase, discard, and the file becoming readable later leave it byte-identical and unloaded in that process; permanent deletion and sign-out remove it; Close is refused with the reason.
- Other rows' entries: sent on A, then rejected after A was continued or moved to History: the entry is shown with its text, images and reason, and discarding it admits Close. Withheld: shown with the reason; Close is admitted once it is released and delivered. An entry and its submission show once. A row with entries and no draft is looked up too.
- A row's own draft whose chat is refused offers Copy text, image sharing and Discard.
- Ownership: the composer stays on its row's draft when the list loads, the draft becomes empty, or a continuation appears.
- Blocks: shown above another row's composer, in History, and where no composer is shown; contents and Copy text complete, including the unfinished note and submission; Discard unavailable with a submission; images viewable and shareable; nothing appended.
- Lookup: a created row's stand-in relation is looked up after a list refresh and when any conversation opens; failure and not-found delete nothing; results from an earlier sign-in or cache generation are ignored; Ember's drafts are never looked up.
- Reconciliation keeps a Coordinator draft with and without a cached snapshot, a draft with unknown relation, a created row whose fresh list row names another identity (session, outbox, snapshot, draft, no tombstone), and a migrated root whose identity equals its row id, each before and after `init` updated the row and after relaunch from that cache; it also keeps a draft whose relation was learned after the list was requested, and one of a conversation still being provisioned; it still removes a migrated root that the server deleted.
- Deletion by SSE event, by definitive not-found, and through `removeProductHistoryLocally`, each with no draft, one draft, and drafts on several rows; after a list refresh that already dropped the conversation; a failed file removal or generation change leaves the stored relations and is retried, including after relaunch; an unrelated row deletes only its own draft.
- A failed file removal is not a receipt. A submission resolves through the drain's own write.
- Close and archive are blocked by a submission on any transcript; chat refused between record and enqueue returns the contents.
- Stored number high-water mark survives removal and relaunch, and restarts at 1 when empty.
- Superseded and failed writes never count as receipts. Over-budget returned images block the send. Read-only drafts reject edits.
- A UI test types, navigates back, reopens and finds the text, and again after relaunch.

## Leaves (one PR each)
- (a) Store and composer binding: `Store/DraftStore.swift` (`ComposerDraft`, `StoredDraft` with annotations, unfinished note, relation and submission in the stored shape from the start), saves within a second and at once on close, background and send, write receipts on `VersionedDiskWriter`, backup exclusion and first-unlock protection, the in-memory stand-in for an unreadable or newer file, and the composer's note when a draft is not saved.
- (b) Recorded submission: `Outbox.enqueue` reports its write, `storageWritable` reloaded, the "from recorded draft" mark, the drain loads the draft first, relaunch recovery. Until it lands, a crash between the queue write and the draft's clearing can leave sent text in the draft.
- (c) Relations and read-only blocks: stored relation and source, lookup by row id, blocks above the composer and in History, other rows' queue entries.
- (d) Removal on permanent deletion, sign-out and clearing local data; close and archive blocked by a submission.

## Status of (c) and (d)

Deferred. (c) was cut into four PRs, each stacked on the one before:
- c1: the stored relation and its source, from the list and Product History, and the Coordinator mark.
- c2: the lookup by row id.
- c3: the read-only blocks above the composer and in History.
- c4: other rows' queue entries in the same places.

c1 is written and parked as a draft PR (#1382, branch `claude/ios-draft-relations`). It stores data nothing reads until c2 to c4, so it is not to be merged before (c) resumes. c2 to c4 are not started.
