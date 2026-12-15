//! The restart initiator: validates the installed runtime, claims the shared
//! host-operation fence, and hands the restart to an independent one-shot
//! `LaunchAgent` that runs the installed executable in helper mode.

use std::fs;
use std::path::PathBuf;

use crate::deps::Deps;
use crate::error::{Error, ErrorCode};
use crate::fence::{claim_restart, release_restart_claim, ClaimError, ClaimOwner, FencePaths};
use crate::fsutil::{atomic_write, mkdir_durable};
use crate::ids::{RuntimeIdentity, TransactionId};
use crate::installed::{verify_installed_runtime, InstalledRuntime};
use crate::manifest::Manifest;
use crate::status::{status_path, write_status, RestartState, RestartStatus};
use crate::target::{Target, RESTART_HELPER_PREFIX};
use crate::HANDOFF_PROTOCOL_VERSION;

pub const SHUTDOWN_TIMEOUT_SECS: u64 = 60;
pub const TRANSITION_TIMEOUT_SECS: u64 = 60;
pub const HEALTH_TIMEOUT_SECS: u64 = 120;
const RETAINED_TRANSACTIONS: usize = 5;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Prepared {
    pub transaction_id: TransactionId,
    pub status_path: PathBuf,
    pub helper_label: String,
    pub previous_pid: u32,
    pub expected: RuntimeIdentity,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PrepareFailure {
    pub transaction_id: TransactionId,
    pub status_path: PathBuf,
    /// The durable state, or `Preparing` when a marker or status may remain
    /// unresolved for an operator.
    pub state: RestartState,
    pub error: Error,
}

fn helper_plist(
    label: &str,
    target: &Target,
    manifest_path: &std::path::Path,
) -> Result<Vec<u8>, Error> {
    let arguments: Vec<plist::Value> = [
        target.helper_binary.to_string_lossy().into_owned(),
        "launchd".to_owned(),
        "restart-helper".to_owned(),
        "--manifest".to_owned(),
        manifest_path.to_string_lossy().into_owned(),
        "--helper-label".to_owned(),
        label.to_owned(),
        "--uid".to_owned(),
        target.uid.to_string(),
    ]
    .into_iter()
    .map(plist::Value::String)
    .collect();
    let log = target.restart_log_path().to_string_lossy().into_owned();
    let mut dict = plist::Dictionary::new();
    dict.insert("Label".to_owned(), plist::Value::String(label.to_owned()));
    dict.insert(
        "ProgramArguments".to_owned(),
        plist::Value::Array(arguments),
    );
    dict.insert("RunAtLoad".to_owned(), plist::Value::Boolean(true));
    dict.insert(
        "StandardOutPath".to_owned(),
        plist::Value::String(log.clone()),
    );
    dict.insert("StandardErrorPath".to_owned(), plist::Value::String(log));
    let mut bytes = Vec::new();
    plist::to_writer_xml(&mut bytes, &plist::Value::Dictionary(dict))
        .map_err(|error| Error::internal("could not encode the helper plist", &error))?;
    Ok(bytes)
}

fn prune_transactions(target: &Target, current: &TransactionId, fence: &FencePaths) {
    let mut preserved = vec![current.to_string()];
    if let ClaimOwner::Owner(owner) = ClaimOwner::read(&fence.restart_active) {
        preserved.push(owner);
    }
    let Ok(entries) = fs::read_dir(target.transactions_dir()) else {
        return;
    };
    let mut old: Vec<_> = entries
        .filter_map(Result::ok)
        .filter(|entry| {
            entry.path().is_dir()
                && !preserved.contains(&entry.file_name().to_string_lossy().into_owned())
        })
        .filter_map(|entry| {
            let modified = entry
                .metadata()
                .and_then(|metadata| metadata.modified())
                .ok()?;
            Some((modified, entry.path()))
        })
        .collect();
    old.sort_by(|a, b| b.0.cmp(&a.0));
    for (_, path) in old.into_iter().skip(RETAINED_TRANSACTIONS) {
        let _ = fs::remove_dir_all(path);
    }
}

struct Handoff<'a> {
    target: &'a Target,
    deps: &'a Deps<'a>,
    fence: &'a FencePaths,
    transaction: &'a TransactionId,
    created_at: &'a str,
}

