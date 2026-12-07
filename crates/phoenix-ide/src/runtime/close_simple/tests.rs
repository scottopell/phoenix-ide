use std::cell::{Cell, RefCell};
use std::path::{Path, PathBuf};

use super::*;

type StopHook = RefCell<Option<Box<dyn Fn()>>>;
type ProbeHook = RefCell<Option<Box<dyn Fn(&Path)>>>;

fn run(dir: &Path, args: &[&str]) -> String {
    let output = phoenix_core::git::test_command(&[
        ("user.name", "Phoenix Test"),
        ("user.email", "test@example.invalid"),
        ("commit.gpgsign", "false"),
    ])
    .args(args)
    .current_dir(dir)
    .output()
    .expect("spawn git");
    assert!(
        output.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).trim().to_string()
}

struct Fixture {
    _tmp: tempfile::TempDir,
    repo: PathBuf,
    target: WorktreeTarget,
}

impl Fixture {
    /// A main repository with one commit on `main`, `.gitignore` ignoring
    /// `target/`, and a detached linked worktree at that commit.
    fn new() -> Self {
        let tmp = tempfile::tempdir().expect("tempdir");
        let root = tmp.path().canonicalize().expect("canonical tempdir");
        let repo = root.join("repo");
        std::fs::create_dir(&repo).unwrap();
        run(&repo, &["init", "-q", "-b", "main"]);
        std::fs::write(repo.join("lib.rs"), "fn main() {}\n").unwrap();
        std::fs::write(repo.join(".gitignore"), "target/\n").unwrap();
        run(&repo, &["add", "."]);
        run(&repo, &["commit", "-q", "-m", "init"]);
        let original = root.join("wt");
        run(
            &repo,
            &[
                "worktree",
                "add",
                "-q",
                "--detach",
                original.to_str().unwrap(),
            ],
        );
        let admin_dir = repo.join(".git/worktrees/wt");
        assert!(admin_dir.exists());
        let target = WorktreeTarget {
            scope: "scope-1".into(),
            original,
            retirement: root.join(".retired-wt"),
            admin_dir: Some(admin_dir),
        };
        Self {
            _tmp: tmp,
            repo,
            target,
        }
    }

    fn wt(&self) -> &Path {
        &self.target.original
    }
}

#[derive(Default)]
struct FakeProcesses {
    running: Vec<RunningOwnedProcess>,
    stopped: Cell<bool>,
    fail_stop: bool,
    on_stop: StopHook,
}

impl OwnedProcesses for FakeProcesses {
    fn running(&self) -> Vec<RunningOwnedProcess> {
        if self.stopped.get() {
            Vec::new()
        } else {
            self.running.clone()
        }
    }
    fn stop_all(&self) -> Result<(), String> {
        if self.fail_stop {
            return Err("tmux did not stop".into());
        }
        if let Some(hook) = self.on_stop.borrow().as_ref() {
            hook();
        }
        self.stopped.set(true);
        Ok(())
    }
}

#[derive(Default)]
struct FakeProbe {
    writers: Vec<WriterEvidence>,
    on_probe: ProbeHook,
}

impl WriterProbe for FakeProbe {
    fn positive_writers(&self, path: &Path) -> Vec<WriterEvidence> {
        if let Some(hook) = self.on_probe.borrow().as_ref() {
            hook(path);
        }
        self.writers.clone()
    }
}

fn blockers(outcome: &CloseOutcome) -> &[Blocker] {
    match outcome {
        CloseOutcome::Blocked { blockers, .. } => blockers,
        CloseOutcome::Closed { .. } => panic!("expected Blocked, got Closed"),
    }
}

fn kinds(outcome: &CloseOutcome) -> Vec<(BlockerKind, String)> {
    blockers(outcome)
        .iter()
        .map(|b| (b.kind, b.item.clone()))
        .collect()
}

#[test]
fn clean_detached_worktree_closes_and_removes_registration() {
    let f = Fixture::new();
    let processes = FakeProcesses::default();
    let outcome = close_worktrees(
        std::slice::from_ref(&f.target),
        &processes,
        &FakeProbe::default(),
    );
    assert_eq!(
        outcome,
        CloseOutcome::Closed {
            deleted_worktrees: 1
        }
    );
    assert!(!f.wt().exists());
    assert!(!f.target.retirement.exists());
    assert!(!f.target.admin_dir.as_ref().unwrap().exists());
    assert!(processes.stopped.get());
    assert!(!run(&f.repo, &["worktree", "list"]).contains("wt"));
}

