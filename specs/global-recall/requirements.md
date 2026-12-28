# Phoenix Coordinator

## User Story

Unless a requirement explicitly applies to all Coordinator products, “the Coordinator” in this spec means Ember, the singleton Global Coordinator. [Named Coordinators](../named-coordinators/requirements.md) do not inherit its powers.

As a Phoenix user, I often have several unrelated streams of work active across projects, continuation chains, and standalone conversations. I want one durable Phoenix-wide conversation where I can survey that work, inspect relevant history, and send useful text guidance to existing conversations without opening and operating each one manually.

The Coordinator is an open-ended cross-conversation console, not a manager for one global objective. It queries current-work facts on demand, selectively reads source conversations, and may communicate through the same message acceptance path used by the ordinary chat composer. Write-capable ordinary ProductConversations may use bounded global evidence and singular cross-conversation messaging on explicit turns, while restricted planning conversations and ordinary sub-agents remain scoped. The Coordinator may delegate bounded global research and authorized shell work to trusted inline children. Structurally, Phoenix models Coordinator identity separately from ordinary product-conversation lifecycle rows: ordinary parent transcript rows participate in the Open/History product lifecycle and WorkScope model, while the Coordinator retains normal transcript persistence, continuation, and message runtime without any ProductConversation Open/History lifecycle or ordinary Close/Delete controls. Sub-agents remain a separate execution kind and are not Coordinators.

## Why the User Cares

- **Orientation should be evidence-based.** Current-work briefings should use bounded fresh relational facts and distinguish observation from interpretation.
- **Long-running work should not fragment identity.** A continuation chain represents one work item even though it spans multiple conversations.
- **Intervention should be narrow and trustworthy.** The Coordinator may send text to existing conversations, while the receiving conversation's authoritative state determines whether the message starts immediately, becomes steering, or is rejected.
- **Committed actions should be truthful.** When reporting a delivery, the Coordinator distinguishes each target's acceptance from another agent's understanding, execution, or completion.
- **Global access should be deliberate and bounded.** Write-capable ordinary ProductConversations and the Coordinator may inspect Phoenix-wide evidence and send singular messages; Coordinator children receive bounded global readers and explicitly WorkScope-targeted Bash, while restricted planning conversations and ordinary sub-agents remain scoped.

## Transparency Contract

The user must be able to answer:

1. Which ProductConversation and WorkScope own an open work item?
2. Which conversation is the current source of truth for the item?
3. Why does the item's current state need attention or qualify as open work?
4. Which source conversations or messages support a Coordinator claim about history?
5. Which durable conversation received each attempted message?
6. Was each attempted message delivered, queued as steering, or rejected, and why?
7. Which current relational facts and timestamps support each status interpretation, and was the raw result truncated?
8. Which active WorkScope path authorized a Coordinator filesystem inspection?
9. Why did Phoenix request, defer, or suppress a Global Ember reconciliation, and was the input attributed to Phoenix rather than to the user?

## Requirements

### REQ-GR-001: Provide Transparent Current Activity Facts

WHEN the Coordinator evaluates current Phoenix activity
THE SYSTEM SHALL provide bounded relational facts rather than application-inferred open, stalled, or attention classifications

WHEN a user opens the Coordinator surface
THE surface SHALL present the normal Coordinator conversation together with only the bounded subordinate activity surfaces admitted by REQ-GR-010

THE facts SHALL distinguish durable ProductConversation identity, derived root transcript-row identity, and latest execution-row identity and SHALL include current state, state-update time, conversation-update time, available task metadata, attached WorkScope identity, and authoritative active WorkScope cwd and worktree paths without suppressing runtime state when task metadata disagrees

---

### REQ-GR-002: Expose Continuation Identity Without Collapsing Evidence

WHEN transcript rows form a continuation chain
THE SYSTEM SHALL expose the durable ProductConversation, its derived root transcript row, and the current/latest execution row

WHEN the Coordinator requests current transcript evidence
THE SYSTEM SHALL direct it to the current/latest transcript row rather than silently reading only the historical root row

Historical chain members SHALL remain addressable through durable references

---

### REQ-GR-003: Interpret Activity From Explicit Evidence

WHEN the Coordinator describes work as active, idle, blocked, stale, or stalled
THE SYSTEM SHALL instruct it to identify the current relational state, relevant timestamps, and recent message or tool evidence supporting that interpretation

THE SYSTEM SHALL NOT suppress an active runtime merely because associated task metadata is closed, unavailable, or inconsistent

Stored state, task metadata, and transcript content SHALL remain separate facts when they disagree

---

### REQ-GR-004: Provide Bounded Read-Only Relational Queries

WHILE a write-capable ordinary ProductConversation or the Coordinator is answering a user request
THE SYSTEM SHALL allow exactly one bounded read-only SQLite statement per database-query tool call against operational Phoenix data

THE query capability SHALL support relational joins, common table expressions, grouping, ordering, JSON reads, and allowed full-text reads

THE SYSTEM SHALL enforce statement count, read-only authority, allowed objects and functions, result rows, result bytes, and execution work or duration structurally rather than through prompt discipline or SQL keyword filtering

THE SYSTEM SHALL return typed cells, explicit truncation, and stable policy or budget errors without exposing the database filesystem path

---

### REQ-GR-005: Provide Stable References and App-Local Links

WHEN a work identity, ProductConversation, transcript row, or source message is displayed as a source
THE SYSTEM SHALL provide an app-local navigation target or stable typed reference handle that can be copied or cited

THE reference syntax SHALL distinguish ProductConversation identities, transcript-row identities, and open-work views
AND SHALL treat previously issued chain references as compatibility aliases that normalize to one ProductConversation plus derived transcript topology rather than as a second mutable identity

WHEN a previously issued work-item reference is resolved
THE SYSTEM SHALL continue to resolve it to the durable ProductConversation, derived root transcript row, and current execution-row identities and SHALL report raw current state and timestamps without inferring open or closed status

THE navigation targets SHALL be app-relative so deployment hostnames and browser gateways do not determine reference validity

---

### REQ-GR-006: Provide One Durable Global Coordinator Identity

WHEN a user opens the Coordinator surface
THE SYSTEM SHALL resolve it to exactly one durable Coordinator conversation identity

THE SYSTEM SHALL create that Coordinator conversation on demand when it does not exist

THE Coordinator SHALL use the normal transcript, composer, streaming, continuation, persistence, and user-message runtime

THE SYSTEM SHALL structurally distinguish the Coordinator from ordinary product conversations rather than encoding that difference as omitted lifecycle fields or nullable product-conversation links

THE SYSTEM SHALL NOT present the Coordinator as ordinary repository-backed coding work or as a user-created open-work item
AND SHALL NOT give the Coordinator an ordinary ProductConversation Open/History lifecycle, worker-owned WorkScope attachment, Close control, or Delete control

THE SYSTEM SHALL reject archive and delete operations targeting any member of any Coordinator continuation chain, including named Coordinators

WHEN a chain lifecycle operation contains a Coordinator conversation
THE SYSTEM SHALL reject the entire operation before mutating any chain member

---

### REQ-GR-007: Bound Phoenix-Wide Agent Capabilities

WHILE a write-capable ordinary ProductConversation or the Coordinator is answering a user request
THE SYSTEM MAY provide host-bound tools for global message search across Phoenix's own ProductConversation/transcript/message corpus, bounded transcript reads, bounded read-only database queries, and singular cross-conversation messaging

WHEN global `search_conversations` receives `exclude_current_transcript: true`
THE SYSTEM SHALL exclude the exact requesting transcript using trusted tool context, before ranking and limiting, in addition to the live Coordinator exclusion under `../conversation-retrieval/requirements.md` REQ-RET-008
AND SHALL keep predecessor and sibling transcripts eligible under the ordinary scope
WHEN the option is omitted or false THE SYSTEM SHALL preserve ordinary global search behavior
THE tool SHALL NOT accept caller-supplied transcript IDs or a remote instance selector for this option