impl Handoff<'_> {
    fn status(&self, state: RestartState) -> RestartStatus {
        let mut status = RestartStatus::new(self.transaction, self.created_at, state);
        status.updated_at = self.deps.clock.timestamp();
        status
    }

    /// Any error means the helper was not started.
    fn run(&self) -> Result<Prepared, Error> {
        let target = self.target;
        let installed = verify_installed_runtime(target, self.deps)?;
        prune_transactions(target, self.transaction, self.fence);

        let protocol = self.deps.host.helper_protocol(&target.helper_binary)?;
        if protocol != HANDOFF_PROTOCOL_VERSION {
            return Err(Error::new(
                ErrorCode::NotRestartable,
                format!(
                    "installed binary uses restart handoff protocol {protocol}; expected {HANDOFF_PROTOCOL_VERSION}; \
                     run './dev.py prod deploy' to install a matching binary"
                ),
            ));
        }

        let staging = status_path(target, self.transaction)
            .parent()
            .map(std::path::Path::to_path_buf)
            .unwrap_or_default();
        let helper_label = format!("{RESTART_HELPER_PREFIX}.{}", self.transaction);
        let manifest_path = staging.join("manifest.json");
        let helper_plist_path = staging.join("helper.plist");
        let io_error = |context: &str, error: &std::io::Error| Error::internal(context, error);

        atomic_write(
            &helper_plist_path,
            &helper_plist(&helper_label, target, &manifest_path)?,
            0o600,
        )
        .map_err(|error| io_error("could not write the helper plist", &error))?;
        let manifest = self.manifest(&installed, &helper_label);
        let manifest_json = serde_json::to_string_pretty(&manifest)
            .map_err(|error| Error::internal("could not encode the manifest", &error))?;
        atomic_write(
            &manifest_path,
            format!("{manifest_json}\n").as_bytes(),
            0o400,
        )
        .map_err(|error| io_error("could not write the manifest", &error))?;
        installed.require_unchanged()?;

        let mut prepared = self.status(RestartState::Prepared);
        prepared.expected_version = Some(installed.identity.version.clone());
        prepared.expected_git_sha = Some(installed.identity.git_sha.to_string());
        prepared.previous_pid = Some(installed.pid);
        write_status(&status_path(target, self.transaction), &prepared)
            .map_err(|error| io_error("could not record the prepared status", &error))?;

        match self
            .deps
            .launchctl
            .bootstrap(&target.domain(), &helper_plist_path)
        {
            Ok(output) if output.success() => {}
            Ok(output) => {
                let detail = output.detail();
                let suffix = if detail.is_empty() {
                    String::new()
                } else {
                    format!(": {detail}")
                };
                return Err(Error::new(
                    ErrorCode::HandoffRejected,
                    format!("could not hand restart to launchd{suffix}"),
                ));
            }
            Err(error) => {
                return Err(Error::new(
                    ErrorCode::HandoffRejected,
                    format!("could not hand restart to launchd: {error}"),
                ));
            }
        }
        Ok(Prepared {
            transaction_id: self.transaction.clone(),
            status_path: status_path(target, self.transaction),
            helper_label,
            previous_pid: installed.pid,
            expected: installed.identity,
        })
    }

    fn manifest(&self, installed: &InstalledRuntime, helper_label: &str) -> Manifest {
        let target = self.target;
        Manifest {
            manifest_version: HANDOFF_PROTOCOL_VERSION,
            transaction_id: self.transaction.clone(),
            expected: installed.identity.clone(),
            previous_pid: installed.pid,
            binary_path: installed.binary.path.clone(),
            binary_sha256: installed.binary.sha256.clone(),
            plist_path: installed.plist.path.clone(),
            plist_sha256: installed.plist.sha256.clone(),
            socket_service: installed.socket_port,
            deployed_sha_path: installed.deployed_sha.path.clone(),
            deployed_sha256: installed.deployed_sha.sha256.clone(),
            label: target.label.clone(),
            helper_label: helper_label.to_owned(),
            uid: target.uid,
            health_url: installed.endpoint.url().to_owned(),
            health_insecure_tls: installed.endpoint.insecure_tls(),
            active_path: self.fence.restart_active.clone(),
            status_path: status_path(target, self.transaction),
            lock_path: self.fence.activate_lock.clone(),
            claim_lock_path: self.fence.claim_lock.clone(),
            created_at: self.created_at.to_owned(),
            shutdown_timeout_secs: SHUTDOWN_TIMEOUT_SECS,
            transition_timeout_secs: TRANSITION_TIMEOUT_SECS,
            health_timeout_secs: HEALTH_TIMEOUT_SECS,
        }
    }
}

