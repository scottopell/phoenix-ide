//! Read-only verification of the installed `LaunchAgent`. Reports the verified
//! label, loaded and socket-activated state, credential-free endpoint and the
//! `config.toml` the server reads, without emitting any environment value.

use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::Serialize;

use crate::deps::Deps;
use crate::error::{Error, ErrorCode};
use crate::identity::{exact_identity, HealthEndpoint};
use crate::ids::RuntimeIdentity;
use crate::installed::{job_matches_installation, read_plist};
use crate::launchctl::{observe, JobObservation};
use crate::target::Target;
use crate::OUTPUT_SCHEMA_VERSION;

/// Resolves the user config path from an optional `XDG_CONFIG_HOME` and a
/// home directory. The server's own resolver is injected so both agree.
pub type ConfigPathResolver = fn(Option<&Path>, &Path) -> Result<PathBuf, String>;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ConfigToml {
    pub path: String,
    pub exists: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct InspectReport {
    pub schema_version: u32,
    /// True when the loaded job is the installed, running, socket-activated
    /// `LaunchAgent` with an exact runtime identity.
    pub ok: bool,
    pub label: String,
    pub loaded: bool,
    pub state: Option<String>,
    pub pid: Option<u32>,
    pub keep_alive: Option<bool>,
    pub socket_activated: Option<bool>,
    pub binary_path: String,
    pub plist_path: String,
    pub origin: Option<String>,
    pub runtime: Option<RuntimeIdentity>,
    pub config_toml: Option<ConfigToml>,
    pub problems: Vec<Error>,
}

const PROBE_TIMEOUT: Duration = Duration::from_secs(2);

pub fn inspect(
    target: &Target,
    deps: &Deps<'_>,
    resolve_config: ConfigPathResolver,
) -> InspectReport {
    let mut report = InspectReport {
        schema_version: OUTPUT_SCHEMA_VERSION,
        ok: false,
        label: target.label.clone(),
        loaded: false,
        state: None,
        pid: None,
        keep_alive: None,
        socket_activated: None,
        binary_path: target.binary_path.to_string_lossy().into_owned(),
        plist_path: target.plist_path.to_string_lossy().into_owned(),
        origin: None,
        runtime: None,
        config_toml: None,
        problems: Vec::new(),
    };
    inspect_into(&mut report, target, deps, resolve_config);
    report.ok = report.problems.is_empty();
    report
}

fn report_problem(report: &mut InspectReport, code: ErrorCode, message: String) {
    report.problems.push(Error::new(code, message));
}

fn inspect_into(
    report: &mut InspectReport,
    target: &Target,
    deps: &Deps<'_>,
    resolve_config: ConfigPathResolver,
) {
    let (endpoint, listener_service) = inspect_plist(report, target, resolve_config);
    let running = inspect_job(report, target, deps, listener_service.as_deref());
    if let (true, Some(endpoint)) = (running, endpoint) {
        inspect_runtime(report, deps, &endpoint);
    }
}

fn inspect_plist(
    report: &mut InspectReport,
    target: &Target,
    resolve_config: ConfigPathResolver,
) -> (Option<HealthEndpoint>, Option<String>) {
    let mut endpoint = None;
    let mut listener_service = None;
    match read_plist(&target.plist_path) {
        Err(error) => report.problems.push(error),
        Ok(plist) => {
            if plist.label.as_deref() != Some(target.label.as_str()) {
                report_problem(
                    report,
                    ErrorCode::NotInstalled,
                    "installed plist has the wrong service label".to_owned(),
                );
            }
            if plist.program_arguments.as_deref()
                != Some(&[target.binary_path.to_string_lossy().into_owned()][..])
            {
                report_problem(
                    report,
                    ErrorCode::NotInstalled,
                    "installed plist does not target the installed Phoenix binary".to_owned(),
                );
            }
            if !plist.keep_alive {
                report_problem(
                    report,
                    ErrorCode::NotRestartable,
                    "installed plist has no KeepAlive".to_owned(),
                );
            }
            match plist
                .listener
                .as_ref()
                .filter(|listener| listener.sock_type.as_deref() == Some("stream"))
            {
                Some(listener) => match listener.service_name.parse::<u16>() {
                    Ok(port) if port != 0 => {
                        let local = HealthEndpoint::local(plist.env.tls_enabled, port);
                        report.origin = Some(local.origin());
                        endpoint = Some(local);
                        listener_service = Some(listener.service_name.clone());
                    }
                    _ => report_problem(
                        report,
                        ErrorCode::NotSocketActivated,
                        "installed listener is not a numeric port".to_owned(),
                    ),
                },
                None => report_problem(
                    report,
                    ErrorCode::NotSocketActivated,
                    "installed plist has no stream socket listener".to_owned(),
                ),
            }
            let home = plist.env.home.as_deref().unwrap_or(&target.home);
            match resolve_config(plist.env.xdg_config_home.as_deref(), home) {
                Ok(path) => {
                    report.config_toml = Some(ConfigToml {
                        exists: path.exists(),
                        path: path.to_string_lossy().into_owned(),
                    });
                }
                Err(message) => report_problem(
                    report,
                    ErrorCode::Internal,
                    format!("config.toml location: {message}"),
                ),
            }
        }
    }
    (endpoint, listener_service)
}

fn inspect_job(
    report: &mut InspectReport,
    target: &Target,
    deps: &Deps<'_>,
    listener_service: Option<&str>,
) -> bool {
    match observe(deps.launchctl, &target.service_target()) {
        Err(error) => {
            report.problems.push(error);
            false
        }
        Ok(JobObservation::NotLoaded) => {
            report_problem(
                report,
                ErrorCode::NotLoaded,
                "the LaunchAgent is not loaded".to_owned(),
            );
            false
        }
        Ok(JobObservation::Loaded(job)) => {
            report.loaded = true;
            report.state = Some(job.state.clone());
            report.pid = job.pid;
            report.keep_alive = job.keep_alive;
            let running = job.is_running();
            if !running {
                report_problem(
                    report,
                    ErrorCode::NotRunning,
                    format!("the LaunchAgent is not running (state={})", job.state),
                );
            }
            if let Some(service) = listener_service {
                if !job_matches_installation(&job, &target.plist_path, &target.binary_path, service)
                {
                    report_problem(
                        report,
                        ErrorCode::NotRestartable,
                        "the loaded job does not match the installed plist, binary and listener"
                            .to_owned(),
                    );
                }
            }
            running
        }
    }
}

fn inspect_runtime(report: &mut InspectReport, deps: &Deps<'_>, endpoint: &HealthEndpoint) {
    match deps.identity.fetch(endpoint, PROBE_TIMEOUT) {
        Err(error) => report_problem(
            report,
            ErrorCode::NoExactIdentity,
            format!("the runtime did not answer /api/version: {error}"),
        ),
        Ok(runtime) => {
            report.socket_activated = runtime.socket_activated;
            if runtime.socket_activated != Some(true) {
                report_problem(
                    report,
                    ErrorCode::NotSocketActivated,
                    "runtime does not report launchd socket activation".to_owned(),
                );
            }
            match exact_identity(&runtime) {
                Ok(identity) => report.runtime = Some(identity),
                Err(error) => report.problems.push(error),
            }
        }
    }
}

#[cfg(test)]
#[allow(clippy::pedantic)]
mod tests {
    use std::path::{Path, PathBuf};

    use super::*;
    use crate::testing::{identity, report_for, World, SECRET};

    fn resolver(xdg: Option<&Path>, home: &Path) -> Result<PathBuf, String> {
        let root = xdg
            .filter(|path| !path.as_os_str().is_empty())
            .map_or_else(|| home.join(".config"), Path::to_path_buf);
        if root.is_absolute() {
            Ok(root.join("phoenix-ide/config.toml"))
        } else {
            Err("Phoenix config directory must be absolute".to_owned())
        }
    }

    #[test]
    fn a_healthy_installation_is_verified_without_emitting_environment_values() {
        let world = World::installed();
        let report = inspect(&world.target, &world.deps(), resolver);
        assert!(report.ok, "{:?}", report.problems);
        assert_eq!(report.label, world.target.label);
        assert!(report.loaded);
        assert_eq!(
            (report.pid, report.keep_alive, report.socket_activated),
            (Some(100), Some(true), Some(true))
        );
        assert_eq!(report.origin.as_deref(), Some("http://localhost:8031"));
        assert_eq!(report.runtime, Some(identity()));
        assert_eq!(
            report.binary_path,
            world.target.binary_path.to_str().unwrap()
        );
        assert!(!serde_json::to_string(&report).unwrap().contains(SECRET));
        assert!(world.signals.borrow().is_empty() && world.bootstraps.borrow().is_empty());
    }

    #[test]
    fn the_config_path_comes_from_the_launch_agents_own_environment() {
        let world = World::installed();
        let home = world.target.home.clone();
        let report = inspect(&world.target, &world.deps(), resolver);
        assert_eq!(
            report.config_toml.unwrap().path,
            home.join(".config/phoenix-ide/config.toml")
                .to_str()
                .unwrap()
        );

        world.set_plist_env(&[
            ("HOME", "/Users/agent"),
            ("XDG_CONFIG_HOME", "/Users/agent/xdg"),
        ]);
        let report = inspect(&world.target, &world.deps(), resolver);
        let config = report.config_toml.unwrap();
        assert_eq!(config.path, "/Users/agent/xdg/phoenix-ide/config.toml");
        assert!(!config.exists);

        world.set_plist_env(&[("XDG_CONFIG_HOME", "")]);
        let report = inspect(&world.target, &world.deps(), resolver);
        assert_eq!(
            report.config_toml.unwrap().path,
            "/Users/agent/.config/phoenix-ide/config.toml"
        );

        world.set_plist_env(&[("XDG_CONFIG_HOME", "relative/dir")]);
        let report = inspect(&world.target, &world.deps(), resolver);
        assert!(report.config_toml.is_none());
        assert!(
            !report.ok
                && report
                    .problems
                    .iter()
                    .any(|problem| problem.message.contains("absolute"))
        );
    }

    #[test]
    fn an_existing_config_file_is_reported_as_existing() {
        let world = World::installed();
        let path = world.target.home.join(".config/phoenix-ide/config.toml");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, "").unwrap();
        assert!(
            inspect(&world.target, &world.deps(), resolver)
                .config_toml
                .unwrap()
                .exists
        );
    }

    #[test]
    fn tls_is_reflected_in_the_origin_only() {
        let world = World::installed();
        world.set_plist_env(&[("PHOENIX_TLS", "auto")]);
        let report = inspect(&world.target, &world.deps(), resolver);
        assert_eq!(report.origin.as_deref(), Some("https://localhost:8031"));
        assert!(world
            .fetched
            .borrow()
            .iter()
            .all(|url| url.starts_with("https://localhost:8031/")));
    }

    #[test]
    fn problems_are_reported_not_hidden() {
        let world = World::installed();
        *world.job.borrow_mut() = None;
        let report = inspect(&world.target, &world.deps(), resolver);
        assert!(!report.ok && !report.loaded);
        assert_eq!(report.problems[0].code, ErrorCode::NotLoaded);
        assert!(
            world.fetched.borrow().is_empty(),
            "an unloaded job is not probed"
        );

        let world = World::installed();
        *world.report.borrow_mut() = Ok(report_for(&identity(), false));
        let report = inspect(&world.target, &world.deps(), resolver);
        assert!(!report.ok);
        assert_eq!(report.socket_activated, Some(false));
        assert!(report
            .problems
            .iter()
            .any(|problem| problem.code == ErrorCode::NotSocketActivated));

        let world = World::installed();
        std::fs::remove_file(&world.target.plist_path).unwrap();
        let report = inspect(&world.target, &world.deps(), resolver);
        assert!(!report.ok && report.config_toml.is_none());
    }
}
