# Patina + Ephyra 7-Rung Bug-Hunt & Perf Ladder

Tracked progress and verified BEFORE/AFTER evidence across all 7 rungs stacked on PR #1606 (`research/patina-09009`).

## Rung 2: Non-SQLite file persistence (`patch` + `codex-auth.json`)

**Bugs found & fixed (verified via deterministic `patina replay`):**

1. **`phoenix-tools/src/patch/executor.rs` (`execute_effects`)** — used in-place `fs::write` (`O_TRUNC`), which truncated user source files to 0 bytes or partial torn content on SIGKILL, power loss, or `EIO`/`EDQUOT`/`fs-short` write failures.
   - **Fix:** Atomic write via unique sibling temp file (`O_CREAT | O_EXCL`), permission preservation, symlink-target resolution, `sync_all`, `rename`, parent/new-ancestor directory `fsync`, and drop-guard cleanup on error.
2. **`phoenix-llm/src/codex_credential.rs` & `codex_login.rs` (`write_auth_file`)** — duplicated auth-file writers used a fixed `json.tmp` filename, leaked temp files on error, and omitted parent-directory `fsync` after `rename`, losing single-use rotated OAuth refresh tokens on `posix-strict` power loss.
   - **Fix:** Consolidated into shared `write_auth_bytes_atomic` using unique `O_EXCL` mode-`0600` temp file, cleanup drop guard, `sync_all`, `rename`, and parent-directory `fsync`.

| Sweep | Before | After |
| --- | --- | --- |
| `patch` SIGKILL (`--faults kill --crash-points`) | 6/20 zero-byte truncations (`len=0`) | **56/56 ok** (54/54 crash points) |
| `patch` power loss `ext4-ordered` (`--faults crash --crash-points`) | 9/20 findings (6 truncations + 3 lost acked edits) | **56/56 ok** (54/54 crash points) |
| `patch` power loss `posix-strict` (`--faults crash --crash-points`) | — | **56/56 ok** (54/54 crash points) |
| `patch` disk faults (`100‰` error/short/fsync) | 9/30 corruptions (7 zero-byte + 2 torn writes) | **100/100 ok** |
| `codex-auth.json` power loss `posix-strict` (`--crash-points`) | 17/38 lost acked refresh tokens | **50/50 ok** (48/48 crash points) |
| `codex-auth.json` disk faults (`100‰` error/short/fsync) | — | **60/60 ok** |

## Rung 5: FTS5 retrieval reconciliation & index drift

Exercised `phoenix-db/src/retrieval.rs` (`Fts5Retriever::reconcile`, `retrieve`, `fts_hide_message_tx`, `repair_locator_rows`) and `insert_message_tx` (both ordinary `add_message_with_seq` and `commit_steering_drain`) under SIGKILL, `ext4-ordered` & `posix-strict` power loss, simulated locator-row corruption, concurrent `reconcile()` + `delete_conversation()` + `update_message_display_data({"hidden": true})`, and Ephyra+Patina coverage-guided `--faults disk`.

**Result:** **0 bugs found across 806 runs.** Verified that `insert_message_tx` upserts FTS inside the same transaction (so drained steering messages are immediately searchable without restart per REQ-RET-003), hidden-message empty-text tombstones never resurface after crashes or concurrent reconcile, deleted conversations leave zero orphan rows, and `reconcile()` repairs both `message_fts` and `message_fts_rows` locator mismatches cleanly.

| Sweep | Volume | Result |
| --- | --- | ---: |
| Immediate searchability without restart (ordinary + drained steer) | 1 baseline | **1/1 ok** |
| SIGKILL (`--faults kill --crash-points=60` × 2 seeds, hide+delete+reconcile) | 122 runs (120/792 pts) | **122/122 ok** |
| Power loss `ext4-ordered` (`--faults crash --crash-points=60` × 2 seeds) | 122 runs (120/792 pts) | **122/122 ok** |
| Power loss `posix-strict` (`--faults crash --crash-points=60`) | 61 runs (60/395 pts) | **61/61 ok** |
| Disk faults + locator corruption + clean `reconcile()` oracle (`check_fts_convergence.sh`) | 100 seeds | **100/100 ok** |
| Ephyra+Patina coverage-guided disk-fault FTS hunt (4 workers, 58.8s) | 400 evals (266,442 ELF edges) | **400/400 ok** |