/// Validate, claim and hand the restart to its helper. On success the helper
/// owns the claim; on failure before the handoff only this transaction's own
/// claim is released.
pub fn prepare(target: &Target, deps: &Deps<'_>) -> Result<Prepared, PrepareFailure> {
    let transaction = TransactionId::generate(phoenix_time::utc_now());
    let created_at = deps.clock.timestamp();
    let path = status_path(target, &transaction);
    let fence = FencePaths::for_target(target);
    let handoff = Handoff {
        target,
        deps,
        fence: &fence,
        transaction: &transaction,
        created_at: &created_at,
    };
    let fail = |state: RestartState, error: Error| PrepareFailure {
        transaction_id: transaction.clone(),
        status_path: path.clone(),
        state,
        error,
    };

    let staging = path
        .parent()
        .map(std::path::Path::to_path_buf)
        .unwrap_or_default();
    mkdir_durable(&staging, 0o700)
        .and_then(|()| write_status(&path, &handoff.status(RestartState::Preparing)))
        .map_err(|error| {
            fail(
                RestartState::PreconditionFailed,
                Error::internal("could not create the restart transaction", &error),
            )
        })?;

    let terminal = |state: RestartState, error: Error| -> PrepareFailure {
        let mut status = handoff.status(state);
        status.failure = Some(error.message.clone());
        match write_status(&path, &status) {
            Ok(()) => fail(state, error),
            Err(write) => fail(
                RestartState::Preparing,
                Error::new(
                    ErrorCode::Internal,
                    format!(
                        "{} (its status could not be recorded: {write})",
                        error.message
                    ),
                ),
            ),
        }
    };

    match claim_restart(&fence, &transaction) {
        Ok(()) => {}
        Err(ClaimError::Concurrent(message)) => {
            return Err(terminal(
                RestartState::RejectedConcurrent,
                Error::new(ErrorCode::ConcurrentOperation, message),
            ));
        }
        Err(ClaimError::Acquisition(message)) => {
            return Err(terminal(
                RestartState::PreconditionFailed,
                Error::new(ErrorCode::Internal, message),
            ));
        }
        Err(ClaimError::Ambiguous(message)) => {
            return Err(fail(
                RestartState::Preparing,
                Error::new(ErrorCode::Internal, message),
            ));
        }
    }

    handoff.run().map_err(|error| {
        let failure = terminal(RestartState::PreconditionFailed, error);
        if failure.state == RestartState::PreconditionFailed {
            if let Err(release) =
                release_restart_claim(&fence.restart_active, &fence.claim_lock, &transaction)
            {
                return PrepareFailure {
                    error: Error::new(
                        failure.error.code,
                        format!(
                            "{} (its restart marker could not be released: {release})",
                            failure.error.message
                        ),
                    ),
                    ..failure
                };
            }
        }
        failure
    })
}

#[cfg(test)]
#[allow(clippy::pedantic)]
mod tests {
    use std::fs;
    use std::os::unix::fs::PermissionsExt;
    use std::path::Path;

