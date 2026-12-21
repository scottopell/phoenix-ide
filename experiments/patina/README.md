# Patina + Ephyra Experimental Harnesses

Experimental Linux-only deterministic simulation testing (DST) harnesses used to stress-test Phoenix IDE with [Patina](https://github.com/JacobHayes/patina) and [Ephyra](https://github.com/JacobHayes/ephyra). Not wired into `Cargo.toml` or CI because they require Linux (`x86_64` or `aarch64` — use a Lima VM on macOS) and unmerged development branches for the `ephyra-patina` bridge.

Full findings and trial metrics live in [`tasks/09009-p2-done--trial-patina-testing.md`](../../tasks/09009-p2-done--trial-patina-testing.md).

## Files

| File | Purpose |
| --- | --- |
| `stop.rs` | `phoenix_ide` runtime harness for concurrent tool execution (2–12 tools, fast/fail/slow/stubborn/wait), held/failing commits, Stop modes, queued steering, and concurrent follow-up messages. |
| `phoenix_hunt.rs` | Ephyra+Patina `check_joint` driver that generates and shrinks `stop.rs` scenarios across parallel `patina batch` workers. |
| `build.sh` | Temporarily splices `stop.rs` into `concurrent_tools_tests`, builds the test binary (`OUT_BIN`, default `$HOME/guest`), and restores the tree on exit. |
| `sqlite_crash.rs` | `phoenix-db` real-SQLite harnesses on `/work/phoenix.db`: pre-migrated seed builder, multi-surface SIGKILL/power-loss workload, fresh-DB migration crash workload, disk-fault workload, and clean post-run verifier. |
| `sqlite_hunt.rs` | Ephyra+Patina `check_joint` driver varying 10 SQLite operation types jointly with Patina `--faults disk` rates. |
| `build_sqlite.sh` | Temporarily splices `sqlite_crash.rs` into `phoenix-db`, builds the test binary (`OUT_BIN`, default `$HOME/db_guest`), and restores the tree on exit. |
| `check_kill_durability.py` | Patina `--check` oracle verifying every `ACK` emitted before SIGKILL is present in `RECOVERED` on boot 2. |
| `check_disk_integrity.sh` | Patina `--check` oracle that materializes `boot-1` via `patina inspect tree` and runs `sqlite_verify_db_only` cleanly out-of-band (avoiding `fs-short` read false positives inside the faulted guest). |
| `patch_crash.rs` | `phoenix-tools` crash and disk-fault harnesses for `patch::executor::execute_effects` (SIGKILL, `ext4-ordered` & `posix-strict` power loss, and aggressive `fs-error`/`fs-short`/`fsync-error` atomicity). |
| `codex_auth_crash.rs` | `phoenix-llm` crash and disk-fault harnesses for `codex-auth.json` atomic writes and token rotation (`posix-strict` power loss and mode `0600` preservation). |
| `build_file_persistence.sh` | Temporarily splices `patch_crash.rs` and `codex_auth_crash.rs` into `phoenix-tools` and `phoenix-llm`, builds both test binaries (`OUT_TOOLS_BIN`, `OUT_LLM_BIN`), and restores the tree on exit. |
| `check_file_durability.py` | Patina `--check` oracle verifying every `ACK <version>` emitted before crash/kill is recovered at version `>= ACK` on boot 2. |
| `fts_crash.rs` | `phoenix-db` FTS5 retrieval harnesses: immediate searchability (REQ-RET-003), concurrent hide/delete/reconcile under SIGKILL & power loss, locator-corruption repair, and disk-fault workload. |
| `fts_hunt.rs` | Ephyra+Patina `check_joint` driver varying 10 FTS5/message operations jointly with Patina `--faults disk` rates. |
| `build_fts.sh` | Temporarily splices `fts_crash.rs` into `phoenix-db`, builds `fts_guest`, and restores the tree on exit. |
| `check_fts_convergence.sh` | Patina `--check` oracle that materializes `boot-1`, runs `reconcile()`, and asserts exact message-to-FTS parity and non-resurfacing of hidden/deleted rows. |
| `runtime_crash.rs` | Full `phoenix_ide` `RuntimeManager` + real SQLite `/work/phoenix.db` crash-recovery & multi-turn sequence harnesses running production startup recovery + post-recovery turn validation. |
| `runtime_hunt.rs` | Ephyra+Patina `check_joint` driver generating multi-turn runtime sequences (plain/tool/multi-tool/durable-steer/cancel) against real SQLite + restart recovery. |
| `build_runtime_crash.sh` | Temporarily splices `runtime_crash.rs` into `phoenix_ide`, builds `runtime_guest`, and restores the tree on exit. |
| `sse_server.rs` | Axum HTTP/SSE server test entrypoint serving real `create_router(state)` + `/work/phoenix.db` on `0.0.0.0:8080` for Patina multi-machine runs. |
| `sse_client.py` | Live HTTP/SSE client alternating `?after_event_sequence` cursor reconnects and full reconnects across faults, asserting exact transcript parity against `GET /api/conversations/{id}`. |
| `sse_patina.toml` / `sse_patina_net.toml` | Two-machine Patina configs (`server` + `main`) for server-kill vs bidirectional network/pause sweeps. |
| `build_sse.sh` | Temporarily splices `sse_server.rs` into `api/handlers.rs`, builds `sse_guest`, and restores the tree on exit. |
| `federation_cluster.rs` | Two-machine Phoenix Federation harness (`peer-b` receiver + `peer-a` caller) exercising bearer-authenticated `send-conversation-message` (with deliberate duplicate replays), `subscriptions/v2/create`+`replay`, and `query-database`. |
| `fed_patina.toml` / `fed_patina_net.toml` | Two-machine Patina configs (`peer-b` + `main`) for server-kill+clock vs full network/partition/clock/pause sweeps. |
| `build_federation.sh` | Temporarily splices `federation_cluster.rs` into `api/federation_two_instance`, builds `fed_guest`, and restores the tree on exit. |
| `pool_contention.rs` | Real-SQLite 10-slot pool contention probe running concurrent writers, readers, FTS reconcilers, and a high-priority Stop-write latency probe. |
| `pool_hunt.rs` | Experimental Ephyra+Patina targeted performance search steering `ephyra::target(stop_max_ms + write_max_ms)` on guest-measured contention latency to evolve worst-case SQLite contention workloads. |
| `build_pool_contention.sh` | Temporarily splices `pool_contention.rs` into `phoenix-db`, builds `pool_guest`, and restores the tree on exit. |
| `scaling_oom.rs` | Deterministic N vs 2N scaling curve (`append`, `get_messages`, `get_messages_after`, FTS `retrieve`/`reconcile`) and large 64 KiB tool-output `ENOMEM`/`mem-limit-mb` survival harness. |
| `build_scaling_oom.sh` | Temporarily splices `scaling_oom.rs` into `phoenix-db`, builds `scale_guest`, and restores the tree on exit. |
| `busy_liveness.rs` | Live `ConversationRuntime` + real SQLite write-lock (`BEGIN IMMEDIATE`) and `--faults disk` zombie-actor liveness harness covering 9 transition boundaries (reproduces PR #1640 before fix). |
| `busy_hunt.rs` | Ephyra+Patina `check_joint` driver hunting for zombie-actor hangs under injected disk I/O errors (`fs-error`, `fsync-error`, `fs-delay`) across tool, text, and stubborn-tool cancellation turns. |
| `build_busy_liveness.sh` | Temporarily splices `busy_liveness.rs` into `phoenix_ide`, builds `busy_guest`, and restores the tree on exit. |
| `backpressure_deadlock.rs` | Bounded-channel backpressure probes against production `event_tx` (cap 32) + `acknowledged_event_tx` (cap 1) + `cancellation_inbox` (cap 1), reproducing the `RetryBufferedSubAgentResults` self-deadlock and running a real-SQLite multi-channel storm under `fs-delay`. |
| `build_backpressure.sh` | Temporarily splices `backpressure_deadlock.rs` into `phoenix_ide`, builds `bp_guest`, and restores the tree on exit. |
| `http_provider_hangs.rs` | Two-machine real-transport probes driving `phoenix_llm::LlmServiceImpl` (Anthropic SSE streaming) and `phoenix_mcp::McpClientManager` (Streamable HTTP JSON-RPC) against `mock_provider_server.py` under `--faults net,pause,partition` and mid-stream stalls. |
| `mock_provider_server.py` / `provider_patina.toml` | Real HTTP/1.1 Anthropic SSE + Streamable HTTP MCP server (`[machine.provider]`) supporting multi-byte UTF-8 streaming, fragmented `tool_use` JSON, and 15-minute socket stalls. |
| `build_http_provider.sh` | Temporarily splices `http_provider_hangs.rs` into `phoenix_ide`, builds `http_guest`, and restores the tree on exit. |

## Pinned Tool Versions (tested on Debian 13 arm64)

- **Patina + `ephyra-patina` bridge:** `JacobHayes/patina` @ `cd6dea012` (PR #23), built with Rust `1.99.1` and target `aarch64-unknown-none-softfloat` (or `x86_64-unknown-none` on x86_64):
  ```sh
  cargo +1.99.1 build --locked --release -p patina-cli --bin patina
  ```
- **Ephyra fork:** `JacobHayes/ephyra` @ `94d583ec5` (pinned automatically by `ephyra-patina/Cargo.toml`).
- **Phoenix test binaries:** built with Phoenix's pinned toolchain (`rust-toolchain.toml`).

## Quickstart (inside a Linux host or Lima VM)

### 1. Concurrent Stop joint fuzz hunt

```sh
./experiments/patina/build.sh
cp experiments/patina/phoenix_hunt.rs "$PATINA_REPO/crates/ephyra-patina/tests/phoenix_hunt.rs"
cd "$PATINA_REPO"
PATINA_BIN="$PWD/target/release/patina" GUEST_BIN="$HOME/guest" \
  HUNT_RANDOM=200 HUNT_TARGET=800 HUNT_JOBS=4 HUNT_SEED=1337 \
  cargo +1.99.1 test --locked -p ephyra-patina --test phoenix_hunt -- --nocapture
```

### 2. SQLite SIGKILL, power-loss, migration, and disk-fault sweeps

```sh
./experiments/patina/build_sqlite.sh
mkdir -p "$HOME/sqlite-seed"
PHOENIX_PATINA_DB="$HOME/sqlite-seed/phoenix.db" "$HOME/db_guest" \
  --exact sqlite_crash::sqlite_seed_db --ignored --nocapture

# SIGKILL durability sweep
"$PATINA_BIN" sweep --seeds 1..2 --faults kill --crash-points=120 -j 4 \
  --disk "$HOME/sqlite-seed" --timeout 30 \
  --check "python3 $PWD/experiments/patina/check_kill_durability.py" \
  -- "$HOME/db_guest" --exact sqlite_crash::sqlite_workload_crash --ignored --nocapture

# Power-loss sweep (use --fault fs-model=posix-strict for strict POSIX)
"$PATINA_BIN" sweep --seeds 1..2 --faults crash --crash-points=120 -j 4 \
  --disk "$HOME/sqlite-seed" --timeout 30 \
  -- "$HOME/db_guest" --exact sqlite_crash::sqlite_workload_crash --ignored --nocapture

# Mid-migration crash sweep (fresh DB, 210+ migrations)
"$PATINA_BIN" sweep --seeds 1..1 --faults crash --crash-points=50 -j 4 --timeout 45 \
  -- "$HOME/db_guest" --exact sqlite_crash::sqlite_migration_crash --ignored --nocapture

# Disk-fault sweep with clean out-of-band verifier
"$PATINA_BIN" sweep --seeds 1..100 --faults disk \
  --fault fs-error-permille=0..25 --fault fs-short-permille=0..40 --fault fsync-error-permille=0..25 \
  -j 4 --disk "$HOME/sqlite-seed" --timeout 20 \
  --check "$PWD/experiments/patina/check_disk_integrity.sh" \
  -- "$HOME/db_guest" --exact sqlite_crash::sqlite_disk_fault_workload --ignored --nocapture \
  --skip=ops:CCMSDRPWTCMSDKWTC

# Ephyra+Patina coverage-guided disk-fault hunt
cp experiments/patina/sqlite_hunt.rs "$PATINA_REPO/crates/ephyra-patina/tests/sqlite_hunt.rs"
cd "$PATINA_REPO"
PATINA_BIN="$PWD/target/release/patina" GUEST_BIN="$HOME/db_guest" SEED_DIR="$HOME/sqlite-seed" \
  HUNT_RANDOM=100 HUNT_TARGET=300 HUNT_JOBS=4 HUNT_SEED=4242 \
  cargo +1.99.1 test --locked -p ephyra-patina --test sqlite_hunt -- --nocapture
```

## Known Notes

- `stop.rs` and `sqlite_crash.rs` are not compiled by workspace `cargo test`; internal runtime/db test-helper refactors may require small updates before re-running.
- Always run `PRAGMA integrity_check` on a fresh SQLite connection (not a reused `sqlx` pool connection after cross-connection FTS5 writes) and outside `--faults disk` guests (`check_disk_integrity.sh`).
