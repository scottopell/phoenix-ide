use super::{LaunchRecord, LaunchRecords, Probes, Verdict, RECORD_VERSION};
use crate::owner_guard::{HostScope, Presence};
use phoenix_core::process_identity::{current_process_identity, ProcessIdentity};
use phoenix_core::runtime_env::PhoenixRuntimeEnvironment;
use std::os::unix::process::CommandExt as _;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};

fn scope(boot: &str) -> HostScope {
    serde_json::from_value(serde_json::json!({
        "host": "host", "boot": boot, "pid_namespace": "pid:[1]",
    }))
    .unwrap()
}

struct Fixture {
    _root: tempfile::TempDir,
    records: LaunchRecords,
    environment: PhoenixRuntimeEnvironment,
}

/// A process with Chrome's profile argument. It ends itself once its input
/// closes, so nothing outlives the test.
struct Process(Child);

impl Process {
    fn using(profile: &std::path::Path) -> Self {
        Self::spawn(profile, true)
    }

    fn spawn(profile: &std::path::Path, leads_group: bool) -> Self {
        let mut command = Command::new("/bin/sh");
        command
            .args(["-c", "read line; exit 0", "sh"])
            .arg(format!("--user-data-dir={}", profile.display()))
            .stdin(Stdio::piped());
        if leads_group {
            command.process_group(0);
        }
        Self(command.spawn().unwrap())
    }

    fn identity(&self) -> ProcessIdentity {
        current_process_identity(self.0.id()).expect("fixture process is live")
    }

    fn is_running(&mut self) -> bool {
        self.0.try_wait().unwrap().is_none()
    }
}

impl Drop for Process {
    fn drop(&mut self) {
        drop(self.0.stdin.take());
        let _ = self.0.wait();
    }
}

impl Fixture {
    fn new() -> Self {
        let root = tempfile::tempdir().unwrap();
        let environment = PhoenixRuntimeEnvironment::with_root(root.path());
        std::fs::create_dir_all(environment.tmp_root()).unwrap();
        let mut records = LaunchRecords::new(&environment);
        // Independent of what the test host exposes about itself.
        records.probes.host = || Some(scope("this boot"));
        records.residue_limit = std::time::Duration::from_millis(300);
        Self {
            _root: root,
            records,
            environment,
        }
    }

    fn profile(&self, name: &str) -> PathBuf {
        let profile = self.environment.tmp_root().join(name);
        std::fs::create_dir_all(profile.join("Default")).unwrap();
        profile
    }

    fn record(
        &self,
        uuid: &str,
        profile: &std::path::Path,
        owner: ProcessIdentity,
        chrome: Option<ProcessIdentity>,
    ) {
        drop(self.records.lock().unwrap());
        let record = LaunchRecord {
            version: RECORD_VERSION,
            launch_uuid: uuid.into(),
            profile: profile.into(),
            host: Some(scope("this boot")),
            owner: owner.into(),
            chrome: chrome.map(Into::into),
            launch_group: true,
        };
        std::fs::write(
            self.records.path(uuid),
            serde_json::to_vec(&record).unwrap(),
        )
        .unwrap();
    }

    fn verdict(&self) -> Verdict {
        let mut verdicts = self.records.reclaim_abandoned().unwrap();
        assert_eq!(verdicts.len(), 1);
        verdicts.remove(0).1
    }
}

fn own() -> ProcessIdentity {
    current_process_identity(std::process::id()).unwrap()
}

fn dead() -> ProcessIdentity {
    let mut child = Command::new("/bin/sh")
        .args(["-c", "read line"])
        .stdin(Stdio::piped())
        .spawn()
        .unwrap();
    let identity = current_process_identity(child.id()).unwrap();
    drop(child.stdin.take());
    child.wait().unwrap();
    identity
}

#[test]
fn a_dead_owners_chrome_and_profile_are_reclaimed() {
    let fixture = Fixture::new();
    let profile = fixture.profile("phoenix-chrome-a");
    let mut chrome = Process::using(&profile);
    fixture.record("a", &profile, dead(), Some(chrome.identity()));
    assert_eq!(fixture.verdict(), Verdict::Reclaimed);
    assert!(!chrome.is_running());
    assert!(!profile.exists());
    assert!(!fixture.records.path("a").exists());
}

