# HTTP API

## User Story

As a frontend client, I need a well-defined HTTP API so that I can create conversations, send messages, receive real-time updates, and manage conversation lifecycle.

## Requirements

### REQ-API-001: Conversation Listing

WHEN client requests conversation list
THE SYSTEM SHALL return active conversations ordered by last update
AND include conversation ID, slug, working directory, state, and timestamps
AND leave the continuation summary out of the state of a conversation that has already continued, in both the active and archived lists
AND represent it there as an absent field rather than an empty one, while exact conversation reads and streams keep carrying it

WHEN the client requests History conversations
THE SYSTEM SHALL return closed conversations separately from Open conversations

WHEN the client requests `GET /api/product-conversations` with `lifecycle=all` or without `lifecycle`
THE SYSTEM SHALL list the Open and closed ordinary product conversations

WHEN `lifecycle` has any value other than `all` or `open`
THE SYSTEM SHALL answer 400

WHEN the client requests `GET /api/product-conversations` with `lifecycle=open`
THE SYSTEM SHALL list no closed ones and SHALL read none of their transcripts to do so
AND SHALL return the number of closed ones as `history_count`, as it does with `lifecycle=all`
AND SHALL still return the Ember entry, without adding named Coordinators to that entry or the ordinary list

WHEN the client requests to mark a closed ordinary ProductConversation unread
THE SYSTEM SHALL answer 200 with read state `read` and store nothing (REQ-CONV-027)

WHILE no visible surface lists closed conversations
THE web client SHALL request only Open product conversations

WHEN the server projects aggregate lifecycle to streaming clients
THE SYSTEM SHALL use the product-conversation Open/History lifecycle carrier consistently as the authoritative stream/list lifecycle fact
AND SHALL NOT require a separate row-local `conversation_became_terminal` event for reconnect or listing correctness

**Rationale:** Users need to see and navigate their conversations.

---

### REQ-API-001A: Recent Conversation Location Suggestions

WHEN a client requests working-directory suggestions for new conversation creation
THE SYSTEM SHALL return server-side repository locations derived from surviving Open or History conversation activity and any surviving WorkScope attachment or pre-scope provisioning evidence that still resolves to a present server-side repository management-root locator
AND SHALL return at most one current management-root path per hidden `GitRepository` rather than a Phoenix-managed worktree path or arbitrary in-repository working directory
AND SHALL collapse linked worktrees attached to the same hidden `GitRepository` into one suggestion
AND SHALL keep separate local clones as separate suggestions even when their remotes, names, or commit graphs match
AND SHALL allow an unresolved Git-backed creation failure to contribute only through still-surviving conversation-side evidence that resolves to a present management-root locator
AND SHALL order suggestions first by the number of distinct surviving Open or History conversations supporting the hidden `GitRepository` and then by the most recent supporting conversation or WorkScope activity
AND SHALL NOT require or expose a Project or user-visible Repository collection
AND SHALL treat each returned path as a server-filesystem locator rather than as client-local filesystem identity

**Rationale:** Clients need a portable way to offer useful recent server locations without restoring the retired Project API collection or pretending server paths belong to the viewing device.

---

### REQ-API-002: Conversation Creation

WHEN client requests new conversation with working directory path
THE SYSTEM SHALL validate path exists and is a directory
AND create conversation with unique ID and human-readable slug
AND return the new conversation details

WHEN generating slug
THE SYSTEM SHALL use format: `{day-of-week}-{time-of-day}-{word}-{word}`
WHERE day-of-week is from user's local timezone (monday, tuesday, etc.)
AND time-of-day is morning/afternoon/evening/night based on local hour
AND words are random dictionary words

WHEN path validation fails
THE SYSTEM SHALL return error without creating conversation

**Rationale:** Users start new conversations from specific directories. Time-based slugs help users locate recent conversations; random words ensure uniqueness.

---

### REQ-API-003: Message Retrieval

WHEN client requests complete conversation history for lazy expansion or deep-link navigation
THE SYSTEM SHALL return all messages in sequence order
AND include message type, content, timestamps, and display data
AND include current conversation state and context window usage

**Rationale:** SSE init owns initial metadata and the newest bounded transcript tail. REST retrieval remains available for older server-owned history when the reader or a deep link requires it; reconnect synchronization is owned by the SSE event cursor rather than transcript message floors.

---

### REQ-API-004: User Actions

WHEN client sends chat message while conversation is idle or in error state
THE SYSTEM SHALL forward message to state machine for processing
AND return acknowledgment immediately