    use super::*;
    use crate::launchctl::CommandOutput;
    use crate::status::{read_status, StatusRead};
    use crate::testing::{identity, report_for, sha, World, SECRET};

    fn only_transaction(world: &World) -> RestartStatus {
        let mut statuses = crate::status::read_all_statuses(&world.target);
        assert_eq!(statuses.len(), 1, "{statuses:?}");
        statuses.remove(0)
    }

    fn files_under(root: &Path) -> Vec<PathBuf> {
        let mut found = Vec::new();
        let mut pending = vec![root.to_path_buf()];
        while let Some(directory) = pending.pop() {
            for entry in fs::read_dir(directory).unwrap().filter_map(Result::ok) {
                let path = entry.path();
                if path.is_dir() {
                    pending.push(path);
                } else {
                    found.push(path);
                }
            }
        }
        found
    }

    fn failure(world: &World) -> PrepareFailure {
        prepare(&world.target, &world.deps()).unwrap_err()
    }

    #[test]
    fn hands_off_to_a_helper_running_the_installed_binary_with_a_secret_free_manifest() {
        let world = World::installed();
        let prepared = prepare(&world.target, &world.deps()).unwrap();

        assert_eq!(prepared.previous_pid, 100);
        assert_eq!(prepared.expected, identity());
        assert_eq!(only_transaction(&world).state, RestartState::Prepared);
        assert_eq!(
            fs::read_to_string(world.restart_active()).unwrap().trim(),
            prepared.transaction_id.as_str()
        );

        let staging = prepared.status_path.parent().unwrap();
        let manifest_path = staging.join("manifest.json");
        assert_eq!(
            fs::metadata(&manifest_path).unwrap().permissions().mode() & 0o777,
            0o400
        );
        let manifest = Manifest::load(&manifest_path, world.target.uid).unwrap();
        assert_eq!(manifest.previous_pid, 100);
        assert_eq!(manifest.label, world.target.label);
        assert_eq!(manifest.health_url, "http://localhost:8031/api/version");

        let helper_plist = plist::Value::from_file(staging.join("helper.plist")).unwrap();
        let helper_plist = helper_plist.as_dictionary().unwrap();
        let arguments: Vec<&str> = helper_plist["ProgramArguments"]
            .as_array()
            .unwrap()
            .iter()
            .map(|value| value.as_string().unwrap())
            .collect();
        assert_eq!(arguments[0], world.target.binary_path.to_str().unwrap());
        assert_eq!(&arguments[1..3], ["launchd", "restart-helper"]);
        assert_eq!(
            helper_plist["Label"].as_string().unwrap(),
            prepared.helper_label
        );
        assert_eq!(*world.bootstraps.borrow(), [staging.join("helper.plist")]);

        assert!(
            world.signals.borrow().is_empty(),
            "preparing never signals the target"
        );
        for path in files_under(&world.target.restart_dir()) {
            assert!(
                !fs::read_to_string(&path).unwrap().contains(SECRET),
                "{}",
                path.display()
            );
        }
    }

    #[test]
    fn leaves_the_installed_artifacts_untouched() {
        let world = World::installed();
        let before: Vec<_> = [
            &world.target.binary_path,
            &world.target.plist_path,
            &world.target.deployed_sha_path,
        ]
        .iter()
        .map(|path| fs::read(path).unwrap())
        .collect();
        prepare(&world.target, &world.deps()).unwrap();
        let after: Vec<_> = [
            &world.target.binary_path,
            &world.target.plist_path,
            &world.target.deployed_sha_path,
        ]
        .iter()
        .map(|path| fs::read(path).unwrap())
        .collect();
        assert_eq!(before, after);
    }

