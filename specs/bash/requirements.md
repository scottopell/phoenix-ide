# Bash Tool

## User Story

As an LLM agent, I need to execute shell commands reliably so that I can interact
with the file system, run builds, manage processes, and accomplish user tasks. When
a command runs longer than I am willing to block on, I need to keep its output and
keep its process alive so I can pick the work back up later, rather than losing it.

## Background: from kill-on-timeout to job handles

Earlier versions of this tool exposed a `mode` enum (`default` / `slow` /
`background`). All three modes either killed the process when their timeout fired
or detached it and returned a PID + temp-file path. Both shapes have the same
underlying problem: a long-running command produces a binary outcome — wait the
whole way OR lose access — with no middle ground for the common case where the
agent wants to check progress, decide to wait some more, or move on.

This revision replaces that model with **job handles**. The agent specifies how
long it wants to block (`wait_seconds`); when that elapses, the process keeps
running and the agent receives a handle it can use to peek output, wait further,
or kill the process. The tool itself remains pipe-backed and non-interactive —
PTY needs and "I want this to survive Phoenix restart" needs are served by the
separate `tmux` tool (see `specs/tmux-integration/`).

**Persistence boundary:** handles are in-memory only, owned by the `WorkScope`
that spawned them (REQ-BASH-WS-001). They survive arbitrarily long within a
single Phoenix process — including across a continuation boundary, because a
continuation inherits its predecessor's `WorkScope` — but a Phoenix restart
drops them: the agent will see `handle_not_found` on a previously-known handle.
Persistence across Phoenix restart is what `tmux` is for.

WHEN Close seals a WorkScope admission gate
THE SYSTEM SHALL stop bash handles owned by that gate through the live Phoenix process's exact handle permit
AND SHALL NOT persist a bash launch identity, Close receipt, or restart-cleanup authority

WHEN Phoenix restarts before that stop completes
THE SYSTEM SHALL leave the former process epoch's bash resources untouched rather than inferring ownership from a PID, process group, cwd, or handle identifier.

## Requirements

### REQ-PROJ-013: Platform Capability Detection

WHEN the server starts
THE SYSTEM SHALL ask `nono::Sandbox::support_info()` whether the host has an enforceable OS sandbox backend capable of applying the read-only planning bash network-block and unrelated-process signal-isolation policy

THE SYSTEM SHALL re-check capabilities on every startup

WHILE sandbox is not available
THE SYSTEM SHALL provide top-level planning/read-only conversations with read-only/planning tools, browser tools, scoped task-proposal `patch`, `propose_task`, and parent coordination tools including `spawn_agents`
AND SHALL NOT provide `bash`, `tmux`, `tmux_run`, or any tool that can execute arbitrary unsandboxed commands

WHILE sandbox is available
THE SYSTEM SHALL provide top-level planning/read-only conversations with read-only/planning tools, scoped task-proposal `patch`, `propose_task`, browser tools, parent coordination tools including `spawn_agents`, and sandboxed `bash`
AND SHALL NOT provide `tmux` or `tmux_run`

**Rationale:** Capabilities are a property of the running environment, not the application. Sandbox capability gates bash, not delegation. Planning/read-only conversations and their sub-agents can still investigate locally without write authority when the host can enforce network blocking and unrelated-process signal isolation; otherwise withholding bash preserves that promise structurally. Re-checking on startup keeps the tool set aligned with the current host.

---

### REQ-BASH-001: Command Execution

WHEN agent calls `bash(cmd=<command>, ...)`
THE SYSTEM SHALL execute the command via `bash -c` in the conversation's working
directory
AND capture combined stdout/stderr into a per-handle ring buffer (REQ-BASH-004)

WHEN the command exits, terminates by signal, or is killed by Phoenix
THE SYSTEM SHALL record exit_code (or signal information) and duration_ms

**Rationale:** The execution mechanism is unchanged from prior revisions — child
process via `tokio::process::Command`, group leader for clean cleanup. What
changes is what happens around it: output goes to a structured ring buffer, not
a single string return; exit observation is separate from "the agent's call
returned."

---

### REQ-BASH-017: Post-launch Identity and Registration Settlement

WHEN preparing a new Bash launch on supported Linux or Darwin hosts
THE SYSTEM SHALL withhold the user command and its environment from execution until the owned launch process has one captured birth identity, a registered handle, and caller-independent waiter/output custody
AND SHALL preserve that process identity across execution of Direct or Explore commands, applying the existing Explore sandbox before the command runs
AND SHALL count a registered gated handle only once against capacity while retaining its pending custody lease until release or abort.

WHEN releasing a registered launch fails or times out
THE SYSTEM SHALL return `error: "launch_release_unknown"` with the retained controllable handle and explicit may-have-executed/no-automatic-retry guidance
AND SHALL retain sticky scope uncertainty and settle the pending custody lease without removing the registered handle or claiming the command did not execute.

THE SYSTEM SHALL NOT treat preventive launch gating, a successful later launch, or an application restart as reconciliation of historical unverified descendants
AND SHALL NOT clear an existing uncertainty fence through these launch paths.

WHEN OS process creation fails before a child is returned
THE SYSTEM SHALL return `error: "spawn_failed"` and release spawn admission.

WHEN process creation succeeds but the birth identity is unavailable or handle registration fails
THE SYSTEM SHALL NOT report `spawn_failed`, replay the command, fabricate a birth identity, adopt a later PID observation, or signal an unknown process group
AND SHALL establish caller-cancellation-independent custody of the owned child before awaiting registration or settlement.

WHEN the owned child has a cached terminal status
THE SYSTEM SHALL preserve its exit or signal information and captured output without requiring a controllable handle.

WHILE an unregistered child is not terminal
THE SYSTEM SHALL capture stdout/stderr into the byte-bounded ring during a bounded natural-exit grace period
AND SHALL, after that grace, attempt termination only through the still-owned direct child API and bound the subsequent reap wait
AND SHALL NOT interpret the caller's `wait_seconds` as this failure-path termination policy.

WHEN direct-child terminal status is verified
THE SYSTEM SHALL return `status: "unregistered_exited"` or `"unregistered_killed"` with exit/signal information, duration, label and ring window
AND SHALL allow a bounded descendant-pipe drain only after direct-child termination.

WHEN bounded direct-child settlement cannot verify termination
THE SYSTEM SHALL return an error with `status: "outcome_unknown"` and `error: "launch_outcome_unknown"`
AND SHALL state that side effects may have occurred, execution may continue, and automatic retry is prohibited
AND SHALL omit handle, PID, process-group identity and fabricated exit information
AND SHALL mark output capture incomplete when closing readers at the settlement deadline.

WHEN any launch remains unregistered
THE SYSTEM SHALL report `launch_error: "identity_unavailable"` or `"registration_failed"`, `descendants: "unverified"`, and `output_complete`
AND SHALL set `output_complete: false` if reader capture is interrupted or any captured lines are evicted from the ring
AND SHALL release pending admission after bounded settlement even on caller cancellation
AND SHALL retain a process-local uncertainty record that fences subsequent spawns and causes teardown, including same-scope-inheritor cleanup, to report unverified shutdown rather than hang or claim resource absence
AND SHALL delegate any unreaped direct child to the runtime's child reaper without inferring signal authority from a numeric PID
AND SHALL preserve sandbox scratch because unverified descendants may still use it.

WHEN these responses are displayed
THE SYSTEM SHALL preserve output and the no-handle, descendant-uncertainty and incomplete-capture facts in full, compact and search projections.

---

### REQ-BASH-018: Filesystem-Free Coordinator Child Controller Retirement

