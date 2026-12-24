# Bedrock - Executive Summary

## Requirements Summary

Bedrock provides the core conversation state machine for PhoenixIDE. Users interact with an LLM agent through a reliable, predictable execution model: messages move through explicit idle, LLM, tool, cancellation, error, continuation, and approval states; ordinary foreground tools can overlap under an eight-owner bound while lifecycle-containing responses remain serial; cancellation synthesizes tool results when needed to preserve transcript/API integrity; retryable versus non-retryable failures stay distinct; and committed transcript history survives restarts.

Current normative authority is `requirements.md` for timeless rules and `bedrock.allium` for precise lifecycle/state-machine behavior. Persisted provider prompts use one strict, generation-fenced database projection per current transcript member; continuation freezes that same authority before provider work. ADR-026 records lifecycle-versus-WorkScope ownership; ADR-031 records first-class ProductConversation persistence and its staged single-authority cutover; ADR-032 retires Project authority and leaves repository context derived through the attached WorkScope; ADR-036 records process fail-stop when local SQLite authority cannot be established.

## Current Reality

The implementation still retains legacy Project/mode and terminal compatibility surfaces. The durable conversation row carries `ConvMode` (`Direct`, `Explore`, `Work`, `Branch`), task approval parks in `AwaitingTaskApproval`, and `/abandon-task` and `/mark-merged` remain live compatibility endpoints. ProductConversation routes own the canonical blocking task-approval overlay and action copy for healthy aggregate views, while degraded standalone/fallback transcript routes retain their own approval surface so AwaitingTaskApproval never loses approve/reject/feedback controls. ProductConversation is now the stable aggregate identity and ordinary Open/History lifecycle authority for list, snapshot, and detail reads; transcript members retain message persistence, SSE, runtime/provider sessions, and generation-fenced prompt projection. Successful durable Close retirement retires the attached WorkScope, records one outcome message, transitions the aggregate to History in the completion transaction, and publishes compatibility updates only after commit. Unified source-bound `close_conversation` replacement for the old Close-start/retry tools remains unimplemented pending semantic qualification; removal of legacy endpoint and continuation edges remains incomplete. Phoenix continues using the current Project-backed repository model; replacement is deferred until a named feature requires it. The local SQLite fail-stop doctrine is adopted. Runtime admission fencing covers unclassified local authority loss, including continuation provenance reads; broader SQLite-boundary coverage remains incomplete.

**Proposed Close contract — [ADR-300](../adrs/300_close-is-a-rerunnable-inspect-then-retire-loop.md).** REQ-BED-029 now states the re-runnable Close contract; the bedrock Allium Close model still describes ADR-286, including its failure outbox, and has not been reconciled (task 67012). See `specs/work-lifecycle/executive.md` for implementation status. **Superseded contract — ADR-286.** Its code and tables are deleted ([ADR-338](../adrs/338_retire-retained-close-attempt-records.md)); nothing below in this paragraph is required. One idempotent native `close_conversation` operation owns exact source-bound receipts and original authority. Every successor requires explicit Retry, including zero-effect verified completion with retained positive proof. There is no automatic completion allowance, admission, suppression policy or driver. Close offers no discard override, repair, salvage, cleanup convenience or disposable-state classifier. Ignored/build content and operational failures are exact blockers; one authoritative decision drives both stop and projection. Cleanup/preservation occurs separately under the existing owner's authority, followed by fresh inspection and explicit retry admission. The Work Lifecycle seam is `RetirementInspectionCompletedWithoutConfirmation` for clear inspection and `RetirementBlockerDecisionCaptured` → `CloseRetirementStepFailed` → `CloseRunFailed` for blockers and mutation-boundary failures. Confirmed shutdown can commit History with conspicuous incomplete/disk-retained status, exact blockers and Retry/Stop; uncertainty before History stays Open, and committed History is never reopened. Immutable explicit retry plans, original scope/resource authority, positive completion proof, atomic cancellation/source fencing/finalization and mandatory failure outbox remain required. This is a spec-only reconciliation, not production acceptance; no local parser, build, tests, formatting or SQL were run for it.

### Historical Close qualification record (superseded policy)

The following two paragraphs retain prior design/review evidence only. Their automatic allowance/admission/driver and suppression descriptions are not current policy; ADR-286 and the current contract above supersede them. Historical storage/read semantics are not a grant of dispatch authority.