#[test]
fn blocked_close_has_no_effects_and_lists_every_blocker_and_running_process() {
    let f = Fixture::new();
    std::fs::write(f.wt().join("lib.rs"), "changed\n").unwrap();
    std::fs::write(f.wt().join("notes.md"), "untracked\n").unwrap();
    std::fs::create_dir_all(f.wt().join("target/debug/deps")).unwrap();
    std::fs::write(f.wt().join("target/debug/deps/a.rlib"), vec![0u8; 100]).unwrap();
    std::fs::write(f.wt().join("target/debug/b.d"), vec![0u8; 20]).unwrap();
    let processes = FakeProcesses {
        running: vec![RunningOwnedProcess {
            scope: "scope-1".into(),
            kind: "bash".into(),
            identity: "cargo build".into(),
        }],
        ..FakeProcesses::default()
    };
    let outcome = close_worktrees(
        std::slice::from_ref(&f.target),
        &processes,
        &FakeProbe::default(),
    );
    let found = kinds(&outcome);
    assert!(
        found.contains(&(BlockerKind::UnstagedChange, "lib.rs".into())),
        "{found:?}"
    );
    assert!(
        found.contains(&(BlockerKind::Untracked, "notes.md".into())),
        "{found:?}"
    );
    assert!(
        found.contains(&(BlockerKind::Ignored, "target/".into())),
        "{found:?}"
    );
    let ignored = blockers(&outcome)
        .iter()
        .find(|b| b.kind == BlockerKind::Ignored)
        .unwrap();
    assert_eq!(ignored.detail.as_deref(), Some("4 entries, 120 bytes"));
    match &outcome {
        CloseOutcome::Blocked {
            running_owned_processes,
            ..
        } => assert_eq!(running_owned_processes.len(), 1),
        CloseOutcome::Closed { .. } => unreachable!(),
    }
    assert!(
        !processes.stopped.get(),
        "a blocked Close must not stop processes"
    );
    assert!(f.wt().join("lib.rs").exists());
    assert!(f.target.admin_dir.as_ref().unwrap().exists());
}

#[test]
fn blockers_name_the_ignored_or_untracked_root_not_its_tracked_parent() {
    let f = Fixture::new();
    std::fs::write(f.wt().join(".gitignore"), "target/\nnode_modules/\n*.log\n").unwrap();
    run(f.wt(), &["add", ".gitignore"]);
    run(
        f.wt(),
        &[
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@t",
            "commit",
            "-q",
            "-m",
            "ignore",
        ],
    );
    std::fs::create_dir_all(f.wt().join("ui/src")).unwrap();
    std::fs::write(f.wt().join("ui/src/app.ts"), "tracked\n").unwrap();
    run(f.wt(), &["add", "ui"]);
    run(
        f.wt(),
        &[
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@t",
            "commit",
            "-q",
            "-m",
            "ui",
        ],
    );
    std::fs::create_dir_all(f.wt().join("ui/node_modules/pkg")).unwrap();
    std::fs::write(f.wt().join("ui/node_modules/pkg/index.js"), "x").unwrap();
    std::fs::write(f.wt().join("ui/src/debug.log"), "x").unwrap();
    std::fs::write(f.wt().join("ui/src/new.ts"), "x").unwrap();
    std::fs::create_dir_all(f.wt().join("scratch/deep")).unwrap();
    std::fs::write(f.wt().join("scratch/deep/a"), "x").unwrap();
    let outcome = close_worktrees(
        std::slice::from_ref(&f.target),
        &FakeProcesses::default(),
        &FakeProbe::default(),
    );
    let found: Vec<_> = kinds(&outcome)
        .into_iter()
        .filter(|(kind, _)| matches!(kind, BlockerKind::Ignored | BlockerKind::Untracked))
        .collect();
    let expected = vec![
        (BlockerKind::Ignored, "ui/node_modules/".into()),
        (BlockerKind::Ignored, "ui/src/debug.log".into()),
        (BlockerKind::Untracked, "scratch/".into()),
        (BlockerKind::Untracked, "ui/src/new.ts".into()),
    ];
    assert_eq!(found.len(), expected.len(), "{found:?}");
    for item in &expected {
        assert!(
            found.contains(item),
            "missing {item:?} in {found:?}; a tracked parent such as ui/ is never a blocker item"
        );
    }
}

#[test]
fn closed_message_says_what_was_deleted() {
    assert!(super::closed_message(0).contains("there was no worktree, so nothing was deleted"));
    assert!(super::closed_message(1).contains("the worktree was deleted"));
    assert!(super::closed_message(2).contains("its 2 worktrees were deleted"));
}

#[test]
fn removing_build_output_then_closing_again_succeeds() {
    let f = Fixture::new();
    std::fs::create_dir_all(f.wt().join("target/debug")).unwrap();
    std::fs::write(f.wt().join("target/debug/x"), "x").unwrap();
    let processes = FakeProcesses::default();
    let first = close_worktrees(
        std::slice::from_ref(&f.target),
        &processes,
        &FakeProbe::default(),
    );
    assert_eq!(
        kinds(&first),
        vec![(BlockerKind::Ignored, "target/".into())]
    );
    std::fs::remove_dir_all(f.wt().join("target")).unwrap();
    let second = close_worktrees(
        std::slice::from_ref(&f.target),
        &processes,
        &FakeProbe::default(),
    );
    assert_eq!(
        second,
        CloseOutcome::Closed {
            deleted_worktrees: 1
        }
    );
}

