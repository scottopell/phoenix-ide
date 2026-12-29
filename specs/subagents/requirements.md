# Sub-Agents

## User Story

As a developer using PhoenixIDE, I need the agent to delegate independent
tasks to parallel sub-agents so that complex operations complete faster and
the agent can synthesize multiple perspectives without exhausting its own
context window.

As a developer, I need the parent to return unfinished work or targeted
follow-up to the same child so it can use its prior reasoning, tool history,
and edits.

> Detailed behaviour (states, transitions, authority rules, qualified Work
> admission, and cwd scoping) lives in [`subagents.allium`](./subagents.allium)
> and [`bedrock.allium`](../bedrock/bedrock.allium).
>
> Named workers supply optional personas and execution preferences; see
> [`../agents/requirements.md`](../agents/requirements.md). A task can select a
> worker, a configured tier, or an exact model route. These choices do not grant
> authority.

## Requirements

### REQ-SA-001: Parallel Task Execution

WHEN LLM requests sub-agent spawn with one or more tasks
THE SYSTEM SHALL validate and admit the complete batch atomically before any child starts
AND SHALL create an independent conversation for each admitted task
AND SHALL persist each child's opening task in that admission with the sub-agent-task input origin, distinct from system-generated input
AND execute admitted Explore children in parallel
AND execute admitted Work children according to the parent-model qualification policy in REQ-PROJ-008

IF any task in a requested batch is invalid or the complete batch is not admissible
THEN THE SYSTEM SHALL admit no child from that batch

WHEN spawning sub-agents
THE SYSTEM SHALL assign a mandatory time limit to each sub-agent
AND default execution authority to read-only if not specified (see REQ-PROJ-008)
AND enforce a max turn limit per sub-agent (read-only: 20, write-capable: 50, overridable)

WHEN more than 10 sub-agents are requested in a single spawn call
THE SYSTEM SHALL reject the call with an error

**Rationale:** Users benefit from parallel task execution for code review,
exploration, and divide-and-conquer problem solving. Spawning sub-agents
keeps the parent's context clean for synthesis. The default authority is
read-only (cheap, safe) unless the LLM explicitly requests write capability
against the parent's attached `WorkScope`.

**Dependencies:** REQ-BED-008

---

### REQ-SA-002: Sub-Agent Isolation

WHEN sub-agent is executing
THE SYSTEM SHALL maintain completely independent state from parent conversation
AND prevent sub-agents from spawning their own sub-agents

WHEN sub-agent conversation exists
THE SYSTEM SHALL track it as non-user-initiated
AND exclude it from normal conversation listings

**Rationale:** Users need isolation guarantees to prevent cascading
failures, resource exhaustion, and unbounded recursion.

**Dependencies:** REQ-BED-009

Coordinator research children follow REQ-GR-007 in
`../global-recall/requirements.md`: their durable parent identifies a
trusted global research capability with no default filesystem, explicit
WorkScope-targeted file reads, and unsandboxed write-capable Coordinator Bash.
Their Explore spawn mode does not impose the ordinary child's Bash sandbox.
They share ordinary
sub-agent isolation, bounds, cancellation, terminal delivery, and fan-in.
Ordinary conversation children retain their inherited workspace capability.

WHEN an ordinary filesystem Explore or Work child runs
THE SYSTEM SHALL provide the native conversation-audience `skill` tool and discover its catalog from that child's working directory
AND SHALL deliver an invocation as an ordinary tool result without granting write, tool, or other authority
AND SHALL keep live tool admission and the child's inherited execution authority in force

Coordinator research children SHALL NOT acquire this ordinary skill capability from their parentage or execution selection. Named Coordinators SHALL NOT spawn children.
Prompt inspection SHALL preview the ordinary full tool surface without starting a runtime or granting access; it SHALL NOT claim to show the active grace or turn snapshot.

WHEN an owner inspects an inline Coordinator research child's system prompt
THE SYSTEM SHALL select its research instructions from its durable parent identity
AND SHALL use the child's persisted language and the effective persona captured by its live runtime, when one exists
AND otherwise SHALL reconstruct its persona from persistence, using the same persona-read fallback as runtime recreation
AND SHALL recheck for a live runtime after the persisted persona read and prefer its persona if one appeared
AND SHALL NOT create a runtime or WorkScope as a side effect of inspection.

