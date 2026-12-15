use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::fsutil::atomic_write;
use crate::ids::TransactionId;
use crate::target::Target;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RestartState {
    Preparing,
    Prepared,
    Restarting,
    Committed,
    PreconditionFailed,
    RestartFailed,
    RejectedConcurrent,
}

impl RestartState {
    #[must_use]
    pub fn is_terminal(self) -> bool {
        match self {
            Self::Committed
            | Self::PreconditionFailed
            | Self::RestartFailed
            | Self::RejectedConcurrent => true,
            Self::Preparing | Self::Prepared | Self::Restarting => false,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SourceKind {
    InstalledRestart,
}

/// Durable restart result. Every field is always serialized, so a missing key
/// is never a second encoding of "unknown".
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RestartStatus {
    pub transaction_id: TransactionId,
    pub state: RestartState,
    pub source_kind: SourceKind,
    pub expected_version: Option<String>,
    pub expected_git_sha: Option<String>,
    pub previous_pid: Option<u32>,
    pub running_pid: Option<u32>,
    pub created_at: String,
    pub updated_at: String,
    pub failure: Option<String>,
}

impl RestartStatus {
    #[must_use]
    pub fn new(transaction_id: &TransactionId, created_at: &str, state: RestartState) -> Self {
        Self {
            transaction_id: transaction_id.clone(),
            state,
            source_kind: SourceKind::InstalledRestart,
            expected_version: None,
            expected_git_sha: None,
            previous_pid: None,
            running_pid: None,
            created_at: created_at.to_owned(),
            updated_at: created_at.to_owned(),
            failure: None,
        }
    }
}

pub fn write_status(path: &Path, status: &RestartStatus) -> std::io::Result<()> {
    let mut text = serde_json::to_string_pretty(status).map_err(std::io::Error::other)?;
    text.push('\n');
    atomic_write(path, text.as_bytes(), 0o600)
}

#[derive(Debug)]
pub enum StatusRead {
    Missing,
    Unreadable,
    Found(Box<RestartStatus>),
}

#[must_use]
pub fn status_path(target: &Target, transaction: &TransactionId) -> PathBuf {
    target
        .transactions_dir()
        .join(transaction.as_str())
        .join("status.json")
}

#[must_use]
pub fn read_status(path: &Path) -> StatusRead {
    match fs::read_to_string(path) {
        Ok(text) => match serde_json::from_str::<RestartStatus>(&text) {
            Ok(status) => StatusRead::Found(Box::new(status)),
            Err(_) => StatusRead::Unreadable,
        },
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => StatusRead::Missing,
        Err(_) => StatusRead::Unreadable,
    }
}

/// Whether the file at `path` is a durable terminal status for `transaction`.
#[must_use]
pub fn is_durable_terminal(path: &Path, transaction: &TransactionId) -> bool {
    match read_status(path) {
        StatusRead::Found(status) => {
            status.transaction_id == *transaction && status.state.is_terminal()
        }
        StatusRead::Missing | StatusRead::Unreadable => false,
    }
}

/// Every readable restart status under the transactions directory.
#[must_use]
pub fn read_all_statuses(target: &Target) -> Vec<RestartStatus> {
    let Ok(entries) = fs::read_dir(target.transactions_dir()) else {
        return Vec::new();
    };
    entries
        .filter_map(Result::ok)
        .filter_map(
            |entry| match read_status(&entry.path().join("status.json")) {
                StatusRead::Found(status) => Some(*status),
                StatusRead::Missing | StatusRead::Unreadable => None,
            },
        )
        .collect()
}

/// The status most recently completed: by update time, then creation time,
/// then id.
#[must_use]
pub fn latest(statuses: Vec<RestartStatus>) -> Option<RestartStatus> {
    statuses.into_iter().max_by(|a, b| {
        (&a.updated_at, &a.created_at, a.transaction_id.as_str()).cmp(&(
            &b.updated_at,
            &b.created_at,
            b.transaction_id.as_str(),
        ))
    })
}
