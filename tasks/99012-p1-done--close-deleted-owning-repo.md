# Allow Close to Succeed When Both Worktree and Owning Repository Are Deleted From Disk

## Problem

Closing an Open conversation whose allocated worktree (`<repo>/.phoenix/worktrees/<id>`) and owning repository directory (`<repo>`) have both been deleted from disk fails permanently with HTTP 409 `close_blocked`:

```
inspection incomplete <repo>/.phoenix/worktrees/<id> (git rev-parse --path-format=absolute --git-common-dir: No such file or directory (os error 2))
```

In `crates/phoenix-ide/src/runtime/close_simple/host.rs`, `registration_naming` derives `<repo>` via three `.parent()` calls and unconditionally invokes `inspect::common_dir(repository)?`. When `<repo>` no longer exists (`ErrorKind::NotFound`), `git` fails with `os error 2` and `registration_naming` surfaces `BlockerKind::InspectionIncomplete`, permanently wedging Close even though neither the worktree, nor `<repo>/.git/worktrees/`, nor the repository's object store exists on disk.

Related edge cases in `close_simple`:
- `WorktreeTarget.admin_dir` currently uses a sentinel path (`original.with_extension("closing-unregistered")`) instead of `Option<PathBuf>`.
- `locate()` and `admin_dir()` collapse all `symlink_metadata()` errors (including `PermissionDenied` / `NotADirectory`) into absence rather than distinguishing `ErrorKind::NotFound` from inaccessible paths (`REQ-PROJ-028a`).
- `admin_dir()` skips an existing worktree directory that lacks `.git`, allowing `inspect_worktree()` to walk up into an enclosing repo.
- `registration_naming()` does not validate the `<repo>/.phoenix/worktrees/<name>` layout, silently drops `read_dir` / `gitdir` read errors via `.flatten()` / `.is_ok_and()`, and does not verify `--show-toplevel` matches `repository` (so an existing non-git directory inside an ancestor git repo could walk up to the ancestor).
- `deleted_worktrees` reports `worktrees.len()` instead of `moved.len()`, claiming a missing worktree was deleted.

## Plan

1. **Specs (`specs/work-lifecycle/`)**
   - Update `requirements.md` (`REQ-WL-002c`) to specify that when a registered worktree is missing from both its original and retirement paths AND its owning repository directory under `<repo>/.phoenix/worktrees/<name>` is absent (`NotFound`), Close treats the worktree and registration as already gone and continues retirement; when the worktree path or a still-present owning repository cannot be inspected (permissions, I/O error, non-Git directory, dangling symlink, unrecognized layout), Close blocks with `inspection_incomplete`.
   - Reconcile `work-lifecycle.allium` (`current_blockers` helper) and `executive.md` (Missing worktree row), and validate Allium syntax if `allium` CLI is available.

2. **Code (`crates/phoenix-ide/src/runtime/close_simple/`)**
   - Change `WorktreeTarget.admin_dir` from `PathBuf` to `Option<PathBuf>`, removing the `closing-unregistered` sentinel path.
   - Add a `path_exists(path) -> Result<bool, io::Error>` helper that treats only `ErrorKind::NotFound` as `Ok(false)` and surfaces `PermissionDenied`, `NotADirectory`, and other I/O errors as `Err` (`BlockerKind::InspectionIncomplete`).
   - Update `locate()`, `inspect_targets()`, `move_aside()`, and move-back in `close_simple.rs` to use `path_exists` and return `CloseOutcome::Closed { deleted_worktrees: moved.len() }`.
   - Update `admin_dir()` in `host.rs` to:
     - Distinguish absent (`NotFound`) from inaccessible (`PermissionDenied` / other I/O error) for both `original` and `retirement`.
     - Fail closed when `original` or `retirement` exists on disk without a regular `.git` file (`gitdir: ...`), reading via `phoenix_core::git::read_worktree_registration_file`.
     - Only invoke `registration_naming(original)` when both `original` and `retirement` are genuinely `NotFound`.
   - Update `registration_naming()` in `host.rs` to:
     - Validate the Phoenix `<repo>/.phoenix/worktrees/<name>` layout; fail closed for unrecognized layouts.
     - Check `path_exists(repository)`:
       - `Ok(false)` (`NotFound`): log at `debug` level and return `Ok(None)`.
       - `Err(e)`: fail closed with `Err(...)`.
       - `Ok(true)`: resolve `inspect::common_dir(repository)` (which checks both `--show-toplevel` matching `repository` and `--git-common-dir`, so an existing non-git directory, dangling symlink, unreadable repo, or subdir of an ancestor repo fails closed), scan `<common>/worktrees` without swallowing non-`NotFound` I/O errors, and resolve relative or absolute `gitdir` pointers.
   - Update `inspect::missing_worktree()` and `inspect::remove_registration()` in `inspect.rs` for `Option<PathBuf>` `admin_dir`, explicit `NotFound` vs I/O error handling, and relative `gitdir` resolution.

3. **Regression Tests (`close_simple/host_tests.rs` & `close_simple/tests.rs`)**
   - Closing a conversation whose worktree AND owning repository directory were deleted from disk succeeds cleanly (`CloseResult::Closed { deleted_worktrees: 0 }`), moves the conversation to History, and retires its `WorkScope`.
   - Missing worktree whose owning repo still exists with an unreachable registered HEAD commit still blocks with `UnreachableCommit`.
   - Missing worktree whose owning repo still exists as a non-Git directory (including inside an ancestor Git repo), regular file, dangling symlink, or unreadable (`chmod 000`) directory still fails closed with `InspectionIncomplete`.
   - Missing worktree outside `<repo>/.phoenix/worktrees/<name>` layout still fails closed with `InspectionIncomplete`.
   - Inaccessible worktree parent (`chmod 000`, `PermissionDenied`) fails closed with `InspectionIncomplete` rather than treating the worktree as missing.
   - Existing worktree directory whose `.git` file was removed fails closed with `InspectionIncomplete`.

4. **Validation, PR, CI & Adversarial Review**
   - Fetch latest `origin/main` and branch cleanly from it.
   - Run focused Close tests and `./dev.py check`, fixing any issues until green.
   - Push branch, open PR against `scottopell/phoenix-ide`, monitor hosted CI until every required check passes on the exact head SHA.
   - Run an independent adversarial review on the exact head, address any valid findings or PR/Codex comments, and re-verify CI green.
   - Do not merge, deploy, release, or touch `/home/bits/dev/phoenix-ide`.