WHEN client sends chat message while agent is busy and accepts steering
THE SYSTEM SHALL durably queue the message as steering and report that admission outcome

WHEN the target cannot accept direct input or steering
THE SYSTEM SHALL return the applicable admission refusal without claiming delivery

WHEN a client sends chat with inline images to a target that supports attachments
THE SYSTEM SHALL accept base64-encoded image data in the message payload. Named Coordinator chat does not accept attachments (REQ-API-037).

WHEN client requests cancellation
THE SYSTEM SHALL forward cancel event to state machine
AND return acknowledgment

**Rationale:** Users interact with the agent via messages and can interrupt operations. Direct delivery, steering admission, and refusal are distinct outcomes.

**REQ-API-004a: Occurrence-bound cancellation**

WHEN an owner submits Stop with a direct-turn occurrence precondition
THE SYSTEM SHALL carry that same turn identity and generation from admission through cancellation custody
AND SHALL acknowledge a retired or unavailable occurrence as a no-op without interrupting successor work or selecting another target.

WHEN an owner submits Stop with a resident execution occurrence precondition
THE SYSTEM SHALL compare it with the resident execution before applying cancellation effects
AND SHALL acknowledge a retired or unavailable occurrence as a no-op without starting recovery or selecting another target.

An ordinary steering launch and a fresh continuation retry admission establish new resident occurrences. Automatic retries within the same execution retain its occurrence. Replacing the runtime does not transfer a resident occurrence to the replacement.

WHEN an owner submits Stop with a provisioning occurrence precondition
THE SYSTEM SHALL cancel only the matching cancellable creation job
AND SHALL acknowledge a retired or unavailable job as a no-op without interrupting successor work or selecting another target.

Worker claims and scheduled retries do not change the provisioning occurrence.

WHEN an exact Stop request has a missing or invalid precondition
THE SYSTEM SHALL reject the request without treating it as legacy Stop.

Exact Stop uses `application/vnd.phoenix.exact-stop+json` with a JSON `expected_occurrence` string. The occurrence is an opaque precondition, not proof of authorization. The legacy request does not use that media type and retains transcript-targeted Stop semantics. A Stop acknowledgement is not proof of terminal settlement.

WHEN an owner transcript stream emits a cancellable phase for a materialized direct turn, resident execution, or provisioning job
THE SYSTEM SHALL include the opaque `stop_occurrence` in that phase's state object in the init or state-change event when the pairing is established
AND SHALL retain the original pairing when replaying a buffered state change.

WHEN owner init supplies a phase paired with a Stop occurrence after capturing the pending-event frontier
THE SYSTEM SHALL retain that pair while folding the captured events, without skipping their sequence consumption or unrelated effects.

WHEN the browser submits Stop from a rendered conversation phase
THE SYSTEM SHALL use the occurrence presented with that phase, without falling back to a transcript-targeted request when the occurrence is absent or retired.

Shared and peer reads do not expose the Stop occurrence.

---

### REQ-API-005: Real-time Streaming

WHEN client connects to conversation SSE stream without a replay cursor
THE SYSTEM SHALL send an init event containing authoritative conversation metadata, current state, agent_working status, the newest bounded transcript tail, exact transcript coverage, and the last applied event sequence
AND mark transcript coverage `complete` when the bounded selection contains the entire transcript
AND mark transcript coverage `tail` when older persisted messages precede the bounded selection
AND stream new messages as they are persisted
AND stream state changes as they occur

WHEN LLM is generating a response
THE SYSTEM SHALL stream token events to connected clients as text is produced
AND include a request identifier so clients can correlate tokens with the in-flight request

WHEN client reconnects with `after_event_sequence` and a matching transcript generation
THE SYSTEM SHALL replay events after that event cursor
AND MAY omit persisted transcript messages from init
AND SHALL mark transcript coverage `preserve` when the client must retain its existing transcript coverage
AND then stream new messages normally

WHEN multiple clients connect to same conversation
THE SYSTEM SHALL broadcast updates to all connected clients

WHEN client reconnects after a connection drop during LLM generation
THE SYSTEM SHALL show one of two consistent states:
- The complete finalized message, if generation completed during the outage
- An accurate in-progress state with activity indication, if generation is still running
AND SHALL NOT show partial or duplicate content from the interrupted stream