---

### REQ-SA-003: Result Submission

WHEN sub-agent completes its task
THE SYSTEM SHALL require it to call a dedicated result submission tool
AND the result submission tool SHALL be the only tool in that LLM response

WHEN sub-agent encounters an unrecoverable error
THE SYSTEM SHALL provide a dedicated error submission tool
AND the error submission tool SHALL be the only tool in that LLM response

WHEN sub-agent submits a result or error
THE SYSTEM SHALL transition the sub-agent to a terminal state
AND persist terminal evidence before reporting the outcome
AND resolve the receiving parent from the child's durable parent-conversation identity

WHEN the system accepts a sub-agent's submission
THE SYSTEM SHALL record a result for the submitting call, under the identity derived from that assistant message and tool call, in the same transaction as the child's terminal state and cause
AND the result SHALL read "Sub-agent result recorded." for `submit_result` and "Sub-agent error report recorded." for `submit_error`, and SHALL NOT be an error

WHEN startup repairs a missing receipt for the terminal tool call of a sub-agent run
AND the persisted call belongs to that run and agrees exactly with its durable terminal cause and outcome
THE SYSTEM SHALL acknowledge that submission using the original assistant and tool call identity
AND SHALL preserve the child outcome and any existing parent acceptance without replaying the submission.

WHEN the parent accepts a terminal outcome for an admitted run
THE SYSTEM SHALL treat repeated delivery of that run's terminal outcome as idempotent success
AND SHALL NOT append a second result or resume the parent more than once

**Rationale:** Explicit result submission provides clean completion
semantics. The terminal-tool-must-be-alone constraint prevents ambiguity
about whether other tools in the same response should execute.

---

### REQ-SA-004: Parent Fan-In

WHEN sub-agent runs are admitted
THE SYSTEM SHALL track each admitted run by durable identity as exactly one of pending or parent-accepted

WHEN an admitted run's terminal outcome is accepted
THE SYSTEM SHALL remove that exact run from pending and add exactly one completed result

WHEN every run admitted by a spawn call has a parent-accepted terminal outcome
THE SYSTEM SHALL aggregate the spawn results
AND return them to the parent conversation for the LLM to process
AND expose both the child and run identities for each eligible continuation in the LLM-visible results
AND SHALL NOT settle or resume the parent while any admitted child remains pending

WHEN a sub-agent result arrives before the parent is ready to receive it
THE SYSTEM SHALL buffer the result without losing it

WHEN a child fails because automatic LLM retry ended
THE SYSTEM SHALL deliver failure text that reports the attempt count and,
when the failed attempt's timing was observed, the elapsed time and provider
event count, in the formats of `specs/llm-retry-visibility/requirements.md`
REQ-LRV-009
AND the parent-facing summary SHALL print a failure text that begins with
`Failed after ` as is, and prefix any other failure text with `Failed: `

**Rationale:** Users need reliable aggregation regardless of completion
order. The parent LLM receives all outcomes (successes and failures) to
make informed decisions. A failure that says it stalled for five minutes
with no provider events tells the parent not to respawn the identical call.

---

### REQ-SA-005: Cancellation Propagation

WHEN user cancels the parent conversation while sub-agents are admitted
THE SYSTEM SHALL durably request cancellation for every pending child
AND wait for every admitted child to reach a parent-accepted terminal outcome before ordinary settlement

WHEN cancellation is requested before a child's initial work starts
THE SYSTEM SHALL prevent that initial work from starting
AND produce one terminal cancellation outcome for parent fan-in

WHEN cancellation races child materialization or initial start
THE SYSTEM SHALL atomically choose either cancellation-before-start or one initial start followed by cancellation
AND SHALL NOT perform initial work more than once

WHEN a child is executing ordinary foreground siblings from one assistant response
THE SYSTEM SHALL apply the same eight-owner bound, per-call authority checks, source-ordered complete result barrier and exact-origin cancellation drain as a parent
AND SHALL preserve its read-only or write-capable execution authority and parent pending membership.

