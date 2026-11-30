use super::{LaunchRecord, LaunchRecords, Verdict, RECORD_VERSION};
use phoenix_core::process_identity::{current_process_identity, ProcessIdentity};
use phoenix_core::runtime_env::PhoenixRuntimeEnvironment;
use std::os::unix::process::CommandExt as _;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};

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
        let child = Command::new("/bin/sh")
            .args(["-c", "read line; exit 0", "sh"])
            .arg(format!("--user-data-dir={}", profile.display()))
            .stdin(Stdio::piped())
            .process_group(0)
            .spawn()
            .unwrap();
        Self(child)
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
        let records = LaunchRecords::new(&environment);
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