## Rung 1: Full runtime + startup recovery across SIGKILL & power loss

Exercised the real `RuntimeManager` + `ConversationRuntime` + `Database` (`/work/phoenix.db`) + `think` tool rounds + durable steering (`enqueue_steer_message`) + production startup recovery (`clear_direct_turn_retirements`, `abandon_all_unactivated_sub_agent_batches`, `reset_all_to_idle`, `set_startup_obligated_conversations`, `start_direct_turn_worker`, `settle_persisted_llm_requests`) followed by a live post-recovery turn verifying zero wedged conversations and well-formed `ToolUse`/`ToolResult` pairing in every `LlmRequest`.

**Result:** **0 bugs found across 586 runs.** Every acknowledged user message and durable steering message survived SIGKILL (`check_kill_durability.py`), zero orphan `ToolUse` blocks reached the provider after mid-tool-round crashes, zero conversations wedged on restart, and restart recovery proved idempotent across multi-turn sequences.

| Sweep | Volume | Result |
| --- | --- | ---: |
| Baseline Boot 1 (2 turns + tool round + concurrent durable steering) | 1 baseline | **1/1 ok** |
| SIGKILL (`--faults kill --crash-points=80` × 2 seeds + ACK durability oracle) | 162 runs (160/1,182 pts) | **162/162 ok** (0 acked writes lost) |
| Power loss `ext4-ordered` (`--faults crash --crash-points=80` × 2 seeds) | 162 runs (160/1,182 pts) | **162/162 ok** |
| Power loss `posix-strict` (`--faults crash --crash-points=60`) | 61 runs (60/592 pts) | **61/61 ok** |
| Ephyra+Patina multi-turn runtime sequence hunt (plain/tool/multi-tool/steer/cancel + restart recovery, 4 workers, 73.1s) | 200 evals (157,573 ELF edges, 35 targeted improvements) | **200/200 ok** |

## Rung 4: Live HTTP/SSE streaming, reconnect & replay parity (2-machine Patina)

Ran the real Axum HTTP/SSE server (`create_router` + real SQLite `/work/phoenix.db` + `RuntimeManager` + scripted `think`-tool LLM) on `[machine.server]` (`10.0.0.2:8080`) and a live SSE reconnect client (`sse_client.py`) on `[machine.main]` across Patina's multi-machine network, pause, and server-kill fault engine. The client posted 6 idempotent `/chat` turns (exercising both direct turns and concurrent durable steering), alternated incremental cursor reconnects (`?after_event_sequence=...&transcript_generation=...`) and full reconnects, called `patina ctl settle`, and asserted exact message-by-message payload & sequence parity against `GET /api/conversations/sse-conv`.

**Result:** **0 bugs found across 122 runs.** Under extreme TCP chunking (24 bytes), resets, connection refusals, 1,920 machine pauses, and 32 live server SIGKILL+reboots, SSE replay delivered 100% of persisted messages with zero duplicates, zero malformed frames, and zero sequence regressions.

| Sweep | Faults injected | Volume | Result |
| --- | --- | --- | ---: |
| Baseline (2-machine, no faults) | none | 1 run | **1/1 ok** (`msgs=15, events=43`) |
| Sample `--faults net` (`seed 7`, `net-chunk-max=24`, `net-reset=60‰`) | **47,426 faults** (20,736 chunks, 26,628 delays, 39 refuses, 23 resets; **88 SSE reconnects**: 59 cursor + 30 full) | 1 run | **1/1 ok** (`msgs=24`) |
| `--faults net` (`net-chunk-max=24`, `net-reset-permille=40`) | active chunk/reset/delay/refuse on both machines | 30 seeds | **30/30 ok** |
| `--faults net,pause` (`pause-ms=100..800`, `net-chunk-max=32`, `net-reset=35‰`) | **1,920 pauses** (12.6M ms paused), **2,834 held frames** | 30 seeds | **30/30 ok** |
| `--faults kill` (`crash-gap-ms=250..1200`, `max-boots=4`, 2 sweeps) | **32 live server SIGKILLs & restarts** mid-stream | 60 seeds | **60/60 ok** |

## Rung 3: Multi-machine Federation (`peer-b` + `peer-a`)