WHEN that child's foreground round is cancelled
THE SYSTEM SHALL prevent refill and signal every running sibling before waiting for cancellation persistence
AND SHALL preserve authentic typed completed outcomes already available before signalling
AND SHALL checkpoint the complete held round only after every sibling settles or every remaining owner is affirmatively retired
AND SHALL reach its failed terminal destination and notify its parent only after that checkpoint
AND SHALL NOT use the parent's idle cancellation destination.

WHEN a child runtime must be created or recovered
THE SYSTEM SHALL join concurrent creation attempts for that child identity
AND materialize at most one live runtime and dispatch initial work at most once

**Rationale:** Cancellation must be comprehensive. Orphaned sub-agents
consuming resources after the parent is cancelled would confuse users and
waste compute.

---

### REQ-SA-006: Timeout Enforcement

WHEN sub-agent exceeds its time limit without submitting a result
THE SYSTEM SHALL terminate the sub-agent immediately
AND report timeout failure to the parent conversation

WHEN sub-agent timeout fires
THE SYSTEM SHALL NOT wait for the sub-agent to finish its current operation

**Rationale:** Without enforced time limits, a stuck or slow sub-agent
holds the parent conversation indefinitely. Users need assurance that
sub-agent work completes or fails within a bounded time.

**Dependencies:** REQ-BED-026

---

### REQ-SA-007: Model Selection

THE SYSTEM SHALL accept one optional execution selector per task: a configured
tier or an explicit model and connection with optional effort, where the
connection names an access plan (`specs/llm/requirements.md` REQ-LLM-015)
AND SHALL allow the selector independently of an optional named worker
AND SHALL NOT accept simultaneous tier and explicit-model selections

WHEN execution is omitted
THE SYSTEM SHALL use the named worker's ordered candidates if declared,
otherwise inherit the parent's exact model, access plan, and effort as one choice

WHEN explicit model execution omits effort
THE SYSTEM SHALL use the selected model's native default, without inheriting
worker, tier, or parent effort

WHEN execution explicitly names a model and connection
THE SYSTEM SHALL use that exact route or reject it, without fallback

THE SYSTEM SHALL expose only advertised model routes, one choice per
(model, access plan) pair, and eligible tiers, with
explicit effort choices constrained to known supported values
AND SHALL validate the whole batch before creating any child

WHEN a child runtime is recreated during its run
THE SYSTEM SHALL restore its resolved model, effort, connection, and persona
without reapplying configuration preferences

**Rationale:** Cost and capability are independent of permissions. Ordered
preferences provide portable defaults; explicit choices remain exact. Logical
connection identity binds a configured backend slot, not an account or endpoint
across operator reconfiguration. Runtime recreation does not imply survival
across server restart.

**Dependencies:** REQ-AG-005, REQ-AG-008, REQ-AG-011, REQ-AG-012

---

### REQ-PROJ-008: Sub-Agent Capabilities Inherit the Parent Workspace Authority

WHEN a Git-backed parent conversation requests a sub-agent with write authority
THE SYSTEM SHALL admit the request when the parent has approved Work authority
AND SHALL attach the child to the parent's exact durable `WorkScope` and existing worktree
AND SHALL execute Work children with ordinary unsandboxed Bash, patch, and configured MCP access
AND SHALL NOT grant the child task approval, parent lifecycle, or worktree ownership
AND SHALL preserve read-only sandboxing for Explore children

WHEN a Direct parent requests a write-authority sub-agent
THE SYSTEM SHALL preserve unscoped Work delegation in the parent's working directory
AND SHALL attach the child to the parent's exact durable `WorkScope` identity

WHEN deciding whether multiple Work children may be pending for one parent
THE SYSTEM SHALL qualify a parent whose resolved model is a built-in member of the GPT Astra lineage or the built-in `gpt-6.2-sol`
AND SHALL recognize Astra lineage through canonical built-in identifiers matching `gpt-*-astra`
AND SHALL keep other built-ins, retired or unknown identifiers, and custom models unqualified
AND SHALL make qualification independent of reasoning effort, service tier, configuration tier, named worker, child model, and child persona

WHEN a qualified parent requests a valid bounded batch
THE SYSTEM SHALL allow multiple Work tasks in that batch and multiple pending Work children across calls

