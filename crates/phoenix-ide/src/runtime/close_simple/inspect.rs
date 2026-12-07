//! Worktree inspection for the re-runnable Close core (REQ-WL-002).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use super::{Blocker, BlockerKind, WorktreeTarget};

const GIT_CONFIG: &[(&str, &str)] = &[
    ("core.fsmonitor", "false"),
    ("core.untrackedCache", "false"),
    ("status.showUntrackedFiles", "all"),
];

const REPOSITORY_ENV: &[&str] = &[
    "GIT_DIR",
    "GIT_WORK_TREE",
    "GIT_COMMON_DIR",
    "GIT_INDEX_FILE",
    "GIT_OBJECT_DIRECTORY",
    "GIT_ALTERNATE_OBJECT_DIRECTORIES",
    "GIT_NAMESPACE",
    "GIT_CEILING_DIRECTORIES",
];

const DURABLE_REFS: &[&str] = &["refs/heads", "refs/remotes", "refs/tags", "refs/stash"];

fn git(dir: &Path, args: &[&str]) -> Result<Vec<u8>, String> {
    let mut command = phoenix_core::git::command_with_config(GIT_CONFIG);
    for key in REPOSITORY_ENV {
        command.env_remove(key);
    }
    let output = command
        .arg("--no-optional-locks")
        .args(args)
        .current_dir(dir)
        .stdin(std::process::Stdio::null())
        .output()
        .map_err(|error| format!("git {}: {error}", args.join(" ")))?;
    if output.status.success() {
        Ok(output.stdout)
    } else {
        Err(format!(
            "git {} exited {}: {}",
            args.join(" "),
            output.status,
            String::from_utf8_lossy(&output.stderr).trim()
        ))
    }
}

fn blocker(
    scope: &str,
    kind: BlockerKind,
    item: impl Into<String>,
    detail: Option<String>,
) -> Blocker {
    Blocker {
        scope: scope.to_string(),
        kind,
        item: item.into(),
        detail,
    }
}

fn incomplete(scope: &str, path: &Path, error: String) -> Vec<Blocker> {
    vec![blocker(
        scope,
        BlockerKind::InspectionIncomplete,
        path.display().to_string(),
        Some(error),
    )]
}

/// Every blocker in the worktree at `path`, never only the first.
pub(crate) fn inspect_worktree(scope: &str, path: &Path) -> Vec<Blocker> {
    let dot_git = path.join(".git");
    match dot_git.symlink_metadata() {
        Ok(meta) if meta.is_file() => {}
        Ok(_) => {
            return incomplete(
                scope,
                path,
                format!(
                    "{} is not a linked worktree; Close never deletes a repository checkout",
                    path.display()
                ),
            );
        }
        Err(error) => {
            return incomplete(
                scope,
                path,
                format!(
                    "{} is not a linked worktree (stat {}: {error})",
                    path.display(),
                    dot_git.display()
                ),
            );
        }
    }
    let status = match git(
        path,
        &[
            "status",
            "--porcelain=v2",
            "-z",
            "--ignored=matching",
            "--untracked-files=normal",
            "--ignore-submodules=none",
        ],
    ) {
        Ok(status) => status,
        Err(error) => return incomplete(scope, path, error),
    };
    let mut blockers = parse_status(scope, path, &status);

    match git(path, &["ls-files", "-v", "-z"]) {
        Ok(listing) => {
            for entry in listing.split(|b| *b == 0).filter(|e| e.len() > 2) {
                let tag = entry[0];
                if tag.is_ascii_lowercase() || tag == b'S' {
                    blockers.push(blocker(
                        scope,
                        BlockerKind::HiddenIndexFlag,
                        String::from_utf8_lossy(&entry[2..]),
                        Some("assume-unchanged or skip-worktree hides this path's state".into()),
                    ));
                }
            }
        }
        Err(error) => blockers.extend(incomplete(scope, path, error)),
    }

    // An unborn HEAD fails rev-parse and has no commit to lose.
    if let Ok(head) = git(path, &["rev-parse", "--verify", "--quiet", "HEAD^{commit}"]) {
        let head = String::from_utf8_lossy(&head).trim().to_string();
        blockers.extend(unreachable(scope, path, &head));
    }
    blockers
}