    #[test]
    fn refuses_installations_it_cannot_restart_and_releases_only_its_own_claim() {
        type Setup = Box<dyn Fn(&World)>;
        let cases: Vec<(&str, ErrorCode, Setup)> = vec![
            (
                "not installed",
                ErrorCode::NotInstalled,
                Box::new(|world| fs::remove_file(&world.target.binary_path).unwrap()),
            ),
            (
                "not loaded",
                ErrorCode::NotLoaded,
                Box::new(|world| *world.job.borrow_mut() = None),
            ),
            (
                "launchctl failure",
                ErrorCode::LaunchctlFailed,
                Box::new(|world| {
                    *world.print_failure.borrow_mut() = Some((64, "permission denied".to_owned()))
                }),
            ),
            (
                "not running",
                ErrorCode::NotRunning,
                Box::new(|world| world.edit_job(|job| job.state = "waiting".to_owned())),
            ),
            (
                "loaded without keepalive",
                ErrorCode::NotRestartable,
                Box::new(|world| world.edit_job(|job| job.properties = "runatload".to_owned())),
            ),
            (
                "listener mismatch",
                ErrorCode::NotRestartable,
                Box::new(|world| world.edit_job(|job| job.socket_services = vec!["1".to_owned()])),
            ),
            (
                "runtime not socket activated",
                ErrorCode::NotSocketActivated,
                Box::new(|world| *world.report.borrow_mut() = Ok(report_for(&identity(), false))),
            ),
            (
                "short runtime sha",
                ErrorCode::NoExactIdentity,
                Box::new(|world| {
                    *world.report.borrow_mut() = Ok(crate::identity::RuntimeReport {
                        git_sha: Some("abc1234".to_owned()),
                        ..report_for(&identity(), true)
                    });
                }),
            ),
            (
                "runtime unreachable",
                ErrorCode::NoExactIdentity,
                Box::new(|world| *world.report.borrow_mut() = Err("connection refused".to_owned())),
            ),
            (
                "binary differs from runtime",
                ErrorCode::NoExactIdentity,
                Box::new(|world| {
                    *world.build_identity.borrow_mut() = Ok(crate::ids::RuntimeIdentity {
                        version: "1.2.3".to_owned(),
                        git_sha: sha('b'),
                    });
                }),
            ),
            (
                "deployed sha differs",
                ErrorCode::NoExactIdentity,
                Box::new(|world| {
                    fs::write(&world.target.deployed_sha_path, format!("{}\n", sha('b'))).unwrap()
                }),
            ),
            (
                "short deployed sha",
                ErrorCode::NoExactIdentity,
                Box::new(|world| fs::write(&world.target.deployed_sha_path, "abc1234\n").unwrap()),
            ),
            (
                "helper protocol mismatch",
                ErrorCode::NotRestartable,
                Box::new(|world| world.protocol.set(2)),
            ),
        ];
        for (name, code, setup) in cases {
            let world = World::installed();
            setup(&world);
            let failed = failure(&world);
            assert_eq!(failed.error.code, code, "{name}: {}", failed.error);
            assert_eq!(failed.state, RestartState::PreconditionFailed, "{name}");
            let status = only_transaction(&world);
            assert_eq!(status.state, RestartState::PreconditionFailed, "{name}");
            assert_eq!(
                status.failure.as_deref(),
                Some(failed.error.message.as_str()),
                "{name}"
            );
            assert!(!world.restart_active().exists(), "{name}: claim released");
            assert!(world.bootstraps.borrow().is_empty(), "{name}");
            assert!(world.signals.borrow().is_empty(), "{name}");
        }
    }

    #[test]
    fn a_rejected_bootstrap_is_a_precondition_failure_that_releases_the_claim() {
        let world = World::installed();
        *world.bootstrap_result.borrow_mut() = Ok(CommandOutput {
            status: Some(5),
            stdout: String::new(),
            stderr: "Bootstrap failed: 5: Input/output error".to_owned(),
        });
        let failed = failure(&world);
        assert_eq!(failed.error.code, ErrorCode::HandoffRejected);
        assert!(failed.error.message.contains("Input/output error"));
        assert_eq!(
            only_transaction(&world).state,
            RestartState::PreconditionFailed
        );
        assert!(!world.restart_active().exists());
    }

