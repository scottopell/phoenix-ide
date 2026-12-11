//! Connectivity checks for access plans that declare a `connectivity_probe`.
//!
//! A check only diagnoses: it never carries a credential, plan headers or
//! request tags, and it is bounded by the probe's timeout. Logs and messages
//! name the probe by [`ProbeTarget::display_target`] only.

use std::collections::BTreeMap;
use std::process::Stdio;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use futures::future::{BoxFuture, FutureExt, Shared};
use phoenix_time::timer::Instant;

use crate::access::{AccessPlanName, ConnectivityProbe, DeclaredAccess, ProbeTarget};

/// How long a failure-triggered check reuses a previous outcome.
pub const REUSE_WINDOW: Duration = Duration::from_secs(5);

/// Whether a check may reuse a recent outcome.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CheckFreshness {
    /// Failure-triggered: reuse an outcome younger than [`REUSE_WINDOW`],
    /// else join a run in flight, else start one.
    ReuseRecent,
    /// User-triggered: join a run in flight, else start one.
    Fresh,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProbeOutcome {
    Reachable,
    Unreachable(ProbeFailure),
}

/// Why a transport-level probe failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TransportFailure {
    Dns,
    Connect,
    Tls,
    Other,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProbeFailureReason {
    TimedOut {
        after: Duration,
    },
    Transport(TransportFailure),
    UnexpectedStatus(u16),
    /// `None` when the process was ended by a signal.
    ExitStatus(Option<i32>),
    SpawnFailed,
}

impl ProbeFailureReason {
    /// Stable log category.
    #[must_use]
    pub const fn category(&self) -> &'static str {
        match self {
            Self::TimedOut { .. } => "timed_out",
            Self::Transport(TransportFailure::Dns) => "dns",
            Self::Transport(TransportFailure::Connect) => "connect",
            Self::Transport(TransportFailure::Tls) => "tls",
            Self::Transport(TransportFailure::Other) => "transport",
            Self::UnexpectedStatus(_) => "unexpected_status",
            Self::ExitStatus(_) => "exit_status",
            Self::SpawnFailed => "spawn_failed",
        }
    }
}

fn format_duration(duration: Duration) -> String {
    let millis = duration.as_millis();
    if millis.is_multiple_of(1000) {
        format!("{}s", millis / 1000)
    } else {
        format!("{millis}ms")
    }
}

impl std::fmt::Display for ProbeFailureReason {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::TimedOut { after } => write!(f, "timed out after {}", format_duration(*after)),
            Self::Transport(TransportFailure::Dns) => {
                f.write_str("could not resolve the host name")
            }
            Self::Transport(TransportFailure::Connect) => f.write_str("connection failed"),
            Self::Transport(TransportFailure::Tls) => f.write_str("TLS handshake failed"),
            Self::Transport(TransportFailure::Other) => f.write_str("request failed"),
            Self::UnexpectedStatus(status) => write!(f, "returned HTTP {status}"),
            Self::ExitStatus(Some(code)) => write!(f, "exited with status {code}"),
            Self::ExitStatus(None) => f.write_str("was terminated by a signal"),
            Self::SpawnFailed => f.write_str("could not be started"),
        }
    }
}

/// An unreachable outcome: the probe's display target and the reason.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProbeFailure {
    target: String,
    reason: ProbeFailureReason,
}

impl ProbeFailure {
    /// [`ProbeTarget::display_target`] of the probe that failed.
    #[must_use]
    pub fn target(&self) -> &str {
        &self.target
    }

    #[must_use]
    pub const fn reason(&self) -> ProbeFailureReason {
        self.reason
    }
}

/// `<target> <reason>`, e.g. `https://gw.example.com timed out after 3s`.
impl std::fmt::Display for ProbeFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} {}", self.target, self.reason)
    }
}

type SharedRun = Shared<BoxFuture<'static, ProbeOutcome>>;

#[derive(Default)]
struct RunnerState {
    last: Option<(Instant, ProbeOutcome)>,
    in_flight: Option<SharedRun>,
}

/// Ends the in-flight run when dropped.
struct FinishRun(Arc<Mutex<RunnerState>>);

impl Drop for FinishRun {
    fn drop(&mut self) {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .in_flight = None;
    }
}

/// Single-flight runner for one distinct probe config; shared by every plan
/// declaring that config.
struct ProbeRunner {
    probe: ConnectivityProbe,
    reuse_window: Duration,
    state: Arc<Mutex<RunnerState>>,
}