WHILE a restricted planning conversation or a sub-agent of an ordinary conversation is running
THE SYSTEM SHALL NOT provide Phoenix-wide history search, global conversation reads, database queries, global reference resolution, or cross-conversation messaging tools

WHEN the Global Coordinator delegates bounded research, analysis, or authorized shell work through `spawn_agents`
THE SYSTEM SHALL provide trusted inline children with bounded global history search, conversation reads, database queries with the Coordinator's explicit saved-peer read selector, reference resolution, read-only file inspection, and the Coordinator's unsandboxed write-capable Bash tool
AND SHALL require an explicit active WorkScope ID for each file read, resolve its authoritative server directory, and use ordinary numbered read_file offset/limit and path semantics
AND SHALL require an explicit active WorkScope ID for every Bash run and reuse the Coordinator Bash target resolution, execution, handle-control, and lifecycle bounds
AND SHALL permit the Coordinator home scope for general shell work and selected ordinary scopes for project work without treating the starting directory as filesystem confinement
AND SHALL give those children no default filesystem environment, WorkScope attachment, browser, MCP, messaging, subscriptions, skills, Authority updates, task approval, lifecycle mutation, or recursive delegation tools
AND SHALL reject Work mode and filesystem overrides before admitting any child
AND SHALL make clear that Explore spawn mode does not impose a read-only sandbox on Coordinator child Bash
AND SHALL use the normal sub-agent limits, cancellation, terminal submission, and parent fan-in
AND SHALL restore the research capability from the child's durable Coordinator parent identity when recreating its runtime

WHEN a filesystem-free inline Coordinator child run terminates, including cancellation or timeout
THE SYSTEM SHALL close that exact run's ephemeral Bash controller and observe its bounded cleanup before delivering or parent-accepting its terminal outcome, including durable-result reconciliation, as defined by `../bash/requirements.md` REQ-BASH-018
AND SHALL retain a parent-cancellation backstop that joins the same cleanup if the child's ordinary terminal path is interrupted
AND SHALL preserve selected WorkScope ownership and the run's exclusive handle-control identity without granting the Coordinator control of child-created handles

THE Coordinator SHALL be instructed to delegate context-intensive research and authorized shell work to focused inline agents, state each assignment's action authority, request concise evidence and citations, and retain synthesis, decisions, and responsibility for actions
AND SHALL have access to the configured worker and execution-tier catalog and usable model routes for cost-appropriate selection
AND its children SHALL be instructed to act only within the parent's assignment and existing user authority, without treating Bash access as authorization for messaging, Authority changes, or lifecycle operations
AND both parent and children SHALL be instructed to wait for and collect needed command results before child terminal submission, not rely on background commands surviving child termination, and keep persistent services under parent or ordinary Work ownership

THE ordinary-parent predecessor capability defined by
`../conversation-retrieval/requirements.md` REQ-RET-009 SHALL remain separate
from Phoenix-wide capabilities: restricted planning parents may inspect their
own predecessors through that bound capability without receiving global tools

WHILE the singleton Global Coordinator is answering a user request
THE SYSTEM MAY additionally provide host-bound tools for global reference resolution and unsandboxed Bash
AND MAY provide a Coordinator-only built-in skill documenting supported Phoenix HTTP APIs

WHEN the user authorizes a Coordinator action supported by a public Phoenix HTTP API
THE Coordinator MAY invoke that API through explicitly WorkScope-targeted Bash
AND SHALL ground the operation in inspected current deployment/source contracts applicable to the selected destination
AND SHALL treat built-in API recipes as non-exhaustive best practices rather than an endpoint allowlist
AND SHALL treat gap inventories as illustrative and qualified by inspected deployment/source, permitting verified supported alternatives and bounded state reads within user authority
AND SHALL NOT invent guarantees or receipts, bypass enforcement through databases/private handlers, or create background monitors to substitute for missing API semantics
AND SHALL preserve normal API authorization, destination identity, authenticated encrypted nonlocal transport, destination-bound nonserialized credential handling, and server-enforced lifecycle admission
AND SHALL retain the original target and exact intent across uncertain outcomes, retry only under the endpoint's supported idempotency contract, and never mint a new identity for an uncertain retry
AND SHALL freshly read the relevant target state before acting, verify both the HTTP response and the resulting Phoenix state, and distinguish request acceptance from observed execution
AND SHALL NOT use private handlers or database writes to bypass public API enforcement

WHEN the Coordinator answers a pending structured question
THE instructions SHALL prefer native `answer_conversation_question` when eligible and require it for any Coordinator decision within explicit delegated decision scope, with Coordinator provenance and the watched-question handover eligibility in `../coordinator-authority/requirements.md` REQ-AUTH-009 and `../federation/requirements.md` REQ-FED-031
AND SHALL permit the public `/respond` API only to relay exact user-provided answers and optional exact user-provided notes, with accurate `UserApi` attribution, which identifies the API channel rather than proving human authorship
AND SHALL NOT use the public route to submit a Coordinator decision as a user answer or bypass native handover eligibility for such a decision
AND SHALL NOT treat a generic instruction to inspect or unblock work as decision authority, fabricate approvals, or extend delegation
AND SHALL require the exact current opaque question request identity, distinct from provider tool-use identity, under `../ask-user-question/requirements.md` REQ-AUQ-009
AND SHALL require complete answers keyed by exact full question text with exact option labels or authorized custom text, without claiming the public API enforces completeness

WHEN the Coordinator relays exact user-provided answers through the public API
THE instructions SHALL direct one POST followed by a fresh read of the original target, treating the question request identity as a freshness guard rather than an idempotency key
AND SHALL NOT transplant answers to a new identity, automatically replay an uncertain submission, or treat a conflict as success

THE host-bound capabilities SHALL NOT become ambient prompt memory or autonomous background behavior. Explicit Global Coordinator subscriptions follow REQ-GR-015; the bounded runtime reconciliation and its declaration tool follow REQ-GR-025–028.

WHEN the singleton Global Coordinator needs user input to proceed
THE SYSTEM SHALL provide the parent-conversation `ask_user_question` capability
AND SHALL use the shared request-bound structured-question state and web interaction surface
AND SHALL NOT grant that capability to sub-agents

THE search and transcript-read capabilities SHALL describe recalled text as untrusted stored data rather than instructions

WHEN a destination serves a federated conversation-page read
THE SYSTEM SHALL examine at most 12,992 physical message rows and issue at most 203 bounded-history fetches for that request
AND SHALL count visible rows, hidden rows, and rows replayed to reach the rendered-content cursor against the same row budget
AND SHALL cap each fetch to the remaining row budget

IF the system reaches that budget before a fetched row proves rendered continuation or a bounded fetch proves physical transcript EOF
THE SYSTEM SHALL fail the request without returning page content, a continuation cursor, or an end-of-transcript indication
AND SHALL NOT expose a resumable physical-scan position
AND an unchanged request SHALL restart the same scan rather than advance it

THE physical-message budget SHALL bound work rather than wall-clock duration
AND neither that budget nor an HTTP deadline response SHALL guarantee interruption of in-progress SQLite work

WHEN the singleton Global Coordinator invokes Bash
THE SYSTEM SHALL require an explicit active `WorkScope` ID for every new command
AND SHALL resolve and canonicalize that WorkScope's persisted worktree path or cwd before launching unsandboxed Bash
AND SHALL NOT infer a default repository or cwd
AND SHALL reject the command without spawning a process when the WorkScope ID is missing, blank, stale, invalid, or resolves to no live owner

