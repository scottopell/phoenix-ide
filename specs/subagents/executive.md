# Sub-Agents - Executive Summary

## Requirements Summary

Sub-agents enable parallel task execution by spawning independent child
conversations that run concurrently and report results back to a parent
conversation. Each sub-agent runs in isolation and cannot spawn its own
sub-agents. The parent specifies mode (explore for read-only research,
work for write access) and optionally a worker, execution selector, and turn budget per
sub-agent. Mode enforcement rejects Work sub-agent requests from parents without Work authority. Approved Explore provenance does not restrict Work authority. Top-level Explore always exposes `spawn_agents`;
process-wide sandbox support gates only whether Explore parents and spawned
Explore sub-agents receive sandboxed bash. Without sandbox support, delegation
still works with read/browser/submit tools and no bash. Work, Branch, and Direct
parents can spawn either. Built-in Astra parents and GPT-6.2 Sol can admit
parallel Work children. Other parents use sequential Work admission. Child
execution choices are independent of the parent's qualification.
Admitted Work children intentionally share the parent's
exact `WorkScope` as trusted collaborators. When the parent owns a worktree (Work
or Branch mode), a Work sub-agent's effective cwd — including any `task.cwd`
override — must stay inside that worktree; a Work sub-agent spawned
from a Direct parent has no worktree to scope against, matching
Direct's unscoped write semantics. Results are submitted via dedicated
tools (`submit_result` / `submit_error`). Maximum 10 sub-agents per
spawn call.

The Global Coordinator exposes trusted inline research and authorized shell work using the same fan-in.
These children have no default filesystem environment or WorkScope attachment and
receive bounded global readers, explicit WorkScope-targeted file reads and
unsandboxed write-capable Coordinator Bash, thinking, and terminal submission.
Their Explore spawn mode does not enforce a Bash sandbox. Ember supplies its home
scope for general shell work or a selected project scope for project work and
defines each assignment's action authority. Messaging, Authority, lifecycle,
MCP, and recursive delegation tools remain absent. Ordinary
children retain the workspace and tool rules above. The Coordinator uses the
configured worker/tier catalog and usable routes to select suitable execution.
Their terminal delivery and parent acceptance join one cancellation-resistant,
bounded Bash-controller retirement, including durable reconciliation and a
parent-cancellation backstop (ADR-228, REQ-BASH-018). Established parent cancellation
requests and real per-child timeouts fence each eligible controller before child
event dispatch, and direct child cancellation fences before acknowledged dispatch.
All batch children are fenced before terminal cleanup joins; cancellation delivery
does not wait for pending launch custody. Target WorkScopes retain
ownership and tombstones; unrelated controllers and ordinary Work-child lifecycle
remain intact. Linux supports incarnation-bound signaling; unsupported hosts
report incomplete cleanup. Parent and child guidance requires collecting needed
command results before submission and keeping persistent services with parent or
ordinary Work ownership. Focused runtime and hosted Linux signaling
coverage are recorded in the Global Coordinator and Bash executive summaries.

## Concurrent Foreground Round Qualification

Child ordinary foreground rounds use the same eight-owner bound and complete
source-ordered checkpoint barrier as parents, retaining existing read-only or
write-capable authority. Cancellation must drain every sibling before the child
reaches Failed and notifies its parent; parent pending membership remains owed
until actual terminal acceptance. The source implementation is in progress and
final child cancellation, timeout and parent fan-in qualification are pending.
No new startup recovery or external-effect replay policy is claimed.

## Technical Summary

The detailed state-machine and spawn-layer behaviour is normative in
[`subagents.allium`](./subagents.allium) +
[`bedrock.allium`](../bedrock/bedrock.allium); this section summarises
only the architectural seams.

- **State machine** lives in bedrock: `executing_tools` accumulates
  `pending_sub_agents`; the parent transitions to `awaiting_sub_agents`
  when all tools complete. The normative target atomically admits complete
  batches, durably tracks each admitted child, removes the exact pending identity
  on terminal acceptance, and makes duplicate acceptance idempotent. Cancellation
  includes admitted children that have not started; ordinary settlement waits for
  complete fan-in.