#[test]
fn staged_change_blocks() {
    let f = Fixture::new();
    std::fs::write(f.wt().join("new.rs"), "x").unwrap();
    run(f.wt(), &["add", "new.rs"]);
    let outcome = close_worktrees(
        std::slice::from_ref(&f.target),
        &FakeProcesses::default(),
        &FakeProbe::default(),
    );
    assert_eq!(
        kinds(&outcome),
        vec![(BlockerKind::StagedChange, "new.rs".into())]
    );
}

#[test]
fn unreachable_detached_commit_blocks_until_a_branch_holds_it() {
    let f = Fixture::new();
    std::fs::write(f.wt().join("lib.rs"), "v2\n").unwrap();
    run(f.wt(), &["commit", "-q", "-am", "detached work"]);
    let head = run(f.wt(), &["rev-parse", "HEAD"]);
    let processes = FakeProcesses::default();
    let outcome = close_worktrees(
        std::slice::from_ref(&f.target),
        &processes,
        &FakeProbe::default(),
    );
    assert_eq!(
        kinds(&outcome),
        vec![(BlockerKind::UnreachableCommit, head.clone())]
    );
    run(f.wt(), &["branch", "keep", &head]);
    assert_eq!(
        close_worktrees(
            std::slice::from_ref(&f.target),
            &processes,
            &FakeProbe::default()
        ),
        CloseOutcome::Closed {
            deleted_worktrees: 1
        }
    );
}

#[test]
fn hidden_index_flag_blocks() {
    let f = Fixture::new();
    run(f.wt(), &["update-index", "--assume-unchanged", "lib.rs"]);
    std::fs::write(f.wt().join("lib.rs"), "hidden edit\n").unwrap();
    let outcome = close_worktrees(
        std::slice::from_ref(&f.target),
        &FakeProcesses::default(),
        &FakeProbe::default(),
    );
    assert!(kinds(&outcome).contains(&(BlockerKind::HiddenIndexFlag, "lib.rs".into())));
}

#[test]
fn external_writer_after_move_moves_worktree_back() {
    let f = Fixture::new();
    let probe = FakeProbe {
        writers: vec![WriterEvidence {
            pid: 4242,
            executable: Some("/bin/zsh".into()),
            matched_path: f.target.retirement.clone(),
        }],
        ..FakeProbe::default()
    };
    let processes = FakeProcesses::default();
    let outcome = close_worktrees(std::slice::from_ref(&f.target), &processes, &probe);
    assert_eq!(
        kinds(&outcome),
        vec![(BlockerKind::ExternalWriter, "4242".into())]
    );
    assert!(f.wt().join("lib.rs").exists(), "worktree moved back");
    assert!(!f.target.retirement.exists());
    assert!(processes.stopped.get(), "stopped processes stay stopped");
}

#[test]
fn write_between_inspection_and_move_is_caught_by_recheck() {
    let f = Fixture::new();
    let wt = f.wt().to_path_buf();
    let processes = FakeProcesses::default();
    *processes.on_stop.borrow_mut() = Some(Box::new(move || {
        std::fs::write(wt.join("late.txt"), "written by a stopping process").unwrap();
    }));
    let outcome = close_worktrees(
        std::slice::from_ref(&f.target),
        &processes,
        &FakeProbe::default(),
    );
    assert_eq!(
        kinds(&outcome),
        vec![(BlockerKind::Untracked, "late.txt".into())]
    );
    assert!(f.wt().join("late.txt").exists());
}

#[test]
fn occupied_original_path_leaves_copy_at_retirement_path() {
    let f = Fixture::new();
    let original = f.wt().to_path_buf();
    let probe = FakeProbe::default();
    *probe.on_probe.borrow_mut() = Some(Box::new(move |moved: &Path| {
        std::fs::write(moved.join("late.txt"), "x").unwrap();
        std::fs::create_dir(&original).unwrap();
    }));
    let outcome = close_worktrees(
        std::slice::from_ref(&f.target),
        &FakeProcesses::default(),
        &probe,
    );
    let found = kinds(&outcome);
    assert!(found.contains(&(
        BlockerKind::RetirementPathOccupied,
        f.target.retirement.display().to_string()
    )));
    assert!(
        f.target.retirement.join("lib.rs").exists(),
        "nothing deleted"
    );
}

