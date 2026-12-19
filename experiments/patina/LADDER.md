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

