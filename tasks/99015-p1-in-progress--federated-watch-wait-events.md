# Forward wait-state events over federated conversation watches

## Problem

A local `watch_conversation` tells the Coordinator when a watched conversation enters a task-approval wait (`awaiting_task_approval`, occurrence kind `task_approval_wait`) or a question wait (`awaiting_user_response`, occurrence kind `question_request`). A remote watch (`instance` = saved peer) only forwards `completed` / `failed` / `cancelled`. Waits are silently dropped. A Coordinator watching a remote worker therefore never wakes when that worker proposes a task or asks a question.

Where waits are produced today: `record_wait_entry_tx` (`crates/phoenix-db/src/coordinator_watches.rs`) writes only local `coordinator_watch_events`. Terminal facts reach peers through `append_terminal_tx` (`crates/phoenix-db/src/federation_subscriptions.rs`), called from `record_watch_event_with_response_tx`.

## Why this needs a protocol version

Every subscription wire type is closed (`deny_unknown_fields`, closed enums). The SQLite tables also restrict values with CHECKs: `federation_terminal_identities.occurrence_kind`, `federation_terminal_payloads.outcome` and `federation_received_facts`. Replay sequences must be contiguous (consumer `validate_response`), and an acknowledgement must name the next authorized fact.

That rules out two shortcuts:
- Adding a variant to the existing shapes would make old consumers fail to deserialize, and their sync would keep failing.
- Hiding wait events from old consumers would leave holes in the sequence.

So a wait event may exist only on a subscription whose consumer said, when it created the subscription, that it understands waits.

## Design

