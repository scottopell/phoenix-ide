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
        target.binary_path.to_string_lossy().into_owned(),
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

        let protocol = self.deps.host.helper_protocol(&target.binary_path)?;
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