WHEN an unqualified parent requests Work tasks
THE SYSTEM SHALL admit at most one Work child while no other admitted Work child remains pending
AND SHALL reject a batch containing multiple Work tasks
AND SHALL reject a new Work admission while an earlier Work child remains pending

WHEN the parent's resolved model changes
THE SYSTEM SHALL preserve every child and result admitted before the change
AND SHALL use the newly resolved parent model only for subsequent admission decisions

WHEN qualified parallel Work children share a `WorkScope`
THE SYSTEM SHALL identify them as trusted collaborators in parent and child instructions
AND SHALL instruct the parent to partition assignments and integrate results
AND SHALL instruct each child to inspect and preserve unrelated edits and report overlap, conflicts, or uncertainty
AND SHALL NOT promise structural prevention of overlapping writes

WHEN a Git-backed parent conversation spawns a sub-agent with read-only authority requested
THE SYSTEM SHALL configure the sub-agent's working directory as the parent's worktree
AND grant read-only authority there
AND allow multiple read-only sub-agents in parallel
AND SHALL NOT provision a fresh detached-default-branch disposable worktree for that sub-agent
AND SHALL resolve and carry the parent's exact durable `WorkScope` identity in the spawned sub-agent specification
AND SHALL attach the sub-agent to that exact `WorkScope` identity rather than inferring attachment from filesystem path equality

WHEN a planning/read-only conversation spawns sub-agents
THE SYSTEM SHALL configure those sub-agents with read-only authority

WHEN a parent requests a write-authority sub-agent
THE SYSTEM SHALL admit the request only when the parent's attached `WorkScope` has Work authority
AND SHALL derive that decision from the same authority projection used by the parent's tool execution policy
AND SHALL NOT require host sandbox support for Work-child execution
AND SHALL preserve unscoped Work-child execution for Direct parents

Work-child starting-directory validation assigns work within the parent's environment;
it does not confine subsequent filesystem access. Work children share the parent's
development trust, including the ability to write outside their assigned directory.

WHEN the parent's attached `WorkScope` has Restricted authority
THE SYSTEM SHALL reject write-authority sub-agents even when the parent has a Git-backed worktree

**Rationale:** Execution authority remains independent from orchestration qualification. Explicitly qualified parents may coordinate trusted writers in one owned environment; every other parent fails closed to sequential Work admission. Exact durable `WorkScope` attachment keeps shared authority structural, while collaborator instructions make integration and conflict reporting explicit without claiming arbitrary-write atomicity.

---

### REQ-SA-008: Context Injection via Read-First Files

WHEN a sub-agent spawn spec includes a list of file paths in `read_first`
THE SYSTEM SHALL read each file at spawn time
AND inject the file contents into the sub-agent's system prompt before the task

WHEN a read_first file does not exist or cannot be read
THE SYSTEM SHALL reject the sub-agent spawn with an error listing the missing file

THE SYSTEM SHALL accept only exact file paths in read_first (no glob patterns)

**Rationale:** Effective sub-agent prompts need focused context — which
spec files to consult, which source files are relevant. Injecting files
into the system prompt ensures the sub-agent sees them before its first
LLM call, without spending a tool call to read them. Exact paths only
keeps context size predictable and prevents accidental injection of large
directory trees.

---

### REQ-SA-009: Retired Wake Handle Contract

REQ-SA-009 is reserved for historical traceability only and SHALL NOT authorize
wake bindings, observations, payload reconstruction, or runtime activation.
Historical wake data is governed by `specs/wake-contracts/requirements.md`.
Normal sub-agent terminal evidence and parent fan-in remain governed by
REQ-SA-003, REQ-SA-004, and `specs/bedrock/requirements.md`.

---

### REQ-SA-010: Turn-Limit Grace Prompt Integrity

WHEN any sub-agent receives its turn-limit grace request
THE SYSTEM SHALL expose only `submit_result`, `submit_partial`, and `submit_error` as callable tools
AND SHALL NOT advertise the ordinary skill catalog or its invocation instructions
AND SHALL preserve completed ordinary-tool history as context for the answer
AND SHALL instruct the child to submit a result for completed work, a partial report for unfinished work, or an error for an unrecoverable blocker
AND SHALL include Work guidance to report edits, validation, and remaining work and Explore guidance to report findings and remaining questions