Ran two separate Phoenix instances across Patina's multi-machine fault engine (`[machine.peer-b]` at `10.0.0.2:8443` with real SQLite `/work/phoenix.db` + `RuntimeManager` + scripted `think`-tool LLM + `PeerAuthenticated` bearer enrollment; `[machine.main]` acting as `peer-a`). Exercised `/api/federation/peer/query-database`, `/api/federation/peer/subscriptions/v2/create` + `/replay`, and `/api/federation/peer/send-conversation-message` (6 distinct `operation_id`s with deliberate duplicate replays + retries across faults, triggering both direct turns and federated steering).

**Result:** **0 bugs found across 91 runs.** Across 15 live network partitions (isolate, one-way, and split), 1,714 machine pauses, clock skews up to 1.91s, TCP chunking/resets, and 5 live `peer-b` SIGKILL+reboots, every federated message landed **exactly once** on `peer-b` with monotonic `sequence_id`s, empty post-settle `steering_messages`, and strictly monotonic v2 subscription replay cursors.

**Notable Patina + `aws-lc-rs` finding:** Serving TLS via `rustls`/`aws-lc-rs` under Patina on ARM64 triggers `SIGABRT` inside `aws-lc-rs`'s FIPS jitter-entropy self-test because Patina emulates `mrs cntvct_el0` with a constant deterministic stride (`+1003`), yielding zero hardware timing jitter. Serving Phoenix's real Axum federation router over plain HTTP on Patina's virtual network retains full `PeerAuthenticated` bearer verification and all federation handlers without hitting the jitter RNG abort.

| Sweep | Faults injected | Volume | Result |
| --- | --- | --- | ---: |
| Baseline (2-machine, no faults) | none | 1 run | **1/1 ok** (`total_msgs=12, markers=6, sub_facts=2`) |
| `--faults net` (`net-chunk-max=64`, `net-reset-permille=35`) | active TCP chunking, resets, delays, connection refusals | 30 seeds | **30/30 ok** |
| `--faults net,partition,clock,pause` | **15 partitions** (2 isolate, 4 one-way, 9 split; 12 cutting traffic), **1,714 pauses** (913s), **clock skews up to 1,911 ms** | 30 seeds | **30/30 ok** |
| `--faults kill,clock` (`crash-gap-ms=300..1200`, `max-boots=4`) | **5 live `peer-b` SIGKILLs & restarts**, **clock skews up to 1,893 ms** | 30 seeds | **30/30 ok** |

## Rung 6 (Experimental Perf): SQLite pool starvation & write-lock amplification

Exercised `phoenix-db`'s real 10-connection SQLite pool (`MAX_CONNECTIONS = 10`, WAL, `synchronous=NORMAL`, `busy_timeout=5s`) under concurrent message writers (`add_message_with_seq` + `append_steering_entry`), UI/scanner readers (`get_messages` + `list_conversations` + FTS5 `retrieve`), concurrent `Fts5Retriever::reconcile()`, and a high-priority Stop-write latency probe (`update_conversation_state`). Used **`ephyra::target(...)`** inside `ephyra-patina`'s `check_joint` loop (160 evaluations across 4 workers; updated to target guest-measured `stop_max_ms + write_max_ms` rather than host `wall_ms` to avoid virtual-clock inversion) to actively evolve the worst-case contention workload, then captured zero-noise 4-bucket profiles via `patina inspect profile`.

**Key findings:**
- **Zero `SQLITE_BUSY` exhaustion across all 160 Ephyra evaluations** — `busy_timeout=5s` + WAL held without failing requests.
- **Ephyra evolved contention monotonically** from `778 ms` (random warmup) → `842 ms` → **`1,002 ms`** (`12` writers, `10` readers, `2` reconcilers, `16 KiB` messages, `6` writes/worker, `seed=4607`).
- **348× Stop-write latency amplification & 5.1s write-lock cliff under slow I/O:** Under `fs-delay-permille=200` (3,630 delayed I/O ops, simulated in 950 ms wall = 10.96× virtual speedup), Stop-write max latency jumped from `3.44 ms` to **`1,196.63 ms`** and `add_message_with_seq` hit **`5,111.45 ms`** (right at the 5s `busy_timeout` ceiling), driven by `clock_nanosleep` busy-retry backoffs (`32.7s` cumulative thread wait) and `futex` pool-slot waits (`49.2s` cumulative) as readers, reconcilers, and foreground writes contend on the shared 10-slot pool.

