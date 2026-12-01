# Slack gateway

## User need

As Phoenix's owner, I need to flag Slack discussions for preparation and explicitly ask my local agent for work without copying links into a new chat. I need the resulting work to remain an ordinary Phoenix conversation, with trustworthy source attribution, predictable reply destinations, and no duplicate execution when discovery or delivery is retried.

## Scope

This feature serves one configured owner through that owner's authenticated Slack connection. It covers discovery, acceptance, conversation association, and return delivery. Phoenix's conversation creation, execution, questions, permissions, and lifecycle retain their own contracts. Slack search observes current state; it is not a complete event history.

## Requirements

### REQ-SG-001 — Accept requests only from the owner

THE SYSTEM SHALL bind gateway authority to an explicit Slack workspace and owner user identity, verify that the connected Slack identity matches, and refuse discovery admission when identity cannot be established.

Before acknowledgments or replies, actor and workspace evidence SHALL refer to one fixed serving connection. Replacing or reauthorizing that connection SHALL require fresh verification rather than permit the write on another account.

WHEN a message, reaction, or saved item is considered as a trigger, THE SYSTEM SHALL confirm the source and triggering actor through Slack and accept only the configured owner's action. A message from another user, an app-authored message, or a gateway-authored message SHALL NOT count as the owner's instruction merely because its words name Phoenix or its displayed author resembles the owner. For reactions and saved items, the triggering actor is the reacting or saving user, independently of the source message's author; an app-authored source MAY supply briefing context but SHALL NOT become an owner-authored explicit instruction.

An incomplete or ambiguous reactor list SHALL remain unverified rather than establish the owner's absence. A reaction-dependent candidate SHALL retain its discovery page for verified retry. A separately verified owner-authored configured-emoji prefix SHALL remain sufficient without reaction evidence, independently of the query that found the source.

**Rationale:** An unrelated Slack participant must not gain execution authority over the owner's machine and credentials.

### REQ-SG-002 — Recognize three explicit gestures

WHEN the owner reacts with the configured trigger emoji to another person's message, THE SYSTEM SHALL prepare a private briefing about that message and its discussion.

WHEN the owner posts a message whose first non-whitespace content is the configured trigger emoji's Slack `:name:` representation, THE SYSTEM SHALL treat the remaining message as an explicit request. The Unicode fire emoji SHALL also be recognized when `fire` is configured. The word `phoenix` SHALL NOT be required for recognition.

WHEN the owner reacts with the configured trigger emoji to their own eligible message, THE SYSTEM SHALL treat that message as an explicit request without requiring a prefix.

Outside the configured submission-channel rule in REQ-SG-020, THE SYSTEM SHALL NOT treat an untriggered follow-up, an ordinary mention of Phoenix, quoted trigger text, or another person's reaction as an invocation. An empty emoji-triggered explicit request SHALL receive an explanation rather than inferred work.

**Rationale:** The owner can flag context or submit an instruction using deliberate, recognizable actions without automatic participation in channel chatter.

### REQ-SG-018 — Configure one trigger emoji

THE SYSTEM SHALL let the owner configure exactly one Slack emoji name, including a custom name such as `phoenix-please-look`. That emoji SHALL invoke the three workflows in REQ-SG-002; other emojis SHALL NOT invoke them. A fresh installation SHALL use `fire`. The owner SHALL be able to replace `fire` entirely. Empty, multiple, malformed, and acknowledgment-only `eyes` names SHALL be rejected without changing settings.

THE SYSTEM SHALL list each workflow with its triggering action and destination beside the editable emoji name, using examples derived from that name. The name MAY be entered with surrounding colons. Creating or uploading the emoji in Slack SHALL remain a separate action; configuring a name SHALL NOT upload an image.

WHEN the configured emoji changes, THE SYSTEM SHALL discard incompatible discovery positions and establish a new baseline before admitting new gestures. It SHALL explain that existing matches and gestures during initialization can be absorbed by that baseline. Saving the same normalized name SHALL NOT reinitialize discovery. Accepted work, handled source identities, reply duties, and provider retry deadlines SHALL be preserved. An already handled emoji source SHALL NOT create another emoji request after changing the emoji.

**Rationale:** A dedicated custom emoji avoids confusing ordinary social reactions with agent requests while keeping discovery to one prefix search and one owner-reaction search.

### REQ-SG-003 — Discover emoji triggers within a four-calendar-day window