IF the child calls `submit_partial` outside its owning grace request
THEN THE SYSTEM SHALL reject the call without settling its run

WHEN the grace request returns a response without an explicit success or failure
AND no independent failure or cancellation governs the outcome
THE SYSTEM SHALL settle the run as budget-exhausted
AND SHALL return the child and run identities even when no report is available
AND SHALL preserve any admitted report verbatim in live and recovered results
AND SHALL answer an accepted `submit_partial` call in the same transaction as the budget-exhausted outcome
AND SHALL treat a blank or malformed `submit_partial` as an absent report without adding an unanswered call to the transcript

WHEN a retryable provider failure occurs during the grace request
THE SYSTEM SHALL retain the terminal-only tool surface on the retry

**Rationale:** The grace request allows the child to preserve useful work at
the budget boundary. The parent receives a distinct outcome for unfinished work.

---

### REQ-SA-011: Spawn Override Defaults and Path Base

WHEN `cwd` is omitted, blank, or whitespace-only in a sub-agent task
THE SYSTEM SHALL inherit the parent working directory

WHEN execution is omitted
THE SYSTEM SHALL use the default defined by REQ-SA-007

WHEN a task supplies a relative `cwd` override
THE SYSTEM SHALL resolve it from the parent conversation's working directory
AND SHALL validate the resolved path with the same existence, non-root, symlink,
and Work-worktree containment rules as an absolute override

WHEN a task supplies an execution selector
THE SYSTEM SHALL validate it against the same resolved catalog snapshot used to
advertise choices for that request
AND SHALL reject an invalid selection before spawning any task in the batch

**Rationale:** Defaults should be the easiest valid representation. Empty path
placeholders and server-process-relative paths must not move a child outside the
parent's working context. A callable selection must not depend on hidden defaults
that differ between schema construction and admission.

---

### REQ-SA-012: Parent Continues a Child

WHEN the current parent transcript of the delegating ProductConversation calls
`continue_subagent` with a child, the identity of its latest run, and a positive
additional turn budget
AND that exact run has been parent-accepted after explicit result submission or budget exhaustion
AND the child's original execution environment and authority remain valid
THE SYSTEM SHALL admit exactly one new run on the same child transcript
AND SHALL apply the Work admission rules in REQ-PROJ-008
AND SHALL retain the child's execution selection, persona, and tool authority
AND SHALL apply the requested turn budget and an independent wall-clock timeout
AND SHALL persist the parent's instruction with the admitted run before requesting its first model response
AND SHALL preserve every earlier result, receipt, and transcript message

WHEN the current parent is a context-continuation successor
THE SYSTEM SHALL retain access to the delegating ProductConversation's eligible children
AND SHALL preserve the original spawning transcript as provenance
AND SHALL bind each new run's delivery obligation to the exact invoking transcript and tool call
AND SHALL require the same active WorkScope and current execution authority for a child inherited by an ordinary successor
AND SHALL preserve the filesystem-free environment and tool target rules of an inline Coordinator child

WHEN the predecessor explicitly completed
THE SYSTEM SHALL require a nonblank follow-up instruction

WHEN the predecessor exhausted its budget and the parent omits an instruction
THE SYSTEM SHALL ask the child to continue the prior assignment

WHEN the exact originating assistant message and tool call are retried
THE SYSTEM SHALL resolve the established invocation and its run
AND SHALL NOT append a second instruction, dispatch a second run, or reinterpret changed arguments as the original call

WHEN a fresh call comes from a historical parent transcript or targets a foreign child,
stale predecessor run, active child, ineligible outcome, invalid budget, or unavailable authority
THE SYSTEM SHALL return a rejection without admitting work or appending an instruction

WHEN the parent has an admitted continuation call
THE SYSTEM SHALL keep the call pending until the exact run has an established outcome
AND SHALL deliver that single outcome and its child and run identities as the tool result under the original call identity
AND SHALL cancel and settle the exact run if the parent cancels

WHEN cancellation races an in-flight continuation admission
THE SYSTEM SHALL retain the owning call until that admission is classified
AND SHALL withhold activation once cancellation wins
AND SHALL settle any late-admitted run as cancelled before it can request a model response

