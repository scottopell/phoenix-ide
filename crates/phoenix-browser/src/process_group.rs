//! Launch-owned Chrome process groups and the native executable shim.

use std::io;
use std::path::PathBuf;
use std::sync::OnceLock;

const EXEC_ENV: &str = "PHOENIX_INTERNAL_CHROME_EXEC";
const OWNER_ENV: &str = "PHOENIX_INTERNAL_CHROME_OWNER";
static SHIM: OnceLock<ChromeExecShim> = OnceLock::new();

/// Capability installed only by an executable implementing `enter_chrome_exec`.
#[derive(Clone, Debug)]
pub struct ChromeExecShim(PathBuf);

impl ChromeExecShim {
    /// Call from the executable entry point, before creating threads.
    ///
    /// # Errors
    /// Returns an error on unsupported platforms or executable discovery failure.
    pub fn install() -> io::Result<()> {
        if !cfg!(any(target_os = "linux", target_os = "macos")) {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "Chrome process groups require Linux or macOS",
            ));
        }
        SHIM.set(Self(std::env::current_exe()?)).map_err(|_| {
            io::Error::new(
                io::ErrorKind::AlreadyExists,
                "Chrome exec shim already installed",
            )
        })
    }

    #[cfg(test)]
    pub(crate) fn install_external_qualification_executable(
        executable: &std::path::Path,
    ) -> io::Result<()> {
        let executable = executable.canonicalize()?;
        if executable == std::env::current_exe()?.canonicalize()? {
            return Err(io::Error::other(
                "unit-test executable does not implement the native Chrome shim",
            ));
        }
        SHIM.set(Self(executable))
            .map_err(|_| io::Error::other("Chrome qualification shim already installed"))
    }

    pub(crate) fn registered() -> Option<Self> {
        SHIM.get().cloned()
    }

    pub(crate) fn executable(&self) -> &std::path::Path {
        &self.0
    }

    #[cfg(unix)]
    pub(crate) fn encoded_target(path: &std::path::Path) -> String {
        use base64::Engine as _;
        use std::os::unix::ffi::OsStrExt as _;
        base64::engine::general_purpose::STANDARD.encode(path.as_os_str().as_bytes())
    }

    pub(crate) fn environment_key() -> &'static str {
        EXEC_ENV
    }

    /// The exact process whose death must end the launch.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    pub(crate) fn owner_environment() -> io::Result<(&'static str, String)> {
        phoenix_core::process_identity::current_process_identity(std::process::id())
            .map(|owner| (OWNER_ENV, crate::owner_guard::encode(owner)))
            .ok_or_else(|| io::Error::other("Chrome owner identity is not observable"))
    }
}

/// Dispatch before parsing application arguments or creating a runtime.
///
/// # Errors
/// A present shim request never falls through to application startup on failure.
pub fn enter_chrome_exec() -> io::Result<()> {
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    crate::owner_guard::enter_guard()?;
    let Some(target) = std::env::var_os(EXEC_ENV) else {
        return Ok(());
    };
    #[cfg(unix)]
    {
        use base64::Engine as _;
        use std::os::unix::ffi::OsStringExt as _;
        use std::os::unix::process::CommandExt as _;
        let target = target.to_str().ok_or_else(|| {
            io::Error::new(io::ErrorKind::InvalidInput, "invalid Chrome exec request")
        })?;
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(target)
            .map_err(io::Error::other)?;
        let target = PathBuf::from(std::ffi::OsString::from_vec(bytes));
        if !target.is_absolute() || target == std::env::current_exe()? {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "invalid Chrome exec target",
            ));
        }
        // SAFETY: this entry point is called before threads or a runtime exist.
        if unsafe { libc::setpgid(0, 0) } != 0 {
            return Err(io::Error::last_os_error());
        }
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        {
            let owner = std::env::var(OWNER_ENV)
                .ok()
                .and_then(|owner| crate::owner_guard::decode(&owner))
                .ok_or_else(|| {
                    io::Error::new(io::ErrorKind::InvalidInput, "missing Chrome launch owner")
                })?;
            crate::owner_guard::spawn_from_shim(owner)?;
        }
        let error = std::process::Command::new(target)
            .args(std::env::args_os().skip(1))
            .env_remove(EXEC_ENV)
            .env_remove(OWNER_ENV)
            .exec();
        Err(error)
    }
    #[cfg(not(unix))]
    {
        let _ = target;
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "Chrome exec shim is Unix-only",
        ))
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
mod native;
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub(crate) use native::{OwnedChromeGroup, RootObservation};