#[test]
fn a_dead_cli_daemons_profile_is_reclaimed() {
    let fixture = Fixture::new();
    let profile = fixture.profile("phoenix-browser-cli-a");
    fixture.record("a", &profile, dead(), Some(dead()));
    assert_eq!(fixture.verdict(), Verdict::Reclaimed);
    assert!(!profile.exists());
}

#[test]
fn a_live_owners_chrome_is_spared() {
    let fixture = Fixture::new();
    let profile = fixture.profile("phoenix-chrome-a");
    let mut chrome = Process::using(&profile);
    fixture.record("a", &profile, own(), Some(chrome.identity()));
    assert_eq!(fixture.verdict(), Verdict::Spared("owner is alive"));
    assert!(chrome.is_running() && profile.exists());
}

#[test]
fn an_unrecorded_chrome_and_profile_are_never_considered() {
    let fixture = Fixture::new();
    let profile = fixture.profile("phoenix-chrome-a");
    let mut chrome = Process::using(&profile);
    assert_eq!(fixture.records.reclaim_abandoned().unwrap(), []);
    assert!(chrome.is_running() && profile.exists());
}

#[test]
fn a_reused_chrome_pid_is_not_signalled() {
    let fixture = Fixture::new();
    let profile = fixture.profile("phoenix-chrome-a");
    let elsewhere = fixture.profile("unrelated");
    let mut unrelated = Process::using(&elsewhere);
    let mut previous = unrelated.identity();
    previous.start_time -= 1;
    fixture.record("a", &profile, dead(), Some(previous));
    assert_eq!(fixture.verdict(), Verdict::Reclaimed);
    assert!(unrelated.is_running() && elsewhere.exists());
}

#[test]
fn a_recorded_pid_with_another_profile_argument_is_spared() {
    let fixture = Fixture::new();
    let profile = fixture.profile("phoenix-chrome-a");
    let mut unrelated = Process::using(&fixture.profile("unrelated"));
    fixture.record("a", &profile, dead(), Some(unrelated.identity()));
    assert_eq!(
        fixture.verdict(),
        Verdict::Spared("process is not the recorded Chrome")
    );
    assert!(unrelated.is_running() && profile.exists());
}

#[test]
fn a_profile_used_by_an_unidentified_process_is_spared() {
    let fixture = Fixture::new();
    let profile = fixture.profile("phoenix-chrome-a");
    let mut chrome = Process::using(&profile);
    fixture.record("a", &profile, dead(), None);
    assert_eq!(
        fixture.verdict(),
        Verdict::Spared("a process still uses the profile")
    );
    assert!(chrome.is_running() && profile.exists());
}

#[test]
fn a_profile_taken_over_by_a_live_owner_is_spared() {
    let fixture = Fixture::new();
    let profile = fixture.profile("phoenix-chrome-a");
    fixture.record("old", &profile, dead(), Some(dead()));
    fixture.record("new", &profile, own(), None);
    let verdicts = fixture.records.reclaim_abandoned().unwrap();
    assert!(verdicts.contains(&(
        "old".into(),
        Verdict::Spared("profile belongs to another live owner")
    )));
    assert!(profile.exists());
}

#[test]
fn a_foreign_marker_or_location_or_link_spares_the_profile() {
    let fixture = Fixture::new();
    let marked = fixture.profile("phoenix-chrome-a");
    std::fs::write(marked.join("phoenix-profile-owner.json"), "{}").unwrap();
    fixture.record("a", &marked, dead(), None);
    assert_eq!(
        fixture.verdict(),
        Verdict::Spared("profile is marked by another launch")
    );
    let misnamed = fixture.profile("documents");
    fixture.record("a", &misnamed, dead(), None);
    assert_eq!(
        fixture.verdict(),
        Verdict::Spared("profile is outside this scratch root")
    );
    let link = fixture.environment.tmp_root().join("phoenix-chrome-link");
    std::os::unix::fs::symlink(&misnamed, &link).unwrap();
    fixture.record("a", &link, dead(), None);
    assert_eq!(
        fixture.verdict(),
        Verdict::Spared("profile is not an owned directory")
    );
    assert!(marked.exists() && misnamed.exists());
}

#[test]
fn an_unreadable_record_grants_nothing() {
    let fixture = Fixture::new();
    let profile = fixture.profile("phoenix-chrome-a");
    drop(fixture.records.lock().unwrap());
    std::fs::write(fixture.records.path("a"), "not json").unwrap();
    assert_eq!(fixture.records.reclaim_abandoned().unwrap(), []);
    assert!(profile.exists() && fixture.records.path("a").exists());
}

