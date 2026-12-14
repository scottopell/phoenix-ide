//! Read-only restart and deploy status for machine consumers.

use std::fs;

use serde::{Deserialize, Serialize};

use crate::error::{Error, ErrorCode};
use crate::fence::{ClaimOwner, FencePaths};
use crate::ids::TransactionId;
use crate::status::{
    latest, read_all_statuses, read_status, status_path, RestartStatus, StatusRead,
};
use crate::target::Target;
use crate::OUTPUT_SCHEMA_VERSION;

/// The deploy status fields a restart observer needs. The deployment helper
/// owns the file, so every field is optional and ignored when unknown.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeploySummary {
    pub transaction_id: Option<String>,
    pub state: Option<String>,
    pub source_kind: Option<String>,
    pub expected_version: Option<String>,
    pub expected_git_sha: Option<String>,
    pub updated_at: Option<String>,
    pub failure: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct StatusReport {
    pub schema_version: u32,
    pub ok: bool,
    pub transaction: Option<RestartStatus>,
    /// Whether `transaction` reached a terminal state; `None` without one.
    pub terminal: Option<bool>,
    /// A restart marker exists with no readable matching status, so an
    /// operator must inspect it.
    pub unresolved: bool,
    pub active_restart_claim: Option<String>,
    pub active_deploy_claim: Option<String>,
    pub deploy: Option<DeploySummary>,
    pub error: Option<Error>,
}

fn read_deploy_summary(target: &Target) -> Option<DeploySummary> {
    let path = target.deploy_dir().join("status.json");
    let metadata = fs::symlink_metadata(&path).ok()?;
    if !metadata.is_file() {
        return None;
    }
    serde_json::from_str(&fs::read_to_string(path).ok()?).ok()
}

/// Report the durable status of `transaction`, or of the latest restart.
#[must_use]
pub fn query(target: &Target, transaction: Option<&str>) -> StatusReport {
    let fence = FencePaths::for_target(target);
    let restart_claim = ClaimOwner::read(&fence.restart_active);
    let mut report = StatusReport {
        schema_version: OUTPUT_SCHEMA_VERSION,
        ok: true,
        transaction: None,
        terminal: None,
        unresolved: false,
        active_restart_claim: restart_claim.describe(),
        active_deploy_claim: ClaimOwner::read(&fence.deploy_active).describe(),
        deploy: None,
        error: None,
    };

    if let Some(requested) = transaction {
        let fail = |mut report: StatusReport, code: ErrorCode, message: &str| {
            report.ok = false;
            report.error = Some(Error::new(code, message));
            report
        };
        let Ok(id) = TransactionId::parse(requested) else {
            return fail(
                report,
                ErrorCode::InvalidTransaction,
                "not a valid transaction id",
            );
        };
        return match read_status(&status_path(target, &id)) {
            StatusRead::Found(status) => {
                report.terminal = Some(status.state.is_terminal());
                report.transaction = Some(*status);
                report
            }
            StatusRead::Missing => fail(
                report,
                ErrorCode::TransactionNotFound,
                "no restart status exists for that transaction",
            ),
            StatusRead::Unreadable => {
                report.unresolved = restart_claim.is_owned_by(&id);
                fail(
                    report,
                    ErrorCode::StatusUnreadable,
                    "the restart status file is unreadable",
                )
            }
        };
    }

    let statuses = read_all_statuses(target);
    report.unresolved = match &restart_claim {
        ClaimOwner::None => false,
        ClaimOwner::Unreadable => true,
        ClaimOwner::Owner(_) => !statuses
            .iter()
            .any(|status| restart_claim.is_owned_by(&status.transaction_id)),
    };
    if let Some(status) = latest(statuses) {
        report.terminal = Some(status.state.is_terminal());
        report.transaction = Some(status);
    }
    report.deploy = read_deploy_summary(target);
    report
}