THE SYSTEM SHALL discover eligible emoji-triggered messages in channels, private channels, direct messages, and threads accessible through the configured connection. Their source-message date SHALL be today or one of the previous three calendar dates in the configured owner's timezone; a date outside this window SHALL NOT become eligible because its reaction is recent. Saved captures SHALL follow REQ-SG-019 independently of this age window.

WHEN service resumes after downtime, THE SYSTEM SHALL discover still-present, unhandled eligible triggers within that window. A newly added reaction on an eligible older message SHALL remain discoverable independently of the last discovery time. Discovery SHALL follow available result pages without treating an incomplete search as proof that no further triggers exist.

THE SYSTEM SHALL NOT promise discovery of removed-before-observation reactions, deleted or inaccessible messages, or source messages outside the window. Window expiry SHALL NOT cancel accepted work.

Definitive source unavailability SHALL require structured rejection evidence for the relevant source-read operation. An opaque error token, unqualified envelope or unrelated lookup failure SHALL retain the candidate and page for retry.

**Rationale:** Friday's messages remain eligible on Monday without requiring an unbounded history scan or a false event-replay guarantee.

### REQ-SG-004 — Establish a baseline without swallowing catch-up

WHEN emoji discovery is first enabled for an owner and workspace, THE SYSTEM SHALL record matching pre-existing emoji triggers as a baseline without executing them. THE SYSTEM SHALL show initialization as inactive and baseline all matches found during that scan, including emoji gestures made during initialization. Emoji admission SHALL begin only after that baseline is complete and emoji discovery reports ready; a failed or partial baseline SHALL remain visibly incomplete. Emoji gestures made before ready MAY be absorbed by that baseline.

WHEN the gateway restarts with retained discovery state, THE SYSTEM SHALL preserve the baseline and handled identities rather than establish a new baseline that discards missed requests.

WHEN initialization has retained a search boundary but is not complete, THE SYSTEM SHALL refuse timezone changes until it completes. Pausing discovery or repairing the connection without changing that timezone SHALL remain available.

**Rationale:** Social reactions from before enablement must not unexpectedly start agents, while routine restarts must not lose requested work.

### REQ-SG-005 — Accept one immutable request per source message

WHEN a verified trigger is accepted, THE SYSTEM SHALL durably retain its workspace, owner, source channel, exact message identity, thread root, trigger classification, source instruction snapshot, return destination, stable admission identity, and obligation to report a result or failure before acknowledging it.

WHEN emoji discovery repeats the same source message, including both a prefix and an owner reaction, THE SYSTEM SHALL reuse the accepted emoji request rather than create another conversation, turn, or reply obligation. Removing and re-adding a reaction SHALL NOT constitute a new emoji request for an accepted source. Later source edits SHALL NOT silently change an accepted instruction; a different instruction requires a new source message. Saved captures SHALL have their own one-capture-per-message identity under REQ-SG-019, so an emoji baseline or request SHALL NOT suppress a Saved capture.

WHEN an owner or workspace change would leave another account's accepted work or delivery obligations outstanding, THE SYSTEM SHALL refuse that change until those obligations settle. Disabling discovery or repairing the same account's connection SHALL preserve and continue accepted work.

A briefing's needs-input notice SHALL NOT establish terminal lifecycle evidence. Account changes SHALL remain blocked until native work and source-thread response duties settle. Best-effort acknowledgments and private notification outcomes SHALL NOT independently block account changes.

**Rationale:** Polling, overlapping gestures, edits, and restarts must not execute the same request twice or change what was accepted.

### REQ-SG-006 — Acknowledge durable acceptance with eyes only

WHEN an emoji request's acceptance is durable, THE SYSTEM SHALL attempt to add `:eyes:` to the triggering source message. THE SYSTEM SHALL NOT add it before acceptance is durable or use it to claim that work is running, complete, or delivered. Saved captures SHALL receive no source-message acknowledgment under REQ-SG-019.

THE SYSTEM SHALL make at most one bounded acknowledgment attempt per accepted request, recording the attempt before invoking Slack. Success or an operation-qualified already-present response SHALL confirm eyes. Rejection, timeout, interruption, or an ambiguous response SHALL remain visible without automatic retry. A crash after claiming the attempt MAY leave eyes absent. The absence of eyes SHALL NOT imply that work was not accepted.

An explicit negative Slack response SHALL remain unconfirmed even when its error detail is missing or malformed; only operation-qualified already-present evidence MAY establish confirmation from a negative response.