- **Sub-agent terminal states** are `completed { result }` and
  `failed { error, error_kind }`. The `submit_result` / `submit_error`
  tools must be the sole tool in their LLM response; the transition
  function enforces this structurally.
- **Spawn-layer** (`tools/subagent.rs` + `runtime/executor.rs::
  start_spawn_agents_tool`) validates the call, applies defaults
  (mode, model, max_turns, cwd, timeout), enforces exact parent-model
  qualification plus cwd scoping, then hands each task to
  `RuntimeManager::handle_spawn_request`. `runtime.rs` derives the
  sub-agent's `ConvMode` from the parent's mode and selects the
  per-mode tool registry (`for_subagent_explore` /
  `for_subagent_work`); on runtime re-creation the registry is
  recovered from persisted WorkScope authority with an Explore-child restriction. Git-backed Work children persist a non-owning `AttachedWorkChild` marker; Work Bash is unsandboxed, while ordinary Explore Bash retains its read-only sandbox.
- **Timeout** is a 20-minute wall-clock limit scheduled for each exact run
  after its dispatch claim and bootstrap. The parent waiting for a spawn
  batch also has a fan-in backstop. The run's primary budget is `max_turns`
  (per-mode default 20/50 for spawn).
- **Grace dispatch** narrows the callable request surface to
  `submit_result`, `submit_partial`, and `submit_error` while retaining
  completed ordinary-tool history. A budget-exhausted outcome carries
  optional progress and can be continued by the owning parent.
- **Continuation** preserves the child transcript and exact execution
  environment. The selected tool stays pending until the exact run settles.
  The previous run's acceptance and the continuation's receipt remain
  separately addressable.
- **Spawn execution** uses an optional tier or exact model/connection selector,
  independently of an optional named worker. Worker candidates provide defaults;
  generic omission inherits the parent's model, connection, and effort. Exact
  model omission of effort uses its native default. Request schema and admission
  share a resolved catalog. Selected connection identity is persisted for runtime
  recreation without adding server-restart survival guarantees.
- **Path defaults** for ordinary children treat blank cwd overrides as absent
  and resolve relative cwd values from the parent conversation. Coordinator
  children reject cwd and Work requests; their typed environment persists no
  directory, and durable parent identity selects their builtin-only research
  registry on materialization and recreation. See ADR-227, superseding ADR-226.
  Prompt inspection selects by persisted parent and uses the live runtime's
  shared persona snapshot, or the persisted persona fallback when no runtime exists.
  Focused tests compare provider requests and inspection across persona-read
  failures, recovery, and runtime recreation, and cover the fallback-read race,
  head rotation, missing or broken parent identity, named restrictions, and
  ordinary children. This does not establish prompt parity for other roles or
  every live request.
- **Wake retirement** removes REQ-SA-009's wake binding and delivery obligations
  under ADR-098. Ordinary durable terminal evidence and parent fan-in remain.
- **Named workers** supply persona and execution preferences, never mode or tools.
  The XDG config and candidate catalog are owned by
  [`agents.allium`](../agents/agents.allium); [ADR-052](../adrs/052_workers-and-tiers-resolve-usable-model-routes.md)
  records the selection and filesystem retirement decisions.

## Status Summary

