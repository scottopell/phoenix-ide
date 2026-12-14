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
            StatusRead::Missing => {
                report.unresolved = restart_claim.is_owned_by(&id);
                fail(
                    report,
                    ErrorCode::TransactionNotFound,
                    "no restart status exists for that transaction",
                )
            }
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

#[cfg(test)]
#[allow(clippy::pedantic)]
mod tests {
    use std::fs;

    use super::*;
    use crate::status::{write_status, RestartState};
    use crate::testing::World;

    fn put(world: &World, id: &str, state: RestartState, created: &str, updated: &str) {
        let transaction = TransactionId::parse(id).unwrap();
        let mut status = RestartStatus::new(&transaction, created, state);
        status.updated_at = updated.to_owned();
        write_status(&status_path(&world.target, &transaction), &status).unwrap();
    }

    #[test]
    fn latest_uses_completion_chronology_not_creation_order() {
        let world = World::installed();
        put(
            &world,
            "owner",
            RestartState::Committed,
            "2026-01-01T00:00:00+00:00",
            "2026-01-01T00:00:03+00:00",
        );
        put(
            &world,
            "rejected",
            RestartState::RejectedConcurrent,
            "2026-01-01T00:00:01+00:00",
            "2026-01-01T00:00:02+00:00",
        );
        let report = query(&world.target, None);
        assert!(report.ok);
        assert_eq!(report.transaction.unwrap().transaction_id.as_str(), "owner");
        assert_eq!(report.terminal, Some(true));
        assert!(!report.unresolved);
    }

    #[test]
    fn nothing_recorded_is_a_successful_empty_answer() {
        let world = World::installed();
        let report = query(&world.target, None);
        assert!(report.ok);
        assert!(report.transaction.is_none() && report.terminal.is_none() && !report.unresolved);
        assert!(report.deploy.is_none());
    }

    #[test]
    fn a_live_marker_without_a_readable_status_is_unresolved() {
        let world = World::installed();
        let transaction = world.target.transactions_dir().join("owner");
        fs::create_dir_all(&transaction).unwrap();
        fs::write(transaction.join("status.json"), "not-json\n").unwrap();
        fs::create_dir_all(world.target.restart_dir()).unwrap();
        fs::write(world.restart_active(), "owner\n").unwrap();
        let report = query(&world.target, None);
        assert!(report.unresolved);
        assert_eq!(report.active_restart_claim.as_deref(), Some("owner"));

        let report = query(&world.target, Some("owner"));
        assert!(!report.ok && report.unresolved);
        assert_eq!(report.error.unwrap().code, ErrorCode::StatusUnreadable);
    }

    #[test]
    fn a_transaction_is_reported_until_it_is_terminal() {
        let world = World::installed();
        put(
            &world,
            "tx-1",
            RestartState::Restarting,
            "2026-01-01T00:00:00+00:00",
            "2026-01-01T00:00:01+00:00",
        );
        let report = query(&world.target, Some("tx-1"));
        assert!(report.ok);
        assert_eq!(report.terminal, Some(false));
        put(
            &world,
            "tx-1",
            RestartState::Committed,
            "2026-01-01T00:00:00+00:00",
            "2026-01-01T00:00:09+00:00",
        );
        assert_eq!(query(&world.target, Some("tx-1")).terminal, Some(true));
    }

    #[test]
    fn a_marker_owned_by_a_transaction_without_a_status_is_unresolved() {
        let world = World::installed();
        fs::create_dir_all(world.target.restart_dir()).unwrap();
        fs::write(world.restart_active(), "ghost\n").unwrap();
        let report = query(&world.target, Some("ghost"));
        assert!(!report.ok && report.unresolved);
        assert_eq!(report.error.unwrap().code, ErrorCode::TransactionNotFound);
        assert!(!query(&world.target, Some("another")).unresolved);
    }

    #[test]
    fn invalid_and_unknown_transactions_are_structured_errors() {
        let world = World::installed();
        for (id, code) in [
            ("../../etc/passwd", ErrorCode::InvalidTransaction),
            ("", ErrorCode::InvalidTransaction),
            ("missing", ErrorCode::TransactionNotFound),
        ] {
            let report = query(&world.target, Some(id));
            assert!(!report.ok, "{id}");
            assert_eq!(report.error.unwrap().code, code, "{id}");
        }
    }

    #[test]
    fn deploy_state_and_claims_are_summarized_without_the_deploy_helper() {
        let world = World::installed();
        fs::create_dir_all(world.target.deploy_dir()).unwrap();
        fs::write(world.deploy_active(), "deploy-1\n").unwrap();
        fs::write(
            world.target.deploy_dir().join("status.json"),
            r#"{"transaction_id":"deploy-1","state":"activating","source_kind":"local_head","expected_version":"1.0.0","expected_git_sha":"abc","updated_at":"2026-01-01T00:00:00+00:00","failure":null,"manifest_version":4,"unrelated":{"a":1}}"#,
        )
        .unwrap();
        let report = query(&world.target, None);
        assert_eq!(report.active_deploy_claim.as_deref(), Some("deploy-1"));
        let deploy = report.deploy.unwrap();
        assert_eq!(
            (deploy.state.as_deref(), deploy.transaction_id.as_deref()),
            (Some("activating"), Some("deploy-1"))
        );
    }
}
