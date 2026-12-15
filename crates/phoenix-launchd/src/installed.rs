//! The installed production `LaunchAgent`: its plist, the loaded job, and the
//! strict verification that must hold before a restart is handed off.

use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::deps::Deps;
use crate::error::{Error, ErrorCode, Result};
use crate::fsutil::{same_file, sha256_file};
use crate::identity::{exact_socket_activated_identity, HealthEndpoint};
use crate::ids::{GitSha, RuntimeIdentity, Sha256Hex};
use crate::launchctl::{observe, JobObservation, LoadedJob};
use crate::target::Target;

/// The only facts read from the plist's `EnvironmentVariables`. Raw values
/// are not kept: tokens and passwords in that table cannot reach any output.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct EnvFacts {
    pub tls_enabled: bool,
    pub home: Option<PathBuf>,
    pub xdg_config_home: Option<PathBuf>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Listener {
    pub service_name: String,
    pub sock_type: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstalledPlist {
    pub label: Option<String>,
    pub program_arguments: Option<Vec<String>>,
    pub keep_alive: bool,
    pub listener: Option<Listener>,
    pub env: EnvFacts,
}

fn tls_enabled(env: &plist::Dictionary) -> bool {
    let value = |key: &str| {
        env.get(key)
            .and_then(plist::Value::as_string)
            .map(str::trim)
    };
    let mode = value("PHOENIX_TLS")
        .unwrap_or_default()
        .to_ascii_lowercase();
    let present = |key: &str| {
        env.get(key)
            .and_then(plist::Value::as_string)
            .is_some_and(|path| !path.is_empty())
    };
    let manual = present("PHOENIX_TLS_CERT_PATH") && present("PHOENIX_TLS_KEY_PATH");
    manual || matches!(mode.as_str(), "1" | "true" | "on" | "auto" | "manual")
}

pub fn read_plist(path: &Path) -> Result<InstalledPlist> {
    let value = plist::Value::from_file(path).map_err(|error| {
        Error::new(
            ErrorCode::NotInstalled,
            format!("installed launchd plist is unreadable: {error}"),
        )
    })?;
    let dict = value.as_dictionary().ok_or_else(|| {
        Error::new(
            ErrorCode::NotInstalled,
            "installed launchd plist is not a dictionary",
        )
    })?;
    let env_dict = dict
        .get("EnvironmentVariables")
        .and_then(plist::Value::as_dictionary);
    let env_path = |key: &str| {
        env_dict
            .and_then(|env| env.get(key))
            .and_then(plist::Value::as_string)
            .filter(|value| !value.is_empty())
            .map(PathBuf::from)
    };
    let listener = dict
        .get("Sockets")
        .and_then(plist::Value::as_dictionary)
        .and_then(|sockets| sockets.get("Listeners"))
        .and_then(plist::Value::as_dictionary)
        .and_then(|listener| {
            Some(Listener {
                service_name: listener.get("SockServiceName")?.as_string()?.to_owned(),
                sock_type: listener
                    .get("SockType")
                    .and_then(plist::Value::as_string)
                    .map(str::to_owned),
            })
        });
    Ok(InstalledPlist {
        label: dict
            .get("Label")
            .and_then(plist::Value::as_string)
            .map(str::to_owned),
        program_arguments: dict
            .get("ProgramArguments")
            .and_then(plist::Value::as_array)
            .map(|array| {
                array
                    .iter()
                    .map(|item| item.as_string().unwrap_or_default().to_owned())
                    .collect()
            }),
        keep_alive: dict.get("KeepAlive").and_then(plist::Value::as_boolean) == Some(true),
        listener,
        env: EnvFacts {
            tls_enabled: env_dict.is_some_and(tls_enabled),
            home: env_path("HOME"),
            xdg_config_home: env_path("XDG_CONFIG_HOME"),
        },
    })
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Artifact {
    pub path: PathBuf,
    pub sha256: Sha256Hex,
}

impl Artifact {
    pub fn read(path: &Path, description: &str) -> Result<Self> {
        let sha256 = sha256_file(path).map_err(|error| {
            Error::new(
                ErrorCode::ArtifactChanged,
                format!("installed {description} is unreadable: {error}"),
            )
        })?;
        Ok(Self {
            path: path.to_path_buf(),
            sha256,
        })
    }

    #[must_use]
    pub fn is_unchanged(&self) -> bool {
        self.path.is_file() && sha256_file(&self.path).is_ok_and(|digest| digest == self.sha256)
    }
}

#[derive(Debug, Clone)]
pub struct InstalledRuntime {
    pub binary: Artifact,
    pub plist: Artifact,
    pub deployed_sha: Artifact,
    pub identity: RuntimeIdentity,
    pub pid: u32,
    pub socket_port: u16,
    pub endpoint: HealthEndpoint,
}

impl InstalledRuntime {
    pub fn require_unchanged(&self) -> Result<()> {
        for (description, artifact) in [
            ("binary", &self.binary),
            ("plist", &self.plist),
            ("deployed SHA", &self.deployed_sha),
        ] {
            if !artifact.is_unchanged() {
                return Err(Error::new(
                    ErrorCode::ArtifactChanged,
                    format!("installed launchd {description} changed during restart preparation"),
                ));
            }
        }
        Ok(())
    }
}

/// Whether the loaded job is the installed plist and binary with `KeepAlive`
/// and exactly the installed listener.
#[must_use]
pub fn job_matches_installation(
    job: &LoadedJob,
    plist_path: &Path,
    binary_path: &Path,
    socket_service: &str,
) -> bool {
    job.keep_alive == Some(true)
        && job
            .plist_path
            .as_deref()
            .is_some_and(|path| same_file(Path::new(path), plist_path))
        && job
            .program_path
            .as_deref()
            .is_some_and(|path| same_file(Path::new(path), binary_path))
        && job.socket_services == [socket_service]
}

const PROBE_TIMEOUT: Duration = Duration::from_secs(2);

fn redeploy(problem: &str) -> String {
    format!("{problem}; run './dev.py prod deploy' first")
}

/// The plist shape a restart requires; returns it with its listener port.
fn restartable_plist(target: &Target) -> Result<(InstalledPlist, u16)> {
    let plist = read_plist(&target.plist_path).map_err(|_| {
        Error::new(
            ErrorCode::NotInstalled,
            redeploy("installed launchd plist is unreadable"),
        )
    })?;
    if plist.label.as_deref() != Some(target.label.as_str()) {
        return Err(Error::new(
            ErrorCode::NotInstalled,
            "installed launchd plist has the wrong service label",
        ));
    }
    if plist.program_arguments.as_deref()
        != Some(&[target.binary_path.to_string_lossy().into_owned()][..])
    {
        return Err(Error::new(
            ErrorCode::NotInstalled,
            "installed launchd plist does not target the installed Phoenix binary",
        ));
    }
    if !plist.keep_alive {
        return Err(Error::new(
            ErrorCode::NotRestartable,
            redeploy("installed launchd service is not restartable in place"),
        ));
    }
    let Some(listener) = &plist.listener else {
        return Err(Error::new(
            ErrorCode::NotSocketActivated,
            redeploy("installed launchd service is not socket-activated"),
        ));
    };
    if listener.sock_type.as_deref() != Some("stream") {
        return Err(Error::new(
            ErrorCode::NotSocketActivated,
            redeploy("installed launchd service is not socket-activated with a stream listener"),
        ));
    }
    let port = listener
        .service_name
        .parse()
        .ok()
        .filter(|port| *port != 0)
        .ok_or_else(|| {
            Error::new(
                ErrorCode::NotSocketActivated,
                redeploy("installed launchd listener is not a numeric port"),
            )
        })?;
    Ok((plist, port))
}

/// The running PID of the loaded job, which must be the installed one.
fn running_installed_job(target: &Target, deps: &Deps<'_>, socket_service: &str) -> Result<u32> {
    let job = match observe(deps.launchctl, &target.service_target())? {
        JobObservation::NotLoaded => {
            return Err(Error::new(
                ErrorCode::NotLoaded,
                redeploy("launchd production is not loaded"),
            ));
        }
        JobObservation::Loaded(job) => job,
    };
    let Some(pid) = job.pid.filter(|_| job.is_running()) else {
        return Err(Error::new(
            ErrorCode::NotRunning,
            redeploy(&format!(
                "launchd production is not running (state={}, pid={:?})",
                job.state, job.pid
            )),
        ));
    };
    if job.keep_alive != Some(true) {
        return Err(Error::new(
            ErrorCode::NotRestartable,
            "loaded launchd service does not report KeepAlive; run './dev.py prod deploy' to reload its installed configuration",
        ));
    }
    if !job_matches_installation(
        &job,
        &target.plist_path,
        &target.binary_path,
        socket_service,
    ) {
        return Err(Error::new(
            ErrorCode::NotRestartable,
            "loaded launchd program or listener does not match the installed plist; run './dev.py prod deploy' to reload its installed configuration",
        ));
    }
    Ok(pid)
}

/// The recorded source commit must equal the running runtime's.
fn recorded_commit(target: &Target, identity: &RuntimeIdentity) -> Result<Artifact> {
    if !target.deployed_sha_path.is_file() {
        return Err(Error::new(
            ErrorCode::NoExactIdentity,
            redeploy("installed launchd runtime has no recorded source commit"),
        ));
    }
    let artifact = Artifact::read(&target.deployed_sha_path, "deployed SHA")?;
    let recorded = std::fs::read_to_string(&target.deployed_sha_path).map_err(|error| {
        Error::new(
            ErrorCode::ArtifactChanged,
            format!("installed deployed SHA is unreadable: {error}"),
        )
    })?;
    let recorded = GitSha::parse(recorded.trim()).map_err(|_| {
        Error::new(
            ErrorCode::NoExactIdentity,
            redeploy("installed launchd runtime has a malformed source commit"),
        )
    })?;
    if recorded != identity.git_sha {
        return Err(Error::new(
            ErrorCode::NoExactIdentity,
            redeploy("installed launchd runtime identity does not exactly match its recorded source commit"),
        ));
    }
    Ok(artifact)
}

/// Everything the restart handoff requires of the installed runtime.
pub fn verify_installed_runtime(target: &Target, deps: &Deps<'_>) -> Result<InstalledRuntime> {
    if !target.binary_path.is_file() || !target.plist_path.is_file() {
        return Err(Error::new(
            ErrorCode::NotInstalled,
            "no complete launchd production installation to restart; run './dev.py prod deploy' first",
        ));
    }
    let binary = Artifact::read(&target.binary_path, "binary")?;
    let plist_artifact = Artifact::read(&target.plist_path, "plist")?;
    let (plist, socket_port) = restartable_plist(target)?;
    let pid = running_installed_job(target, deps, &socket_port.to_string())?;

    let endpoint = HealthEndpoint::local(plist.env.tls_enabled, socket_port);
    let report = deps
        .identity
        .fetch(&endpoint, PROBE_TIMEOUT)
        .map_err(|error| {
            Error::new(
                ErrorCode::NoExactIdentity,
                format!("installed launchd runtime has no exact /api/version identity ({error}); refusing an unverifiable restart"),
            )
        })?;
    let identity = exact_socket_activated_identity(&report)?;
    if deps.host.build_identity(&target.binary_path)? != identity {
        return Err(Error::new(
            ErrorCode::NoExactIdentity,
            "installed binary identity does not match the running launchd runtime; refusing restart",
        ));
    }
    let deployed_sha = recorded_commit(target, &identity)?;
    let runtime = InstalledRuntime {
        binary,
        plist: plist_artifact,
        deployed_sha,
        identity,
        pid,
        socket_port,
        endpoint,
    };
    runtime.require_unchanged()?;
    Ok(runtime)
}
