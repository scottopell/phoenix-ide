use std::io;
use std::path::Path;

use crate::error::{Error, ErrorCode, Result};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandOutput {
    /// `None` when the process was terminated by a signal.
    pub status: Option<i32>,
    pub stdout: String,
    pub stderr: String,
}

impl CommandOutput {
    #[must_use]
    pub fn success(&self) -> bool {
        self.status == Some(0)
    }

    /// The diagnostic to show. Only stderr qualifies: `launchctl print` writes
    /// the job's environment to stdout.
    #[must_use]
    pub fn detail(&self) -> String {
        self.stderr.trim().to_owned()
    }

    fn exit_description(&self) -> String {
        self.status.map_or_else(
            || "terminated by signal".to_owned(),
            |code| code.to_string(),
        )
    }
}

pub trait Launchctl {
    fn print(&self, service_target: &str) -> io::Result<CommandOutput>;
    fn bootstrap(&self, domain: &str, plist: &Path) -> io::Result<CommandOutput>;
    /// Request `bootout` without waiting: the target may be the caller's own job.
    fn bootout_detached(&self, service_target: &str) -> io::Result<()>;
}

pub trait Signaller {
    fn hangup(&self, pid: u32) -> io::Result<()>;
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoadedJob {
    pub state: String,
    pub pid: Option<u32>,
    pub keep_alive: Option<bool>,
    pub plist_path: Option<String>,
    pub program_path: Option<String>,
    pub socket_services: Vec<String>,
}

impl LoadedJob {
    #[must_use]
    pub fn is_running(&self) -> bool {
        matches!(self.state.as_str(), "running" | "active") && self.pid.is_some()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum JobObservation {
    NotLoaded,
    Loaded(LoadedJob),
}

/// Parse `launchctl print` output. Later lines overwrite earlier scalar
/// values; every `service name` is collected.
#[must_use]
pub fn parse_print(stdout: &str) -> LoadedJob {
    let mut job = LoadedJob {
        state: "unknown".to_owned(),
        pid: None,
        keep_alive: None,
        plist_path: None,
        program_path: None,
        socket_services: Vec::new(),
    };
    for raw in stdout.lines() {
        let line = raw.trim();
        if let Some(value) = line.strip_prefix("state = ") {
            value.clone_into(&mut job.state);
        } else if let Some(value) = line.strip_prefix("path = ") {
            job.plist_path = Some(value.to_owned());
        } else if let Some(value) = line.strip_prefix("program = ") {
            job.program_path = Some(value.to_owned());
        } else if let Some(value) = line.strip_prefix("pid = ") {
            if let Ok(pid) = value.parse() {
                job.pid = Some(pid);
            }
        } else if let Some(value) = line.strip_prefix("properties = ") {
            job.keep_alive = Some(
                value
                    .split('|')
                    .any(|property| property.trim() == "keepalive"),
            );
        } else if let Some(value) = line.strip_prefix("service name = ") {
            job.socket_services.push(value.to_owned());
        }
    }
    job
}

/// Observe the job. A `launchctl` failure is an error, never "not loaded".
pub fn observe(launchctl: &dyn Launchctl, service_target: &str) -> Result<JobObservation> {
    let output = launchctl.print(service_target).map_err(|error| {
        Error::new(
            ErrorCode::LaunchctlFailed,
            format!("could not run launchctl: {error}"),
        )
    })?;
    if format!("{}\n{}", output.stdout, output.stderr).contains("Could not find service") {
        return Ok(JobObservation::NotLoaded);
    }
    if !output.success() {
        let detail = output.detail();
        let suffix = if detail.is_empty() {
            String::new()
        } else {
            format!(": {detail}")
        };
        return Err(Error::new(
            ErrorCode::LaunchctlFailed,
            format!(
                "launchctl could not inspect the installed service (exit {}){suffix}",
                output.exit_description()
            ),
        ));
    }
    Ok(JobObservation::Loaded(parse_print(&output.stdout)))
}

#[cfg(target_os = "macos")]
fn run_launchctl(arguments: &[&std::ffi::OsStr]) -> io::Result<CommandOutput> {
    let output = std::process::Command::new("/bin/launchctl")
        .args(arguments)
        .stdin(std::process::Stdio::null())
        .output()?;
    Ok(CommandOutput {
        status: output.status.code(),
        stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
    })
}

#[cfg(not(target_os = "macos"))]
fn run_launchctl(_arguments: &[&std::ffi::OsStr]) -> io::Result<CommandOutput> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "launchctl is only available on macOS",
    ))
}

