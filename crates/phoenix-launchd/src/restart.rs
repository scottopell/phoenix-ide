//! The one-shot restart helper: signals the inspected process, waits for the
//! launchd `KeepAlive` replacement, and records an exact, truthful result.

use std::fs::OpenOptions;
use std::io::Write;
use std::path::Path;
use std::time::Duration;

use crate::deps::Deps;
use crate::error::{Error, ErrorCode, Result};
use crate::fence::{release_restart_claim, ClaimOwner};
use crate::identity::exact_socket_activated_identity;
use crate::installed::{job_matches_installation, Artifact};
use crate::launchctl::{observe, JobObservation, LoadedJob};
use crate::manifest::Manifest;
use crate::status::{is_durable_terminal, write_status, RestartState, RestartStatus};

const IDENTITY_PROBE_TIMEOUT: Duration = Duration::from_secs(2);
const POLL_INTERVAL: Duration = Duration::from_millis(100);
const HEALTH_POLL_INTERVAL: Duration = Duration::from_millis(200);

enum Abort {
    /// Another operation holds the activation lock.
    Concurrent(Error),
    /// Failed before disruption. Its terminal status was attempted.
    Failed(Error),
}

fn record(
    manifest: &Manifest,
    deps: &Deps<'_>,
    state: RestartState,
    failure: Option<String>,
    previous_pid: u32,
    running_pid: Option<u32>,
) -> std::io::Result<()> {
    let mut status = RestartStatus::new(&manifest.transaction_id, &manifest.created_at, state);
    status.expected_version = Some(manifest.expected.version.clone());
    status.expected_git_sha = Some(manifest.expected.git_sha.to_string());
    status.previous_pid = Some(previous_pid);
    status.running_pid = running_pid;
    status.updated_at = deps.clock.timestamp();
    status.failure = failure;
    write_status(&manifest.status_path, &status)
}

fn verify_artifacts(manifest: &Manifest) -> Result<()> {
    for (description, path, expected) in [
        ("binary", &manifest.binary_path, &manifest.binary_sha256),
        ("plist", &manifest.plist_path, &manifest.plist_sha256),
        (
            "deployed SHA",
            &manifest.deployed_sha_path,
            &manifest.deployed_sha256,
        ),
    ] {
        if !path.is_file() {
            return Err(Error::new(
                ErrorCode::ArtifactChanged,
                format!("installed {description} is not a regular file"),
            ));
        }
        let artifact = Artifact::read(path, description)?;
        if artifact.sha256 != *expected {
            return Err(Error::new(
                ErrorCode::ArtifactChanged,
                format!("installed {description} checksum mismatch"),
            ));
        }
    }
    Ok(())
}

fn observe_job(manifest: &Manifest, deps: &Deps<'_>) -> Result<LoadedJob> {
    let target = format!("gui/{}/{}", manifest.uid, manifest.label);
    Ok(match observe(deps.launchctl, &target)? {
        JobObservation::Loaded(job) => job,
        JobObservation::NotLoaded => LoadedJob {
            state: "not_loaded".to_owned(),
            pid: None,
            keep_alive: None,
            plist_path: None,
            program_path: None,
            socket_services: Vec::new(),
        },
    })
}

fn require_configuration(manifest: &Manifest, job: &LoadedJob, context: &str) -> Result<()> {
    if job_matches_installation(
        job,
        &manifest.plist_path,
        &manifest.binary_path,
        &manifest.socket_service.to_string(),
    ) {
        return Ok(());
    }
    Err(Error::new(
        ErrorCode::NotRestartable,
        format!(
            "{context}; observed keepalive={:?} plist={:?} program={:?} socket_services={:?}",
            job.keep_alive, job.plist_path, job.program_path, job.socket_services
        ),
    ))
}

struct Session<'a> {
    manifest: &'a Manifest,
    deps: &'a Deps<'a>,
    disrupted: bool,
    signal_pid: u32,
}