    #[test]
    fn a_concurrent_deploy_or_restart_is_rejected_durably_without_touching_the_owner() {
        let world = World::installed();
        fs::create_dir_all(world.target.deploy_dir()).unwrap();
        fs::write(world.deploy_active(), "deploy-owner\n").unwrap();
        let failed = failure(&world);
        assert_eq!(failed.state, RestartState::RejectedConcurrent);
        assert_eq!(failed.error.code, ErrorCode::ConcurrentOperation);
        assert!(failed.error.message.contains("deploy-owner"));
        let status = only_transaction(&world);
        assert_eq!(status.state, RestartState::RejectedConcurrent);
        assert_eq!(
            fs::read_to_string(world.deploy_active()).unwrap(),
            "deploy-owner\n"
        );
        assert!(!world.restart_active().exists());
        assert!(world.bootstraps.borrow().is_empty());

        let world = World::installed();
        fs::create_dir_all(world.target.restart_dir()).unwrap();
        fs::write(world.restart_active(), "restart-owner\n").unwrap();
        let failed = failure(&world);
        assert_eq!(failed.state, RestartState::RejectedConcurrent);
        assert_eq!(
            fs::read_to_string(world.restart_active()).unwrap(),
            "restart-owner\n"
        );
    }

    #[test]
    fn a_claim_lock_failure_is_terminal_and_holds_no_marker() {
        let world = World::installed();
        fs::create_dir_all(world.target.deploy_dir().join("claim.lock")).unwrap();
        let failed = failure(&world);
        assert_eq!(failed.state, RestartState::PreconditionFailed);
        assert!(failed.error.message.contains("claim"));
        assert!(!world.restart_active().exists());
    }

    #[test]
    fn the_claim_is_retained_when_the_failure_cannot_be_recorded() {
        if nix::unistd::geteuid().is_root() {
            return;
        }
        let world = World::installed();
        let transactions = world.target.transactions_dir();
        *world.on_fetch.borrow_mut() = Some(Box::new(move |_| {
            for entry in fs::read_dir(&transactions).unwrap().filter_map(Result::ok) {
                fs::set_permissions(entry.path(), fs::Permissions::from_mode(0o500)).unwrap();
            }
        }));
        *world.report.borrow_mut() = Err("down".to_owned());
        let failed = failure(&world);
        assert_eq!(failed.state, RestartState::Preparing);
        assert!(
            world.restart_active().exists(),
            "an unrecordable failure keeps the marker for an operator"
        );
        for entry in fs::read_dir(world.target.transactions_dir())
            .unwrap()
            .filter_map(Result::ok)
        {
            fs::set_permissions(entry.path(), fs::Permissions::from_mode(0o700)).unwrap();
            assert!(
                matches!(read_status(&entry.path().join("status.json")), StatusRead::Found(status) if status.state == RestartState::Preparing)
            );
        }
    }

    #[test]
    fn retention_keeps_the_current_and_active_transactions_and_five_others() {
        let world = World::installed();
        let transactions = world.target.transactions_dir();
        fs::create_dir_all(&transactions).unwrap();
        for name in ["active-owner", "current-request"] {
            fs::create_dir(transactions.join(name)).unwrap();
        }
        for index in 0..7 {
            let path = transactions.join(format!("rejected-{index}"));
            fs::create_dir(&path).unwrap();
            let time = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1000 + index);
            fs::File::open(&path).unwrap().set_modified(time).unwrap();
        }
        fs::create_dir_all(world.target.restart_dir()).unwrap();
        fs::write(world.restart_active(), "active-owner\n").unwrap();
        let current = TransactionId::parse("current-request").unwrap();
        prune_transactions(
            &world.target,
            &current,
            &FencePaths::for_target(&world.target),
        );
        assert!(
            transactions.join("active-owner").is_dir()
                && transactions.join("current-request").is_dir()
        );
        let kept: Vec<_> = (0..7)
            .filter(|index| transactions.join(format!("rejected-{index}")).is_dir())
            .collect();
        assert_eq!(kept, [2, 3, 4, 5, 6]);
    }
}