The separate mechanical baseline `5afc014d6f312e32b223194a4be8b45feb811a18` passed full hosted run `43620449466` attempt 1, independently reconciled native approval 70 + owning Close 23 actual named passes. That does not qualify the proposed semantics. The draft has not run a local Allium validator and awaits exact normative/typed-design review plus hosted validation. The proposed automatic exception keeps exact latest stopped ordinal >1 with positive typed `AttemptInterrupted` primary-failure / zero resource-failure-child provenance; initial-run interruption cannot bootstrap eligibility. Suppression must terminalize an admitted unfinished successor with its exact failure/outbox, not leave it Running. Branch-local proposed ADR-288 does not yet constitute accepted supersession of ADR-088. The v1, v2 and v3 exact freezes received request changes. The proposed v4 draft corrects created-record and exact-receipt bindings, typed decision payloads and immutable explicit retry plans, direct cancellation/source-fence terminalization, the owned completion-only driver, typed failure provenance, conditional no-allowance startup, and the cross-spec History/uncertainty contradiction. V3 additionally captures unfinished admissions in pre-state, fences explicit as well as automatic successors without worker callbacks, constructs normalized resource children from typed owning failure decisions, partitions native receipt/plan admission from the retained non-native modern retry event (not the legacy HTTP service), qualifies REQ-WL-002c and the remaining History-uncertainty clause, and splits invariant expression bodies. V4 adds independent exact WorkScope retirement with scope-only plans, ordered authority/evidence/outcomes and complete-target proof, while intentionally retaining fail-closed process-permit exclusions. Exact retained cancellation now atomically commits cancelled outcome plus Open+confirmed→History/cleanup attention, Open+uncertain→Open/CloseIncomplete, or preserved prior History, without relying on a later completed-operation-excluding classifier. An alleged extra WorkLifecycle producer contradiction was retracted on exact-byte recheck; no nonexistent rule was repaired. Superseding whole-freeze review is still required; no parser result is claimed. Branch-local ADR-288's adversarial traces are design examples, not executed qualification. Combined native approval acceptance still owes public adapters/schema/registry, installed-controls and actual Stop/pause ordering, explicit Unsupported modes, process restart, and the separate broader preadmission storage audit; the historical 93 passes do not close them.

**Historical superseding Close status (2026-11-14; policy superseded by ADR-286).** The v4 normative/typed design and narrow Allium validation correction received independent and accountable static acceptance. Correction `de01cccda80d204ae50f99c22012040a808c4110` passed full hosted run `43635599067` attempt 1, including Allium and UI/specs; independent raw inspection reconciled the existing 70 native + 23 Close named passes. This supersedes the historical review-pending statements above, not the outstanding unified semantic obligations. The current unqualified source prerequisite is limited to original-operation allowance storage and a monotonic native-management marker/generic retry transaction fence. It exposes no native admission, request receipt, live source authority, dispatch, budget-consumption/suppression API, or tool; its new tests still require exact-diff review and hosted validation. See [WorkLifecycle status](../work-lifecycle/executive.md) for the held execution and integration gates.

## Technical Summary

The foreground dispatch boundary is specified in `tool-dispatch.allium`, composed
with Bedrock round admission, the LLM originating-request/schema contract,
permission checked-call authority, and native sub-agent admission. The source
candidate has exclusive Serial/OrdinaryBatch ownership. The canonical core fields
retain all unresolved calls and accepted receipts; per-call process-local owners
retain preparation reads, checked payloads, tasks and one-shot outcomes through
owning commit. At most eight preparing/running/ready/settling ordinary owners are
retained. Lifecycle calls anywhere in the original response keep its whole source
serial. The model chooses independence, including Bash and patch; there is no
conflict inference or background execution feature.

Batch cancellation uses one explicit open/pre-commit-close/committed-close
lifecycle. Only committed cancellation enables receipt drain, and repeated close
signals cannot reopen admission or return to a pre-commit phase. Ordinary batch
preparation carries a result type limited to a paired tool result or a checked
ordinary payload; its future and observation cannot carry native admission.
Serial and batch paths share policy, surface, scope and gate checks.

The normative alignment covers source-ordered complete-round checkpoints,
independent sibling errors, exact full-source ownership, cancellation snapshots
before signals, all-owner drain and retirement, child Failed + NotifyParent,
per-call Bash-wait cutoffs and existing startup interruption materialization.
Six deterministic held-write/error actor probes pass on the bounded cancellation
inbox/retirement slice: both actual routes interrupt resources and retire tasks
before write release, preserve the original cutoff/forced notice and wait-token
isolation, suppress the old checkpoint model tail while delivering queued
instructions after cancellation, and retain resource retirement through a rejected
cancellation without requiring a retry or renewing its cutoff. The same issued write and authority guard remain
owned until classification; this is not a database latency guarantee. A real
registered Bash overlap journey and expanded native provider fixtures also pass.
The expanded current owning selection passes 480/480 with a fresh native fixture.
Final static/default qualification and independent full-range review are pending. Earlier serial-path test
receipts below do not qualify the concurrent candidate; no final source, hosted,
browser, native-client or production acceptance is claimed here. Permission
counters/escalation remain outside this boundary.

The dispatcher uses one shared process-wide authority fence, including when a
wait invocation has already retired before its hard persistence cutoff. Spawn
admission and return carry the exact parent/assistant-round/tool identity through
the imported sub-agent rules; stale or duplicate returns cannot borrow the ID of
a newer selected call. The cancellation spec carries an owed forced notice until
the final child settles, while ordinary cooperative cancellation owes no notice.

Child delivery is distinct from parent acceptance. The executor buffers raw
terminal results during ordinary tool execution/cancellation and replays the
matching pending children only after entering the fan-in state. Bedrock therefore
keeps a buffered child pending until it atomically records the completed outcome.
The final-spawn transition snapshots the union of prior admitted children and the
new batch before changing state, matching the runtime's `all_pending` construction.

