# Try Patina on Phoenix IDE and rank three stress tests

Use Scott’s links to identify Patina, learn what it can control and observe, and pick one small local trial. Compare it with Phoenix’s existing tests, especially `crates/phoenix-state-machine/src/proptests.rs`, which already generates cancellation states. The question is whether Patina can expose and reproduce failures those tests miss.

Candidate experiments, subject to tool fit:

- Press Stop as a tool finishes. Check that the turn settles once, the tool result is not duplicated, and the next message works.
- Disconnect the client mid-turn and reconnect during completion. Compare the displayed transcript with a fresh load for missing or repeated messages.
- Interrupt the dev server around a conversation write. Restart against the same disposable database and check acknowledged messages and pending work against Phoenix’s recovery rules.

Check the relevant specs and existing coverage before defining failure. Run a baseline and a bounded stress trial for the best fit using synthetic data, a disposable dev instance and controlled provider/tool responses. No production data, paid calls, permanent CI integration or product fixes.

Report the exact setup, commands, run counts, cost in time, and observed outcomes. Minimize and replay any failure; distinguish Phoenix bugs from harness errors. If blocked, document the precise limitation. Rank three experiments by likely new coverage, reproducibility and effort, with a concrete pass/fail check for each. Recommend where to use Patina and where existing tests are simpler.

## Trial results — c372c4daa