fn unreachable(scope: &str, git_dir_or_worktree: &Path, commit: &str) -> Vec<Blocker> {
    let mut args = vec![
        "for-each-ref",
        "--count=1",
        "--format=%(refname)",
        "--contains",
        commit,
    ];
    args.extend_from_slice(DURABLE_REFS);
    match git(git_dir_or_worktree, &args) {
        Ok(found) if !found.iter().all(u8::is_ascii_whitespace) => Vec::new(),
        Ok(_) => vec![blocker(
            scope,
            BlockerKind::UnreachableCommit,
            commit,
            Some("not reachable from any branch, remote-tracking ref, tag, or stash".into()),
        )],
        Err(error) => incomplete(scope, git_dir_or_worktree, error),
    }
}

#[derive(Default)]
struct Group {
    entries: u64,
    bytes: u64,
}

fn parse_status(scope: &str, root: &Path, status: &[u8]) -> Vec<Blocker> {
    let mut blockers = Vec::new();
    let mut untracked: BTreeMap<String, Group> = BTreeMap::new();
    let mut ignored: BTreeMap<String, Group> = BTreeMap::new();
    let mut records = status.split(|b| *b == 0).filter(|r| !r.is_empty());
    while let Some(record) = records.next() {
        let text = String::from_utf8_lossy(record);
        let mut fields = text.splitn(2, ' ');
        let tag = fields.next().unwrap_or_default();
        let rest = fields.next().unwrap_or_default();
        match tag {
            "1" | "2" | "u" => {
                // 1 XY sub mH mI mW hH hI path; 2 adds Xscore; u has three modes and hashes.
                let path_field = match tag {
                    "1" => 7,
                    "2" => 8,
                    _ => 9,
                };
                let parts: Vec<&str> = rest.splitn(path_field + 1, ' ').collect();
                let xy = parts.first().copied().unwrap_or("..");
                let sub = parts.get(1).copied().unwrap_or("N...");
                let path = parts.get(path_field).copied().unwrap_or("").to_string();
                if tag == "2" {
                    records.next(); // original path of a rename
                }
                if tag == "u" {
                    blockers.push(blocker(scope, BlockerKind::Conflicted, path, None));
                    continue;
                }
                if sub.starts_with('S') && sub != "S..." {
                    blockers.push(blocker(
                        scope,
                        BlockerKind::SubmoduleState,
                        path.clone(),
                        Some(format!("submodule state {sub}")),
                    ));
                }
                let mut xy = xy.chars();
                if xy.next().is_some_and(|x| x != '.') {
                    blockers.push(blocker(
                        scope,
                        BlockerKind::StagedChange,
                        path.clone(),
                        None,
                    ));
                }
                if xy.next().is_some_and(|y| y != '.') && !sub.starts_with('S') {
                    blockers.push(blocker(scope, BlockerKind::UnstagedChange, path, None));
                }
            }
            "?" => add_to_group(&mut untracked, root, rest),
            "!" => add_to_group(&mut ignored, root, rest),
            _ => {}
        }
    }
    for (kind, groups) in [
        (BlockerKind::Untracked, untracked),
        (BlockerKind::Ignored, ignored),
    ] {
        for (top, group) in groups {
            blockers.push(blocker(
                scope,
                kind,
                top,
                Some(format!("{} entries, {} bytes", group.entries, group.bytes)),
            ));
        }
    }
    blockers
}

fn add_to_group(groups: &mut BTreeMap<String, Group>, root: &Path, relative: &str) {
    let (entries, bytes) = measure(&root.join(relative.trim_end_matches('/')));
    let group = groups.entry(relative.to_string()).or_default();
    group.entries += entries;
    group.bytes += bytes;
}

fn measure(path: &Path) -> (u64, u64) {
    let Ok(metadata) = path.symlink_metadata() else {
        return (1, 0);
    };
    if !metadata.is_dir() {
        return (1, metadata.len());
    }
    let mut totals = (0, 0);
    let mut stack = vec![path.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let Ok(metadata) = entry.path().symlink_metadata() else {
                continue;
            };
            totals.0 += 1;
            if metadata.is_dir() {
                stack.push(entry.path());
            } else {
                totals.1 += metadata.len();
            }
        }
    }
    totals
}

/// `path` with its deepest existing ancestor resolved, so a moved or deleted
/// worktree compares equal to the realpath Git recorded for it.
pub(super) fn canonical_location(path: &Path) -> PathBuf {
    let mut suffix = Vec::new();
    let mut current = path;
    loop {
        if let Ok(resolved) = current.canonicalize() {
            return suffix
                .iter()
                .rev()
                .fold(resolved, |acc, part| acc.join(part));
        }
        match (current.parent(), current.file_name()) {
            (Some(parent), Some(name)) => {
                suffix.push(name.to_os_string());
                current = parent;
            }
            _ => return path.to_path_buf(),
        }
    }
}