pub struct SystemLaunchctl;

impl Launchctl for SystemLaunchctl {
    fn print(&self, service_target: &str) -> io::Result<CommandOutput> {
        run_launchctl(&["print".as_ref(), service_target.as_ref()])
    }

    fn bootstrap(&self, domain: &str, plist: &Path) -> io::Result<CommandOutput> {
        run_launchctl(&["bootstrap".as_ref(), domain.as_ref(), plist.as_os_str()])
    }

    #[cfg(target_os = "macos")]
    fn bootout_detached(&self, service_target: &str) -> io::Result<()> {
        use std::os::unix::process::CommandExt;
        let mut command = std::process::Command::new("/bin/launchctl");
        command
            .args(["bootout", service_target])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null());
        // SAFETY: the closure only calls setsid, which is async-signal-safe;
        // a new session keeps the request alive when launchd stops this job.
        unsafe {
            command.pre_exec(|| nix::unistd::setsid().map(|_| ()).map_err(io::Error::from));
        }
        command.spawn().map(|_| ())
    }

    #[cfg(not(target_os = "macos"))]
    fn bootout_detached(&self, _service_target: &str) -> io::Result<()> {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "launchctl is only available on macOS",
        ))
    }
}

pub struct SystemSignaller;

impl Signaller for SystemSignaller {
    fn hangup(&self, pid: u32) -> io::Result<()> {
        let pid = i32::try_from(pid)
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "PID out of range"))?;
        nix::sys::signal::kill(
            nix::unistd::Pid::from_raw(pid),
            nix::sys::signal::Signal::SIGHUP,
        )
        .map_err(io::Error::from)
    }
}

#[cfg(test)]
#[allow(clippy::pedantic)]
mod tests {
    use super::*;

    const PRINT: &str = "\
gui/501/com.phoenix-ide.server = {
\tactive count = 1
\tpath = /Users/u/Library/LaunchAgents/com.phoenix-ide.server.plist
\ttype = LaunchAgent
\tstate = running

\tprogram = /Users/u/.phoenix-ide/phoenix-ide
\tpid = 4242
\tproperties = keepalive | runatload | inferred program
\tsockets = {
\t\t\"Listeners\" = {
\t\t\tservice name = 8031
\t\t}
\t}
}
";

    #[test]
    fn a_diagnostic_never_falls_back_to_stdout() {
        let output = CommandOutput {
            status: Some(1),
            stdout: "environment = {\n  TOKEN => hunter2\n}\n".to_owned(),
            stderr: String::new(),
        };
        assert_eq!(output.detail(), "");
        let output = CommandOutput {
            stderr: " permission denied\n".to_owned(),
            ..output
        };
        assert_eq!(output.detail(), "permission denied");
    }

    #[test]
    fn parses_loaded_job() {
        let job = parse_print(PRINT);
        assert_eq!(job.state, "running");
        assert_eq!(job.pid, Some(4242));
        assert_eq!(job.keep_alive, Some(true));
        assert_eq!(
            job.plist_path.as_deref(),
            Some("/Users/u/Library/LaunchAgents/com.phoenix-ide.server.plist")
        );
        assert_eq!(
            job.program_path.as_deref(),
            Some("/Users/u/.phoenix-ide/phoenix-ide")
        );
        assert_eq!(job.socket_services, ["8031"]);
        assert!(job.is_running());
    }

    #[test]
    fn missing_keepalive_property_is_false_not_unknown() {
        let job = parse_print("state = running\npid = 7\nproperties = runatload\n");
        assert_eq!(job.keep_alive, Some(false));
    }

    #[test]
    fn job_without_properties_line_has_unknown_keepalive() {
        assert_eq!(parse_print("state = running\npid = 7\n").keep_alive, None);
    }
}