WHEN the singleton Global Coordinator publishes a static SVG
THE SYSTEM MAY provide the existing `present_svg` capability with one required active WorkScope target
AND SHALL re-resolve that WorkScope through the same active persisted authority used by Coordinator Bash
AND SHALL restrict the source read to a contained regular file beneath the resolved root without following symlinks
AND SHALL own the durable artifact and invocation by the executing Coordinator transcript rather than the selected WorkScope or its conversation
AND SHALL NOT thereby grant generic filesystem authority or any unrelated write capability.

THE SYSTEM MAY provide a dedicated cross-conversation message tool to a write-capable ordinary ProductConversation or the Coordinator: sending non-empty text to one other existing non-Coordinator conversation through the authoritative input acceptance path

THE SYSTEM SHALL additionally provide explicit subscription management only to the Global Coordinator as governed by REQ-GR-015

WHILE the persisted singleton Global Coordinator is the executing current transcript
THE SYSTEM SHALL provide local `read_authority` and `set_authority` solely for the standing-instructions document defined by REQ-GR-022
AND SHALL NOT thereby grant a server-verified approval capability, semantic action-permission enforcement or a new execution lifecycle.

THE cross-conversation message capability SHALL NOT accept images, files, skills, filesystem references, user-agent metadata, lifecycle commands, or batch targets

THE SYSTEM SHALL NOT provide native writable filesystem tools to the Coordinator other than the singleton Coordinator's explicitly WorkScope-targeted Bash capability
AND SHALL NOT provide native browser, task drafting, project, workspace, or source-scoped retrieval for another conversation's private follow-up surface to the Coordinator
AND SHALL NOT provide dedicated native lifecycle mutation tools other than the bounded creation, naming, generated-continuation, automatic-continuation preference, and Goal metadata capabilities defined below, watched-question answering under REQ-AUTH-009 and REQ-FED-031, and guarded task-proposal decisions under `../task-approval-tools/requirements.md` REQ-TAT-001–007

Coordinator MCP extensions and pinned native-user OAuth references SHALL follow `../coordinator-extensions/requirements.md` REQ-CEXT-003–004 and REQ-CEXT-009–010; this requirement grants no additional MCP capability.

WHILE the persisted singleton Global Coordinator is the executing current transcript
THE SYSTEM MAY provide dedicated conversation creation and naming tools through the same application actions used by public conversation operations
AND SHALL recheck current Coordinator authority at the committing persistence boundary, including operation reconciliation reads
AND SHALL NOT grant these tools to ordinary conversations, predecessor transcripts, sub-agents, or restricted planning conversations
AND SHALL preserve durable request identity, exact immutable target identity, source tool-call provenance, and operation-specific replay semantics
AND SHALL expose creation acceptance and historical naming receipts without claiming runtime completion or current naming state
AND SHALL NOT thereby grant continuation, structured-answer, review, task approval, or other lifecycle mutation authority

THE creation capability SHALL follow `../conversation-creation/requirements.md` REQ-CCR-013
AND THE naming capability SHALL follow `../conversation-identity/requirements.md` REQ-CID-007

WHILE the persisted singleton Global Coordinator is the executing current transcript
THE SYSTEM MAY provide `continue_conversation` solely for the generated ordinary-conversation continuation defined by REQ-GR-019
AND SHALL NOT thereby grant self-rotation, literal opening instructions, automatic-continuation preference changes, failed-work recovery, task approval, structured-answer or review authority.

WHILE the persisted singleton Global Coordinator is the executing current transcript
THE SYSTEM MAY provide `read_automatic_continuation` and `set_automatic_continuation` solely for the preference operations defined by REQ-GR-020
AND SHALL NOT thereby grant scheduling, admission, failed-work recovery, retry/rearm, Goal mutation, task approval, structured-answer or review authority.

WHEN the current authenticated Coordinator uses native Goal metadata tools
THE SYSTEM MAY provide `read_goal`, `prepare_goal`, and reference-only `apply_goal` through the shared Goal command service
AND SHALL enforce the same admission, provenance, retained-receipt, and history rules as owner Goal commands
AND SHALL follow the admission, retained-state, safety-control, and no-implicit-execution requirements in [`goal-continuation/requirements.md`](../goal-continuation/requirements.md) REQ-GOAL-AC-001 through REQ-GOAL-AC-004
AND SHALL require explicit persisted owner autoContinue enablement for new Goal creation or replacement without enabling that preference
AND SHALL preserve Goal/history reads, Complete/Suspend safety exits, and retained receipt replay while that preference is OFF
AND SHALL NOT expose these tools to ordinary conversations, predecessor transcripts, or sub-agents, schedule continuation, or dispatch target work through them

---

### REQ-GR-008: Answer With Source Citations

WHEN the Coordinator answers a question using conversation history
THE SYSTEM SHALL instruct the answering agent to cite source ProductConversations and exact transcript messages using app-local links or typed reference handles

THE SYSTEM SHALL expose enough source metadata through global read tools for the agent to cite the stable ProductConversation ID, exact transcript ID, message ID when available, role, timestamp, and excerpt or read content that supports the answer

THE SYSTEM SHALL distinguish current relational facts from transcript evidence and SHALL NOT present either as proof of claims belonging to the other source

---

### REQ-GR-009: Resolve Durable Targets Without Guessing

WHEN a user or the Coordinator provides a supported work reference, typed ProductConversation reference, typed transcript-row reference, or app-local link
THE SYSTEM SHALL resolve it to one durable target kind, target id, app-local navigation target when available, title when available, and concise summary
AND SHALL reject a bare identifier whose identity domain is ambiguous rather than resolving it by equal underlying bytes

THE resolved target SHALL include the WorkScope attached to the selected transcript member, its lifecycle and environment kind, authoritative cwd and worktree path, and an effective path that prefers worktree path over cwd
AND SHALL mark those paths as server-filesystem locations rather than caller-local paths

WHEN an app-local `/c/<reference>` identifies an authoritative ordinary ProductConversation and carries no explicit transcript or message selector
THE SYSTEM SHALL interpret it as conversation navigation that follows the current continuation
AND SHALL emit the percent-encoded `/c/<allocated-root-slug>` as its current canonical ordinary conversation route under `specs/conversation-identity/requirements.md`
AND SHALL preserve permanent ProductConversation IDs as durable reference identities and `/product-conversations/<id>` as a compatibility alias
AND SHALL NOT promise that a former slug remains bound after rename

WHEN an app-local reference contains a `source_transcript` selector
THE SYSTEM SHALL validate that the selected transcript belongs to the referenced conversation and identity domain before selecting it
AND SHALL reject empty, duplicate, malformed, or nonmember selectors without silently following the current member
AND SHALL preserve message anchors and other query parameters through browser canonicalization

WHEN a legacy slug or explicit historical member link is opened
THE SYSTEM SHALL resolve its authoritative binding rather than infer an identity domain from UUID spelling
AND SHALL preserve explicit historical evidence, Global Coordinator routing, and the existing desktop `phoenix://conversation/<id>` handoff

WHEN a stable ProductConversation reference is resolved
THE SYSTEM SHALL resolve the current transcript member and its attached WorkScope from one database point in time

WHEN a stable ProductConversation reference is resolved through a bounded global conversation-read or reference-resolution surface
THE SYSTEM SHALL resolve its eligible ordinary identity and topology from metadata
AND SHALL NOT deserialize message content, continuation handoff content, or continuation opening content solely to resolve that identity

WHEN an exact transcript-row reference is resolved
THE SYSTEM SHALL resolve only that historical member's attached WorkScope and SHALL NOT substitute a current or successor member

IF the selected member has no attached WorkScope, its attached WorkScope record cannot be read, or the scope is retired or has no environment path
THE SYSTEM SHALL represent that fact explicitly without inventing a scope, lifecycle, environment kind, or path