WHEN a run of a filesystem-free inline child of the Global Coordinator terminates by result, error, cancellation, or timeout
THE SYSTEM SHALL atomically close that run's ephemeral Bash-controller admission gate before selecting its handles for cleanup
AND SHALL reject later Bash launches from that controller before process creation, including launches targeting another WorkScope or using a recreated runtime for the same child run
AND SHALL retain the closed controller gate for the remaining Phoenix process lifetime
AND SHALL give a newly admitted continuation run on the same child transcript a distinct controller.

THE SYSTEM SHALL admit each such Bash launch under both the selected WorkScope's existing admission gate and the exact child run's controller gate
AND SHALL retain controller launch custody until registration and gated command-payload release finish, or bounded unregistered settlement finishes under REQ-BASH-017
AND SHALL wait for that admitted custody before selecting the controller's registered handles for cleanup.

WHEN retiring the controller
THE SYSTEM SHALL start or join one cancellation-resistant, idempotent cleanup operation for that exact child run
AND SHALL attempt SIGKILL only through retained incarnation-bound authority for that controller's registered live handles, across their selected WorkScopes
AND SHALL use the existing Bash launch-settlement bounds and one `SHUTDOWN_KILL_GRACE_SECONDS` budget for registered-handle snapshot, signal attempts, and available exit observation, without resetting the budget for joiners or individual handles
AND SHALL preserve cleanup custody if a requesting future or child runtime is cancelled
AND SHALL provide a parent-cancellation backstop that starts or joins the same operation.

BEFORE delivering or parent-accepting that run's terminal outcome, including durable-result reconciliation
THE SYSTEM SHALL join the controller cleanup operation through its bounded observation
AND SHALL permit parent fan-in to proceed after an incomplete cleanup observation without reporting resource absence or successful cleanup
AND SHALL log signaling errors, unsupported signaling, launch uncertainty, and deadline-incomplete work.

THE SYSTEM SHALL retain each registered handle under its selected WorkScope through normal waiter-driven terminalization and tombstone retention, including when signaling fails
AND SHALL preserve owning WorkScope inventory, inspection, lifecycle broadcasts, health attribution, live-handle cap, and existing owner-admission rules
AND SHALL NOT remove an owning WorkScope's handle table, close its admission gate, transfer handle control to the Coordinator, or affect handles controlled by another run or the Coordinator through this controller retirement
AND SHALL preserve ordinary filesystem-backed Work-child Bash lifecycle behavior.

THE SYSTEM SHALL NOT infer complete descendant absence or process-group reaping from successful signaling or leader exit
AND SHALL NOT infer signal authority from a raw PID, process-group ID, cwd, or historical handle identifier
AND SHALL NOT persist controller gates or cleanup authority across Phoenix restart.

**Rationale:** Explicit WorkScope targeting separates resource ownership from the inline child run that controls a handle. Closing and draining the controller before cleanup prevents a late admitted launch from escaping that run's terminal boundary while retaining observable evidence when bounded cleanup cannot verify exit.

---

### REQ-BASH-002: Wait Semantics

WHEN agent calls `bash(op="run", cmd=<command>, wait_seconds=N)`
THE SYSTEM SHALL block up to N seconds for the command to exit

WHEN the command exits within N seconds
THE SYSTEM SHALL return `status: "exited"` with `exit_code`, `duration_ms`, and
the ring buffer contents (subject to the peek shape, REQ-BASH-004)

WHEN N seconds elapse before the command exits
THE SYSTEM SHALL return `status: "still_running"` with `handle`, `waited_ms`,
`end_offset`, and a tail of the ring buffer
AND keep the process running, accepting subsequent peek/wait/kill operations on
the handle

WHEN agent calls bash with `op="run"` and `wait_seconds=0`
THE SYSTEM SHALL spawn the process and return immediately with `status:
"still_running"` and a handle, without waiting for any output

WHEN `wait_seconds` is omitted
THE SYSTEM SHALL apply a default of 30 seconds

WHEN `wait_seconds` exceeds `MAX_WAIT_SECONDS` (default 900)
THE SYSTEM SHALL reject the call with `error: "wait_seconds_out_of_range"`
AND state the bound in the error

WHEN agent supplies `label=<string>` on the run call
THE SYSTEM SHALL normalize the label according to the `MAX_LABEL_LENGTH`
contract and attach that normalized label to the handle
AND echo the normalized label on every response that carries the handle
(`still_running`, `exited`, `tombstoned`, `kill_pending_kernel`) and on each
entry of the `live_handles[]` array in the `handle_cap_reached` error response

THE model-visible result of a `run` call (`exited`, `killed`, `unregistered_*`,
`outcome_unknown`, or `still_running` returned by that call) SHALL NOT repeat
the command, which the agent's own call already carries
AND every `peek`, `wait`, and `kill` response SHALL include the handle's `cmd`
AND the typed UI display of every response SHALL include `cmd`

THE tool description SHALL state explicitly that `wait_seconds` is **NOT** a
process-kill timeout: the process is **never** killed when `wait_seconds`
elapses; it keeps running and the agent receives a handle. This negation is
load-bearing — language models trained on POSIX `timeout(1)` and similar APIs
default to the kill-on-timeout intuition; affirmative descriptions get
pattern-matched into that prior, and explicit negations override it.

THE tool description SHALL similarly state explicitly that `op="run"` does
**NOT** detach: when the command finishes within `wait_seconds`, the agent
receives a normal synchronous result. The handle is minted only when
`wait_seconds` elapses first. This negation overrides the `fork(2)` /
fire-and-forget prior that the previous name `spawn` invoked; without it,
models treat `run` as if it always backgrounded.

**Rationale:** The renamed parameter (`wait_seconds`, replacing `timeout`)
removes the "kill" connotation that the old name carried. The hard distinction
between `status: "exited"` and `status: "still_running"` makes the
"timed-out-but-process-still-running" case unmistakable to the agent — pit of
success on the read side. The `MAX_WAIT_SECONDS` cap exists so the agent cannot
inadvertently park a request for hours: long-running operations should yield a
handle and resume via `wait` calls. The explicit-negation rules in the tool
description were added cumulatively across revisions: the rename of `timeout`
→ `wait_seconds` was insufficient signal alone (revision 2 added the
load-bearing "NOT a timeout" wording), and the rename of `op=spawn` →
`op=run` similarly required an explicit "does NOT detach" line (revision 3)
because the new name still co-exists with the fire-and-forget prior in
training data.

The optional `label` field exists because agents juggling concurrent
handles cannot otherwise distinguish them across responses: `b-3` and
`b-4` are opaque, while `"dev-server"` and `"test-runner"` are not.
Labels surface in the cap-reached error so the agent has the information
it needs to choose which handle to retire.

---

### REQ-BASH-016: Coordinator Live-Handle Surface

WHEN the Global Coordinator launches a Bash handle in the live Phoenix process
THE SYSTEM SHALL retain the validated spawn working directory as immutable handle metadata
AND SHALL expose that handle to the Coordinator UI only while its process-local registry state is live

THE Coordinator live-handle surface SHALL include the exact handle identifier, command, optional label, validated spawn working directory, and start time
AND SHALL NOT reconstruct handles from persisted messages, process identifiers, process groups, working directories, or a previous Phoenix process epoch

WHEN the Coordinator requests stop for an exact listed handle
THE SYSTEM SHALL verify Coordinator controller scope and current live state before sending one TERM signal to the process group
AND SHALL leave final output draining and terminal-state transition to the existing handle lifecycle owner

WHEN Phoenix restarts
THE Coordinator live-handle surface SHALL be empty until the new process launches Coordinator-owned handles

---

### REQ-BASH-003: Handle Operations (Peek, Wait, Kill)

WHEN agent calls `bash(peek=<handle>, ...)`
THE SYSTEM SHALL return the current state of the handle, including:
- `status`:
  - `"running"` — process is alive, no kill signal sent
  - `"still_running"` — used only on run/wait responses when the
    wait window elapsed; not a peek response
  - `"kill_pending_kernel"` — Phoenix sent a kill signal but the
    response timer expired before exit (D-state hang). The process is
    still alive.
  - `"tombstoned"` — process has finished; the response is served from
    a tombstone record. Carries `final_cause` and (when applicable)
    `exit_code` and `signal_number`.
