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