The native spawn handoff retains exact parent, assistant, tool and batch identity.
After submission, admission responses are selectable alongside cancellation.
One manager operation owns admission, activation and any unactivated closure;
cancellation and a lost or late response join that operation. Activation remains
withheld until `persist_state_effect` commits every exact child in parent pending.
Live closure preserves authentic terminal outcomes and returns classified private
evidence without marking children accepted. A separate classified membership
commit precedes tool-abort acknowledgement; the ordinary atomic parent-state and
child-acceptance path then drains every outcome. Definite failures select the
non-resumable sub-agent error path. Unknown database authority and disappearance
of an armed write owner close the shared process fence.

The live owner blocks ordinary selection advancement and cancellation-backstop
acknowledgement while reconciliation is unresolved. Abnormal origin replacement
withholds activation and preserves durable evidence without mutating a successor.
Missing memory ownership and pre-write shutdown refusal do not manufacture unknown
SQLite authority. A lost activation receiver after committed membership stops the
remaining effect chain and reports a non-resumable error. Interrupted/restart
ownership remains unqualified: the separate historical startup-abandonment policy
is unchanged, and no automatic historical repair or durable queue is introduced.
Task 75011 implements this native boundary. Task 75010 adds selectable policy,
scope, catalog and typed self-goal reads, plus owned bounded native submission.
The existing manager operation owns the classified live parent-action UPSERT
before batch admission under the same affine write guard and request control.
The startup UPSERT and historical abandonment policy are unchanged.

### Cancellation implementation and qualification

The dispatcher checks Layer 0 before ordinary start publication, outcome channel,
cancellation token, generation, context or metrics writer. A private cleared-call
proof carries the checked payload and originating schema into resource admission.
An unavailable call or denial returns its exact paired ordinary completion.
Permission counting and escalation remain unimplemented.

The owned loop selects user cancellation alongside originating-policy, WorkScope,
native catalog and typed self-goal preparation reads. The final live-definition
read inside an admitted ordinary tool task also selects cancellation before
execution. Interrupted read work retains affirmative no-call-effects ownership
until the cancellation checkpoint succeeds; a rejected checkpoint cannot publish
an abort or permit a late launch. Native submission and issued parent/admission
writes retain their separate classified native owner. Actual unclassified SQLite
authority closes the shared fence before origin checks; an ordinary read diagnostic
is not a persistence classification. Preparation captures its caller's failure
boundary before reading: a current required-completion follow-up error selects
that existing command's fail-stop contract and actor exit. Initial caller errors
retain their existing diagnostic and no-effects cancellation proof. Stale errors
cannot apply an old boundary to a successor.

Preparation retains the original full assistant message for origin validation;
the parsed call remains its execution payload. Cancellation compares the held
source directly, without serializing the parsed call back into provider JSON.
Omitted optional input fields therefore do not break ownership, while a changed
source with reused assistant/call IDs cannot adopt an earlier preparation.

The 24-case focused and 257-case owning selections pass at `8948f4b77`, including
raw-provider policy/scope/catalog cancellation, changed-source rejection,
real actor policy/scope failure regressions, catalog refresh, deterministic 100-ms
read cancellation, denial before resources, native activation, forced notices,
required settlement, goals and originating policy. The owning run builds its
native Bash fixture from that same head. The 22 integration replay/owner-handoff
cases also pass. In-memory timing checks do not measure
end-to-end SQLite latency.

The earlier full check at `ab43b4b2c` was red: 4085/4086 Rust tests passed and the
catalog-cache fixture missed the owned observer; its explicit observer correction
passes. The other 16 executed checks passed, with four UI path skips. A separate
automatic-review finding exposed the lost required-follow-up read failure boundary;
two new actor regressions failed before its typed provenance correction and pass
afterward. The first replacement at `b5f7778dc` passed its default check (17
executed checks and four UI path skips), independent reviews and hosted checks.
Integration review then found raw-provider cancellation identity loss; three
actor cancellation regressions and one changed-source regression failed before
the exact source-message correction. Final integrated default, fresh isolated
review and hosted qualification remain pending.

Forced tool retirement has a distinct `ToolCancellationRetired` event and a
phase-scoped `ForcedToolRetirement` fact in `CancellingSubAgents`. Nonfinal child
acceptance preserves that fact; the final transition consumes it into a
`CancellationCompleted` intent after persistence. Immediate forced completion
produces the same intent. Existing terminal-transition retry retains that intent
when a checkpoint or terminal settlement must retry. `RequiredSettlementScope`
requires established parent/child commit receipts and defers the one notice until
the entire owned application, including inline steering, succeeds. The owning
authority stays alive through the notice write. Ordinary cooperative cancellation
produces no degraded notice. Task 75009 owns qualification of these residual live
notice paths. Task 75010 implements preparation responsiveness alongside task
75011's native cancellation handoff; interrupted/restart ownership remains
explicitly unqualified.