WHEN client reconnects during a tool round before its checkpoint persists
THE SYSTEM SHALL include the in-flight assistant message (containing the LLM's text and any pending tool_use blocks) in the init payload
AND SHALL surface the current tool execution state via the state_change event delivered in init's pending_events
AND SHALL preserve accepted sibling output available before the whole round checkpoint
AND SHALL scope tool activity and output to the exact owning assistant message when a provider reuses a tool ID
SO THAT the user sees the active tool render in the main message list rather than a blank gap until the tool round completes

**Rationale:** Users expect real-time feedback during agent execution. Token streaming provides immediate evidence that the system is working. The event cursor enables seamless reconnection without a separate fetch request, while transcript generation proves whether existing client coverage can be preserved. Exact coverage keeps lazy older-history loading correct. The in-flight-assistant-message coverage on reconnect closes the symmetric gap during tool execution: without it, a reconnect between "LLM finished, tool started" and "tool finished, checkpoint persisted" would blank out the assistant's message and the tool card.

---

### REQ-API-011: Granular State Change Events

WHEN conversation transitions to any new state
THE SYSTEM SHALL emit a state_change SSE event
AND include the state name and relevant state_data

WHEN state is `tool_executing`
THE SYSTEM SHALL include in state_data:
- current_tool: {name, id} of the representative unresolved call
- remaining_count: number of other unresolved calls, including ordinary siblings already running
- completed_count: number of accepted tool results this turn

WHEN ordinary foreground siblings overlap
THE SYSTEM SHALL retain these state fields and the existing SSE event shapes
AND SHALL report genuine per-call starts through the existing tool-start observations
AND SHALL NOT present unresolved membership alone as proof that a call has started.

WHEN state is `llm_requesting`
THE SYSTEM SHALL include in state_data:
- attempt: current retry attempt number (1 for first try)

WHEN state is `awaiting_sub_agents`
THE SYSTEM SHALL include in state_data:
- pending_count: number of sub-agents still running
- completed_count: number of sub-agents finished

**Rationale:** Users need accurate progress while several calls overlap. Unresolved membership, genuine starts, and accepted results communicate different facts without treating the representative call as the only running tool.

---

### REQ-API-006: Conversation Lifecycle

WHEN the client requests Close conversation
THE SYSTEM SHALL transition the conversation from Open to History through the explicit Close flow
AND run the resource-cleanup cascade required by that Close flow

THE SYSTEM SHALL NOT expose `archive`, `unarchive`, `abandon`, or `mark_merged` as current ordinary lifecycle write operations

WHEN the client requests delete for a conversation whose creation never finished
THE SYSTEM SHALL discard it
AND SHALL refuse every other conversation with a client error (REQ-BED-031B)

WHEN the client requests rename with a new slug
THE SYSTEM SHALL update the slug if it is not already taken

**Rationale:** Users manage conversation lifecycle through Open, Close, and History. The API should expose the same unified product model rather than preserving obsolete lifecycle verbs as current writes.

---

### REQ-API-007: Slug Resolution

WHEN client resolves a conversation route by slug or ID
THE SYSTEM SHALL return the authoritative conversation ID and canonical slug
AND SHALL NOT duplicate conversation metadata or transcript content in the route response

WHEN slug does not exist
THE SYSTEM SHALL return 404 error

WHEN a conversation route cannot answer for the conversation it was given
THE SYSTEM SHALL answer 404 only when that conversation does not exist or is not available through that route
AND SHALL answer a server error when the database cannot say

**Rationale:** Human-readable URLs improve usability over opaque IDs. Narrow route resolution chooses the SSE stream identity while SSE init remains the single authoritative owner of initial metadata and transcript content.

---

### REQ-API-008: Directory Browser

WHEN client requests directory validation for conversation creation
THE SYSTEM SHALL check if path exists and is a directory
AND return validation result with error message if invalid

WHEN client requests directory listing for path browser UI
THE SYSTEM SHALL return entries with name and is_directory flag
AND handle permission errors gracefully

**Rationale:** Conversation creation UI needs to validate and browse filesystem to select working directory.

---

### REQ-API-009: Model Information

WHEN client requests available models
THE SYSTEM SHALL return list of model IDs that are currently usable
AND indicate which model is the default

**Rationale:** UI displays model selection; only shows models with valid API keys configured.

---

### REQ-API-010: Static Assets

WHEN client requests path not matching API routes
THE SYSTEM SHALL serve embedded frontend assets
AND apply appropriate cache headers

**Rationale:** Single binary deployment includes frontend; no separate static file server needed.

---

### REQ-API-012: Reconnect Replay Buffer

WHEN the server emits a replayable non-Message SSE event (token, state_change, message_updated, agent_done, conversation_update, conversation_became_terminal, product_conversation_lifecycle, continuation_boundary, work_scope_update, error, browser_session_state, rate_limit_snapshot, llm_first_byte, llm_attempt, sub_agent_activity)
THE SYSTEM SHALL retain the event in a root-keyed in-memory ring buffer until the next persisted transcript-anchor broadcast replaces it (anchor reset)

WHEN the server emits `steer_message_queued` or `steer_message_cancelled`
THE SYSTEM SHALL broadcast the event live at the current stream watermark without allocating a new cursor position or retaining its payload in the replay ring
AND SHALL reconstruct the complete current steering queue from durable state in every authorized init snapshot
SO THAT missed live mutations converge on reconnect without retaining private or attachment-heavy queued payloads in memory

WHEN the server emits `conversation_hard_deleted`
THE SYSTEM SHALL broadcast it live without retaining it for replay
WHERE deletion removes the durable conversation required to produce a later init snapshot

WHEN the server emits an eager (non-persisted) assistant Message via the runtime's BroadcastAssistantMessage effect
THE SYSTEM SHALL request one root-stream sequence allocation from the RootStreamLedger for the enclosing ProductConversation
AND SHALL append the Message event to the root-keyed ring buffer without resetting the anchor
SO THAT a stable root subscriber connecting before the corresponding persist_checkpoint completes still receives the in-flight assistant message

WHEN the ring buffer reaches its capacity (default 512 entries)
THE SYSTEM SHALL discard all entries (clear the ring)
AND set a `pending_truncated` flag on the conversation's ring
AND no-op all subsequent appends until the next anchor reset
WHICH is surfaced in init snapshots as `pending_events: []` and `pending_truncated: true`
SO THAT clients reconnecting in this window perform a clean DB-only resync rather than rendering a partial in-flight view that could mislead the user

WHEN the ring transitions to truncated (overflow detected on append)
THE SYSTEM SHALL emit a warn-level tracing event including the aggregate serialised byte size of the entries discarded at that transition
SO THAT operators get a useful "what was in the ring when it overflowed?" data point without paying a per-event serialisation cost on the hot path

WHEN an operator queries the per-conversation aggregate serialised byte size
THE SYSTEM SHALL compute it on demand by iterating the ring entries
WHERE the metric is observability-only (the cap is enforced by entry count, not bytes)
AND the accessor (`replay_ring_bytes()`) is intended for periodic scraping (gauge collector / dashboard), NOT per-event tracking
SO THAT pathological large-event-dominated rings can be detected before they become a memory issue, without making token streaming pay a `serde_json::to_vec` on every append

WHEN a client subscribes to a conversation's stable root SSE stream
THE SYSTEM SHALL include in the init payload:
- `pending_anchor_sequence_id`: the root aggregate envelope sequence_id of the last persisted transcript anchor carried on the stream
- `pending_events`: the ordered root-keyed ring entries with root-stream sequence_ids strictly greater than the anchor
- `pending_truncated`: whether the ring overflowed since the anchor
- `last_sequence_id`: the same RootStreamLedger-derived root-stream watermark used by live delivery

WHEN the server emits any sequenced aggregate-bound live SSE carrier (message, token, state_change, message_updated, agent_done, conversation_became_terminal, conversation_update, product_conversation_lifecycle, continuation_boundary, work_scope_update, error, browser_session_state, rate_limit_snapshot, llm_first_byte, llm_attempt, sub_agent_activity)
THE SYSTEM SHALL materialize one closed typed aggregate-bound live envelope for that carrier
AND SHALL allocate or reuse one root-stream sequence_id from the RootStreamLedger before broadcast
AND SHALL carry the root ProductConversation id plus that `root_sequence_id` on the live envelope
AND SHALL include member conversation identity on carriers sourced from one transcript member rather than from the aggregate itself
AND SHALL treat `work_scope_update` as aggregate-native, carrying the root ProductConversation id plus the inventory payload identity rather than any member-row owner
AND SHALL append the same root-keyed envelope to replay and surface the same ledger watermark through init
WHERE `init` is excluded because it is per-subscriber, steering queue mutations are durable-state-subsumed live projections, and `conversation_hard_deleted` is terminal and non-replayable
SO THAT live delivery, replay, and init snapshots share one authoritative ordering space

WHEN the server process restarts
THE SYSTEM SHALL discard the ring buffer
WHERE clients reconnecting after a restart receive DB-only state in the init payload (empty pending_events), which is correct because no events were in flight across the restart

**Rationale:** Persisted-only state on the SSE wire is sufficient for crash recovery but produces a visible "blank UI" symptom during transient network outages mid-turn. Tokens, state_change events, and the eager in-flight assistant message all live between two persisted Message broadcasts; without a replay buffer, a reconnect in that window resyncs the UI to a state strictly behind what the user saw before disconnect. The ring is bounded, in-memory, and cheap (events are small structured payloads). The 512-entry cap covers ~10 seconds of LLM streaming — comfortable for typical mid-turn outages.

Overflow behaviour is clear-and-truncate rather than evict-oldest because partial replay was deemed misleading: a user reconnecting to a long-running turn would see only the tail of the in-flight stream filling in, with no indication that earlier content was lost. A clean force-resync is honest about the gap and the next persisted message restores authoritative state.

Bytes-based capping is deferred to observability-only: a debug-level metric exposes aggregate ring byte size so pathological large-event-dominated rings can be detected, but the enforcement cap remains entry-count-based for simplicity.

---

### REQ-API-028: ProductConversation open-stage correlation

WHEN the browser successfully completes an initial ProductConversation detail open
THE SYSTEM SHALL assign an opaque per-open identifier and pass it with the detail request
AND SHALL emit content-free server stage telemetry for pool wait, read-transaction start, reference resolution, aggregate hydration, bounded message-page hydration, read rollback, post-snapshot projection, and total detail handling
AND SHALL correlate the detail request's server stages by the opaque open identifier and server-resolved durable product reference
AND SHALL correlate the browser snapshot receipt, committed store readiness, and—when the open starts visible—a frame-based presentation estimate to that detail request by the opaque open identifier
AND SHALL treat the `first_paint_ms` field as a scheduling estimate, not proof of compositor paint
AND SHALL record hidden-at-start opens without fabricating a presentation duration
AND SHALL validate that reported browser durations are finite, non-negative, ordered, and no greater than five minutes
AND SHALL permit only the opaque open identifier and server-resolved durable product reference as high-cardinality trace correlation attributes for this detail-open report
AND SHALL apply the separately bounded conversation-view correlation contract in `specs/conversation-view-telemetry/requirements.md` to journey reports
AND SHALL NOT emit message content, SQL text, credentials, filesystem paths, caller-defined trace attributes, or dynamic metric labels in this telemetry.

WHEN the browser loads older ProductConversation pages or performs a background refresh
THE SYSTEM SHALL NOT create an additional initial-open journey report.

---

### REQ-API-029: Aggregate Automatic Continuation Preference

WHEN an authorized client reads or changes automatic continuation for an ordinary ProductConversation or the Global Coordinator
THE SYSTEM SHALL address the stable aggregate identity rather than a transcript-row identity
AND SHALL return or atomically persist that aggregate's `auto_continue_on_context_exhaustion` value
AND SHALL return the saved value, including ON initialized for a newly created aggregate and OFF retained for an existing preference or explicit opt-out
AND SHALL reject subordinate conversations, sub-agents, legacy row-only routes, and other aggregate kinds as setting targets
AND SHALL treat the setting as prospective configuration only: changing it SHALL NOT admit, wake, revoke, or cancel successor work for a row that is already context exhausted

**Rationale:** Automatic continuation configuration is aggregate-scoped so a continuation cannot silently replace the configured identity, and its write response does not claim that existing exhausted work was scheduled.


### REQ-API-031: Explicit Public Literal Chat

WHEN an authorized client sends `POST /api/conversations/{id}/chat`
THE SYSTEM SHALL accept only `expand_references` and `literal_text` as the public `expansion_policy` values
AND SHALL use `expand_references` when the field is omitted
AND SHALL reject unknown, null, or non-string policy values rather than mapping them to a default
AND SHALL NOT expose internal generated-predecessor-context policy.

WHEN literal text is admitted for direct delivery or steering
THE SYSTEM SHALL preserve the decoded text unchanged for display and model input
AND SHALL perform no slash-command, skill, @ mention or file-reference expansion
AND SHALL create no skill invocation or expanded-text overlay
AND SHALL preserve normal attachment validation, UserApi provenance, close/history fences and direct-versus-steering routing.
AND for a reserved continuation opening SHALL reject an already-transcript-prefixed client identity or changed submitted text/user agent before canonicalization, retaining the original raw reserved identity.

WHEN the client retries an admitted message identity
THE SYSTEM SHALL compare expansion policy as part of exact submitted intent along with original transcript, text, ordered attachments, origin and user agent
AND SHALL return HTTP 409 `idempotency_conflict` for changed policy
AND SHALL require durable policy-bearing evidence for nondefault-policy replay rather than inferring it from transcript content alone
AND SHALL preserve historical transcript-only replay only for default `expand_references` intent with matching content and provenance.

Public literal-chat guidance SHALL require complete HTTP-200 `GET /api/version` JSON from the exact authenticated verified-TLS destination, with no redirects, whose full `git_sha` exactly matches an immutable commit independently verified to support this literal mode or a source-inspected accepted descendant. It SHALL re-read immediately before use and each exact retry, stop before POST on unknown, malformed or mismatched receivers, and never infer support from semver, local capability assumptions or smoke HTTP success alone. After known-version verification, it SHALL confirm one harmless `literal steering smoke test` on the exact authorized idle target with a retained message ID and materialized bytes before sending expandable content. It SHALL use existing `/chat` with explicit `literal_text`, preserve original target and intent for retries, and never fall back to default expansion. This recipe grants no additional authority or live-replacement guarantee.


### REQ-API-030: Bounded Global Aggregate History

WHEN an owner requests `GET /api/global/coordinator/history/:reference`
THE SYSTEM SHALL resolve the reference only within Ember's aggregate membership
AND SHALL read reference resolution, ordered topology, message-page contents, and cursor watermarks from one database snapshot
AND SHALL reuse the aggregate cursor's message limits, deterministic ordering, and position validation under REQ-API-034
AND SHALL return original continuation message records with their exact identity and transcript-local coordinates
AND SHALL return content-free boundary navigation metadata for the aggregate, including boundaries outside the acquired page, under REQ-API-034
AND SHALL identify the exact accepted successor opening already represented by each original boundary whose accepted opening is in the acquired page, and by the newest boundary, or explicitly report no represented opening, so live hydration cannot restore a duplicate summary
AND SHALL report representation as unresolved for every other boundary, distinctly from no represented opening
AND SHALL suppress a represented opening only when persisted opening authority identifies generated predecessor context
AND SHALL retain every user-authorized accepted opening, including unchanged summary text, and messages with distinct identities even when their text matches a boundary summary
AND SHALL identify the newest writable Coordinator member independently of the requested historical member
AND SHALL NOT create a Coordinator, admit a turn, or expose ordinary lifecycle, Close, or work actions as a side effect of the read

WHEN a named Coordinator, ordinary aggregate, sub-agent, or nonmember reference is supplied to this endpoint
THE SYSTEM SHALL reject it rather than substituting Ember.

Ordinary aggregate reads SHALL retain their ordinary lifecycle and mutation boundaries.

WHEN an ordinary aggregate read selects `boundary_representation=original_messages`
THE SYSTEM SHALL return original continuation messages and content-free boundary navigation metadata using the same history representation as the Global read
AND SHALL omit handoff-summary metadata from those history segments.

WHEN an ordinary aggregate read omits `boundary_representation` or selects `handoff_metadata`
THE SYSTEM SHALL return handoff-summary metadata and exclude the represented continuation messages from segment message arrays
AND SHALL omit the boundary navigation roster.

THE SYSTEM SHALL reject unknown boundary representations.

WHEN a caller requests Global route membership for an exact row ID or member slug
THE SYSTEM SHALL return the immutable Coordinator root identity for a member rather than its changing newest member identity
AND SHALL return no Coordinator identity for a nonmember
AND SHALL preserve that membership identity across continuation so independent exact-source validations compare the same aggregate.

THE SYSTEM SHALL keep the newest transcript identity distinct from write readiness
AND SHALL NOT advertise a reserved successor as writable before its continuation opening is accepted.

Web consumption is specified by `specs/conversation-ui` REQ-CONV-023 and REQ-CONV-026.


### REQ-API-032: Reminder visibility and management

WHEN a client reads a top-level conversation's reminders
THE SYSTEM SHALL return canonical saved reminder records belonging to its stable ProductConversation
AND SHALL independently bound upcoming, recent due and recent cancelled sections so one section cannot crowd out another.

WHEN a client reschedules or cancels a reminder
THE SYSTEM SHALL require the observed revision and use the same lifecycle authority and time resolver as the native reminder tool
AND SHALL report not-found, revision conflict, already-due and already-cancelled outcomes without claiming retraction of a due occurrence.

THE SYSTEM SHALL expose a bounded read-only recent-due feed for connected-browser notifications, including actual current navigation targets, under `../notifications/requirements.md`.

### REQ-API-033: Reserved scheduled-reminder input identities

WHEN admitting a fresh conversation input with a client message identity beginning with `reminder:` or containing `:reminder:`
THE SYSTEM SHALL accept that identity only for a trusted scheduled-reminder input whose owner, due occurrence, saved text and provenance match
AND SHALL reject other origins before creating a direct-turn or steering acceptance with HTTP 409 `reserved_message_id` on the public chat endpoint.

WHEN a fresh continuation request supplies a reserved message identity
THE SYSTEM SHALL reject it before creating a successor or persisting its opening intent.

WHEN a client exactly retries an already accepted input
THE SYSTEM SHALL preserve the existing ordinary replay contract, including historical client identities in the reserved namespace
AND SHALL NOT permit changed payload or provenance to claim that identity.

WHEN an existing durable continuation opening owns a reserved identity
THE SYSTEM SHALL retain its original winning identity and allow its opening to finish only through the existing validated intent, owner, source and payload policy
AND SHALL NOT substitute a losing retry's requested identity or treat an arbitrary new chat input as that owned opening.

### REQ-API-034: Opening Work Is Bounded by the Page and the Members

WHEN a conversation history page is requested
THE SYSTEM SHALL visit a number of message rows bounded by the page limit and the number of members, independent of how many messages those members hold
AND SHALL read message content only for messages the response represents and for the boundaries whose representation it resolves
AND SHALL read only content-free metadata for members outside the page
AND SHALL issue a page cursor whose size is independent of how many messages and members the aggregate holds.

THE SYSTEM SHALL validate a page cursor against the aggregate, the member it is positioned in, and that member's transcript generation
AND SHALL reject it as stale when that member's transcript has changed generation
AND SHALL NOT reject it for a change in another member or for a new successor
AND SHALL list no member newer than the cursor's position in the page it returns, so a walk begun before a continuation does not acquire the new member without its messages
AND SHALL NOT omit or repeat a message across pages read with successive cursors when messages are only appended between them.

Work is observed as database steps and rows visited, compared between history sizes. Elapsed time is not evidence of this requirement.

The `handoff_metadata` projection reads the summaries it returns and is exempt from the content rule for them.

**Rationale:** History only grows, so a read whose cost follows its messages gets slower for the people who use it most. Bounding the response does not prevent this, because a bounded response can come from an unbounded read. A member costs a small fixed row, which keeps every boundary selectable without a second read.

---

### REQ-API-035: Product Conversation List Stream

WHEN a client connects to the product-conversation list stream
THE SYSTEM SHALL send the list as the first event, `product_conversations_snapshot`, in the shape the list read returns for the same `lifecycle` query
AND SHALL reflect in it every list write made before the client connected

WHEN a write changes a table the list is read from
THE SYSTEM SHALL, within a bounded settling time, send each connected client the list again as a `product_conversations_snapshot` event, if it differs from the last list sent to that client
AND SHALL reflect in it every list write made before it was read

THE SYSTEM SHALL stamp each list event with a sequence that grows from one event to the next on a connection

THE SYSTEM SHALL name in each list row what its latest transcript row waits on the user for, when it waits: a task approval, an answer to a question, or a successor for used-up context
AND SHALL give each of these its own value, so that a switch between two of them changes the list

THE SYSTEM SHALL run every write to a table the list is read from through one write path that records the change, and SHALL reject such a write elsewhere in production code at check time

WHEN the list cannot be read for a connected client
THE SYSTEM SHALL close that client's stream, so that the reconnect sends the list again

WHEN the `lifecycle` query is not one the list read accepts
THE SYSTEM SHALL refuse the stream as the list read refuses the request

**Rationale:** A list read separate from the stream misses any change between the read and the subscription, and a client that only reads the list again on a timer or a gesture shows a stale list in between. Sending the whole list on each change keeps clients free of per-change merge logic while the list is small. One write path, checked mechanically, keeps a new writer from silently leaving the list stale.


### REQ-API-036: Resolve a Named Coordinator and Reopen Its History

WHEN an authenticated owner requests `GET /api/coordinators/{name}` on an instance with owner authentication configured
THE SYSTEM SHALL resolve the exact enabled name without creating a conversation or starting a turn
AND SHALL return HTTP 200 with `name`, immutable `product_conversation_id`, snapshot `latest_transcript_row_id`, nullable `writable_transcript_row_id`, and `history_url`
AND SHALL report a null writable ID when the head cannot accept direct input or steering, including while its continuation opening is pending; the client can wait and resolve again
AND SHALL return 404 for an unknown, disabled, unconfigured or not yet provisioned name without falling back to Ember.

The reserved name `ember` SHALL resolve only if Ember exists and SHALL link to `/api/global/coordinator/history/{reference}` using Ember's root transcript ID. A named Coordinator's `history_url` SHALL be `/api/coordinators/by-id/{product_conversation_id}/history`.

WHEN an authenticated owner opens that named history URL on an instance with owner authentication configured
THE SYSTEM SHALL read only that named aggregate, even if the name is no longer enabled, and SHALL reject other product kinds, Ember and transcript IDs rather than remapping them
AND SHALL use the bounded original-message history and exact message identities of REQ-API-030/034, with `message_limit`, an opaque `before` cursor and `has_older`, across predecessors and successor
AND SHALL use that same URL as `canonical_route` and SHALL report no writable row for an inactive name
AND SHALL NOT create a conversation, start a turn or expose ordinary lifecycle actions.

WHEN an authenticated owner resolves an exact named transcript citation, Phoenix SHALL link to the named history URL; a citation with a message anchor SHALL link to the existing owner-only exact transcript message-range read for that message. Neither link SHALL use `/global`.

These surfaces SHALL reject anonymous, peer and share credentials and SHALL return HTTP 403 on an instance without configured owner authentication. Named history SHALL NOT be shareable under REQ-AUTH-004/005. Guidance for external clients SHALL use the existing owner Bearer credential over verified TLS. A latest or writable ID is a snapshot, not a reservation or a tool-readiness signal.

WHEN owner authentication is not configured
THE SYSTEM SHALL omit named Coordinator conversation rows and identity-bearing capacity diagnostics from the usage overview.

WHEN the named head's saved model cannot be resolved to runtime model metadata
THE SYSTEM SHALL preserve the history read and return a null `writable_transcript_row_id` without starting a runtime.

### REQ-API-037: Pin Named Owner Chat to the Exact Transcript

WHEN an authenticated owner on an instance with owner authentication configured sends fresh input to a named Coordinator through `POST /api/conversations/{transcript_row_id}/chat`
THE SYSTEM SHALL require the name to be enabled and accept only explicit `literal_text` with no attachments, with `UserApi` provenance derived by Phoenix
AND SHALL refuse transcript-qualified message IDs (with a colon) in both direct and steering admission
AND SHALL NOT take sender identity, Coordinator identity or tool permissions from the body, or expose generated continuation openings as user input
AND SHALL commit either direct or steering acceptance only on the exact current writable transcript under the continuation fence, never redirect the send to another row
AND SHALL refuse a superseded row without a write (HTTP 409 `stale_head`) or an unopened successor with the existing HTTP 409 `continuation_opening_pending`.

WHEN reconciling an already accepted `message_id`
THE SYSTEM SHALL compare the original exact transcript and submitted intent under REQ-API-031 using the ordinary durable direct and steering acceptance outcomes, before any stale-head refusal
AND SHALL NOT accept a duplicate or accept reuse of that identity on the successor as a retry. A changed intent SHALL conflict without a write.

HTTP 200 `queued: true` means admission only. `steering: true` identifies steering admission; `already_persisted: true` identifies the existing persisted-message outcome. Neither admission nor replay claims that the model ran, a proposal exists, or an external tool effect happened exactly once.

Client guidance SHALL retain the original transcript, client-generated UUID `message_id`, payload and policy for any uncertain send; never silently resend on the successor. After a confirmed refusal, resolve again before issuing a fresh intent. Follow REQ-API-031: verify the exact receiver's immutable `git_sha` via `/api/version` immediately before use and each retry, and confirm the harmless literal-text smoke on that authorized target before sending expandable content.

WHEN reconciling a materialized named direct UUID on its original transcript
THE SYSTEM SHALL resolve the persisted message by its durable receipt on that transcript. An unmaterialized direct receipt is not a persisted message and SHALL NOT be presented as one.

WHEN reconciling a named steering UUID on its original transcript
THE SYSTEM SHALL follow its durable acceptance to the current placement and report whether it is queued or persisted. Reconciling that UUID on a different transcript SHALL return `absent`, even if that transcript now holds the message.

WHEN cancelling a queued named Coordinator message by transcript ID
THE SYSTEM SHALL return HTTP 409 `stale_head` to the authenticated owner if that transcript has been superseded, even if the name is disabled. It SHALL NOT silently cancel on a different transcript or report success on the old one.

WHILE a named successor has a reserved opening that has not materialized
THE SYSTEM SHALL refuse conversation cancellation with HTTP 409 `continuation_opening_pending`, leaving the opening retryable and carried steering queued.

WHILE an enabled named successor's opening has not materialized
THE SYSTEM SHALL refuse another continuation or model change with HTTP 409 `continuation_opening_pending` without changing the opening.
