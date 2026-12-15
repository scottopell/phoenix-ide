use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::error::{Error, ErrorCode, Result};
use crate::identity::HealthEndpoint;
use crate::ids::{GitSha, RuntimeIdentity, Sha256Hex, TransactionId};
use crate::HANDOFF_PROTOCOL_VERSION;

/// Immutable, secret-free handoff from the initiator to the one-shot helper.
/// It binds the expected runtime identity, the previous PID, the installed
/// artifact hashes, the credential-free endpoint and the target job identity.
/// No plist environment value is representable here.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Manifest {
    pub manifest_version: u32,
    pub transaction_id: TransactionId,
    pub expected: RuntimeIdentity,
    pub previous_pid: u32,
    pub binary_path: PathBuf,
    pub binary_sha256: Sha256Hex,
    pub plist_path: PathBuf,
    pub plist_sha256: Sha256Hex,
    pub socket_service: u16,
    pub deployed_sha_path: PathBuf,
    pub deployed_sha256: Sha256Hex,
    pub label: String,
    pub helper_label: String,
    pub uid: u32,
    pub health_url: String,
    pub health_insecure_tls: bool,
    pub active_path: PathBuf,
    pub status_path: PathBuf,
    pub lock_path: PathBuf,
    pub claim_lock_path: PathBuf,
    pub created_at: String,
    pub shutdown_timeout_secs: u64,
    pub transition_timeout_secs: u64,
    pub health_timeout_secs: u64,
}

impl Manifest {
    /// Read and validate a manifest. Other protocol versions are rejected
    /// without conversion.
    pub fn load(path: &Path, current_uid: u32) -> Result<Self> {
        let invalid = |detail: String| {
            Error::new(
                ErrorCode::Internal,
                format!("restart manifest is invalid: {detail}"),
            )
        };
        let text = fs::read_to_string(path).map_err(|error| invalid(error.to_string()))?;
        let raw: serde_json::Value =
            serde_json::from_str(&text).map_err(|error| invalid(error.to_string()))?;
        let version = raw
            .get("manifest_version")
            .and_then(serde_json::Value::as_u64);
        if version != Some(u64::from(HANDOFF_PROTOCOL_VERSION)) {
            return Err(Error::new(
                ErrorCode::Internal,
                format!(
                    "unsupported handoff protocol {}; expected {HANDOFF_PROTOCOL_VERSION}",
                    version.map_or_else(|| "none".to_owned(), |version| version.to_string())
                ),
            ));
        }
        let manifest: Self =
            serde_json::from_value(raw).map_err(|error| invalid(error.to_string()))?;
        manifest.validate(current_uid)?;
        Ok(manifest)
    }

    fn validate(&self, current_uid: u32) -> Result<()> {
        let invalid =
            |detail: &str| Error::new(ErrorCode::Internal, format!("restart manifest {detail}"));
        if self.label.is_empty() || self.helper_label.is_empty() {
            return Err(invalid("has incomplete job identity"));
        }
        if self.previous_pid == 0 {
            return Err(invalid("has an invalid previous PID"));
        }
        if self.socket_service == 0 {
            return Err(invalid("has an invalid socket service"));
        }
        if self.expected.version.is_empty() {
            return Err(invalid("requires an exact runtime version"));
        }
        self.endpoint()?;
        let deployed = fs::read_to_string(&self.deployed_sha_path)
            .map_err(|_| invalid("deployed SHA is unavailable"))?;
        if GitSha::parse(deployed.trim()).ok().as_ref() != Some(&self.expected.git_sha) {
            return Err(Error::new(
                ErrorCode::Internal,
                "restart identity does not match the deployed source commit",
            ));
        }
        if self.uid != current_uid {
            return Err(invalid("UID does not match the helper process"));
        }
        Ok(())
    }

    pub fn endpoint(&self) -> Result<HealthEndpoint> {
        HealthEndpoint::parse(
            &self.health_url,
            self.health_insecure_tls,
            self.socket_service,
        )
    }

    #[must_use]
    pub fn shutdown_timeout(&self) -> Duration {
        Duration::from_secs(self.shutdown_timeout_secs)
    }

    #[must_use]
    pub fn transition_timeout(&self) -> Duration {
        Duration::from_secs(self.transition_timeout_secs)
    }

    #[must_use]
    pub fn health_timeout(&self) -> Duration {
        Duration::from_secs(self.health_timeout_secs)
    }
}