- `final_cause` (only when `status = "tombstoned"`): `"exited"` |
  `"killed"`. Tells the agent how the handle reached its terminal state.
- `exit_code` (when status is `tombstoned` and `final_cause = "exited"`,
  or when an exit code is otherwise available; null when the process
  was killed by signal with no status code)
- `signal_number` (optional; when status is `tombstoned` and a signal
  is known to have terminated the process — either Phoenix-sent or
  external such as oom-killer): the signal number for log readability
- ring buffer contents per the offset/lines parameters (REQ-BASH-004)

WHEN agent calls `bash(wait=<handle>, wait_seconds=N)`
THE SYSTEM SHALL block up to N seconds for the handle's process to exit
AND return the same response shape as REQ-BASH-002 (`status: "exited"` on
completion, `status: "still_running"` on re-timeout)
AND on re-timeout, return the *same* handle (not a new one)

WHEN agent calls `bash(kill=<handle>, signal=<TERM|KILL>)`
THE SYSTEM SHALL send the specified signal (default `TERM`) to the process group
AND wait up to `KILL_RESPONSE_TIMEOUT_SECONDS` (default 30) for the process to
exit
AND return the response shape with the final state and `signal_sent`

WHEN the process does not exit within `KILL_RESPONSE_TIMEOUT_SECONDS` after the
signal is sent (typical cause: `D`-state on a frozen mount or kernel-level
uninterruptible sleep)
THE SYSTEM SHALL return `status: "kill_pending_kernel"` with `signal_sent`,
`waited_ms`, and the ring buffer tail
AND leave the kill task in the registry so a subsequent kill / wait / peek can
observe the eventual exit

WHEN agent calls `kill` with `signal=TERM` and the process is one the agent
expects to require graceful shutdown (e.g., a database with WAL flush)
AND TERM does not take effect within the agent's chosen response window
THE agent SHALL call `kill` again with `signal=KILL` to escalate explicitly

WHEN agent calls peek/wait/kill on a handle that does not exist in the live
table or in the in-memory tombstone store
THE SYSTEM SHALL return `error: "handle_not_found"`

THE SYSTEM SHALL NOT auto-escalate from TERM to KILL. A kill call sends exactly
the requested signal once. Agents that want escalation must request it
explicitly with a second call.

**Rationale:** Three operations cover the lifecycle of a backgrounded handle.
Auto-escalation TERM → KILL was removed in revision 2: a model trained on POSIX
sends `signal: TERM` because it specifically wants the process to clean up
gracefully (flush logs, close DB connections, write final state); silently
upgrading to KILL after a fixed grace period defeats the agent's intent and
routinely corrupts services with legitimately long shutdown paths (Postgres,
Elasticsearch, anything with a WAL flush). The agent already has the primitives
to escalate explicitly; making it explicit keeps the agent in control.

The `kill_pending_kernel` status covers the kernel-uninterruptible-sleep case
(SIGKILL is uncatchable but does not guarantee exit when the process is in
`D`-state on a frozen mount). The kill response returns rather than hanging
forever; subsequent calls can observe the eventual transition.

Returning the same handle on `wait` re-timeout (rather than minting a new one)
is the pit-of-success choice: the agent never accumulates handles across
re-waits.

---

### REQ-BASH-004: Ring Buffer and Read Semantics

WHEN a handle's process produces output on stdout or stderr
THE SYSTEM SHALL append the bytes to a per-handle ring buffer bounded by
`RING_BUFFER_BYTES` (default 4 MB)
AND split incoming bytes on newline boundaries to assign each complete line a
monotonically increasing offset (line 0, 1, 2, ... since spawn)

WHEN inserting a complete line exceeds either `RING_BUFFER_BYTES` in retained
complete-line content bytes or `RING_BUFFER_BYTES` in retained line count
THE SYSTEM SHALL evict the oldest lines until both bounds are satisfied,
retaining at least the newest line even when it alone exceeds the byte cap
AND advance `start_offset` to the offset of the oldest still-retained line
AND apply the line-count bound to empty lines without changing content-byte accounting

THE SYSTEM SHALL track a monotonic count of total bytes the process has
written — incremented on every append, inclusive of bytes currently held as
an un-newlined trailing partial, and never decremented by eviction. This
count is the reported output size (`output_bytes`), distinct from the
retained-byte count that drives eviction. It is defined in every state
(0 at spawn), surfaced on the observability inventory and process-inspection
wire as `output_bytes`, and persisted into the tombstone so a terminal handle
reports the same total a final live read would have.

WHEN incoming bytes have no trailing newline
THE SYSTEM SHALL hold them as a partial line bounded by `MAX_PARTIAL_BYTES`
(default 64 KiB): when an append would grow the partial past that bound, the
partial is flushed immediately as a complete line (receiving the next
monotonic offset) so a process that never emits a newline cannot grow the
partial without bound

WHEN a handle's reader idles with a non-empty partial line for
`PARTIAL_IDLE_FLUSH_SECONDS` (default 10)
THE SYSTEM SHALL flush the partial as a complete line so output a process
emitted without a trailing newline and then stopped producing becomes
visible to `since`/`lines` reads (which return complete lines only) rather
than staying invisible until EOF

THE read window returned on a live peek/wait/run response SHALL carry the
current trailing partial line (lossy UTF-8) as a `partial` field, structurally
distinct from the complete `lines`. A tombstone read carries no `partial`
(the partial was flushed to a complete line on EOF before demotion).

WHEN agent supplies `peek=<handle>` with `lines=N`
THE SYSTEM SHALL return the last N lines of the ring buffer (or all lines if
fewer than N exist)

WHEN agent supplies `peek=<handle>` with `since=K`
THE SYSTEM SHALL return lines with offset in the range [max(K, start_offset),
end_offset)

WHEN agent supplies `peek=<handle>` with both `lines` and `since`
THE SYSTEM SHALL reject the call with `error:
"peek_args_mutually_exclusive"`

WHEN agent supplies `peek=<handle>` with no read modifiers
THE SYSTEM SHALL return the last `DEFAULT_PEEK_LINES` (default 200) lines

WHEN any read returns and `K` was older than `start_offset` (incremental mode)
or eviction occurred since the agent's prior peek (tail mode)
THE SYSTEM SHALL set `truncated_before: true` in the response
AND otherwise set it to `false`

EVERY peek/wait/run response SHALL include `start_offset`, `end_offset`, and
`truncated_before` for the lines returned

THE model-visible response SHALL list the returned complete lines as an array
of line texts in offset order, so the line at index `i` has offset
`start_offset + i`
AND the typed UI display SHALL keep each line's `offset` and `bytes`

WHEN bash is the active in-flight tool operation for a conversation turn
THE SYSTEM SHALL make a typed, ephemeral projection of the same bounded ring-buffer state available to the conversation UI, keyed by the active `tool_use_id`
AND SHALL include enough information for the UI to render the current operation identity, lifecycle status, elapsed time or final duration when known, complete lines, the trailing partial line when present, and whether the bounded tail truncated older output

THE SYSTEM SHALL keep that live-output projection bounded and ordered on the live conversation stream
AND SHALL NOT let replaceable progress snapshots consume reconnect replay capacity reserved for lifecycle-critical events
AND SHALL reject stale or out-of-order live updates by the conversation SSE sequence
AND SHALL clear the ephemeral projection atomically when the authoritative terminal tool result for that `tool_use_id` is applied, or when the active turn is abandoned

THE SYSTEM SHALL NOT persist incremental bash progress into durable conversation message JSON
AND SHALL treat the live bash ring buffer as the authoritative source while the process is live, with the normal persisted tool result becoming authoritative after terminal handoff