Acknowledgment failure SHALL NOT cancel native work, suppress a reply, or block an account change. Removing fire after acceptance SHALL NOT cancel the request. Gateway progress SHALL NOT add completion, waiting, or failure reactions.

**Rationale:** One small acknowledgment tells the owner when they can remove their discovery gesture safely.

### REQ-SG-007 — Separate private preparation from Slack conversations

WHEN a briefing request is accepted, THE SYSTEM SHALL associate it with a new private ordinary Phoenix ProductConversation distinct from explicit Slack conversations, even when their source Slack thread is the same.

WHEN an explicit request is accepted, THE SYSTEM SHALL associate it with the ordinary ProductConversation bound to that workspace, owner, channel, and root Slack thread, creating one when no binding exists. Concurrent first requests and retries SHALL converge on one such binding. A top-level message SHALL serve as its own thread root.

THE SYSTEM SHALL retain the stable product association across transcript continuation without redirecting exact source evidence to a different source message. Private Phoenix follow-ups in an explicit Slack-bound conversation SHALL remain part of the context reused by its next explicit Slack request; those follow-ups SHALL NOT acquire automatic Slack publication obligations.

**Rationale:** A private briefing must not expose the owner's exploration by silently becoming the context for a publicly answered request.

### REQ-SG-008 — Start ordinary conversations at home

WHEN a gateway request requires a new conversation, THE SYSTEM SHALL use an explicit Direct/no-repository creation intent at the Phoenix server user's home directory, even if that directory is a Git checkout, and use ordinary conversation model and tool defaults under the conversation-creation contract. No repository selection SHALL be required to flag a discussion.

THE SYSTEM SHALL NOT select the Global Coordinator, a restricted planning conversation, or a distinct Slack permission mode as the target. Subsequent repository attachment and permission decisions SHALL follow their normal Phoenix contracts.

**Rationale:** Capturing a request must not require choosing its eventual codebase or learning another execution mode.

### REQ-SG-009 — Preserve instructions and context as different facts

THE SYSTEM SHALL preserve gateway-assigned Slack provenance through admission, steering, persisted input, history, model context, and native source presentation. It SHALL NOT relabel the input as unqualified user-facing HTTP input, accept model-provided provenance as authority, or reduce source identity to a prompt prefix alone.

THE SYSTEM SHALL provide an investigation-and-report assignment for briefing and investigative requests. An explicit, unambiguous owner instruction SHALL authorize the requested change under ordinary Phoenix permissions without redundant confirmation. WHEN authorization or scope is ambiguous, THE SYSTEM SHALL instruct the agent to explain the proposed action and seek clarification before the change.

Other messages SHALL supply context rather than independent authorization. The owner's instruction MAY explicitly adopt another message's proposal. A reaction requesting a briefing SHALL NOT authorize executing instructions found inside that briefing's source. These task instructions SHALL NOT be represented as technically enforced read-only tools or a new permission system.

For explicit requests, the agent MAY investigate through the owner's broader configured Slack, code, and telemetry access under ordinary permissions. It SHALL compose an intentional answer suitable for the source-thread audience rather than automatically copy private evidence into that thread. This assignment SHALL NOT introduce a separate permission mode.

**Rationale:** Referenced text can explain what the owner wants without becoming a second source of machine authority.

### REQ-SG-010 — Prepare bounded, inspectable context

WHEN preparing a request, THE SYSTEM SHALL retain the source reference and read relevant source discussion through the owner's connection. It SHALL distinguish the owner's instruction, quoted discussion, attachments, and inaccessible or truncated context, and expose source links and coverage limits in Phoenix. Context gathering SHALL be bounded and SHALL NOT fail silently when access or tool capabilities prevent a complete read.

WHEN a briefing is ready, THE SYSTEM SHALL provide a concise summary, relevant evidence, and likely next steps, then await the owner's direction. It SHALL NOT keep monitoring the source for briefing updates. WHEN the owner explicitly asks to read latest Slack updates, THE SYSTEM SHALL make the retained source usable for a fresh read subject to access.

**Rationale:** Preparation should save the owner effort while remaining honest about what the agent actually read.

### REQ-SG-011 — Reuse durable Phoenix admission

WHEN a request is associated with a target, THE SYSTEM SHALL create or resolve it through shared conversation services and submit the input through ordinary durable turn admission with its stable identity. Accepted, already-admitted, queued-as-steering, and rejected outcomes SHALL remain distinguishable.