The child-deadline path snapshots pending identities, establishes required child
terminal evidence, and feeds each result through normal atomic parent acceptance.
A required-boundary failure selects the existing fatal fence instead of skipping
the failed child or reporting a partial drain as complete. The native command
collects established acceptance receipts for those exact children; its completed
notice therefore survives inline steering into a new turn. Timeout, retry,
failed-settlement, and duplicate forced-notice paths do not report completion.
The child deadline and forced-tool final transition share one scoped notice
disposition, so an overlapping deadline cannot publish a second notice. PR #1031
already delivered the scoped authority, classified failure, exact acceptance, and
authentic terminal-race behavior; those are preserved rather than remaining task
75009 gaps. The database atomically reuses established raw terminal payload/cause
or establishes cancellation only when the child is nonterminal. The parent's
Timeout-to-TimedOut presentation policy remains separate and intact. Interruption
remains unqualified; the native handoff uses these existing acceptance authorities.

The forced-retirement fact is scoped to the current live cancellation chain.
Generic restart/error recovery interrupts or replaces that chain under
REQ-BED-007; it does not certify that cancellation completed. Notice handling
across interruption/restart is unqualified and not implemented by this work.
No conversation-wide delivery store, automatic notice recovery, or new recovery
guarantee is introduced; compatibility requirements govern any separate change.

Source correspondence is `ConversationRuntime::dispatch_tool_execution`,
`execute_tool_to_outcome`, `forward_tool_outcome`, the tool-outcome receive arm,
`ToolExecutionSlot`, and `handle_core_tool_complete`/`handle_core_cancellation`.
Existing `provider_tool_policy_tests`, `tool_generation_guard_tests`,
`sender_drop_forwarder_tests`, and slot lifecycle tests exercise these seams.
Specification consistency is checked separately from runtime test execution.

Implements Elm Architecture with a typed-effect executor boundary. The SM has two pure entry points: `handle_user_event()` for API-initiated events and `handle_outcome()` for executor results. Effects carry oneshot channels typed to their expected outcome (`LlmOutcome`, `ToolOutcome`, `SubAgentOutcome`, `PersistOutcome`) — the compiler prevents invalid event/state combinations. Persistence uses `CheckpointData::ToolRound` which structurally requires matched `tool_use`/`tool_result` pairs. Error classification is exhaustive with no `Unknown` variant. Executor loop uses `StepResult::Terminal` to force explicit exit on terminal states. Token streaming uses fire-and-forget `StreamToken` effects routed to SSE without SM state transitions. Sub-agents have mandatory timeouts. The normative fan-in target removes each exact accepted child from pending, makes duplicate terminal acceptance idempotent, and prevents ordinary parent settlement while admitted children remain pending. On server restart, ordinary interrupted conversations resume from idle with full message history preserved. Interrupted `present_svg` invocations recover an already committed compact artifact reference by exact assistant/tool identity; invocations without a committed snapshot retain the interrupted error. A committed steering turn whose accepted user or skill message is still awaiting its first response preserves `LlmRequesting` from immutable receipt/transcript evidence; a synchronous recovery dispatch failure settles as a persisted typed error, and an unclassified required error settlement closes process authority under REQ-BED-033. Durable continuation operations retain their operation identity and recovery state.

### Required runtime settlement authority

After the generation and reducer checks, a model result or retry timer owns its
transition until persistence and synchronous follow-ups finish. Direct-turn and
sub-agent terminal transitions keep their dedicated settlement owners. If the
save cannot be established, the executor closes the shared authority fence
under REQ-BED-033. This prevents a live model wait with no remaining producer.
Restart uses the committed conversation, turn and steering records. A provider
response lost before its first commit has no independent replay receipt.

Blank provider tool IDs take the invalid-response path before Goal admission
or execution. If both a continuation start and its recovery write are
ambiguous, Phoenix requires the matching committed start or recoverable
failure before publishing. Reloading the original wait cannot settle the response.

During a cancellable model state save the executor reads Stop without
interrupting the write. A retained Stop takes priority over ordinary and
continuation requests. If the first tool has yet to launch, the executor
retains the unissued calls so cancellation can pair their results without
starting them or waiting for a tool timeout.

Ordinary typed tool outcomes and generated tool-completion events own a command boundary through required steering preparation, checkpoint, replay, and state effects. The closed settlement result selects established continuation or the existing process fail-stop contract; an unavailable compound exact classifier does not authorize a retry. Watcher and SSE state publication waits for the required writes, including an inline steering drain, and the held command authority closes the fence if its owner disappears. Checkpoints commit the round and next state atomically; redundant state writes are skipped while owed child activation, acceptance, and terminal settlements remain enforced. Startup recovery holds the same affine authority discipline through required reads and settlements, while established provider/configuration failures retain their feature error paths. Focused executor and adjacent grace, trust/replay, creation, terminal, and lifecycle regressions pass locally with the exact-source native Bash launcher. Coverage includes checkpoint begin/write/commit errors, a lost commit acknowledgement, required state/replay/steering failures, command cancellation, an isolated file-backed SQLite FULL/reopen path, and a process cut immediately after checkpoint commit. Full repository and hosted qualification remain separate.