**Rationale:** The ring buffer already exists for handle inspection; the conversation transcript needs the same live facts during the blocking window of a `run` or `wait` call so inline tool cards are not forced to guess or wait for terminal completion. Making the projection typed, bounded, live-ordered, and ephemeral preserves one durable source of truth per phase rather than inventing a second persisted copy of incremental output. Treating progress as replaceable live state also prevents noisy output from evicting lifecycle events required for reconnect reconstruction.

**Rationale:** Caller-controlled offsets keep the server stateless on read
cursors — a dropped network response, a re-asking agent, or a UI peeker do not
race each other. `truncated_before` makes information loss explicit rather than
silent: the agent can detect when content fell out of the window and decide how
to respond.

The reported output size is a monotonic total of bytes written, not the
retained-line byte count. These are two different values doing two different
jobs: the retained count bounds memory (it falls as lines evict), while the
output total answers "how much has this process produced" (it only rises). A
single field cannot honestly serve both — a no-newline emitter would report
0 forever under a retained-line count, and a heavily-evicted ring would
under-report. The total is partial-inclusive so output a process is mid-way
through emitting still counts, and it is persisted into the tombstone so the
count survives the live-to-terminal transition rather than vanishing.

The partial line is bounded structurally (`MAX_PARTIAL_BYTES`) rather than by
convention: the eviction cap governs complete lines only, so without a partial
bound a process that never emits `\n` is an unbounded memory leak. The idle
flush (`PARTIAL_IDLE_FLUSH_SECONDS`) exists because `since`/`lines` reads
return complete lines only — a prompt or progress fragment emitted without a
newline would otherwise be invisible to the agent until the process exits. The
read window exposes the partial as a field distinct from `lines` so a consumer
that wants the in-progress line (the process inspector) can render it while the
LLM peek, which reasons over complete lines, can ignore it; folding it into
`lines` would give it a fake offset and blur "complete" against "in progress."

---

### REQ-BASH-005: Live Handle Cap

WHEN agent calls `bash(cmd=<command>, ...)` AND the work scope has
`LIVE_HANDLE_CAP` (default 8) live handles (status `running`)
THE SYSTEM SHALL reject the call with:
- `error: "handle_cap_reached"`
- `cap`: the configured value
- `live_handles`: list of `{ handle, cmd, age_seconds, status }` for each live
  handle in the work scope
- `hint`: text directing the agent to kill or wait on a handle, or use the
  `tmux` tool for long-runners

WHEN a handle transitions out of `running` (exit, kill, signal)
THE SYSTEM SHALL decrement the live count
AND a subsequent run in the same work scope MAY succeed if it brings the
live count under the cap

**Rationale:** A hard refusal is the pit-of-success failure mode. LRU eviction
silently kills the very handle the agent was about to peek; soft warnings
permit unbounded accumulation. Refusing with an actionable list of live
handles tells the agent exactly what to do.

---

### REQ-BASH-006: Tombstones and Process Exit

WHEN a handle's process exits (any cause: success, non-zero, signal)
THE SYSTEM SHALL demote the live ring to an *in-memory tombstone* record
containing:
- `handle_id`, `cmd`
- `exit_code` (when the kernel returned a status code; null when killed
  by signal with no code)
- `signal_number` (optional; when a signal terminated the process, this
  is the signal number — derived from `ExitStatus::signal()` when
  `WIFSIGNALED`, or from `(exit_code - 128)` when `bash -c` reports a
  conventional 128+signum exit code)
- `duration_ms`, `exited_at`
- `final_tail`: the last `TOMBSTONE_TAIL_LINES` (default 2000) lines
- `final_cause`: `"exited"` | `"killed"`
AND release the live ring buffer memory
AND set the persisted handle status to `exited` (kernel returned an
exit code) or `killed` (process terminated by signal — whether
Phoenix-sent or external such as oom-killer)

WHEN agent calls `peek` or `wait` on a tombstoned handle
THE SYSTEM SHALL serve the response with `status: "tombstoned"` and the
`final_cause` field carrying the underlying terminal cause
AND return `final_tail` per the same read modifiers as the live ring
(REQ-BASH-004), limited to the tombstoned lines

WHEN agent calls `kill` on a handle that is already terminal
THE SYSTEM SHALL respond with the same `status: "tombstoned"` shape as
peek/wait — no `already_terminal` flag is needed because the
`tombstoned` status conveys it

WHEN a sub-agent ends or a conversation completes Close AND no surviving conversation
inherits its `WorkScope`
THE SYSTEM SHALL kill any of that `WorkScope`'s processes whose handles are
still `running`
AND remove all tombstone records for that `WorkScope`

WHEN a sub-agent ends AND another live conversation holds the same
`WorkScope`
THE SYSTEM SHALL preserve that `WorkScope`'s handles and tombstones for the
surviving owner, except Restricted handles the ending sub-agent created
(REQ-BASH-WS-002)

WHEN Phoenix shuts down (gracefully or via crash)
THE SYSTEM SHALL kill all live processes via the reaper machinery
(REQ-BASH-007)
AND make no attempt to persist tombstones across the restart

THE in-memory tombstone store SHALL NOT be backed by SQLite. Tombstones live
only as long as the Phoenix process. A subsequent agent peek on a handle that
predates the current Phoenix process returns `handle_not_found` — the agent
re-runs, or the agent should have used the `tmux` tool if it needed
persistence across restart.

**Rationale:** Demoting the ring to a final-tail tombstone bounds memory while
preserving "any handle the agent was given remains peekable for the lifetime
of the Phoenix process." Tombstones are kilobytes; live rings are megabytes.
Within a Phoenix lifetime a tombstone is lost only to cleanup of a scope nothing owns,
or with the Restricted handles of the sub-agent that created them.

The "no SQLite shadow store" decision was made in revision 2: the structured
`lost_in_restart` response that v1 originally proposed was not worth the
complexity (a 7-column table per handle, reconciliation logic at startup, and
unbounded growth across restarts because the live-handle cap doesn't apply to
tombstones). Bare `handle_not_found` is exactly what agents already handle
gracefully.

The persisted status variants (`exited`, `killed`, `kill_pending_kernel`)
plus the response-shape `tombstoned` cover the cases the prior draft
spread across five values. The earlier `signaled` status was dropped:
under `bash -c "<user_cmd>"` the bash wrapper exits normally with code
128+signum when the user_cmd is signal-killed, so `Child::wait()`'s
`ExitStatus::signal()` returned None and `signaled` never fired for
its documented case (oom-killer killing the user code). Signal
information is preserved on the `killed` state via the optional
`signal_number` field. D-state hangs after kill remain explicitly
modelled as `kill_pending_kernel` because the kill response cannot
wait forever.

---

### REQ-BASH-007: Child Process Reaper

WHEN Phoenix starts up
THE SYSTEM SHALL call `prctl(PR_SET_CHILD_SUBREAPER, 1)` (Linux 3.4+) at the
process level so that any descendant whose parent dies before reaping it is
reparented to Phoenix rather than init
AND log a warning at startup if the call is unavailable on the host platform

WHEN a bash handle spawns a child
THE SYSTEM SHALL set the child as a process group leader via `pre_exec(setpgid(0, 0))`
AND the kill path SHALL signal the entire process group via `kill(-pgid, signal)`
to catch immediate descendants

WHEN Phoenix is shutting down (graceful or abnormal-but-handler-runnable)
THE SYSTEM SHALL snapshot registered live handles and attempt `SIGKILL` through each handle's incarnation-bound signaling API, without holding registry locks during signaling
AND SHALL use one global deadline, bounded by `SHUTDOWN_KILL_GRACE_SECONDS` (default 2), for registry snapshot, signal attempts, and available handle-exit observation
AND SHALL report signaling errors, unsupported platforms, and deadline-incomplete work without claiming that a successful signal or leader exit proves descendant absence or complete process-group reaping
AND SHALL NOT fall back to signaling a raw numeric PID or process-group ID