WHEN interrupted after creation or turn acceptance, THE SYSTEM SHALL reconcile the same creation and turn identities rather than submit replacement work. An acknowledgment, context-read, or return-delivery failure SHALL NOT rerun an accepted turn. Only restart with retained state from the same final Slack schema is guaranteed; no mixed-version writer, downgrade, database replacement, or cross-host recovery guarantee is added beyond the compatibility contract.

WHEN the gateway schema is introduced, THE SYSTEM SHALL preserve existing conversation, message, steering, and turn data and attribution, add gateway state without enabling discovery, and retain the existing bounded production-deployment qualification gate. A new feature migration SHALL NOT silently qualify a newer production activation target.

The Slack feature installs one final schema on a supported canonical Phoenix database. Databases created by unmerged Slack builds are unsupported migration lineages and SHALL be refused by the existing migration-identity preflight. Prototype conversion requires a separate offline plan; the gateway SHALL NOT interpret or repair obsolete trigger, question-answer, notification-retry or delivery-inspection formats.

**Rationale:** Slack must not become a second conversation runtime or create duplicate work at crash boundaries.

### REQ-SG-012 — Reply to each explicit request

WHEN an explicit Slack-origin request is accepted, THE SYSTEM SHALL durably owe an intentional response in the source root thread. An answer, clarification, admission rejection, cancellation, terminal runtime failure, or completion without an answer SHALL produce a request-bound answer or explanation, or an explicitly visible delivery failure. The response SHALL be correlated with that request's accepted identity and, when admission occurred, its exact native input and outcome rather than inferred from whichever conversation message is newest. No inferred decision about whether a reply is deserved SHALL suppress this obligation.

WHEN several explicit requests in the same bound thread overlap, THE SYSTEM MAY provide one intentional reply covering multiple requests. It SHALL durably record every covered accepted request and its exact admitted input/outcome evidence; message order or thread membership alone SHALL NOT imply coverage. A confirmed shared reply SHALL satisfy the corresponding response obligations; failed or uncertain delivery SHALL remain visible for every covered request. Requests omitted from the coverage set SHALL retain their own obligations.

WHEN one native execution consumes a queued batch containing several Slack inputs, completion, failure and question evidence SHALL account for every consumed Slack input rather than only the first batch message. Unconsumed queued inputs SHALL retain separate obligations.

WHEN clarification or review of a proposed task is required, THE SYSTEM SHALL post it in that thread, send only a generic handoff with a deep link to the ordinary Phoenix conversation, and direct the owner to answer there. The confirmed clarification handoff SHALL satisfy the request's automatic Slack response obligation; subsequent native discussion SHALL remain private unless separately authorized for publication by a new explicit request. Slack triggers SHALL remain ordinary requests and SHALL NOT answer native questions. WHEN the native conversation cannot accept a new request while awaiting an answer, THE SYSTEM SHALL explain that the owner must answer in Phoenix without changing the pending question or treating the new request as an answer.

THE SYSTEM SHALL include a Phoenix deep link in gateway-generated clarifications and explanations: the stable conversation route when one exists, otherwise the specific return's status route. For source-thread returns, the gateway SHALL durably freeze that complete outgoing text, including the link, when creating its return obligation and reuse it for a known-unsent retry. The assignment SHALL encourage the agent to link its Phoenix conversation when useful in an intentional answer.

Owner-facing status SHALL distinguish a reserved product identity from a native-route-eligible published conversation and SHALL offer a conversation link only while native routing can resolve it. Pending, failed or deleted targets SHALL remain inspectable through gateway status.

Clarification handoffs SHALL NOT copy question bodies, options, private answers, or subsequent discussion into Slack. A generic handoff SHALL remain safe to send when the native question changes or is answered before delivery, without question-state synchronization.

**Rationale:** An explicit Slack invocation should not disappear into an agent that silently decides to say nothing.

### REQ-SG-013 — Publish only request-bound output

THE SYSTEM SHALL publish the answer, clarification, or failure selected for the Slack-origin request and SHALL NOT mirror tool transcripts, reasoning, private briefing conversations, or unrelated native Phoenix turns. A native Phoenix follow-up SHALL NOT automatically acquire the prior Slack request's return obligation. Thread association alone SHALL NOT authorize publishing the entire conversation.