impl ProbeRunner {
    fn new(probe: ConnectivityProbe, reuse_window: Duration) -> Self {
        Self {
            probe,
            reuse_window,
            state: Arc::new(Mutex::new(RunnerState::default())),
        }
    }

    async fn check(&self, freshness: CheckFreshness) -> ProbeOutcome {
        let run = {
            let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
            if freshness == CheckFreshness::ReuseRecent {
                if let Some((at, outcome)) = &state.last {
                    if at.elapsed() < self.reuse_window {
                        return outcome.clone();
                    }
                }
            }
            if let Some(run) = &state.in_flight {
                run.clone()
            } else {
                let run = self.start();
                state.in_flight = Some(run.clone());
                run
            }
        };
        run.await
    }

    /// Spawned so a cancelled caller neither cancels the run nor loses its
    /// outcome for the callers that joined it.
    fn start(&self) -> SharedRun {
        let probe = self.probe.clone();
        let state = Arc::clone(&self.state);
        let target = probe.target().display_target();
        let task = tokio::spawn(async move {
            // Clears in_flight even if the probe panics, so later checks start a new run.
            let finished = FinishRun(Arc::clone(&state));
            let outcome = run_probe(&probe).await;
            state.lock().unwrap_or_else(PoisonError::into_inner).last =
                Some((Instant::now(), outcome.clone()));
            drop(finished);
            outcome
        });
        async move {
            task.await
                .unwrap_or(ProbeOutcome::Unreachable(ProbeFailure {
                    target,
                    reason: ProbeFailureReason::Transport(TransportFailure::Other),
                }))
        }
        .boxed()
        .shared()
    }
}

/// A plan's connectivity checker. Plans with equal probe configs share one
/// run; the plan name only feeds the default message.
pub struct ConnectivityChecker {
    plan: AccessPlanName,
    runner: Arc<ProbeRunner>,
}

impl std::fmt::Debug for ConnectivityChecker {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ConnectivityChecker")
            .field("plan", &self.plan)
            .field("probe", &self.runner.probe)
            .finish_non_exhaustive()
    }
}

impl ConnectivityChecker {
    /// A checker with its own runner.
    #[must_use]
    pub fn new(plan: AccessPlanName, probe: ConnectivityProbe) -> Self {
        Self {
            plan,
            runner: Arc::new(ProbeRunner::new(probe, REUSE_WINDOW)),
        }
    }

    #[must_use]
    pub const fn plan(&self) -> &AccessPlanName {
        &self.plan
    }

    #[must_use]
    pub fn probe(&self) -> &ConnectivityProbe {
        &self.runner.probe
    }

    /// Run the probe, or share a run in flight. Bounded by the probe timeout.
    pub async fn check(&self, freshness: CheckFreshness) -> ProbeOutcome {
        self.runner.check(freshness).await
    }

    /// The configured message, or a default naming the plan, followed by a
    /// `Connectivity check: <target> <reason>` line.
    #[must_use]
    pub fn user_message(&self, failure: &ProbeFailure) -> String {
        let headline = self.runner.probe.message().map_or_else(
            || {
                format!(
                    "Access plan '{}' can't be reached. Check your network or VPN connection, then retry.",
                    self.plan
                )
            },
            str::to_owned,
        );
        format!("{headline}\n\nConnectivity check: {failure}")
    }
}

/// One checker per plan with a probe; plans with equal probe configs share
/// a runner.
#[must_use]
pub fn build_plan_checkers(
    access: &DeclaredAccess,
) -> BTreeMap<AccessPlanName, Arc<ConnectivityChecker>> {
    let mut runners: Vec<Arc<ProbeRunner>> = Vec::new();
    let mut out = BTreeMap::new();
    for plan in access.plans().values() {
        let Some(probe) = plan.connectivity_probe() else {
            continue;
        };
        let runner = if let Some(runner) = runners.iter().find(|runner| runner.probe == *probe) {
            Arc::clone(runner)
        } else {
            let runner = Arc::new(ProbeRunner::new(probe.clone(), REUSE_WINDOW));
            runners.push(Arc::clone(&runner));
            runner
        };
        out.insert(
            plan.name().clone(),
            Arc::new(ConnectivityChecker {
                plan: plan.name().clone(),
                runner,
            }),
        );
    }
    out
}