| Requirement | Status | Notes |
|-------------|--------|-------|
| **REQ-SA-001:** Parallel Task Execution | ✅ Complete | Explore parallelism and bounds remain live; qualified Work batches are admitted atomically before child startup |
| **REQ-SA-002:** Sub-Agent Isolation | Implemented | Ordinary children get cwd-scoped conversation skills but cannot spawn, ask the user, or propose tasks. Coordinator research remains separate. |
| **REQ-SA-003:** Result Submission | ✅ Complete | Terminal evidence precedes addressed parent delivery; acceptance is idempotent and atomic with parent state persistence. Accepting a submission writes the result of its call in the same transaction (`write_submission_receipt_tx`, ADR-335). |
| **REQ-SA-004:** Parent Fan-In | ✅ Complete | Live unactivated closure retains every exact child as owed, commits parent pending membership and drains authentic outcomes through normal atomic acceptance. Duplicates converge without a second result; interrupted/restart ownership remains unqualified. Retry-ended failure text carries attempts and, when observed, elapsed time and provider events (REQ-LRV-009); `render_sub_agent_failure` keeps a text beginning `Failed after ` unprefixed (and prefixes any other text, including `Failed to …`) in the executor summary and the `phoenix-db` fan-in rebuild. Tests: `sub_agent_silent_stall_fails_and_notifies_parent_with_enriched_text`, `failure_rendering_does_not_double_prefix`, `sub_agent_summary_does_not_double_prefix_retry_failures`; the `phoenix-db` fan-in path has no dedicated test |
| **REQ-SA-005:** Cancellation Propagation | Qualification pending for concurrent rounds | Native admission/activation and exact parent acceptance remain authoritative. Child ordinary siblings share the aggregate drain and complete checkpoint before Failed + NotifyParent; final source qualification is pending |
| **REQ-SA-006:** Timeout Enforcement | ✅ Complete | Dispatch schedules the 20-minute run deadline. Batch fan-in has a separate deadline in the executor. |
| **REQ-SA-007:** Model Selection | ✅ Complete | `generic_omission_inherits_parent_execution`, `override_replaces_execution_and_keeps_persona`, and `explicit_connection_is_exact_and_never_falls_back`; connections name access plans, the spawn schema has one option per advertised `(model, plan)` route, and omission inherits the parent's exact plan (`generic_omission_inherits_exact_parent_plan_without_substitution`); persisted selection verified by `unattached_sub_agent_persists_selection_without_parent_effort_leak` |
| **REQ-SA-008:** Context Injection via Read-First | ❌ Not Started | `read_first` field not yet on `SubAgentTask`; deferred |
| **REQ-SA-009:** Retired Wake Handle Contract | Retired | Historical traceability only; REQ-WAKE-RETIRE-001–005 replace wake execution obligations without changing normal fan-in. Candidate removal verification ongoing. |
| **REQ-SA-010:** Turn-Limit Grace Prompt Integrity | Implemented | Grace exposes only terminal tools and omits the skill catalog; partial submissions settle as budget exhaustion. |
| **REQ-SA-011:** Spawn Override Defaults and Path Base | ✅ Complete | `omitted_execution_and_blank_cwd_use_defaults`, `relative_cwd_resolves_from_parent_working_directory`, and `advertised_model_removed_from_live_registry_is_rejected` |
| **REQ-SA-012:** Parent Continues a Child | Implemented | `ordinary_spawn_skill_grace_and_continue_use_durable_authority` exercises Direct and allocated Work child continuation, selected-call replay through the manager, worktree containment, and the configured 20-minute run timeout. It injects the parent selection and event handle rather than running a parent LLM. DB tests cover upgrade and reopen, exact replay, cancellation, and fresh foreign-parent and missing-owner refusal for both writer scopes; trigger rejection cases cover Direct. Existing tests cover serial tool ordering and startup cuts at admission and result settlement. |
| **REQ-SA-013:** Live Pending-Child Activity | Implemented | The child executor builds `SubAgentActivity::of_child` (state kind plus running tool name; no full state, tool inputs or outputs), keeps it in its run's watch (`retry_context_survives` decides when `retry` clears) and calls `RuntimeManager::publish_sub_agent_activity` on each state change and once at executor startup, so a recovered child appears in `init`. The manager broadcasts `SseWireEvent::SubAgentActivity` on the parent's existing broadcaster (ring-appended). `SseStreamAudience::allows` withholds the event from token-shared transcript streams and `SseStreamAudience::prepare` empties their `init.sub_agent_activity`. `RuntimeManager::sub_agent_activity_snapshot` builds `init.sub_agent_activity` from the parent's pending list. Rust: `sub_agent_activity_snapshot_follows_the_parents_pending_list`, `sub_agent_activity_is_broadcast_on_the_parents_stream`, `sub_agent_activity_carries_the_retry_until_the_request_ends`, `sub_agent_activity_names_the_running_tool`, `shared_transcript_omits_sub_agent_activity`, `parity_sub_agent_activity_reconnecting`, `parity_sub_agent_activity_retrying`, `parity_init_with_sub_agent_activity`; the startup publication and the shared `init` emptying have no dedicated test. Web: `ui/src/components/subAgentLiveStatus.test.ts` (reconnect countdown), `ui/src/conversation/atom.test.ts` (`sse_sub_agent_activity`). iOS: `ios/PhoenixMobile/Tests/SubAgentActivityTests.swift` |
| **REQ-SA-014:** Credential Recovery Keeps the Child Alive | Implemented | `SubAgentState::AwaitingRecovery` (fixed credential kind and conversation-turn resume) in `phoenix-core`; `transition_sub_agent` waits on a recovering auth error, resumes with `RequestLlm` only, and fails distinctly on helper failure (`credential_failure_kind`), `CredentialRecoveryExpired` (timed-out kind, bound `SUB_AGENT_CREDENTIAL_RECOVERY_BOUND` = 10 minutes, armed from `state_updated_at`) and cancel. `SubAgentActivity.reconnect` carries the deadline. Reducer: `sub_agent_credential_recovery::*`. Executor with fake helpers and a local provider: `sub_agent_waits_for_recovery_and_resumes_the_same_request`, `sub_agent_recovery_that_outlasts_its_bound_times_out`, `sub_agent_cancelled_during_recovery_stays_cancelled`, `sub_agent_helper_failure_is_generic_and_not_a_sign_in_request`, `resuming_after_recovery_does_not_spend_another_turn`, `resuming_the_grace_request_after_recovery_keeps_the_terminal_surface`, `sub_agent_with_explicit_sign_in_requirement_fails_without_waiting`. A restart resets an interrupted child's wait like any other transient state; the wait is not resumed. |

