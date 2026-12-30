# iOS Client

## User Story

As a Phoenix user away from my desk, I need a native iOS client that stays
usable on an unreliable connection — reading history, navigating
conversations, and composing messages while offline — so that a network gap
(subway, elevator, dead zone) never loses my words or strands me on a
blank screen.

The iOS client is a deliberately simplified companion to the web UI: it
covers conversations, messages, tool activity, sending, read-only project
context, and prose review. Server-side capabilities that require a live
interactive channel or general editing environment (terminal, diff viewer,
chains, and file editing) are out of scope.

## Requirements

### REQ-IOS-001: Offline-First Rendering

WHEN the app opens with no network connectivity
THE SYSTEM SHALL render the cached conversation list
AND allow navigation into any previously-viewed conversation
AND render that conversation's cached message history

WHEN cached data is shown and its age exceeds a staleness threshold
THE SYSTEM SHALL indicate the cache age inline

**Rationale:** The core robustness promise. Cached state renders before any
network I/O; the network only ever improves the view.

---

### REQ-IOS-002: Offline Message Queue

WHEN the user submits a non-empty message
THE SYSTEM SHALL persist a queue entry to disk before attempting delivery
AND render the entry optimistically in the transcript with its queue status

WHEN that persistence point fails
THE SYSTEM SHALL keep the in-memory entry visible
AND SHALL NOT attempt delivery until the full visible outbox is successfully persisted
AND SHALL retry persistence on later delivery triggers

WHEN delivery fails at the transport level (no route, timeout, connection reset)
THE SYSTEM SHALL keep the entry queued
AND retry automatically on the next delivery trigger

WHEN the server definitively rejects the send (an HTTP error response)
THE SYSTEM SHALL mark the entry failed
AND offer explicit Retry and Discard affordances

WHEN the app restarts with queued entries on disk
THE SYSTEM SHALL rehydrate only entries belonging to the viewed conversation

The queue implements the client-side delivery contract of
`specs/user_message_queue/user_message_queue.allium` (enqueue-before-POST,
`message_id = localId`, reconciliation against either an exact authoritative
id or the server's conversation-scoped canonical id, union-without-duplicates
rendering), with two platform deviations:

1. Transport-level failures do not transition entries to `failed`; they
   remain `pending` for automatic redelivery. Mobile connectivity loss is
   the common case, not an exceptional one, and resends are safe by
   idempotency (REQ-IOS-003).
2. The causal proof for `recoverable_inconsistency` is approximated by
   time: a server-accepted non-steering entry unreflected in history after
   a bounded live-connection window is surfaced with a retry affordance.

**Rationale:** A message written in a tunnel must survive the tunnel, the
app being backgrounded, and the phone rebooting.

---

### REQ-IOS-003: Idempotent Delivery

WHEN a queue entry is delivered
THE SYSTEM SHALL send the entry's local id as the `message_id` field
AND treat any resend of the same entry as safe

WHEN the same entry would be sent concurrently
THE SYSTEM SHALL prevent overlapping in-flight sends of that entry
WHETHER delivery is owned by an open conversation or a persisted-queue sweep

WHEN a delivery attempt succeeds, is definitively rejected, or is interrupted
at the transport layer
THE SYSTEM SHALL release that entry's typed in-flight attempt before a later
drain may select it again

WHEN authoritative history reconciles an entry before its delivery callback
THE SYSTEM SHALL release the same in-flight attempt as part of reconciliation

WHEN the user retries a failed or recoverable-inconsistency entry
THE SYSTEM SHALL clear its prior server-acceptance evidence before returning it
to the persistence-fenced drain

**Rationale:** The server deduplicates on `message_id`, making at-least-once
delivery converge to exactly-once. Aggressive retrying is then free of
duplicate-message risk.

---

### REQ-IOS-004: Automatic Queue Drain

WHEN connectivity is restored (path monitor transition)
OR the SSE stream (re)connects and delivers an init snapshot
OR the app returns to the foreground
OR an agent turn completes
THE SYSTEM SHALL attempt delivery of all sendable queued entries, oldest first

**Rationale:** The user should never have to remember to resend. Every
event that plausibly changes deliverability triggers a drain; idempotency
makes over-triggering harmless.

---

### REQ-IOS-005: Live Updates with Resilient Reconnection

WHEN a conversation is open and connectivity exists
THE SYSTEM SHALL consume the conversation SSE stream (init, message,
message_updated, state_change, token, agent_done, steer_message_queued,
error events)
AND apply events through a sequence-guarded reducer (events at or below the
current sequence floor are dropped)

WHEN the stream drops
THE SYSTEM SHALL reconnect with exponential backoff and jitter, bounded by
a maximum interval
AND treat each reconnect's init snapshot as a full resync, replaying the
snapshot's pending events (server replay ring) through the same reducer

WHEN the init snapshot reports its pending events as truncated
THE SYSTEM SHALL render the durable snapshot only and await live events

WHEN the device reports no network path
THE SYSTEM SHALL suspend reconnect attempts until the path returns rather
than burning backoff cycles

WHEN the device's network path moves to another interface and stays there for
a moment, without being lost
OR the app returns to the foreground
THE SYSTEM SHALL at once connect anew the stream of an open conversation, on
connections made after the change
AND SHALL NOT make reading wait for the list, or for delivery to be allowed

WHEN the list stream connects or reconnects
THE SYSTEM SHALL apply its first event as the server list, without a separate
list request
AND treat the stream as open when that event arrives

WHEN the list stream sends a later list
THE SYSTEM SHALL apply it as the server list

WHEN the user asks for the list again
THE SYSTEM SHALL connect the list stream anew, without a separate list request
AND show the request under way until that connection's first list is applied or
the attempt ends without one

WHEN an action of the user changes the server list
THE SYSTEM SHALL take the changed list from the list stream, without a separate
list request
AND read the conversation itself for what it must show at once

WHEN the server does not answer a stream request within a bounded time
THE SYSTEM SHALL abandon the attempt and reconnect as after a drop
AND allow the first attempt after a return, a move or a request by the user a
short time, and each later one longer, up to a maximum, until a snapshot arrives

WHEN a stream attempt is abandoned for a newer one, or paused
THE SYSTEM SHALL NOT report a lost connection on its account

WHEN a conversation is no longer open
THE SYSTEM SHALL stop its live stream and reconnect loop
AND retain delivery ownership for any queued messages

WHEN a message update arrives before its identity-bearing message event
THE SYSTEM SHALL retain the update by message id
AND apply it when the message arrives

WHEN a conversation hard-delete event arrives
THE SYSTEM SHALL remove its transcript, snapshot, outbox, and list entry
AND disable further interaction with the deleted conversation

WHEN a stream or Product History request is answered that there is no such
conversation
THE SYSTEM SHALL show it as unavailable and remove nothing
AND, for a stream, reconnect as after a drop

WHEN an applied server list omits a conversation that is still being provisioned
AND the server answers that there is no such conversation
THE SYSTEM SHALL remove its row
AND remove its local data only if a server list supplied its identity

WHEN reconciliation compares local state with an applied server list
THE SYSTEM SHALL NOT treat a row id standing in for a missing ProductConversation
identity as an owned or removed ProductConversation, though a server-supplied
identity equal to the row id is one
AND SHALL remove no session, outbox, snapshot, draft or tombstone for a row that
the newly applied list, or a known server relation, places in a surviving
ProductConversation

**Rationale:** Mirrors the web client's connection machine against the
server contract in `specs/sse_wire/sse_wire.allium`; the init-as-resync
design means the client never needs gap detection.

The precise session, retry, replay, cache-boundary, delivery-ownership, and
hard-deletion lifecycle is specified in `ios_client_lifecycle.allium`.

---

### REQ-IOS-006: Steering Visibility

WHEN a send is accepted while the agent is busy (steering response)
THE SYSTEM SHALL show the entry as queued for after the current turn
AND clear it only when the message appears in authoritative history

**Rationale:** Sending mid-turn is normal on mobile; the user needs to see
that the message was accepted but deferred, not lost.

---

### REQ-IOS-007: Connectivity Transparency

WHEN the device is offline
THE SYSTEM SHALL show a persistent offline indicator
AND show, on the send control, that submission will queue rather than send