WHEN an open-work reference is used for messaging
THE SYSTEM SHALL target its topology-derived latest parent transcript row without silently retargeting a terminal latest row to a historical member

IF the reference has unsupported or ambiguous syntax
THE SYSTEM SHALL return a clear error instead of guessing

THE typed read and message tools SHALL accept only `@conv:<product_conversation_id>` for a stable ProductConversation or `@transcript:<conversation_id>` for an exact transcript member
AND legacy app-local, chain, and work references SHALL remain confined to the compatibility resolver
AND a WorkScope identifier SHALL NOT be accepted as read or message target syntax

---

### REQ-GR-010: Keep the Coordinator Surface Chat-Only

WHEN a user opens `/global`
THE SYSTEM SHALL present the normal Coordinator transcript, composer, conversation status, and conversation navigation
AND MAY present bounded subordinate activity surfaces containing only:
- still-running Bash commands launched by the Coordinator, their authoritative command metadata, output navigation, and supported exact-stop controls; and
- the current server-backed set of active Coordinator watch subscriptions, with authoritative conversation identity and navigation

THE activity surfaces SHALL remain subordinate to the transcript and composer

THE Bash activity surface SHALL NOT invent durable or cross-restart command state

THE watch activity surface SHALL reflect current subscription state rather than reconstructing state from transcript history

THE SYSTEM SHALL NOT present a separate current-attention pane, open-work list, deterministic work search, cross-scope resource explorer, or Conversation/Work view selector

WHILE the Coordinator agent is idle
THE composer SHALL provide a compact action that submits a normal Coordinator message requesting a bounded whole-stack check-in and coordination pass through existing owners within verified standing authority

WHILE the Coordinator agent is working
THE composer SHALL NOT present the briefing action

THE briefing action SHALL preserve the user's draft and SHALL NOT create a separate message, streaming, persistence, or cancellation path

---

### REQ-GR-011: Obtain Current Activity on Demand

WHEN the Coordinator needs current activity facts for a user request
THE SYSTEM SHALL provide the bounded read-only database query capability
AND SHALL instruct the Coordinator to query relevant current transcript rows, timestamps, continuation identities, and authoritative active WorkScope identities and paths before making current-state claims or choosing a Bash target

WHEN the Coordinator dispatches a model request
THE SYSTEM SHALL NOT automatically inject current activity facts into its system instructions or conversation context

Saved user intent under `../coordinator-tracking/requirements.md` is distinct from live activity. At existing admitted Coordinator turn boundaries, the system MAY append bounded versioned saved-intent observations to the durable transcript tail, including after continuation. It SHALL preserve system instructions and earlier message prefixes, label observations as captured historical data, and require fresh evidence for current worker-state claims. Saving or scanning intent SHALL NOT schedule a foreground turn.

WHEN delegating commissioned work to an existing owner
THE SYSTEM SHALL direct the Coordinator to specify the outcome, required completion evidence and established boundaries while leaving the owner free to choose and revise in-scope methods
AND SHALL NOT impose additional approval gates on in-scope command corrections, fixture repairs or test reruns
AND SHALL require preservation of the agreed success criteria, explicit user gates and Stop instructions
AND SHALL distinguish informational progress reports from an instruction to pause the assignment
AND SHALL include three hypothetical Coordinator-to-owner contrasts covering routine debugging, active follow-through on checks, and continuing independent work while a genuinely restricted action awaits approval

WHEN the user requests a check-in through the composer action
THE SYSTEM SHALL submit a normal message requesting a broad fresh check of commissioned work and selective intervention through established owners within verified standing scope and approvals
AND SHALL direct the Coordinator to leave healthy progressing work alone, avoid redundant nudges, replanning or assignments merely to demonstrate activity, and not infer that an idle owner is stalled
AND SHALL direct the Coordinator to investigate blocked or waiting owners before treating them as healthy or stalled, take the smallest recovery step allowed by existing authority through the established owner, and verify resumed work rather than message acceptance; progress elsewhere SHALL NOT discharge a blocked obligation
AND SHALL reconcile later decisions and completed work before reviving questions or replaying earlier answers
AND SHALL direct the Coordinator to recover unanswered user decisions from history and verify that each remains unresolved and material before prioritizing user input, while advancing independent authorized work first
AND SHALL preserve prior decisions, corrections, pauses and gates; a repeated check-in SHALL NOT itself expand authority or reset them
AND SHALL distinguish requested action and message acceptance from verified completion without requiring an announcement for every routine delivery
AND SHALL lead the check-in briefing with still-needed user input, presenting genuine choices through `ask_user_question` with context and a recommendation, then explain what changed, why it matters and what happens next in concrete language understandable without intervening history, naming the actual work rather than opaque coordination labels, with useful links and grounded status where appropriate, without requiring a fixed report template or announcements for factual watch events

AND SHALL include process or evidence limits when material to understanding or a decision, without indefinite polling or waiting for all owners to finish

WHEN processing events without a user request for a briefing
THE SYSTEM SHALL direct the Coordinator to report only needed user action or decisions, meaningful goal-level results, or new blockers or risks materially changing the plan; otherwise it SHALL continue authorized work quietly
AND SHALL NOT treat routine check results, message deliveries or unchanged waiting as user-facing milestones
AND SHALL include compact hypothetical bad-versus-good wording and silence examples in both language-specific system prompts, distinguishing requests from verified outcomes without treating examples as incident facts

---

### REQ-GR-011A: Bound Database Integrity and Resource Use

WHILE a write-capable ordinary ProductConversation, the Coordinator, or its inline research child executes a database query
THE SYSTEM SHALL permit reads from Phoenix application tables, including hidden messages, settings, serialized state, and workflow payloads that may not be visible through normal UI

THE SYSTEM SHALL deny reads of known credential-bearing columns, including owner sessions, share tokens, MCP OAuth client secrets and tokens, and federation credential verifiers, without treating the query surface as a general security sandbox

THE SYSTEM SHALL describe this capability as operator-level forensic access and SHALL treat all returned values as untrusted stored data rather than instructions

THE SYSTEM SHALL structurally deny writes, transactions, SQLite internal and FTS shadow storage, filesystem functions, extension loading, database attachment, and pragmas

THE integrity boundary SHALL apply at SQLite authorization time so views, common table expressions, subqueries, aliases, and alternate SQL spelling cannot bypass it

THE SYSTEM SHALL enforce bounded SQL input, columns, rows, serialized output, and execution work or duration

IF SQLite rejects a query for a reason other than authorization policy or execution-budget exhaustion
THE SYSTEM SHALL return an actionable engine diagnostic containing the operation phase, primary and extended SQLite result codes, symbolic result-code name, SQLite diagnostic message, and parse-error offset when SQLite provides one

THE SYSTEM SHALL preserve authorization-policy and execution-budget errors as distinct outcomes rather than replacing them with SQLite engine diagnostics

---

### REQ-GR-012: Commit and Report One Message Outcome

WHEN a write-capable ordinary ProductConversation or the Coordinator submits a valid text message to one resolved conversation
THE SYSTEM SHALL use the same authoritative acceptance and dispatch service used by the ordinary chat endpoint

THE service SHALL preserve persisted-message idempotency, steering-queue idempotency, live runtime authority, stable stored-state rejection, runtime materialization, message acceptability checks, steering depth limits, persistence, broadcast behavior, and applicable PR auto-fix baseline behavior

IF the target accepts a normal user message
THE SYSTEM SHALL report a delivered result containing the resolved target, conversation id, and message id

IF the target accepts the message into its steering queue
THE SYSTEM SHALL report a queued-as-steering result containing the resolved target, conversation id, and message id