async fn run_probe(probe: &ConnectivityProbe) -> ProbeOutcome {
    let target = probe.target();
    let result = phoenix_time::timer::timeout(probe.timeout(), run_target(target)).await;
    let reason = match result {
        Ok(Ok(())) => None,
        Ok(Err(reason)) => Some(reason),
        Err(_) => Some(ProbeFailureReason::TimedOut {
            after: probe.timeout(),
        }),
    };
    let shown = target.display_target();
    if let Some(reason) = reason {
        tracing::debug!(
            kind = target.kind(),
            target = %shown,
            reason = reason.category(),
            "connectivity probe: unreachable"
        );
        ProbeOutcome::Unreachable(ProbeFailure {
            target: shown,
            reason,
        })
    } else {
        tracing::debug!(
            kind = target.kind(),
            target = %shown,
            "connectivity probe: reachable"
        );
        ProbeOutcome::Reachable
    }
}

async fn run_target(target: &ProbeTarget) -> Result<(), ProbeFailureReason> {
    match target {
        ProbeTarget::Http { url, expect_status } => check_http(url, expect_status.as_ref()).await,
        ProbeTarget::Tcp { host, port } => check_tcp(host, *port).await,
        ProbeTarget::Command { command } => check_command(command).await,
    }
}

async fn check_http(
    url: &reqwest::Url,
    expect_status: Option<&std::collections::BTreeSet<u16>>,
) -> Result<(), ProbeFailureReason> {
    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .pool_max_idle_per_host(0)
        .build()
        .map_err(|_| ProbeFailureReason::Transport(TransportFailure::Other))?;
    let response = client
        .get(url.clone())
        .send()
        .await
        .map_err(|error| ProbeFailureReason::Transport(classify_http_error(&error)))?;
    let status = response.status().as_u16();
    match expect_status {
        Some(expected) if !expected.contains(&status) => {
            Err(ProbeFailureReason::UnexpectedStatus(status))
        }
        Some(_) | None => Ok(()),
    }
}

/// Classifies from the error's sources only: the top-level reqwest message
/// embeds the full URL.
fn classify_http_error(error: &reqwest::Error) -> TransportFailure {
    let mut chain = String::new();
    let mut source = std::error::Error::source(error);
    while let Some(cause) = source {
        chain.push_str(&cause.to_string().to_ascii_lowercase());
        chain.push('\n');
        source = cause.source();
    }
    if chain.contains("dns error") || chain.contains("failed to lookup address") {
        TransportFailure::Dns
    } else if ["certificate", "tls", "handshake"]
        .iter()
        .any(|needle| chain.contains(needle))
    {
        TransportFailure::Tls
    } else if error.is_connect() {
        TransportFailure::Connect
    } else {
        TransportFailure::Other
    }
}

async fn check_tcp(host: &str, port: u16) -> Result<(), ProbeFailureReason> {
    use futures::stream::{FuturesUnordered, StreamExt};
    let addresses = tokio::net::lookup_host((host, port))
        .await
        .map_err(|_| ProbeFailureReason::Transport(TransportFailure::Dns))?;
    // Every resolved address is tried at once, so one that silently drops
    // connections cannot use up the timeout before a working one is tried.
    let mut attempts: FuturesUnordered<_> = addresses.map(tokio::net::TcpStream::connect).collect();
    if attempts.is_empty() {
        return Err(ProbeFailureReason::Transport(TransportFailure::Dns));
    }
    while let Some(attempt) = attempts.next().await {
        if attempt.is_ok() {
            return Ok(());
        }
    }
    Err(ProbeFailureReason::Transport(TransportFailure::Connect))
}

async fn check_command(command: &str) -> Result<(), ProbeFailureReason> {
    let mut shell = tokio::process::Command::new("sh");
    shell
        .arg("-c")
        .arg(command)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    crate::process_group::isolate(&mut shell);
    let mut child = shell.spawn().map_err(|_| ProbeFailureReason::SpawnFailed)?;
    // The outer timeout drops this future to end a hung probe.
    let mut group = crate::process_group::GroupKillOnDrop::new(&child);
    let status = child
        .wait()
        .await
        .map_err(|_| ProbeFailureReason::SpawnFailed)?;
    group.disarm();
    if status.success() {
        Ok(())
    } else {
        Err(ProbeFailureReason::ExitStatus(status.code()))
    }
}

#[cfg(test)]
mod tests;