WHEN the stream is disconnected but the device is online
THE SYSTEM SHALL show a reconnecting indicator inline with the conversation
AND, while waiting to retry or connecting for long, let the user reconnect at
once from the indicator

**Rationale:** Trust in the queue requires always knowing which mode the
app is in. Indicators are inline and quiet when everything is healthy.

---

### REQ-IOS-008: Authentication and Transport

WHEN a server password is configured
THE SYSTEM SHALL authenticate every request with `Authorization: Bearer
<password>`
AND store the password in the iOS Keychain
AND reject server configurations that would send the password over plain HTTP

WHEN the password cannot be persisted in the iOS Keychain
THE SYSTEM SHALL reject the new server configuration
AND SHALL NOT commit its URL or in-memory credential

WHEN the server presents a certificate that passes standard trust evaluation
AND no pin exists for that host and port
THE SYSTEM SHALL accept it without creating a pin

WHEN a pin exists for the host and port
THE SYSTEM SHALL compare the presented leaf certificate before accepting it
regardless of whether standard trust evaluation succeeds

WHEN the server presents a self-signed certificate, the user has enabled the
trust toggle, and no certificate is pinned for that host and port
THE SYSTEM SHALL accept the certificate
AND pin its SHA-256 fingerprint (trust on first use)

WHEN a pinned host presents a certificate whose fingerprint differs from
the pin
THE SYSTEM SHALL reject the connection
AND surface the mismatch with an explicit re-trust affordance that forgets
the pin (the next connection then re-pins)

WHEN a certificate is already pinned for a host and port
THE SYSTEM SHALL enforce that fingerprint even if a replacement certificate
passes standard CA trust evaluation

WHEN the user signs out
THE SYSTEM SHALL forget the pin along with all other per-server state

**Rationale:** Matches the non-browser client auth scheme (the phoenix-auth
cookie is a browser session token, not a client credential) and the
self-signed TLS posture of typical Phoenix deployments. Blanket acceptance
of any certificate would let a MITM on a hostile network capture the Bearer
password; trust-on-first-use pinning closes that after first contact with
zero configuration.

---

### REQ-IOS-009: Conversation Creation

WHEN the user creates a conversation
THE SYSTEM SHALL validate the working directory against the server with
inline validity feedback
AND allow choosing a model from the server's available models
AND require connectivity (creation is not queued offline)
AND create it through the server's product creation, and never as Direct itself

WHEN the working directory is valid
THE SYSTEM SHALL say what will happen there: in a Git repository, plan first in
its own worktree that starts from the default branch on origin, or local main
where there is no origin, without changes not pushed there; elsewhere, that the agent can change files at once

WHEN the user submits a creation
THE SYSTEM SHALL save the request, with its identifier and everything it asks
for, before it is first sent
AND send that same request, and no other, until the server has answered for it
AND only ask about it after that, as `specs/conversation-creation/requirements.md`
REQ-CCR-001 describes
AND NOT create another conversation while one is saved
AND, while the request is out, keep the creation form open

A saved request may not have left the device. While one is saved,
THE SYSTEM SHALL show so outside the creation form
AND say that it is lost when the user clears local data or signs out

THE SYSTEM SHALL release a saved request as rejected only on an answer that the
server does not create it. After a send that may have arrived, only an
answer about the request itself is such; a successful response that cannot be
decoded is not. After an answer that the identifier is in use, THE SYSTEM SHALL
ask what for before it releases the request.

WHILE a creation is not finished
THE SYSTEM SHALL say that it is still being created, whatever the server reports
AND ask again while the creation form is open, less often while nothing answers,
and when it is opened again
AND offer Discard when the server allows cancelling or deleting it
AND offer to stop showing it only once the server has answered for it, or when it
was saved for another server

WHEN the user creates a conversation
THE SYSTEM SHALL let them attach images as the composer does, and send them with
the request, also without text
AND offer the model's effort levels when the server lists them, with the server's
default first, and drop a level the chosen model does not take

WHEN a creation is published and the creation form is open
THE SYSTEM SHALL open the conversation by the transcript row the server names

WHILE the creation form holds text or a working directory that has not been
created
THE SYSTEM SHALL keep them, with the chosen model and effort, for that server,
when the form is closed and when the app ends
AND fill the form with them when it is opened again, unless a saved request or an
earlier version's attempt fills it
AND clear them when the conversation is published or the user discards it
AND keep images only once the request is saved
AND keep them apart from the transcript rows' drafts

WHEN a creation has failed or was cancelled
THE SYSTEM SHALL show the server's reason
AND offer to edit it and try again as another request, and to discard it

A request saved for one server SHALL NOT be sent to another. Spellings of one
address are one server; two names of one server cannot be told from two servers.

**Rationale:** Creation requires server-side validation and id minting;
queuing it offline would fabricate state the server may reject. The
simplification is acceptable because the offline-robustness promise centers
on existing conversations. A lost answer must never become a second
conversation: each one has its own worktree and its own agent.

---

### REQ-IOS-010: Message Rendering

WHEN rendering authoritative history
THE SYSTEM SHALL render user text, agent text blocks, tool-use cards, and
tool result cards
AND stream in-flight agent text from token events
AND fall back to a compact JSON rendering for unrecognized content shapes
rather than omitting them

WHEN rendering agent text, streaming or finalized
THE SYSTEM SHALL present headings, ordered, unordered, task and nested lists,
fenced and indented code, block quotes, tables, thematic breaks, links,
emphasis, strikethrough and inline code as native block and inline structures
AND present `<details>` and `<summary>` as a native disclosure according to
REQ-CONV-025
AND keep code and tables readable at any width by scrolling them horizontally
without scrolling the transcript horizontally
AND interpret Markdown as the web conversation renderer does, as
`markdown_parity.md` states feature by feature, including footnotes, hidden
reference definitions, dropped table cells beyond the header's columns, and an
empty box for an empty fence
AND show a footnote that nothing refers to where it is defined, after its label
AND show raw HTML, and content nested deeper than the renderer's limit, as source
text
AND open supported in-app conversation routes (relative Phoenix paths, `@conv:`/`@transcript:` citations, `#message-<id>` current-conversation anchors, and exact configured same-origin conversation URLs) internally, open eligible workspace/worktree/Coordinator-home file links on tap in a root-bound read-only document sheet (ADR-406; never auto-fetching on render, never acting as a file browser, and never accepting `file://`), hand off exact allowlisted non-conversation web-only SPA routes only after explicit same-origin confirmation without sharing app credentials, and open only credential-free external http, https and mailto links in the system browser/mail client (retaining explicit web escapes where offered and never capturing peer or unrelated origins)
AND use the same block presentation for streaming and finalized text, so that
finalizing a message does not change how its text is laid out
AND lay out each paragraph, heading, list item and table cell in the direction
of its first strong character, against the right edge when that is right to
left, and code always left to right
AND SHALL NOT run scripts, load remote images, or render raw HTML

WHEN agent text is finalized
THE SYSTEM SHALL make its text selectable with the system's selection handles, to any
range of one message, from one block into others, and copyable
AND scroll what is shown while a selecting finger is held at its edge
AND leave scrolling, links and controls outside the handles as they are without a
selection
AND end the selectable range at a tool call or other block drawn between two texts
AND copy a range of several blocks as an annotation quotes it (REQ-IOS-025)

WHEN VoiceOver is running
THE SYSTEM SHALL make each block's text selectable by itself instead

WHEN rendering a tool invocation or result
THE SYSTEM SHALL dispatch on the tool name to a native renderer when one
exists
AND join a tool result to its invoking tool_use block by `tool_use_id` to
determine the tool name
AND fall back to a generic card (name + input summary for invocations;
status line + expandable output for results) for tools without a native
renderer or when the join fails

WHEN rendering a `bash` invocation
THE SYSTEM SHALL show the command (preferring the server-cleaned `display`
string) in monospace, and render non-run ops as `op handle`

WHEN rendering a `bash` result
THE SYSTEM SHALL parse the typed response envelope (success shapes tagged
by `status`, error shapes tagged by `error` — see `specs/bash/`)
AND show a one-glance outcome header (status, exit code or signal,
duration, handle for in-flight ops) colored by outcome
AND for tombstones use `final_cause` as the terminal outcome even when
`signal_number` is absent
AND show the output tail collapsed, with the full output expandable and a
truncation notice when the server truncated
AND degrade to the generic result card when the payload is not a parseable
envelope