The completion owner also drains synchronous local dispatch follow-ups before reporting established settlement. Freeze rejection, cycle-cap cancellation and grace hard stop return typed local events rather than relying on self-queue delivery without a producer. Unavailable-tool decisions use the retained read owner, and each accepted paired completion enters its required settlement boundary without event-queue delivery. The established tool-settlement variant carries no pending events. Follow-up state remains private until its write commits; cancellation of an owned follow-up closes the shared fence. Existing terminal ownership transfers only where the current transition freshly registers its terminal retry/reconstruction, and child acceptance transfers only after the exact current `SubAgentResult` is retained and its existing retry is registered. Stale retry flags do not classify a failed write. A required steering-commit failure closes its owning command boundary in both inline and ordinary effect loops before an already-accepted child can be incorrectly assigned its retry. Preparation-read failures before acceptance restore the original pending state, entry time, and absolute deadline so the exact child retry remains consumable without renewing its liveness window. When final cancellation owes both child acceptance and the active parent turn’s terminal settlement, the state effect completes both through their existing receipt/terminal-obligation APIs. A known terminal failure retains its exact terminal retry; an accepted raw child cannot stand in for it. Post-terminal steering work retains admitted authority through preparation, typed local follow-ups, and watcher adoption, including when invoked by that retry. Standalone child-result failures use the existing other-local-authority observation category; child owner loss retains a child-specific owner-disappearance label. Focused coverage includes the actual checkpoint-success/dispatch-failure/error-write-failure caller disposition, positive persisted errors, queue loss, cancellation, unavailable chains, end-first acceptance order, and direct-turn/grace known-failure retries.

The completion boundary includes synthetic `ToolAborted` and racing `ToolComplete` events in `CancellingTool`, and pending-child results consumed by normal fan-in. Required child-backstop terminal evidence remains owned through parent acceptance. Its native result preserves an already committed authentic outcome, distinguishes a definite rejection that settles as nonretryable `SubAgentError`, and closes authority when classification is unavailable. An explicitly registered acceptance or terminal retry retains its feature contract. Backstop completion notices consume the exact native command’s established acceptance receipts, so inline steering may advance into a new turn without suppressing the old chain’s notice; retry, failed, timeout, and duplicate forced-notice paths do not publish it. The `Arc<MessageStore>` adapter delegates the terminal-evidence and acceptance queries to its underlying store. Standalone nonterminal summaries commit their exact message, parent projection, and child acceptance in one native transaction; a single exact classifier handles lost commit acknowledgement. The transition consumes an explicit parent-commit receipt, while terminal summary/obligation establishment remains a separate receipt with acceptance and direct-turn settlement still owed. Durable terminal retry ownership carries the original projection timestamp across actor rollback. Causal coverage includes real SQLite acceptance/settlement aborts, authentic terminal races, lost acknowledgement, unavailable classification, inline steering, and preserved summary identities after reopen.

Startup, completion, and child-backstop commands retain a mutable reborrow of their admitted authority through nested awaited settlement. Ordinary process shutdown closes fresh admission while allowing those commands to finish; runtime exit distinguishes that closure from the existing fatal watch latch. A required persistence failure during shutdown still promotes the shared fence to fatal. Focused regressions exercise actual backstop and run-loop disposition, command cancellation, normal shutdown during startup and tool checkpoint writes, concurrent required failures, and post-acceptance dispatch/error-write failures.

### Terminal startup acknowledgement

`ConversationRuntime::run_inner` explicitly acknowledges successful startup settlement before its terminal return. Startup discovery can select `ContextExhausted` through retained steering rows; that path preserves the persisted state and queue, starts no provider request, and must not abort recovery of later conversations. Interrupted and fatal startup exits retain their failure semantics. Executor coverage for the retained-queue case, an acknowledgement assertion for expired sub-agent overload, and a canonical database-backed `RuntimeManager` recovery-pass regression are authored; hosted Rust execution remains pending. Local formatting/task checks do not qualify runtime behavior.

## Status Summary