#[test]
fn an_owner_that_cannot_be_observed_is_not_dead() {
    let mut fixture = Fixture::new();
    fixture.records.probes.presence = |_| Presence::Unknown;
    let profile = fixture.profile("phoenix-chrome-a");
    let mut chrome = Process::using(&profile);
    fixture.record("a", &profile, dead(), Some(chrome.identity()));
    assert_eq!(fixture.verdict(), Verdict::Spared("owner state is unknown"));
    assert!(chrome.is_running() && profile.exists());
}

#[test]
fn identities_from_another_scope_prove_nothing() {
    for host in [None, Some(scope("another boot"))] {
        let fixture = Fixture::new();
        let profile = fixture.profile("phoenix-chrome-a");
        fixture.record("a", &profile, dead(), Some(dead()));
        let path = fixture.records.path("a");
        let mut record: LaunchRecord =
            serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        record.host = host;
        std::fs::write(&path, serde_json::to_vec(&record).unwrap()).unwrap();
        assert_eq!(fixture.verdict(), Verdict::Spared("owner state is unknown"));
        assert!(profile.exists());
    }
}

#[test]
fn every_part_of_the_scope_must_match() {
    for part in ["host", "boot", "pid_namespace"] {
        let fixture = Fixture::new();
        let profile = fixture.profile("phoenix-chrome-a");
        fixture.record("a", &profile, dead(), None);
        let path = fixture.records.path("a");
        let mut value: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        value["host"][part] = "elsewhere".into();
        std::fs::write(&path, serde_json::to_vec(&value).unwrap()).unwrap();
        assert_eq!(fixture.verdict(), Verdict::Spared("owner state is unknown"));
        assert!(profile.exists(), "{part} was not compared");
    }
}

#[test]
fn an_unidentifiable_host_reclaims_nothing() {
    let mut fixture = Fixture::new();
    fixture.records.probes.host = || None;
    let profile = fixture.profile("phoenix-chrome-a");
    fixture.record("a", &profile, dead(), None);
    assert_eq!(fixture.verdict(), Verdict::Spared("owner state is unknown"));
    assert!(profile.exists());
}

#[test]
fn a_takeover_from_another_scope_spares_the_profile() {
    let fixture = Fixture::new();
    let profile = fixture.profile("phoenix-chrome-a");
    fixture.record("old", &profile, dead(), None);
    fixture.record("new", &profile, dead(), None);
    let path = fixture.records.path("new");
    let mut record: LaunchRecord = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    record.host = Some(scope("another boot"));
    std::fs::write(&path, serde_json::to_vec(&record).unwrap()).unwrap();
    let verdicts = fixture.records.reclaim_abandoned().unwrap();
    assert!(verdicts.contains(&(
        "old".into(),
        Verdict::Spared("profile belongs to another live owner")
    )));
    assert!(profile.exists());
}

/// Rewrites a record as one from a newer build, valid in every other respect.
fn make_newer(fixture: &Fixture, uuid: &str) {
    let path = fixture.records.path(uuid);
    let mut record: LaunchRecord = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    record.version += 1;
    std::fs::write(&path, serde_json::to_vec(&record).unwrap()).unwrap();
}

#[test]
fn a_valid_record_of_another_version_is_not_acted_on() {
    let fixture = Fixture::new();
    let profile = fixture.profile("phoenix-chrome-a");
    let mut chrome = Process::using(&profile);
    fixture.record("newer", &profile, dead(), Some(chrome.identity()));
    make_newer(&fixture, "newer");
    assert_eq!(fixture.records.reclaim_abandoned().unwrap(), []);
    assert!(chrome.is_running() && profile.exists());
    assert!(fixture.records.path("newer").exists());
}

#[test]
fn a_valid_record_of_another_version_blocks_deletion_of_its_profile() {
    let fixture = Fixture::new();
    let profile = fixture.profile("phoenix-chrome-a");
    fixture.record("a", &profile, dead(), None);
    fixture.record("newer", &profile, dead(), None);
    make_newer(&fixture, "newer");
    assert_eq!(
        fixture.verdict(),
        Verdict::Spared("an unrecognized record may claim the profile")
    );
    assert!(profile.exists() && fixture.records.path("a").exists());
}