WHEN rendering a `think` invocation
THE SYSTEM SHALL render the recorded thoughts as a quiet quote block
AND suppress the paired tool result unless it is an error (the success
payload is fixed boilerplate addressed to the LLM, not the user)

**Rationale:** Readable transcripts with progressive disclosure; unknown
shapes must degrade visibly, not vanish (omission is data loss). Native
renderers are per-tool and additive; the generic cards are the structural
floor that makes every tool legible before it earns a dedicated view.

---

### REQ-IOS-011: Typed Conversation State Rendering

WHEN a conversation state arrives (init snapshot, state_change event, or
cached conversation)
THE SYSTEM SHALL decode it into a typed state: recognized variants carry
the fields the UI consumes; a recognized envelope with an unhandled
variant degrades to a labeled catch-all; an unparseable payload degrades
to unknown

WHEN rendering the conversation, the typed state SHALL drive a state
detail area between transcript and composer:
- in-flight states render inline working detail (current tool name plus
  completed/queued counts for tool execution; retry attempt for LLM
  requests; sub-agent progress counts)
- states requiring the user render a prominent needs-action card (question
  asked, task plan awaiting approval, context exhausted)
- the error state renders an error card carrying the message and the
  dismiss action
- any unhandled state whose presentation mode is error renders a visible
  error card rather than disappearing

WHEN rendering the state detail area
THE SYSTEM SHALL describe the state in words meant for a person rather than in
protocol identifiers
AND SHALL NOT repeat in an inline status line what a visible needs-action or
error card already states

WHEN the user opens a conversation whose state requires them
THE SYSTEM SHALL show its needs-action or error card in view

WHEN the server state permits cancellation
THE SYSTEM SHALL expose the cancel control, including while provisioning, or awaiting recovery

WHEN deciding whether the agent is busy
THE SYSTEM SHALL use the server's presentation_mode, not re-derive it from
the typed state

WHEN rendering context exhaustion from a legacy or cached payload
THE SYSTEM SHALL keep the needs-action card visible unless presentation_mode
explicitly reports done

WHEN context exhaustion carries a continuation summary
THE SYSTEM SHALL render that summary in the needs-action card

WHEN an ordinary conversation snapshot is in History
THE SYSTEM SHALL keep its transcript readable
AND SHALL disable chat and Open-only state-transition actions
AND SHALL NOT offer to delete it

WHEN a state variant is promoted from the catch-all to typed support
THE SYSTEM SHALL update the typed case, wire parser, state-detail dispatcher,
and a decoding test together
AND verify the fields against the server `ConvState` and web
`ConversationState` unions

**Rationale:** The state machine visualization is the mobile UI's primary
feedback mechanism (the REQ-API-011 rationale); string-matching state
names at each usage site drifts. The decode-with-fallback shape matches
the SSE event and tool-renderer patterns so a newer server degrades
rendering instead of breaking it.

---

### REQ-IOS-012: Action Delivery Policy

WHEN a user-initiated conversation operation is defined
THE SYSTEM SHALL declare its delivery policy in the action's type:
- outboxed: persisted locally before any network I/O, idempotency-keyed,
  auto-retried (chat messages)
- online-only: requires a live server answer because it reads or
  transitions live server state (cancel, dismiss-error, Close conversation)

WHEN an online-only action is invoked while offline
THE SYSTEM SHALL disable the control or fail immediately with an
explanation
AND SHALL NOT queue the action for later replay

WHEN an online-only action is rejected by the server (e.g. dismissing a
non-resumable error)
THE SYSTEM SHALL surface the server's explanation

WHEN an earlier action request completes after authoritative state has
already cleared it and a newer action has begun
THE SYSTEM SHALL ignore the earlier request's completion
AND SHALL NOT unlock or overwrite the newer action

WHEN Close conversation is requested while the conversation has a visible outbox entry
THE SYSTEM SHALL block Close conversation until the user retries or discards that entry
SO THAT Close conversation cannot discard the only durable copy of user-authored text

WHEN a Close conversation request is in flight
THE SYSTEM SHALL disable new message submission for that conversation
UNTIL Close conversation fails or completes

WHEN the conversation is in a state that rejects ordinary chat
THE SYSTEM SHALL disable the composer
AND SHALL continue allowing chat in working states where the server accepts
the message as steering

**Rationale:** Queuing an action against live server state fabricates a
stale intent — a Close conversation or cancel replayed minutes later can destroy
work the user did in between. Only idempotency-keyed sends are safe to
defer; the type forces each new action to make that choice explicitly.

---

### REQ-IOS-013: Task Approval

WHEN a conversation is awaiting task approval
THE SYSTEM SHALL render the proposed task's title, priority, and plan
(plan collapsed with an expand affordance)
AND offer approve, reject (with confirmation), and free-text
request-changes resolutions

WHEN request-changes feedback is constructed
THE SYSTEM SHALL require non-empty text after trimming whitespace

WHILE request-changes feedback remains on the current approval card
THE SYSTEM SHALL preserve the draft across request failure
UNTIL the user edits it or an authoritative state change replaces the card

WHEN approval is chosen
THE SYSTEM SHALL require an explicit choice between Continue and Compact and
continue

WHEN the state reports a hand-off to a successor conversation
THE SYSTEM SHALL retain the successor conversation identifier from the state
AND offer navigation to that conversation

WHEN the state omits the title, priority, or plan required for review
THE SYSTEM SHALL render a non-actionable fallback rather than approval controls

WHEN a resolution is submitted
THE SYSTEM SHALL send it as an online-only action (REQ-IOS-012)
AND rely on the server's resulting state change to clear the card rather
than optimistic local state
SO THAT a decision made concurrently from another client wins cleanly and
this client simply observes the state move on

WHEN the device is offline or a resolution is in flight
THE SYSTEM SHALL disable the resolution controls
AND, when offline, state that approval is never queued

WHILE a task plan is awaiting approval
THE SYSTEM SHALL route rejection through the confirmed plan-rejection action
AND SHALL NOT offer an unconfirmed generic cancel control

WHEN the server reports that a submitted resolution failed retryably while
the conversation remains awaiting approval
THE SYSTEM SHALL decode retryability from the typed error payload
AND re-enable the resolution controls

**Rationale:** Plan approval is the highest-value blocking decision to
make away from the desk. The no-optimistic-state rule matters because
approval is multi-client: the server 400s a decision on an
already-decided plan, which surfaces as an explanatory error instead of a
silent double-apply.

---

### REQ-IOS-014: Versioned Persistence

WHEN a durable store (outbox, composer draft, conversation snapshot,
conversation list)
is written
THE SYSTEM SHALL wrap the payload in an envelope carrying a schema version

WHEN loading a store whose version matches
THE SYSTEM SHALL decode it directly

WHEN loading an older version
THE SYSTEM SHALL route through that store's migration hook

WHEN loading a NEWER version (downgraded app)
THE SYSTEM SHALL treat the file as absent rather than misparse it
AND SHALL NOT delete it
AND SHALL refuse to overwrite it until the user upgrades or explicitly
clears the store

WHEN a destructive action depends on an outbox being empty
THE SYSTEM SHALL treat an unreadable or newer-version outbox as possibly non-empty
AND SHALL refuse the action without modifying that store

WHEN loading a pre-envelope legacy file
THE SYSTEM SHALL decode the bare payload as version zero

WHEN a persistence migration changes the semantic meaning of persisted keys
without changing the persisted value shape
THE SYSTEM SHALL still bump the affected store version or run a bounded
migration hook that rewrites the old key domain using authoritative current
state available at load time
AND SHALL NOT rely on an indefinite mixed-key fallback during normal runtime

Changing any persisted struct requires either a version bump plus a
migration branch, or a field-level note that the change is
additive-optional (old files decode it as nil/default).

**Rationale:** Without an envelope, any shape change makes old files
undecodable and lenient decoding silently discards them — for the outbox
that is queued-message loss, the exact failure the app exists to prevent.
The version makes "old data" distinguishable from "corrupt data" and
makes forgetting a migration a reviewable event instead of a silent wipe.

---

### REQ-IOS-015: Image Attachments

WHEN a message or tool result carries typed image payloads
THE SYSTEM SHALL render them inline (tool-result images render even while
the output is collapsed)
AND an undecodable image SHALL render a labeled placeholder, never nothing

