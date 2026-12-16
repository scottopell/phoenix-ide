//! Re-runnable Close core (ADR-300, REQ-WL-002 family).
//!
//! Every call works from current filesystem and Git state and retains nothing
//! between calls. Callers supply the conversation's owned processes and an
//! external-writer probe; this module owns inspection, the move-aside, the
//! recheck, deletion, and move-back.

mod host;
mod inspect;
#[cfg(test)]
mod tests;
mod writer_scan;

use std::path::{Path, PathBuf};

#[cfg(test)]
pub(crate) use host::tests::accept_live_turn;
#[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
pub(crate) use host::tests::{FixtureBashCheckpoints, FixtureBashSeal};
pub(crate) use host::{closed_message, CloseError, CloseResult};
pub(crate) use inspect::inspect_worktree;

/// One Git worktree registered to an attached `WorkScope`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct WorktreeTarget {
    pub scope: String,
    pub original: PathBuf,
    /// Phoenix-private location on the same filesystem as `original`.
    pub retirement: PathBuf,
    /// The worktree's administrative directory (`<common>/worktrees/<name>`),
    /// when present on disk or named by the worktree's `.git` file.
    pub admin_dir: Option<PathBuf>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum BlockerKind {
    StagedChange,
    UnstagedChange,
    Conflicted,
    /// Untracked content, one blocker per untracked root.
    Untracked,
    /// Ignored content (including build output), one blocker per ignored root.
    Ignored,
    SubmoduleState,
    /// An index entry marked assume-unchanged or skip-worktree hides its state.
    HiddenIndexFlag,
    UnreachableCommit,
    ExternalWriter,
    InspectionIncomplete,
    OwnedProcessStopFailed,
    RetirementPathOccupied,
    /// Another participant of the aggregate has a running turn.
    ConversationWorking,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub(crate) struct Blocker {
    pub scope: String,
    pub kind: BlockerKind,
    /// Path (relative to the worktree), commit, PID, or location.
    pub item: String,
    pub detail: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub(crate) struct RunningOwnedProcess {
    pub scope: String,
    pub kind: String,
    pub identity: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum CloseOutcome {
    Closed {
        deleted_worktrees: usize,
    },
    Blocked {
        blockers: Vec<Blocker>,
        running_owned_processes: Vec<RunningOwnedProcess>,
    },
}

/// The conversation's own execution resources (Bash, tmux, PTY, browser).
pub(crate) trait OwnedProcesses {
    fn running(&self) -> Vec<RunningOwnedProcess>;
    /// Stop every owned process except the tool call that requested Close.
    fn stop_all(&self) -> Result<(), String>;
}

/// Positive evidence that a process outside the conversation holds write
/// authority inside `path`. Gaps are logged by the probe, never returned.
pub(crate) trait WriterProbe {
    fn positive_writers(&self, path: &Path) -> Vec<WriterEvidence>;
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct WriterEvidence {
    pub pid: u32,
    pub executable: Option<String>,
    pub matched_path: PathBuf,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Location {
    Original,
    Retirement,
    Missing,
}

/// Distinguish genuine absence (`NotFound`) from inaccessible or ambiguous paths
/// (`PermissionDenied`, `NotADirectory`, I/O errors) without following a final symlink.
pub(super) fn path_exists(path: &Path) -> Result<bool, std::io::Error> {
    match path.symlink_metadata() {
        Ok(_) => Ok(true),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error),
    }
}

fn locate(target: &WorktreeTarget) -> Result<Location, Blocker> {
    let incomplete = |path: &Path, error: std::io::Error| Blocker {
        scope: target.scope.clone(),
        kind: BlockerKind::InspectionIncomplete,
        item: path.display().to_string(),
        detail: Some(format!("stat worktree: {error}")),
    };
    if path_exists(&target.original).map_err(|error| incomplete(&target.original, error))? {
        Ok(Location::Original)
    } else if path_exists(&target.retirement)
        .map_err(|error| incomplete(&target.retirement, error))?
    {
        Ok(Location::Retirement)
    } else {
        Ok(Location::Missing)
    }
}

/// Run one complete Close over `targets`.
pub(crate) fn close_worktrees(
    targets: &[WorktreeTarget],
    processes: &dyn OwnedProcesses,
    probe: &dyn WriterProbe,
) -> CloseOutcome {
    let blocked = |blockers: Vec<Blocker>| CloseOutcome::Blocked {
        blockers,
        running_owned_processes: processes.running(),
    };

    let blockers = inspect_targets(targets);
    if !blockers.is_empty() {
        return blocked(blockers);
    }

    if let Err(error) = processes.stop_all() {
        return blocked(vec![Blocker {
            scope: String::new(),
            kind: BlockerKind::OwnedProcessStopFailed,
            item: "owned processes".into(),
            detail: Some(error),
        }]);
    }

    let (moved, mut blockers) = move_aside(targets);
    if blockers.is_empty() {
        blockers = recheck_moved(&moved, probe);
    }
    if !blockers.is_empty() {
        for target in &moved {
            if matches!(path_exists(&target.original), Ok(false))
                && std::fs::rename(&target.retirement, &target.original).is_ok()
            {
                continue;
            }
            blockers.push(occupied(target));
        }
        return blocked(blockers);
    }

    let deleted_worktrees = moved.len();
    let residual = delete_moved(targets, &moved);
    if residual.is_empty() {
        CloseOutcome::Closed { deleted_worktrees }
    } else {
        blocked(residual)
    }
}

fn inspect_targets(targets: &[WorktreeTarget]) -> Vec<Blocker> {
    let mut blockers = Vec::new();
    for target in targets {
        match locate(target) {
            Ok(Location::Original) => {
                match path_exists(&target.retirement) {
                    Ok(true) => blockers.push(occupied(target)),
                    Ok(false) => {}
                    Err(error) => blockers.push(Blocker {
                        scope: target.scope.clone(),
                        kind: BlockerKind::InspectionIncomplete,
                        item: target.retirement.display().to_string(),
                        detail: Some(format!("stat retirement path: {error}")),
                    }),
                }
                blockers.extend(inspect_worktree(&target.scope, &target.original));
            }
            Ok(Location::Retirement) => {
                blockers.extend(inspect_worktree(&target.scope, &target.retirement));
            }
            Ok(Location::Missing) => blockers.extend(inspect::missing_worktree(target)),
            Err(blocker) => blockers.push(blocker),
        }
    }
    blockers
}

/// Returns the targets now at their retirement path, and a blocker if a move failed.
fn move_aside(targets: &[WorktreeTarget]) -> (Vec<&WorktreeTarget>, Vec<Blocker>) {
    let mut moved = Vec::new();
    for target in targets {
        match locate(target) {
            Ok(Location::Original) => {
                if let Err(error) = std::fs::rename(&target.original, &target.retirement) {
                    let blocker = Blocker {
                        scope: target.scope.clone(),
                        kind: BlockerKind::InspectionIncomplete,
                        item: target.original.display().to_string(),
                        detail: Some(format!("move aside failed: {error}")),
                    };
                    return (moved, vec![blocker]);
                }
                moved.push(target);
            }
            Ok(Location::Retirement) => moved.push(target),
            Ok(Location::Missing) => {}
            Err(blocker) => return (moved, vec![blocker]),
        }
    }
    (moved, Vec::new())
}

fn recheck_moved(moved: &[&WorktreeTarget], probe: &dyn WriterProbe) -> Vec<Blocker> {
    let mut blockers = Vec::new();
    for target in moved {
        for writer in probe.positive_writers(&target.retirement) {
            blockers.push(Blocker {
                scope: target.scope.clone(),
                kind: BlockerKind::ExternalWriter,
                item: writer.pid.to_string(),
                detail: Some(format!(
                    "{} holds {}",
                    writer.executable.as_deref().unwrap_or("unknown executable"),
                    writer.matched_path.display()
                )),
            });
        }
        blockers.extend(inspect_worktree(&target.scope, &target.retirement));
    }
    blockers
}

fn delete_moved(targets: &[WorktreeTarget], moved: &[&WorktreeTarget]) -> Vec<Blocker> {
    let mut residual = Vec::new();
    for target in moved {
        if let Err(error) = std::fs::remove_dir_all(&target.retirement) {
            residual.push(Blocker {
                scope: target.scope.clone(),
                kind: BlockerKind::InspectionIncomplete,
                item: target.retirement.display().to_string(),
                detail: Some(format!("delete failed: {error}")),
            });
        }
    }
    for target in targets {
        if let Err(error) = inspect::remove_registration(target) {
            residual.push(Blocker {
                scope: target.scope.clone(),
                kind: BlockerKind::InspectionIncomplete,
                item: target
                    .admin_dir
                    .as_deref()
                    .unwrap_or(&target.original)
                    .display()
                    .to_string(),
                detail: Some(error),
            });
        }
    }
    residual
}

fn occupied(target: &WorktreeTarget) -> Blocker {
    Blocker {
        scope: target.scope.clone(),
        kind: BlockerKind::RetirementPathOccupied,
        item: target.retirement.display().to_string(),
        detail: Some(format!(
            "worktree is at {} and its original path {} is occupied; nothing was deleted",
            target.retirement.display(),
            target.original.display()
        )),
    }
}
