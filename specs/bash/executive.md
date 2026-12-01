# Bash Tool — Executive Summary

## Requirements Summary

The bash tool owns a normative branch-observation contract used by sibling multi-PR specs: the
terminal lifecycle edge of a Work-owned bash handle is a supported WorkScope reconciliation
boundary for authoritative local Git observation. Coordinator-owned handle lifecycle is consumed
without inventory reconciliation. Wake registration is retired separately under
`../wake-contracts/requirements.md`; ordinary Bash waits and process control remain unchanged.

The bash tool executes shell commands as pipe-backed children of the Phoenix
process. Commands run via `bash -c` with combined stdout/stderr captured into
a per-handle ring buffer; no TTY is attached. The agent specifies how long it
wants to block via `wait_seconds`; if the command exits in time, the response
carries the exit code and final output. If `wait_seconds` elapses first, the
response returns a **handle** (`status: "still_running"`) and the process keeps
running. The handle supports `peek` (current ring buffer state),
`wait` (block again for the existing process), and `kill` (signal exactly
once, no auto-escalation; a `kill_pending_kernel` response covers the
D-state-hang case). The same bounded ring-buffer facts are also projected as a
conversation-scoped, typed ephemeral live-output feed keyed by `tool_use_id`, so
inline conversation cards can show running bash identity, status, duration, and
a bounded tail before the terminal tool result lands. On process exit, the live
ring is demoted to a compact in-memory tombstone retained until the
scope is cleaned up at Close or sub-agent end, or the Phoenix process exits.

A per-resource-scope cap of 8 live handles is enforced with an explicit
`handle_cap_reached` error listing existing handles — no silent eviction.
Persistence across Phoenix or system restart belongs to the separate
`tmux` tool (see `specs/tmux-integration/`); this tool is "cheap and
ephemeral, with a graceful failure mode."

Phoenix attempts `PR_SET_CHILD_SUBREAPER` at startup where supported. Shutdown
snapshots registered live handles and attempts incarnation-bound SIGKILL under
one global deadline, then observes handle exit notifications while time remains.
This is best-effort: successful signals or leader exits do not prove descendant
absence or complete process-group reaping. Platforms without an
incarnation-bound signaling primitive fail closed and log unsupported signaling;
there is no raw numeric PID/PGID fallback.

An `identity_unavailable` launch warning records the typed local observation
cause and bounded numeric return/errno fields when available. It means Phoenix
could not prove the launched child's identity: execution outcome may be
ambiguous, and it does not authorize a reset, adoption, cleanup, or automatic
retry. The warning contains no command or environment values.

## Input-failure evidence

A bounded read-only corpus query on the local Phoenix application database covered
2026-09-08T06:58:06Z through 2026-10-07T23:56:53Z. It found 17,846 persisted
Bash calls: 13,201 `run`, 76 `peek`, 4,454 `wait`, and 115 `kill`. All 17,846
carried labels, and zero persisted calls had labels longer than 64 Unicode scalar
values. This is expected for the reported `label_too_long` class: provider/schema
rejections occur before tool execution and therefore do not appear as accepted Bash
calls. The corpus establishes the denominator and confirms runtime-only truncation
cannot prevent those pre-execution retries; it is not a post-deploy effectiveness
measurement and contains no raw command or label payloads.

## Technical Summary

`BashTool` is a stateless `Tool` backed by an in-memory registry. Each process is
stored solely in the table for its durable WorkScope owner and has one globally
unique opaque handle ID. A global lookup index resolves that ID to the owning
table; controller authorization metadata determines which conversation or
Coordinator continuation may operate it. The registry has no SQLite shadow store
or cross-restart persistence.

The Coordinator or its inline child selects an active WorkScope ID, Phoenix resolves its canonical
execution directory, and the existing write-capable Bash path launches the process
without the Explore `nono` sandbox. Inline children use the same adapter with no
ambient cwd, even in Explore spawn mode; their own resource identity controls
their handles. Coordinator control remains authorization
metadata while inventory, inspection, health attribution, lifecycle broadcasts,
and teardown belong to the WorkScope.

Filesystem-free Coordinator children additionally retire their process-local
controller before live terminal delivery or durable parent acceptance. The
shared cancellation-resistant operation fences future runs, joins launch custody
through payload release or bounded unregistered settlement, and attempts bounded
incarnation-bound cleanup of only that child's handles. Parent cancellation and
the per-child timeout fence admission at the established cancellation request,
including idempotent outcomes, before dispatching `UserCancel`; direct child
cancellation fences before acknowledged event dispatch. These paths start the
same cleanup without waiting for pending launch custody. Pre-dispatch terminal
delivery joins its observation. WorkScope tables, inventory, caps, waiter-driven tombstones,
and other controllers remain intact. Signaling is Linux-only; unsupported hosts
log incomplete cleanup without raw PID fallback. Complete descendant reaping and
restart cleanup are not guaranteed (ADR-228).

