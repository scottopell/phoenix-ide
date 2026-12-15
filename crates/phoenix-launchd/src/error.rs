use std::fmt;

use serde::Serialize;

/// Stable machine-readable failure classes. The CLI contract exposes these
/// names, so renaming a variant is a breaking change.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorCode {
    ConcurrentOperation,
    NotInstalled,
    NotLoaded,
    NotRunning,
    NotRestartable,
    NotSocketActivated,
    NoExactIdentity,
    ArtifactChanged,
    LaunchctlFailed,
    HandoffRejected,
    InvalidTransaction,
    TransactionNotFound,
    StatusUnreadable,
    Unsupported,
    Internal,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Error {
    pub code: ErrorCode,
    pub message: String,
}

impl Error {
    pub fn new(code: ErrorCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }

    pub fn internal(context: &str, source: &dyn fmt::Display) -> Self {
        Self::new(ErrorCode::Internal, format!("{context}: {source}"))
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for Error {}

pub type Result<T> = std::result::Result<T, Error>;