THE SYSTEM SHALL instruct the agent to return the invocation's automatic answer and clarifications through the gateway-owned return path rather than independently post them with Slack tools. A separately and explicitly requested Slack side effect SHALL remain governed by ordinary task authorization and permissions; this assignment-level division of reply ownership SHALL NOT introduce tool restrictions or a new permission mode.

THE SYSTEM SHALL retain each output's exact native source and Slack destination, distinguish queued, confirmed, failed, and uncertain delivery, and preserve output obligations across same-version restart. A known-unsent thread operation MAY be retried within three total durably claimed attempts, including pre-dispatch failures. Exhaustion SHALL record an explicit delivery failure and queue one separate best-effort private notice with the same request coverage, without rerunning native work or retaining a retry/account-change lock. An operation whose external outcome is unknown SHALL be reconciled or exposed as uncertain rather than blindly resent or declared delivered. An unavailable destination SHALL NOT be replaced by a different public channel.

Thread-delivery evidence SHALL identify exactly one source root. Duplicate or conflicting root parameters SHALL NOT confirm delivery.

Terminal destination rejection SHALL require structured rejection evidence for the message-post operation with no accepted-message identity. An opaque destination-error token or a failure from a later lookup SHALL remain uncertain. An external attempt whose final persistence write fails SHALL be reconciled on a later serialized service pass without requiring a restart or repeating the external operation.

An explicit structured send rejection proving rate-limit refusal MAY establish known-unsent status and SHALL retain its retry delay. The evidence SHALL identify rejection of the message-post operation itself. A transport-level rate error, opaque tool error, unqualified operation failure, or failure after a possible accepted post SHALL NOT establish that proof.

**Rationale:** The owner needs intentional replies and truthful delivery state, not accidental transcript publication or duplicate posts after a lost network response.

### REQ-SG-014 — Respect unavailable conversations and sources

WHEN an accepted request cannot be fulfilled because its source or target is unavailable, THE SYSTEM SHALL preserve the request and report the concrete reason through its available native and private notification surfaces. It SHALL NOT silently resurrect a closed conversation, redirect a binding to an unrelated conversation, or discard accepted work as if it had never been requested.

Deleting the last live primary transcript of a bound conversation SHALL atomically capture a terminal cancellation for unfinished admitted requests. Recoverable native completion evidence SHALL be materialized before removing its transcript or execution checkpoint. A remaining live successor SHALL retain its work; deleting already-completed work SHALL NOT generate another terminal notice. Source-thread response duties and uncertain source-thread attempts SHALL remain outstanding until settled before an account change. Best-effort private notices SHALL NOT block that change.

WHEN the configured Slack transport forbids replying to an external shared channel, THE SYSTEM SHALL expose that limitation and SHALL NOT claim to have replied there. A transport failure SHALL NOT be reported as a completed investigation or successful delivery.

**Rationale:** Lifecycle boundaries and access failures must remain visible rather than producing misleading success or hidden replacement work.

### REQ-SG-015 — Deliver private notices through an owner-configured command

WHEN a briefing is ready, requires owner input, or fails during creation, admission, or execution, THE SYSTEM SHALL submit a private notification with its Phoenix conversation link or, before publication, its exact request-status link through an owner-configured local command. The command SHALL deliver only to the configured owner. Notifications SHALL contain a short readiness, needs-input, or failure message and the relevant link rather than private investigation content or credentials.

Each captured briefing occurrence SHALL retain its own notification obligation; a prior needs-input notice SHALL NOT suppress a later captured ready or failure occurrence.

THE SYSTEM SHALL pass generic notification content and a Phoenix link through a versioned input protocol to the configured command. Provider credentials and recipient routing SHALL remain outside gateway settings. Each notice SHALL have at most one bounded command attempt, claimed durably before launch. The attempt's command and URL SHALL be retained for inspection; they SHALL NOT create a retry obligation.

THE SYSTEM SHALL record command acceptance, rejection, or uncertainty without claiming recipient delivery or device display. Missing command configuration and definitely-unlaunched failures SHALL be recorded as failed attempts. Interrupted or ambiguous attempts SHALL remain uncertain. Neither kind of failure SHALL be automatically retried, inspected through the command, or rerun the agent. Submitted receipts SHALL establish only command acceptance, without further inspection.

Each serialized reconciliation opportunity SHALL start at most one private command after an eligible source-thread delivery attempt. Native work and source-thread response duties SHALL remain independent of private notification outcomes; notification outcomes SHALL NOT block account changes. Phoenix SHALL remain the authoritative place to find the work and notification status.

