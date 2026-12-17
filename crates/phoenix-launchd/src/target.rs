use std::path::{Path, PathBuf};

use crate::error::{Error, ErrorCode, Result};

pub const PRODUCTION_LABEL: &str = "com.phoenix-ide.server";
pub const RESTART_HELPER_PREFIX: &str = "com.phoenix-ide.restart";

/// The installed job a command operates on: its label, user, and every
/// on-disk location it owns. Production commands only ever build
/// [`Target::production`]; tests build disposable values.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Target {
    pub label: String,
    pub uid: u32,
    /// Home directory used when the `LaunchAgent` environment sets no `HOME`.
    pub home: PathBuf,
    pub state_dir: PathBuf,
    pub plist_path: PathBuf,
    pub binary_path: PathBuf,
    /// The executable the one-shot helper job runs. It is `binary_path` in
    /// production; only a disposable test target points elsewhere.
    pub helper_binary: PathBuf,
    pub deployed_sha_path: PathBuf,
}

impl Target {
    pub fn production() -> Result<Self> {
        let uid = nix::unistd::getuid().as_raw();
        let home = std::env::var_os("HOME")
            .map(PathBuf::from)
            .filter(|home| home.is_absolute())
            .or_else(|| {
                nix::unistd::User::from_uid(nix::unistd::getuid())
                    .ok()
                    .flatten()
                    .map(|user| user.dir)
            })
            .ok_or_else(|| {
                Error::new(ErrorCode::Internal, "cannot determine the home directory")
            })?;
        Ok(Self::under_home(PRODUCTION_LABEL, uid, &home))
    }

    /// The production layout rooted at `home`.
    #[must_use]
    pub fn under_home(label: &str, uid: u32, home: &Path) -> Self {
        let state_dir = home.join(".phoenix-ide");
        Self {
            label: label.to_owned(),
            uid,
            home: home.to_path_buf(),
            plist_path: home
                .join("Library")
                .join("LaunchAgents")
                .join(format!("{label}.plist")),
            binary_path: state_dir.join("phoenix-ide"),
            helper_binary: state_dir.join("phoenix-ide"),
            deployed_sha_path: state_dir.join("deployed.sha"),
            state_dir,
        }
    }

    #[must_use]
    pub fn domain(&self) -> String {
        format!("gui/{}", self.uid)
    }

    #[must_use]
    pub fn service_target(&self) -> String {
        format!("{}/{}", self.domain(), self.label)
    }

    #[must_use]
    pub fn deploy_dir(&self) -> PathBuf {
        self.state_dir.join("deploy")
    }

    #[must_use]
    pub fn restart_dir(&self) -> PathBuf {
        self.state_dir.join("restart")
    }

    #[must_use]
    pub fn transactions_dir(&self) -> PathBuf {
        self.restart_dir().join("transactions")
    }

    #[must_use]
    pub fn restart_log_path(&self) -> PathBuf {
        self.restart_dir().join("restart.log")
    }
}
