# RC39 child-continuation replay: supplemental source-test receipts

## Scope and provenance

Source inspected: release commit `259791e33667eccdebf741d3d3f7ffdf54b77a09`.
The source descriptions below were checked with `git show` at that commit,
not inferred from the current checkout. `identity.txt` records the test
checkout path, commit, shared target directory, successful worktree-add status,
and `CARGO_BUILD_JOBS=1`. That recorded source directory is no longer present
at the time of this documentation review; the commit remains available in git.
The identity receipt is a provenance record, not an independently authenticated
build attestation or a hash of a published executable.

These retained logs are supplemental **source-built phoenix-db unit-test
evidence**. They are not proof that an unmodified shipped RC39 binary replayed
a continuation through its native runtime, public API, or CLI. This documentation
review launched no runtime, VM, or server and did not rerun the tests. It read the
raw command/output logs rather than treating `summary.txt` alone as proof.

## Precise supported boundary in the inspected source

An exact continuation replay is keyed by **parent conversation ID + originating
assistant message ID + originating tool-use ID**. Repeating the child ID,
predecessor run ID, or user prompt alone is not that operation. In particular,
a successor's selected continuation call has its own origin; predecessor-parent
origin and successor-parent origin are not interchangeable.

The following symbols are in the exact commit named above:

- `crates/phoenix-tools/src/subagent.rs`:
  `ContinueSubagentTool::input_schema` accepts `child_id`, `after_run_id`,
  `additional_turns`, and optional `instruction`, not caller-supplied assistant
  or tool-origin IDs. Its ordinary `run` returns an error requiring the parent
  runtime; that generic tool entry point is not the native replay seam.
- `crates/phoenix-ide/src/runtime/executor.rs`:
  `start_selected_continue_subagent_tool` and `enqueue_sub_agent_admission`
  derive `SubAgentSpawnInvocation` from the selected `ToolExecuting` state.
  The assistant message and current tool must match the selection. Continuation
  batch identity uses `continued_child_run_id`; the parent ID comes from context.
- `crates/phoenix-ide/src/runtime.rs`:
  `ConversationRuntime::admit_sub_agent_continuation` checks database replay
  before child-environment validation and new-admission sequence reservation.
  `handle_continue_request` returns a `Continued` receipt with the existing run,
  `replayed`, and the available terminal outcome; on replay it marks the control
  activated and returns rather than passing through new-run activation/dispatch.
  These are internal native-runtime seams, not public commands in this review.
- `crates/phoenix-db/src/sub_agent_lifecycle.rs`:
  `CONTINUATION_ADMISSION_LOOKUP` and
  `Database::sub_agent_continuation_replay` look up the three-part origin above.
  `read_continuation_replay` additionally checks child, predecessor, turn budget,
  whether an instruction was supplied, and stored instruction content. A changed
  argument conflicts; an exact match returns the stored run and mode with
  `replayed: true` and `instruction: None`. `prepare_sub_agent_continuation`
  also performs this lookup inside transactional admission.

Inspected external entry points have a narrower limitation:
`crates/phoenix-ide/src/main.rs::parse_invocation` lists server, migrate-only,
build-identity, config-validation, and sandbox-exec invocations, not an
exact-origin child-replay command. In
`crates/phoenix-ide/src/api/handlers.rs::send_chat`, the HTTP chat request becomes
a `SendChatRequest` with `InputOrigin::UserApi`; its message ID identifies user
input, not the selected assistant/tool pair. The request type is in
`crates/phoenix-ide/src/send_chat_service.rs`. Resending such user input may
exercise chat idempotency, and a new model tool call may exercise fresh-origin
continuation, but neither establishes retry of a retained assistant/tool origin.
**No broader claim that every public route makes replay impossible is made.**
The bounded route-registry follow-up below extends this inspection; it does not
claim impossibility for every conceivable way of driving the application.

### Bounded external-entry and startup follow-up