/// The common Git directory of the repository or Git dir rooted at `repository`.
/// Accepts worktree roots (normal checkouts and linked worktrees) as well as
/// direct Git directories (bare repos, `--separate-git-dir`, and submodule
/// common dirs under `.git/modules/`), while rejecting subdirectories of an
/// enclosing Git repository so a non-Git directory cannot silently walk up.
pub(super) fn common_dir(repository: &Path) -> Result<PathBuf, String> {
    let output = git(
        repository,
        &[
            "rev-parse",
            "--path-format=absolute",
            "--git-dir",
            "--git-common-dir",
        ],
    )?;
    let text = String::from_utf8_lossy(&output);
    let mut lines = text.lines();
    let git_dir = lines.next().ok_or_else(|| {
        format!(
            "git rev-parse returned no git-dir for {}",
            repository.display()
        )
    })?;
    let common = lines.next().ok_or_else(|| {
        format!(
            "git rev-parse returned no common dir for {}",
            repository.display()
        )
    })?;
    let canonical_repo = canonical_location(repository);
    if canonical_location(Path::new(git_dir)) == canonical_repo {
        return Ok(PathBuf::from(common));
    }
    let toplevel = git(
        repository,
        &["rev-parse", "--path-format=absolute", "--show-toplevel"],
    )?;
    let toplevel = String::from_utf8_lossy(&toplevel);
    let toplevel = toplevel.trim();
    if canonical_location(Path::new(toplevel)) != canonical_repo {
        return Err(format!(
            "{} is not a Git repository root (enclosing repository is {})",
            repository.display(),
            toplevel
        ));
    }
    Ok(PathBuf::from(common))
}

fn registered_worktree_path(admin_dir: &Path) -> Option<PathBuf> {
    let (_, bytes) =
        phoenix_core::git::read_worktree_registration_file(&admin_dir.join("gitdir")).ok()?;
    let recorded = PathBuf::from(String::from_utf8(bytes).ok()?.trim());
    let dot_git = if recorded.is_absolute() {
        recorded
    } else {
        admin_dir.join(recorded)
    };
    dot_git.parent().map(Path::to_path_buf)
}

/// REQ-WL-002c: a worktree missing from both locations loses nothing unless its
/// registered HEAD commit is unreachable.
pub(super) fn missing_worktree(target: &WorktreeTarget) -> Vec<Blocker> {
    let Some(admin_dir) = &target.admin_dir else {
        return Vec::new();
    };
    match super::path_exists(admin_dir) {
        Ok(false) => return Vec::new(),
        Err(error) => {
            return incomplete(
                &target.scope,
                admin_dir,
                format!("stat registration: {error}"),
            );
        }
        Ok(true) => {}
    }
    let head = match phoenix_core::git::read_worktree_registration_file(&admin_dir.join("HEAD")) {
        Ok((_, bytes)) => String::from_utf8_lossy(&bytes).trim().to_string(),
        Err(error) => {
            return incomplete(&target.scope, admin_dir, format!("read HEAD: {error}"));
        }
    };
    let commit = match head.strip_prefix("ref: ") {
        Some(reference) => match git(admin_dir, &["rev-parse", "--verify", "--quiet", reference]) {
            Ok(commit) => String::from_utf8_lossy(&commit).trim().to_string(),
            // A branch that no longer resolves has no commit to lose.
            Err(_) => return Vec::new(),
        },
        None => head,
    };
    unreachable(&target.scope, admin_dir, &commit)
}

/// Remove the exact registration of `target`, only when it still names the
/// target's original path.
pub(super) fn remove_registration(target: &WorktreeTarget) -> Result<(), String> {
    let Some(admin_dir) = &target.admin_dir else {
        return Ok(());
    };
    match super::path_exists(admin_dir) {
        Ok(false) => return Ok(()),
        Err(error) => return Err(format!("stat registration: {error}")),
        Ok(true) => {}
    }
    let registered = registered_worktree_path(admin_dir)
        .ok_or_else(|| "worktree registration has no readable gitdir".to_string())?;
    if canonical_location(&registered) != canonical_location(&target.original) {
        return Err(format!(
            "registration names {}, not {}; left in place",
            registered.display(),
            target.original.display()
        ));
    }
    std::fs::remove_dir_all(admin_dir).map_err(|error| format!("remove registration: {error}"))
}