#[test]
fn an_illegible_record_blocks_deletion() {
    let fixture = Fixture::new();
    let profile = fixture.profile("phoenix-chrome-a");
    fixture.record("a", &profile, dead(), None);
    std::fs::write(fixture.records.path("other"), b"not json").unwrap();
    assert_eq!(
        fixture.verdict(),
        Verdict::Spared("an unrecognized record may claim the profile")
    );
    assert!(profile.exists());
}

#[test]
fn a_helper_whose_arguments_are_one_joined_string_names_its_profile() {
    let profile = std::path::Path::new("/tmp/a b/phoenix-chrome-1");
    for argument in [
        "--user-data-dir=/tmp/a b/phoenix-chrome-1",
        "/opt/chrome --type=renderer --user-data-dir=/tmp/a b/phoenix-chrome-1 --lang=en",
        "/opt/chrome --type=zygote --user-data-dir=/tmp/a b/phoenix-chrome-1",
    ] {
        assert!(
            super::names_profile(argument.as_bytes(), profile),
            "{argument}"
        );
    }
    for argument in [
        "",
        "--user-data-dir=/tmp/a b/phoenix-chrome-12",
        "--user-data-dir=/tmp/a b/phoenix-chrome-1-x --lang=en",
        "/tmp/a b/phoenix-chrome-1",
    ] {
        assert!(
            !super::names_profile(argument.as_bytes(), profile),
            "{argument}"
        );
    }
}

/// A live process whose only argument is the joined string, as on Linux.
#[test]
fn a_profile_named_only_in_a_joined_string_is_in_use() {
    let fixture = Fixture::new();
    let profile = fixture.profile("phoenix-chrome-a");
    let mut helper = Process(
        Command::new("/bin/sh")
            .args(["-c", "read line; exit 0"])
            .arg(format!(
                "chrome --type=renderer --user-data-dir={} --lang=en",
                profile.display()
            ))
            .stdin(Stdio::piped())
            .spawn()
            .unwrap(),
    );
    fixture.record("a", &profile, dead(), Some(dead()));
    assert_eq!(
        fixture.verdict(),
        Verdict::Spared("a process still uses the profile")
    );
    assert!(helper.is_running() && profile.exists());
}

#[test]
fn a_process_that_hides_its_arguments_may_be_using_the_profile() {
    let mut fixture = Fixture::new();
    fixture.records.probes.arguments = |pid| {
        (pid != std::process::id())
            .then(|| crate::owner_guard::arguments(pid))
            .flatten()
    };
    let profile = fixture.profile("phoenix-chrome-a");
    fixture.record("a", &profile, dead(), None);
    assert_eq!(
        fixture.verdict(),
        Verdict::Spared("a process hides its arguments")
    );
    assert!(profile.exists());
}

#[test]
fn a_process_that_does_not_lead_its_group_is_not_a_recorded_launch_group() {
    let fixture = Fixture::new();
    let profile = fixture.profile("phoenix-chrome-a");
    let mut chrome = Process::spawn(&profile, false);
    fixture.record("a", &profile, dead(), Some(chrome.identity()));
    assert_eq!(
        fixture.verdict(),
        Verdict::Spared("process is not the recorded Chrome")
    );
    assert!(chrome.is_running() && profile.exists());
}

#[test]
fn deletion_waits_for_the_launch_lock_only_so_long() {
    let mut fixture = Fixture::new();
    fixture.records.lock_limit = std::time::Duration::from_millis(50);
    let profile = fixture.profile("phoenix-chrome-a");
    fixture.record("a", &profile, dead(), None);
    let held = fixture.records.lock().unwrap();
    assert_eq!(fixture.verdict(), Verdict::Spared("host inspection failed"));
    assert!(profile.exists(), "deleted without the launch lock");
    drop(held);
    assert_eq!(fixture.verdict(), Verdict::Reclaimed);
    assert!(!profile.exists());
}

#[test]
fn an_interrupted_deletion_is_finished_by_the_next_sweep() {
    let fixture = Fixture::new();
    let profile = fixture.profile("phoenix-chrome-a");
    fixture.record("a", &profile, dead(), None);
    let tombstone = fixture.environment.tmp_root().join(".phoenix-reclaimed-a");
    std::fs::rename(&profile, &tombstone).unwrap();
    assert_eq!(fixture.verdict(), Verdict::Reclaimed);
    assert!(!tombstone.exists());
}