impl Session<'_> {
    fn fetch_identity(&self, timeout: Duration) -> Result<crate::ids::RuntimeIdentity> {
        let endpoint = self.manifest.endpoint()?;
        let report = self
            .deps
            .identity
            .fetch(&endpoint, timeout)
            .map_err(|error| Error::new(ErrorCode::NoExactIdentity, error))?;
        exact_socket_activated_identity(&report)
    }

    fn signal(&mut self, expected_pid: u32) -> Result<u32> {
        let job = observe_job(self.manifest, self.deps)?;
        let Some(pid) = job.pid.filter(|_| job.is_running()) else {
            return Err(Error::new(
                ErrorCode::NotRunning,
                format!(
                    "installed service changed immediately before restart; observed state={} pid={:?} keepalive={:?}",
                    job.state, job.pid, job.keep_alive
                ),
            ));
        };
        if pid != expected_pid {
            return Err(Error::new(
                ErrorCode::NotRunning,
                format!(
                    "installed service PID changed between identity verification and signaling; expected {expected_pid}, observed {pid}"
                ),
            ));
        }
        require_configuration(
            self.manifest,
            &job,
            "loaded service configuration changed immediately before restart",
        )?;
        verify_artifacts(self.manifest)?;
        self.deps.signaller.hangup(pid).map_err(|error| {
            Error::new(
                ErrorCode::Internal,
                format!("could not signal inspected service PID {pid}: {error}"),
            )
        })?;
        Ok(pid)
    }

    fn wait_for_new_pid(&self, previous_pid: u32) -> Result<u32> {
        let deadline = self.deps.clock.monotonic()
            + self.manifest.shutdown_timeout()
            + self.manifest.transition_timeout();
        let mut observed = observe_job(self.manifest, self.deps)?;
        loop {
            if observed.is_running() && observed.pid.is_some_and(|pid| pid != previous_pid) {
                require_configuration(
                    self.manifest,
                    &observed,
                    "replacement service configuration does not match the handoff",
                )?;
                return Ok(observed.pid.unwrap_or_default());
            }
            if self.deps.clock.monotonic() >= deadline {
                return Err(Error::new(
                    ErrorCode::NotRunning,
                    format!(
                        "timed out waiting for launchd to replace PID {previous_pid}; state={} pid={:?} keepalive={:?}",
                        observed.state, observed.pid, observed.keep_alive
                    ),
                ));
            }
            self.deps.clock.sleep(POLL_INTERVAL);
            observed = observe_job(self.manifest, self.deps)?;
        }
    }

    fn wait_for_identity(&self) -> Result<()> {
        let clock = self.deps.clock;
        let deadline = clock.monotonic() + self.manifest.health_timeout();
        let mut last_error = "not attempted".to_owned();
        while clock.monotonic() < deadline {
            let remaining = deadline.saturating_sub(clock.monotonic());
            match self
                .fetch_identity(remaining.clamp(Duration::from_millis(100), IDENTITY_PROBE_TIMEOUT))
            {
                Ok(observed) if observed == self.manifest.expected => return Ok(()),
                Ok(observed) => {
                    last_error = format!(
                        "identity {observed} did not match {}",
                        self.manifest.expected
                    );
                }
                Err(error) => last_error = error.message,
            }
            clock.sleep(HEALTH_POLL_INTERVAL);
        }
        Err(Error::new(
            ErrorCode::NoExactIdentity,
            format!("timed out waiting for exact runtime identity: {last_error}"),
        ))
    }

    fn attempt(&mut self) -> Result<u32> {
        let manifest = self.manifest;
        let owner = ClaimOwner::read(&manifest.active_path);
        if !owner.is_owned_by(&manifest.transaction_id) {
            return Err(Error::new(
                ErrorCode::ConcurrentOperation,
                "restart no longer owns the active claim",
            ));
        }
        verify_artifacts(manifest)?;
        let job = observe_job(manifest, self.deps)?;
        if !job.is_running() || job.pid != Some(manifest.previous_pid) {
            return Err(Error::new(
                ErrorCode::NotRunning,
                format!(
                    "installed service changed before restart; expected running PID {}, observed state={} pid={:?} keepalive={:?}",
                    manifest.previous_pid, job.state, job.pid, job.keep_alive
                ),
            ));
        }
        require_configuration(
            manifest,
            &job,
            "loaded service configuration does not match the restart handoff",
        )?;
        let observed = self.fetch_identity(IDENTITY_PROBE_TIMEOUT)?;
        if observed != manifest.expected {
            return Err(Error::new(
                ErrorCode::NoExactIdentity,
                format!("installed runtime identity changed before restart: {observed}"),
            ));
        }

        self.signal_pid = self.signal(manifest.previous_pid)?;
        self.disrupted = true;
        record(
            manifest,
            self.deps,
            RestartState::Restarting,
            None,
            self.signal_pid,
            None,
        )
        .map_err(|error| Error::internal("could not record restarting status", &error))?;
        let running_pid = self.wait_for_new_pid(self.signal_pid)?;
        self.wait_for_identity()?;
        let verified = observe_job(manifest, self.deps)?;
        if !verified.is_running() || verified.pid != Some(running_pid) {
            return Err(Error::new(
                ErrorCode::NotRunning,
                format!(
                    "runtime PID changed during identity verification; expected running PID {running_pid}, observed state={} pid={:?} keepalive={:?}",
                    verified.state, verified.pid, verified.keep_alive
                ),
            ));
        }
        require_configuration(
            manifest,
            &verified,
            "verified service configuration does not match the restart handoff",
        )?;
        verify_artifacts(manifest)?;
        Ok(running_pid)
    }
}