The full main registry `api/handlers.rs::create_router_with_inventory`, its
`peer_router`, and its three merged registries were inspected at the pinned
commit. The plausible controls were chat/send-message, creation delivery retry,
cancel/respond/dismiss, context continuation/continue/retry-opening, handoff
review, and read/stream-driven runtime loading. They expose no direct control to
submit an existing selected child-continuation assistant/tool origin. In
particular, `retry_continuation_opening` calls
`ContinuationApplicationService::retry_pending_opening`; `trigger_continuation`
uses `admit_continuation_retry` and a context-continuation operation ID. Those
are not child-run admission replay. `dismiss_error` operates on a user-resumable
error and returns it to Idle, not a retained selected tool call. Peer routes name
conversation continuation, message delivery, creation, goals, settings, reads,
and subscriptions; their registry supplies no separate child-replay control.

The previously outstanding merged registries were checked explicitly:

- `api/product_conversations.rs::automatic_continuation_routes`: coordinator
  history plus ordinary/coordinator automatic-context-continuation settings.
- `api/goal_commands.rs::routes`: current/create goal, goal history and goal-state
  commands through `GoalCommandService`; request identity/version and goal data,
  not assistant/tool-origin admission input.
- `api/handlers/exact_reads.rs::routes`: exact conversation routes, snapshots,
  message reads, coordinator route/history and stream. Its `stream` delegates to
  `stream_conversation`; it adds no
  retry-current-tool command or child-origin input.

**Conclusion for this inspected surface:** no supported external seam for
explicitly replaying an already admitted child continuation at its exact
assistant/tool origin was found in these CLI, HTTP/peer registries and their
merged handlers. The internal native admission seam exists. Normal fresh tool
calls, provider retries, context continuation, and an exact-origin startup
receipt are not interchangeable proof of repeated native admission. This is a
bounded source-inspection conclusion, not a universal impossibility claim.

A real process restart is nevertheless a supported route to **startup
settlement at the retained origin**. `crates/phoenix-ide/src/lib.rs` invokes
`abandon_all_unactivated_sub_agent_batches` and `reset_all_to_idle_observed`
before starting the runtime. The latter is the production implementation behind
the tests' `Database::reset_all_to_idle`. In `phoenix-db/src/lib.rs`:

- `interrupted_continued_children` selects continued runs without terminal cause,
  including a committed admission before parent adoption, and supplies the
  restart interruption outcome (or the recorded cancellation outcome).
- `plan_in_flight_tool_rounds` handles persisted `ToolExecuting` and
  `CancellingTool`. `startup_continuations_for_round` matches parent and assistant
  origin and supplies the stored tool-use ID. The plan replaces matching
  completed results with the continuation result and excludes that tool ID from
  generic unfinished-tool synthesis; it does not dispatch `continue_subagent`.
- `settle_interrupted_continued_children`, `persist_in_flight_tool_rounds`, and
  `accept_checkpointed_continuations` persist terminal facts, assistant/tool
  receipts and acceptance. The receipt is addressed with
  `tool_result_message_id(assistant_message_id, tool_use_id)`.

The apparent exception does not itself provide tool replay:
`plan_in_flight_tool_rounds` excludes conversations with relevant Runtime direct
turn terminal obligations. `runtime.rs::preserved_restart_state` preserves
`ToolExecuting`/`CancellingTool` only while the conversation is startup-obligated,
with auto-continue false. `reconcile_startup_obligated_parents` passes those IDs
back to database reconciliation; `reconcile_startup_parents` first materializes
in-flight rounds, handles fan-in, and resets eligible tool states to Idle with
a durable Resume action once child terminal obligations no longer block it.
Thus preserved tool state here is an obligation hold, not an instruction to
re-execute the retained native call. Ordinary recovery's
`recovery::auto_continue` produces `LlmRequesting`, not an ExecuteTool retry.