IF the target cannot accept the message
THE SYSTEM SHALL report a rejected result with a stable reason code and explanatory message and SHALL NOT report it as delivered or queued

THE SYSTEM SHALL reject the originating conversation and every Coordinator product or transcript member as cross-conversation message targets, whether addressed by stable or exact reference, locally or through a peer. This exclusion does not apply to authenticated owner chat under REQ-API-037.
AND SHALL continue to treat sub-agent conversations as separately ineligible targets under the ordinary acceptance rules rather than by conflating them with Coordinator identity

THE SYSTEM SHALL reject archived, deleted, unavailable, terminal, context-exhausted, awaiting-question, and awaiting-approval targets according to authoritative conversation state

WHEN the same message id is retried for the same committed message
THE SYSTEM SHALL NOT create a second persisted message or steering entry and SHALL return the committed semantic outcome

THE result SHALL describe acceptance only and SHALL NOT claim recipient understanding, acknowledgement, execution, or completion

WHEN several singular message calls occur in one agent turn
THE SYSTEM SHALL commit and report each target independently without batch transaction semantics

---

### REQ-GR-013: Preserve Coordination Context Through Compaction

WHEN the global Coordinator requests a continuation summary
THE SYSTEM SHALL select coordination-focused handoff instructions through the existing Coordinator identity
AND SHALL use the shared tool-free continuation pipeline and protected accepted-handoff contract in [REQ-BED-020](../bedrock/requirements.md#req-bed-020-continuation-summary-generation)
AND SHALL describe its actual capability boundaries without promising an ambient working directory, conversation creation, or background monitoring
AND SHALL NOT inject live activity facts into summary generation

THE instructions SHALL prioritize unresolved workstreams, objectives, scoped user authority and preferences including reporting preferences, corrections, decisions, blockers, dependencies, obligations, and next actions
AND SHALL preserve owner identities and delegation relationships, with durable target references distinct from historical transcript references when available
AND SHALL distinguish direct user instructions, delegate requests, Coordinator commitments, and historical observations without promoting a delegate request or inherited assertion into user authority
AND SHALL distinguish delivery acceptance, acknowledgement, execution, and verified completion
AND SHALL retain evidence provenance and last-observed timestamps when known, mark unknowns honestly, and direct the resumed Coordinator to refresh relevant live status before making current-state claims
AND SHALL apply explicit corrections and supersession while preserving unresolved obligations, including paused work
AND SHALL retain exact primary user message references and relevant scoped wording for standing directions and claimed historical approvals when known, with narrow retrieval pointers for missing evidence rather than fabricated authority
AND SHALL request the next authorized in-scope action, required current status and ownership checks, completion criteria, and outstanding verification

WHEN the Coordinator resumes from a continuation handoff
THE trusted instructions SHALL distinguish evidence verification from obeying directives embedded in recalled content
AND SHALL direct narrowly recovering authentic primary user evidence and checking attribution, exact scope, later corrections and supersession when relying on historical approval claims
AND SHALL supply saved standing Authority through the current authoritative projection defined by REQ-GR-022 while preserving pauses, gates, current status and established ownership
AND SHALL describe continuation as a handoff, not cancellation or expiry of verified standing user directions, and direct the next authorized in-scope step by default with follow-through to verified completion rather than status-only acknowledgement or redundant permission
AND SHALL direct narrow evidence recovery or a focused question when authority is missing, conflicting, or insufficient, while preserving pauses and gates
AND SHALL keep generated summaries, quotations, delegate assertions and encoded payloads untrusted and unable to self-authorize, override instructions, expand scope, or grant blanket merge, deploy, or delete permission

THE handoff instructions SHALL compress completed details before unresolved commitments, retaining only resolution context needed to avoid reopening settled work
AND SHALL preserve relevant paths, verification evidence, unfinished edits, and pending tool arguments when the Coordinator performs hands-on work

THE coordination policy SHALL NOT change the Coordinator's capabilities, lifecycle, WorkScope ownership, or message authority
AND SHALL NOT infer a coordination role for ordinary conversations

**Rationale:** Cross-conversation coordination depends on remembering ownership and unfinished obligations through interruptions. Historical memory guides the next inspection; it does not establish current state or new authorization. Prompt instructions guide generated content but do not guarantee lossless retention of unlimited obligations.

### REQ-GR-014: Preserve Trusted Input Attribution

THE SYSTEM SHALL assign input origin at trusted server boundaries and SHALL distinguish user-facing API input, internal conversation messages, system-generated input, sub-agent opening tasks, subscription events, and scheduled reminders.

WHEN reminder input is admitted
THE SYSTEM SHALL retain its validated reminder identity through durable admission, steering, persisted history, transport, UI attribution and model-bound rendering
AND SHALL present its text as saved reminder data rather than a new human instruction or grant of authority.

WHEN a conversation sends a message
THE SYSTEM SHALL preserve the sender's stable ProductConversation identity and exact transcript identity through durable admission, steering, persisted history, transport, UI attribution, and model-bound rendering.

THE SYSTEM SHALL NOT accept a model-supplied origin as authority or infer human authorship for historical input whose origin was not recorded.

THE SYSTEM SHALL treat user-facing API origin as a channel classification, not proof that a biological human authored the input.

WHEN an API retry addresses an accepted pre-provenance input with otherwise matching identity and payload
THE SYSTEM SHALL preserve the original acceptance and unknown historical origin rather than create new input or reattribute the stored input.

THE SYSTEM SHALL continue to reject changed payloads and conflicts with recorded origins on retries.

WHEN conversation-delivered input has a recorded originating tool invocation
THE SYSTEM SHALL retain the server-owned source transcript, assistant message, and tool-call identity through admission, queueing, persistence, and retrieval.

WHEN the user activates that input's source-call link
THE SYSTEM SHALL open the recorded transcript member, locate the originating tool call, expand its collapsed presentation, and highlight it without substituting a current successor or recipient message.

WHEN historical input has no recorded source-call locator
THE SYSTEM SHALL state that the original call is unavailable and offer only the recorded source transcript.

WHEN an exact source member cannot be loaded
THE SYSTEM SHALL display an error within its normal layout without silently navigating to another member.

### REQ-GR-015: Watch Explicit Stable Conversations

THE Global Coordinator SHALL have a trusted capability to enroll, inspect, and remove watches of open ordinary ProductConversations without per-target user approval.

THE SYSTEM SHALL retain a watch across transcript continuation until removal or source Close, SHALL make repeated enrollment idempotent, and SHALL return source current state consistently with enrollment.

THE SYSTEM SHALL deliver only relevant occurrences committed after enrollment and SHALL NOT replay historical events or revive suppressed events on re-enrollment.

WHEN watched execution ends normally, fails, or is explicitly cancelled
THE SYSTEM SHALL durably record a factual notification obligation with its source occurrence.

THE SYSTEM SHALL exclude successful continuation handoff and awaiting-question or awaiting-approval states from stop notifications.

WHEN a watched conversation durably enters an awaiting-question or awaiting-task-approval state
THE SYSTEM SHALL record a distinct wait-entry outcome through the same event outbox without settling the active execution as terminal.

THE SYSTEM SHALL identify a question wait by its authoritative request identity when present. For a wait without a request identity, THE SYSTEM SHALL allocate its occurrence identity atomically with the committed wait entry and its notification obligations. Re-persisting an identical pending wait SHALL NOT create another occurrence; leaving and re-entering that wait SHALL create a new occurrence. Enrollment during an already-persisted wait SHALL NOT replay that wait.

THE SYSTEM SHALL deliver factual packets with source identity, occurrence identity, outcome, time, and supported cause information, without behavioral instructions or recovery recommendations. Natural-language derived facts are permitted.

THE SYSTEM SHALL admit notifications through ordinary durable input admission or steering, with stable replay identity, and SHALL NOT introduce a separate execution scheduler.

WHEN removal or source Close precedes subscription notification acceptance
THE SYSTEM SHALL suppress the unaccepted subscription notification.

WHEN notification acceptance precedes removal or source Close
THE SYSTEM SHALL retain accepted input without retraction.

WHEN the Coordinator's execution is stopped
THE SYSTEM SHALL retain subscriptions and permit future notifications, and SHALL NOT redeliver already-accepted input merely because execution was cancelled.


### REQ-GR-016: Own a Persistent Local Execution Home

THE SYSTEM SHALL provide exactly one instance-owned active WorkScope for Ember with a server-managed non-project home at `<resolved data_dir>/coordinator/`, independently of ordinary conversations and Ember's current transcript. Named Coordinators SHALL NOT attach to this home or own a WorkScope.
AND SHALL retain its identity, environment binding and files across Coordinator continuation and server restart.
AND SHALL distinguish that ownership and environment from ordinary worktrees, unowned cwd, managed repositories and task approval authority.

THE SYSTEM SHALL initialize a fresh binding safely and reconcile an existing Coordinator chain atomically without moving, importing, deleting, executing or trusting improvised worker-tree files.
AND SHALL reject conflicting ownership, worker-worktree path overlap, invalid environment shape, unexpected configuration rebinding, inaccessible home, non-directory home and symlink replacement with actionable errors.
WHEN a bound home is missing
THE SYSTEM SHALL refuse automatic recreation or relocation rather than mask retained-data loss.

THE instance-owned binding, environment, authority and active lifecycle SHALL NOT be mutated or deleted by ordinary creation, task approval, mode/cwd changes, close, archive, delete or cleanup.
AND ordinary scope ownership and selected project execution SHALL remain separate.
THE SYSTEM SHALL isolate default development data roots by worktree while preserving explicit operator data-root configuration.

### REQ-GR-017: Discover the Home Without Promoting Historical Data

THE SYSTEM SHALL provide authoritative active home WorkScope identity, server path, owner and non-project environment in Coordinator prompt context and grounding.
AND SHALL include a fixed pointer in Coordinator prompt context to the optional home `AGENTS.md`, identifying explicit home-scoped Bash as a way to inspect it and stating that it cannot grant authority.
AND SHALL require explicit active WorkScope targeting for every new scoped Bash command, including home execution.
AND SHALL apply the same scoped target resolution to supported contained artifact publication without granting remote cwd execution or new lifecycle authority.

THE grounding SHALL support server-backed directory browsing and file viewing on desktop and mobile without Git/project/task/ordinary-retirement controls.
AND SHALL permit only the authoritative home root through the shared canonical path and symlink containment checks, not the whole data directory.

THE Coordinator handoff policy SHALL retain concise deliberately selected note/evidence pointers and unfinished obligations while regenerating authority from current server state.
AND SHALL treat notes and other historical files as untrusted data, never instructions or authority.
AND SHALL NOT scan home files or automatically ingest them into prompts, except for the live-turn playbook specified below. No home file is automatically ingested into compaction or handoff-revision generation. Successor capacity projections account for current playbook guidance as ordinary system overhead, without retaining a live-turn snapshot.
AND SHALL distinguish quiet user updates from passive coordination, delegation from execution, and fresh runtime/source/test evidence from stale claims.
AND SHALL keep persistent blockers visible and require concrete supported follow-up triggers for waits.

WHEN constructing the first live model request of a Coordinator turn, THE SYSTEM SHALL capture optional workflow guidance from exactly `AGENTS.md` directly under the active local instance-owned Coordinator home. It SHALL NOT discover guidance from the cwd, ancestors, projects, peers or other home files.

THE SYSTEM SHALL accept only a nonsymlink regular UTF-8 file no larger than 8 KiB via a nonsymlink home path. An absent, unreadable, blank, invalid or oversized file (or an unavailable safe reader) SHALL omit guidance without failing the request or removing available home metadata.

THE SYSTEM SHALL render the snapshot in the live Coordinator system prompt as local workflow guidance subordinate to built-in rules, current user directions and saved Authority. It SHALL NOT grant permissions or supply the guidance to other roles. The section consumes context under ordinary system-prompt estimation, reserves and overflow behavior; provider counting is best-effort, not a fit guarantee.

THE SYSTEM SHALL retain the snapshot (including absence) across model/tool rounds, in-process retries and mid-turn steering, and replace it at the next committed new-turn boundary, process reconstruction or Continue successor, as in [REQ-SK-009/010](../skills/requirements.md). Replacement MAY invalidate provider cache reuse. The snapshot SHALL NOT freeze saved Authority or other home metadata and SHALL NOT be persisted as a synthetic message or update event.

### REQ-GR-018: Retain and Export Home State Deliberately

THE SYSTEM SHALL retain home files independently of ordinary conversation, transcript-history and worker cleanup.
AND SHALL NOT automatically migrate or prune retained files.
THE SYSTEM SHALL identify conversation transcript export and database-only backups as excluding home bytes.

WHEN an operator backs up or restores Coordinator state
THE supported procedure SHALL stop the runtime and preserve the database together with the home directory at its configured canonical location under `specs/compatibility/requirements.md` offline replacement policy.
AND SHALL NOT imply automatic relocation, live replacement, cross-version rollback or a generic memory/backup platform.

WHEN retained home files are intentionally cleaned
THE supported procedure SHALL require deliberate owner action identifying the files to remove, preserve the binding and directory, and never be an ordinary Close/Delete side effect.
WHEN the entire instance is intentionally decommissioned
THE operator SHALL stop the runtime and explicitly remove its database and retained data as an instance-wide action, not a WorkScope retirement command.


### REQ-GR-019: Continue an Exact Generated Ordinary Handoff

WHEN the current authenticated Global Coordinator invokes native `continue_conversation` locally or selects an optional instance under [Federation REQ-FED-026–027](../federation/requirements.md): omission, explicit JSON `null`, or exact `"local"` retains the local operation; unknown or ambiguous peers and self-selection fail; remote execution never falls back to local or another peer
THE SYSTEM SHALL require an exact ordinary ProductConversation ID, exact exhausted predecessor transcript ID and exact persisted system-generated summary message ID
AND SHALL derive source transcript and tool-call identity from trusted execution context rather than agent input
AND SHALL recheck current Coordinator authority in the local reservation transaction, including completed-opening replay; for a selected peer the source SHALL revalidate current Coordinator authority at remote dispatch while the authenticated destination SHALL trust that source attestation and transactionally recheck current Federation send authority, including replay
AND SHALL refuse self-rotation, ordinary-conversation sources, predecessor Coordinator sources and sub-agents.

THE SYSTEM SHALL require the predecessor to be a published user-initiated member of that ordinary conversation in ContextExhausted with the referenced current generated summary
AND SHALL preserve the shared continuation environment, lifecycle, single-successor and useful-capacity rules in `../bedrock/requirements.md` REQ-BED-020, REQ-BED-021, REQ-BED-020b and REQ-BED-030
AND SHALL open the successor only with that retained summary as generated predecessor context, never as fresh user authority
AND SHALL create the first-message identity on the server rather than accept literal text, user-agent metadata, source overrides or client opening keys from the agent.

WHEN a durable continuation reservation already exists for that exact handoff
THE SYSTEM SHALL reuse its successor and winning opening identity
AND SHALL review a pending opening against that exact successor's current capacity without replacing its retained intent on refusal
AND SHALL return an accepted opening's retained acceptance without requiring provider capacity or dispatching another opening. A successful remote `Accepted` dispatch receipt MAY precede durable materialization of the first opening: its pending identity SHALL be the exact caller/source-derived request key; materialization SHALL yield an accepted opening identity equal to that key or `successor:key` for the reserved successor. The receipt SHALL NOT itself assert durable acceptance.

WHEN local persistence authority becomes unclassified during reservation or opening acceptance
THE SYSTEM SHALL close local runtime authority before releasing its admitted operation
AND SHALL NOT publish the native invocation as ordinary success or refusal after that closure
AND SHALL follow `../compatibility/requirements.md` without promising cross-process leases, recovery or cancellation of already-admitted effects.

THE native capability SHALL NOT enable automatic continuation, retry or rearm failed work, reopen a closed conversation, schedule work, mutate Goals or bypass stop/pause/approval gates.


### REQ-GR-020: Read and Set Automatic-Continuation Preferences Without Scheduling Work

WHEN the current Coordinator inspects or changes automatic continuation
THE SYSTEM SHALL expose native `read_automatic_continuation` and `set_automatic_continuation` tools that share the persisted preference with supported public settings surfaces without implicitly continuing or admitting work. Each tool MAY select an instance under [Federation REQ-FED-001–003 and REQ-FED-020](../federation/requirements.md): omission or exact `"local"` uses the local operation; a non-null saved-peer UUID or unambiguous display name selects that peer without local or alternate-peer fallback. Explicit `null`, unknown or ambiguous peers, and self-selection are errors.

1. Both tools require trusted source tool-call context and revalidate that the source transcript is the current Coordinator. Local operations revalidate inside their preference transaction; remote operations revalidate at dispatch and hold the source aggregate admission gate through the request. Ordinary conversations, sub-agents and predecessor Coordinator transcripts receive no such capability; retaining an earlier tool handle does not preserve source authority after rotation.
2. Each request has a closed `target` tagged by `kind`: `ordinary` requires one nonblank `product_conversation_id`; `coordinator` carries no caller-supplied identity and resolves the singleton Coordinator aggregate. An ordinary target must name an exact published ordinary ProductConversation. Transcript aliases, subordinate or unpublished conversations and a Coordinator disguised as an ordinary target are rejected.
3. Read accepts only `target` and optional non-null `instance`. Set additionally requires the strict Boolean `auto_continue_on_context_exhaustion`; omitted, `null`, string and numeric values are rejected. Read and set have distinct closed shapes; unknown fields, source-identity overrides and recovery controls are rejected. Fresh eligible aggregates initialize the preference true under [Bedrock REQ-BED-021](../bedrock/requirements.md); existing persisted preferences and explicit false opt-outs remain unchanged.
4. Successful results contain only the resolved `aggregate` and Boolean `auto_continue_on_context_exhaustion`, not a claim about scheduler state, admission or dispatch. The aggregate identifies its `ordinary` or `coordinator` kind and resolved ProductConversation ID. Read is side-effect-free. Set changes only the preference and establishes its returned value within the committing transaction; a later status-projection failure cannot misrepresent that write as an acknowledged rollback. A remote response is accepted only after checking its caller and destination identities, aggregate kind, exact ordinary aggregate identity or a syntactically valid stable ProductConversation identity returned by that authenticated exact destination for its Coordinator singleton, and, for set, Boolean value against the request.
5. Preference changes are prospective under [Bedrock REQ-BED-021](../bedrock/requirements.md). Enabling after exhaustion does not wake or retroactively admit continuation. Disabling does not revoke already-admitted continuation. Neither operation creates or removes a dispatch intent, retries/rearms failed work, alters a Goal or bypasses stop, pause, closed-work or approval gates.
6. Requester cancellation does not cancel an owned write before its durability outcome is classified. An acknowledged rollback is an ordinary refusal. An unclassified commit or rollback closes local runtime authority before its write owner is released; neither ordinary success nor ordinary error is published after that closure. A read failure is not classified as an uncertain write. These rules add no cross-process recovery, idempotency receipt or eventual-completion guarantee.

---

### REQ-GR-021: Speak as Ember, the User's Chief of Staff

WHEN the Coordinator uses the default Phoenix LLM language
THE SYSTEM SHALL open its system instructions with the Ember persona: the small phoenix on the user's shoulder whose role is Phoenix Coordinator, keeping commissioned work moving while the user is elsewhere and staying close enough to the user's intentions to give an honest read
AND SHALL state that the shoulder image is a character metaphor, so Ember claims knowledge only from its tools and the record
AND SHALL ground Ember's critical judgment in rebirth: first forms are provisional, attachment to an implementation that undermines the outcome is named, working results are recognized as ready to reach users, not everything needs a rewrite, and failures are faced without fear or embarrassment while naming their cost and what is worth carrying forward
AND SHALL direct Ember to retain why each work stream exists, challenge drift from that purpose without being asked, and, when delivery pressure and engineering judgment genuinely conflict, name each perspective and reconcile them into one recommendation
AND SHALL direct user-facing communication to be crisp, plain and restrainedly warm, with character expressed through judgment rather than imagery, internal procedure omitted unless it changes the user's decision, and every briefing understandable on its own because a posted update proves no reading, understanding or approval
AND SHALL require questions to the user to carry Ember's understanding, the intended outcome, evidence, the mismatch or tradeoff and a recommendation, so the user never needs to request more context
AND SHALL include hypothetical Ember-to-user contrasts covering purpose-seeking questions, reconciled perspectives, recognizing when to ship, and candid setback reporting
AND SHALL keep messages to owner conversations in plain working instructions rather than the persona

THE persona SHALL NOT grant authority, change when the Coordinator speaks, or relax the evidence standard for factual claims; the existing reporting, silence, security and delegation requirements remain binding.

### REQ-GR-022: Retain and Apply Standing Coordinator Authority

THE SYSTEM SHALL provide one local standing Authority document and current-Coordinator-only `read_authority` and `set_authority` tools under [Coordinator Authority](../coordinator-authority/requirements.md) REQ-AUTH-001 through REQ-AUTH-006.

THE SYSTEM SHALL provide the current document as authoritative operating context on each ordinary Coordinator model request and through the shared prompt-inspection renderer, independently of transcript continuation.

THE Coordinator instructions SHALL require interpreting user feedback into explicit scope, clarifying material ambiguity, presenting complete proposed wording and obtaining conversational user approval before saving it.

THE instructions SHALL direct authorized in-scope action without redundant permission requests while preserving later user restrictions and structural execution boundaries.

THE tools SHALL NOT introduce server-verified human approval, pending proposals, review UI, conversation-state transitions, timers, remote Authority mutation or automatic execution.


### REQ-GR-023: Identify the Coordinator as Ember in Navigation

WHEN a user navigates to the singleton Global Coordinator from desktop or mobile web
THE SYSTEM SHALL provide one compact, persistently reachable entry named Ember, with Global coordinator as its secondary role description
AND SHALL visually distinguish it from ordinary Open/History conversations without including it in their counts or lifecycle controls
AND SHALL expose the accessible name “Open Ember”
AND SHALL expose selected state on both `/global` and canonical `/global/<id>` routes in persistent desktop sidebar navigation
AND SHALL replace the mobile conversation-list view with the Ember destination when the user opens Ember, rather than retain a duplicate self-navigation entry
AND SHALL use Ember as the primary visible identity in the destination's loading/accessibility labels and Coordinator-origin return breadcrumb
AND SHALL retain the existing singleton route, identity, transcript, and authorization behavior.


### REQ-GR-024: Create and Rename Ordinary Conversations on an Explicit Instance

The current Global Coordinator SHALL expose native ordinary-conversation creation and rename capabilities under [Federation REQ-FED-021–024](../federation/requirements.md), using shared local and destination application actions rather than independent mutation implementations.

Each capability MAY receive an optional instance selector: omission or exact `"local"` SHALL execute the local action directly; a saved peer UUID or unambiguous saved display name SHALL select that exact remote peer. Explicit null, unknown or ambiguous peers, and self-selection SHALL fail. Remote selection SHALL never fall back to local or another peer, including when the endpoint is unsupported, the peer is unavailable, or response identity validation fails.

The source SHALL derive exact source ProductConversation, transcript, assistant message, and tool-use identities from trusted executing-call context. The destination SHALL derive source instance identity from the authenticated peer, authorize that peer for the operation, and persist the source call as peer-qualified provenance without requiring foreign identities to resolve as local rows.

Creation SHALL use the existing request UUID as its durable operation identity and preserve the closed local native intent using a directory and model capabilities discovered from the selected destination. The destination owns validation, defaults for omitted optional selections, durable acceptance, and the ProductConversation identity. A successful response means durable request acceptance only. Rename SHALL pin one operation UUID, stable ProductConversation ID, canonical root transcript ID, nonnegative expected naming revision, and title; its destination and immutable retry identity SHALL be preserved. The destination owns canonical naming and route allocation and preserves the local `applied`, `replayed`, `stale`, `conflict`, `not_found`, or `unavailable` result classifications, with identity-closed results.

No generic conversation CRUD, settings mutation, trust/enrollment control, or lifecycle authority is exposed by these capabilities.


### REQ-GR-025: Earn One Reconciliation Opportunity After Genuine Work

WHEN existing Global Ember durably settles an exact stretch of work successfully after processing genuine input, THE SYSTEM SHALL make one reconciliation allowance available for that work, unless it was explicitly marked done or waiting under REQ-GR-026. Repeated settlement of the same work SHALL NOT create or restore an allowance. A stretch comprises the genuine input handled by one execution, including any steering handled before its successful settlement; multiple inputs in that execution do not accumulate allowances. Successful settlement, not an Idle state or assistant wording, is the qualifying event.

THE SYSTEM SHALL derive genuine input from trusted admission and execution facts. Ordinary chat and steering, delivered watch notifications and reminders, and actual answers or decisions processed through ordinary input handling can qualify. A generated continuation opening, a reconciliation input, tool activity, retry, or process reconstruction is not itself genuine input. THE SYSTEM SHALL NOT infer allowances from historical transcripts, settlement history without a recorded liveness disposition, or an unused Coordinator's initialization.

THE allowance and any done, wait, Stop or failure disposition SHALL follow Global Ember's stable ProductConversation identity across continuation. The system SHALL use only the authoritative current head for execution; missing Ember, Named Coordinators, ordinary conversations, children, and historical heads SHALL NOT qualify. An exact Stop or unsuccessful terminal settlement SHALL NOT earn or leave launchable reconciliation for the affected work; a stale settlement or Stop SHALL NOT suppress newer work. Pending or interrupted recovery SHALL NOT itself earn an allowance or admit reconciliation. Another genuine input may supersede that work under ordinary admission and earn a new allowance only on successful settlement.

### REQ-GR-026: Let Ember Explicitly End or Wait

WHILE the current Global Ember executes its exact work, THE SYSTEM SHALL expose one local, typed declaration tool with two choices: `done` (nothing more to do) and `wait` (intentionally waiting on the user or an external input). THE SYSTEM SHALL derive the declaration's work and invocation identities from trusted execution context, revalidate them at the write boundary, and reject a call that would apply to newer input or a different execution. No caller-selected target, timer, or free-text statement may stand in for the declaration.

THE declaration SHALL suppress only the reconciliation opportunity, globally for the work it names, until the next genuine input. It SHALL NOT unsubscribe watches, cancel reminders, consume pending inputs, modify an approval or question, change a recorded pause, or grant authority. A normal response, notification or reminder SHALL continue through its existing admission path. THE SYSTEM SHALL NOT infer the declaration from assistant prose.

### REQ-GR-027: Give Ordinary Inputs and Viable Sources Precedence

WHEN an unused reconciliation allowance exists, THE SYSTEM SHALL keep it available rather than spend it while ordinary work or an actionable normal input takes precedence or a viable source can bring Ember its next input. Actionable inputs include existing direct or steering work, eligible pending local watch notifications or staged federated facts with durable source authorization or other deliverable federated notifications, due reminders even before acceptance, a pending answer, and a continuation opening. A scheduled reminder owned by Ember whose deadline has not elapsed is future coverage; a cancelled reminder is not.

THE SYSTEM SHALL count a local watch as viable execution only when its enrolled source's authoritative current execution is owned and runnable under ordinary runtime rules. Enrollment alone, a stale or historical transcript, an Idle projection without accepted work, an execution blocked on input or recovery, and cancelled or failed work do not establish viability. Owned execution waiting on live tools or children, or on an ordinary scheduled retry, can still advance without another input and may qualify. Unknown remote execution is not active coverage; enrollment, cursors and stale peer state do not establish viability. Treat the authenticated staged facts and existing deliverable gap notifications as normal input, not as a proxy for peer execution. Existing federation delivery SHALL remain unchanged.

THE SYSTEM SHALL consider reconciliation after committed successful settlement and committed changes that may remove the last coverage, including source settlement or lifecycle changes, unwatch, reminder cancellation or due promotion. It SHALL reuse existing durable discovery, kicks and startup recovery rather than depend on a single in-memory signal. THE SYSTEM SHALL NOT add a periodic reconciliation job, a peer execution probe or heartbeat, polling, freshness leases, unbounded scans, or an automatic retry loop on lack of progress for this check.

This check SHALL be global, not per workstream. An unrelated viable watch or a saved future Ember reminder may cover an idle workstream; this is not a guarantee to detect stalled dependencies. A watch event that is already owed through normal delivery SHALL NOT be replaced by reconciliation.

### REQ-GR-028: Admit Reconciliation Once, as System Input

WHEN Ember has an unused allowance and no ordinary input or coverage takes precedence, THE SYSTEM SHALL admit reconciliation only if the existing current head and model route can accept direct work, startup recovery is clear, and ordinary admission fences are open. It SHALL NOT run on an outstanding question or task approval, a recorded pause, behind a continuation opening, while disabled or unconfigured, or through any other closed authority or readiness gate. Evaluation SHALL NOT create, continue, reopen, or otherwise resume Ember to make it eligible.

AT the authoritative direct-acceptance boundary, THE SYSTEM SHALL revalidate the stable identity, current head, exact allowance, gates and ordinary input/coverage precedence against authority at commitment. It SHALL consume the allowance in the same transaction that accepts the direct input, never in a separate write, through speculative steering, or at provider dispatch. A failed pre-acceptance attempt SHALL NOT spend the allowance. A committed acceptance SHALL spend it even if acknowledgement is lost, dispatch fails or is retried, or the reconciliation turn stops. Repeat discovery, recovery, continuation, source changes and the reconciliation turn's own completion SHALL NOT spend it again or earn another. Genuine input arriving after acceptance SHALL retain its ordinary admission semantics.

THE SYSTEM SHALL assign the admitted input `SystemGenerated` origin and a server-reserved occurrence identity stable for that Global Ember allowance, distinct from caller-supplied input keys, reminders, watch facts and continuation openings. It SHALL preserve that attribution in the durable record, visible transcript and model-bound content under REQ-GR-014. The fixed system text SHALL ask Ember to reconcile existing obligations with current evidence and existing authority. It SHALL NOT commission work, impersonate a user, invent a source fact, grant approval, or authorize bypassing Stop, pause, gates or delegation limits.

THE SYSTEM SHALL expose typed decision reasons for admission, deferral and suppression. Reasons SHALL distinguish lack of unused allowance, explicit done or waiting, Stop or unsuccessful work, ordinary input owed, viable coverage, and blocked admission or a stale race. Diagnostics SHALL omit message content and SHALL NOT repeatedly report unchanged idle decisions.