WHEN the system fails to dispatch an already admitted run
THE SYSTEM SHALL establish the exact run's known failure unless it already has an outcome
AND SHALL make that result available to the waiting parent

WHEN Phoenix restarts after a child's eligible outcome was accepted
THE SYSTEM SHALL retain that continuation eligibility while authority is valid

WHEN Phoenix restarts with a continuation in flight
THE SYSTEM SHALL preserve committed outcomes and their exact tool results
AND SHALL settle interrupted work without replaying child tool effects or silently granting a new budget
AND SHALL resolve an admitted continuation before generic interrupted-tool repair or parent turn recovery can settle its call

WHEN cancellation, timeout, or delivery arrives for an earlier run
THE SYSTEM SHALL address only that run and preserve the successor's state and ownership

**Rationale:** The parent can send new evidence to the child that already knows
the work. A run remains a bounded delegation with durable completion and ownership.

**Dependencies:** REQ-SA-003, REQ-SA-004, REQ-SA-005, REQ-SA-006, REQ-SA-010,
REQ-PROJ-008, REQ-PROJ-WS-001, REQ-BED-008, REQ-BED-026, REQ-BED-030,
REQ-BED-033, REQ-GR-007

---

### REQ-SA-013: Live Pending-Child Activity

WHEN a sub-agent changes state, or its executor starts (including for a run
recovered after a restart)
THE SYSTEM SHALL record the child's current activity and, while the parent has
a live stream, publish it on the parent's SSE stream as a `sub_agent_activity`
event carrying the child's full current activity, not a delta:
`agent_id` (the run identity, matching the parent's pending entry),
`child_id`, `state` (the child's state kind, the `state_change` event's
`state.type` string), `tool` (the name of the tool the child is running
while its state is `tool_executing`, otherwise null), `state_updated_at`,
`retry`, and `reconnect`
AND SHALL NOT carry the child's full state, tool inputs or tool outputs
AND SHALL set `retry` to `{attempt, max_attempts, reason, retry_at}` from the
child's latest scheduled automatic retry, where `attempt` is the attempt the
retry is scheduled for and `retry_at` is when that attempt is dispatched
AND SHALL clear `retry` once the child is no longer in that retried request
(it receives a response, runs tools, reaches a terminal state, or starts a
fresh first attempt)
AND SHALL set `reconnect` to `{deadline_at}` while the child waits for its
credential source to recover (REQ-SA-014), where `deadline_at` is when the
child stops waiting, and otherwise to null
AND SHALL NOT add to or persist anything in the parent's state

WHEN a client subscribes to a parent's stream
THE SYSTEM SHALL include in `init.sub_agent_activity` the latest recorded
activity of each live child named in the parent's current pending list, in
pending order
AND SHALL omit a pending child with no recorded activity or whose live run is
not the pending run

WHEN a `sub_agent_activity` event is broadcast
THE SYSTEM SHALL append it to the parent's replay ring
AND SHALL NOT deliver it to token-shared transcript streams

WHEN a token-shared transcript stream subscribes to a parent
THE SYSTEM SHALL send an empty `init.sub_agent_activity`

WHEN a client receives activity
THE SYSTEM SHALL replace its held activity with each `init` snapshot
AND SHALL replace one run's activity with each later event unless the event's
`state_updated_at` is older than the held one
AND SHALL clear all held activity on `agent_done`

WHEN the web client renders a pending sub-agent card whose run has activity
THE SYSTEM SHALL show one status line that updates every second:

- while reconnecting: `reconnecting · gives up in 9m 12s`, then
  `reconnecting · giving up` from `deadline_at`
- before `retry_at`: `retry 2/3 server error in 3s`
- from `retry_at`: `attempt 2/3 (server error) · 4m 10s`
- without a retry, while a tool runs: `running <tool>` and time since
  `state_updated_at`, e.g. `running bash · 12s`
- otherwise: the compact label for the child's state kind and time since
  `state_updated_at`, e.g. `model wait · 42s`

AND SHALL word the retry reason with the shared retry reason text
(`rate limit`, `server error`, `model overloaded`, `network error`,
`request timeout`) and durations as `4s`, `1m 4s` or `2m`

WHEN the iOS client shows the state detail of a parent awaiting sub-agents
AND at least one pending run has activity
THE SYSTEM SHALL show the `Sub-agents: N done, M running` line followed by one
line per pending run with activity, in pending order, as
`<status> — <first line of the task>` (the status alone when the task is
empty), using the web wording for retries; otherwise `Running <tool>` (the
tool name with underscores as spaces) while a tool runs, `Running tool` for
`tool_executing` without a tool name, `Running sub-agents` for
`awaiting_sub_agents`, and the state area's line for any other kind, e.g.
`Thinking…`, falling back to `Working…`; each followed by ` · ` and the time
since `state_updated_at`, e.g. `Running bash · 12s` or `Thinking… · 42s`,
with durations as `42s`, `4m 10s`, `4m` or `1h 02m`

WHEN a parent's StateBar renders while a child retries
THE SYSTEM SHALL show only the parent's own retry context
(`specs/llm-retry-visibility/requirements.md` REQ-LRV-004)

**Rationale:** Before a child finishes, a parent card that only says
"running" cannot distinguish a child making progress from one backing off or
stalled. The child owns its activity and pushes it, so the parent keeps no
cache that could go stale and nothing volatile enters the parent's durable
state. The `init` snapshot covers a backoff with no other events whose live
event fell out of an overflowed replay ring, and the startup publication
makes a recovered child waiting out a restored overload backoff appear in
it. The state kind and tool name are enough for a status line; the full child
state would put bulk tool inputs and outputs into the parent's stream and
replay ring. Pending children are not part of a shared transcript. See
ADR-368.

**Dependencies:** REQ-SA-004, REQ-SA-014, REQ-LRV-004, REQ-LRV-009

---

### REQ-SA-014: Credential Recovery Keeps the Child Alive

WHEN a sub-agent's request fails with an authentication error AND the
credential source reports that recovery is in progress (REQ-BED-006)
THE SYSTEM SHALL keep the same child conversation and run alive, waiting for
the credential source to settle
AND SHALL NOT report the child to the parent while it waits
AND SHALL show the wait as activity (REQ-SA-013)

WHEN the credential source settles with a usable credential during that wait
THE SYSTEM SHALL re-issue only the child's pending request against its
selected model and access plan
AND SHALL NOT re-run a tool, rewrite the child's history, spend another turn
from its turn budget, or start another child
AND SHALL keep the terminal-tools-only surface when the pending request is the
turn-limit grace request (REQ-SA-010)

WHEN the credential source settles without a credential during that wait
THE SYSTEM SHALL fail the child with an authentication error, or with
`connectivity_unavailable` when the access plan's connectivity probe reports
the plan unreachable (REQ-CREDHELPER-010)
AND SHALL report the failure to the parent as a failure
AND SHALL NOT ask the user to sign in

WHEN the credential source explicitly reports that a human must sign in
(REQ-CREDHELPER-011)
THE SYSTEM SHALL fail the child at once with an authentication error naming
the sign-in requirement
AND SHALL NOT wait

WHEN the wait lasts 10 minutes
THE SYSTEM SHALL fail the child with a timed-out error whose message names that
bound
AND SHALL report it to the parent as a failure, distinct from the sub-agent
deadline of REQ-SA-006
AND SHALL leave the credential source's own run untouched

WHEN the parent cancels the child, or the sub-agent deadline of REQ-SA-006
fires, during the wait
THE SYSTEM SHALL end the child as cancelled or timed out under those
requirements
AND SHALL ignore a later settlement of the credential source

WHEN an authentication error arrives with no recovery in progress and no
explicit sign-in requirement
THE SYSTEM SHALL fail the child at once, as for any other non-retryable error

**Rationale:** A credential refresh is a short, expected interruption. Failing
the child makes the parent respawn it and lose its context, and replaying its
tools repeats side effects. Resuming only the pending request keeps its work.
The bound keeps a stuck sign-in from holding the parent. Distinct outcomes tell
the parent whether waiting longer, signing in, or stopping is the right move; a
helper failure is not a sign-in request because the helper has no contract for
saying so. See ADR-374.

**Dependencies:** REQ-SA-005, REQ-SA-006, REQ-SA-013, REQ-BED-006,
REQ-CREDHELPER-010, REQ-CREDHELPER-011