WHEN the user attaches photos to a message
THE SYSTEM SHALL downscale to a bounded long edge and recompress before
staging
AND SHALL enforce a total encoded attachment budget below the chat route's
request-body limit
AND queue them through the same outbox entry as the text (same
durability, same idempotent delivery)
AND surface any photo that failed to load rather than dropping it from
the send

WHEN a queued entry carries images
THE SYSTEM SHALL indicate the attachment count on the optimistic bubble

**Rationale:** Images flow through one typed path in both directions
(mirrors the web's single-source-of-truth rule for ToolContent.images).
Client-side downscaling keeps multi-megapixel photos from bloating outbox
files and chat POSTs; the visible-failure rules are the transcript-wide
omission-is-data-loss principle applied to media.

---

### REQ-IOS-016: Question Answering

WHEN a conversation is awaiting a user response
THE SYSTEM SHALL render each question with its header, text, and options
(with descriptions), honoring single- versus multi-select semantics
AND offer a free-text "Other" answer per question
AND offer dismissal (with confirmation) as the no-answer resolution

WHEN the question payload is empty or contains no decodable questions
THE SYSTEM SHALL still offer the online-only dismissal action

WHEN encoding answers
THE SYSTEM SHALL key them by question text, with a single-select answer
being the chosen option label (or the trimmed Other text) and a
multi-select answer joining chosen labels in declared option order with
", ", appending trimmed Other text
AND submission SHALL be disabled until every question has an answer
AND a selection for a label absent from the current options SHALL not
count as an answer

WHEN a response is submitted
THE SYSTEM SHALL follow the interactive-resolution rules of REQ-IOS-013:
online-only, no optimistic state (the server's state change clears the
card; concurrent resolution from another client surfaces as the server's
conflict), controls disabled while offline or in flight, and drafts
preserved until success

WHEN an authoritative snapshot replaces an answered prompt with a different
question payload
THE SYSTEM SHALL treat it as a new decision and enable its controls
AND SHALL discard selections and free text belonging to the previous prompt

**Rationale:** A stalled agent is worth nothing until answered; this is
the highest-value blocking state to resolve away from the desk. The
encoding contract mirrors the web QuestionPanel so the server observes
identical answer shapes from every client.

---

### REQ-IOS-017: Fleet Coordinator Access

WHEN the user opens the Coordinator
THE SYSTEM SHALL get-or-create it via the global coordinator endpoint and
navigate to it as an ordinary conversation (standard transcript, caching,
outbox, and actions apply unchanged)

WHEN offline with a previously opened Coordinator
THE SYSTEM SHALL open its cached transcript only when a compatible local
snapshot exists for the remembered id, with
new questions queueing through the outbox
AND first-time opening SHALL require connectivity

WHEN the Coordinator appears in the conversation list
THE SYSTEM SHALL badge it distinctly

WHEN the user opens list actions for the Coordinator
THE SYSTEM SHALL NOT offer Close conversation

The remembered Coordinator id is per-server state and SHALL be cleared on
sign-out or when the local cache is cleared.

**Rationale:** The Coordinator is Phoenix's most mobile-shaped surface —
one conversation that answers questions about the whole fleet. Because
the server models it as an ordinary conversation, the client adds only an
entry point; every offline guarantee is inherited rather than rebuilt.

---

### REQ-IOS-018: Advisory Background Nudges

WHEN the user enables nudges (behind notification authorization)
THE SYSTEM SHALL schedule opportunistic background refreshes
AND on each run fetch the conversation list, fire one local notification
per conversation that newly entered needs-action or error, or completed a
working turn, and refresh the cached list

WHEN a background nudge run reports completion
THE SYSTEM SHALL have finished submitting its local notification requests

WHEN the user disables nudges or signs out
THE SYSTEM SHALL cancel pending refresh requests and prevent an earlier
authorization request from re-enabling nudges

WHEN diffing against the last-seen snapshot
THE SYSTEM SHALL never notify for a conversation absent from the snapshot
(first sight seeds silently)
AND SHALL re-seed silently on every foreground refresh, so the user is
never nudged about state they already saw

WHEN a notification is tapped
THE SYSTEM SHALL navigate to that conversation (cold launch included)

WHILE the app is foregrounded
THE SYSTEM SHALL suppress nudge banners

Missed, delayed, or skipped background runs SHALL NOT affect correctness
— the tier is advisory only, and no product behavior may come to depend
on a run occurring.

**Rationale:** Opportunistic refresh can provide useful advisory awareness
without becoming part of the correctness model. iOS controls the refresh
cadence (≥15 min, best-effort), so every nudge is explicitly non-authoritative.

---

### REQ-IOS-019: Inspect Conversation Grounding and Conversation-Scoped Files

WHEN the user opens a conversation's grounding surface
THE SYSTEM SHALL show every attached `WorkScope` that provides repository or
working context for that conversation
AND identify each context root by its exact attached `WorkScope`
AND bind context selection, file navigation, and displayed contents to that
exact scope
AND SHALL NOT collapse different attached scopes into one implicit shared root
AND distinguish unavailable, loading, stale, empty, and failed context

WHEN the user browses a supported conversation-scoped file
THE SYSTEM SHALL treat its path as a server-side location
AND fetch and display the file's contents without offering phone-local file
actions
AND SHALL NOT offer an action whose effect is to open or reveal the path on the
server host's desktop

WHEN file contents cannot be fetched
THE SYSTEM SHALL preserve already-visible contents with a stale indicator only
when those contents belong to the same exact attached `WorkScope` and requested
file identity
OR show an explicit unavailable or error state
AND SHALL NOT present an empty document as a successful load
AND SHALL NOT retain another scope's or file's contents under the requested
file's selection

**Rationale:** Mobile decisions often depend on the files and working state the
agent is using. Read-only server-backed context provides that evidence without
pretending the phone owns the server's filesystem.

---

### REQ-IOS-020: Read Conversation-Scoped Prose Comfortably

WHEN the user opens a supported Markdown or prose file
THE SYSTEM SHALL render a dedicated reading surface with readable typography,
document navigation, and intentional presentations for common Markdown
structures

WHEN the document contains unsupported or malformed markup
THE SYSTEM SHALL preserve the source text in a legible fallback rather than
omit it

WHEN the user returns to the conversation
THE SYSTEM SHALL preserve enough reading position and file identity to make
the transition understandable

**Rationale:** Reviewing plans, specifications, and other prose on a phone
requires a reading surface rather than a transcript card or raw-file dump.

---

### REQ-IOS-021: Comment on Conversation-Scoped Prose Reliably

WHEN a chat-capable conversation's reader displays current contents from the
exact `WorkScope` that is the server-declared live message target
THE SYSTEM SHALL enable note creation
AND bind every note to that exact `WorkScope`, file identity, content revision,
source line, raw line content, and note text
AND create the note only when the source line exists in that bound revision and
its exact raw content matches the displayed anchor
AND maintain the note in memory while that file's reader remains open

WHEN ordinary chat is unavailable
OR the selected `WorkScope` is not the live message target
OR the displayed file contents are stale
THE SYSTEM SHALL keep the prose readable but disable note creation and Send
AND explain why feedback is unavailable

WHEN a note's bound scope stops being the live message target
OR its bound content revision stops matching the current file revision
THE SYSTEM SHALL keep the note visible within the open reader session
AND disable Send until the user refreshes and re-anchors the note against the
eligible scope and current revision, or explicitly discards it
AND, when refreshing, replace every retained note's source line and raw content
as one validated re-anchor operation before updating the session revision
AND allow any note that cannot be re-anchored to be individually discarded
without removing other notes from the open reader session

WHEN the user chooses Send for one or more eligible notes
THE SYSTEM SHALL format and inject them into the conversation's editable message
input according to `REQ-PF-009`
AND represent each injected note bundle as one structural draft contribution
that owns both its editable formatted text and typed authority carrying the exact
`WorkScope`, file identity, content revision, and contribution identity
AND clear the notes and close the reader
AND SHALL NOT deliver the notes independently of that message input

WHILE the user edits a retained review contribution
THE SYSTEM SHALL preserve that contribution's authority binding with its text
AND SHALL NOT represent the text and authority as independently removable data
AND treat a whitespace-only contribution as ineligible retained review text

WHEN the user adds unrelated context before, between, or after retained review
contributions
THE SYSTEM SHALL represent that context as independently editable plain draft
segments at the user's selected positions

WHEN the user explicitly removes a review contribution
THE SYSTEM SHALL remove its text and authority together
AND preserve unrelated draft text and attachments

WHEN the user submits a draft with attached review authority
THE SYSTEM SHALL revalidate ordinary chat capability, the exact live message
target, and the current content revision for every authority binding
AND, when every binding remains valid, enqueue the exact rendered draft text and
all staged image attachments through one ordinary durable message-queue entry
according to `REQ-IOS-002`, `REQ-IOS-003`, and `REQ-IOS-015`
AND SHALL NOT create a sendable ordinary queue entry before that message is
durably persisted
AND, while persistence is pending or has failed, show one optimistic
persistence-pending queue entry that is structurally non-sendable
AND retry its version-fenced disk write when connectivity returns, a valid init
arrives, the app enters the foreground, or an agent turn completes
AND revalidate every attached review authority before each retry and again
before converting a persistence receipt into a sendable ordinary queue entry
AND preserve every draft segment, attachment, and review authority until a
version-fenced disk write positively establishes that the full visible outbox,
including that exact entry, is durable
AND only then clear the submitted draft and its review authority
AND atomically create the canonical ordinary queue entry and its receipt-typed,
persistence-fenced drain request as one conversion transition
AND have that drain attempt only entries covered by positive full-outbox
persistence evidence, in durable oldest-first order, excluding server-accepted
entries and entries with a typed in-flight attempt

WHEN authority becomes invalid while persistence is pending or in flight
THE SYSTEM SHALL detect the authority-evidence change without waiting for
another delivery trigger or persistence receipt
AND invalidate any resulting durable outbox payload
AND remove the persistence-pending entry
AND unlock the draft with typed submission failures so the user can repair or
discard affected review contributions
AND retain a durable, structurally non-sendable invalidation tombstone until a
version-fenced receipt proves that the payload is removed and no earlier or
in-flight write can recreate it
AND retry that tombstone after bounded local-storage failures and when durable
client state is rehydrated after launch

WHEN any review authority binding fails submission-time revalidation
THE SYSTEM SHALL block submission without clearing or changing the draft or its
review authority
AND identify every invalid review contribution with a typed reason distinguishing
unavailable chat, a changed live target, unavailable content, and a changed
content revision
AND allow the user to refresh and re-anchor that review contribution or
explicitly discard that contribution while preserving unrelated draft text
AND clear or recompute the displayed failure set whenever review authority
changes so that no failure identifies a removed or repaired contribution

WHEN the ProductConversation is hard-deleted
THE SYSTEM SHALL invalidate every persistence-pending review payload for that
conversation
AND remove its pending render, composer draft, plain segments, review
authorities, and submission failures
AND retain and retry a durable, structurally non-sendable invalidation tombstone
for each affected payload, including after app restart, until version-fenced
removal is acknowledged
AND retain a permanent deleted-scope fence that rejects delayed ordinary queue
entry creation by creating or refreshing a version-fenced invalidation
tombstone
AND treat the lifecycle's terminal deleted state as the same fence immediately,
before the durable fence projection is processed
AND remove any pending or late-created drain request
AND SHALL NOT allow a later persistence receipt to recreate a queue entry

WHEN the user attempts to close a reader with unsent notes
THE SYSTEM SHALL require Cancel or explicit Discard according to `REQ-PF-010`

WHEN the reader closes after Send or Discard
THE SYSTEM SHALL NOT persist its notes
AND reopening the file SHALL start a fresh review session with zero notes
according to `REQ-PF-011`

**Rationale:** Session-scoped notes protect against accidental loss while the
reader is open, then become an editable conversation draft so the user can add
context before relying on the ordinary message-delivery contract. Typed draft
authority closes the handoff gap: text edits cannot silently erase the scope and
revision checks that make the feedback trustworthy. The precise lifecycle is
specified in `ios_prose_feedback.allium`.

### REQ-IOS-022: Identify Ember in the Conversation List

WHEN the user views the native conversation list
THE SYSTEM SHALL provide a named Ember entry for the Global coordinator, distinct from ordinary conversation rows and lifecycle actions
AND SHALL preserve the existing `openCoordinator()` duplicate-open guard and cached-offline availability behavior
AND SHALL expose truthful accessible naming and disabled-state feedback.

---

### REQ-IOS-027: TestFlight Distribution

WHEN a TestFlight build is uploaded by the hosted workflow
THE SYSTEM SHALL require the build commit to be the head of `main`, again at signing
AND require the newest completed, uncancelled iOS CI run on `main` covering the same iOS sources to have passed

WHEN the workflow signs or uploads
THE SYSTEM SHALL expose signing credentials only in a protected environment, to a job that installs and builds nothing and that verifies the archive it received
AND remove credential files when that step ends, including on failure

WHEN an archive is about to be signed
THE SYSTEM SHALL refuse it, before any credential reaches the signing tool, unless it holds exactly the one unsigned app, with no link, nested bundle, embedded entitlement or code besides the app's executable

WHEN a build is prepared for upload
THE SYSTEM SHALL give it the UTC minute of its archive as build number
AND SHALL refuse it when its version, bundle identifier, SDK, export-compliance declaration or signature is not the intended one, when its binary contains Debug-only code, or when it uses a required-reason API that its privacy manifest does not declare

THE SYSTEM SHALL offer a validate mode that archives, signs and exports without uploading

WHEN the local release command builds a commit
THE SYSTEM SHALL apply the hosted gate, build from a new checkout of that commit, run the unit and fixture UI tests before archiving, and require the commit to still be the head of `main` before signing
AND keep the archive, with the command that goes on from it, when signing or uploading fails

Uploaded builds SHALL be restricted to internal testing.

**Rationale:** The app holds the server password and messages that exist nowhere
else until delivered, so a build must be traceable to reviewed sources and must
install over the previous one.

---

### REQ-IOS-023: Unread Conversations and Mark Unread

WHEN the native conversation list refreshes
THE SYSTEM SHALL show the server's read state for each open conversation row and for the Ember entry, distinguishing new activity from an explicit unread mark

WHILE the user views a conversation with the app active
THE SYSTEM SHALL acknowledge it when it is first shown current and on screen, and again when a notification tap opens it, whether it is shown or covered, and observe new messages as they arrive, using the shared read contract of `specs/conversation-ui/requirements.md` REQ-CONV-027
AND SHALL request an advance only while the transcript is on screen and its stream has delivered the server's snapshot, and only after a list response requested for that advance named its row as the conversation's newest
AND SHALL NOT retry an acknowledgement that was attempted and did not succeed, because a retry could clear an unread mark made since

The read request names no message, so the server advances through the latest message it has on arrival. Output that arrives within the round trip after that list response, or that the client has not yet drawn, can be marked read.

WHEN the user swipes an open conversation row, or long-presses the Ember entry
THE SYSTEM SHALL offer to mark it unread or read

WHEN a conversation row is closed
THE SYSTEM SHALL show it as read whatever read state the server has for it
AND SHALL NOT offer to mark it unread or read

Read-state changes SHALL be online-only operations. The cached offline list SHALL NOT show read state rather than show a stale one.

---

### REQ-IOS-024: Compact Conversation Rows

WHEN the native conversation list renders a conversation
THE SYSTEM SHALL present its state indicator, title, unread indicator, and cached pull request badge on a single line
AND SHALL NOT show the slug, branch, or relative date in the row

THE SYSTEM SHALL distinguish working, needs-you, error, idle, done and unknown
in the state indicator by shape as well as color, so that each is identifiable
in grayscale
AND SHALL expose the state in words to accessibility
AND SHALL scale the indicator with Dynamic Type

WHEN the title and pull request badge cannot fit on one line
THE SYSTEM SHALL truncate the title first and move the badge to a second line rather than hide it

The pull request badge SHALL show the number and, when not open, its state, and SHALL expose the number, state, and review feedback status to accessibility.

---

### REQ-IOS-025: Annotate Agent Messages

WHEN the user selects non-empty text of a finalized agent message, in one text block
or across several
AND the conversation accepts chat
THE SYSTEM SHALL offer Add note in the native edit menu beside the system
selection actions
AND leave native selection, handles, copying and scrolling unchanged
AND SHALL NOT offer it for streaming text, tool interfaces, user or queued
messages, state cards, or editable fields

WHEN accessibility navigation focuses an eligible text block
THE SYSTEM SHALL offer Add note for the whole block as an accessibility action,
without requiring a selection gesture

WHEN the user selects such text without accessibility navigation running
AND the dock holds no note text
THE SYSTEM SHALL show the dock for that selection as for Add note, without a menu
choice
AND move the dock's passage with the selection handles in place, without opening a
second dock or taking focus from the selection
AND SHALL close the dock when the selection clears while its note is blank, unless
the user chose Add note or activated the note field

WHEN the user chooses Add note
THE SYSTEM SHALL show a dock directly above the composer with a short source
preview, a note field, Add to message and dismiss
AND retain the exact selected text and source identity after native selection
clears
AND SHALL NOT open the software keyboard until the user activates the note field
AND keep the dock within the visible area above the keyboard

WHILE the dock holds note text
THE SYSTEM SHALL require Add to message or explicit discard before another
passage replaces it

WHEN the user activates Add to message with a non-blank note
THE SYSTEM SHALL add one annotation owning the complete quotation, its source
identity and the note to that conversation's draft exactly once
AND preserve draft text and the transcript reading position
AND dismiss the dock and acknowledge the addition accessibly
AND SHALL NOT submit a message or focus the composer

THE SYSTEM SHALL give each annotation a stable number in creation order
AND SHALL NOT renumber the others or reuse a number while the draft or its
unresolved submission holds any annotation
AND highlight each annotated passage in every text block it covers and show its
number once, after the last of its text that is not whitespace, where the
transcript draws that text, without changing the message text, restoring both when
the passage's row is rebuilt
AND expose every number where several annotations begin on the same line

WHILE an annotation's sheet row has focus, it is open, or it was the target of a
successful jump and the chip still has focus
THE SYSTEM SHALL distinguish its passage and number from the others

WHILE the draft or its unresolved submission holds annotations
THE SYSTEM SHALL show one chip above the composer, with a touch target of at
least 44 by 44 points, that states how many notes are attached and offers no
bulk removal
AND keep the chip, draft field and send control usable at 390 points wide with
the keyboard shown and at every Dynamic Type size

WHEN the user activates the chip
THE SYSTEM SHALL open one modal sheet listing the annotations in creation order
with number, quotation excerpt and note preview
AND show how many rows are hidden above or below when the list scrolls
AND give each row controls to open it, jump to its passage, and remove it, each
at least 44 by 44 points
AND keep the sheet open and every row in place until the user closes it, leaving
an inert placeholder where an annotation was removed or its submission resolved

WHEN the user opens an annotation from the sheet
THE SYSTEM SHALL show its complete quotation and editable note within the same
sheet, saving edits as they are typed, with removal and jump to passage
AND on return place accessibility focus on the row it came from

WHEN the user repeats a tap at the point that removed a row, or that moved
between the list and the annotation
THE SYSTEM SHALL NOT remove another annotation or send a message as a result of
that repetition

WHEN an annotation is removed
THE SYSTEM SHALL remove its highlight and number together without changing
unrelated draft text or annotations
AND move accessibility focus to an adjacent row, or when none remains to the
sheet's close control

WHEN the sheet closes
THE SYSTEM SHALL move accessibility focus to the chip, or to the composer when
no annotations remain, without scrolling the transcript

WHEN the user requests a jump to a passage
THE SYSTEM SHALL close the sheet only if the passage is found and the transcript
draws it
AND bring the beginning of a passage that covers several text blocks into view
AND otherwise keep it open and explain why the passage is unavailable: that it
is no longer in the conversation, or that it is in a part of a table that is not
shown

WHEN an annotation's quotation no longer matches the text at its anchor, or its
message is not present
THE SYSTEM SHALL keep the annotation editable and sendable with its stored
quotation
AND SHALL NOT highlight any other passage in its place

WHILE an annotation's submission is unresolved
THE SYSTEM SHALL show that it is sending, prevent editing and removing it, and
keep it available to open read-only and to jump to its passage

WHILE the conversation does not accept chat
THE SYSTEM SHALL keep the draft, its annotations and its unfinished note
readable and their passages reachable
AND SHALL NOT add, edit, remove or send any of them

WHEN the user sends a message with annotations
THE SYSTEM SHALL produce the same message text as the web client for the same
draft text, quotation, source message identity and note, isolating the quotation
from surrounding Markdown
AND trim surrounding whitespace from the draft text only, before formatting
AND send it through one ordinary queue entry together with any staged images,
whether the conversation is idle, offline, or mid-turn
AND accept annotations without draft text as a non-empty message

An annotation's anchor is its message, its start and its end, each a block index
and a UTF-16 offset within that block's rendered text, and its quotation. A
quotation of several text blocks has a blank line between blocks, a line break
between a list's items and between a table's rows, and a tab for each column
between a table's cells. It leaves out text inside a closed disclosure, and has all
of a block between its first and last, even one drawn only in part. The block index counts the message's
selectable text blocks from zero in reading order, across all of its agent text
content, and never restarts within a message. Each paragraph, heading, code block,
table cell (header first, then row by row), disclosure summary and source block is
one block when its rendered text is non-empty. A list item's nested blocks and a
disclosure's contents follow it and count whether or not they are shown. A
numbered footnote's blocks count after the body, in footnote order; those of one that
nothing refers to count where it stands, its label being part of the text. Quotes and lists are
containers, not blocks, and their children count. Rules, list markers, task markers
and empty text do not count.

Rendered text is exactly the text view's string. Task boxes, bullets, ordinals,
footnote numbers beside their notes, and code info strings are drawn outside it; a
footnote reference is its number; a soft break is one space and a hard break one
newline; a code block drops its one trailing newline; an image is its alt text, or
"Image" when that is empty.

**Rationale:** Reacting to specific passages of a reply is a core feedback
journey, at a desk or on the move. The presentation follows the compact web
layout in `specs/prose-feedback/requirements.md` (REQ-PF-018, REQ-PF-019) so the
two clients behave alike; ownership differs as REQ-IOS-026 requires.

---

### REQ-IOS-026: Durable Composer Draft

THE SYSTEM SHALL own one composer draft per transcript row, holding its text,
staged images, annotations, and an unfinished note in the dock
AND keep that draft across navigation, backgrounding, process termination and
relaunch

A draft belongs to one transcript row, known when that row's composer opens and
never changed; a row's composer edits only that row's draft.

A draft is non-empty when it has text, images, notes, an unfinished note, or a
submission.

WHEN a composer is shown for a transcript row
THE SYSTEM SHALL show every other non-empty draft of the same ProductConversation
above that composer as a read-only block

WHEN the ProductConversation is in History, or no composer is shown for it
THE SYSTEM SHALL show all its non-empty drafts as the same read-only blocks in
whichever view is shown, including the History view

WHEN a draft is shown as a block
THE SYSTEM SHALL show its text, images, notes, unfinished note and submission
AND offer Copy text, giving the text, the formatted notes, the unfinished note in
the same form, and any submission's text and notes
AND allow its images to be viewed and shared
AND offer Discard, with confirmation, unless the draft holds a submission
AND SHALL NOT append it to another draft or send it

WHILE a row does not accept chat
THE SYSTEM SHALL offer Copy text, image viewing and sharing, and confirmed
Discard for that row's own draft as for a block

WHERE blocks are shown, or would be if a draft were non-empty
THE SYSTEM SHALL also show every visible queue entry of every known row of that
ProductConversation whose composer is not shown, with its text, images, status,
and withholding or failure reason
AND offer Copy text, image viewing and sharing, and for failed and
recoverable-inconsistency entries Retry and Discard according to REQ-IOS-002
AND show an entry and the submission it came from once
AND say when a draft or outbox of such a row cannot be read

WHEN deciding which drafts belong to the same ProductConversation
THE SYSTEM SHALL follow only relations the server supplied, from the list's row
map, Product History, or a lookup by row id
AND store with each relation which of those supplied it
AND SHALL NOT record a row id as a ProductConversation identity that the server
did not supply
AND treat an identity equal to the row id that has no stored source as unknown
AND treat a stored Coordinator mark as the relation of Ember's drafts, which are
never looked up
AND keep a draft with no known relation and show it when its own row is opened

WHEN a server-supplied relation is known for a non-empty draft
THE SYSTEM SHALL store that relation and its source with the draft
AND replace it only with a newer server-supplied one
AND keep it when a list omits that ProductConversation, until the draft is
removed

WHILE online, after each list refresh and when any conversation opens
THE SYSTEM SHALL look up every row that has a stored unmarked draft or a visible
queue entry, is not known to be the Coordinator's, and whose relation is absent
or is only its own row id standing in for one
AND delete nothing because a lookup by row id failed or found nothing
AND ignore a result from an earlier sign-in or cache generation

WHEN the draft changes
THE SYSTEM SHALL save it within one second, coalescing changes made meanwhile
AND save pending changes at once when the conversation closes, the app leaves
the foreground, or the user sends

WHEN a save, a recorded submission, a removal or a queue entry is treated as
durable
THE SYSTEM SHALL require evidence that its revision, or a newer revision with
the same effect, was actually written
AND SHALL NOT treat a superseded or failed write or removal as that evidence

THE SYSTEM SHALL exclude stored drafts from device backup
AND protect them so that they are readable after the first unlock following a
restart

WHEN a draft cannot be saved
THE SYSTEM SHALL keep it usable in memory
AND state that it may not survive a restart
AND retry on later changes

WHEN the draft store is unreadable or written by a newer app version
THE SYSTEM SHALL, when a composer needs the draft, use an empty in-memory draft in
place of the stored one until the process ends, and state that drafts in this
conversation cannot be saved
AND treat the stored draft as unread and SHALL NOT load it again in that process
AND SHALL NOT write or remove the stored file because the in-memory draft was
edited, sent, emptied or discarded; only permanent deletion, sign-out and clearing
local data remove it

WHEN the conversation's stored outbox is unreadable or written by a newer app
version
THE SYSTEM SHALL refuse the send, record no submission, keep the draft editable,
and explain why

WHILE staged images exceed the attachment budget of REQ-IOS-015
THE SYSTEM SHALL keep them all and refuse the send until the user removes some

WHEN the user sends a draft
THE SYSTEM SHALL durably record the sent contents in the draft as a submission
under the identity of the queue entry that will carry them, before that entry is
created
AND, when the submission cannot be recorded, create no queue entry, return the
contents to editing, and explain the failure
AND, when the draft store is unreadable or newer, record the submission in
memory only

WHEN the submission is recorded
THE SYSTEM SHALL, if the conversation still accepts chat, create its queue entry
according to REQ-IOS-002 with the chat text, staged images and annotations
formatted as REQ-IOS-025 requires
AND persist on that entry a mark that it came from a recorded draft, until the
server accepts the entry; an entry from a submission recorded in memory only
carries no mark
AND show the contents as that queue entry and as sending notes rather than as
editable text
AND, if the conversation no longer accepts chat, create no entry and return the
contents to editing

WHEN the queue entry is durably persisted
THE SYSTEM SHALL remove the submission from the draft
AND keep text, images and annotations added after the send
AND SHALL NOT attempt delivery of the entry until that removal is durable,
unless the submission was recorded in memory only

WHEN any delivery attempt is made for a row, by an open conversation or by the
persisted-queue sweep
THE SYSTEM SHALL first try to load that row's draft if it is unread and run
first-load recovery
AND withhold a marked entry only while that draft cannot be read or holds an
unresolved submission with that entry's local id
AND withhold an unmarked entry only while an in-memory submission with that local
id has not been durably queued
AND treat a missing draft as read and empty
AND keep a withheld entry visible as queued with the reason
AND deliver other entries regardless of a withheld one
AND try loading again on each delivery trigger, unless an in-memory draft stands
in for the stored one

THE SYSTEM SHALL include in the persisted-queue sweep every row whose stored
draft holds a submission, or whose draft has not been read in this process,
whether its outbox file is missing, empty, or holds no sendable entry

WHILE a submission is unresolved
THE SYSTEM SHALL accept further editing
AND SHALL NOT start another send from that draft
AND retry the failed write on the delivery triggers of REQ-IOS-004

WHEN a draft holding a submission is first loaded after the process starts
THE SYSTEM SHALL remove the submission if a queue entry with its identity is in
the persisted outbox
AND resume persisting that entry if it is only in memory
AND return its text, images and annotations to the draft, ahead of anything
added later and keeping annotation numbers, only when the entry is absent both
in memory and on disk
AND, while the outbox is unreadable or written by a newer app version, show the
submission's text, images and notes read-only with the reason, allow copying the
text, and decide when the outbox becomes readable

WHILE the draft of any known row of a ProductConversation holds a submission, or
cannot be read
THE SYSTEM SHALL block Close and archive of that ProductConversation, and explain
why

WHEN a delivered entry is rejected, or fails in transport
THE SYSTEM SHALL leave it to REQ-IOS-002 and SHALL NOT restore its contents to
the draft

WHEN a draft whose store is writable becomes empty
THE SYSTEM SHALL remove its stored file

WHEN the conversation moves to History
THE SYSTEM SHALL keep its draft

WHEN a ProductConversation is permanently deleted, by either the live or the
reconciled path
THE SYSTEM SHALL first resolve every row of it known from the deletion event, the
list row map, the history cache, sessions and the relations stored with drafts,
which remain available after a list has dropped the ProductConversation
AND fence all those rows' drafts, whether or not a draft exists, rejecting any
earlier or in-flight save that would recreate them
AND durably remove every one of those files before removing the history cache,
any session's conversation, or any remaining list relation, and before notifying
any owner of the deletion
AND remove the outboxes of the same rows
AND, on a failure or a generation change, leave the stored drafts and their
relations in place so that the deletion is retried, including after a relaunch
AND delete only its own draft for a row with no known relation

WHEN reconciliation decides which ProductConversations were deleted
THE SYSTEM SHALL count a draft only under an ordinary ProductConversation whose
relation to that row came from a server list, Product History or lookup response,
and never under the Coordinator's
AND compare a list only with relations known before that list was requested
AND treat omission from a list as deletion only when a list supplied the stored
relation; omission alone, without one, is not a deletion, so that one still being
provisioned, which lists omit, keeps its drafts

WHEN the user signs out or clears local data
THE SYSTEM SHALL remove every draft and submission, and the stored creation
attempt of the New-conversation form
AND reject any earlier or in-flight save that would recreate them
AND name unsent drafts in the confirmation

These rules cover composers of existing transcript rows. The New-conversation
message belongs to its creation form and creation attempt, never to an IosDraft,
and is not carried into the created row's draft.

Photos being loaded but not yet staged are not part of the draft.

**Rationale:** The client's promise is that it does not lose the user's words.
That includes words not yet sent. The recorded submission makes the handoff to
the outbox recoverable at every point: the same contents are never both editable
and queued after a relaunch, and never neither. The precise lifecycle is
specified in `ios_draft.allium`. Review contributions from the prose reader keep
their own binding and persistence rules in REQ-IOS-021.

### REQ-IOS-028: Transcript Follows Its Tail

WHEN a conversation opens
THE SYSTEM SHALL show its end with its first messages and follow its tail, whatever
the layout does to the view while they load

WHILE the transcript follows its tail and a reply grows
THE SYSTEM SHALL keep the reply's end in view, with what is queued below it
while that takes at most half the view
AND keep it in view when the view's width or the text size changes

WHEN what is queued grows past half the view during a reply
THE SYSTEM SHALL keep only the reply's end in view for the rest of that reply

WHEN the reader, by a gesture on the transcript or its scroll indicator, moves it
so that the end of what is followed is more than 100 points from the bottom edge
THE SYSTEM SHALL stop following
AND move nothing the reader sees as the reply grows or a message arrives

WHEN the transcript moves to its top without a gesture, as by a tap on the status
bar, with the end of what is followed more than 100 points from the bottom edge
THE SYSTEM SHALL stop following

WHEN the transcript moves without a gesture in any other way
THE SYSTEM SHALL treat the move as the transcript's own and keep following or
reading as before

WHEN the reader's gesture has stopped, the finger off the transcript and no flick
coasting, with the end of what is followed within 100 points of the bottom edge
THE SYSTEM SHALL follow the tail again
AND, if the content or the view changed size during the gesture, show the tail
at once; otherwise keep the transcript where the gesture left it

WHILE VoiceOver runs
THE SYSTEM SHALL NOT scroll the transcript to what grows or arrives, since
VoiceOver moves it without a gesture
AND offer the "New messages" control for what arrives instead

WHEN a message is sent from this device
THE SYSTEM SHALL show it and follow the tail again

WHILE a reply streams
THE SYSTEM SHALL draw a message that arrives without ending it, such as one sent
from another device, below the streaming reply
AND, when the reply ends, draw every message in sequence order

WHEN a reply starts or ends, or a message arrives, while the transcript follows its
tail
THE SYSTEM SHALL show it

WHEN a reply starts or ends, or a message arrives, while the reader reads
THE SYSTEM SHALL offer a "New messages" control over the transcript's bottom edge
AND announce it once to assistive technology when it appears
AND remove it when the reader comes back to the tail

WHEN the reader takes the "New messages" control
THE SYSTEM SHALL show the transcript's end and follow the tail again

WHERE the reader asks for reduced motion
THE SYSTEM SHALL show the end, and the control, without animation

Whether the transcript follows is changed only by what the reader does and by
sending, never worked out from where the view is when content arrives: growing
content moves the tail away, and a position test at that moment would take a
follower for a reader. Where a gesture ends decides, not each movement during it:
a flick and the bounce back from past the end move the view both ways. A move
without a gesture is never told apart from the layout's own by its timing: the
layout moves the view without any signal, so only a gesture, or arriving at the
top, is the reader's. Arriving at the top is the layout's when the content, the
view or its insets change with the move, as when an empty transcript is pinned to
its bottom edge while its first messages load, and before the transcript has shown
its first messages at its end.

---

### REQ-IOS-029: Machine-Made Inputs Collapse

A user message whose typed origin is system-generated (sub-agent results, Ember
tracking observations, automatic continuations) is written by Phoenix, not by the
reader. The transcript reads alike on the web and iOS: the web's rule is
[REQ-CONV-023a](../conversation-ui/requirements.md).

THE SYSTEM SHALL render a system-generated input as one muted row by default,
naming its origin ("System input"), a summary and its time
AND use as the summary an Ember tracking observation's captured active count,
review-flagged count and captured review topic, and for any other input its text
on one line, cut with an ellipsis to the web's 80-character budget
AND keep the origin, the summary and the time on one line, the summary cut at its
end where the line is too narrow
AND make the row a touch target at least 44 points tall

WHEN the reader taps the row
THE SYSTEM SHALL show the input's full content in place, selectable and copyable,
with its attachments
AND keep it open while the conversation is shown, including after the row is
scrolled away and back

WHEN the reader taps an open row
THE SYSTEM SHALL collapse it again

THE SYSTEM SHALL expose the row to assistive technology as one button naming its
origin and summary, with its collapsed or expanded state

WHEN a continuation carries a handoff summary, or a system message carries a
product handoff
THE SYSTEM SHALL render it as one "Context boundary · Review handoff" row with the
handoff shown on demand, as the web's completed continuation boundary

THE SYSTEM SHALL keep their own presentations for scheduled-reminder deliveries,
subscription events and a sub-agent's opening task; only system-generated inputs
collapse

The time follows the web's message time: the time of day for today, otherwise the
date. Unlike the web's narrow layout, which lets the summary wrap beneath the origin
([ADR-303](../adrs/303_compact-system-input-summary-may-wrap.md)), the row stays one
line: on a phone the point of the row is that it takes one line. Which inputs collapse is decided only by the typed origin, never by the text;
the text decides only the summary.

---

### REQ-IOS-030: Compact Tool Activity

Long conversations are mostly tool calls; the reader's prompts and the agent's prose
are what they skim for. The web's compact density collapses an agent turn's tool calls
([REQ-CONV-022](../conversation-ui/requirements.md)); on a phone the same need is met by
collapsing each run of tool activity.

THE SYSTEM SHALL offer one setting, "Compact tool activity", that applies to every
conversation and is kept across launches

WHILE compact tool activity is on
THE SYSTEM SHALL render each run of consecutive agent messages that consist only of tool
calls (other than `think`), together with those calls' results, as one row once the run
has at least two calls and every call has its result
AND name in the row the number of calls, each tool with its count in order of first use,
and the number of results that failed
AND make the row a touch target at least 44 points tall on one line

WHEN the reader taps a run's row
THE SYSTEM SHALL show every call and result of the run in place, as without the setting,
and keep them shown while the conversation is shown

WHILE a run has a call without its result
THE SYSTEM SHALL render the run's calls and results one by one, so that work under way
stays in view

WHEN the reader is taken to a passage inside a collapsed run
THE SYSTEM SHALL open the run

WHILE compact tool activity is on
THE SYSTEM SHALL render an agent message that has prose and tool calls (other than
`think`) with its prose in full, followed by one chip per call in order, each naming the
tool, what the call was given, and whether it is done, failed or under way
AND render a bash call's chip across the row with its command, how it ended, how long it
took and the last three lines of its output

WHEN the reader taps a call's chip
THE SYSTEM SHALL show that call and its result in place, and only that call of the message

A call has failed when its result is marked an error, or when a bash command exited
non-zero or was killed; it is under way while it has no result or its bash command is
still running.

THE SYSTEM SHALL NOT collapse agent prose, user messages, or machine-made inputs as part
of a run, and SHALL NOT discard any call or result

### REQ-IOS-031: The Transcript Stays Responsive to Assistive Technology

WHEN an assistive client, such as VoiceOver, Voice Control or a UI test, asks for the
transcript's elements
THE SYSTEM SHALL build elements for the rows in or near the view only, as many for a
conversation of hundreds of messages as for one of a page
AND keep the main thread responding while it answers

WHEN a conversation opens from what the device keeps
THE SYSTEM SHALL show its end without a pause of the main thread longer than 100 ms
once the rows' text has been drawn once in the app

Each row's text SHALL reach assistive clients as text, as it is drawn.

### REQ-IOS-032: Connected-host dictation

On supported phone and tablet OS versions the native composer SHALL offer the connected host’s available speech models, bind the choice to the authenticated server, support selection replacement and follow [the shared voice requirements for destination, user control, editable insertion and the owner API](../voice-input/requirements.md), use the authenticated server connection under REQ-IOS-008 without redirects, and insert the final text as an ordinary edit of the originating REQ-IOS-026 draft. A change of server, row or editing authority SHALL retire that recording. Speech data SHALL NOT enter the draft file, background delivery or offline outbox. The absence of dictation SHALL NOT prevent keyboard input or offline text submission.

One microphone tap SHALL start capture with the remembered model for this host, or with the only available model if the host has no remembered choice. Multiple first choices or an unavailable remembered model SHALL require explicit selection. A separate control SHALL expose the location, model choice and saved recordings without starting capture. The recorder SHALL replace the empty editor during a take, retain staged images and keyboard focus intent, keep nonempty or composing text visible with its selection, and restore the editor when the take ends.

The native composer SHALL distinguish **Stop & transcribe** (edit the draft, never send) from stopping the agent. Pause SHALL release the microphone until explicit Resume. Keep audio and Escape SHALL stop capture and pending transcription, reject late results and retain nonempty audio on the device without starting an upload. Empty takes need no prompt. Before discarding an active, paused, interrupted, processing, review or saved take, the composer SHALL stop capture, revoke pending work and require confirmation for that take. Dismissal and the default action SHALL keep the audio without resuming. The timer SHALL exclude pauses and the input meter SHALL reflect captured sound, including silence. Reduced Motion SHALL avoid scrolling animation.

Native dictation SHALL have no session duration limit. The wire bound applies to each request, not the full recording. The native capture and retry lifecycle SHALL use a device-local journal in place of volatile whole-clip retention and timeout-based deletion. Process bounded contiguous sample ranges in order. A retry SHALL reuse the committed prefix and never append a response twice. A forced seam, incomplete recording, recovered recording or explicit omission SHALL require user review.

The native capture journal SHALL recover only a synchronized prefix for the same server and row, exclude files from backup, apply platform file protection, and clear them with that server’s local data. Losing editing authority SHALL prevent upload and insertion but SHALL NOT prevent the owner exporting or discarding a saved take. A denied owner request SHALL invalidate speech choices for that server until successful capability discovery. Native capture SHALL NOT upload before explicit Stop, Transcribe or Retry.