THE SYSTEM SHALL NOT rely on parent-death cascades (SIGHUP-on-parent-exit) for
child cleanup. SIGHUP delivers on controlling-terminal hangup, not on parent
process death; Phoenix is not a session leader for these children, so SIGHUP
cascade is not a reliable mechanism.

**Rationale:** This requirement was added in revision 2 after a UNIX
correctness review. The earlier draft assumed `setpgid(0,0)` + kernel SIGHUP
would cascade and clean up descendants when Phoenix died. That assumption is
wrong on Linux: SIGHUP is a TTY-hangup signal, not a parent-death signal, and
Phoenix is not a controlling-terminal session leader. Without
`PR_SET_CHILD_SUBREAPER`, double-forked daemons (`(cmd &) &`, `nohup`, programs
that call `setsid`) and any descendant that resets its own pgid will outlive
Phoenix and leak. With the subreaper bit set, escapees can reparent to Phoenix
rather than init. Shutdown performs only bounded, incarnation-bound signal
attempts for registered live handles; it cannot guarantee cleanup of unregistered
descendants, prove that signaled processes exited, or prove complete
process-group reaping. On platforms without an incarnation-bound signaling
primitive, shutdown fails closed and logs the unsupported capability rather
than using a raw process ID.

`SIGKILL` at shutdown rather than `SIGTERM` because Phoenix is exiting anyway —
no point waiting on graceful shutdown handlers when the parent is leaving.

---

### REQ-BASH-008: Error Reporting

WHEN a command exits with non-zero status
THE SYSTEM SHALL return `status: "exited"` with the non-zero `exit_code` and
ring buffer contents (this is NOT a tool error — it is a successful tool call
that reports a non-zero exit)

WHEN the tool itself fails (handle not found, cap reached, schema validation
failed, safety check rejected, system spawn error)
THE SYSTEM SHALL return a structured error with:
- `error`: stable string identifier (one of `handle_not_found`,
  `handle_cap_reached`, `wait_seconds_out_of_range`,
  `peek_args_mutually_exclusive`, `command_safety_rejected`,
  `spawn_failed`, `mutually_exclusive_modes`)
- `error_message`: human-readable description suitable for the LLM
- additional structured fields specific to the error (e.g., `live_handles`
  for cap, `reason` for safety rejection, `conflicting_args` for
  mutually-exclusive cases)

THE SYSTEM SHALL distinguish "command produced an error exit code" from "tool
call could not complete" — the former is a normal tool result with status
"exited"; the latter uses the structured error envelope.

WHEN agent calls `bash(peek=<handle>)` on a handle that predates the
current Phoenix process (typical case: Phoenix restarted between spawn
and peek)
THE SYSTEM SHALL return `error: "handle_not_found"` with a hint
field directing the agent to use the `tmux` tool for processes that
should survive Phoenix restart

**Rationale:** Two distinct concepts that must not be confused: command-level
failure (the command ran and exited non-zero — useful information for the
agent) versus tool-level failure (the call could not be processed). Stable
error identifiers let agents and the eventual error-recovery surfaces match on
codes rather than parsing prose.

The dual-pass case where the agent supplies both the deprecated `mode`
and the canonical `wait_seconds` on the same call (REQ-BASH-010) is
folded into `mutually_exclusive_modes` with structured `conflicting_args`
and `recommended_action` fields, rather than carrying its own error code.
The agent's recovery (drop one of the conflicting args) is the same
shape as the operation-key conflict, so a single stable id with
structured details keeps the surface tight.

The `handle_not_found`-with-tmux-hint pattern keeps the two-tier
persistence model visible to the agent at exactly the moment confusion
is most likely (a previously-known handle is suddenly absent).

---

### REQ-BASH-009: No TTY Attached

WHEN bash tool spawns a command
THE SYSTEM SHALL run the command without a TTY
AND set stdin to `null`
AND establish the child as a process group leader (REQ-BASH-007) for clean
kill on the whole group

THE SYSTEM SHALL describe in its tool documentation that interactive programs,
TTY-detecting programs (e.g., ones that change behavior under `isatty(stdout)`),
and programs that need to be sent input belong on the `tmux` tool, not bash.

**Rationale:** The tool contract is "non-interactive shell command, captured
output." Pit of success for the agent: the description points clearly at the
correct tool for the case bash cannot serve, removing the temptation to try
to coerce bash into doing something it cannot.

---

### REQ-BASH-010: Tool Schema and Mutual Exclusion

THE SYSTEM SHALL provide the bash tool schema with these properties:

- `op` (required enum: `run` | `peek` | `wait` | `kill`): operation
  discriminator. The single source of truth for which operation to dispatch.
- `cmd` (optional string): shell command to execute. Required when `op=run`.
- `handle` (optional string): handle id. Required when `op=peek|wait|kill`.
- `label` (optional string): human-readable annotation for the spawned
  handle. Used with `op=run`. Echoed on every response that carries the
  handle (`still_running`, `exited`, `tombstoned`, `kill_pending_kernel`)
  and on each entry of `live_handles[]` in `handle_cap_reached`. Callers are
  guided to keep labels within `MAX_LABEL_LENGTH` (default 64). Longer labels
  are shortened at the tool boundary to 64 Unicode scalar values while
  preserving a recognizable prefix and suffix; command execution and operation
  identity are unchanged. The provider-facing schema does not pre-reject them.
- `wait_seconds` (optional integer, default 30): time to block for the
  foreground answer. Range [0, MAX_WAIT_SECONDS]. Used with `op=run` and
  `op=wait`.
- `signal` (optional enum: `TERM` | `KILL`, default `TERM`): used with
  `op=kill`.
- `lines` (optional integer, minimum 1): tail-mode read window — return the
  last N lines. Mutually exclusive with `since`.
- `since` (optional integer, minimum 1): incremental-mode read window —
  return lines after offset K. Mutually exclusive with `lines`.

THE SYSTEM SHALL determine the operation strictly from `op`. WHEN `op` is
absent, malformed, or carries a value outside the advertised enum, THE
SYSTEM SHALL reject the call with `error: "mutually_exclusive_modes"` and
a `recommended_action` directing the agent to set `op` to one of the
advertised operations.

THE SYSTEM SHALL deserialise the input with `deny_unknown_fields`. Top-
level keys outside the advertised schema (notably the retired affordances:
`mode`, `command` as an alias for `cmd`, and bare `peek` / `wait` / `kill`
as legacy operation keys) SHALL surface as a structured parse error rather
than being silently absorbed.

THE SYSTEM SHALL apply two narrow tolerances against current GPT models'
default-fill behaviour on the *current* schema:
- `since=0` SHALL be treated as absent. `0` is below the advertised
  `minimum: 1`; current OpenAI Responses-API models still emit it as a
  default-fill on optional integers. Treating it as absent routes through
  the default `lines` window. The parser SHALL emit a `tracing::debug!`
  line naming the dropped value so the tolerance is auditable in logs.
- WHEN both `lines` and `since` are supplied, the parser SHALL prefer
  `lines` and silently drop `since`. Models on structured-output APIs
  default-fill optional integers with their schema minimums (`lines=1`,
  `since=1`); for short command output, `since=1` returns nothing while
  `lines=200` (the request default) returns the actual tail. The drop
  SHALL emit a `tracing::debug!` line.

For WorkScope-targeted Coordinator Bash, THE SYSTEM SHALL advertise a
closed `request` envelope with a closed variant for each `op`. The
`run` variant SHALL require `cmd` and `work_scope_id`. The handle
variants SHALL require `handle` and exclude the run target. Optional
arguments SHALL be nullable in the published schema.

