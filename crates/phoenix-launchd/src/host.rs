//! Subprocess queries about an installed executable.

use std::io::Read;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::Duration;

use serde::Deserialize;

use crate::error::{Error, ErrorCode, Result};
use crate::identity::{exact_identity, RuntimeReport};
use crate::ids::RuntimeIdentity;

pub trait Host {
    /// The identity embedded in `binary` (`--build-identity`).
    fn build_identity(&self, binary: &Path) -> Result<RuntimeIdentity>;
    /// The handoff protocol `binary` speaks as a restart helper.
    fn helper_protocol(&self, binary: &Path) -> Result<u32>;
}

pub struct SystemHost;

const QUERY_TIMEOUT: Duration = Duration::from_secs(10);

fn run_query(binary: &Path, arguments: &[&str]) -> std::result::Result<String, String> {
    let mut child = Command::new(binary)
        .args(arguments)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|error| error.to_string())?;
    let started = phoenix_time::Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if started.elapsed() < QUERY_TIMEOUT => {
                phoenix_time::sleep_blocking(Duration::from_millis(20));
            }
            Ok(None) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err("timed out".to_owned());
            }
            Err(error) => return Err(error.to_string()),
        }
    };
    let mut stdout = String::new();
    if let Some(pipe) = child.stdout.take() {
        pipe.take(64 * 1024)
            .read_to_string(&mut stdout)
            .map_err(|error| error.to_string())?;
    }
    if status.success() {
        Ok(stdout)
    } else {
        Err(format!(
            "exit {}",
            status
                .code()
                .map_or_else(|| "signal".to_owned(), |code| code.to_string())
        ))
    }
}

impl Host for SystemHost {
    fn build_identity(&self, binary: &Path) -> Result<RuntimeIdentity> {
        let unavailable = |detail: String| {
            Error::new(
                ErrorCode::NoExactIdentity,
                format!(
                    "installed binary did not report a valid embedded build identity: {detail}"
                ),
            )
        };
        let output = run_query(binary, &["--build-identity"]).map_err(unavailable)?;
        let report: RuntimeReport =
            serde_json::from_str(&output).map_err(|error| unavailable(error.to_string()))?;
        exact_identity(&report)
    }

    fn helper_protocol(&self, binary: &Path) -> Result<u32> {
        #[derive(Deserialize)]
        struct Protocol {
            handoff_protocol_version: u32,
        }
        let incompatible = |detail: String| {
            Error::new(
                ErrorCode::NotRestartable,
                format!(
                    "installed binary cannot run the restart helper ({detail}); \
                     run './dev.py prod deploy' to install a binary that supports it"
                ),
            )
        };
        let output = run_query(binary, &["launchd", "--protocol-version"]).map_err(incompatible)?;
        serde_json::from_str::<Protocol>(&output)
            .map(|protocol| protocol.handoff_protocol_version)
            .map_err(|error| incompatible(error.to_string()))
    }
}