#[test]
fn leftover_retirement_copy_is_picked_up_by_next_close() {
    let f = Fixture::new();
    std::fs::rename(f.wt(), &f.target.retirement).unwrap();
    let outcome = close_worktrees(
        std::slice::from_ref(&f.target),
        &FakeProcesses::default(),
        &FakeProbe::default(),
    );
    assert_eq!(
        outcome,
        CloseOutcome::Closed {
            deleted_worktrees: 1
        }
    );
    assert!(!f.target.retirement.exists());
    assert!(!f.target.admin_dir.as_ref().unwrap().exists());
}

#[test]
fn missing_worktree_with_reachable_head_removes_registration() {
    let f = Fixture::new();
    std::fs::remove_dir_all(f.wt()).unwrap();
    let outcome = close_worktrees(
        std::slice::from_ref(&f.target),
        &FakeProcesses::default(),
        &FakeProbe::default(),
    );
    assert_eq!(
        outcome,
        CloseOutcome::Closed {
            deleted_worktrees: 0
        }
    );
    assert!(!f.target.admin_dir.as_ref().unwrap().exists());
}

#[test]
fn missing_worktree_with_unreachable_head_blocks() {
    let f = Fixture::new();
    std::fs::write(f.wt().join("lib.rs"), "v2\n").unwrap();
    run(f.wt(), &["commit", "-q", "-am", "lost"]);
    let head = run(f.wt(), &["rev-parse", "HEAD"]);
    std::fs::remove_dir_all(f.wt()).unwrap();
    let outcome = close_worktrees(
        std::slice::from_ref(&f.target),
        &FakeProcesses::default(),
        &FakeProbe::default(),
    );
    assert_eq!(
        kinds(&outcome),
        vec![(BlockerKind::UnreachableCommit, head)]
    );
    assert!(f.target.admin_dir.as_ref().unwrap().exists());
}

#[test]
fn process_stop_failure_blocks_without_moving() {
    let f = Fixture::new();
    let processes = FakeProcesses {
        fail_stop: true,
        ..FakeProcesses::default()
    };
    let outcome = close_worktrees(
        std::slice::from_ref(&f.target),
        &processes,
        &FakeProbe::default(),
    );
    assert_eq!(kinds(&outcome)[0].0, BlockerKind::OwnedProcessStopFailed);
    assert!(f.wt().exists());
}

#[test]
fn uninspectable_worktree_is_a_blocker() {
    let f = Fixture::new();
    std::fs::remove_file(f.wt().join(".git")).unwrap();
    std::fs::write(f.wt().join(".git"), "gitdir: /nonexistent\n").unwrap();
    let outcome = close_worktrees(
        std::slice::from_ref(&f.target),
        &FakeProcesses::default(),
        &FakeProbe::default(),
    );
    assert_eq!(kinds(&outcome)[0].0, BlockerKind::InspectionIncomplete);
    assert!(f.wt().exists());
}

#[test]
fn missing_worktree_without_registration_closes_with_zero_deleted_worktrees() {
    let tmp = tempfile::tempdir().unwrap();
    let target = WorktreeTarget {
        scope: "scope-1".into(),
        original: tmp.path().join("gone/.phoenix/worktrees/wt"),
        retirement: tmp.path().join("gone/.phoenix/worktrees/.wt.closing"),
        admin_dir: None,
    };
    let outcome = close_worktrees(
        std::slice::from_ref(&target),
        &FakeProcesses::default(),
        &FakeProbe::default(),
    );
    assert_eq!(
        outcome,
        CloseOutcome::Closed {
            deleted_worktrees: 0
        }
    );
}

#[cfg(unix)]
#[test]
fn inaccessible_worktree_parent_blocks_as_inspection_incomplete() {
    use std::os::unix::fs::PermissionsExt as _;

    let tmp = tempfile::tempdir().unwrap();
    let locked_parent = tmp.path().join("locked");
    let original = locked_parent.join("wt");
    std::fs::create_dir_all(&original).unwrap();
    std::fs::set_permissions(&locked_parent, std::fs::Permissions::from_mode(0o000)).unwrap();

    // Skip when running with DAC override (e.g., root inside a container).
    let dac_override = original.symlink_metadata().is_ok();
    if !dac_override {
        let target = WorktreeTarget {
            scope: "scope-1".into(),
            original: original.clone(),
            retirement: locked_parent.join(".wt.closing"),
            admin_dir: None,
        };
        let outcome = close_worktrees(
            std::slice::from_ref(&target),
            &FakeProcesses::default(),
            &FakeProbe::default(),
        );
        assert_eq!(
            kinds(&outcome),
            vec![(
                BlockerKind::InspectionIncomplete,
                original.display().to_string()
            )]
        );
    }

    std::fs::set_permissions(&locked_parent, std::fs::Permissions::from_mode(0o700)).unwrap();
}