A live handle owns a 4MB byte-bounded ring buffer with monotonic per-line
offsets; reader tasks split incoming pipe bytes on newlines and append to
the ring under a mutex. That same bounded state is reusable as an ephemeral UI
projection during a blocking `run` or `wait`: the conversation layer keys live
bash progress by `tool_use_id`, broadcasts it as typed, live-ordered SSE without consuming lifecycle replay capacity
machinery, and clears it atomically when the terminal tool result is applied so
incremental output never becomes a second durable transcript representation. The
waiter task observes process exit, swaps the handle's `RwLock<Arc<HandleState>>`
from `Live` to `Tombstoned` (preserving the last 2000 lines as `final_tail` and
recording `FinalCause` — distinguishing `Exited`, `Killed` (Phoenix-initiated),
`Signaled` (external signal), and `KillPendingKernel`). A
`tokio::sync::watch::channel` carries the exit signal so in-flight wait calls
observe the transition.

Spawn races the wait window against the exit signal in a `tokio::select!`;
peek is a snapshot read of the current state; wait blocks the same way as
spawn but on an existing handle and returns the *same* handle id on
re-timeout (no handle proliferation). The agent operation is `op="run"`;
the internal OS-level fork/exec is still called "spawn" where the
distinction matters. Optional `label` annotation is attached at run time
and echoed on every later response carrying the handle, plus on each
entry of `live_handles[]` in the cap-reached error. The schema guides callers
to keep this presentation-only field within 64 characters without asking
providers to reject longer values; the tool deterministically shortens longer
labels by Unicode scalar count while preserving a recognizable prefix and suffix.
re-timeout (no handle proliferation). Kill sends a signal to the process
group leader (set via `pre_exec` setpgid), waits up to
`KILL_RESPONSE_TIMEOUT_SECONDS` (30) for exit, and either returns the
terminal status or returns `kill_pending_kernel` for D-state hangs without
holding the response forever. The waiter task survives `kill_pending_kernel`
so a late-arriving exit still demotes correctly.

Command safety (`brush-parser` AST walk for blind git-add, force-push,
dangerous rm) is enforced by the permission seam (specs/permissions/) before
the bash tool runs, not inside the tool. In Explore, `SandboxedBashTool` routes
`op="run"` through a Phoenix child process that applies `nono` before execing
bash; filesystem reads are broad, worktree and Git metadata writes are denied,
task proposal writes are denied (task drafts use scoped non-bash proposal tools),
scratch/synthetic-home/platform-temp writes are allowed only when their roots do
not overlap protected repo/Git/Phoenix paths, per-command scratch is reaped at
terminal state, network is blocked, and unsupported hosts omit Explore bash
entirely.

## Status Summary