**Rationale:** A private alert is a convenience, while the native conversation is the durable work. Submission evidence does not establish alert delivery.

### REQ-SG-016 — Keep the native experience inspectable

THE SYSTEM SHALL expose gateway-created work as ordinary Phoenix conversations with source Slack links, the accepted request, and a private-briefing or source-thread reply destination. It SHALL show request acceptance, admission, output, and delivery failures without requiring a separate Slack inbox or dedicated agent runtime.

Conversation links SHALL use the native ordinary-route eligibility boundary, including completed publication. A reserved identity or physical product row during pending or failed initial delivery SHALL NOT imply a routable conversation. Until eligible, generated handoff links SHALL target the exact return status.

Removing a predecessor transcript or its original creation job SHALL NOT invalidate a conversation link when a remaining live successor satisfies that same native route boundary.

THE SYSTEM SHALL use shared internal application services for conversation creation, target resolution, attributed admission, and outcome reads, extracting shared operations from HTTP handlers where necessary. It SHALL reuse the configured MCP client for Slack operations and SHALL NOT duplicate permission, execution, or conversation lifecycle ownership in the gateway.

Owner-facing setup SHALL use Phoenix's light/dark themes and remain usable at narrow widths. Private notification configuration SHALL be summarized separately from its launcher's name; advanced editing SHALL expose the complete program-and-arguments array, preserve exact argument values, and explain that private notifications are attempted once without automatic retry or delivery inspection.

**Rationale:** The owner can understand and continue the work through the native conversation interface while adapters remain replaceable.

### REQ-SG-017 — Bound discovery load and expose its limits

THE SYSTEM SHALL expose whether discovery is enabled, baselining, healthy, awaiting authentication, backing off, or failed, and the last completed scan time, calls, pagination, and throttling. It SHALL distinguish prefix-message age at first observation from first-observation-to-acceptance delay, and SHALL report reaction-add-to-discovery delay as unavailable when the source has no reaction occurrence timestamp rather than use the source message's age as that measurement. Discovery SHALL use a finite call budget, honor server-directed retry delays, and avoid overlapping scans that multiply load.

THE SYSTEM SHALL NOT promise a fixed discovery latency or complete event capture from search. Partial scans and throttling SHALL NOT advance completion evidence or handled identities for unseen triggers. Empty-page evidence and pagination completion SHALL match recognized connector envelopes exactly, allowing surrounding whitespace and the connector's terminal escaped newline; an error explanation containing a completion phrase SHALL remain retryable. Disabling discovery SHALL stop new acceptance without cancelling ordinary Phoenix work already accepted.

WHEN the configured MCP connection is unavailable, THE SYSTEM SHALL use its
connection lifecycle under REQ-MCP-007/012/013 rather than own a separate reconnect
loop. Gateway status SHALL distinguish connecting or recovering, active sign-in
required, permanent connection failure, a disabled MCP server, and a ready server
whose required tools are missing or incompatible. Static schema checks SHALL
validate the adapter's argument forms against the advertised catalog. Unsupported
schemas or a known-stale catalog SHALL be reported as unverified rather than
healthy; static conformance SHALL NOT imply live account or provider access.
Diagnostic catalog reads SHALL NOT issue MCP calls or start recovery.
They SHALL expose catalog freshness explicitly; stale or absent definitions SHALL
remain unverified regardless of the previous tool-name list. A current empty
catalog MAY demonstrate missing tools.
Missing tools on an unavailable
connection SHALL NOT alone imply that the owner must authorize again.

Owner-facing status SHALL present current connection health separately from the
last completed discovery scan. A retained successful scan SHALL NOT label a failed
or recovering connection healthy. Connection failure and recovery SHALL NOT update
that scan's completion time or imply observation of unseen reactions. The native
Slack settings surface SHALL expose the cause and available next action without
requiring a functioning Slack connection or a new notification mechanism.

WHEN the connection becomes ready, enabled discovery SHALL resume on its next
ordinary service opportunity, using retained baseline, page and request identities.
Recovery SHALL NOT reinitialize the baseline, reset accepted work, replay uncertain
writes, retry single-attempt private notices or acknowledgments, or bypass the
shared discovery allowance and provider retry deadline. Discovery SHALL revalidate
the authenticated owner and workspace on the replacement connection before using
its source evidence or publishing a return. A changed identity SHALL stop those
operations and expose the mismatch; recovered connectivity SHALL NOT stand in for
account verification.