| Requirement | Status | Notes |
|-------------|--------|-------|
| **REQ-BED-001:** Pure State Transitions | ✅ Complete | Core state machine module in src/state_machine/transition.rs |
| **REQ-BED-002:** User Message Handling | ✅ Complete | Rejects while busy, accepts from idle/error |
| **REQ-BED-003:** LLM Response Processing | Qualification pending | Native multi-call identity/order retained; concurrent foreground source candidate is in progress |
| **REQ-BED-004:** Tool Execution Coordination | Qualification pending | Eight-owner ordinary source candidate, whole-response lifecycle serial policy, source-ordered complete barrier and per-call wait cutoffs are specified; final source tests and integration checks remain pending |
| **REQ-BED-005:** Cancellation Handling | Qualification pending | Exact-source preparation and native admission contracts remain; concurrent typed-receipt snapshot, all-running signals and all-sibling drain require final candidate qualification |
| **REQ-BED-005a:** Bounded Cancellation Liveness | Qualification pending | One absolute aggregate deadline and affirmative all-owner retirement precede forced settlement; existing child fan-in and forced-notice policy remain. Earlier serial coverage does not qualify the concurrent candidate |
| **REQ-BED-006:** Error Recovery | ✅ Complete | Retry logic with exponential backoff and typed user-resume admission by ErrorKind. Awaiting-recovery entry accepts a helper refresh after rejection or a newer cached credential (`helper_stream_rejection_recovers_through_awaiting_recovery`, `awaiting_recovery_with_newer_cached_token_resumes_without_waiting`). `CredentialHelperFailed.cause` (`CredentialFailureCause`) selects the terminal kind for all three resume targets (`credential_failure_kind`; `credential_helper_failure_cause_selects_terminal_error_kind`, `credential_helper_failure_with_unreachable_probe_is_connectivity_error`). `connectivity_unavailable` is `NoAutoRetry` and user-resumable (`connectivity_unavailable_turn_failure_goes_straight_to_error_without_retry`, `connectivity_unavailable_continuation_failure_is_recoverable_without_retry`). Sub-agents wait for the same recovery under REQ-SA-014. |
| **REQ-BED-007:** State Persistence | Qualification pending for concurrent rounds | Existing validated startup interruption policy remains. Concurrent materialization must preserve accepted/synthetic source order and metadata by exact identity; no new replay or external-effect guarantee is introduced |
| **REQ-BED-008:** Sub-Agent Spawning | ✅ Complete | Atomic admission, activation after committed membership, classified live unactivated reconciliation and exact atomic fan-in are implemented. Interrupted/restart ownership is unqualified; historical startup abandonment is unchanged |
| **REQ-BED-009:** Sub-Agent Isolation | ✅ Complete | Tool set restriction defined |
| **REQ-BED-010:** Fixed Working Directory | ✅ Complete | Set at creation, passed to tools |
| **REQ-BED-011:** Real-time Event Streaming | ✅ Complete | SSE with broadcast channels |
| **REQ-BED-012:** Context Window Tracking | ✅ Complete | Usage data stored in messages |
| **REQ-BED-013:** Image Handling | ✅ Complete | Base64 images passed to LLM |
| **REQ-BED-014:** Conversation Mode | ⏭️ Deprecated | Replaced by REQ-BED-027. Restricted/Unrestricted model superseded by Explore/Work with git worktrees |
| **REQ-BED-015:** Mode Upgrade Request | ⏭️ Deprecated | Replaced by REQ-PROJ-003/004 + REQ-BED-028. `request_mode_upgrade` tool replaced by `propose_task` flow |
| **REQ-BED-016:** Mode Downgrade | ⏭️ Deprecated | Replaced by work-lifecycle REQ-WL-002/REQ-WL-001. Mode return now tied to task merge or abandon |
| **REQ-BED-017:** Mode Communication | ✅ Complete | Mode-aware tool errors in the tool-registry builder; the system prompt directs Explore agents to `propose_task` |
| **REQ-BED-018:** Sub-Agent Mode Enforcement | Implemented | Approved Git-backed and Direct parents admit trusted Work children without filesystem sandboxing. Children retain no parent lifecycle/worktree ownership; Explore children remain read-only. |
| **REQ-BED-018A:** Persisted Prompt Projection Authority | ✅ Complete | Strict transactionally hydrated snapshots, generation-fenced bounded tails, constant-shape child hydration, monotonic append enforcement, and fail-closed typed dispatch errors; historical wake pointers confer no execution authority under ADR-098 |
| **REQ-BED-019:** Context Continuation Threshold | ✅ Complete | Check at 90% or a lower configured `[compaction]` limit (`ConvContext::context_exhausted_by`), reject tools, trigger continuation |
| **REQ-BED-020:** Continuation Summary Generation | Implemented; prompt-continuity qualification pending | Durable operation identity, frozen current-member projection, retries, and atomic commit remain shared. All parents reserve the full accepted handoff; the Coordinator selects coordination-specific instructions. Both summary policies request unfinished obligations, exact primary-user authorization provenance, corrections/pauses/gates, next action and completion verification without promoting generated claims into authority. Existing runtime/database/property coverage exercises protected input and budgets; ADR-049 records that policy. Compaction-only JSON text envelopes expose persisted conversation/message locator pairs, typed origins and content kinds; escaped payload cannot structurally replace attribution. Envelopes count toward row budgets and are dropped with omitted rows; protected handoffs remain whole. Measured Gemini and Bedrock gateway input overflows can trigger one smaller submission within the same generation attempt. The frozen protected handoff, instructions and output reservation are included in both requests. UserApi denotes the API entry channel, not human identity or an authorization grant. New prompt/reference, provider-request and budget regressions await hosted Rust qualification; offline source checks are not runtime qualification. |
| **REQ-BED-021:** Context Exhausted State | 🚧 Partial | Fresh ordinary and Coordinator aggregates initialize automatic context continuation ON; existing saved preferences are preserved (ADR-256). Typed opening authority, atomic automatic admission, successor driving, bounded recovery with explicit failed-admission retry, and API/UI status controls retain History/Close fences. Default-change regressions are source-authored and awaiting hosted qualification. End-to-end production qualification remains outstanding. |
| **REQ-BED-022:** Model-Specific Context Limits | ✅ Complete | Per-model thresholds, conservative default |
| **REQ-BED-023:** Context Warning Indicator | ✅ Complete | Warning at 8/9 of the threshold (80% by default), marker for a configured threshold, manual trigger option |
| **REQ-BED-024:** Sub-Agent Context Exhaustion | ✅ Complete | Fail immediately, no continuation flow |
| **REQ-BED-025:** Token-by-Token LLM Output | ✅ Complete | Task 582. Fire-and-forget `StreamToken` effects via SSE |
| **REQ-BED-026:** Sub-Agent Timeout Enforcement | ✅ Complete | Task 578. Mandatory `timeout: Duration`, deadline in executor `select!` |
| **REQ-BED-027:** Explore, Work, and Direct Conversation Modes | ✅ Complete (legacy current reality) | `ConvMode` is still persisted by the database conversion layer and surfaced by `conversationIdentity`; this remains shipped compatibility behavior until the unified lifecycle migration removes mode-driven product semantics |
| **REQ-BED-028:** Task Approval State | ✅ Complete (legacy current reality) | `ConvState::AwaitingTaskApproval` and `propose_task` parking are live in the reducer/runtime (`crates/phoenix-state-machine/src/transition.rs`, `ui/src/components/TaskApprovalReader.tsx`); ProductConversation routes now own the canonical blocking overlay/copy for healthy aggregate views, while broader backend semantics in `requirements.md` remain future work |
| **REQ-BED-029:** Close Conversation Finalizes Open Work into History | Partially implemented | Successful retirement records one outcome and commits History atomically before compatibility publication. Every Close entry point runs the ADR-300 re-runnable core; see [work-lifecycle](../work-lifecycle/executive.md) for per-surface status. The ADR-286 code is deleted; its tables and triggers remain until a migration drops them. The bedrock Allium Close model still describes ADR-286 and awaits reconciliation. |
| **REQ-BED-030:** Context Continuation Inherits Parent Environment | Implemented; prompt-continuity qualification pending | Continuation reuses the ProductConversation's attached WorkScope and environment while `continued_in_conv_id` records parent-row topology (`create_continuation_with_source`). The readable English generated-context projection preserves its untrusted boundary while directing verification of standing user authority, current status/ownership and later constraints, then the next authorized step through verified completion. Readable projection and explicit-source acceptance regressions await final integrated qualification; no persistence or lifecycle changes. |
| **REQ-BED-030A:** ProductConversation Owns Aggregate Identity and Lifecycle | Partially implemented | First-class identity, typed kind, explicit membership, canonical aggregate navigation, and ordinary Open/History reads are live. Transcript members remain message/SSE/runtime/provider/prompt-projection authorities; remaining legacy compatibility and deletion work keep the full requirement incomplete. |
| **REQ-BED-031:** Exhausted Parent Post-Handoff Behavior | ✅ Complete | Parent cleanup is already suppressed once continuation exists; legacy abandon / mark-merged handlers reject when `continued_in_conv_id` is set |
| **REQ-BED-031A:** Start Follow-up Creates Fresh Open Conversation | Not implemented | Normative target requires a fresh ProductConversation/WorkScope, exact follow-up objective, no transcript injection, and typed `follow_up` provenance |
| **REQ-BED-031B:** An Established Conversation Has No Permanent Delete | Implemented | `discard_unfinished_creation` accepts only provisioning, failed and cancelled creations; `DELETE /api/chains/{rootId}` answers 405; queued offline deletes are drained without a request |
| **REQ-BED-032:** Sub-Agent Terminal Resource Cleanup | Implemented | `run_runtime_resource_cleanup_cascade` runs at sub-agent end: bash, tmux, terminal and browser; worktrees and branches stay in place |
| **REQ-BED-033:** Unclassified Local Persistence Authority Fails Stop | Partially implemented | The runtime admission fence and fatal exit cover ordinary tool settlement, required executor startup recovery, and continuation provenance reads. Regression coverage verifies fence closure before releasing the admitted owner, no proposed state publication on failed settlement, and preservation of committed checkpoint state across reopen. Broader SQLite-boundary coverage remains incomplete. ADR-036 defines the governing policy. |

