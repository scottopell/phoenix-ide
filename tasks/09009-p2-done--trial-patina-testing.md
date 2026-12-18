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