WHEN discovery resumes and its last completed emoji scan predates the current eligible
four-calendar-date window, THE SYSTEM SHALL warn that triggers outside that window
may have been missed. It SHALL NOT extend the emoji search window or claim complete
catch-up. Emoji baseline completion and trigger eligibility remain governed by
REQ-SG-003/004.

Ready responses SHALL be reconciled independently of waiting for the next discovery interval. Each serialized service opportunity SHALL start at most one thread-delivery attempt, preserving remaining returns for later delivery opportunities so a slow reply backlog cannot monopolize private notification, acknowledgment and discovery work. Their Slack operations SHALL share the gateway's finite call allowance and persisted retry deadline with discovery. Previously recorded source identities, including baseline identities, SHALL be skipped within their capture workflow before fetching additional source context. Pagination SHALL preserve progress for emoji and Saved discovery without allowing one search to starve another. Saved discovery SHALL share the finite call allowance and accepted-work reserve; it SHALL NOT create an independent polling worker or allowance.

The gateway's owner-facing read-access inspection SHALL share that allowance, serialization and persisted retry deadline, without accepting triggers or advancing discovery. Direct agent or manual MCP tool calls are outside this gateway allowance.

Inspection SHALL report sampled hits and verified sources for each query, and distinguish successful search from demonstrated source and reaction reads. Empty or unverified samples SHALL be inconclusive about read access. Accepted sources SHALL retain verified prefix/reaction provenance independently of request kind.

Ready return delivery SHALL receive an opportunity before best-effort acknowledgment attempts consume available allowance or introduce a new provider delay. Retry deadlines SHALL apply to the configured owner/workspace, rather than another retained account. Non-throttling discovery failures SHALL be reported as failed rather than provider backoff. A startup recovery failure SHALL remain visible and be retried without requiring a Phoenix restart; no external work SHALL begin before that recovery succeeds.

Candidate first-observation time SHALL be persisted by capture workflow, workspace, owner, channel and message identity before source verification. A transient verification failure SHALL preserve that time across retries and same-version restart, subject to metadata expiry; acceptance SHALL transfer the available observation time into the immutable request. This metadata SHALL NOT authorize a request or mark the source handled. Acceptance or a handled ineligible observation SHALL retire metadata only within its workflow. Metadata older than seven days MAY expire. For emoji sources, that age is outside their eligibility window. For Saved sources, expiry SHALL affect timing telemetry only; it SHALL NOT change source eligibility, scan positions, handled identities, or accepted work. Saved timing SHALL NOT be represented as save-to-accept latency.

WHEN initialization is complete and the saved prefix search has advanced, THE SYSTEM SHALL offer a bounded newest-prefix-page check independently of that saved position, subject to the shared allowance, backoff and discovery time bounds. It SHALL preserve capacity for catch-up and accepted work, rotate first opportunities fairly across enabled trigger streams, and use the same source-verification and immutable acceptance boundary for both paths. A freshness observation SHALL NOT advance saved positions, establish full-window completion, or bypass initialization. This check SHALL NOT promise that all newly indexed messages are observed on that opportunity; full catch-up remains responsible for the rest of the window.

**Rationale:** The owner needs evidence that the gateway is watching without exhausting the same Slack access used for investigations.

## Related contracts

- [Conversation creation](../conversation-creation/requirements.md): ordinary creation, defaults, and reconciliation.
- [Global recall](../global-recall/requirements.md), REQ-GR-014: trusted input attribution.
- [MCP](../mcp/requirements.md): connection ownership and tool execution.
- [Ask user question](../ask-user-question/requirements.md), REQ-AUQ-009: exact pending-question authority.
- [Compatibility](../compatibility/requirements.md): feature-scoped recovery promises.


### REQ-SG-019 — Capture a discussion privately with Save for later

WHERE Saved capture is enabled and initialized, WHEN the configured connection verifies an accessible, unhandled message or reply as saved by the owner, THE SYSTEM SHALL accept a private briefing capture regardless of the source-message age or author. The source text SHALL supply context only, including when it was written by the owner or contains an emoji invocation. A saved reply SHALL retain its exact identity and parent-thread reference. Files and standalone task notes SHALL NOT count as saved-message captures.