fn restart(manifest: &Manifest, deps: &Deps<'_>) -> std::result::Result<RestartState, Abort> {
    let precondition = |error: Error| -> Abort {
        match record(
            manifest,
            deps,
            RestartState::PreconditionFailed,
            Some(error.message.clone()),
            manifest.previous_pid,
            None,
        ) {
            Ok(()) => Abort::Failed(error),
            Err(write) => Abort::Failed(Error::new(
                error.code,
                format!(
                    "{} (its status could not be recorded: {write})",
                    error.message
                ),
            )),
        }
    };
    if let Some(parent) = manifest.lock_path.parent() {
        crate::fsutil::mkdir_durable(parent, 0o700)
            .map_err(|error| precondition(Error::new(ErrorCode::Internal, error.to_string())))?;
    }
    let lock = OpenOptions::new()
        .read(true)
        .append(true)
        .create(true)
        .open(&manifest.lock_path)
        .map_err(|error| precondition(Error::new(ErrorCode::Internal, error.to_string())))?;
    match lock.try_lock() {
        Ok(()) => {}
        Err(std::fs::TryLockError::WouldBlock) => {
            return Err(Abort::Concurrent(Error::new(
                ErrorCode::ConcurrentOperation,
                "another production operation is activating",
            )));
        }
        Err(std::fs::TryLockError::Error(error)) => {
            return Err(precondition(Error::new(
                ErrorCode::Internal,
                error.to_string(),
            )));
        }
    }

    let mut session = Session {
        manifest,
        deps,
        disrupted: false,
        signal_pid: manifest.previous_pid,
    };
    let outcome = session.attempt();
    let result = match outcome {
        Ok(running_pid) => record(
            manifest,
            deps,
            RestartState::Committed,
            None,
            session.signal_pid,
            Some(running_pid),
        )
        .map(|()| RestartState::Committed)
        .map_err(|error| {
            Abort::Failed(Error::internal("could not record committed status", &error))
        }),
        Err(error) if session.disrupted => record(
            manifest,
            deps,
            RestartState::RestartFailed,
            Some(error.message),
            session.signal_pid,
            None,
        )
        .map(|()| RestartState::RestartFailed)
        .map_err(|error| {
            Abort::Failed(Error::internal(
                "could not record restart_failed status",
                &error,
            ))
        }),
        Err(error) => Err(precondition(error)),
    };
    drop(lock);
    result
}