THE SYSTEM SHALL include the conversation's working directory in the tool
description, as the prior revision did. The description SHALL lead with a
compact cookbook block (foreground / background / inspect / wait) so the
`wait_seconds=0` "give me a handle now" affordance is discoverable.

**Rationale:** This requirement passed through three revisions. The
original four-sibling shape (`cmd`, `peek`, `wait`, `kill` as parallel
optional strings, runtime mutex) collapsed under OpenAI Responses-API
default-fill of optional strings. Revision 2 introduced the `op`
discriminator and a long list of tolerances (legacy four-sibling
inference, empty-string-as-absent on the legacy keys, `mode` parameter
shim, `command` alias for `cmd`) defending in-flight conversation
history. Revision 3 (this one) retired the in-flight-history tolerances:
LLMs see the current tool definition each turn and conform to the current
schema, so pre-discriminator history is inert text from the model's
perspective. Maintaining those tolerances costs code, tests, and prose
for protection that real call paths don't need; deleting them is a
structural simplification.

The two surviving tolerances (`since=0`-as-absent and `lines+since`
collision resolution) are different in kind: they defend against active
GPT default-fill on the *current* schema, where the model emits values
below the advertised minimums. `tracing::debug!` makes both visible in
logs.

The `op=spawn` rename to `op=run` happened because `spawn` carries a
`fork(2)` / fire-and-forget prior in the model's training data: the
operation is in fact a run-and-optionally-yield-a-handle. "Run" matches
the agent's mental model. The same kind of fix as the prior
`timeout` → `wait_seconds` rename. No legacy alias is kept; `op="spawn"`
is a parse error like any unknown enum value.

The `label` field exists because agents juggling concurrent handles cannot
otherwise distinguish `b-3` from `b-4` without external bookkeeping. The
cap-reached error already shows `cmd` per handle; the label gives the
agent a stable annotation across all responses.

---

### REQ-BASH-010a: Terminal-State WorkScope Reconciliation Hook

WHEN a bash handle's wrapper process reaches a terminal lifecycle state
THE SYSTEM SHALL treat that lifecycle edge as a supported WorkScope reconciliation boundary for
  local Git observation owned by sibling specs

THE SYSTEM SHALL observe authoritative Git state after the process settles
AND SHALL NOT parse command strings, shell traces, or stdout as the correctness mechanism for
  branch observation

WHEN one bash command switches branches multiple times before exit
THE SYSTEM SHALL expose only the final settled Git state at that terminal lifecycle boundary
AND SHALL NOT promise intermediate branch-observation events inside one bash process

WHEN the tool call returns before the process finishes
THE eventual terminal lifecycle edge for that handle SHALL still trigger the same reconciliation
  path

**Rationale:** The bash tool already owns the most reliable cheap boundary Phoenix has for
observing worktree mutations made through agent shell commands: the process lifecycle edge. The
reconciliation contract belongs normatively here because follow-on multi-PR discovery depends on
bash delivering one settled post-command observation even for backgrounded handles. Using the
terminal edge avoids parsing shell intent and keeps observation anchored to authoritative Git
state.

---

### REQ-BASH-010b: Reconciliation Emits One Settled Observation Per Terminal Edge

WHEN multiple bash handles in the same WorkScope reach terminal state near the same time
THE SYSTEM SHALL deduplicate and serialize the sibling Git-reconciliation work per WorkScope so a
  slower older observation cannot overwrite newer active-selection inference

THE SYSTEM SHALL allow a slower older reconciliation result to persist durable historical facts
  that remain valid
AND SHALL prevent it from replacing newer authoritative settled-head inference for PR selection

WHEN a bash process never reaches terminal state
THE SYSTEM SHALL NOT claim that its transient branch changes were observed through the bash
  reconciliation path

**Rationale:** Multi-PR discovery needs a structural stale-result rule. Branch history and PR
association history are append-or-refresh facts, but active selection is recency-sensitive.
Deduplicated per-WorkScope reconciliation lets Phoenix keep valid history without letting an older
async refresh retarget PR-specific surfaces after a newer authoritative checkout.

---

### REQ-BASH-010c: Bash Reconciliation Is a Source, Not the Whole Observation Model

THE SYSTEM SHALL treat bash terminal-state reconciliation as one supported branch-observation
source
AND SHALL NOT claim that tmux, external terminals, IDE actions, or transient in-process branch
states are observed through this contract

THE SYSTEM SHALL permit recovery by later authoritative observation of a branch at a supported
reconciliation boundary

**Rationale:** This keeps the contract honest. Bash is the first implementation source, not a
promise of omniscient repository observation. Recovery through later settled observations is good
enough for stacked or sibling PR discovery without installing Git hooks or exposing raw branch-
registration tools.

---

### REQ-BASH-011: Command Safety Checks

WHEN a bash `run` command is dispatched
THE permission seam (specs/permissions/, deterministic deny layer) SHALL
parse the command using a shell syntax parser (`brush-parser`) and reject
dangerous patterns BEFORE the bash tool is invoked
AND the bash tool itself SHALL NOT re-check — enforcement is single-homed at
the seam.

THE bash dangerous-pattern catalog the seam's Layer 0 applies is:
- Blind git add: `git add -A`, `git add .`, `git add --all`, `git add *`
- Force push: `git push --force`, `git push -f` (allow `--force-with-lease`)
- Dangerous rm: `rm -rf` on `/`, `~`, `$HOME`, `.git`, `*`, `.*`

WHEN a pattern matches (in a simple command, a `sudo`-prefixed command, or any
pipeline/compound component)
THE seam SHALL reject with `error: "command_safety_rejected"` and a `reason`
describing the matched pattern
AND the command SHALL NOT execute (no handle is created, no tombstone written).

**Rationale:** Safety checks remain UX guardrails, not security boundaries.
Enforcement lives at the permission seam rather than inside the bash tool so
every tool — not just bash — passes one gate; the dangerous-pattern catalog is
bash-domain knowledge the seam's Layer 0 applies. The check covers the `run` op
only; peek/wait/kill operate on already-spawned handles. See specs/permissions/.

---

### REQ-BASH-012: `nono` Enforcement for Explore Mode

WHEN a top-level Explore conversation exposes `bash`
THE SYSTEM SHALL execute `op="run"` commands in a Phoenix-owned child process that
applies a `nono` OS sandbox before execing `bash -c`
AND SHALL NOT call `nono::Sandbox::apply()` in the long-running Phoenix server
process

THE Explore bash sandbox SHALL provide:
- broad filesystem read access matching Explore's existing read-only tool semantics
- read-only Git metadata access sufficient for linked worktree commands such as
  `git status`, `git log`, and `git blame`
- write access only to Phoenix-owned scratch and writable temp locations
  that do not overlap the worktree, resolved Git metadata, or Phoenix-owned
  runtime state; task proposal files are created through scoped
  `patch`/`propose_task`, not through sandboxed bash
- `HOME` is the user's real home directory, passed through unchanged; the nono
  sandbox blocks writes to it (only scratch and platform-temp are read-write),
  consistent with the broad-read model
- `PHOENIX_SANDBOX_SCRATCH` pointing at Phoenix-owned scratch
- platform-compatible temporary directory writes, exposed as `TMPDIR`; when the
  platform temp root would cover the worktree, resolved Git metadata, or
  Phoenix-owned runtime state, `TMPDIR` falls back to a Phoenix-owned scratch child
  so the temp grant cannot cover protected state. The scratch root itself is
  rejected when it overlaps protected repo/Git/Phoenix paths
- inherited `PATH` preservation
- blocked network access
- process isolation that prevents signaling unrelated host processes while permitting control of processes created inside the same sandbox
- a reduced environment that strips ambient SCM/OAuth, LLM-provider, and
  cloud/vendor credential variables

THE SYSTEM SHALL remove Phoenix-owned per-command scratch directories after
that sandboxed bash command reaches a terminal state