| Run (`patina inspect profile`) | Virtual time (wall) | Stop max | Write max | Syscalls | `fsync` | `futex` | Read / Write | Peak RSS |
| --- | --- | ---: | ---: | ---: | ---: | ---: | --- | ---: |
| Low (`2w/1r/0rec`, `512 B`, `0‰` delay) | `64.4 ms` (`721 ms`) | `3.44 ms` | `5.13 ms` | 23,451 | 5 | 5,405 | 5.1 / 0.9 MiB | 134.2 MiB |
| Heavy (`14w/10r/3rec`, `8 KiB`, `150‰` delay) | `6.720 s` (`690 ms`) | `136.92 ms` | `4,236.42 ms` | 103,296 | 57 | 18,911 | 31.5 / 12.8 MiB | 134.2 MiB |
| Ephyra worst (`12w/10r/2rec`, `16 KiB`, `0‰`) | `271.2 ms` (`1,109 ms`) | `14.76 ms` | `168.79 ms` | 111,063 | 34 | 22,587 | 51.4 / 14.9 MiB | 134.2 MiB |
| Ephyra worst (`12w/10r/2rec`, `16 KiB`, `200‰`) | `10.408 s` (`950 ms`) | **`1,196.63 ms`** | **`5,111.45 ms`** | 111,011 | **85** | 19,411 | 42.8 / 17.1 MiB | 138.3 MiB |

## Rung 7 (Experimental Perf): Super-linear scaling, CPU flamegraphs & `ENOMEM` survival

Measured deterministic N vs 2N scaling (`N = 50, 100, 200, 400`, 1 KiB user/agent/tool messages) via `patina inspect profile`, captured a zero-`perf_event_open` CPU flamegraph via `--profile-cpu` + `patina inspect folded` (42.1M deterministic samples on `N = 200`), and stressed 12 × 64 KiB tool outputs under `--faults mem` (`mem-error-permille=5`, 20 seeds) and hard `mem-limit-mb` ceilings (16–128 MiB) with out-of-band `PRAGMA integrity_check` + `foreign_key_check` verification (`check_disk_integrity.sh`).

**Key findings:**
- **Zero O(N²) cliffs from 50 → 400 messages:** `add_message_with_seq` (`2.00× / 2.01× / 2.04×`), `get_messages` (`1.63× / 1.80× / 1.91×`), and `Fts5Retriever::reconcile` (`1.48× / 1.75× / 1.93×`) all scale cleanly O(N); incremental `get_messages_after` (`0.20–0.24 ms`) and FTS5 `retrieve` (`0.28–0.32 ms`) stay O(1); `peak mapped` stayed flat at `132.5 MiB`.
- **Top deterministic CPU flamegraph hotspots (`N = 200`, 42.1M samples):**
  1. `sqlite3ReadSchema` / `sqlite3Init` / `sqlite3Reprepare` (per-connection schema parsing on pool connections)
  2. `fts5PorterTokenize` / `fts5UnicodeTokenize` (synchronous FTS5 indexing on append)
  3. `serde_json::ser::to_string` inside `Database::add_message_with_seq_and_origin`
  4. `pagerWalFrames` / `walChecksumBytes` (WAL frame checksumming)
- **100% SQLite integrity under OOM / `ENOMEM`:** **20/20** `--faults mem` runs (16 completed, 4 OOM-aborted) and **7/7** hard `mem-limit-mb` runs (OOM-exit at 16–48 MiB, clean completion at ≥64 MiB) left zero database corruption (`DB_OK` on every run).

| Scale `N` | `append` | `get_messages` | `get_messages_after` | FTS `retrieve` | `reconcile` | Syscalls | `fsync` | Read / Write | Peak RSS |
| ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | --- | ---: |
| 50 | `20.08 ms` | `0.46 ms` | `0.21 ms` | `0.29 ms` | `1.48 ms` | 35,265 | 4 | 9.6 / 4.1 MiB | 132.5 MiB |
| 100 | `40.09 ms` (`2.00×`) | `0.75 ms` (`1.63×`) | `0.21 ms` | `0.31 ms` | `2.19 ms` (`1.48×`) | 52,723 | 9 | 15.6 / 8.1 MiB | 132.5 MiB |
| 200 | `80.63 ms` (`2.01×`) | `1.35 ms` (`1.80×`) | `0.20 ms` | `0.32 ms` | `3.83 ms` (`1.75×`) | 88,389 | 15 | 28.1 / 16.5 MiB | 132.5 MiB |
| 400 | `164.71 ms` (`2.04×`) | `2.58 ms` (`1.91×`) | `0.24 ms` | `0.28 ms` | `7.38 ms` (`1.93×`) | 162,347 | 31 | 58.3 / 34.2 MiB | 132.5 MiB |