| Requirement | Status | Notes |
|-------------|--------|-------|
| **REQ-BASH-001:** Command Execution | 🔄 Rewrite | Spawn flow ports forward; capture goes to ring buffer instead of single string |
| **REQ-BASH-002:** Wait Semantics | ❌ New | Replaces kill-on-timeout with `wait_seconds` + `still_running` handle; explicit-negation tool description |
| **REQ-BASH-003:** Handle Operations | ❌ New | `peek` / `wait` / `kill` with handle ids; no auto-escalation; `kill_pending_kernel` for D-state |
| **REQ-BASH-004:** Ring Buffer + Read Semantics | 🔄 Rewrite | Bytes-bounded ring, per-line offsets, caller-controlled read window, plus typed ephemeral live-output projection for conversation cards with terminal handoff back to the normal tool result |
| **REQ-BASH-005:** Live Handle Cap | ❌ New | Hard refusal with structured live-handles list |
| **REQ-BASH-006:** Tombstones and Process Exit | ❌ New | Demote-on-exit, in-memory only, retained until scope cleanup or Phoenix exit |
| **REQ-BASH-007:** Child Process Reaper | ❌ New | Subreaper where supported; bounded, incarnation-bound shutdown signal attempts (no complete-tree-reaping guarantee) |
| **REQ-BASH-008:** Error Reporting | 🔄 Rewrite | Stable error ids, structured envelopes; non-zero exit is not an error |
| **REQ-BASH-009:** No TTY Attached | 🔄 Carry-forward | Existing behavior; tool description points at `tmux` |
| **REQ-BASH-010:** Tool Schema and Mutual Exclusion | 🔄 Rewrite (rev 3) | `op` discriminator with `run`/`peek`/`wait`/`kill`; `label` field added; legacy four-sibling inference, `mode` shim, `command` alias, and empty-string-as-absent tolerance retired (`deny_unknown_fields`); two narrow tolerances retained for active GPT default-fill (`since=0`, `lines+since`) |
| **REQ-BASH-010a:** Terminal-State WorkScope Reconciliation Hook | ✅ Complete | `crates/phoenix-ide/src/runtime.rs` (`start_work_scope_event_bridge`, `reconcile_work_scope_after_bash_terminal`, `reconcile_work_scope_after_bash_terminal_inner`) treats the bash terminal edge as a WorkScope reconciliation boundary and persists qualifying observed branches plus refreshed PR observations |
| **REQ-BASH-010b:** Reconciliation Emits One Settled Observation Per Terminal Edge | ✅ Complete | `crates/phoenix-ide/src/runtime.rs` passes `terminal_generation` into `derive_active_work_scope_pr_selection`, so stale overlapping edges cannot overwrite a newer settled inference |
| **REQ-BASH-010c:** Bash Reconciliation Is a Source, Not the Whole Observation Model | ✅ Complete | `crates/phoenix-ide/src/runtime.rs` observes authoritative local Git state only at supported reconciliation boundaries; the spec's scope boundary matches the implemented source model |
| **REQ-BASH-011:** Command Safety Checks | 🔄 Relocated | Enforcement moved to the permission seam (specs/permissions/); `brush-parser` AST walk (`bash_check`) unchanged, now invoked by the seam |
| **REQ-BASH-012:** Explore `nono` Sandbox | ✅ Complete | `SandboxedBashTool` uses a Phoenix child-process launcher; the singleton Global Coordinator and its inline children instead use unsandboxed Bash with an explicit active WorkScope target |
| **REQ-BASH-013:** Fail-Closed Explore Bash | ✅ Complete | Startup uses `nono::Sandbox::support_info()`; unsupported hosts omit Bash from top-level Explore registries without suppressing the Coordinator's separately authorized path |
| **REQ-BASH-014:** Stateless Tool with Per-WorkScope Handle Registry | ✅ Complete | Tool stays stateless; `ctx.bash_handles()` resolves the caller's structural resource scope |
| **REQ-BASH-WS-001:** Handle Registry Keyed by WorkScope | ✅ Complete | All handles are stored under durable WorkScope identity; globally unique IDs and controller metadata preserve Coordinator continuation control |
| **REQ-BASH-WS-002:** Terminal Cleanup Preserves a Scope Still Owned by a Live Conversation | ❌ New | `cascade_bash_on_delete` consults inheritor `WorkScope` and skips teardown on scope match, like `cascade_terminal/browser_on_delete` |
| **REQ-BASH-015:** Display Command Simplification | 🔄 Carry-forward + extension | Was REQ-BASH-011; new display labels for peek/wait/kill, and compact conversation summaries retain identity/status/duration/output-tail rather than a generic done badge |
| **REQ-BASH-016:** Coordinator Live-Handle Surface | ✅ Complete | Process-local discovery exposes only live Coordinator-controlled handles with immutable spawn cwd; output uses the authorized inspector, and exact stop is incarnation-bound and offered only on supported hosts |
| **REQ-BASH-017:** Post-launch Identity and Registration Settlement | Implemented; reconciled-head hosted qualification pending | The preventive gated launcher validates birth identity and commits registration before releasing user payload; the pre-release native denial path proves no command marker is created. Caller-independent owned-child custody, 250ms natural-exit settlement, bounded capture (including empty records), and focused fault regressions cover failures after a child exists. Failed release returns a typed `launch_release_unknown` error with the retained handle and explicit no-retry/may-have-executed guidance; it is not reported as `spawn_failed`. Scope uncertainty remains conservative and sticky, blocks successful Close retirement, and never fabricates a PGID or authorizes reset/recovery. Generated TypeScript wire contracts are checked in and guarded by CI's codegen-stale check. Required CI runs the focused regressions on Linux with the native executable required; `.github/workflows/bash-launch.yml` runs them on macOS, blocking pull requests that touch macOS launch or identity code (ADR-213). Ordinary test runs explicitly skip native-executable cases when the fixture is absent; hosted qualification fails if it is absent. Exact-successor hosted CI and fault qualification remain required after integration. |
| **REQ-BASH-018:** Filesystem-Free Coordinator Child Controller Retirement | Implemented | Admission fencing, launch-custody draining, shared bounded cleanup, live/durable acceptance ordering, and cancellation-boundary fencing preserve WorkScope ownership and unrelated controllers (ADR-228). Local focused coverage is recorded below; Linux signaling cases run in hosted CI and the PR carries exact-head results. |
| **REQ-BASH-019:** Explicit Environment for Work Bash | Implemented; local focused tests | Direct and Coordinator-targeted bash children receive a constructed passthrough environment instead of the server environment, on both the gated launcher and the plain spawn path. Coordinator-targeted bash alone also receives `PHOENIX_PASSWORD` for its documented local API recipes. `PHOENIX_CHILD_ENV_PASSTHROUGH` lets an operator name extra variables. Unit tests cover construction (`phoenix_core::child_env`, shared with stdio MCP servers); a spawn test asserts no test-process variable outside the constructed set reaches either mode (plain path only; the gated launcher shares the same builder). Not yet deployed. ADR-310. |