Use [Patina](https://github.com/JacobHayes/patina) for replayable concurrency tests, not as a replacement for proptest. No bug found. The real SQLite race in `crates/phoenix-db/src/reminders/tests.rs` uses two database handles. Either cancellation prevents delivery or promotion commits and cancellation reports AlreadyDue (specs/reminders/requirements.md). Both ordinary runs and simulated runs reached both states. What Patina added was repeatability.

| Run | Due won | Cancel won | Failed | Wall time |
| --- | ---: | ---: | ---: | ---: |
| Native, sequential | 17 | 3 | 0 | 1.25 s |
| Patina seeds 1–20, three jobs | 11 | 9 | 0 | 16 s sweep; 25.4 s rerun retaining logs |

Counts come from the retained runs, not 40 independent seeds. Seeds 1 (due) and 2 (cancel) replayed with identical logs. No fault injection. Different counts do not establish better coverage. Patina reported an unsupported cgroup.controllers read; the test still ran and passed. No server, provider or UI was involved.

### Reproduce

On macOS arm64 use `limactl start --name=phoenix-patina-64555 --plain --tty=false --cpus=4 --memory=6 --disk=24 template:debian`. Use a fresh name if occupied. In Debian 13 arm64 install build-essential, pkg-config, libssl-dev, Rust 1.95.0 and Patina v0.21.0 (aarch64 Linux musl release). Run `patina doctor`. Copy `git archive c372c4daa Cargo.toml Cargo.lock .cargo/config.toml crates` into an empty guest directory and extract it. From there:

```sh
export CARGO_PROFILE_TEST_DEBUG=0
t=reminders::tests::reminders_real_sqlite_cancel_and_due_race_has_one_winner
cargo test --locked -p phoenix-db --lib "$t" -- --exact
cp target/debug/deps/phoenix_db-???????????????? dbtest
patina run --timeout 60 -- ./dbtest --exact "$t" --nocapture
patina replay patina-out/run-0
```

Cold build plus test took 75 s. Unmodified seed 0 took 3.27 s and replayed identically. For winner counts, in the guest test only, immediately after `let due = due.unwrap();` add `eprintln!("promoted={}", due.len());` (after both calls return). Then:

```sh
cargo test --locked -p phoenix-db --lib --no-run
cp target/debug/deps/phoenix_db-???????????????? probe
for i in $(seq 1 20); do ./probe --exact "$t" --nocapture || break; done
patina sweep --timeout 45 -j 3 --seeds 1..20 -- ./probe --exact "$t" --nocapture
export t
seq 1 20 | xargs -P3 -n1 sh -c 'patina run --timeout 45 --seed "$1" -- ./probe --exact "$t" --nocapture' _
grep -H promoted patina-out/run-*/inc-0/stderr
patina replay patina-out/run-1
patina replay patina-out/run-2
```

Check each inc-0/stdout for exactly one test passing. Sweep discarded success output. Preserve the exact binary and run directory for a failure; rebuilding can change the schedule.

### Next experiments, in order

1. **Stop vs. tool completion** (medium effort, high value). Script a provider and a local tool in one runtime test. Race Stop against completion, then send another message. Require a single settled result, no stale completion in the next turn and agreement after reload. Compare 50 matched seeds with and without test-only yields at result delivery, as in the [Habitat study](https://chonk.us1.ddbuild.io/v3/jacob-hayes/habitat-dst-bug-hunt.html). Track both winners, not just passes.
2. **Sub-agent admission vs. release** (low effort, easy replay). Extend `concurrent_unqualified_work_admission_has_one_winner` to race two fresh admissions against settlement of an existing writer. Check persisted active writers after each commit: never more than one for a restricted parent; a retry after release must be able to acquire the slot. The existing test only counts successful calls.
3. **Restart after reminder promotion** (higher effort). Put the database and WAL on Patina’s modelled /work disk, use a separate observer to record acknowledgements, and cut the process around commit and delivery. Reopen and check for duplicate input or retracted due reminders. Distinguish process death from power loss; verify SQLite sync policy and simulator file support before treating power-loss results as bugs.

[Ephyra](https://github.com/JacobHayes/ephyra) was reviewed, not run. Try it separately for valid multi-turn sequences: generate matching tool IDs, cancel, retry, and deliver an old result during a new turn. Compare against `prop_handle_outcome_sequence_never_panics` (32 cases, fewer than ten outcomes, invalid outcomes accepted). Measure how often cases reach the late-result branch and assert the new turn is unchanged. Keep proptest if a targeted generator reaches it just as easily.

## Follow-up: Stop vs. tool completion

No Phoenix bug reproduced. Patina 0.21.0 on Debian arm64 ran the same Rust 1.95 `phoenix_ide` test binary at three tool timings, seeds 1–50 each. The temporary probe adapted `runtime::testing::tests::test_cancel_during_tool_execution` with two Tokio workers, a scripted provider, an in-memory transcript, and the runtime's dedicated cancellation inbox. The tool notified the test immediately before yielding N times, checking cancellation and returning. The test sent Stop at notification, waited for AgentDone, checked one result for tool-1 and idle, then sent a second input and checked exactly one new provider request, a user/agent pair with the fresh answer, and idle again. No HTTP, UI, subprocess or restart was involved.

| Tool yields | Cancelled | Original result, no model follow-up | Original result, follow-up started | Failed |
| --- | ---: | ---: | ---: | ---: |
| 0 | 1 | 39 | 10 | 0 |
| 4 | 20 | 28 | 2 | 0 |
| 32 | 40 | 10 | 0 | 0 |

Four-yield seeds 12 (cancelled) and 1 (completed) replayed identically. An earlier assertion misread `is_error=false` as success. User cancellation is not an error; seed 39 reproduced the test mistake. All counts above use the corrected check. A model follow-up may start before Stop is observed; request counts alone cannot establish an ordering violation.

A marker in `capture_ready` showed **none** of those 150 runs exercised cancellation picking up an already waiting completion. The targeted test below hit the marker on seed 0. Both targeted tests passed seeds 1–20 each. To repeat on Linux with Patina on PATH, from the repo root:

```sh
CARGO_PROFILE_TEST_DEBUG=0 cargo test --locked -p phoenix_ide --lib --no-run
# Set BIN to the executable path printed by Cargo.
for t in ready_typed_outcome_survives_when_cancel_is_selected_first acknowledged_cancel_interrupts_running_siblings_during_held_commit; do
  "$BIN" "$t" --nocapture # check one test matched
  patina sweep --out "$t-sweep" -j 3 --seeds 1..20 --timeout 45 -- "$BIN" "$t" --nocapture
done
```

### Ephyra integration

The [Patina bridge](https://github.com/JacobHayes/patina/tree/cd6dea012/crates/ephyra-patina) on [PR 23](https://github.com/JacobHayes/patina/pull/23) pins [Jacob Hayes’s Ephyra fork](https://github.com/JacobHayes/ephyra/tree/94d583ec5051e31b4075ebd987abb1f841cbf9d6). Build the matching CLI rather than assuming the release is equivalent. Rust 1.99.1 with aarch64-unknown-none-softfloat, `cargo build --release --locked -p patina-cli --bin patina`, then `PATINA_BIN=$PWD/target/release/patina cargo test --locked -p ephyra-patina --no-fail-fast`.

All three upstream end-to-end tests passed. Seven of eight library tests passed: the live test expects positive coverage for `/bin/true`, which produced zero edges even directly through Patina batch. Replacing that fixture with a tiny compiled program containing a conditional made all eight pass. This was not a Phoenix failure.

A temporary `check_joint` driver (seed 42, 12 generated + 12 targeted evaluations, one binary worker, `--coverage=new --lean-log --env TOOL_YIELDS=4`) selected between the race probe (9) and the existing slow-tool cancellation test (15) by exact test name. All 24 returned ok and coverage was reported. This proves the plumbing, not that guided search beats seed sweeps. Use plain Patina for fixed tests. Use the pinned bridge to vary tool count, completion order and Stop timing together, and require each key cancellation path to be observed before declaring coverage.

## Joint Ephyra + Patina bug hunt: concurrent tool execution & Stop

Built a reusable structured workload generator (`experiments/patina/phoenix_hunt.rs`) and runtime test harness (`experiments/patina/stop.rs`, `experiments/patina/build.sh`) using Jacob Hayes's `ephyra-patina` bridge (`JacobHayes/patina@cd6dea012`, `JacobHayes/ephyra@94d583ec5`) with 4 parallel `patina batch` workers (`--coverage=new --shared-virgin --lean-log`).

### Search space & invariants

Each generated scenario varies 10 dimensions jointly with Patina's scheduling seed (`PatinaEnv`):
- Batch size 2–12 (crossing the 8-slot concurrency cap and refill), per-slot mix of `FastOk`, `FastFail`, `Slow`, `Stubborn` (ignores cancel token -> 3s forced-retirement backstop), and `Wait` (`op: "wait", wait_seconds: 0` -> 1s wait grace).
- Commit gates: none, held `state_update`, held `tool_round_persist`, or `fail_gated_state_update_once` (targeting the cancel commit with explicit retry Stop), held 0–4500ms in virtual time (runs in ~40ms wall time under Patina's virtual clock).
- Stop mode (`Acknowledged`, `Addressed`, `DoubleAck`, `AckPlusAddr`), Stop timing relative to fast completions, `release_slow`, queued `SteerMessage`, early concurrent follow-up `UserMessage`, and per-tool / pre-Stop cooperative yields.

Checked 8 invariants per run: exact `n` tool results in source order with legal per-slot payloads, zero leaked tool tasks after abort unwind, at most one degraded-cancellation notice, queued steering conserved (`in_history + in_queue == 1`), follow-up accepted once with zero stale `Tool`/`Error` messages after it, no phantom LLM request after a cancelled round, no duplicate `tool_use_id` in LLM requests, and clean `CoordinatedShutdown` without latching `FatalLocalAuthorityFence`.

### Findings (2 concrete issues, 0 data-corruption bugs across 2,000 runs)

1. **Parent `CancellingTool + UserCancel` lacks absorption (`transition.rs` / `executor.rs:5077` / `handlers.rs:6271`):**
   - Found on iteration 1 and shrunk in 15 steps (330ms) to `seed=1, spec=UW,0,0,0,0,2,0,1,0,0` (`patina replay` identical).
   - Sub-agents absorb `CancellingTool + UserCancel` (`transition.rs:4320`) and parents absorb `Idle + UserCancel` (`executor.rs:5077`), but parents return `Err("Invalid transition: no arm for state=CancellingTool event=UserCancel")`.
   - Impact is narrow: two HTTP `POST /api/conversations/{id}/cancel` calls serialize on `admission.lock()` (`handlers.rs:6086`), so the second HTTP call normally hits `allows_user_cancel() == false` -> 409 Conflict. Only an internal/non-HTTP `UserCancel` transitioning an uncooperative tool to `CancellingTool` between `handlers.rs:6160` and `handlers.rs:6271` turns `InvalidTransition` into `AppError::Internal` (HTTP 500).
2. **`fatal_local_authority_exit()` drops pending `CancellationCustody::Pending` without refusing it (`executor.rs:8680-8698`):**
   - Found on schedule-specific `seed=3167, spec=UOUSSFSSSFF,2,0,3,0,0,0,0,0,0` (`patina replay` identical; `seed=1` passed).
   - When a sibling tool-outcome write fails (`ordinary_tool_outcome_settlement`) while an acknowledged `UserCancel` is already held in `cancellation_custody`, `prepare_runtime_exit()` jumps to `fatal_local_authority_exit()` without calling `self.cancellation_custody.refuse_pending_during_exit()`, dropping the `oneshot::Sender` (`RecvError`) instead of returning `"runtime processing closed after fatal local authority loss"`.
   - Impact is minor: `RuntimeManager::send_acknowledged_event` (`runtime.rs:7895`) maps `RecvError` to `"runtime stopped before event settled"`.

### Clean soak results after accounting for the two known behaviors

| Master seed | Evals | Unique scenarios | Unique ELF edges | Targeted improvements | Failures | Wall time |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| `1337` | 1,000 | 957 | 63,494 | 81 | 0 | 38.9 s |
| `9999` | 1,000 | 967 | 63,376 | 79 | 0 | 41.4 s |

Also verified `bash_wait_transition_deadline` (5s `BASH_WAIT_SETTLEMENT_GRACE`) trips cleanly when a state update on a batch containing `Wait` is held for 5200ms (shrunk to `seed=1, spec=UW,0,0,3,5200,0,0,1,0,0`) and stays open at 0–4500ms. Also verified `POST /api/conversations/{id}/cancel` against `Idle` transition races across 290 Patina runs (`executor.rs:5077` absorbed the race cleanly).

## Cancel-edge fixes (e5b98e227)

Fixed both spec gaps surfaced by the concurrent-tool Ephyra+Patina hunt (matching `specs/bedrock/tool-dispatch.allium`):
- **Repeated `UserCancel` during `CancellingTool`:** Added `(CoreState::CancellingTool { .. }, CoreEvent::UserCancel { .. })` no-op absorption in `crates/phoenix-state-machine/src/transition.rs` and skipped redundant `record_execution_cancel` writes in `crates/phoenix-ide/src/runtime/executor.rs`. Verified with `test_parent_cancelling_tool_absorbs_repeated_user_cancel` and `repeated_cancel_in_cancelling_tool_absorbs_without_renewing_cutoff`.
- **Fatal shutdown with retained cancel acknowledgement:** Added `CancellationCustody::refuse_pending_during_fatal_exit()` in `crates/phoenix-ide/src/runtime/executor/commit_cancellation.rs` and invoked it from `fatal_local_authority_exit()` in `crates/phoenix-ide/src/runtime/executor.rs` so callers receive `"runtime processing closed after fatal local authority loss"` rather than a dropped oneshot (`RecvError`). Verified with `fatal_authority_loss_during_held_sibling_commit_refuses_retained_cancel`.

## SQLite crash, SIGKILL, migration, and disk-fault hunt

Built a reusable real-SQLite crash/disk-fault harness against `phoenix-db` (`experiments/patina/sqlite_crash.rs`, `experiments/patina/sqlite_hunt.rs`, `experiments/patina/build_sqlite.sh`, `experiments/patina/check_kill_durability.py`, `experiments/patina/check_disk_integrity.sh`) on `/work/phoenix.db` (`journal_mode=WAL`, `synchronous=NORMAL`, `foreign_keys=ON`).

Exercised conversations, messages, conversation state, steering queue (`append_steering_entry`, `remove_steering_entry`, `commit_steering_drain`), two-handle concurrent reminders (`promote_due_reminders` vs `cancel_reminder`, `reschedule_reminder`), two-handle unqualified sub-agent single-writer admission (`admit_sub_agent_batch` race, terminal recording/acceptance, follow-up slot reuse), and full 210+ production migrations from scratch.

### Results (1,147 runs total, 0 Phoenix persistence/corruption bugs)

| Experiment | Fault model | Runs / Crash points | Passed | Notes |
| --- | --- | --- | ---: | --- |
| Workload SIGKILL + durability check | `--faults kill --crash-points=120` (2 seeds) | 242 runs (240/815 points) | 242/242 | `check_kill_durability.py`: 0 acknowledged writes lost across SIGKILL |
| Workload power loss (`ext4-ordered`) | `--faults crash --crash-points=120` (2 seeds) | 242 runs (240/815 points) | 242/242 | `integrity_check=ok`, 0 FK violations, all 5 domain invariants held |
| Workload power loss (`posix-strict`) | `--faults crash --fault fs-model=posix-strict --crash-points=60` | 61 runs (60/407 points) | 61/61 | Clean recovery + post-recovery writes succeeded |
| Mid-migration SIGKILL (fresh DB, 210+ migrations) | `--faults kill --crash-points=50` | 51 runs (50/6806 points) | 51/51 | Zero half-applied or bricked schemas on restart |
| Mid-migration power loss (`ext4-ordered`, fresh DB) | `--faults crash --crash-points=50` | 51 runs (50/6806 points) | 51/51 | Zero half-applied or bricked schemas on restart |
| Disk faults + out-of-band DB verifier | `--faults disk` (`fs-error=0..25‰`, `fs-short=0..40‰`, `fsync-error=0..25‰`) | 100 seeds | 100/100 | `check_disk_integrity.sh` materialized every final tree and verified `ok` natively |
| Ephyra+Patina coverage-guided disk-fault hunt | `check_joint` over 10 SQLite ops + `disk` fault rates (4 workers) | 400 evals (400 unique) | 400/400 | 208,889 unique ELF edges, 18 targeted improvements, 0 panics, 0 dual-writer violations (59.1s) |

### Key Patina + SQLite findings from this trial

1. **Upstream SQLite FTS5 `PRAGMA integrity_check` pooled-connection quirk (not a Patina bug, not a Phoenix search bug):** Patina's scheduling surfaced `fts5: checksum mismatch for table "message_fts"` when a pooled `sqlx` connection (`c1`) ran `PRAGMA integrity_check`, another connection (`c2`) inserted into `message_fts`, and `c1` ran `PRAGMA integrity_check` again. Verified natively outside Patina in 5 lines of Python (`sqlite3` 3.46.1) and on Phoenix's bundled SQLite: `MATCH` queries on `c1` still return the new row and clear the stale FTS5 state, while `PRAGMA integrity_check` should run on a fresh connection.
2. **Patina `fs-short` on `pread64` + SQLite `unixRead`:** SQLite treats short `pread64` returns on regular files as EOF and zero-fills the remainder of the page in memory, causing an in-guest `PRAGMA integrity_check` to report `SQLITE_CORRUPT` (`code: 11`) while the disk image is intact (`VERIFY_OK` natively). Always run post-fault SQLite integrity verification out-of-band via `--check` (`patina inspect tree`), not inside the fault-injected guest.
3. **`PATINA_BOOT` env precedence:** Patina always injects `PATINA_BOOT=1` on boot 1, overriding `--env PATINA_BOOT=2`. Use a distinct env var if testing recovery code paths in a single-boot run.