1. **Event profile per subscription.** The profile is `terminal_v1` (today's behavior) or `terminal_and_waits_v2`. Store it as a `NOT NULL` CHECK column on producer `federation_subscriptions` and consumer `federation_remote_subscriptions`. Existing rows get `terminal_v1`. That default is correct, not invented: those rows were created under v1, so no extra migration is owed. The profile never changes after creation, and there is no in-place upgrade. To get wait events on an existing watch, unwatch and watch again. The receipt and the remote `list_watched_conversations` rows show the profile.
2. **New v2 endpoints; v1 frozen.** Add `/api/federation/peer/subscriptions/v2/{create,replay,authorize}`. Unsubscribe is shared because its shape is unchanged. v1 request and response types stay byte-identical; add golden JSON fixtures to prove it. The v2 wire types are new closed types with a typed body, e.g. `Terminal { occurrence, outcome } | TaskApprovalWait { occurrence_id } | QuestionWait { occurrence_id }`, so a wait cannot carry a terminal outcome. v2 handlers must never return 404 or 405 for domain errors.
3. **Negotiation on the consumer.** `create_saved_peer_subscription` tries v2 create first. On exactly HTTP 404 or 405 it sends v1 create to the same peer with the same subscription UUID and records `terminal_v1`. That is a protocol downgrade, not a local or other-peer fallback, so REQ-FED-002 holds. A 401 keeps today's revocation handling; any other error fails. After creation, sync, replay and authorize use the profile's endpoints, so an old peer is never probed again.
4. **Producer.** `record_wait_entry_tx` also appends a federated wait event to every active `terminal_and_waits_v2` subscription on the product, in the same transaction and with the same occurrence identity as the local event: the question `request_id` when one exists, else the UUID allocated atomically. Wait events share the subscription's sequence, the backlog event and byte bounds, the gap tombstone, the 30-day evidence lifetime, authorization, terminal-prefix settlement and continuation following. They have no continuation state, and they do not update `federation_terminal_current`. The create and gap snapshots keep reporting `nonterminal` during a wait. Calling v1 replay or v1 authorize on a v2 subscription gets a closed 409, never a v1 response with holes. Calling v2 create with the UUID of an existing v1 subscription is a binding conflict.
5. **Persistence.** Rebuild `federation_terminal_identities`, `federation_terminal_payloads` and the consumer's `federation_received_facts` with wider CHECKs that pair kind with outcome. Follow the precedent in `migrations/federated_subscription_terminal_cancellation.sql` and recreate dependent triggers and foreign keys. Add a constraint or trigger that rejects a wait event on a `terminal_v1` subscription. Add a migration test that runs over pre-existing v1 rows.
6. **Coordinator presentation.** Wait notifications get their own framing, separate from the terminal and gap text in `drain_notifications`. The framing says:
   - this is a wait, not execution or task completion;
   - the wait may already be resolved, so check `read_conversation` with `instance`;
   - the conversation and transcript IDs are asserted by the authenticated peer.

   The JSON literal carries `instance_id`, `product_conversation_id`, `subscription_id`, `source_transcript_id`, event ID, sequence and occurrence kind/ID. Do not send question text, task plan text or other text written by the peer's agent; a peer-written reason string is also out. Update the UI event card in `api/event_presentation.rs` and `ConversationEventCard.tsx`, then run `./dev.py codegen`.
7. **Unknown or invalid data from a peer.** A response that does not decode or validate is rejected as a whole: nothing is staged, the cursor does not move, and sync is retried later. One bad subscription must not block the others in the same sync batch. Any future event class needs a new profile, not a new variant inside v2.

## Out of scope

- Native remote `approve_task` or `answer_conversation_question`.
- Changes to local watch semantics.
- Changes to local question ownership (`monitored_product_conversations`).
- In-place profile upgrade.
- Supporting a consumer downgrade with live v2 subscriptions. Downgrade requires a database restore per `specs/compatibility`. The v1 409 described above only stops such a downgrade from corrupting state.

## Specs and docs

- `requirements.md`:
  - REQ-FED-009/010: remote watches report waits on the v2 profile.
  - New REQ-FED-029: remote wait events, their payload and their framing.
  - New REQ-FED-030: the event profile, the v2 endpoints, the 404/405-only downgrade at create, frozen v1, and the v1 409 on v2 subscriptions.
  This is the explicit mixed-version promise that the AGENTS compatibility rule requires.
- `federation.allium`:
  - a profile on `RemoteSubscription`;
  - a wider outcome on `RemoteEvent` and `ConsumerEvent`;
  - `AppendRemoteEvent` requires a profile that admits the event's class;
  - an invariant: no wait event on a `terminal_v1` subscription.
  Run `allium check`.
- `executive.md`, plus a `threat-model.md` row: no peer-authored text crosses, and identifiers are labelled as asserted.
- A new ADR (next number after 365) on profile negotiation and why v1 stays frozen.
- Check that REQ-CEVT-008 ("terminal-fact v1 SHALL remain unchanged") still holds.
- Update the `watch_conversation` description in `coordinator_tools.rs` and the assertion in `tool_surface_inventory.rs`.
- Run the `specs/AUTHORING.md` pre-flight.

## Tests

- **Domain and wire:** golden v1 fixtures; v2 shapes reject unknown fields and variants and invalid kind/outcome pairs.
- **DB, producer:** a wait is appended only to v2 subscriptions; exactly one event per wait occurrence; re-persisting the same wait adds nothing; re-entering a wait adds a new event; ordering with terminal facts in one subscription; waits count toward backlog bounds and trigger a gap; evidence expiry and release; authorization of a wait fact; the v1 409 on a v2 subscription; the migration over v1 rows.
- **DB, consumer:** staging and deduplication of waits; a conflicting replay of the same event identity fails without mutation; the cursor advances only on acceptance; terminal-prefix settlement after a gap with mixed wait and terminal facts; restart durability; unsubscribe and revocation suppression.
- **Two-instance end to end** (`api/federation_two_instance/subscriptions.rs`):
  - remote task-approval wait, then question wait, then completion, delivered in order to the Coordinator exactly once, including across a continuation into a new transcript;
  - new consumer with an old producer (v2 routes return 404) falls back to v1 and still delivers terminal facts;
  - old consumer with a new producer (raw v1 requests) gets terminal facts only and byte-identical v1 shapes;
  - an unknown variant from a peer leaves state unchanged and other subscriptions keep syncing;
  - unwatch suppresses a pending wait;
  - a 401 is still handled as revocation.
- **Presentation:** the wait text never says completion; no peer-authored text appears; identifiers are labelled as asserted.

## Delivery

Branch from latest `origin/main` (`52c373353`). Run `./dev.py check` until clean, push, and open a PR against `scottopell/phoenix-ide` written in the prs-for-busy-folks style. Watch hosted CI until every required check is green on the exact final head SHA. Run independent adversarial and Codex reviews and repeat until there are no actionable findings and no unresolved threads.

Do not merge, deploy or release. Do not touch `/home/bits/dev/phoenix-ide`, `~/.phoenix-ide` or any other repo. Fix routine failures without asking. Stop only for an external blocker or a material product decision.