WHEN `nono` blocks an operation in Explore mode
THE SYSTEM SHALL return the kernel error (for example EACCES or EPERM) in the
ring buffer output as the command saw it
AND the tool description SHALL include a clear explanation of sandbox
constraints

WHEN the singleton Global Coordinator or its inline child exposes `bash`
THE SYSTEM SHALL reuse the existing write-capable Bash execution path without applying the Explore `nono` sandbox
AND SHALL require each `op="run"` call to provide an active persisted `WorkScope` ID
AND SHALL resolve and canonicalize that `WorkScope`'s execution directory server-side
AND SHALL reject the call without spawning a process when the `WorkScope` ID is missing, blank, stale, invalid, or resolves to no live owner
AND SHALL NOT assign the Coordinator a default cwd
AND SHALL NOT assign its inline children a default cwd or infer a Bash sandbox from their Explore spawn mode
AND SHALL store the process solely under the selected `WorkScope`
AND SHALL retain caller control as handle authorization metadata, using Coordinator continuation control for Coordinator calls and the child's own resource identity for inline child calls
AND SHALL keep background-command handles available to the authorized caller for manual `peek`, `wait`, and `kill`
AND SHALL keep Coordinator-controlled terminal events from triggering branch-observation reconciliation
AND SHALL include the process in the owning WorkScope's inventory, lifecycle broadcasts, inspection, health attribution, and teardown
AND SHALL preserve the same command, wait, label, output, process-count, handle-control, cancellation, teardown, and audit bounds as other Bash execution
AND SHALL use one globally unique opaque handle ID for tool operations, events, APIs, UI, logs, and inspection

WHEN conversation bash, including Work-subagent bash, is authorized with write capability
THE SYSTEM SHALL NOT apply the Explore read-only sandbox to bash
AND bash commands SHALL retain normal host filesystem write access
AND the attached `WorkScope` or chat-only working directory SHALL identify the execution environment without constituting a filesystem confinement boundary

**Rationale:** Explore bash is useful for local code investigation (`git log`,
`git blame`, `rg`, `cat`) only if the read-only promise is enforced below the
application layer. Explore is a read-only/network-blocked mode, not a
confidentiality boundary: existing Explore read tools can already read arbitrary
user-selected paths, so sandboxed bash follows the same broad-read model. Readable
credential files, Phoenix data files, procfs process environments, and other
ordinary readable filesystem content are part of that accepted read model; protecting
sensitive reads is a separate feature with its own threat model. The sandbox
constrains writes, network, unrelated-process signaling, and the ambient environment
it directly passes to the child process. `nono` is the sandbox abstraction; it
uses the platform's supported backend (Landlock on Linux, Seatbelt on macOS) and
reports support at startup.

---

### REQ-BASH-013: Fail-Closed Explore Bash Availability

WHEN `nono::Sandbox::support_info()` reports that no enforceable sandbox backend
with network-block and unrelated-process isolation support is available
THE SYSTEM SHALL detect this at startup
AND SHALL NOT expose `bash` in top-level Explore mode
AND SHALL continue to expose the singleton Global Coordinator's and its inline children's unsandboxed, explicitly WorkScope-targeted Bash path
AND SHALL continue to expose the remaining read-only/planning tools for those modes

WHEN degraded mode is active
THE SYSTEM SHALL still apply command safety checks (REQ-BASH-011) to modes that
expose bash
AND the absence of Explore bash SHALL NOT prevent write-capable or chat-only
conversation execution from functioning

**Rationale:** A tool-level read-only convention is not a security boundary. If
Phoenix cannot enforce the Explore bash policy at the OS boundary, Explore mode
fails closed by withholding bash rather than presenting a writable shell with an
advisory label.

---

### REQ-BASH-013a: WorkScope Authority Selects Bash Isolation

WHEN a conversation's attached `WorkScope` has Restricted authority
THE SYSTEM SHALL execute Bash through the Explore OS sandbox
AND SHALL isolate writes from source, task, Git metadata, build output, and user cache paths

WHEN the same `WorkScope` has Work authority
THE SYSTEM SHALL execute Bash without the Explore OS sandbox
AND SHALL permit repository-owned task, Git common-directory, build/codegen, and normal tool-cache writes subject to operating-system permissions and command safety checks

THE SYSTEM SHALL select Bash isolation from `WorkScope` authority rather than conversation mode provenance alone

### REQ-BASH-014: Stateless Tool with Per-WorkScope Handle Registry

WHEN bash tool is invoked
THE SYSTEM SHALL receive all execution context via a `ToolContext` parameter
AND derive working directory from `ToolContext.working_dir`
AND use `ToolContext.cancel` for cancellation handling
AND access the bash handle registry via `ctx.bash_handles()`, which SHALL
resolve the table for `ToolContext.work_scope` and return
`Result<Arc<RwLock<WorkScopeHandles>>, BashHandleError>` matching
the existing `ctx.browser()` accessor's `async + Result + Arc<RwLock<...>>`
shape

WHEN bash tool is constructed
THE SYSTEM SHALL NOT store per-WorkScope state on the tool itself
AND tool instance SHALL be reusable across conversations and work scopes

THE handle registry SHALL be keyed by `WorkScope`; calls in one work scope
cannot peek, wait, or kill handles owned by another work scope. Conversations
that resolve to the same `WorkScope` — a continuation chain on one worktree —
share a single handle table. A `handle_not_found` is the response if a handle
ID from one work scope is presented in another.

**Rationale:** The bash tool itself remains stateless — instance reusable,
context flows through `ToolContext`. The handle table is a shared service
(like the browser session manager), reached through the context, scoped to the
`WorkScope`. The accessor signature matches the `browser()` shape so all
`WorkScope`-keyed tool registries (browser, tmux, terminal, bash) share one
pattern (`async fn foo(&self) -> Result<Arc<RwLock<T>>, FooError>`); a
lifetime-bound `BashHandleScope<'_>` alternative does not compose with
`ToolContext: Clone`.

---

### REQ-BASH-WS-001: Handle Registry Keyed by WorkScope

THE handle registry SHALL key its per-scope handle tables by `WorkScope`, not
by conversation id — matching the terminal, browser, and tmux registries
(REQ-TERM-WS-001, REQ-BROWSER-WS-001).

THE registry SHALL fence new Bash spawn admission before tearing down a `WorkScope`
AND SHALL wait for already admitted spawn reservations to commit or abort before removing that WorkScope's handle table.

WHEN two conversations resolve to the same `WorkScope` (a continuation chain on
one worktree)
THE SYSTEM SHALL give them the same handle table, so a handle spawned before a
continuation boundary remains addressable for peek/wait/kill after it
AND count both conversations' live handles against the one per-`WorkScope`
`LIVE_HANDLE_CAP` (REQ-BASH-005)

WHEN a caller presents a globally unique handle ID
THE SYSTEM SHALL resolve its owning `WorkScope`
AND SHALL return `error: "handle_not_found"` unless the handle's controller metadata authorizes that caller

**Rationale:** A backgrounded process is a `WorkScope`-level resource, like the
tmux server and browser session that share its worktree. Conversation-keying
orphans a live process at every continuation boundary: the process keeps
running but becomes unaddressable from the continuation, so the agent sees the
runtime silently forget half its in-flight work. Keying by `WorkScope` makes
bash symmetric with the other three runtime resources and makes "the work scope
owns its processes" structural rather than conventional. The scope is identified
by one opaque persisted `work_scope_id`; runtime
registries, inventory, cleanup, and SSE routing all consume that same identity
rather than independently deriving keys from conversation ids or filesystem
paths. Continuations and Work-authority sub-agents that retain the same
persisted identity share one table, while a fresh identity is isolated even
when its environment happens to use the same path. Filesystem paths remain
scope-owned environment data, not resource identity.