Consequently, SIGKILL after committed continuation admission but before parent
adoption is a plausible external way to exercise **production startup receipt
settlement**, not evidence by itself of a second call to
`handle_continue_request` returning `replayed: true`. This distinction follows
from source inspection. The retained tests demonstrate recovery projection in a
test database; this bundle contains no actual process SIGKILL/restart run. Any
later runtime experiment must retain separate executable identity and raw
receipts and must be evaluated on its actual observations, not attributed to
these source-test logs.

## What the raw logs actually establish

Each file records `cargo test -p phoenix-db <test-name> -- --nocapture`.
Each ran **one test**, with **1 passed, 0 failed, 1495 filtered out**, followed
by `EXIT_STATUS=0`. The logs include ts-rs warnings that the serde `transparent`
attribute could not be parsed and would be ignored. The first also records an
artifact-directory lock wait. Neither prevented the recorded test success.
`summary.txt` reports `test_statuses=0,0,0`, consistent with all three raw logs.

| Test and matching `.txt` receipt | Assertions verified by inspecting the release test body | Reported test duration |
| --- | --- | --- |
| `continued_run_replay_and_predecessor_cancellation_are_exact` | In-memory DB admits `second-run` in Explore mode with the default instruction; predecessor remains budget-exhausted; cancelling that predecessor returns `AlreadyTerminal` without replacing the new run; retrying the same origin with a different proposed batch ID returns the admitted run, replay flag, and no instruction; changing additional turns conflicts; child message count remains two. | 1.41 s |
| `restart_answers_continuation_admitted_before_parent_adoption` | In-memory DB admission followed by direct `reset_all_to_idle` creates the exact-origin parent tool receipt naming `second-run` and server-restart interruption; terminal is accepted and child message count remains two. | 1.39 s |
| `restart_answers_inherited_run_at_the_successor_call_and_resumes_it` | In-memory DB fixture hands off parent authority, selects the successor continuation call, admits it, and directly runs startup settlement; exact successor receipt has the expected tool-use ID, run, and interruption text; that receipt is absent from the predecessor parent; terminal is accepted and startup actions include successor `Resume`. | 3.71 s |

The log success lines establish execution of these existing release-source tests;
the assertion descriptions above come from their exact-commit bodies, not verbose
assertion traces in stdout. These are not a full test-suite result. They do not
execute the runtime continuation handler, start a child model run, perform a real
process interruption/reopen, or demonstrate replay on the published executable.
They must not turn a shipped-binary exact-origin qualification flag green.

## Narrow future internal test (not run here)

Add one supplemental source-level runtime regression around
`ConversationRuntime::admit_sub_agent_continuation` / `handle_continue_request`:

1. Use a fixture with an admitted continuation owned by a successor's selected
   assistant/tool call. Retain its exact parent, assistant-message, and tool-use
   IDs, input, run ID, instruction message, and durable row counts.
2. Submit that same invocation/input through the native handler's test plumbing,
   using a fresh proposed batch token if appropriate. Assert the `Continued`
   receipt returns the same run and `replayed: true`, and the stored terminal
   outcome when present. Assert no second instruction, batch, or run and no
   new child dispatch/activation are produced.
3. Retry the same origin with one changed argument and assert rejection without
   durable writes or dispatch. Keep startup settlement and fresh-origin calls
   out of this test so they cannot masquerade as the replay being measured.

This would close a specific gap between the database regressions and the internal
runtime seam. Even if green, it would remain source-test evidence, not
qualification of the unmodified published asset. Shipped-binary proof requires
separately retained evidence that the exact executable actually received and
answered the same selected native origin; no such execution is in this bundle.

## Integrity

`SHA256SUMS` covers this README plus the five retained `.txt` receipts, using
paths relative to this directory. It intentionally does not hash itself.
Verify with `shasum -a 256 -c SHA256SUMS` from this directory. Checksums bind the
retained bytes; they do not upgrade the provenance or scope of the evidence.