#[test]
fn default_probes_observe_the_real_host() {
    let probes = Probes::default();
    assert_eq!((probes.presence)(own()), Presence::Present);
    assert_eq!((probes.presence)(dead()), Presence::Gone);
    assert!((probes.arguments)(std::process::id()).is_some());
}

const PATIENCE: std::time::Duration = std::time::Duration::from_secs(20);

/// Ends with its root still named by a process outside the launch group, which
/// exits only once reclamation has already found the profile in use.
#[test]
fn a_helper_outside_the_group_that_outlives_the_root_is_waited_out() {
    thread_local! {
        static HELPER: std::cell::RefCell<Option<(Process, u32)>> =
            const { std::cell::RefCell::new(None) };
    }
    let mut fixture = Fixture::new();
    fixture.records.residue_limit = PATIENCE;
    let profile = fixture.profile("phoenix-chrome-a");
    let mut chrome = Process::using(&profile);
    let helper = Process::using(&profile);
    HELPER.set(Some((helper, 0)));
    // The scan looks at the helper's arguments once per attempt.
    fixture.records.probes.arguments = |pid| {
        let arguments = crate::owner_guard::arguments(pid);
        HELPER.with_borrow_mut(|slot| {
            if let Some((helper, looks)) = slot {
                if helper.0.id() == pid {
                    *looks += 1;
                    if *looks == 3 {
                        *slot = None;
                    }
                }
            }
        });
        arguments
    };
    fixture.record("a", &profile, dead(), Some(chrome.identity()));
    assert_eq!(fixture.verdict(), Verdict::Reclaimed);
    assert!(
        HELPER.take().is_none(),
        "the helper was seen and then ended"
    );
    assert!(!chrome.is_running() && !profile.exists());
    assert!(!fixture.records.path("a").exists());
}

/// A writer adds a file after removal emptied the directory: a real ENOTEMPTY.
#[test]
fn a_file_added_during_removal_is_waited_out() {
    thread_local! {
        static CALLS: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
    }
    let mut fixture = Fixture::new();
    fixture.records.residue_limit = PATIENCE;
    fixture.records.probes.remove = |path| {
        if !path.exists() {
            return std::fs::remove_dir_all(path);
        }
        CALLS.set(CALLS.get() + 1);
        if CALLS.get() > 2 {
            return std::fs::remove_dir_all(path);
        }
        std::fs::write(path.join("late"), "")?;
        std::fs::remove_dir(path)
    };
    let profile = fixture.profile("phoenix-chrome-a");
    fixture.record("a", &profile, dead(), Some(dead()));
    assert_eq!(fixture.verdict(), Verdict::Reclaimed);
    assert_eq!(CALLS.get(), 3);
    assert_eq!(
        std::fs::read_dir(fixture.environment.tmp_root())
            .unwrap()
            .count(),
        0
    );
}

#[test]
fn a_profile_recreated_during_removal_is_removed_again() {
    thread_local! {
        static RECREATE: std::cell::RefCell<Option<PathBuf>> =
            const { std::cell::RefCell::new(None) };
    }
    let mut fixture = Fixture::new();
    fixture.records.residue_limit = PATIENCE;
    let profile = fixture.profile("phoenix-chrome-a");
    RECREATE.set(Some(profile.clone()));
    fixture.records.probes.remove = |path| {
        if path.exists() {
            if let Some(profile) = RECREATE.take() {
                std::fs::create_dir_all(profile.join("Default"))?;
            }
        }
        std::fs::remove_dir_all(path)
    };
    fixture.record("a", &profile, dead(), Some(dead()));
    assert_eq!(fixture.verdict(), Verdict::Reclaimed);
    assert!(!profile.exists());
}

#[test]
fn residue_that_does_not_end_keeps_the_record_for_the_next_sweep() {
    let mut fixture = Fixture::new();
    fixture.records.probes.remove = |path| {
        if !path.exists() {
            return std::fs::remove_dir_all(path);
        }
        std::fs::write(path.join("late"), "")?;
        std::fs::remove_dir(path)
    };
    let profile = fixture.profile("phoenix-chrome-a");
    fixture.record("a", &profile, dead(), None);
    let started = phoenix_time::Instant::now();
    assert_eq!(
        fixture.verdict(),
        Verdict::Spared("a process keeps writing to the profile")
    );
    assert!(started.elapsed() < std::time::Duration::from_secs(5));
    assert!(fixture.records.path("a").exists());
    fixture.records.probes.remove = Probes::default().remove;
    assert_eq!(fixture.verdict(), Verdict::Reclaimed);
}