## Successor access

The current parent can continue an eligible child from the same
ProductConversation after a context handoff. Ordinary successors need the
child's exact active WorkScope. Inline Coordinator children resolve against
the current Coordinator transcript. Each run answers its invoking call.
Native tests cover repeated handoffs, and database tests cover rejected scope
changes and restart before activation. See [ADR-364](../adrs/364_child-access-follows-the-delegating-conversation.md).

## Open product questions

- Should users be able to request a follow-up from the child transcript UI?
  The owning parent tool is the only continuation entry point in this scope.

## Live native handoff verification

Task 75011 separates live unactivated closure from the unchanged historical
startup-abandonment helper. Deterministic native journeys cover cancellation with
a late admission response, one closure transaction, lost admission/activation
channels, exact committed pending membership before abort, atomic fan-in,
duplicate delivery, stale assistant identity, definite SQL failures and lost
memory ownership. SQLite commit-cut tests distinguish rollback, lost commit
acknowledgement and unavailable classification for both child evidence and parent
membership. Armed write-owner panic/abort is fatal; a known pre-write refusal or
postcommit activation-receiver loss does not invent unknown SQLite authority.
No restart repair, durable queue or broader recovery qualification is added.

## Execution-selection verification

Validation on devmbp passed the full Rust suite, compilation, code generation,
generated-file staleness, Allium, spec shape, spec anchors, end-to-end tests, and
dev.py tests at `caab8290d`. `unknown_model_on_later_task_rejected_before_any_spawn`
verifies batch admission before dispatch; `sub_agent_selection_failure_rolls_back_conversation_and_persona`
verifies atomic child persistence.

## Deferred refinements

- **Explore-MCP subset:** Explore sub-agents currently receive the
  parent's full MCP tool set. A search-restricted subset (Atlassian
  search, Google Workspace search, ...) is a documented deferred
  refinement — kept deferred per task 13010. The spec records the
  current behaviour; a future task can promote it.
- **REQ-SA-008 `read_first`:** Not yet on the wire-level
  `SubAgentTask`. Tracked in this status table.