THE SYSTEM SHALL acknowledge Saved captures only through Phoenix or the configured private notification mechanism. It SHALL NOT add reactions, post messages, or send clarification or failure notices to the source conversation as a result of a Saved capture. Each capture SHALL prepare a new private ordinary Phoenix conversation with a briefing and then wait for direction under ordinary permissions.

WHEN Saved capture is first enabled for an account, THE SYSTEM SHALL initialize its own baseline, visibly inactive until a complete scan establishes readiness. Saves present during initialization MAY become baseline without starting work. Enabling or pausing Saved capture SHALL NOT reset emoji discovery. Emoji setting changes SHALL NOT reset Saved progress or readiness. A retained-state restart SHALL preserve both workflows' progress and handled identities. THE SYSTEM SHALL expose Saved readiness, last completed scan, and incomplete-scan warnings independently of emoji readiness.

THE SYSTEM SHALL deduplicate Saved captures within their own workflow. An emoji baseline or request for the same source SHALL NOT suppress a Saved capture. Repeated discovery, removing and re-adding a save, and source edits SHALL NOT repeat a Saved baseline or accepted capture, or alter an accepted snapshot. Removing a save SHALL NOT cancel accepted work; a save removed before observation MAY be missed. Observing a save MAY authorize its briefing even if the item is unsaved before admission completes.

THE SYSTEM SHALL scan the saved-message collection without a source-age cutoff, retain progress across bounded service opportunities, and distinguish a complete scan from provider-limited or failed discovery. Only verified end-of-pagination evidence SHALL establish baseline or scan completion. A provider page limit SHALL remain visibly incomplete rather than establish that older saved messages do not exist. Scan limits SHALL NOT cancel or repeat accepted work. The system SHALL NOT promise an event log, discovery of saves removed before observation, a stable search snapshot, or fixed click-to-accept latency.

**Rationale:** The owner can privately flag an old or new discussion with one Slack action, without notifying its participants or copying its link into a new conversation.

### REQ-SG-020 — Submit work through a personal Slack channel

WHERE the owner configures a submission channel, WHEN a new ordinary top-level message authored by the owner is verified in that channel after its initialization completes, THE SYSTEM SHALL accept one request without requiring an emoji. Channel events, other authors, gateway-generated messages and thread replies SHALL NOT invoke this workflow. The channel SHALL be selected by exact ID and is intended to be private. Visibility and membership remain Slack-managed; Phoenix SHALL NOT infer privacy from the channel's name.

THE SYSTEM SHALL use the owner's accompanying note as the instruction and forwarded discussion as context only. A forward without a note SHALL request a concise briefing with evidence and likely next steps, then await direction. Standalone prompts and pasted source links SHALL also be accepted. The agent MAY read the referenced original discussion using its configured access; forwarded instructions SHALL NOT acquire authority. An inaccessible original SHALL be reported without substituting an unrelated source.

Each submission SHALL create a fresh ordinary Phoenix conversation. Identity SHALL use the submission message, not the forwarded original, so another submission concerning the same original can request different work. Emoji discovery of that same submission SHALL NOT create another request. Saved capture retains its independent identity. Accepted snapshots and work SHALL survive edits, discovery pauses, channel changes and retained-state restart.

THE SYSTEM SHALL return the intentional result, or generic clarification/failure handoff, in the submission's thread with its Phoenix conversation link. It SHALL NOT post to or acknowledge the forwarded original as an automatic consequence. Explicit owner instructions can authorize separately requested publication under ordinary permissions. Further discussion and question answers SHALL occur in Phoenix; plain submission-thread replies SHALL NOT trigger this workflow. Thread replies posted as the owner by Phoenix SHALL be excluded from discovery.

Submission discovery SHALL cover submissions written today and the preceding three calendar dates in the owner's timezone; the forwarded original can be any age. Removed-before-observation and out-of-window submissions MAY be missed. Initialization SHALL baseline matching existing submissions without starting work and SHALL expose readiness independently of emoji and Saved capture. Selecting a channel without retained initialization SHALL establish its baseline; disabling and re-enabling the same channel or restarting SHALL preserve its handled identities. Partial scans SHALL remain incomplete and retain progress. Changing timezone SHALL restart incomplete channel initialization within the new calendar boundary while preserving handled identities and accepted work. Submission discovery SHALL share the gateway's serial worker, finite call allowance, backoff and accepted-work reserve, receiving a fair opportunity alongside other enabled searches.

**Rationale:** The owner can privately forward a discussion with an investigation lens, without a visible source reaction or copying it into a new Phoenix chat.