## Inline-child retirement verification

Local macOS runs passed 57 registry tests and 11 native-launcher tests with the
required existing launcher. Eleven focused runtime tests passed, covering live
delivery/common acceptance ordering, durable database acceptance, cancellation
backstop, ordinary/unrelated isolation, terminal versus Interrupted/Recreate,
and real foreground Bash delegation. Two ordering regressions failed before the
cleanup hooks were added. Linux real-background SIGKILL/tombstone and
result/error-before-parent-resume cases run in hosted CI;
[PR #1027](https://github.com/scottopell/phoenix-ide/pull/1027) carries exact-head
Linux and macOS results. Local macOS coverage does not establish Linux signaling,
deployment, or complete descendant cleanup.

Five cancellation-boundary regressions pass locally: the real parent batch and
per-child timeout paths reach intercepted event dispatch with controller admission
already closed while launch custody remains pending; direct acknowledged child
cancellation preserves stale-authority settlement; idempotent and pre-dispatch
outcomes fence admission; ordinary Work children and unrelated controllers remain
open. Disabling the cancellation-start hooks makes four of these regressions fail
at the admission assertion, while ordinary Work isolation still passes.

For local runs that include native-launch cases, build the production executable and select it explicitly:

```sh
cargo build -p phoenix_ide --bin phoenix_ide
PHOENIX_BASH_LAUNCH_TEST_EXE="$PWD/target/debug/phoenix_ide" ./dev.py check
```

A Rust test harness executable is not a launcher fixture; without the native executable, gated launches fail closed.

The branch-observation slice is implemented: bash-handle terminal completion reconciles
WorkScope-scoped local Git state into durable observed-branch and PR-association facts, then
re-derives explicit active-PR selection with terminal-generation fencing. Other rows in this table
continue to record their own implementation state independently.

## Bedrock Dependency

REQ-BASH-006's cleanup cascade is wired through
`cascade_bash_on_delete`, called directly at sub-agent end per
REQ-BED-032. The cascade receives the ending conversation's
`WorkScope` and the inheritor's `WorkScope` (REQ-BASH-WS-002) and skips
teardown on scope match — the same signature the terminal and browser
cascades take. The orchestrator runs as a sequence of direct function calls;
there is no event-bus / subscriber-registration pattern. Implementing this
requires REQ-BED-032 to be in place — which it is, as part of the same spec
set under review.

## Behavioural Specification

The corresponding Allium spec is `specs/bash/bash.allium`. It models:

- `Handle` entity with `running` → `exited | killed | kill_pending_kernel`
  transitions, plus the `kill_pending_kernel → exited|killed` late-
  arriving exit paths.
- Response shape: `status: "tombstoned"` for any peek/wait/kill on a
  finished handle, with `final_cause` carrying the underlying terminal
  cause; `status: "still_running"` for run/wait responses where the
  wait window elapsed; `status: "kill_pending_kernel"` for handles
  whose process didn't exit within the kill response window.
- Reaper rules: `PhoenixSetsSubreaperOnStartup` and
  `PhoenixKillsLiveHandlesOnShutdown` cover the new
  `PR_SET_CHILD_SUBREAPER` / kill-tree machinery.
- Invariants: per-resource-scope live-handle cap, resource-scoped handle
  ownership, monotonic line offsets, kill_pending_kernel implies the
  process is alive (pid/pgid available for re-signalling).
- Surface `AgentBashAccess` with structural resource-scope scoping and
  guarantees `HandleOwnership`, `NoSilentEviction`, and
  `NoAutoEscalation`.

The deferred entry `BashHandleCrossRestartPersistence` documents the
explicit decision to drop the SQLite shadow store and `lost_in_restart`
machinery from v1, including the panel-review reasoning that led to it.

Bash normatively owns the terminal-edge reconciliation trigger but not the PR/domain logic that
consumes it. That sibling logic lives in `pr-association`; the bash contract is that
authoritative post-command Git observation hangs off the handle lifecycle edge, including for
handles whose initial `run` call already returned.

Open questions: none.