## Opening settlement repair

REQ-BED-021's atomic pending-intent consumption is enforced for live opening inserts and for already-persisted manual openings during forward upgrade. Migration 113 reconstructs a completed handoff only from an unambiguous raw or canonical opening identity, exact typed user handoff content, manual opening authority, valid same-aggregate predecessor/successor topology, and one decodable predecessor continuation message. It records the receipt and consumes the intent in the migration-ledger transaction without replaying an opening or changing transcript bytes. Missing, mismatched, conflicting, ambiguous, and generated-context evidence is preserved rather than inferred accepted. The normal send-chat and authority gates are unchanged.

`forward_upgrade_settles_already_persisted_canonical_continuation_opening` reproduces the historical raw-key trigger miss through migrations 045, 074, and 100. `historical_continuation_*` tests verify byte preservation, raw/canonical identity, idempotence, conflict preservation, negative fences, and full transaction rollback/retry. `historical_manual_opening_repair_unfences_service_chat_only_with_matching_evidence` exercises real send-chat rejection before migration and ordinary-chat admission afterward while unresolved openings remain fenced. This is a correction of existing opening acceptance/settlement behavior, not a general database recovery or opening replay guarantee. Production application and post-upgrade owner execution remain separate deployment acceptance evidence.

## Approval capability repair

REQ-BED-046 is implemented by atomic approved-objective/state/message/obligation persistence and runtime capability publication, with actor reconstruction after approval persistence failures. Approval performs no Git operation; a taskmd status rename follows persistence and its failure is reported without invalidating the approval. Full exact-head qualification is recorded on PR #765. Task66007 restores trusted unsandboxed Git-backed Work children under ADR-068; parent approval remains independent.