/// Run the helper for the manifest at `manifest_path`. Returns the process
/// exit status; the single result line goes to `out`, failures to `err`.
pub fn run_helper(
    manifest_path: &Path,
    helper_label: &str,
    uid: u32,
    current_uid: u32,
    deps: &Deps<'_>,
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> i32 {
    let exit = helper_body(
        manifest_path,
        helper_label,
        uid,
        current_uid,
        deps,
        out,
        err,
    );
    let _ = deps
        .launchctl
        .bootout_detached(&format!("gui/{uid}/{helper_label}"));
    exit
}

fn release_if_terminal(manifest: &Manifest, err: &mut dyn Write) {
    if !is_durable_terminal(&manifest.status_path, &manifest.transaction_id) {
        return;
    }
    if let Err(error) = release_restart_claim(
        &manifest.active_path,
        &manifest.claim_lock_path,
        &manifest.transaction_id,
    ) {
        let _ = writeln!(err, "restart helper could not release its claim: {error}");
    }
}

fn helper_body(
    manifest_path: &Path,
    helper_label: &str,
    uid: u32,
    current_uid: u32,
    deps: &Deps<'_>,
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> i32 {
    let manifest = match Manifest::load(manifest_path, current_uid) {
        Ok(manifest) => manifest,
        Err(error) => {
            let _ = writeln!(err, "restart helper failed: {error}");
            return 1;
        }
    };
    if manifest.helper_label != helper_label || manifest.uid != uid {
        let _ = writeln!(
            err,
            "restart helper failed: helper identity does not match the immutable manifest"
        );
        release_if_terminal(&manifest, err);
        return 1;
    }
    match restart(&manifest, deps) {
        Ok(state) => {
            release_if_terminal(&manifest, err);
            let name = serde_json::to_string(&state).unwrap_or_default();
            let _ = writeln!(out, "{}", name.trim_matches('"'));
            i32::from(state != RestartState::Committed)
        }
        Err(Abort::Concurrent(error)) => {
            if let Err(write) = record(
                &manifest,
                deps,
                RestartState::RejectedConcurrent,
                Some(error.message.clone()),
                manifest.previous_pid,
                None,
            ) {
                let _ = writeln!(err, "restart helper could not record rejection: {write}");
            }
            release_if_terminal(&manifest, err);
            let _ = writeln!(err, "restart helper failed: {error}");
            1
        }
        Err(Abort::Failed(error)) => {
            release_if_terminal(&manifest, err);
            let _ = writeln!(err, "restart helper failed: {error}");
            1
        }
    }
}

#[cfg(test)]
#[allow(clippy::pedantic)]
mod tests {
    use std::fs;

    use super::*;
    use crate::clock::Clock;
    use crate::fsutil::sha256_file;
    use crate::ids::TransactionId;
    use crate::testing::{identity, report_for, sha, World, SECRET};

    fn run(world: &World, manifest: &Manifest) -> (i32, String, String) {
        let path = world.write_manifest(manifest);
        let (mut out, mut err) = (Vec::new(), Vec::new());
        let code = run_helper(
            &path,
            &manifest.helper_label,
            manifest.uid,
            manifest.uid,
            &world.deps(),
            &mut out,
            &mut err,
        );
        (
            code,
            String::from_utf8(out).unwrap(),
            String::from_utf8(err).unwrap(),
        )
    }

    fn state_of(world: &World, manifest: &Manifest) -> RestartState {
        world.status(manifest).state
    }

    #[test]
    fn commits_a_new_pid_with_the_same_identity_and_preserves_every_artifact() {
        let world = World::installed();
        world.replace_on_signal(200);
        let manifest = world.manifest();
        let before = [
            sha256_file(&manifest.binary_path).unwrap(),
            sha256_file(&manifest.plist_path).unwrap(),
            sha256_file(&manifest.deployed_sha_path).unwrap(),
        ];

        let (code, out, _) = run(&world, &manifest);

        assert_eq!((code, out.trim()), (0, "committed"));
        let status = world.status(&manifest);
        assert_eq!(status.state, RestartState::Committed);
        assert_eq!(
            (status.previous_pid, status.running_pid),
            (Some(100), Some(200))
        );
        assert_eq!(*world.signals.borrow(), [100]);
        assert!(world.bootstraps.borrow().is_empty());
        assert_eq!(
            *world.bootouts.borrow(),
            [format!("gui/{}/{}", manifest.uid, manifest.helper_label)]
        );
        assert_eq!(
            before,
            [
                sha256_file(&manifest.binary_path).unwrap(),
                sha256_file(&manifest.plist_path).unwrap(),
                sha256_file(&manifest.deployed_sha_path).unwrap(),
            ]
        );
        assert!(
            !manifest.active_path.exists(),
            "terminal result releases its own claim"
        );
    }

    #[test]
    fn a_short_or_non_socket_activated_identity_is_rejected_before_any_signal() {
        for (report, expected) in [
            (
                crate::identity::RuntimeReport {
                    git_sha: Some("abc1234".to_owned()),
                    ..report_for(&identity(), true)
                },
                "40-character git SHA",
            ),
            (report_for(&identity(), false), "socket activation"),
        ] {
            let world = World::installed();
            *world.report.borrow_mut() = Ok(report);
            let manifest = world.manifest();
            let (code, _, _) = run(&world, &manifest);
            assert_eq!(code, 1);
            assert!(world.signals.borrow().is_empty());
            let status = world.status(&manifest);
            assert_eq!(status.state, RestartState::PreconditionFailed);
            assert!(status.failure.unwrap().contains(expected));
            assert!(!manifest.active_path.exists());
        }
    }

    #[test]
    fn an_unexpected_identity_before_the_signal_is_a_precondition_failure() {
        let world = World::installed();
        *world.report.borrow_mut() = Ok(report_for(
            &crate::ids::RuntimeIdentity {
                version: "9.9.9".to_owned(),
                git_sha: sha('b'),
            },
            true,
        ));
        let manifest = world.manifest();
        run(&world, &manifest);
        assert!(world.signals.borrow().is_empty());
        assert_eq!(
            state_of(&world, &manifest),
            RestartState::PreconditionFailed
        );
    }

    #[test]
    fn a_pid_rebound_after_identity_verification_is_never_signalled() {
        let world = World::installed();
        *world.on_fetch.borrow_mut() = Some(Box::new(|world: &World| world.set_pid(101)));
        let manifest = world.manifest();
        run(&world, &manifest);
        assert!(world.signals.borrow().is_empty());
        let status = world.status(&manifest);
        assert_eq!(status.state, RestartState::PreconditionFailed);
        assert!(status.failure.unwrap().contains("PID changed"));
    }

    #[test]
    fn the_replacement_deadline_includes_the_bounded_shutdown_budget() {
        let world = World::installed();
        let manifest = world.manifest();
        let (code, _, _) = run(&world, &manifest);
        assert_eq!(code, 1);
        assert!(
            world.monotonic() >= Duration::from_secs(120),
            "{:?}",
            world.monotonic()
        );
        assert!(world.monotonic() < Duration::from_secs(125));
        let status = world.status(&manifest);
        assert_eq!(status.state, RestartState::RestartFailed);
        assert!(status
            .failure
            .unwrap()
            .contains("timed out waiting for launchd to replace PID 100"));
        assert_eq!(*world.signals.borrow(), [100]);
        assert!(!manifest.active_path.exists());
    }

    #[test]
    fn identity_verified_against_a_later_pid_is_a_restart_failure() {
        let world = World::installed();
        world.replace_on_signal(200);
        let hook: crate::testing::SignalHook = Box::new(|world: &World| {
            if world
                .job
                .borrow()
                .as_ref()
                .is_some_and(|job| job.pid == 200)
            {
                world.set_pid(300);
            }
        });
        *world.on_fetch.borrow_mut() = Some(hook);
        let manifest = world.manifest();
        run(&world, &manifest);
        let status = world.status(&manifest);
        assert_eq!(status.state, RestartState::RestartFailed);
        assert!(status.failure.unwrap().contains("runtime PID changed"));
    }

    #[test]
    fn a_wrong_identity_after_the_signal_is_restart_failed_without_rollback_claims() {
        let world = World::installed();
        world.replace_on_signal(200);
        let replace = world.on_signal.borrow_mut().take().unwrap();
        *world.on_signal.borrow_mut() = Some(Box::new(move |world: &World| {
            replace(world);
            *world.report.borrow_mut() = Ok(report_for(
                &crate::ids::RuntimeIdentity {
                    version: "1.2.3".to_owned(),
                    git_sha: sha('c'),
                },
                true,
            ));
        }));
        let manifest = world.manifest();
        let (code, _, _) = run(&world, &manifest);
        assert_eq!(code, 1);
        let text = fs::read_to_string(&manifest.status_path).unwrap();
        let status = world.status(&manifest);
        assert_eq!(status.state, RestartState::RestartFailed);
        assert!(status.failure.unwrap().contains("did not match"));
        assert!(!text.contains("rollback"));
        assert!(!manifest.active_path.exists());
    }

    #[test]
    fn an_artifact_changed_before_or_during_the_probe_blocks_the_signal() {
        let world = World::installed();
        let manifest = world.manifest();
        fs::write(&manifest.binary_path, b"replaced").unwrap();
        run(&world, &manifest);
        assert!(world.signals.borrow().is_empty());
        assert!(world
            .status(&manifest)
            .failure
            .unwrap()
            .contains("binary checksum mismatch"));

        let world = World::installed();
        let manifest = world.manifest();
        let plist = manifest.plist_path.clone();
        *world.on_fetch.borrow_mut() =
            Some(Box::new(move |_| fs::write(&plist, b"changed").unwrap()));
        run(&world, &manifest);
        assert!(world.signals.borrow().is_empty());
        assert!(world
            .status(&manifest)
            .failure
            .unwrap()
            .contains("plist checksum mismatch"));
    }

    #[test]
    fn a_loaded_job_that_differs_from_the_installation_is_never_signalled() {
        type Edit = Box<dyn Fn(&mut crate::testing::JobSpec)>;
        let edits: Vec<(&str, Edit)> = vec![
            (
                "keepalive",
                Box::new(|job| job.properties = "runatload".to_owned()),
            ),
            (
                "listener",
                Box::new(|job| job.socket_services = vec!["9999".to_owned()]),
            ),
            (
                "program",
                Box::new(|job| job.program_path = "/elsewhere/phoenix".into()),
            ),
        ];
        for (name, edit) in edits {
            let world = World::installed();
            world.edit_job(edit);
            let manifest = world.manifest();
            run(&world, &manifest);
            assert!(world.signals.borrow().is_empty(), "{name}");
            assert_eq!(
                state_of(&world, &manifest),
                RestartState::PreconditionFailed,
                "{name}"
            );
        }
    }

    #[test]
    fn an_unloaded_job_and_a_launchctl_failure_are_distinct_precondition_failures() {
        let world = World::installed();
        *world.job.borrow_mut() = None;
        let manifest = world.manifest();
        run(&world, &manifest);
        assert!(world
            .status(&manifest)
            .failure
            .unwrap()
            .contains("state=not_loaded"));

        let world = World::installed();
        *world.print_failure.borrow_mut() = Some((64, "domain temporarily unavailable".to_owned()));
        let manifest = world.manifest();
        run(&world, &manifest);
        let failure = world.status(&manifest).failure.unwrap();
        assert!(
            failure.contains("exit 64") && failure.contains("temporarily unavailable"),
            "{failure}"
        );
    }

    #[test]
    fn an_unowned_claim_stops_the_restart_and_is_not_removed() {
        let world = World::installed();
        let manifest = world.manifest();
        fs::write(&manifest.active_path, "someone-else\n").unwrap();
        run(&world, &manifest);
        assert!(world.signals.borrow().is_empty());
        assert_eq!(
            state_of(&world, &manifest),
            RestartState::PreconditionFailed
        );
        assert_eq!(
            fs::read_to_string(&manifest.active_path).unwrap(),
            "someone-else\n"
        );
    }

    #[test]
    fn a_held_activation_lock_rejects_cleanly_and_releases_the_claim() {
        let world = World::installed();
        let manifest = world.manifest();
        fs::create_dir_all(manifest.lock_path.parent().unwrap()).unwrap();
        let holder = fs::File::create(&manifest.lock_path).unwrap();
        holder.lock().unwrap();
        let (code, _, err) = run(&world, &manifest);
        assert_eq!(code, 1);
        assert!(err.contains("another production operation is activating"));
        assert!(world.signals.borrow().is_empty());
        assert_eq!(
            state_of(&world, &manifest),
            RestartState::RejectedConcurrent
        );
        assert!(!manifest.active_path.exists());
    }

    #[test]
    fn lock_open_failure_is_terminal_and_releases_the_claim() {
        let world = World::installed();
        let manifest = world.manifest();
        fs::create_dir_all(&manifest.lock_path).unwrap();
        let (code, _, _) = run(&world, &manifest);
        assert_eq!(code, 1);
        let status = world.status(&manifest);
        assert_eq!(status.state, RestartState::PreconditionFailed);
        assert!(status.failure.unwrap().contains("directory"));
        assert!(!manifest.active_path.exists());
        assert_eq!(world.bootouts.borrow().len(), 1);
    }

    #[test]
    fn the_claim_is_retained_when_no_terminal_status_can_be_written() {
        let world = World::installed();
        let manifest = world.manifest();
        fs::create_dir_all(&manifest.lock_path).unwrap();
        fs::remove_file(&manifest.status_path).unwrap();
        fs::create_dir(&manifest.status_path).unwrap();
        let (code, _, _) = run(&world, &manifest);
        assert_eq!(code, 1);
        assert!(manifest.active_path.exists());
    }

    #[test]
    fn only_the_owning_transaction_releases_the_marker() {
        let world = World::installed();
        let manifest = world.manifest();
        let other = TransactionId::parse("other").unwrap();
        assert!(
            !release_restart_claim(&manifest.active_path, &manifest.claim_lock_path, &other)
                .unwrap()
        );
        assert!(manifest.active_path.exists());
        assert!(release_restart_claim(
            &manifest.active_path,
            &manifest.claim_lock_path,
            &manifest.transaction_id
        )
        .unwrap());
        assert!(!manifest.active_path.exists());
    }

    #[test]
    fn manifests_of_other_protocols_or_shapes_are_rejected_without_conversion() {
        let world = World::installed();
        let manifest = world.manifest();
        let mut value = serde_json::to_value(&manifest).unwrap();
        let path = manifest.status_path.parent().unwrap().join("manifest.json");
        let load = |value: &serde_json::Value| {
            fs::write(&path, value.to_string()).unwrap();
            Manifest::load(&path, manifest.uid)
        };
        assert!(load(&value).is_ok());

        value["manifest_version"] = 2.into();
        assert!(load(&value)
            .unwrap_err()
            .message
            .contains("unsupported handoff protocol 2"));
        value["manifest_version"] = 3.into();

        let mut with_env = value.clone();
        with_env["environment"] = serde_json::json!({"TOKEN": SECRET});
        assert!(load(&with_env).is_err());

        let mut short = value.clone();
        short["expected"]["git_sha"] = "abc1234".into();
        assert!(load(&short).is_err());

        let mut remote = value.clone();
        remote["health_url"] = "http://example.com:8031/api/version".into();
        assert!(load(&remote).is_err());

        fs::write(&manifest.deployed_sha_path, format!("{}\n", sha('b'))).unwrap();
        assert!(load(&value)
            .unwrap_err()
            .message
            .contains("deployed source commit"));
        fs::write(&manifest.deployed_sha_path, format!("{}\n", sha('a'))).unwrap();

        assert!(Manifest::load(&path, manifest.uid + 1)
            .unwrap_err()
            .message
            .contains("UID"));
    }

    #[test]
    fn a_helper_started_with_a_different_identity_does_nothing() {
        let world = World::installed();
        let manifest = world.manifest();
        let path = world.write_manifest(&manifest);
        let (mut out, mut err) = (Vec::new(), Vec::new());
        let code = run_helper(
            &path,
            "some.other.helper",
            manifest.uid,
            manifest.uid,
            &world.deps(),
            &mut out,
            &mut err,
        );
        assert_eq!(code, 1);
        assert!(world.signals.borrow().is_empty());
        assert_eq!(state_of(&world, &manifest), RestartState::Prepared);
    }

    #[test]
    fn status_and_logs_never_contain_plist_environment_values() {
        let world = World::installed();
        world.replace_on_signal(200);
        let manifest = world.manifest();
        let (_, out, err) = run(&world, &manifest);
        let mut all = vec![out, err];
        for path in [&manifest.status_path, &world.write_manifest(&manifest)] {
            all.push(fs::read_to_string(path).unwrap());
        }
        assert!(all.iter().all(|text| !text.contains(SECRET)));
    }
}