/// The same races with real processes and no seam, repeated under CPU load:
/// a root that leads its group and a writer outside it, inside the profile.
#[test]
fn reclamation_converges_against_a_real_writer_under_load() {
    const ROUNDS: usize = 50;
    let stop = std::sync::atomic::AtomicBool::new(false);
    let load = std::thread::available_parallelism()
        .map_or(2, std::num::NonZero::get)
        .min(4);
    std::thread::scope(|threads| {
        for _ in 0..load {
            threads.spawn(|| {
                while !stop.load(std::sync::atomic::Ordering::Relaxed) {
                    std::hint::spin_loop();
                }
            });
        }
        let outcome = std::panic::catch_unwind(|| {
            for round in 0..ROUNDS {
                let mut fixture = Fixture::new();
                fixture.records.residue_limit = PATIENCE;
                let profile = fixture.profile("phoenix-chrome-a");
                let chrome = Process::using(&profile);
                // Creates files by relative path until reclamation has started
                // and a little beyond, then exits on its own.
                let mut writer = Command::new("/bin/sh")
                    .args([
                        "-c",
                        "n=0; echo ready; while [ $n -lt 400 ]; do : > f$n; n=$((n+1)); done 2>/dev/null",
                    ])
                    .current_dir(profile.join("Default"))
                    .stdout(Stdio::piped())
                    .process_group(0)
                    .spawn()
                    .unwrap();
                let mut ready = [0_u8; 1];
                std::io::Read::read_exact(writer.stdout.as_mut().unwrap(), &mut ready).unwrap();
                fixture.record("a", &profile, dead(), Some(chrome.identity()));
                let verdict = fixture.verdict();
                writer.wait().unwrap();
                assert_eq!(verdict, Verdict::Reclaimed, "round {round}");
                assert_eq!(
                    std::fs::read_dir(fixture.environment.tmp_root())
                        .unwrap()
                        .count(),
                    0,
                    "round {round}"
                );
            }
        });
        stop.store(true, std::sync::atomic::Ordering::Relaxed);
        if let Err(panic) = outcome {
            std::panic::resume_unwind(panic);
        }
    });
}

#[test]
fn a_profile_under_another_root_is_never_deleted() {
    let fixture = Fixture::new();
    let elsewhere = tempfile::tempdir().unwrap();
    let nested = fixture.environment.tmp_root().join("nested");
    for parent in [elsewhere.path(), nested.as_path()] {
        let profile = parent.join("phoenix-chrome-a");
        std::fs::create_dir_all(profile.join("Default")).unwrap();
        fixture.record("a", &profile, dead(), Some(dead()));
        assert_eq!(
            fixture.verdict(),
            Verdict::Spared("profile is outside this scratch root")
        );
        assert!(profile.join("Default").exists());
        assert!(fixture.records.path("a").exists());
    }
}

#[test]
fn a_chrome_that_cannot_be_observed_keeps_its_profile() {
    thread_local! {
        static CHROME: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
    }
    let mut fixture = Fixture::new();
    let profile = fixture.profile("phoenix-chrome-a");
    let chrome = dead();
    CHROME.set(chrome.pid);
    fixture.records.probes.presence = |process| {
        if process.pid == CHROME.get() {
            Presence::Unknown
        } else {
            crate::owner_guard::presence(process)
        }
    };
    fixture.record("a", &profile, dead(), Some(chrome));
    assert_eq!(
        fixture.verdict(),
        Verdict::Spared("Chrome state is unknown")
    );
    assert!(profile.exists() && fixture.records.path("a").exists());
}

/// The in-use search accepts a joined string. Authority to signal does not.
#[test]
fn a_process_with_only_a_joined_string_is_not_the_recorded_chrome() {
    let fixture = Fixture::new();
    let profile = fixture.profile("phoenix-chrome-a");
    let mut process = Process(
        Command::new("/bin/sh")
            .args(["-c", "read line; exit 0"])
            .arg(format!(
                "chrome --user-data-dir={} --lang=en",
                profile.display()
            ))
            .stdin(Stdio::piped())
            .process_group(0)
            .spawn()
            .unwrap(),
    );
    fixture.record("a", &profile, dead(), Some(process.identity()));
    assert_eq!(
        fixture.verdict(),
        Verdict::Spared("process is not the recorded Chrome")
    );
    assert!(process.is_running() && profile.exists());
}