## Rung 8: Live `ConversationRuntime` survival under `SQLITE_BUSY` & disk write failures (PR #1640 class)

Added a live-actor liveness harness (`busy_liveness.rs`, `busy_hunt.rs`) combining a real `ConversationRuntime` + real `DatabaseStorage` (`/work/phoenix.db`) with a concurrent SQLite writer holding `BEGIN IMMEDIATE` for `6.5s–9.0s` of virtual time (~10ms wall time under Patina, deterministically exhausting SQLite's 5s `busy_timeout`) plus Patina `--faults disk` (`fs-error`, `fsync-error`, `fs-delay`).

**Universal liveness invariant:** after the write failure clears, the actor MUST either settle cleanly to `Idle`/`Error`/`Failed` OR latch `FatalLocalAuthorityFence` and exit with `RuntimeExitDisposition::FatalLocalAuthorityLoss` — never swallow a DB write error after consuming a one-shot wakeup and stay alive wedged in a waiting state.

**Results:**
- **Deterministic pre-fix reproduction of PR #1640 (`a2e3e2f0e`):** `busy_llm_tool_call_liveness` caught PR #1640's exact production bug on seed 1 (`patina replay` identical): `ZOMBIE ACTOR BUG ... stayed alive wedged in state=LlmRequesting (fence_latched=false) for 10s after SQLITE_BUSY cleared!`
- **On `main` (post-PR #1640): 9/9 deterministic `SQLITE_BUSY` scenarios passed + 200/200 Ephyra+Patina live-actor disk-fault evaluations passed (`119,455` unique ELF edges, 24 targeted coverage improvements, 28.34s, 0 zombie actors).**
- **Bonus observation (corrupted-DB edge case):** If a parent in `AwaitingSubAgents` receives `Event::SubAgentResult` when its `sub_agent_runs` row or `spawn_agents` tool message is permanently missing from SQLite, `executor.rs` (`RetryBufferedSubAgentResults`) treats that non-transient error like `SQLITE_BUSY` and retries every 50ms indefinitely instead of bounding retries.

| Scenario (`busy_liveness.rs`) | Target commit | Observed outcome |
| --- | --- | --- |
| `busy_llm_tool_call_liveness` (PR #1640 repro) | `a2e3e2f0e` (pre-#1640) | **CAUGHT ZOMBIE BUG** (`wedged in LlmRequesting`, `fence_latched=false`, replay identical) |
| `busy_llm_tool_call_liveness` | `main` (post-#1640) | **OK** (`FatalLocalAuthorityLoss`, `model_outcome_settlement`) |
| `busy_llm_text_end_turn_liveness` | `main` | **OK** (`FatalLocalAuthorityLoss`, `model_outcome_settlement`) |
| `busy_cancelling_tool_backstop_liveness` (3s backstop) | `main` | **OK** (`FatalLocalAuthorityLoss`, `ordinary_tool_outcome_settlement`) |
| `busy_retry_timeout_liveness` (`ServerOverloadRetrying`) | `main` | **OK** (`FatalLocalAuthorityLoss`, `model_outcome_settlement`) |
| `busy_awaiting_recovery_overload_deadline_liveness` | `main` | **OK** (re-armed deadline, self-healed to `Error`) |
| `busy_sub_agent_timeout_liveness` (20m virtual timeout) | `main` | **OK** (re-armed deadline, self-healed to `Error`) |
| `busy_sub_agent_result_liveness` (parent acceptance) | `main` | **OK** (re-buffered + retried cleanly to `Idle`) |
| `busy_credential_settlement_liveness` | `main` | **OK** (self-healed to `Error`) |
| `busy_subagent_credential_recovery_expired_liveness` (10m bound) | `main` | **OK** (self-healed to `Failed`) |
| `busy_hunt.rs` (`disk_fault_live_actor`, 200 Ephyra evals) | `main` | **200/200 ok** (`119,455` ELF edges, 0 zombie actors) |

## Rung 9: Bounded-channel backpressure deadlocks & 2-machine real HTTP Anthropic SSE + MCP hangs

### Part A — Bounded-channel self-deadlocks (`executor.rs`)

**Real bug found & fixed (reproduced black-box on production `mpsc::channel(32)`):**
- `ConversationRuntime` is the sole consumer of `self.event_rx` (cap 32), yet both `Event::RetryBufferedSubAgentResults` (`executor.rs:5356`) and `process_observed_outcome` (`executor.rs:5058`) called `self.event_tx.send(event).await` directly on the actor task.
- When 2+ `SubAgentResult` events buffered during a transient DB retry and external traffic filled `event_tx` to 32/32, popping `RetryBufferedSubAgentResults` freed 1 slot and re-sending the 2nd buffered event **permanently self-deadlocked the actor** (and could cascade to block `RuntimeManager::runtimes.read()` callers trying to send steering events).
- **Before fix (`main`):** Patina reproduced the self-deadlock on **2/10 seeds** (`seed 5`, `replayed: identical`).
- **Fix:** Added `ConversationRuntime::dispatch_internal_events` to dispatch actor-generated and drained buffered events directly in-process via `Box::pin(self.process_event(event)).await` (preserving any remaining `SubAgentResult` events back into `sub_agent_result_buffer` on transient error) without ever awaiting a send on `self.event_tx`, plus unit regression test `retry_buffered_subagents_does_not_self_deadlock_when_event_channel_is_full`.
- **After fix:** **30/30 ok** on `backpressure_retry_buffered_subagents_self_deadlock` and **20/20 ok** on `backpressure_multichannel_storm_real_sqlite` (`event_tx` cap 32 + `acknowledged_event_tx` cap 1 + `cancellation_inbox` cap 1 under `fs-delay=100‰`).

### Part B — Two-machine real HTTP Anthropic SSE & Streamable HTTP MCP (`http_provider_hangs.rs`)

Exercised Phoenix's real `LlmServiceImpl` (`reqwest` + Anthropic `SseParser` + `StreamAccumulator` + `LlmAttemptDeadline`) and real `McpClientManager` (Streamable HTTP JSON-RPC) against `mock_provider_server.py` on `[machine.provider]`.

| Probe | Fault / Stall | Result | Key Measurement / Finding |
| --- | --- | --- | --- |
| `http_llm_mid_stream_stall_stop_aborts_promptly` | 15m open-socket stall after partial delta + Stop | **1/1 ok** | Stop aborted stalled `reqwest` SSE socket in **`0.83 ms`** virtual time; 0 truncated text leaked; follow-up turn succeeded |
| `http_llm_mid_stream_stall_times_out_cleanly` | 15m open-socket stall, no Stop | **1/1 ok** | Settled to `Error` after **`1,806.1 s` (30.1 min)** virtual time (`3 × 10m DEFAULT_LLM_ATTEMPT_DEADLINE` + backoff) in ~15s wall time; follow-up succeeded |
| `http_mcp_stall_stop_and_timeout_liveness` | 15m stalled HTTP MCP `tools/call` | **1/1 ok** | Stop aborted stalled MCP call in **`21.62 ms`**; 15s `tool_call_timeout` fired cleanly and fed tool error back to LLM |
| `http_llm_sse_and_mcp_under_net_faults` (`--faults net`) | `net-chunk-max=4`, `net-reset-permille=35` | **25/25 ok** | Zero corrupted multi-byte UTF-8 (`🦀🔥日本語`), zero malformed SSE frames, clean post-settle MCP+SSE turn |
| `http_llm_sse_and_mcp_under_net_faults` (`--faults net,pause,partition`) | 42 partitions, 1,191 pauses, 101 held frames | **25/25 ok** | Clean degradation/recovery across partitions and pauses; zero hung actors |

**Actionable observation on stalled SSE streams:** Because `anthropic.rs` sets a 10-minute total `.timeout(Duration::from_mins(10))` with **no per-chunk `read_timeout`**, and `LlmError::timed_out` auto-retries up to 3 attempts, a silently hung or partitioned half-open provider socket keeps a conversation waiting for **30.1 minutes** unless the user presses Stop (which works in < 1 ms). Adding a per-chunk stream idle timeout (`read_timeout`) to `phoenix-llm` would turn 30-minute silent stalls into fast recoveries.