---

### REQ-BASH-WS-002: Terminal Cleanup Preserves a Scope Still Owned by a Live Conversation

WHEN a sub-agent ends AND a non-terminal conversation OTHER THAN
the one ending resolves to the same `WorkScope` — whether a continuation
that inherits it, or a sibling such as a Work-mode sub-agent that shares its
parent's scope
THE SYSTEM SHALL kill and remove the Restricted (Explore) handles the ending
conversation created
AND SHALL NOT kill that `WorkScope`'s other running processes or drop their
tombstones — the surviving owner keeps them

WHEN a sub-agent ends AND no non-terminal conversation other than
the one ending resolves to its `WorkScope`
THE SYSTEM SHALL kill every running process in that `WorkScope`'s handle table
AND drop the `WorkScope`'s handles and tombstones

THE cascade SHALL receive the ending conversation's `WorkScope` and a
preservation signal that is true iff the scope is still owned, and SHALL skip
teardown when the signal is true, mirroring `cascade_terminal_on_delete` /
`cascade_browser_on_delete` (REQ-TERM-WS-002, REQ-BROWSER-WS-002).

THE preservation signal SHALL exclude the ending conversation when
enumerating live owners, so the decision does not depend on whether its terminal
state is already written.

A live owner is a conversation, RECORDED IN THE DATABASE, that is BOTH
non-terminal in state AND not `archived`. Liveness SHALL be determined from
the persisted conversation rows, NOT from the set of live runtime handles: a
conversation can be non-terminal in the DB yet hold no runtime handle (after a
server restart or runtime eviction), and such a conversation is still a live
owner. Enumerating only handles would let the cascade tear down a scope whose
surviving owner is a handle-less, non-terminal conversation — destroying its
shared worktree, branch, and processes. An archived conversation SHALL NOT
count as a live owner even while its state row still reads non-terminal:
archiving a chain archives its earlier members before the leaf's cleanup
cascade runs, so counting one as live would preserve the shared `WorkScope`
and leak its processes and tombstones.

**Rationale:** A continuation is not the only way a scope outlives one
conversation. A Work-mode sub-agent inherits its parent's `conv_mode` and so
resolves to the parent's `WorkScope`, but has no continuation. Preserving only
on a continuation SIGKILLs the still-open parent's processes (and tears down its
tmux server, terminal, and browser session, which share the call site) the
instant the sub-agent is deleted — an asymmetry the agent experiences as the
runtime randomly forgetting work. The correct signal is "is the scope still
owned by a live conversation other than this one," which a continuation
satisfies as one case among several.

---

### REQ-BASH-015: Display Command Simplification

WHEN bash tool result is displayed in the UI
THE SYSTEM SHALL simplify the command for display by removing boilerplate
prefixes
AND provide a `display` field alongside the original `cmd`

WHEN command contains `cd <path> && <rest>`
AND `<path>` matches the conversation's working directory
THE SYSTEM SHALL display only `<rest>` (strip the redundant cd)

WHEN command contains `cd <path> && <rest>`
AND `<path>` does NOT match the conversation's working directory
THE SYSTEM SHALL display the full command unchanged

WHEN command contains `cd <path>; <rest>` (semicolon separator)
AND `<path>` matches the conversation's working directory
THE SYSTEM SHALL display only `<rest>`

WHEN command contains `||` (or operator)
THE SYSTEM SHALL preserve the full command including fallback
AND NOT strip any prefix before `||`

WHEN command contains mixed operators like `cd <path> && cmd || fallback`
AND `<path>` matches the conversation's working directory
THE SYSTEM SHALL display `cmd || fallback` (strip only the matching cd)

WHEN displaying handle operations (peek/wait/kill)
THE SYSTEM SHALL show the operation kind and handle ID (e.g., `peek b-7`,
`kill b-7 (TERM)`) rather than attempting to display a fictitious command
string

WHEN bash output is summarized in a compact conversation card
THE SYSTEM SHALL preserve the operation identity (`cmd`/`display` for `run`, handle-oriented identity for `peek`/`wait`/`kill`), lifecycle status, and elapsed or final duration together with a bounded output tail
AND SHALL indicate when the rendered tail is truncated relative to the full bounded live or final output available elsewhere in the UI

**Rationale:** Unchanged for run calls. Extended for the new handle
operations so the UI has a sensible display for non-run calls, and for compact
conversation rendering so density does not erase the command identity or reduce
bash to a generic completion badge when richer structured status and output are
already available.

---

### REQ-BASH-019: Explicit Environment for Work Bash

WHEN a Work-authority bash command is spawned
THE SYSTEM SHALL construct the child environment explicitly
AND SHALL NOT inherit the Phoenix server process environment

THE constructed environment SHALL contain only the shared child passthrough
set (also used by stdio MCP servers, REQ-MCP-021): these variables, each copied
from the server process when present: `HOME`, `USER`, `LOGNAME`, `SHELL`,
`PATH`, `TMPDIR`, `TERM`, `LANG`, `LC_ALL`, `LC_CTYPE`, `TZ`, `SSH_AUTH_SOCK`,
`SSH_CONNECTION`, `XDG_RUNTIME_DIR`, `CARGO_HOME`, `RUSTUP_HOME`, `HTTP_PROXY`,
`HTTPS_PROXY`, `NO_PROXY` and their lowercase proxy forms, `SSL_CERT_FILE`,
`SSL_CERT_DIR`, `NODE_EXTRA_CA_CERTS`
AND the variables named in the operator-set, comma-separated
`PHOENIX_CHILD_ENV_PASSTHROUGH` server variable
AND the bash launch identity variable

WHEN the command runs through Global Coordinator bash with an explicit WorkScope target
THE SYSTEM SHALL additionally supply the server's local Phoenix API credential
`PHOENIX_PASSWORD` when the server has one configured

THE SYSTEM SHALL NOT supply LLM-provider credentials, credential helpers,
gateway or telemetry configuration, or other Phoenix server configuration to
any bash child except through operator passthrough

**Rationale:** Agent bash output, and anything a command prints, becomes
transcript content that is persisted and sent to the LLM provider. An inherited
server environment puts every server secret one `env` away from that path.
The Coordinator credential is a named grant for its documented local API
recipes, not ambient inheritance. Explore mode keeps its own reduced
environment (REQ-BASH-012).

---

## Configuration Constants

| Name | Default | Description |
|---|---|---|
| `MAX_WAIT_SECONDS` | 900 | Upper bound on `wait_seconds` per call |
| `RING_BUFFER_BYTES` | 4 MB | Per-handle live ring buffer size (bounds retained complete-line bytes, not the reported `output_bytes` total) |
| `MAX_PARTIAL_BYTES` | 64 KiB | Bound on the trailing un-newlined partial line; an append that would exceed it flushes the partial as a complete line |
| `PARTIAL_IDLE_FLUSH_SECONDS` | 10 | Reader idle interval after which a non-empty partial line is flushed as a complete line |
| `LIVE_HANDLE_CAP` | 8 | Per-WorkScope cap on `running` handles |
| `KILL_RESPONSE_TIMEOUT_SECONDS` | 30 | After signal sent, wait this long for exit before returning `kill_pending_kernel` |
| `SHUTDOWN_KILL_GRACE_SECONDS` | 2 | One global shutdown budget for registered-handle snapshot, incarnation-bound SIGKILL attempts, and handle-exit observation |
| `TOMBSTONE_TAIL_LINES` | 2000 | Lines retained in `final_tail` after exit demotion |
| `DEFAULT_PEEK_LINES` | 200 | Lines returned when peek has no read modifier |
| `MAX_LABEL_LENGTH` | 64 | Display bound on `label`; longer labels are deterministically shortened at the tool boundary |
| `DEFAULT_WAIT_SECONDS` | 30 | Default `wait_seconds` when omitted |