## Typed opening read repair

REQ-BED-030 opening read authority is implemented in source as `ContinuationOpeningRead` (None/Pending/Accepted), using existing dispatch intents and completed receipts without a schema migration. Exact raw/canonical trigger identity, authority, topology, boundary, accepted content presentation, rollback, conflicting-intent, and snapshot-tail regressions are authored in `product_conversation_read`. Runtime opening publication reads the committed receipt under the admitted publication owner. Rust execution, Clippy, hosted codegen, and deployment qualification have not been run for this unit.


### Direct/non-Git continuation ownership

The REQ-BED-030/ADR-026 correction preserves the selected parent's exact persisted WorkScope/environment/resource identity for ordinary Direct and Git-backed continuation. It removes both fresh Direct scope allocation and unordered selection from a product's historical ownership set. Current non-Git creation uses Direct, so this is not limited to historical data. Regression coverage includes concurrent/replayed creation, historical multi-scope parent selection, two-hop live-owner Bash resolution, resource authority and cleanup liveness. Source `3bcab0233f8c5e0c659182f6d5a0a8208092f9f4` passed exact-head hosted CI [38952790226](https://github.com/scottopell/phoenix-ide/actions/runs/38952790226): Rust/codegen/musl, Clippy, UI/specs, E2E and task validation. [PR #926](https://github.com/scottopell/phoenix-ide/pull/926) carries final-head state and review evidence. Direct scope-owned PTYs no longer subscribe to transcript-end teardown; real PTY regressions retain handle/fd/PID/tracker over exhaustion and handoff, then exercise explicit retirement. Existing legacy tmux adoption resolves its predecessor hint from persisted topology restricted to the exact scope, shared by tool/terminal/Close consumers. Fake-backend restart tests verify adoption without a new server; they are not real-tmux or WebSocket end-to-end proof. No historical scope coalescing, production data repair or migration is performed; no merge/deploy admission is implied.

REQ-BED-020a is implemented: local planned pressure and provider context rejection enter the durable real-summary operation; deterministic capacity conflicts preserve the operation and original transcript. Authenticated regeneration supports exhausted ordinary and Coordinator rows without a successor, independently of prior summary wording. The [PR #979 acceptance account](https://github.com/scottopell/phoenix-ide/pull/979) reports supported regeneration and one completed handoff receipt and successor for each of two incident conversations (ordinary and Coordinator) after the 2026-10-25 deployment of PR #977 (`3b602a0b6dd7f92a3304b97c475a66b4eafc2113`), with original transcript rows retained. Completed task 44018 distinguishes those reported conversation observations from the independently confirmed deployment transaction in [task 67011](../../tasks/67011-p2-done--coordinator-drive-eval.md). This is scoped recovery acceptance, not a general recovery or provider guarantee.

REQ-BED-020b has backend and recovery UI implementation; the two-conversation incident acceptance is recorded above, but does not establish live qualification of every exceptional shortening or model-replanning route. Shared ordinary overhead reserves the full selected-model output allowance plus max(8,192, ceil(remaining input / 4)) working tokens, refreshing successor guidance again at admission. The supported review API generates at most one explicitly requested candidate, persists immutable ordered candidate children with known source references/revisions, and preserves generated authority at explicit acceptance. Manual revised input and atomically committed model replanning recover deterministic conflicts. New nonempty shortening inputs are retained before planning or generation as immutable source-only review records; generated candidates refer to those records, and source-only records cannot enter generated acceptance. Migration 130 adds normalized review inputs and candidates. The historical schema-129-to-131 native qualification and deployment are recorded in task 44018; they do not establish an ongoing prepared-upgrade/recovery contract (see ADR-230).

Bounded retention/compaction qualification reuses
`preflight_pressure_below_completed_threshold_enters_real_compaction`,
`continuation_preserves_accepted_handoff_for_both_variants`,
`existing_generated_handoff_reprojects_readable_text_by_durable_authority`, and
`handoff_review_refreshes_successor_guidance_without_refreshing_predecessor_turn`.
They check real summary dispatch, selected protected input and preservation
instructions, readable generated context under durable provenance, and fresh
successor guidance. Ordinary work and Coordinator retain their shared lifecycle
and existing respective prompts. Assertions about input continuity do not prove
that a generated summary understood or retained every fact; no lossless semantic
preservation or live cache performance claim follows from these fixtures.


Recovery controls preserve explicit summary-message, generated-candidate, and manual/literal sources. The UI exposes retained source history, on-demand fit checks, one requested shortening preview per click, named candidate acceptance, exact capacity conflicts, original copying and saved manual drafts. Deterministic capacity failures have no unchanged retry; transient failures retain retry. Exhausted rows without successors offer regeneration regardless of summary wording. Async reviews are fenced across edits, source changes, and navigation. REQ-BED-021/030 and ADR-147 distinguish source authority from human initiation; historical completed receipts retain their recorded authority. Focused UI/API/wire regressions cover these seams; integrated type/build validation and the documented component browser QA are recorded in completed task 44018. Broader live-provider browser qualification is not claimed by those component checks or the two-conversation acceptance.
