//! Browser session management
//!
//! REQ-BT-010: Implicit Session Model
//! REQ-BT-011: State Persistence
//! REQ-BROWSER-WS-001: Sessions keyed by `ResourceScopeKey` so continuations share Chrome.

mod console;
mod launch_slot;
pub use console::ConsoleNavigationCapture;
use launch_slot::{LaunchSlot, ProfilePolicy};

use chromiumoxide::{
    browser::{Browser, BrowserConfig},
    cdp::js_protocol::runtime::{ConsoleApiCalledType, RemoteObject},
    Page,
};
use futures::StreamExt;
use phoenix_time::{Duration, Instant};
use serde::{Serialize, Serializer};
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc, Mutex as StdMutex,
};
use thiserror::Error;
use tokio::sync::{Notify, RwLock};
use tokio::task::JoinHandle;

use phoenix_core::process_identity::{
    current_process_identity, process_identity_matches, ProcessIdentity,
};
use phoenix_core::runtime_env::PhoenixRuntimeEnvironment;
use phoenix_core::work_scope::{EffectiveResourceAccess, ResourceAuthority, ResourceScopeKey};

/// Derive a Chrome user data dir from a browser session key.
///
/// Hash the key to a bounded filesystem-safe component while preserving
/// deterministic profile reuse for the same browser session identity.
///
/// SHA-256 is used (rather than `DefaultHasher`) so the derivation is
/// stable across Rust/Phoenix releases — a toolchain upgrade must not
/// orphan an existing on-disk Chrome profile by re-keying.
fn user_data_dir_for_key(tmp_root: &Path, scope_key: &str) -> PathBuf {
    use sha2::{Digest, Sha256};
    let mut h = Sha256::new();
    h.update(scope_key.as_bytes());
    let digest = h.finalize();
    let prefix = u64::from_be_bytes(
        digest[..8]
            .try_into()
            .expect("SHA-256 digest is 32 bytes; first 8 always fits a u64"),
    );
    tmp_root.join(format!("{USER_DATA_DIR_PREFIX}{prefix:016x}"))
}

fn legacy_user_data_dir_for_key(scope_key: &str) -> PathBuf {
    user_data_dir_for_key(Path::new("/tmp"), scope_key)
}

fn profile_marker_path(profile: &Path) -> PathBuf {
    profile.join(PROFILE_MARKER_FILENAME)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ExactProcessState {
    Live,
    DeadOrReused,
    Unproven,
}

fn exact_process_state(expected: ProcessIdentity) -> ExactProcessState {
    if process_identity_matches(expected) {
        return ExactProcessState::Live;
    }
    if current_process_identity(expected.pid).is_some() {
        return ExactProcessState::DeadOrReused;
    }
    let Ok(pid) = i32::try_from(expected.pid) else {
        return ExactProcessState::Unproven;
    };
    match unsafe { libc::kill(pid, 0) } {
        0 => ExactProcessState::Unproven,
        _ => match std::io::Error::last_os_error().raw_os_error() {
            Some(libc::ESRCH) => ExactProcessState::DeadOrReused,
            _ => ExactProcessState::Unproven,
        },
    }
}

fn read_profile_marker(profile: &Path) -> Result<Option<BrowserProfileMarker>, BrowserError> {
    let marker_path = profile_marker_path(profile);
    match std::fs::read_to_string(&marker_path) {
        Ok(contents) => serde_json::from_str::<BrowserProfileMarker>(&contents)
            .map(Some)
            .map_err(|error| {
                BrowserError::ProfileReuseRefused(format!(
                    "browser profile {} has malformed marker {}: {error}",
                    profile.display(),
                    marker_path.display()
                ))
            }),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(BrowserError::ProfileReuseRefused(format!(
            "failed to read browser profile marker {}: {error}",
            marker_path.display()
        ))),
    }
}

/// Whether the profile's marker names `launch_uuid` or is absent. The marker
/// may be absent because the system temp cleaner removes it.
pub(crate) fn profile_marker_permits(profile: &Path, launch_uuid: &str) -> bool {
    match read_profile_marker(profile) {
        Ok(Some(marker)) => marker.launch_uuid == launch_uuid,
        Ok(None) => true,
        Err(_) => false,
    }
}

fn write_profile_marker_atomic(
    profile: &Path,
    marker: &BrowserProfileMarker,
) -> Result<(), BrowserError> {
    let marker_path = profile_marker_path(profile);
    let temp_path = profile.join(format!(
        ".{}.{}.tmp",
        PROFILE_MARKER_FILENAME,
        uuid::Uuid::new_v4()
    ));
    let bytes = serde_json::to_vec(marker).map_err(|error| {
        BrowserError::LaunchFailed(format!(
            "failed to serialize browser profile marker {}: {error}",
            marker_path.display()
        ))
    })?;
    {
        use std::io::Write;
        let mut file = std::fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&temp_path)
            .map_err(|error| {
                BrowserError::LaunchFailed(format!(
                    "failed to create browser profile marker temp file {}: {error}",
                    temp_path.display()
                ))
            })?;
        file.write_all(&bytes).map_err(|error| {
            BrowserError::LaunchFailed(format!(
                "failed to write browser profile marker temp file {}: {error}",
                temp_path.display()
            ))
        })?;
        file.sync_all().map_err(|error| {
            BrowserError::LaunchFailed(format!(
                "failed to sync browser profile marker temp file {}: {error}",
                temp_path.display()
            ))
        })?;
    }
    std::fs::rename(&temp_path, &marker_path).map_err(|error| {
        let _ = std::fs::remove_file(&temp_path);
        BrowserError::LaunchFailed(format!(
            "failed to publish browser profile marker {}: {error}",
            marker_path.display()
        ))
    })
}

fn prepare_profile_dir_for_launch(
    tmp_root: &Path,
    session_key: &str,
) -> Result<PathBuf, BrowserError> {
    let profile = user_data_dir_for_key(tmp_root, session_key);
    let legacy_profile = legacy_user_data_dir_for_key(session_key);
    if legacy_profile != profile && legacy_profile.exists() {
        tracing::debug!(
            legacy_profile = %legacy_profile.display(),
            "preserving legacy browser profile path without reuse"
        );
    }
    match std::fs::metadata(&profile) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            std::fs::create_dir_all(&profile).map_err(|create_error| {
                BrowserError::LaunchFailed(format!(
                    "failed to create browser profile {}: {create_error}",
                    profile.display()
                ))
            })?;
            return Ok(profile);
        }
        Err(error) => {
            return Err(BrowserError::ProfileReuseRefused(format!(
                "failed to inspect browser profile {}: {error}",
                profile.display()
            )));
        }
        Ok(metadata) if !metadata.is_dir() => {
            return Err(BrowserError::ProfileReuseRefused(format!(
                "browser profile path {} exists but is not a directory",
                profile.display()
            )));
        }
        Ok(_) => {}
    }
    let Some(marker) = read_profile_marker(&profile)? else {
        return Err(BrowserError::ProfileReuseRefused(format!(
            "browser profile {} is unmarked; refusing reuse or deletion",
            profile.display()
        )));
    };
    if marker.version != PROFILE_MARKER_VERSION {
        return Err(BrowserError::ProfileReuseRefused(format!(
            "browser profile {} marker version {} does not match expected {}",
            profile.display(),
            marker.version,
            PROFILE_MARKER_VERSION
        )));
    }
    if marker.session_key != session_key {
        return Err(BrowserError::ProfileReuseRefused(format!(
            "browser profile {} belongs to session key {} not {}",
            profile.display(),
            marker.session_key,
            session_key
        )));
    }
    if marker.process_boundary == ProfileProcessBoundary::LaunchGroup {
        return Err(BrowserError::ProfileReuseRefused(format!(
            "browser profile {} has no retained launch-group drain authority; preserving profile",
            profile.display()
        )));
    }
    match exact_process_state(marker.chrome_process_identity()) {
        ExactProcessState::Live => Err(BrowserError::ProfileReuseRefused(format!(
            "browser profile {} is still owned by live Chrome {}",
            profile.display(),
            marker.chrome_process.pid
        ))),
        ExactProcessState::Unproven => Err(BrowserError::ProfileReuseRefused(format!(
            "browser profile {} owner {} could not be proven dead or replaced",
            profile.display(),
            marker.chrome_process.pid
        ))),
        // A marker from a dead process epoch is not cleanup authority. Reuse
        // the profile in place so cookies and other browser state survive the
        // Phoenix restart; the next successful launch replaces the marker.
        ExactProcessState::DeadOrReused => Ok(profile),
    }
}

fn delete_profile_if_owned_and_stopped(
    profile: &Path,
    session_key: &str,
    expected: &BrowserLaunchIdentity,
    proof: ProfileDeletionProof,
) -> Result<(), BrowserError> {
    let Some(expected_marker) = BrowserProfileMarker::from_launch(session_key, expected) else {
        return Err(BrowserError::OperationFailed(format!(
            "browser profile {} cannot be authoritatively deleted without exact Chrome process identity",
            profile.display()
        )));
    };
    let Some(actual_marker) = read_profile_marker(profile)? else {
        return Err(BrowserError::OperationFailed(format!(
            "browser profile {} has no ownership marker; preserving residual profile",
            profile.display()
        )));
    };
    if actual_marker.process_boundary == ProfileProcessBoundary::LaunchGroup
        && !matches!(proof, ProfileDeletionProof::DrainedGroup)
    {
        return Err(BrowserError::OperationFailed(
            "Chrome group drain not proven; preserving profile".into(),
        ));
    }
    if actual_marker != expected_marker {
        return Err(BrowserError::OperationFailed(format!(
            "browser profile {} marker no longer matches session launch identity {}; preserving residual profile",
            profile.display(),
            expected.stable_identity()
        )));
    }
    match exact_process_state(actual_marker.chrome_process_identity()) {
        ExactProcessState::Live => Err(BrowserError::OperationFailed(format!(
            "browser profile {} still belongs to live Chrome {}; preserving residual profile",
            profile.display(),
            actual_marker.chrome_process.pid
        ))),
        ExactProcessState::Unproven => Err(BrowserError::OperationFailed(format!(
            "browser profile {} Chrome {} exit could not be proven; preserving residual profile",
            profile.display(),
            actual_marker.chrome_process.pid
        ))),
        ExactProcessState::DeadOrReused => match std::fs::remove_dir_all(profile) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(BrowserError::OperationFailed(format!(
                "failed to remove browser profile {}: {error}",
                profile.display()
            ))),
        },
    }
}

/// Filesystem prefix shared by every per-scope Chrome user-data directory.
pub(crate) const USER_DATA_DIR_PREFIX: &str = "phoenix-chrome-";

/// The environment of a manager built without an explicit one.
#[cfg(not(any(test, feature = "test-support")))]
fn default_environment() -> PhoenixRuntimeEnvironment {
    PhoenixRuntimeEnvironment::detect()
}

/// A root shared by every test process, so tests touch no real Phoenix state
/// and leave one directory behind rather than one per process.
#[cfg(any(test, feature = "test-support"))]
fn default_environment() -> PhoenixRuntimeEnvironment {
    PhoenixRuntimeEnvironment::with_root(
        &PhoenixRuntimeEnvironment::detect()
            .tmp_root()
            .join("browser-tests"),
    )
}

/// Filesystem prefix of the standalone CLI's transient profiles.
pub(crate) const CLI_PROFILE_PREFIX: &str = "phoenix-browser-cli-";

/// Glob matching every per-scope Chrome user-data directory. Exposed so the
/// About-this-deployment endpoint can report this (known-large, unsized)
/// ephemeral location without enumerating individual profiles.
#[must_use]
pub fn user_data_dir_glob(runtime_env: &PhoenixRuntimeEnvironment) -> PathBuf {
    runtime_env
        .tmp_root()
        .join(format!("{USER_DATA_DIR_PREFIX}*"))
}

/// Maximum console log entries to keep per session
const MAX_CONSOLE_LOGS: usize = 1000;

/// Idle timeout before session cleanup (30 minutes)
const IDLE_TIMEOUT: Duration = Duration::from_mins(30);

/// Cleanup check interval (60 seconds)
const CLEANUP_INTERVAL: Duration = Duration::from_mins(1);

// Per-operation CDP/launch ceiling; executable fetching is outside this budget.
const SESSION_INIT_TIMEOUT: Duration = Duration::from_secs(30);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionInitPhase {
    Launch,
    FirstPage,
    ReactHelper,
    ReferenceInputGuard,
    ConsoleListener,
    ProfilingListener,
}

impl std::fmt::Display for SessionInitPhase {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Launch => "browser launch",
            Self::FirstPage => "first page creation",
            Self::ReactHelper => "React helper installation",
            Self::ReferenceInputGuard => "reference input guard installation",
            Self::ConsoleListener => "console listener setup",
            Self::ProfilingListener => "profiling listener setup",
        })
    }
}

async fn init_phase<T>(
    phase: SessionInitPhase,
    timeout: Duration,
    future: impl std::future::Future<Output = T>,
) -> Result<T, BrowserError> {
    phoenix_time::timer::timeout(timeout, future)
        .await
        .map_err(|_| BrowserError::InitPhaseTimeout { phase, timeout })
}

#[cfg(test)]
mod init_phase_tests {
    use super::*;

    #[tokio::test]
    async fn init_phase_distinguishes_success_error_and_timeout() {
        let ok = init_phase(SessionInitPhase::FirstPage, Duration::from_secs(5), async {
            Ok::<_, &str>(7)
        })
        .await
        .expect("phase succeeds")
        .expect("operation succeeds");
        assert_eq!(ok, 7);

        let operation_error = init_phase(SessionInitPhase::Launch, Duration::from_secs(5), async {
            Err::<(), _>("launch rejected")
        })
        .await
        .expect("phase does not time out")
        .expect_err("operation error preserved");
        assert_eq!(operation_error, "launch rejected");

        let timed_out = init_phase(
            SessionInitPhase::ReactHelper,
            Duration::ZERO,
            std::future::pending::<()>(),
        )
        .await
        .expect_err("pending phase times out");
        assert!(
            matches!(timed_out, BrowserError::InitPhaseTimeout { phase: SessionInitPhase::ReactHelper, timeout } if timeout == Duration::ZERO)
        );
        assert!(timed_out.to_string().contains("React helper installation"));
    }
}

/// Default viewport dimensions
const DEFAULT_VIEWPORT_WIDTH: u32 = 1024;
const DEFAULT_VIEWPORT_HEIGHT: u32 = 768;

const PROFILE_MARKER_VERSION: u32 = 1;
const PROFILE_MARKER_FILENAME: &str = "phoenix-profile-owner.json";

#[derive(Debug, Error)]
pub enum BrowserError {
    #[error("browser profile reuse refused: {0}")]
    ProfileReuseRefused(String),

    #[error("Failed to launch browser: {0}")]
    LaunchFailed(String),

    #[error("Browser operation failed: {0}")]
    OperationFailed(String),

    #[error("Session not found for conversation: {0}")]
    SessionNotFound(String),

    #[error("Chrome not available: {0}")]
    ChromeNotAvailable(String),

    #[error("Browser session init timed out after {0:?}")]
    InitTimeout(Duration),

    #[error("Browser session {phase} timed out after {timeout:?}")]
    InitPhaseTimeout {
        phase: SessionInitPhase,
        timeout: Duration,
    },

    #[error("browser session access denied for this actor")]
    AccessDenied,

    #[error(
        "browser retirement is in progress for {work_scope}; session admission is fenced until repair reopens admission"
    )]
    RetirementFenced { work_scope: ResourceScopeKey },
}

impl From<chromiumoxide::error::CdpError> for BrowserError {
    fn from(e: chromiumoxide::error::CdpError) -> Self {
        BrowserError::OperationFailed(e.to_string())
    }
}

/// Browser console message level.
///
/// Phoenix-owned enum mirroring the CDP `Runtime.consoleAPICalled.type` value
/// set (see chromiumoxide's `ConsoleApiCalledType`). Stored on
/// [`ConsoleEntry`] as a typed value rather than a string so a level the LLM
/// or UI filters on (e.g. `"error"`) cannot drift onto an arbitrary string.
/// The [`From<ConsoleApiCalledType>`] impl is a total match: if chromiumoxide
/// adds a CDP variant, conversion stops compiling rather than silently
/// flattening to an unknown level.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ConsoleLevel {
    Log,
    Debug,
    Info,
    Warning,
    Error,
    Dir,
    Dirxml,
    Table,
    Trace,
    Clear,
    StartGroup,
    StartGroupCollapsed,
    EndGroup,
    Assert,
    Profile,
    ProfileEnd,
    Count,
    TimeEnd,
}

impl ConsoleLevel {
    /// Canonical CDP wire identifier (`"log"`, `"warning"`, `"startGroup"`, …).
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Log => "log",
            Self::Debug => "debug",
            Self::Info => "info",
            Self::Warning => "warning",
            Self::Error => "error",
            Self::Dir => "dir",
            Self::Dirxml => "dirxml",
            Self::Table => "table",
            Self::Trace => "trace",
            Self::Clear => "clear",
            Self::StartGroup => "startGroup",
            Self::StartGroupCollapsed => "startGroupCollapsed",
            Self::EndGroup => "endGroup",
            Self::Assert => "assert",
            Self::Profile => "profile",
            Self::ProfileEnd => "profileEnd",
            Self::Count => "count",
            Self::TimeEnd => "timeEnd",
        }
    }
}

impl std::fmt::Display for ConsoleLevel {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

impl Serialize for ConsoleLevel {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.as_str())
    }
}

impl From<ConsoleApiCalledType> for ConsoleLevel {
    fn from(t: ConsoleApiCalledType) -> Self {
        match t {
            ConsoleApiCalledType::Log => Self::Log,
            ConsoleApiCalledType::Debug => Self::Debug,
            ConsoleApiCalledType::Info => Self::Info,
            ConsoleApiCalledType::Warning => Self::Warning,
            ConsoleApiCalledType::Error => Self::Error,
            ConsoleApiCalledType::Dir => Self::Dir,
            ConsoleApiCalledType::Dirxml => Self::Dirxml,
            ConsoleApiCalledType::Table => Self::Table,
            ConsoleApiCalledType::Trace => Self::Trace,
            ConsoleApiCalledType::Clear => Self::Clear,
            ConsoleApiCalledType::StartGroup => Self::StartGroup,
            ConsoleApiCalledType::StartGroupCollapsed => Self::StartGroupCollapsed,
            ConsoleApiCalledType::EndGroup => Self::EndGroup,
            ConsoleApiCalledType::Assert => Self::Assert,
            ConsoleApiCalledType::Profile => Self::Profile,
            ConsoleApiCalledType::ProfileEnd => Self::ProfileEnd,
            ConsoleApiCalledType::Count => Self::Count,
            ConsoleApiCalledType::TimeEnd => Self::TimeEnd,
        }
    }
}

/// Console log entry captured from the browser
#[derive(Debug, Clone)]
pub struct ConsoleEntry {
    pub level: ConsoleLevel,
    pub text: String,
    pub timestamp: Instant,
    source_document: Option<console::Document>,
    capture_generation: Option<console::Generation>,
}

/// Conversation-scoped performance-profiling state (REQ-BT-019).
///
/// Models the three independent capture sub-machines and trace buffer
/// from `browser-profiling.allium`. It hangs off
/// [`BrowserSession`] so the precondition gates are enforced per conversation
/// (invariant `ProfilingConversationScoped`) and reset structurally when the
/// session dies (rule `SessionDeathResetsAllCaptures`) — dropping the session
/// drops this state, no stop edge is issued to a dead browser.
#[derive(Debug, Default)]
pub struct ProfilingState {
    /// CPU sampling sub-machine (REQ-BT-019.7). idle when false.
    pub cpu_active: bool,
    /// Tracing sub-machine (REQ-BT-019.9). idle when false.
    pub tracing_active: bool,
    /// JS coverage sub-machine (REQ-BT-019.11). idle when false.
    pub coverage_active: bool,
    /// Buffered `Tracing.dataCollected` events. Non-empty only while
    /// `tracing_active` (invariant `TraceBufferOnlyWhileActive`): cleared
    /// before arming on start, drained-then-cleared on stop.
    pub trace_events: Vec<serde_json::Value>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, serde::Deserialize)]
struct BrowserProfileProcessIdentity {
    pid: u32,
    start_time: u128,
}

impl From<ProcessIdentity> for BrowserProfileProcessIdentity {
    fn from(value: ProcessIdentity) -> Self {
        Self {
            pid: value.pid,
            start_time: value.start_time,
        }
    }
}

impl From<BrowserProfileProcessIdentity> for ProcessIdentity {
    fn from(value: BrowserProfileProcessIdentity) -> Self {
        Self {
            pid: value.pid,
            start_time: value.start_time,
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, serde::Deserialize)]
enum ProfileProcessBoundary {
    #[default]
    RootOnly,
    LaunchGroup,
}

#[derive(Debug, Clone, Copy)]
enum ProfileDeletionProof {
    RootOnly,
    DrainedGroup,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, serde::Deserialize)]
struct BrowserProfileMarker {
    version: u32,
    session_key: String,
    launch_uuid: String,
    chrome_process: BrowserProfileProcessIdentity,
    // owned: pre-group markers described root-only launches.
    #[serde(default)]
    process_boundary: ProfileProcessBoundary,
}

impl BrowserProfileMarker {
    fn from_launch(session_key: &str, launch_identity: &BrowserLaunchIdentity) -> Option<Self> {
        Some(Self {
            version: PROFILE_MARKER_VERSION,
            session_key: session_key.to_string(),
            launch_uuid: launch_identity.launch_uuid.clone(),
            chrome_process: launch_identity.chrome_process?.into(),
            process_boundary: if crate::process_group::ChromeExecShim::registered().is_some() {
                ProfileProcessBoundary::LaunchGroup
            } else {
                ProfileProcessBoundary::RootOnly
            },
        })
    }

    fn chrome_process_identity(&self) -> ProcessIdentity {
        self.chrome_process.into()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BrowserLaunchIdentity {
    pub launch_uuid: String,
    pub chrome_process: Option<ProcessIdentity>,
}

impl BrowserLaunchIdentity {
    #[must_use]
    pub fn stable_identity(&self) -> String {
        match self.chrome_process {
            Some(process) => format!(
                "uuid:{}:pid:{}:start:{}",
                self.launch_uuid, process.pid, process.start_time
            ),
            None => format!("uuid:{}:pid:none:start:none", self.launch_uuid),
        }
    }
}

/// Per-conversation browser instance
pub struct BrowserSession {
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    owned_group: Option<crate::process_group::OwnedChromeGroup>,
    pub(crate) snapshot: crate::snapshot::SnapshotState,
    pub(crate) reference_guard_available: bool,
    pub(crate) reference_input_lock: Arc<tokio::sync::Mutex<()>>,
    #[allow(dead_code)] // Browser must stay alive
    browser: Browser,
    chrome_process: Option<ProcessIdentity>,
    launch_identity: BrowserLaunchIdentity,
    #[allow(dead_code)] // Task must stay alive
    handler_task: JoinHandle<()>,
    #[allow(dead_code)] // Task must stay alive
    console_task: Option<JoinHandle<()>>,
    /// Background tasks for the profiling listener (trace dataCollected /
    /// tracingComplete). Aborted on drop alongside `console_task`.
    profiling_tasks: Vec<JoinHandle<()>>,
    /// The current page (public for tool access)
    pub page: Page,
    device: crate::device::DeviceState,
    touch: crate::touch::TouchState,
    throttle: crate::throttle::ThrottleState,
    scenario_owner: std::sync::Weak<crate::scenario::ScenarioOwner>,
    /// Conversation-scoped profiling state (REQ-BT-019). The
    /// `browser_profile` tool reads/mutates this through the session guard;
    /// the trace-listener task appends events when `tracing_active`.
    pub profiling: Arc<StdMutex<ProfilingState>>,
    /// Notified by the profiling listener when `Tracing.tracingComplete`
    /// fires, so `trace_stop` can drain the buffer only once all
    /// asynchronously-delivered events have arrived.
    pub trace_complete: Arc<tokio::sync::Notify>,
    /// Console logs captured from the page (separate lock to avoid contention)
    pub console_logs: Arc<StdMutex<VecDeque<ConsoleEntry>>>,
    console_capture: Arc<console::ConsoleCapture>,
    /// Signals capture of a console event so consumers can await evidence rather
    /// than sleeping for background delivery.
    console_event: Arc<tokio::sync::Notify>,
    /// Last activity timestamp (for idle timeout)
    pub last_activity: Instant,
    /// Lazily-created live-view broker (REQ-BT-018). The slot holds a
    /// `Weak` so the broker is kept alive only by attached viewers; when
    /// the last viewer drops, the broker drops, and `Page.stopScreencast`
    /// fires automatically.
    screencast: Arc<tokio::sync::Mutex<std::sync::Weak<crate::screencast::ScreencastBroker>>>,
    screencast_lifecycle: Arc<crate::screencast::ScreencastLifecycle>,
}

/// Maximum bytes stored per console arg in the capture buffer.
/// This is a memory-protection cap only — display truncation happens
/// at retrieval time in `browser_recent_console_logs`, not here.
const MAX_CAPTURE_ARG_BYTES: usize = 10_000;

/// Extract a human-readable string from a CDP `RemoteObject` console arg.
///
/// Priority:
/// 1. `value` field — present for primitives; strings unwrapped, others JSON-serialized
/// 2. `preview` field — for objects/arrays, reconstructs a `{k: v}` or `[v]` representation
/// 3. `description` field — fallback string representation (e.g. "Object", "Array(3)")
/// 4. `unserializable_value` — for `undefined`, `NaN`, `Infinity`, etc.
///
/// Output is truncated to `MAX_ARG_TEXT_LEN` characters.
pub(crate) fn extract_console_arg_text(arg: &RemoteObject) -> String {
    // 1. JSON value present (primitives and some serializable objects)
    if let Some(value) = &arg.value {
        let raw = match value {
            serde_json::Value::String(s) => s.clone(),
            serde_json::Value::Null
            | serde_json::Value::Bool(_)
            | serde_json::Value::Number(_)
            | serde_json::Value::Array(_)
            | serde_json::Value::Object(_) => value.to_string(),
        };
        return cap_for_memory(raw);
    }

    // 2. Preview: reconstruct a readable representation for objects/arrays
    if let Some(preview) = &arg.preview {
        use chromiumoxide::cdp::js_protocol::runtime::ObjectPreviewSubtype;
        let is_array = preview
            .subtype
            .as_ref()
            .is_some_and(|s| matches!(s, ObjectPreviewSubtype::Array));

        let props: Vec<String> = preview
            .properties
            .iter()
            .map(|p| {
                let val = p.value.as_deref().unwrap_or("…");
                if is_array {
                    val.to_string()
                } else {
                    format!("{}: {}", p.name, val)
                }
            })
            .collect();

        let overflow = if preview.overflow { ", …" } else { "" };
        let raw = if is_array {
            format!("[{}{}]", props.join(", "), overflow)
        } else {
            format!("{{{}{}}}", props.join(", "), overflow)
        };
        return cap_for_memory(raw);
    }

    // 3. Description fallback ("Object", "Array(3)", function source, etc.)
    if let Some(desc) = &arg.description {
        return cap_for_memory(desc.clone());
    }

    // 4. Unserializable values (undefined, NaN, Infinity, -Infinity, etc.)
    if let Some(unser) = &arg.unserializable_value {
        return cap_for_memory(unser.inner().clone());
    }

    cap_for_memory(String::from("[unknown]"))
}

/// Cap a captured arg string at `MAX_CAPTURE_ARG_BYTES` to protect memory.
/// This is NOT the display truncation — see `truncate_for_display`.
fn cap_for_memory(s: String) -> String {
    truncate_unicode_safe(s, MAX_CAPTURE_ARG_BYTES)
}

/// Truncate a string to at most `max_bytes` bytes at a valid UTF-8 char boundary,
/// appending `…` if truncation occurred.
#[must_use]
pub fn truncate_unicode_safe(s: String, max_bytes: usize) -> String {
    if s.len() <= max_bytes {
        return s;
    }
    // Map each char to its *end* byte position; keep those that fit within max_bytes.
    let boundary = s
        .char_indices()
        .map(|(i, c)| i + c.len_utf8())
        .take_while(|&end| end <= max_bytes)
        .last()
        .unwrap_or(0);
    // Safety: `boundary` is computed from `char_indices()` on `s`
    #[allow(clippy::string_slice)]
    let prefix = &s[..boundary];
    format!("{prefix}…")
}

/// Directory where the fetcher caches downloaded Chrome binaries. Resolved
/// through [`PhoenixRuntimeEnvironment`] so it agrees with the path the
/// deployment-info page reports.
#[must_use]
pub fn fetcher_cache_dir() -> PathBuf {
    PhoenixRuntimeEnvironment::detect().chromium_cache_dir()
}

#[derive(Debug)]
enum BrowserTerminationError {
    KillFailed(String),
    KillTimedOut,
}

impl std::fmt::Display for BrowserTerminationError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::KillFailed(error) => write!(formatter, "browser kill failed: {error}"),
            Self::KillTimedOut => formatter.write_str("browser kill timed out"),
        }
    }
}

impl BrowserSession {
    pub(crate) fn snapshot_websocket_address(&self) -> &str {
        self.browser.websocket_address()
    }

    /// Directory where the fetcher caches downloaded Chrome binaries
    pub(crate) fn fetcher_cache_dir() -> PathBuf {
        fetcher_cache_dir()
    }

    /// Build a `BrowserConfig` with optional explicit Chrome executable path.
    /// The Chrome user data dir is derived from the browser session key.
    fn browser_config(
        user_data_dir: &Path,
        executable: Option<&Path>,
    ) -> Result<BrowserConfig, BrowserError> {
        let mut builder = BrowserConfig::builder()
            .new_headless_mode()
            .no_sandbox()
            .arg("--disable-gpu")
            .arg("--disable-software-rasterizer")
            // Chrome on macOS otherwise clones its bundle on every launch and
            // removes the clone only on a prompt Browser.close.
            .arg(("disable-features", "MacAppCodeSignClone"))
            .user_data_dir(user_data_dir)
            .viewport(chromiumoxide::handler::viewport::Viewport {
                width: DEFAULT_VIEWPORT_WIDTH,
                height: DEFAULT_VIEWPORT_HEIGHT,
                device_scale_factor: Some(1.0),
                emulating_mobile: false,
                is_landscape: true,
                has_touch: false,
            });

        #[cfg(any(target_os = "linux", target_os = "macos"))]
        if let Some(shim) = crate::process_group::ChromeExecShim::registered() {
            let target = match executable {
                Some(path) => path.to_path_buf(),
                None => chromiumoxide::detection::default_executable(
                    chromiumoxide::detection::DetectionOptions::default(),
                )
                .map_err(BrowserError::LaunchFailed)?,
            };
            let target = std::fs::canonicalize(target)
                .map_err(|error| BrowserError::LaunchFailed(error.to_string()))?;
            let (owner_key, owner) = crate::process_group::ChromeExecShim::owner_environment()
                .map_err(|error| BrowserError::LaunchFailed(error.to_string()))?;
            builder = builder
                .chrome_executable(shim.executable())
                .env(
                    crate::process_group::ChromeExecShim::environment_key(),
                    crate::process_group::ChromeExecShim::encoded_target(&target),
                )
                .env(owner_key, owner);
        } else if let Some(path) = executable {
            builder = builder.chrome_executable(path);
        }
        #[cfg(not(any(target_os = "linux", target_os = "macos")))]
        if let Some(path) = executable {
            builder = builder.chrome_executable(path);
        }
        builder
            .build()
            .map_err(|e| BrowserError::LaunchFailed(e.clone()))
    }

    async fn first_page(
        browser: &mut Browser,
        handler_task: &JoinHandle<()>,
    ) -> Result<Page, BrowserError> {
        match init_phase(
            SessionInitPhase::FirstPage,
            SESSION_INIT_TIMEOUT,
            browser.new_page("about:blank"),
        )
        .await
        {
            Ok(Ok(page)) => Ok(page),
            Ok(Err(error)) => {
                handler_task.abort();
                Err(BrowserError::LaunchFailed(error.to_string()))
            }
            Err(error) => {
                handler_task.abort();
                Err(error)
            }
        }
    }

    async fn stop_initial_browser(
        browser: &mut Browser,
        #[cfg(any(target_os = "linux", target_os = "macos"))] group: Option<
            &mut crate::process_group::OwnedChromeGroup,
        >,
    ) -> Result<ProfileDeletionProof, BrowserError> {
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        if let Some(group) = group {
            let child = browser.get_mut_child().ok_or_else(|| {
                BrowserError::LaunchFailed("owned Chrome child missing before drain".into())
            })?;
            group
                .drain(child.as_mut_inner(), SESSION_INIT_TIMEOUT)
                .await
                .map_err(|error| {
                    BrowserError::LaunchFailed(format!(
                        "initial Chrome group drain failed: {error}"
                    ))
                })?;
            browser
                .wait()
                .await
                .map_err(|error| BrowserError::LaunchFailed(error.to_string()))?;
            return Ok(ProfileDeletionProof::DrainedGroup);
        }
        match browser.kill().await {
            Some(Ok(())) => Ok(ProfileDeletionProof::RootOnly),
            Some(Err(error)) => Err(BrowserError::LaunchFailed(error.to_string())),
            None => Err(BrowserError::LaunchFailed(
                "initial Chrome child is missing".into(),
            )),
        }
    }

    async fn install_reference_guard(page: &Page) -> bool {
        match init_phase(
            SessionInitPhase::ReferenceInputGuard,
            SESSION_INIT_TIMEOUT,
            async {
                page.execute(chromiumoxide::cdp::js_protocol::runtime::AddBindingParams::new(crate::snapshot::INPUT_RECEIPT_BINDING)).await.map_err(|failure| failure.to_string())?;
                page.execute(chromiumoxide::cdp::browser_protocol::page::AddScriptToEvaluateOnNewDocumentParams::new(
                    crate::snapshot::INPUT_GUARD_SCRIPT,
                )).await.map_err(|failure| failure.to_string())?;
                let result = page.evaluate(crate::snapshot::INPUT_GUARD_SCRIPT).await.map_err(|failure| failure.to_string())?;
                result.into_value::<bool>().map_err(|failure| failure.to_string())
            },
        ).await {
            Ok(Ok(true)) => true,
            Ok(Ok(false)) => false,
            Ok(Err(failure)) => {
                tracing::warn!(%failure, "reference input guard unavailable; native reference interactions disabled");
                false
            }
            Err(failure) => {
                tracing::warn!(%failure, "reference input guard installation timed out; native reference interactions disabled");
                false
            }
        }
    }

    async fn inject_react_helper(page: &Page) {
        // Auto-inject the __phoenix React helper into every future document.
        // Runs before page JS, so React registers its fiber roots into our hook
        // at startup. Harmless on non-React pages. See react.rs for full docs.
        // Best-effort and bounded: a wedged socket here must not hang init, and
        // the browser is already usable without the helper.
        let inject_params =
            chromiumoxide::cdp::browser_protocol::page::AddScriptToEvaluateOnNewDocumentParams::new(
                crate::react::PHOENIX_REACT_HELPER_SCRIPT.to_string(),
            );
        match init_phase(
            SessionInitPhase::ReactHelper,
            SESSION_INIT_TIMEOUT,
            page.execute(inject_params),
        )
        .await
        {
            Ok(Ok(_)) => {}
            Ok(Err(e)) => tracing::warn!("Failed to auto-inject React helper: {e}"),
            Err(error) => tracing::warn!(%error, "Auto-inject React helper timed out"),
        }
    }

    async fn launch_browser(
        config: BrowserConfig,
    ) -> Result<(Browser, chromiumoxide::Handler), BrowserError> {
        match init_phase(
            SessionInitPhase::Launch,
            SESSION_INIT_TIMEOUT,
            Browser::launch(config),
        )
        .await?
        {
            Ok(pair) => Ok(pair),
            Err(error) => Err(BrowserError::LaunchFailed(error.to_string())),
        }
    }

    #[must_use]
    pub fn launch_identity(&self) -> &BrowserLaunchIdentity {
        &self.launch_identity
    }

    #[must_use]
    pub fn chrome_process(&self) -> Option<ProcessIdentity> {
        self.chrome_process
    }

    fn profile_deletion_proof(&self) -> Result<ProfileDeletionProof, BrowserError> {
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        if let Some(group) = &self.owned_group {
            return if group.is_drained() {
                Ok(ProfileDeletionProof::DrainedGroup)
            } else {
                Err(BrowserError::OperationFailed(
                    "Chrome group drain not complete".into(),
                ))
            };
        }
        Ok(ProfileDeletionProof::RootOnly)
    }

    /// Check the owned Chrome child without sending a CDP request.
    ///
    /// # Errors
    /// Returns an error when child status cannot be read and no exact process
    /// identity establishes whether this browser is still running.
    pub fn is_running(&mut self) -> Result<bool, BrowserError> {
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        if let Some(group) = &self.owned_group {
            let child = self.browser.get_mut_child().ok_or_else(|| {
                BrowserError::OperationFailed("owned Chrome child missing before status".into())
            })?;
            return group
                .observe_root(child.as_mut_inner())
                .map(|observation| observation != crate::process_group::RootObservation::Exited)
                .map_err(|error| BrowserError::OperationFailed(error.to_string()));
        }
        if let Some(child) = self.browser.get_mut_child() {
            return owned_child_is_running(child.as_mut_inner());
        }
        match self.chrome_process.map(exact_process_state) {
            Some(ExactProcessState::Live) => Ok(true),
            Some(ExactProcessState::DeadOrReused) => Ok(false),
            Some(ExactProcessState::Unproven) | None => Err(BrowserError::OperationFailed(
                "could not establish Chrome process status".to_string(),
            )),
        }
    }

    /// True when the owned Chrome process has exited or the CDP WebSocket
    /// handler task has terminated, meaning this session can no longer service
    /// browser operations and must be torn down before reuse.
    #[must_use]
    pub fn is_dead(&mut self) -> bool {
        self.handler_task.is_finished() || matches!(self.is_running(), Ok(false))
    }

    #[must_use]
    pub fn exact_instance_matches(&self, identity: &BrowserSessionInstanceIdentity) -> bool {
        self.launch_identity.launch_uuid == identity.durable.launch_uuid
    }

    /// Attach a new live-view viewer (REQ-BT-018).
    ///
    /// Returns an `Arc<ScreencastBroker>` keeping the broker alive plus a
    /// fresh broadcast receiver and the URL the page is currently on (if
    /// known). The broker is created lazily on first attach and dropped
    /// automatically when the last `Arc` returned from this method is
    /// dropped — at which point `Page.stopScreencast` fires.
    ///
    /// # Errors
    /// Returns [`BrowserError`] when the screencast cannot be started.
    pub async fn attach_viewer(
        &self,
    ) -> Result<
        (
            Arc<crate::screencast::ScreencastBroker>,
            tokio::sync::broadcast::Receiver<crate::screencast::ScreencastEvent>,
            Option<String>,
        ),
        BrowserError,
    > {
        let mut slot = self.screencast.lock().await;
        if let Some(broker) = slot.upgrade() {
            let (rx, url) = broker.subscribe().await;
            return Ok((broker, rx, url));
        }
        // No live broker — create one. The first attach pays the screencast
        // start-up cost; subsequent attaches share the same broker.
        let broker = crate::screencast::ScreencastBroker::start(
            self.page.clone(),
            Arc::clone(&self.screencast_lifecycle),
        )
        .await?;
        *slot = Arc::downgrade(&broker);
        let (rx, url) = broker.subscribe().await;
        Ok((broker, rx, url))
    }

    /// Set up console log listener (called after session is wrapped in Arc<RwLock>)
    ///
    /// # Errors
    /// Returns [`BrowserError`] when the CDP console event listener cannot be
    /// installed.
    pub async fn setup_console_listener(session: Arc<RwLock<Self>>) -> Result<(), BrowserError> {
        let task = {
            let guard = session.read().await;
            console::listen(&guard).await?
        };

        // Store the task handle
        {
            let mut guard = session.write().await;
            guard.console_task = Some(task);
        }

        Ok(())
    }

    /// Wait until the capture buffer contains at least `count` console events.
    pub async fn wait_for_console_log_count(&self, count: usize) {
        loop {
            let notified = self.console_event.notified();
            if self
                .console_logs
                .lock()
                .is_ok_and(|logs| logs.len() >= count)
            {
                return;
            }
            notified.await;
        }
    }

    /// Set up the profiling trace listener (REQ-BT-019.9 / .12).
    ///
    /// Mirrors [`Self::setup_console_listener`]: subscribes to
    /// `Tracing.dataCollected` and `Tracing.tracingComplete` once and spawns
    /// long-lived tasks. `dataCollected` events are appended to the trace
    /// buffer **only while `tracing_active`** so a stray late event after a
    /// stop cannot resurrect the buffer (invariant `TraceBufferOnlyWhileActive`).
    /// `tracingComplete` signals the notifier so `trace_stop` can drain only
    /// after all asynchronously-delivered events have arrived.
    ///
    /// # Errors
    /// Returns [`BrowserError`] when the CDP tracing event listener cannot be
    /// installed.
    pub async fn setup_profiling_listener(session: Arc<RwLock<Self>>) -> Result<(), BrowserError> {
        use chromiumoxide::cdp::browser_protocol::tracing::{
            EventDataCollected, EventTracingComplete,
        };

        let (mut data_events, mut complete_events, profiling, notify) = {
            let guard = session.read().await;
            let data = guard.page.event_listener::<EventDataCollected>().await?;
            let complete = guard.page.event_listener::<EventTracingComplete>().await?;
            (
                data,
                complete,
                guard.profiling.clone(),
                guard.trace_complete.clone(),
            )
        };

        let profiling_for_data = profiling.clone();
        let data_task = tokio::spawn(async move {
            while let Some(event) = data_events.next().await {
                if let Ok(mut state) = profiling_for_data.lock() {
                    if state.tracing_active {
                        state.trace_events.extend(event.value.iter().cloned());
                    } else {
                        // Capability gap: a dataCollected event arrived while
                        // tracing is idle (late flush after stop). Dropped on
                        // purpose to keep the idle-buffer-empty invariant.
                        tracing::debug!(
                            n = event.value.len(),
                            "dropping Tracing.dataCollected events — tracing not active"
                        );
                    }
                }
            }
        });

        let complete_task = tokio::spawn(async move {
            while let Some(event) = complete_events.next().await {
                if event.data_loss_occurred {
                    tracing::debug!("Tracing.tracingComplete reported data loss");
                }
                notify.notify_waiters();
            }
        });

        {
            let mut guard = session.write().await;
            guard.profiling_tasks.push(data_task);
            guard.profiling_tasks.push(complete_task);
        }

        Ok(())
    }

    /// Force-close the underlying Chrome process and abort all background
    /// tasks. Called by [`BrowserSessionManager::kill_session`] so the
    /// cleanup cascade is authoritative — Chrome dies even if other
    /// holders of the session `Arc` (e.g. a live `browser-view`
    /// WebSocket viewer) keep the `BrowserSession` itself from being
    /// dropped.
    ///
    /// Without this, `kill_session` would only remove the map entry; the
    /// `Arc` clones held by other components keep `BrowserSession` (and
    /// therefore `Browser` and the OS chromium process) alive until the
    /// last clone drops. Cascade then lies: cleanup completed but the
    /// process is still running.
    ///
    /// Falls back to `Browser::kill` when graceful close does not complete.
    async fn terminate(&mut self) -> Result<(), BrowserTerminationError> {
        self.snapshot.stop();
        if let Some(t) = &self.console_task {
            t.abort();
        }
        for t in &self.profiling_tasks {
            t.abort();
        }

        #[cfg(any(target_os = "linux", target_os = "macos"))]
        if let Some(group) = self.owned_group.as_mut() {
            let child = self.browser.get_mut_child().ok_or_else(|| {
                BrowserTerminationError::KillFailed(
                    "owned Chrome child missing before drain".into(),
                )
            })?;
            group
                .drain(child.as_mut_inner(), SESSION_INIT_TIMEOUT)
                .await
                .map_err(|error| {
                    BrowserTerminationError::KillFailed(format!(
                        "owned Chrome group drain failed: {error}"
                    ))
                })?;
            self.browser.wait().await.map_err(|error| {
                BrowserTerminationError::KillFailed(format!("owned Chrome reap failed: {error}"))
            })?;
            self.handler_task.abort();
            return Ok(());
        }
        match self.is_running() {
            Ok(false) => {
                self.handler_task.abort();
                return Ok(());
            }
            Ok(true) => {}
            Err(failure) => {
                tracing::debug!(%failure, "Chrome child status unavailable during termination; attempting close");
            }
        }

        let graceful = phoenix_time::timer::timeout(SESSION_INIT_TIMEOUT, async {
            self.browser
                .close()
                .await
                .map_err(|error| error.to_string())?;
            self.browser
                .wait()
                .await
                .map_err(|error| error.to_string())?;
            Ok::<(), String>(())
        })
        .await;

        if !matches!(graceful, Ok(Ok(()))) {
            match graceful {
                Ok(Err(error)) => {
                    tracing::debug!(%error, "browser graceful close failed; falling back to kill");
                }
                Err(_) => {
                    tracing::warn!("browser graceful close timed out; falling back to kill");
                }
                Ok(Ok(())) => unreachable!(),
            }
            match phoenix_time::timer::timeout(SESSION_INIT_TIMEOUT, self.browser.kill()).await {
                Ok(Some(Err(error))) => {
                    return Err(BrowserTerminationError::KillFailed(error.to_string()));
                }
                Err(_) => return Err(BrowserTerminationError::KillTimedOut),
                Ok(Some(Ok(())) | None) => {}
            }
        }

        self.handler_task.abort();
        Ok(())
    }
}

fn owned_child_is_running(child: &mut tokio::process::Child) -> Result<bool, BrowserError> {
    child
        .try_wait()
        .map(|status| status.is_none())
        .map_err(|failure| {
            BrowserError::OperationFailed(format!(
                "could not inspect owned Chrome child: {failure}"
            ))
        })
}

#[cfg(all(test, unix))]
mod child_status_tests {
    use super::owned_child_is_running;

    #[tokio::test]
    async fn owned_child_status_distinguishes_running_and_reaped_exit() {
        let mut child = tokio::process::Command::new("/bin/sh")
            .args(["-c", "cat >/dev/null"])
            .stdin(std::process::Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .expect("child");
        let input = child.stdin.take().expect("open input keeps child alive");
        assert!(owned_child_is_running(&mut child).unwrap());
        drop(input);
        child.wait().await.expect("child exit");
        assert!(!owned_child_is_running(&mut child).unwrap());
        assert!(!owned_child_is_running(&mut child).unwrap());
    }
}

/// RAII guard for browser session access
/// Updates `last_activity` timestamp on drop
pub struct BrowserSessionGuard<'a> {
    session: tokio::sync::RwLockWriteGuard<'a, BrowserSession>,
}

impl BrowserSessionGuard<'_> {
    #[must_use]
    pub fn page(&self) -> &Page {
        &self.session.page
    }

    pub fn page_mut(&mut self) -> &mut Page {
        &mut self.session.page
    }

    #[must_use]
    pub fn console_logs(&self) -> &Arc<StdMutex<VecDeque<ConsoleEntry>>> {
        &self.session.console_logs
    }
}

impl Drop for BrowserSessionGuard<'_> {
    fn drop(&mut self) {
        self.session.last_activity = Instant::now();
    }
}

/// Best-effort tear-down of the browser session belonging to `work_scope`,
/// mirroring the tmux registry's `cascade_tmux_on_delete` so
/// archive / abandon / mark-merged / delete drop the Chrome process the same
/// way they drop bash and tmux (REQ-BROWSER-WS-003).
///
/// `inheritor_scope`: the resolved `ResourceScopeKey` of the continuation, if any.
/// Preservation is scope equality — when the inheritor resolves to the
/// *same* scope, the Chrome window is still in use and we skip the kill.
/// Different-scope or no inheritor falls through to teardown. The
/// equality rule uses opaque persisted resource identity.
///
/// REQ-BROWSER-WS-003, REQ-BROWSER-WS-002.
///
/// # Errors
/// Returns [`BrowserError`] when an authoritative browser teardown does not
/// confirm process termination.
pub async fn cascade_browser_on_delete(
    manager: &Arc<BrowserSessionManager>,
    work_scope: &ResourceScopeKey,
    actor: &EffectiveResourceAccess,
    inheritor_scope: Option<&ResourceScopeKey>,
) -> Result<(), BrowserError> {
    if inheritor_scope == Some(work_scope) {
        if actor.authority() == ResourceAuthority::Restricted {
            manager.kill_session_for_actor(work_scope, actor).await?;
        }
        return Ok(());
    }
    manager.kill_session(work_scope).await
}

/// Lifecycle event published by [`BrowserSessionManager`] when a session is
/// created or destroyed. The runtime bridges these into per-conversation SSE
/// streams so the UI can show "browser session live" state without inferring
/// it from message history.
///
/// Carries the `ResourceScopeKey` rather than a single `conversation_id` because a
/// `Worktree`-scoped session may be shared across continuation members; the
/// bridge fans out to every live runtime handle whose conversation resolves
/// to this scope (REQ-BROWSER-WS-002).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BrowserSessionAudience {
    Scope,
    Conversation(String),
}

impl BrowserSessionAudience {
    #[must_use]
    pub fn matches_actor(&self, actor: &EffectiveResourceAccess) -> bool {
        match self {
            Self::Scope => actor.authority() == ResourceAuthority::Work,
            Self::Conversation(target) => target == actor.conversation_id(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BrowserSessionLifecycleKind {
    Active,
    TeardownPending,
    TeardownRetryPending,
    Inactive,
    TeardownFailed,
}

impl BrowserSessionLifecycleKind {
    #[must_use]
    pub const fn viewer_active(self) -> bool {
        matches!(self, Self::Active | Self::TeardownPending)
    }
}

#[derive(Debug, Clone)]
pub struct BrowserSessionLifecycleEvent {
    pub work_scope: ResourceScopeKey,
    pub audience: BrowserSessionAudience,
    pub kind: BrowserSessionLifecycleKind,
}

/// Sink the manager publishes lifecycle events into. A bounded `mpsc` keeps
/// the manager decoupled from any per-conversation routing (the runtime owns
/// that). `None` for tests / contexts that don't care about lifecycle.
pub type BrowserSessionLifecycleSink =
    tokio::sync::mpsc::UnboundedSender<BrowserSessionLifecycleEvent>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BrowserInventoryState {
    Live,
    TeardownPending,
    TeardownFailed,
}

#[derive(Clone, Copy, Debug)]
pub struct BrowserInventoryMetadata {
    pub state: BrowserInventoryState,
    pub idle: Option<Duration>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BrowserCleanupIdentifiers {
    pub chrome_pid: Option<u32>,
    pub profile_path: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BrowserRetirementGeneration(u64);

impl BrowserRetirementGeneration {
    #[must_use]
    pub fn get(self) -> u64 {
        self.0
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BrowserSessionInstanceIdentity {
    pub session_key: String,
    pub audience: BrowserSessionAudience,
    pub chrome_pid: Option<u32>,
    durable: BrowserLaunchIdentity,
    slot_addr: usize,
    user_data_key: String,
}

impl BrowserSessionInstanceIdentity {
    #[must_use]
    pub fn stable_identity(&self) -> String {
        format!(
            "session:{}:audience:{:?}:{}:profile:{}",
            self.session_key,
            self.audience,
            self.durable.stable_identity(),
            self.user_data_key
        )
    }

    #[must_use]
    pub fn process_identity(&self) -> Option<ProcessIdentity> {
        self.durable.chrome_process
    }

    #[must_use]
    pub fn matches_session(&self, session: &Arc<RwLock<BrowserSession>>) -> bool {
        session
            .try_read()
            .is_ok_and(|guard| guard.launch_identity.launch_uuid == self.durable.launch_uuid)
    }
}

type BrowserRetirementSession = (String, Arc<LaunchSlot>, String, BrowserSessionAudience);
type BrowserActorRetirementSession = (Arc<LaunchSlot>, String, BrowserSessionAudience);

#[derive(Clone)]
struct CapturedLaunchSlot(Arc<LaunchSlot>);

impl std::fmt::Debug for CapturedLaunchSlot {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("CapturedLaunchSlot")
            .field(&(Arc::as_ptr(&self.0) as usize))
            .finish()
    }
}
impl PartialEq for CapturedLaunchSlot {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}
impl Eq for CapturedLaunchSlot {}

#[derive(Debug, PartialEq, Eq)]
struct CapturedRetirementInstance {
    identity: BrowserSessionInstanceIdentity,
    slot: CapturedLaunchSlot,
}

// Private capture is the authority seal. Public permit fields are reporting
// projections only; changing them must never redirect cleanup or rollback.
#[derive(Debug, PartialEq, Eq)]
struct BrowserRetirementOriginalIdentity {
    issuer: uuid::Uuid,
    work_scope: ResourceScopeKey,
    actor_session_key: Option<String>,
    instances: Vec<BrowserSessionInstanceIdentity>,
    captured_slots: Vec<CapturedRetirementInstance>,
    generation: BrowserRetirementGeneration,
    had_entries: bool,
    deadline: phoenix_time::timer::Instant,
}

#[must_use = "retirement remains fenced until exact completion or explicit rollback"]
#[derive(Debug, PartialEq, Eq)]
pub struct BrowserRetirementPermit {
    pub work_scope: ResourceScopeKey,
    pub actor_session_key: Option<String>,
    pub instances: Vec<BrowserSessionInstanceIdentity>,
    generation: BrowserRetirementGeneration,
    had_entries: bool,
    original: BrowserRetirementOriginalIdentity,
}

impl BrowserRetirementPermit {
    #[must_use]
    pub fn deadline(&self) -> phoenix_time::timer::Instant {
        self.original.deadline
    }
}

impl BrowserRetirementPermit {
    fn projections_match_original(&self) -> bool {
        self.work_scope == self.original.work_scope
            && self.actor_session_key == self.original.actor_session_key
            && self.instances == self.original.instances
            && self.generation == self.original.generation
            && self.had_entries == self.original.had_entries
    }
}

impl BrowserRetirementPermit {
    #[must_use]
    pub fn generation(&self) -> BrowserRetirementGeneration {
        self.generation
    }
}

/// Caller-owned lifetime guard for retirement work. This is only a keepalive:
/// it grants no source, launch, process, or profile cleanup authority.
#[derive(Clone)]
pub struct BrowserRetirementCustody(Arc<dyn Send + Sync + 'static>);

impl BrowserRetirementCustody {
    #[must_use]
    pub fn new<T: Send + Sync + 'static>(payload: Arc<T>) -> Self {
        Self(payload)
    }

    fn no_op() -> Self {
        Self::new(Arc::new(()))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BrowserRetirementOutcome {
    Retired,
    AbsenceVerified,
    Residual { reason: String },
}

/// Predicate answering "does this `ResourceScopeKey` still own a live (non-terminal)
/// conversation?". Injected by the runtime after construction (the manager is
/// built inside `RuntimeManager::new`, before the runtime `Arc` exists, so the
/// hook cannot be a constructor argument). Async because the only authoritative
/// answer requires resolving live runtime handles against the conversation
/// store — the same enumeration the work-scope / browser lifecycle bridges use.
///
/// When unset, idle cleanup reaps purely on `last_activity` age (the historical
/// behavior), so tool-level tests and any caller that never wires a runtime are
/// unaffected.
pub type ScopeLivenessHook = Arc<
    dyn Fn(ResourceScopeKey, Option<String>) -> futures::future::BoxFuture<'static, bool>
        + Send
        + Sync,
>;

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
enum BrowserRetirementFenceKey {
    Scope(ResourceScopeKey),
    Session(String),
}

#[derive(Debug, Clone, Copy, Default)]
struct ScopeRetirementState {
    generation: u64,
    fenced: bool,
}

#[derive(Default)]
struct BrowserSessionRegistryState {
    sessions: HashMap<String, ScopedSession>,
    retirements: HashMap<BrowserRetirementFenceKey, ScopeRetirementState>,
}

/// Map entry: the `ResourceScopeKey` (carried for idle-cleanup lifecycle emission)
/// plus the live session arc.
struct KillAttempt {
    done: Notify,
    progress: std::sync::Mutex<KillAttemptProgress>,
}

#[derive(Default)]
struct KillAttemptProgress {
    result: Option<Result<(), String>>,
    custody: Option<Arc<CustodyGroup>>,
    live_custody: std::sync::Weak<CustodyGroup>,
}

#[derive(Default)]
struct CustodyGroup {
    payloads: std::sync::Mutex<Vec<BrowserRetirementCustody>>,
}

impl CustodyGroup {
    fn retain(&self, custody: BrowserRetirementCustody) {
        self.payloads
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(custody);
    }
}

// Owned by the spawned task itself, not by a caller awaiting its JoinHandle.
// A cancelled or panicking task must settle joiners even if its first caller vanished.
struct KillTaskCompletion {
    attempt: Arc<KillAttempt>,
    teardown_failed: Arc<AtomicBool>,
    scope: ResourceScopeKey,
    audience: BrowserSessionAudience,
    sink: Option<BrowserSessionLifecycleSink>,
}

impl Drop for KillTaskCompletion {
    fn drop(&mut self) {
        if self.attempt.result().is_some() {
            return;
        }
        self.teardown_failed.store(true, Ordering::SeqCst);
        if let Some(sink) = &self.sink {
            if let Err(error) = sink.send(BrowserSessionLifecycleEvent {
                work_scope: self.scope.clone(),
                audience: self.audience.clone(),
                kind: BrowserSessionLifecycleKind::TeardownFailed,
            }) {
                tracing::debug!(%error, "browser lifecycle sink closed");
            }
        }
        self.attempt
            .complete(Err("browser kill task cancelled or panicked".into()));
    }
}

impl KillAttempt {
    fn new() -> Arc<Self> {
        let custody = Arc::new(CustodyGroup::default());
        Arc::new(Self {
            done: Notify::new(),
            progress: std::sync::Mutex::new(KillAttemptProgress {
                live_custody: Arc::downgrade(&custody),
                custody: Some(custody),
                ..KillAttemptProgress::default()
            }),
        })
    }

    fn complete(&self, result: Result<(), String>) -> bool {
        let mut progress = self
            .progress
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if progress.result.is_some() {
            return false;
        }
        progress.result = Some(result);
        let custody = progress.custody.take();
        drop(progress);
        self.done.notify_waiters();
        drop(custody);
        true
    }

    fn custody_group(&self) -> Arc<CustodyGroup> {
        self.progress
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .custody
            .as_ref()
            .expect("new kill attempt has custody until completion")
            .clone()
    }

    fn join_group(&self) -> Option<Arc<CustodyGroup>> {
        let progress = self
            .progress
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        progress.live_custody.upgrade()
    }

    #[cfg(test)]
    fn retain_until_complete(&self, custody: BrowserRetirementCustody) {
        if let Some(group) = self.join_group() {
            group.retain(custody);
        }
        // On an already completed attempt, custody is released outside all locks.
    }

    fn result(&self) -> Option<Result<(), String>> {
        self.progress
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .result
            .clone()
    }
}

struct ScopedSession {
    scope: ResourceScopeKey,
    creator_conversation_id: String,
    authority: ResourceAuthority,
    session: Arc<LaunchSlot>,
    user_data_key: String,
    destination_retirement_generation: u64,
    current_kill: Arc<StdMutex<Option<Arc<KillAttempt>>>>,
    teardown_failed: Arc<AtomicBool>,
}

impl ScopedSession {
    fn audience(&self) -> BrowserSessionAudience {
        match self.authority {
            ResourceAuthority::Work => BrowserSessionAudience::Scope,
            ResourceAuthority::Restricted => {
                BrowserSessionAudience::Conversation(self.creator_conversation_id.clone())
            }
        }
    }
}

enum KillSessionOutcome {
    Absent,
    Started {
        key: String,
        handle: JoinHandle<Result<(), BrowserError>>,
        attempt: Arc<KillAttempt>,
    },
    AlreadyRequested {
        attempt: Arc<KillAttempt>,
    },
}

fn session_key(work_scope: &ResourceScopeKey, actor: &EffectiveResourceAccess) -> String {
    actor.restricted_private_key().map_or_else(
        || work_scope.stable_key(),
        |private_key| format!("{}:restricted:{private_key}", work_scope.stable_key()),
    )
}

#[cfg(test)]
#[derive(Debug)]
struct ReopenPermitTestHook {
    entered: Arc<tokio::sync::Notify>,
    release: Arc<tokio::sync::Notify>,
}

pub struct BrowserRetainedLaunch {
    pub reason: String,
    pub browser_lifetime: String,
    pub profile_path: PathBuf,
}

pub enum BrowserSessionLookup {
    Absent,
    Ready(Arc<RwLock<BrowserSession>>),
    Retained(BrowserRetainedLaunch),
}

struct PreparedExistingAttempt {
    attempt: Arc<KillAttempt>,
    custody_group: Arc<CustodyGroup>,
}

enum PreparedRetirementSelection {
    Existing(PreparedExistingAttempt),
    New {
        gate: tokio::sync::OwnedMutexGuard<()>,
        launch: launch_slot::PreparedLaunchGuards,
    },
}

#[must_use = "prepared browser retirement retains physical exclusion until consumed or dropped"]
pub struct BrowserPreparedRetirement {
    manager: Arc<BrowserSessionManager>,
    identity: BrowserSessionInstanceIdentity,
    slot: CapturedLaunchSlot,
    scope: ResourceScopeKey,
    current_kill: Arc<StdMutex<Option<Arc<KillAttempt>>>>,
    teardown_failed: Arc<AtomicBool>,
    audience: BrowserSessionAudience,
    deadline: phoenix_time::timer::Instant,
    selection: PreparedRetirementSelection,
}

impl std::fmt::Debug for BrowserPreparedRetirement {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BrowserPreparedRetirement")
            .field("identity", &self.identity)
            .field("deadline", &self.deadline)
            .finish_non_exhaustive()
    }
}

impl BrowserPreparedRetirement {
    /// Consume the admission-time locks and retire exactly the captured slot.
    pub async fn execute(self, custody: BrowserRetirementCustody) -> BrowserRetirementOutcome {
        let (gate, guards) = match self.selection {
            PreparedRetirementSelection::Existing(existing) => {
                existing.custody_group.retain(custody);
                return match phoenix_time::timer::timeout_at(
                    self.deadline,
                    self.manager.wait_for_kill_completion(existing.attempt),
                )
                .await
                {
                    Ok(Ok(())) => BrowserRetirementOutcome::Retired,
                    Ok(Err(error)) => BrowserRetirementOutcome::Residual {
                        reason: error.to_string(),
                    },
                    Err(_) => BrowserRetirementOutcome::Residual {
                        reason: "browser retirement deadline elapsed while joining attempt".into(),
                    },
                };
            }
            PreparedRetirementSelection::New { gate, launch } => (gate, launch),
        };
        if phoenix_time::timer::Instant::now() >= self.deadline {
            drop((gate, guards));
            return BrowserRetirementOutcome::Residual {
                reason: "browser retirement deadline elapsed".into(),
            };
        }
        let scope = self.scope.clone();
        let slot = self.slot.0.clone();
        let attempt = {
            let mut current = self
                .current_kill
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let attempt = KillAttempt::new();
            *current = Some(attempt.clone());
            attempt
        };
        let teardown_failed = self.teardown_failed.clone();
        let audience = self.audience.clone();
        self.manager.emit_lifecycle(
            &scope,
            audience.clone(),
            BrowserSessionLifecycleKind::TeardownPending,
        );
        let group = attempt.custody_group();
        group.retain(custody);
        group.retain(BrowserRetirementCustody::new(Arc::new(gate)));
        let manager = self.manager.clone();
        let key = self.identity.session_key.clone();
        let attempt_task = attempt.clone();
        let completion = KillTaskCompletion {
            attempt: attempt_task.clone(),
            teardown_failed,
            scope: scope.clone(),
            audience: audience.clone(),
            sink: manager.lifecycle_sink.clone(),
        };
        let task = tokio::spawn(async move {
            let _completion = completion;
            let task_custody = BrowserRetirementCustody::new(group.clone());
            if let Err(error) = slot
                .stop_and_delete_prepared(guards.state, guards.ready_session, task_custody)
                .await
            {
                manager
                    .complete_kill_failure(&key, &attempt_task, error.to_string())
                    .await;
                return Err(error);
            }
            if let Some(entry) = manager.remove_session_if_current(&key, &slot).await {
                let removed_scope = entry.scope.clone();
                let removed_audience = entry.audience();
                drop(entry);
                manager.emit_lifecycle(
                    &removed_scope,
                    removed_audience,
                    BrowserSessionLifecycleKind::Inactive,
                );
            }
            attempt_task.complete(Ok(()));
            Ok::<(), BrowserError>(())
        });
        match phoenix_time::timer::timeout_at(self.deadline, task).await {
            Ok(Ok(Ok(()))) => BrowserRetirementOutcome::Retired,
            Ok(Ok(Err(error))) => BrowserRetirementOutcome::Residual {
                reason: error.to_string(),
            },
            Ok(Err(error)) => BrowserRetirementOutcome::Residual {
                reason: format!("browser kill task failed: {error}"),
            },
            Err(_) => BrowserRetirementOutcome::Residual {
                reason: "browser retirement deadline elapsed while awaiting cleanup".into(),
            },
        }
    }
}

/// Global manager for all browser launch reservations and ready sessions.
pub struct BrowserSessionManager {
    /// Keyed by browser session identity, with per-scope / per-actor retirement
    /// fences in the same lock so exact retirement can close admission without a
    /// check-then-insert race.
    state: Arc<RwLock<BrowserSessionRegistryState>>,
    retirement_issuer: uuid::Uuid,
    /// Optional lifecycle event sink. Populated by [`RuntimeManager::new`]
    /// so session create/destroy edges flow into per-conversation SSE
    /// streams. Stays `None` for tool-level tests.
    lifecycle_sink: Option<BrowserSessionLifecycleSink>,
    /// Set-once predicate gating idle reaping on `ResourceScopeKey` liveness. The
    /// runtime installs it via [`Self::set_scope_liveness_hook`] when it wires
    /// the lifecycle bridges. Unset (the test/default case) means idle cleanup
    /// reaps on age alone.
    scope_liveness_hook: std::sync::OnceLock<ScopeLivenessHook>,
    shutting_down: AtomicBool,
    #[cfg(test)]
    reopen_permit_test_hook: Option<Arc<ReopenPermitTestHook>>,
    tmp_root: PathBuf,
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    launch_records: Arc<crate::launch_records::LaunchRecords>,
    profile_policy: ProfilePolicy,
    #[cfg(test)]
    launch_fault: Option<Arc<launch_slot::tests::LaunchFault>>,
}

impl BrowserSessionManager {
    /// Create a new session manager and start cleanup task
    #[must_use]
    pub fn new() -> Arc<Self> {
        Self::with_lifecycle_sink(None)
    }

    /// Construct a manager that publishes session-create / session-destroy
    /// edges into `sink`. The runtime wires this to a bridge task that
    /// resolves `conversation_id` to the matching `SseBroadcaster` and
    /// emits `SseEvent::BrowserSessionState`.
    #[must_use]
    pub fn with_lifecycle_sink(sink: Option<BrowserSessionLifecycleSink>) -> Arc<Self> {
        Self::with_lifecycle_sink_and_runtime_env(sink, &default_environment())
    }

    /// Construct a manager whose Chrome profiles use this process's resolved
    /// Phoenix scratch root.
    #[must_use]
    pub fn with_lifecycle_sink_and_runtime_env(
        sink: Option<BrowserSessionLifecycleSink>,
        runtime_env: &PhoenixRuntimeEnvironment,
    ) -> Arc<Self> {
        Self::with_profile_policy(sink, runtime_env, ProfilePolicy::StableScope)
    }

    /// Construct the standalone CLI manager with fresh profiles after proven retirement.
    #[must_use]
    pub fn for_cli(runtime_env: &PhoenixRuntimeEnvironment) -> Arc<Self> {
        Self::with_profile_policy(None, runtime_env, ProfilePolicy::CliTransient)
    }

    fn with_profile_policy(
        sink: Option<BrowserSessionLifecycleSink>,
        runtime_env: &PhoenixRuntimeEnvironment,
        profile_policy: ProfilePolicy,
    ) -> Arc<Self> {
        let manager = Arc::new(Self {
            state: Arc::new(RwLock::new(BrowserSessionRegistryState::default())),
            retirement_issuer: uuid::Uuid::new_v4(),
            lifecycle_sink: sink,
            scope_liveness_hook: std::sync::OnceLock::new(),
            shutting_down: AtomicBool::new(false),
            #[cfg(test)]
            reopen_permit_test_hook: None,
            tmp_root: runtime_env.tmp_root().to_path_buf(),
            #[cfg(any(target_os = "linux", target_os = "macos"))]
            launch_records: Arc::new(crate::launch_records::LaunchRecords::new(runtime_env)),
            profile_policy,
            #[cfg(test)]
            launch_fault: None,
        });

        // Start background cleanup task with weak reference to avoid reference cycle
        let manager_weak = Arc::downgrade(&manager);
        tokio::spawn(async move {
            loop {
                phoenix_time::timer::sleep(CLEANUP_INTERVAL).await;
                // Try to upgrade weak reference - if manager is dropped, exit loop
                if let Some(manager) = manager_weak.upgrade() {
                    manager.cleanup_idle_sessions().await;
                } else {
                    tracing::debug!("BrowserSessionManager dropped, cleanup task exiting");
                    break;
                }
            }
        });

        manager
    }

    fn reserve_launch_slot(&self, key: &str) -> Arc<LaunchSlot> {
        LaunchSlot::reserve(
            &self.tmp_root,
            key,
            self.profile_policy,
            #[cfg(any(target_os = "linux", target_os = "macos"))]
            self.launch_records.clone(),
        )
    }

    /// End Chromes and remove profiles left by a dead Phoenix process that used
    /// the same scratch root. Launches whose owner cannot be proven dead are
    /// left alone (REQ-BROWSER-001).
    ///
    /// Returns at once. Launches wait, for a bounded time, for the sweep.
    pub fn start_reclaiming_abandoned_launches(&self) {
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        self.launch_records.start_sweep();
    }

    /// Promote a restricted actor's existing session to the shared `WorkScope` key.
    ///
    /// Returns `true` when a live entry moved. If the destination is already
    /// occupied, the restricted entry is left unchanged.
    pub async fn promote_actor_to_work_scope(
        &self,
        work_scope: &ResourceScopeKey,
        actor_conversation_id: &str,
    ) -> bool {
        let restricted =
            EffectiveResourceAccess::new(actor_conversation_id, ResourceAuthority::Restricted);
        let work = EffectiveResourceAccess::new(actor_conversation_id, ResourceAuthority::Work);
        let old_key = session_key(work_scope, &restricted);
        let new_key = work_scope.stable_key();
        let mut state = self.state.write().await;
        if Self::scope_is_fenced(&state, work_scope).is_some()
            || Self::actor_is_fenced(&state, work_scope, &restricted).is_some()
            || Self::actor_is_fenced(&state, work_scope, &work).is_some()
        {
            return false;
        }
        if state.sessions.contains_key(&new_key) {
            return false;
        }
        let Some(entry) = state.sessions.get(&old_key) else {
            return false;
        };
        if entry.session.ready().is_none()
            || !Self::destination_generation_is_current(
                &state,
                &new_key,
                entry.destination_retirement_generation,
            )
        {
            return false;
        }
        if entry
            .current_kill
            .lock()
            .is_ok_and(|current| current.is_some())
        {
            return false;
        }
        let Some(mut entry) = state.sessions.remove(&old_key) else {
            return false;
        };
        entry.authority = ResourceAuthority::Work;
        state.sessions.insert(new_key, entry);
        true
    }

    /// Revert a prior actor-to-WorkScope promotion when the caller cannot
    /// complete the authority transition.
    pub async fn demote_work_scope_to_actor(
        &self,
        work_scope: &ResourceScopeKey,
        actor_conversation_id: &str,
    ) -> bool {
        let restricted =
            EffectiveResourceAccess::new(actor_conversation_id, ResourceAuthority::Restricted);
        let old_key = work_scope.stable_key();
        let new_key = session_key(work_scope, &restricted);
        let mut state = self.state.write().await;
        if Self::scope_is_fenced(&state, work_scope).is_some()
            || Self::actor_is_fenced(&state, work_scope, &restricted).is_some()
            || state
                .retirements
                .get(&BrowserRetirementFenceKey::Session(old_key.clone()))
                .is_some_and(|retirement| retirement.fenced)
            || state.sessions.get(&old_key).is_some_and(|entry| {
                entry.session.ready().is_none()
                    || !entry
                        .current_kill
                        .lock()
                        .is_ok_and(|attempt| attempt.is_none())
            })
        {
            return false;
        }
        if state.sessions.contains_key(&new_key) {
            return false;
        }
        let Some(mut entry) = state.sessions.remove(&old_key) else {
            return false;
        };
        entry.authority = ResourceAuthority::Restricted;
        state.sessions.insert(new_key, entry);
        true
    }

    /// Install the predicate that gates idle reaping on `ResourceScopeKey` liveness.
    ///
    /// Set-once: a second call is a no-op (returns the supplied hook unused via
    /// the `OnceLock` semantics — the first writer wins). The runtime calls
    /// this exactly once, alongside starting the lifecycle bridges, with a
    /// `Weak`-backed closure so the predicate does not keep the runtime alive.
    pub fn set_scope_liveness_hook(&self, hook: ScopeLivenessHook) {
        if self.scope_liveness_hook.set(hook).is_err() {
            tracing::debug!("scope liveness hook already set; ignoring duplicate install");
        }
    }

    /// Whether a live session currently exists for `work_scope`.
    /// The `HashMap` is the single source of truth for session liveness —
    /// callers must not maintain a parallel bool.
    pub async fn is_active(&self, work_scope: &ResourceScopeKey) -> bool {
        self.state
            .read()
            .await
            .sessions
            .values()
            .any(|entry| entry.scope == *work_scope)
    }

    pub async fn is_active_for_actor(
        &self,
        work_scope: &ResourceScopeKey,
        actor: &EffectiveResourceAccess,
    ) -> bool {
        self.state
            .read()
            .await
            .sessions
            .get(&session_key(work_scope, actor))
            .is_some_and(|entry| !entry.teardown_failed.load(Ordering::SeqCst))
    }

    /// Publish a lifecycle edge if a sink is wired. Best-effort: dropped
    /// receivers / closed channels are logged at `debug` (capability gap)
    /// and do not affect session correctness.
    fn emit_lifecycle_to(
        sink: Option<&BrowserSessionLifecycleSink>,
        work_scope: &ResourceScopeKey,
        audience: BrowserSessionAudience,
        kind: BrowserSessionLifecycleKind,
    ) {
        let Some(sink) = sink else {
            return;
        };
        let event = BrowserSessionLifecycleEvent {
            work_scope: work_scope.clone(),
            audience,
            kind,
        };
        if let Err(e) = sink.send(event) {
            tracing::debug!(
                work_scope = %work_scope,
                ?kind,
                error = %e,
                "dropping browser session lifecycle event — sink closed"
            );
        }
    }

    fn emit_lifecycle(
        &self,
        work_scope: &ResourceScopeKey,
        audience: BrowserSessionAudience,
        kind: BrowserSessionLifecycleKind,
    ) {
        Self::emit_lifecycle_to(self.lifecycle_sink.as_ref(), work_scope, audience, kind);
    }

    fn scope_retirement_fence_key(work_scope: &ResourceScopeKey) -> BrowserRetirementFenceKey {
        BrowserRetirementFenceKey::Scope(work_scope.clone())
    }

    fn actor_retirement_fence_key(
        work_scope: &ResourceScopeKey,
        actor: &EffectiveResourceAccess,
    ) -> BrowserRetirementFenceKey {
        BrowserRetirementFenceKey::Session(session_key(work_scope, actor))
    }

    fn scope_is_fenced(
        state: &BrowserSessionRegistryState,
        work_scope: &ResourceScopeKey,
    ) -> Option<BrowserRetirementGeneration> {
        state
            .retirements
            .get(&Self::scope_retirement_fence_key(work_scope))
            .filter(|retirement| retirement.fenced)
            .map(|retirement| BrowserRetirementGeneration(retirement.generation))
    }

    fn actor_is_fenced(
        state: &BrowserSessionRegistryState,
        work_scope: &ResourceScopeKey,
        actor: &EffectiveResourceAccess,
    ) -> Option<BrowserRetirementGeneration> {
        state
            .retirements
            .get(&Self::actor_retirement_fence_key(work_scope, actor))
            .filter(|retirement| retirement.fenced)
            .map(|retirement| BrowserRetirementGeneration(retirement.generation))
    }

    fn mark_retirement_fenced(
        state: &mut BrowserSessionRegistryState,
        key: BrowserRetirementFenceKey,
    ) -> BrowserRetirementGeneration {
        let retirement = state.retirements.entry(key).or_default();
        retirement.generation = retirement.generation.wrapping_add(1);
        retirement.fenced = true;
        BrowserRetirementGeneration(retirement.generation)
    }

    fn retirement_generation(
        state: &BrowserSessionRegistryState,
        key: &BrowserRetirementFenceKey,
    ) -> u64 {
        state
            .retirements
            .get(key)
            .map_or(0, |retirement| retirement.generation)
    }

    fn destination_generation_is_current(
        state: &BrowserSessionRegistryState,
        destination_key: &str,
        observed_generation: u64,
    ) -> bool {
        observed_generation
            == Self::retirement_generation(
                state,
                &BrowserRetirementFenceKey::Session(destination_key.to_string()),
            )
    }

    fn destination_generation(
        state: &BrowserSessionRegistryState,
        work_scope: &ResourceScopeKey,
    ) -> u64 {
        Self::retirement_generation(
            state,
            &BrowserRetirementFenceKey::Session(work_scope.stable_key()),
        )
    }

    fn reopen_retirement(state: &mut BrowserSessionRegistryState, key: &BrowserRetirementFenceKey) {
        if let Some(retirement) = state.retirements.get_mut(key) {
            retirement.fenced = false;
        }
    }

    fn permit_fence_key(permit: &BrowserRetirementPermit) -> BrowserRetirementFenceKey {
        permit.original.actor_session_key.as_ref().map_or_else(
            || BrowserRetirementFenceKey::Scope(permit.original.work_scope.clone()),
            |key| BrowserRetirementFenceKey::Session(key.clone()),
        )
    }

    fn permit_is_authentic(&self, permit: &BrowserRetirementPermit) -> bool {
        self.retirement_issuer == permit.original.issuer && permit.projections_match_original()
    }

    fn invalid_permit_outcome() -> BrowserRetirementOutcome {
        BrowserRetirementOutcome::Residual {
            reason: "browser retirement permit issuer or identity projection is invalid"
                .to_string(),
        }
    }

    fn current_entry_metadata_matches_identity(
        entry: &ScopedSession,
        key: &str,
        scope: &ResourceScopeKey,
        expected: &BrowserSessionInstanceIdentity,
    ) -> bool {
        entry.scope == *scope
            && entry.user_data_key == expected.user_data_key
            && expected.session_key == key
            && expected.audience == entry.audience()
            && expected.slot_addr == Arc::as_ptr(&entry.session) as usize
    }

    fn current_entry_matches_identity(
        entry: &ScopedSession,
        expected: &BrowserSessionInstanceIdentity,
    ) -> bool {
        entry.user_data_key == expected.user_data_key
            && expected.slot_addr == Arc::as_ptr(&entry.session) as usize
            && entry.session.identity.launch_uuid == expected.durable.launch_uuid
    }

    #[cfg(test)]
    async fn is_retirement_fenced(&self, work_scope: &ResourceScopeKey) -> bool {
        self.state
            .read()
            .await
            .retirements
            .get(&Self::scope_retirement_fence_key(work_scope))
            .is_some_and(|retirement| retirement.fenced)
    }

    #[cfg(test)]
    async fn is_retirement_fenced_for_actor(
        &self,
        work_scope: &ResourceScopeKey,
        actor: &EffectiveResourceAccess,
    ) -> bool {
        self.state
            .read()
            .await
            .retirements
            .get(&Self::actor_retirement_fence_key(work_scope, actor))
            .is_some_and(|retirement| retirement.fenced)
    }

    async fn complete_kill_failure(&self, key: &str, attempt: &Arc<KillAttempt>, error: String) {
        let lifecycle = {
            let state = self.state.read().await;
            state.sessions.get(key).and_then(|entry| {
                let is_current = entry
                    .current_kill
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .as_ref()
                    .is_some_and(|current| Arc::ptr_eq(current, attempt));
                if !is_current || attempt.result().is_some() {
                    return None;
                }
                entry.teardown_failed.store(true, Ordering::SeqCst);
                Some((entry.scope.clone(), entry.audience()))
            })
        };
        if let Some((scope, audience)) = lifecycle {
            self.emit_lifecycle(
                &scope,
                audience,
                BrowserSessionLifecycleKind::TeardownFailed,
            );
        }
        attempt.complete(Err(error));
    }

    async fn wait_for_kill_completion(
        &self,
        attempt: Arc<KillAttempt>,
    ) -> Result<(), BrowserError> {
        loop {
            let notified = attempt.done.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            if let Some(result) = attempt.result() {
                return result.map_err(BrowserError::OperationFailed);
            }
            notified.await;
        }
    }

    /// Actor-authorized session access. A restricted actor cannot attach to a
    /// Work session merely because it shares the scope. Work actors retain the
    /// one-session-per-scope semantics and may control either authority kind.
    /// # Errors
    /// Returns [`BrowserError::AccessDenied`] when the actor cannot control an
    /// existing session, or a browser launch/initialization error when creating one.
    pub async fn get_session_for_actor(
        self: &Arc<Self>,
        work_scope: &ResourceScopeKey,
        actor: &EffectiveResourceAccess,
    ) -> Result<Arc<RwLock<BrowserSession>>, BrowserError> {
        if self.shutting_down.load(Ordering::SeqCst) {
            return Err(BrowserError::OperationFailed(
                "browser session manager is shutting down".to_string(),
            ));
        }
        self.get_session_with_creator(work_scope, actor).await
    }

    /// Resolve the broker for an exact registered session without locking the session.
    ///
    /// # Errors
    /// Rejects absent, retiring, or teardown-failed launches.
    pub async fn scenario_owner_for_session(
        &self,
        session: &Arc<RwLock<BrowserSession>>,
    ) -> Result<Arc<crate::scenario::ScenarioOwner>, String> {
        let state = self.state.read().await;
        self.ensure_accepting_sessions()
            .map_err(|error| error.to_string())?;
        let (key, entry) = state
            .sessions
            .iter()
            .find(|(_, entry)| {
                entry
                    .session
                    .ready()
                    .is_some_and(|registered| Arc::ptr_eq(&registered, session))
            })
            .ok_or_else(|| "Scenario requires a currently managed browser session".to_string())?;
        if Self::scope_is_fenced(&state, &entry.scope).is_some()
            || state
                .retirements
                .get(&BrowserRetirementFenceKey::Session(key.clone()))
                .is_some_and(|retirement| retirement.fenced)
            || entry.teardown_failed.load(Ordering::SeqCst)
            || entry
                .current_kill
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .as_ref()
                .is_some_and(|attempt| attempt.result().is_none())
        {
            return Err(
                "Scenario requires a live browser session; launch is retiring or teardown failed"
                    .into(),
            );
        }
        Ok(entry.session.scenario_owner())
    }

    /// Get a session for a `work_scope` (creates if needed).
    /// Returns Arc to the session - caller manages locking.
    ///
    /// Session identity starts with `ResourceScopeKey::stable_key()`.
    ///
    /// # Errors
    /// Returns [`BrowserError`] when Chrome cannot be launched for a
    /// not-yet-existing session.
    pub async fn get_session(
        self: &Arc<Self>,
        work_scope: &ResourceScopeKey,
    ) -> Result<Arc<RwLock<BrowserSession>>, BrowserError> {
        let system = EffectiveResourceAccess::new("browser-manager", ResourceAuthority::Work);
        self.get_session_with_creator(work_scope, &system).await
    }

    fn ensure_accepting_sessions(&self) -> Result<(), BrowserError> {
        if self.shutting_down.load(Ordering::SeqCst) {
            Err(BrowserError::OperationFailed(
                "browser session manager is shutting down".to_string(),
            ))
        } else {
            Ok(())
        }
    }

    async fn setup_session_listeners(session: Arc<RwLock<BrowserSession>>) {
        match init_phase(
            SessionInitPhase::ConsoleListener,
            SESSION_INIT_TIMEOUT,
            BrowserSession::setup_console_listener(session.clone()),
        )
        .await
        {
            Ok(Ok(())) => {}
            Ok(Err(error)) => tracing::warn!(%error, "Failed to set up console listener"),
            Err(error) => tracing::warn!(%error, "console listener setup timed out"),
        }
        match init_phase(
            SessionInitPhase::ProfilingListener,
            SESSION_INIT_TIMEOUT,
            BrowserSession::setup_profiling_listener(session),
        )
        .await
        {
            Ok(Ok(())) => {}
            Ok(Err(error)) => tracing::warn!(%error, "Failed to set up profiling listener"),
            Err(error) => tracing::warn!(%error, "profiling listener setup timed out"),
        }
    }

    async fn get_session_with_creator(
        self: &Arc<Self>,
        work_scope: &ResourceScopeKey,
        actor: &EffectiveResourceAccess,
    ) -> Result<Arc<RwLock<BrowserSession>>, BrowserError> {
        let key = session_key(work_scope, actor);
        let slot = loop {
            let mut state = self.state.write().await;
            self.ensure_accepting_sessions()?;
            if Self::scope_is_fenced(&state, work_scope).is_some()
                || Self::actor_is_fenced(&state, work_scope, actor).is_some()
            {
                return Err(BrowserError::RetirementFenced {
                    work_scope: work_scope.clone(),
                });
            }
            if let Some(entry) = state.sessions.get(&key) {
                if !actor.can_control(&entry.creator_conversation_id, entry.authority) {
                    return Err(BrowserError::AccessDenied);
                }
                if entry.teardown_failed.load(Ordering::SeqCst) {
                    return Err(BrowserError::OperationFailed(
                        "browser session teardown failed; retry cleanup before reuse".into(),
                    ));
                }
                let pending = entry
                    .current_kill
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .clone()
                    .filter(|attempt| attempt.result().is_none());
                if let Some(attempt) = pending {
                    drop(state);
                    self.wait_for_kill_completion(attempt).await?;
                    continue;
                }
                if let Some(ready_session) = entry.session.ready() {
                    let dead = ready_session
                        .try_write()
                        .is_ok_and(|mut guard| guard.is_dead());
                    if dead {
                        let dead_slot = entry.session.clone();
                        let entry_scope = entry.scope.clone();
                        tracing::warn!(
                            work_scope = %entry_scope,
                            "browser session is dead; tearing down before relaunch"
                        );
                        drop(state);
                        let manager = Arc::clone(self);
                        let retirement_key = key.clone();
                        tokio::spawn(async move {
                            manager
                                .retire_dead_session(retirement_key, entry_scope, dead_slot)
                                .await
                        })
                        .await
                        .map_err(|error| {
                            BrowserError::OperationFailed(format!(
                                "dead browser session teardown task failed: {error}"
                            ))
                        })??;
                        continue;
                    }
                }
                break entry.session.clone();
            }
            let slot = self.reserve_launch_slot(&key);
            let destination_retirement_generation =
                Self::destination_generation(&state, work_scope);
            state.sessions.insert(
                key.clone(),
                ScopedSession {
                    scope: work_scope.clone(),
                    creator_conversation_id: actor.conversation_id().to_owned(),
                    authority: actor.authority(),
                    session: slot.clone(),
                    user_data_key: key.clone(),
                    destination_retirement_generation,
                    current_kill: Arc::new(StdMutex::new(None)),
                    teardown_failed: Arc::new(AtomicBool::new(false)),
                },
            );
            #[cfg(test)]
            slot.inject(self.launch_fault.clone());
            slot.start(self.state.clone(), self.lifecycle_sink.clone());
            break slot;
        };
        let session = slot.wait_ready().await?;
        let state = self.state.read().await;
        if Self::scope_is_fenced(&state, work_scope).is_some()
            || Self::actor_is_fenced(&state, work_scope, actor).is_some()
            || !state.sessions.get(&key).is_some_and(|entry| {
                Arc::ptr_eq(&entry.session, &slot)
                    && !entry.teardown_failed.load(Ordering::SeqCst)
                    && entry.current_kill.lock().is_ok_and(|kill| kill.is_none())
            })
        {
            return Err(BrowserError::RetirementFenced {
                work_scope: work_scope.clone(),
            });
        }
        drop(state);
        Ok(session)
    }

    pub async fn cleanup_identifiers(
        &self,
        work_scope: &ResourceScopeKey,
    ) -> Vec<BrowserCleanupIdentifiers> {
        let sessions: Vec<_> = self
            .state
            .read()
            .await
            .sessions
            .values()
            .filter(|entry| entry.scope == *work_scope)
            .map(|entry| (entry.session.clone(), entry.user_data_key.clone()))
            .collect();
        let mut identifiers = Vec::with_capacity(sessions.len());
        for (session, _) in sessions {
            identifiers.push(BrowserCleanupIdentifiers {
                chrome_pid: session
                    .observed_identity()
                    .chrome_process
                    .map(|process| process.pid),
                profile_path: session.profile.to_string_lossy().into_owned(),
            });
        }
        identifiers
    }

    /// Return control-plane idle metadata without exposing the session for reuse.
    #[must_use]
    pub async fn inventory_metadata(
        &self,
        work_scope: &ResourceScopeKey,
    ) -> Option<BrowserInventoryMetadata> {
        let (session, state) = {
            let state = self.state.read().await;
            let entry = state
                .sessions
                .values()
                .find(|entry| entry.scope == *work_scope)?;
            let state = if entry
                .current_kill
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .as_ref()
                .is_some_and(|attempt| attempt.result().is_none())
            {
                BrowserInventoryState::TeardownPending
            } else if entry.teardown_failed.load(Ordering::SeqCst) {
                BrowserInventoryState::TeardownFailed
            } else {
                BrowserInventoryState::Live
            };
            (entry.session.clone(), state)
        };
        if state != BrowserInventoryState::Live {
            return Some(BrowserInventoryMetadata { state, idle: None });
        }
        let Some(session) = session.ready() else {
            return Some(BrowserInventoryMetadata {
                state: BrowserInventoryState::TeardownFailed,
                idle: None,
            });
        };
        let idle = session.read().await.last_activity.elapsed();
        Some(BrowserInventoryMetadata {
            state,
            idle: Some(idle),
        })
    }

    /// Return actor-authorized control-plane idle metadata without exposing the
    /// session for reuse.
    ///
    /// # Errors
    /// Returns [`BrowserError::AccessDenied`] when the actor cannot control the
    /// retained session.
    pub async fn inventory_metadata_for_actor(
        &self,
        work_scope: &ResourceScopeKey,
        actor: &EffectiveResourceAccess,
    ) -> Result<Option<BrowserInventoryMetadata>, BrowserError> {
        let (session, state) = {
            let state = self.state.read().await;
            let Some(entry) = state.sessions.get(&session_key(work_scope, actor)) else {
                return Ok(None);
            };
            if !actor.can_control(&entry.creator_conversation_id, entry.authority) {
                return Err(BrowserError::AccessDenied);
            }
            let state = if entry
                .current_kill
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .as_ref()
                .is_some_and(|attempt| attempt.result().is_none())
            {
                BrowserInventoryState::TeardownPending
            } else if entry.teardown_failed.load(Ordering::SeqCst) {
                BrowserInventoryState::TeardownFailed
            } else {
                BrowserInventoryState::Live
            };
            (entry.session.clone(), state)
        };
        if state != BrowserInventoryState::Live {
            return Ok(Some(BrowserInventoryMetadata { state, idle: None }));
        }
        let Some(session) = session.ready() else {
            return Ok(Some(BrowserInventoryMetadata {
                state: BrowserInventoryState::TeardownFailed,
                idle: None,
            }));
        };
        let idle = session.read().await.last_activity.elapsed();
        Ok(Some(BrowserInventoryMetadata {
            state,
            idle: Some(idle),
        }))
    }

    /// Return the actor's reusable browser session.
    ///
    /// # Errors
    /// Returns [`BrowserError::AccessDenied`] when an existing session belongs
    /// to an actor with stronger or different restricted authority, or
    /// [`BrowserError::OperationFailed`] when retained teardown failure makes
    /// the session unusable.
    pub async fn get_existing_for_actor(
        &self,
        work_scope: &ResourceScopeKey,
        actor: &EffectiveResourceAccess,
    ) -> Result<Option<Arc<RwLock<BrowserSession>>>, BrowserError> {
        let key = session_key(work_scope, actor);
        let state = self.state.read().await;
        if Self::scope_is_fenced(&state, work_scope).is_some()
            || Self::actor_is_fenced(&state, work_scope, actor).is_some()
        {
            return Err(BrowserError::RetirementFenced {
                work_scope: work_scope.clone(),
            });
        }
        let Some(entry) = state.sessions.get(&key) else {
            return Ok(None);
        };
        if !actor.can_control(&entry.creator_conversation_id, entry.authority) {
            return Err(BrowserError::AccessDenied);
        }
        if entry.teardown_failed.load(Ordering::SeqCst) {
            return Err(BrowserError::OperationFailed(
                "browser session teardown failed; retry cleanup before reuse".to_string(),
            ));
        }
        entry.session.ready().map(Some).ok_or_else(|| {
            BrowserError::OperationFailed(
                "browser initialization is retained; close before reuse".into(),
            )
        })
    }

    /// Inspect an existing reservation without creating another launch.
    pub async fn lookup_existing(&self, work_scope: &ResourceScopeKey) -> BrowserSessionLookup {
        let slot = self
            .state
            .read()
            .await
            .sessions
            .values()
            .find(|entry| entry.scope == *work_scope)
            .map(|entry| entry.session.clone());
        match slot {
            Some(slot) => slot.lookup().await,
            None => BrowserSessionLookup::Absent,
        }
    }

    /// Get the session for a `work_scope` **without creating one**.
    ///
    /// Used by the live-view WS endpoint, which deliberately must not spawn
    /// a chromium just because someone opened the panel — the panel reflects
    /// the agent's existing browser, not a new one.
    ///
    /// Logs at `debug` when the lookup misses so a "viewer opened but no
    /// session existed" silent failure becomes auditable (capability-gap
    /// logging per REQ-BROWSER-WS-004).
    pub async fn get_existing(
        &self,
        work_scope: &ResourceScopeKey,
    ) -> Option<Arc<RwLock<BrowserSession>>> {
        let state = self.state.read().await;
        let hit = state
            .sessions
            .values()
            .find(|entry| {
                entry.scope == *work_scope && !entry.teardown_failed.load(Ordering::SeqCst)
            })
            .and_then(|entry| entry.session.ready());
        if hit.is_none() {
            tracing::debug!(
                work_scope = %work_scope,
                "browser session lookup miss — no session for scope"
            );
        }
        hit
    }

    /// Prepare retirement of the exact browser instance captured by the permit.
    ///
    /// # Errors
    ///
    /// Returns an error if the permit is invalid, the deadline is extended or
    /// expires, the fence is stale, the captured session or durable launch
    /// identity changes, or a retirement attempt appears during preparation.
    pub async fn prepare_retirement_resource(
        self: &Arc<Self>,
        permit: &BrowserRetirementPermit,
        expected: &BrowserSessionInstanceIdentity,
        deadline: phoenix_time::timer::Instant,
    ) -> Result<BrowserPreparedRetirement, String> {
        if !self.permit_is_authentic(permit) || deadline > permit.original.deadline {
            return Err("browser retirement permit is invalid or deadline was extended".into());
        }
        let captured = permit
            .original
            .captured_slots
            .iter()
            .find(|capture| capture.identity == *expected)
            .ok_or_else(|| {
                "browser identity is not captured by this retirement permit".to_string()
            })?;
        let effective_deadline = deadline.min(permit.original.deadline);
        let slot = captured.slot.clone();
        let (scope, current_kill, teardown_failed, audience, existing_attempt) = {
            let state = phoenix_time::timer::timeout_at(effective_deadline, self.state.read())
                .await
                .map_err(|_| "browser retirement deadline elapsed".to_string())?;
            let key = Self::permit_fence_key(permit);
            if !state.retirements.get(&key).is_some_and(|fence| {
                fence.fenced && fence.generation == permit.original.generation.get()
            }) {
                return Err("browser retirement fence is stale".into());
            }
            let entry = state
                .sessions
                .get(&expected.session_key)
                .ok_or_else(|| "captured browser session is absent".to_string())?;
            if !Arc::ptr_eq(&entry.session, &slot.0)
                || !Self::current_entry_metadata_matches_identity(
                    entry,
                    &expected.session_key,
                    &permit.original.work_scope,
                    expected,
                )
            {
                return Err("captured browser session was replaced".into());
            }
            let current = entry
                .current_kill
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let existing = current
                .as_ref()
                .filter(|attempt| attempt.result().is_none())
                .and_then(|attempt| {
                    attempt
                        .join_group()
                        .map(|custody_group| PreparedExistingAttempt {
                            attempt: attempt.clone(),
                            custody_group,
                        })
                });
            (
                entry.scope.clone(),
                entry.current_kill.clone(),
                entry.teardown_failed.clone(),
                entry.audience(),
                existing,
            )
        };
        if let Some(existing) = existing_attempt {
            return Ok(BrowserPreparedRetirement {
                manager: self.clone(),
                identity: expected.clone(),
                slot,
                scope,
                current_kill,
                teardown_failed,
                audience,
                deadline: effective_deadline,
                selection: PreparedRetirementSelection::Existing(existing),
            });
        }
        let selection = self
            .prepare_new_retirement_selection(permit, expected, &slot, effective_deadline)
            .await?;
        Ok(BrowserPreparedRetirement {
            manager: self.clone(),
            identity: expected.clone(),
            slot,
            scope,
            current_kill,
            teardown_failed,
            audience,
            deadline: effective_deadline,
            selection,
        })
    }

    async fn prepare_new_retirement_selection(
        &self,
        permit: &BrowserRetirementPermit,
        expected: &BrowserSessionInstanceIdentity,
        slot: &CapturedLaunchSlot,
        effective_deadline: phoenix_time::timer::Instant,
    ) -> Result<PreparedRetirementSelection, String> {
        // Acquire the exact captured launch and revalidate after waiting for the gate.
        let gate = phoenix_time::timer::timeout_at(
            effective_deadline,
            slot.0.retirement_gate.clone().lock_owned(),
        )
        .await
        .map_err(|_| "browser retirement gate wait timed out".to_string())?;
        let launch_result =
            phoenix_time::timer::timeout_at(effective_deadline, slot.0.lock_for_teardown())
                .await
                .map_err(|_| "browser launch slot wait timed out".to_string())?;
        let launch = launch_slot::PreparedLaunchGuards {
            state: launch_result.0,
            ready_session: launch_result.1,
        };
        let observed = launch
            .identity_snapshot()
            .ok_or_else(|| "captured launch identity is no longer available".to_string())?;
        if observed != expected.durable {
            return Err("captured durable launch identity changed".into());
        }
        {
            let state = phoenix_time::timer::timeout_at(effective_deadline, self.state.read())
                .await
                .map_err(|_| "browser registry validation timed out".to_string())?;
            let key = Self::permit_fence_key(permit);
            if !state.retirements.get(&key).is_some_and(|fence| {
                fence.fenced && fence.generation == permit.original.generation.get()
            }) {
                return Err("browser retirement fence is stale".into());
            }
            let entry = state
                .sessions
                .get(&expected.session_key)
                .ok_or_else(|| "captured browser session is absent".to_string())?;
            if !Arc::ptr_eq(&entry.session, &slot.0)
                || !Self::current_entry_metadata_matches_identity(
                    entry,
                    &expected.session_key,
                    &permit.original.work_scope,
                    expected,
                )
                || observed != expected.durable
            {
                return Err("captured browser session or durable identity was replaced".into());
            }
            if entry
                .current_kill
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .as_ref()
                .is_some_and(|attempt| attempt.result().is_none())
            {
                return Err("browser retirement attempt appeared while preparing".into());
            }
        }
        Ok(PreparedRetirementSelection::New { gate, launch })
    }

    pub async fn begin_retirement(&self, work_scope: &ResourceScopeKey) -> BrowserRetirementPermit {
        self.begin_retirement_with_deadline(
            work_scope,
            phoenix_time::timer::Instant::now() + Duration::from_secs(30),
        )
        .await
    }

    pub async fn begin_retirement_with_deadline(
        &self,
        work_scope: &ResourceScopeKey,
        deadline: phoenix_time::timer::Instant,
    ) -> BrowserRetirementPermit {
        let (generation, current): (BrowserRetirementGeneration, Vec<BrowserRetirementSession>) = {
            let mut state = self.state.write().await;
            let generation = Self::mark_retirement_fenced(
                &mut state,
                Self::scope_retirement_fence_key(work_scope),
            );
            let current = state
                .sessions
                .iter()
                .filter(|(_, entry)| entry.scope == *work_scope)
                .map(|(key, entry)| {
                    (
                        key.clone(),
                        entry.session.clone(),
                        entry.user_data_key.clone(),
                        entry.audience(),
                    )
                })
                .collect();
            (generation, current)
        };
        let mut instances = Vec::with_capacity(current.len());
        let mut captured_slots = Vec::with_capacity(current.len());
        for (session_key, session, user_data_key, audience) in current {
            let durable = session.observed_identity();
            let chrome_pid = durable.chrome_process.map(|process| process.pid);
            let identity = BrowserSessionInstanceIdentity {
                session_key,
                audience,
                chrome_pid,
                durable,
                slot_addr: Arc::as_ptr(&session) as usize,
                user_data_key,
            };
            captured_slots.push(CapturedRetirementInstance {
                identity: identity.clone(),
                slot: CapturedLaunchSlot(session),
            });
            instances.push(identity);
        }
        let had_entries = !instances.is_empty();
        BrowserRetirementPermit {
            work_scope: work_scope.clone(),
            actor_session_key: None,
            instances: instances.clone(),
            generation,
            had_entries,
            original: BrowserRetirementOriginalIdentity {
                issuer: self.retirement_issuer,
                work_scope: work_scope.clone(),
                actor_session_key: None,
                instances,
                captured_slots,
                generation,
                had_entries,
                deadline,
            },
        }
    }

    pub async fn begin_retirement_for_actor(
        &self,
        work_scope: &ResourceScopeKey,
        actor: &EffectiveResourceAccess,
    ) -> BrowserRetirementPermit {
        self.begin_retirement_for_actor_with_deadline(
            work_scope,
            actor,
            phoenix_time::timer::Instant::now() + Duration::from_secs(30),
        )
        .await
    }

    pub async fn begin_retirement_for_actor_with_deadline(
        &self,
        work_scope: &ResourceScopeKey,
        actor: &EffectiveResourceAccess,
        deadline: phoenix_time::timer::Instant,
    ) -> BrowserRetirementPermit {
        let actor_key = session_key(work_scope, actor);
        let (generation, current): (
            BrowserRetirementGeneration,
            Option<BrowserActorRetirementSession>,
        ) = {
            let mut state = self.state.write().await;
            let generation = Self::mark_retirement_fenced(
                &mut state,
                Self::actor_retirement_fence_key(work_scope, actor),
            );
            let current = state.sessions.get(&actor_key).map(|entry| {
                (
                    entry.session.clone(),
                    entry.user_data_key.clone(),
                    entry.audience(),
                )
            });
            (generation, current)
        };
        let instances = match current.as_ref() {
            Some((session, user_data_key, audience)) => {
                let durable = session.observed_identity();
                let chrome_pid = durable.chrome_process.map(|process| process.pid);
                vec![BrowserSessionInstanceIdentity {
                    session_key: actor_key.clone(),
                    audience: audience.clone(),
                    chrome_pid,
                    durable,
                    slot_addr: Arc::as_ptr(session) as usize,
                    user_data_key: user_data_key.clone(),
                }]
            }
            None => Vec::new(),
        };
        let captured_slots = current
            .as_ref()
            .zip(instances.first())
            .map(|((slot, _, _), identity)| {
                vec![CapturedRetirementInstance {
                    identity: identity.clone(),
                    slot: CapturedLaunchSlot(slot.clone()),
                }]
            })
            .unwrap_or_default();
        let had_entries = !instances.is_empty();
        BrowserRetirementPermit {
            work_scope: work_scope.clone(),
            actor_session_key: Some(actor_key.clone()),
            instances: instances.clone(),
            generation,
            had_entries,
            original: BrowserRetirementOriginalIdentity {
                issuer: self.retirement_issuer,
                work_scope: work_scope.clone(),
                actor_session_key: Some(actor_key),
                instances,
                captured_slots,
                generation,
                had_entries,
                deadline,
            },
        }
    }

    async fn verify_exact_absence(
        &self,
        permit: &BrowserRetirementPermit,
    ) -> BrowserRetirementOutcome {
        if !self.permit_is_authentic(permit) {
            return Self::invalid_permit_outcome();
        }
        let state = self.state.read().await;
        if !state
            .retirements
            .get(&Self::permit_fence_key(permit))
            .is_some_and(|retirement| {
                retirement.fenced && retirement.generation == permit.generation.get()
            })
        {
            return BrowserRetirementOutcome::Residual {
                reason: "browser retirement generation is stale".to_string(),
            };
        }
        if permit.instances.is_empty() {
            if let Some(actor_key) = &permit.actor_session_key {
                if state.sessions.contains_key(actor_key) {
                    return BrowserRetirementOutcome::Residual {
                        reason: format!(
                            "browser session {actor_key} appeared after retirement fenced an absent scope"
                        ),
                    };
                }
            } else if let Some((key, _)) = state
                .sessions
                .iter()
                .find(|(_, entry)| entry.scope == permit.work_scope)
            {
                return BrowserRetirementOutcome::Residual {
                    reason: format!(
                        "browser session {key} appeared after retirement fenced an absent scope"
                    ),
                };
            }
            return BrowserRetirementOutcome::AbsenceVerified;
        }

        if let Some(expected) = permit.instances.iter().find(|expected| {
            state
                .sessions
                .get(&expected.session_key)
                .is_some_and(|entry| Self::current_entry_matches_identity(entry, expected))
        }) {
            return BrowserRetirementOutcome::Residual {
                reason: format!(
                    "exact browser session instance key={} pid={:?} remained current after teardown",
                    expected.session_key, expected.chrome_pid
                ),
            };
        }

        BrowserRetirementOutcome::AbsenceVerified
    }

    async fn remove_session_if_current(
        &self,
        key: &str,
        session: &Arc<LaunchSlot>,
    ) -> Option<ScopedSession> {
        let mut state = self.state.write().await;
        state
            .sessions
            .get(key)
            .is_some_and(|entry| Arc::ptr_eq(&entry.session, session))
            .then(|| state.sessions.remove(key))
            .flatten()
    }

    async fn retire_dead_session(
        self: &Arc<Self>,
        key: String,
        scope: ResourceScopeKey,
        slot: Arc<LaunchSlot>,
    ) -> Result<(), BrowserError> {
        match self
            .spawn_kill_session_by_key(key, scope, None, Some(slot), None)
            .await
        {
            KillSessionOutcome::Absent => Ok(()),
            KillSessionOutcome::AlreadyRequested { attempt } => {
                self.wait_for_kill_completion(attempt).await
            }
            KillSessionOutcome::Started {
                attempt, handle, ..
            } => {
                if let Err(error) = handle.await {
                    tracing::warn!(%error, "browser dead-session teardown task failed");
                }
                self.wait_for_kill_completion(attempt).await
            }
        }
    }

    /// Kill the session belonging to `work_scope` (called from the cleanup
    /// cascade on archive/abandon/mark-merged/delete of the chain leaf).
    ///
    /// Force-closes the underlying Chrome process via
    /// [`BrowserSession::terminate`] before dropping the map's `Arc`.
    /// Other holders of the session `Arc` (notably the `browser-view`
    /// WebSocket viewer) would otherwise keep the OS process alive.
    ///
    /// The sessions write lock is released before teardown and profile cleanup
    /// so concurrent lookups and unrelated scopes remain responsive.
    /// `is_active` calls on unrelated scopes are not blocked for the
    /// duration of fs deletion + Chrome shutdown.
    #[allow(clippy::too_many_lines)]
    async fn spawn_kill_session_by_key(
        self: &Arc<Self>,
        key: String,
        work_scope: ResourceScopeKey,
        expected: Option<BrowserSessionInstanceIdentity>,
        expected_slot: Option<Arc<LaunchSlot>>,
        mut custody: Option<BrowserRetirementCustody>,
    ) -> KillSessionOutcome {
        // Existing attempts must remain joinable without waiting for the
        // physical retirement gate: the active task may itself be waiting on
        // slot/session custody held by this caller.
        let slot = {
            let state = self.state.read().await;
            let Some(entry) = state.sessions.get(&key) else {
                return KillSessionOutcome::Absent;
            };
            if expected
                .as_ref()
                .is_some_and(|expected| !Self::current_entry_matches_identity(entry, expected))
                || expected_slot
                    .as_ref()
                    .is_some_and(|expected| !Arc::ptr_eq(&entry.session, expected))
            {
                return KillSessionOutcome::Absent;
            }
            let current = entry
                .current_kill
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some((attempt, group)) = current
                .as_ref()
                .and_then(|attempt| attempt.join_group().map(|group| (attempt.clone(), group)))
            {
                drop(current);
                drop(state);
                tracing::debug!(work_scope = %work_scope, "browser kill already requested");
                if let Some(custody) = custody.take() {
                    group.retain(custody);
                }
                return KillSessionOutcome::AlreadyRequested { attempt };
            }
            entry.session.clone()
        };
        let retirement_gate = slot.retirement_gate.clone().lock_owned().await;
        let (session, attempt, audience, lifecycle_kind, teardown_failed) = {
            let state = self.state.write().await;
            let Some(entry) = state.sessions.get(&key) else {
                return KillSessionOutcome::Absent;
            };
            if !Arc::ptr_eq(&entry.session, &slot)
                || expected
                    .as_ref()
                    .is_some_and(|expected| !Self::current_entry_matches_identity(entry, expected))
                || expected_slot
                    .as_ref()
                    .is_some_and(|expected| !Arc::ptr_eq(&entry.session, expected))
            {
                return KillSessionOutcome::Absent;
            }
            let mut current = entry
                .current_kill
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some((attempt, group)) = current
                .as_ref()
                .and_then(|attempt| attempt.join_group().map(|group| (attempt.clone(), group)))
            {
                drop(current);
                drop(state);
                tracing::debug!(work_scope = %work_scope, "browser kill already requested");
                if let Some(custody) = custody.take() {
                    group.retain(custody);
                }
                return KillSessionOutcome::AlreadyRequested { attempt };
            }
            let attempt = KillAttempt::new();
            *current = Some(attempt.clone());
            let lifecycle_kind = if entry.teardown_failed.load(Ordering::SeqCst) {
                BrowserSessionLifecycleKind::TeardownRetryPending
            } else {
                BrowserSessionLifecycleKind::TeardownPending
            };
            let audience = match entry.authority {
                ResourceAuthority::Work => BrowserSessionAudience::Scope,
                ResourceAuthority::Restricted => {
                    BrowserSessionAudience::Conversation(entry.creator_conversation_id.clone())
                }
            };
            (
                entry.session.clone(),
                attempt,
                audience,
                lifecycle_kind,
                entry.teardown_failed.clone(),
            )
        };
        let group = attempt.custody_group();
        if let Some(custody) = custody {
            group.retain(custody);
        }
        // Blocking profile cleanup can outlive the async task. Physical
        // exclusion must follow that actual cleanup, not just its waiter.
        group.retain(BrowserRetirementCustody::new(Arc::new(retirement_gate)));
        self.emit_lifecycle(&work_scope, audience.clone(), lifecycle_kind);

        let requested_scope = work_scope;
        let manager = Arc::clone(self);
        let task_attempt = attempt.clone();
        let completion = KillTaskCompletion {
            attempt: attempt.clone(),
            teardown_failed,
            scope: requested_scope.clone(),
            audience,
            sink: self.lifecycle_sink.clone(),
        };
        KillSessionOutcome::Started {
            key: key.clone(),
            attempt,
            handle: tokio::spawn(async move {
                let _completion = completion;
                let task_custody = BrowserRetirementCustody::new(group.clone());
                tracing::info!(work_scope = %requested_scope, "Killing browser session");

                if let Err(error) = session.stop_and_delete(task_custody).await {
                    manager
                        .complete_kill_failure(&key, &task_attempt, error.to_string())
                        .await;
                    return Err(error);
                }

                let removed = manager.remove_session_if_current(&key, &session).await;
                let Some(entry) = removed else {
                    tracing::debug!(work_scope = %requested_scope, "browser kill cleaned profile after session was removed or replaced");
                    task_attempt.complete(Ok(()));
                    return Ok(());
                };
                let removed_scope = entry.scope.clone();
                let audience = match entry.authority {
                    ResourceAuthority::Work => BrowserSessionAudience::Scope,
                    ResourceAuthority::Restricted => {
                        BrowserSessionAudience::Conversation(entry.creator_conversation_id.clone())
                    }
                };
                drop(entry);
                manager.emit_lifecycle(
                    &removed_scope,
                    audience,
                    BrowserSessionLifecycleKind::Inactive,
                );
                task_attempt.complete(Ok(()));
                Ok(())
            }),
        }
    }

    pub async fn complete_retirement(
        self: &Arc<Self>,
        permit: &BrowserRetirementPermit,
    ) -> BrowserRetirementOutcome {
        self.complete_retirement_with_custody(permit, BrowserRetirementCustody::no_op())
            .await
    }

    /// Retire under a caller-owned keepalive, carried through actual kill and
    /// blocking profile cleanup (including late callers joining an active kill).
    /// Success means browser cleanup and registry bookkeeping finished, not that
    /// arbitrary custody destructors have run. After an abnormal kill-task exit,
    /// a surviving blocking cleanup may still hold the custody group. Custody
    /// does not authorize a launch or deletion, and does not cancel or revoke
    /// any in-flight browser work.
    pub async fn complete_retirement_with_custody(
        self: &Arc<Self>,
        permit: &BrowserRetirementPermit,
        custody: BrowserRetirementCustody,
    ) -> BrowserRetirementOutcome {
        if !self.permit_is_authentic(permit) {
            return Self::invalid_permit_outcome();
        }
        let matches_current_generation = {
            let state = self.state.read().await;
            state
                .retirements
                .get(&Self::permit_fence_key(permit))
                .is_some_and(|retirement| {
                    retirement.fenced && retirement.generation == permit.generation.get()
                })
        };

        let mut failures = Vec::new();
        if matches_current_generation {
            for expected in &permit.instances {
                let failure = match self
                    .spawn_kill_session_by_key(
                        expected.session_key.clone(),
                        permit.work_scope.clone(),
                        Some(expected.clone()),
                        None,
                        Some(custody.clone()),
                    )
                    .await
                {
                    KillSessionOutcome::Absent => None,
                    KillSessionOutcome::Started {
                        key,
                        handle,
                        attempt,
                    } => match handle.await {
                        Ok(Ok(())) => None,
                        Ok(Err(error)) => Some(error.to_string()),
                        Err(error) => {
                            let detail = format!("browser kill task failed: {error}");
                            self.complete_kill_failure(&key, &attempt, detail.clone())
                                .await;
                            Some(detail)
                        }
                    },
                    KillSessionOutcome::AlreadyRequested { attempt } => self
                        .wait_for_kill_completion(attempt)
                        .await
                        .err()
                        .map(|error| error.to_string()),
                };
                if let Some(failure) = failure {
                    failures.push(failure);
                    break;
                }
            }
        }

        let verified = self.verify_exact_absence(permit).await;
        let _ = &custody.0;
        if !failures.is_empty() {
            return BrowserRetirementOutcome::Residual {
                reason: failures.join("; "),
            };
        }
        match verified {
            BrowserRetirementOutcome::AbsenceVerified if permit.had_entries => {
                BrowserRetirementOutcome::Retired
            }
            outcome @ (BrowserRetirementOutcome::Retired
            | BrowserRetirementOutcome::AbsenceVerified
            | BrowserRetirementOutcome::Residual { .. }) => outcome,
        }
    }

    #[cfg(test)]
    fn set_reopen_permit_test_hook(
        &mut self,
        entered: Arc<tokio::sync::Notify>,
        release: Arc<tokio::sync::Notify>,
    ) {
        self.reopen_permit_test_hook = Some(Arc::new(ReopenPermitTestHook { entered, release }));
    }

    /// Consume exact retirement authority and reopen admission only when its
    /// fence generation and audience identity are still current.
    pub async fn reopen_after_permit(&self, permit: BrowserRetirementPermit) {
        #[cfg(test)]
        if let Some(hook) = &self.reopen_permit_test_hook {
            hook.entered.notify_one();
            hook.release.notified().await;
        }
        let mut state = self.state.write().await;
        if !self.permit_is_authentic(&permit) {
            return;
        }
        let key = Self::permit_fence_key(&permit);
        if state.retirements.get(&key).is_some_and(|retirement| {
            retirement.fenced && retirement.generation == permit.original.generation.get()
        }) {
            Self::reopen_retirement(&mut state, &key);
        }
    }

    pub async fn reopen_after_repair(&self, work_scope: &ResourceScopeKey) {
        let mut state = self.state.write().await;
        Self::reopen_retirement(&mut state, &Self::scope_retirement_fence_key(work_scope));
    }

    pub async fn reopen_after_repair_for_actor(
        &self,
        work_scope: &ResourceScopeKey,
        actor: &EffectiveResourceAccess,
    ) {
        let mut state = self.state.write().await;
        Self::reopen_retirement(
            &mut state,
            &Self::actor_retirement_fence_key(work_scope, actor),
        );
    }

    pub async fn request_kill_session_for_actor(
        self: &Arc<Self>,
        work_scope: &ResourceScopeKey,
        actor: &EffectiveResourceAccess,
    ) {
        let permit = self.begin_retirement_for_actor(work_scope, actor).await;
        let manager = Arc::clone(self);
        let work_scope = work_scope.clone();
        tokio::spawn(async move {
            let outcome = manager.complete_retirement(&permit).await;
            manager.reopen_after_permit(permit).await;
            if let BrowserRetirementOutcome::Residual { reason } = outcome {
                tracing::warn!(%work_scope, %reason, "requested browser teardown failed");
            }
        });
    }

    /// Request session kill and return as soon as teardown has been queued.
    /// The session remains tracked as live until the spawned teardown task has
    /// actually terminated Chrome, removed the manager entry, and emitted the
    /// lifecycle false edge.
    pub async fn request_kill_session(self: &Arc<Self>, work_scope: &ResourceScopeKey) {
        let permit = self.begin_retirement(work_scope).await;
        let manager = Arc::clone(self);
        let work_scope = work_scope.clone();
        tokio::spawn(async move {
            let outcome = manager.complete_retirement(&permit).await;
            manager.reopen_after_permit(permit).await;
            if let BrowserRetirementOutcome::Residual { reason } = outcome {
                tracing::warn!(%work_scope, %reason, "requested browser teardown failed");
            }
        });
    }

    /// Kill the actor-specific session and wait for confirmed teardown.
    ///
    /// # Errors
    /// Returns [`BrowserError`] when the kill task fails or Chrome termination
    /// cannot be confirmed.
    pub async fn kill_session_for_actor(
        self: &Arc<Self>,
        work_scope: &ResourceScopeKey,
        actor: &EffectiveResourceAccess,
    ) -> Result<(), BrowserError> {
        let permit = self.begin_retirement_for_actor(work_scope, actor).await;
        let outcome = self.complete_retirement(&permit).await;
        self.reopen_after_permit(permit).await;
        match outcome {
            BrowserRetirementOutcome::Retired | BrowserRetirementOutcome::AbsenceVerified => Ok(()),
            BrowserRetirementOutcome::Residual { reason } => {
                Err(BrowserError::OperationFailed(reason))
            }
        }
    }

    /// Kill a session and wait for teardown to complete.
    ///
    /// Delete cascades use this stronger operation because the conversation is
    /// going away; user-facing Stop browser endpoints use
    /// [`Self::request_kill_session`] so they do not block behind an in-flight
    /// browser tool guard.
    /// # Errors
    /// Returns [`BrowserError`] when any matching session's kill task fails or
    /// Chrome termination cannot be confirmed.
    pub async fn kill_session(
        self: &Arc<Self>,
        work_scope: &ResourceScopeKey,
    ) -> Result<(), BrowserError> {
        let permit = self.begin_retirement(work_scope).await;
        let outcome = self.complete_retirement(&permit).await;
        self.reopen_after_permit(permit).await;
        match outcome {
            BrowserRetirementOutcome::Retired | BrowserRetirementOutcome::AbsenceVerified => Ok(()),
            BrowserRetirementOutcome::Residual { reason } => Err(BrowserError::OperationFailed(
                format!("browser teardown failures for {work_scope}: {reason}"),
            )),
        }
    }

    /// Kill all sessions and wait for their Chrome processes and profiles to be released.
    ///
    /// # Errors
    /// Returns [`BrowserError`] when any session cannot confirm authoritative teardown.
    pub async fn shutdown_all(self: &Arc<Self>) -> Result<(), BrowserError> {
        self.shutting_down.store(true, Ordering::SeqCst);
        let mut failures = Vec::new();
        loop {
            let scopes: HashSet<ResourceScopeKey> = self
                .state
                .read()
                .await
                .sessions
                .values()
                .map(|entry| entry.scope.clone())
                .collect();
            if scopes.is_empty() {
                break;
            }
            tracing::info!(count = scopes.len(), "Shutting down all browser sessions");
            failures.extend(
                futures::future::join_all(
                    scopes.into_iter().map(|scope| async move {
                        (scope.clone(), self.kill_session(&scope).await)
                    }),
                )
                .await
                .into_iter()
                .filter_map(|(scope, result)| {
                    result.err().map(|error| format!("{scope}: {error}"))
                }),
            );
            if !failures.is_empty() {
                break;
            }
        }
        if failures.is_empty() {
            Ok(())
        } else {
            Err(BrowserError::OperationFailed(format!(
                "browser shutdown failures: {}",
                failures.join("; ")
            )))
        }
    }

    /// Of the idle `(key, scope)` candidates, return the keys that may be
    /// reaped. A candidate is preserved (dropped from the result) when a
    /// scope-liveness hook is installed and reports the scope live. With no
    /// hook every idle candidate is reapable — the historical age-only
    /// behavior. Factored out of [`Self::cleanup_idle_sessions`] so the
    /// liveness gate is unit-testable without a live chromium process.
    async fn filter_reapable(
        &self,
        idle_candidates: Vec<(String, ResourceScopeKey, Option<String>)>,
    ) -> Vec<String> {
        let mut to_remove = Vec::new();
        for (key, scope, restricted_creator) in idle_candidates {
            if let Some(hook) = self.scope_liveness_hook.get() {
                if hook(scope.clone(), restricted_creator).await {
                    tracing::debug!(
                        work_scope = %scope,
                        "browser: skipping idle reap — scope still owns a live conversation"
                    );
                    continue;
                }
            }
            to_remove.push(key);
        }
        to_remove
    }

    /// Clean up sessions that have been idle too long.
    ///
    /// Idle age (`last_activity` older than [`IDLE_TIMEOUT`]) is necessary but
    /// not sufficient to reap: when a scope-liveness hook is installed, a scope
    /// whose `ResourceScopeKey` still owns a non-terminal conversation is preserved
    /// even past the timeout. `last_activity` only resets on a browser
    /// tool-call guard drop, so a conversation that is alive in the UI but has
    /// not issued a browser tool call in 30 minutes would otherwise lose its
    /// live page state / open tabs / live-view stream. The timer remains the
    /// backstop for scopes with no live conversation (or when no hook is
    /// wired). Re-checked every [`CLEANUP_INTERVAL`], so a scope that goes
    /// terminal is reaped on the next pass.
    async fn cleanup_idle_sessions(self: &Arc<Self>) {
        let now = Instant::now();
        let mut idle_candidates: Vec<(String, ResourceScopeKey, Option<String>)> = Vec::new();

        // Find idle sessions
        {
            let state = self.state.read().await;
            for (key, entry) in &state.sessions {
                if let Some(session) = entry.session.ready() {
                    let Ok(guard) = session.try_read() else {
                        continue;
                    };
                    if now.duration_since(guard.last_activity) > IDLE_TIMEOUT {
                        let restricted_creator =
                            matches!(entry.authority, ResourceAuthority::Restricted)
                                .then(|| entry.creator_conversation_id.clone());
                        idle_candidates.push((
                            key.clone(),
                            entry.scope.clone(),
                            restricted_creator,
                        ));
                    }
                }
            }
        }

        // Gate each idle candidate on scope liveness. A live scope (its
        // `ResourceScopeKey` still owns a non-terminal conversation) is skipped — the
        // timer re-checks it next interval. No hook means reap on age alone.
        let to_remove = self.filter_reapable(idle_candidates).await;

        let mut started = Vec::new();
        let mut already_requested = Vec::new();
        for key in to_remove {
            let scope = {
                let state = self.state.read().await;
                state.sessions.get(&key).map(|entry| entry.scope.clone())
            };
            if let Some(scope) = scope {
                tracing::info!(scope_key = %key, "Cleaning up idle browser session");
                match self
                    .spawn_kill_session_by_key(key, scope, None, None, None)
                    .await
                {
                    KillSessionOutcome::Absent => {}
                    KillSessionOutcome::Started {
                        key,
                        handle,
                        attempt,
                    } => started.push((key, handle, attempt)),
                    KillSessionOutcome::AlreadyRequested { attempt } => {
                        already_requested.push(attempt);
                    }
                }
            }
        }

        for (key, attempt, result) in futures::future::join_all(
            started
                .into_iter()
                .map(|(key, handle, attempt)| async move { (key, attempt, handle.await) }),
        )
        .await
        {
            match result {
                Ok(Ok(())) => {}
                Ok(Err(error)) => tracing::warn!(%error, "idle browser termination failed"),
                Err(error) => {
                    self.complete_kill_failure(
                        &key,
                        &attempt,
                        format!("browser kill task failed: {error}"),
                    )
                    .await;
                    tracing::warn!(%error, "idle browser kill task failed");
                }
            }
        }
        for result in futures::future::join_all(
            already_requested
                .into_iter()
                .map(|attempt| self.wait_for_kill_completion(attempt)),
        )
        .await
        {
            if let Err(error) = result {
                tracing::warn!(%error, "idle browser termination did not complete");
            }
        }
    }
}

impl BrowserSession {
    /// # Errors
    /// Returns an error if no CPU throttle rate is known after an incomplete dispatch.
    pub fn throttle_rate(&self) -> Result<f64, String> {
        self.throttle.known()
    }

    /// # Errors
    /// Returns an error for a nonfinite rate, a rate below 1, or a failed CDP command.
    pub async fn set_throttle_rate(&mut self, rate: f64) -> Result<(), String> {
        self.throttle.set(&self.page, rate).await
    }

    /// Cancel contact and restore CPU throttling independently under the caller's deadline.
    pub async fn restore_scenario_state(
        &mut self,
        rate: f64,
    ) -> (Result<(), String>, Result<(), String>) {
        tokio::join!(
            self.touch.cancel_on(&self.page),
            self.throttle.set(&self.page, rate),
        )
    }

    /// # Errors
    /// Returns an error if the session's weak scenario-owner reference cannot
    /// be upgraded because no managed owner remains alive.
    pub fn scenario_owner(&self) -> Result<Arc<crate::scenario::ScenarioOwner>, String> {
        self.scenario_owner
            .upgrade()
            .ok_or_else(|| "Scenario requires a managed browser session".into())
    }

    /// # Errors
    /// Returns an error if the device configuration is unknown, touch is disabled,
    /// coordinates are nonfinite or outside the valid viewport bounds, the
    /// contact transition is invalid, or CDP touch dispatch fails.
    pub async fn dispatch_touch(
        &mut self,
        action: crate::touch::TouchAction,
    ) -> Result<(), String> {
        self.device.known()?.validate_touch(action)?;
        self.touch.dispatch(&self.page, action).await
    }

    /// # Errors
    /// Returns an error if the touch contact is active or its state is unknown.
    pub fn ensure_touch_idle(&self) -> Result<(), String> {
        self.touch.idle()
    }
    /// # Errors
    /// Returns an error if a required CDP touch cancellation fails.
    pub async fn cancel_touch(&mut self) -> Result<(), String> {
        self.touch.cancel_on(&self.page).await
    }
    /// # Errors
    /// Returns an error if no device configuration has been acknowledged or a
    /// device configuration operation left the state unknown.
    pub fn device_config(&self) -> Result<crate::device::DeviceConfig, String> {
        self.device.known()
    }

    /// # Errors
    /// Returns an error if the touch contact is not idle or CDP fails to apply
    /// touch emulation or device metrics.
    pub async fn configure_device(
        &mut self,
        config: crate::device::DeviceConfig,
    ) -> Result<(), String> {
        self.touch.idle()?;
        self.device.configure(&self.page, config).await
    }

    /// # Errors
    /// Returns an error if the touch contact is not idle, the device configuration
    /// is unknown, either dimension is outside 1..=16384, or CDP fails to apply
    /// the resized device metrics.
    pub async fn resize_viewport(&mut self, width: u32, height: u32) -> Result<(), String> {
        self.touch.idle()?;
        let config = self.device.known()?.resized(width, height)?;
        let page = &self.page;
        self.device
            .apply(config, async {
                page.execute(config.metrics())
                    .await
                    .map_err(|e| e.to_string())?;
                Ok(())
            })
            .await
    }
}

impl Drop for BrowserSession {
    fn drop(&mut self) {
        // Abort background tasks so their I/O registrations are released immediately.
        // Dropping a JoinHandle does NOT abort the task — explicit abort is required.
        self.handler_task.abort();
        if let Some(task) = &self.console_task {
            task.abort();
        }
        for task in &self.profiling_tasks {
            task.abort();
        }
    }
}

impl Default for BrowserSessionManager {
    fn default() -> Self {
        let runtime_env = default_environment();
        Self {
            #[cfg(any(target_os = "linux", target_os = "macos"))]
            launch_records: Arc::new(crate::launch_records::LaunchRecords::new(&runtime_env)),
            state: Arc::new(RwLock::new(BrowserSessionRegistryState::default())),
            retirement_issuer: uuid::Uuid::new_v4(),
            lifecycle_sink: None,
            scope_liveness_hook: std::sync::OnceLock::new(),
            shutting_down: AtomicBool::new(false),
            #[cfg(test)]
            reopen_permit_test_hook: None,
            tmp_root: runtime_env.tmp_root().to_path_buf(),
            profile_policy: ProfilePolicy::StableScope,
            #[cfg(test)]
            launch_fault: None,
        }
    }
}

#[cfg(test)]
mod profile_marker_tests {
    use super::{
        delete_profile_if_owned_and_stopped, prepare_profile_dir_for_launch, profile_marker_path,
        read_profile_marker, write_profile_marker_atomic, BrowserLaunchIdentity,
        BrowserProfileMarker, PROFILE_MARKER_VERSION,
    };
    use phoenix_core::process_identity::ProcessIdentity;

    fn identity(pid: u32, start_time: u128) -> ProcessIdentity {
        ProcessIdentity { pid, start_time }
    }

    fn launch_identity(pid: u32, start_time: u128, uuid: &str) -> BrowserLaunchIdentity {
        BrowserLaunchIdentity {
            launch_uuid: uuid.to_string(),
            chrome_process: Some(identity(pid, start_time)),
        }
    }

    fn marker(session_key: &str, identity: &BrowserLaunchIdentity) -> BrowserProfileMarker {
        BrowserProfileMarker::from_launch(session_key, identity).expect("marker")
    }

    #[test]
    fn clean_profile_gets_no_reclaim_barrier() {
        let root = tempfile::tempdir().expect("temp root");
        let profile = prepare_profile_dir_for_launch(root.path(), "scope-key").expect("prepare");
        assert!(profile.exists());
        assert_eq!(
            read_profile_marker(&profile).expect("read marker"),
            None,
            "fresh profile dir starts unmarked until launch stamps ownership"
        );
    }

    #[test]
    fn unmarked_foreign_and_live_marked_profiles_are_refused() {
        let root = tempfile::tempdir().expect("temp root");
        let session_key = "scope-key";
        let profile = super::user_data_dir_for_key(root.path(), session_key);

        std::fs::create_dir_all(&profile).expect("create profile");
        let err =
            prepare_profile_dir_for_launch(root.path(), session_key).expect_err("unmarked refused");
        assert!(err.to_string().contains("unmarked"));

        std::fs::remove_dir_all(&profile).expect("remove unmarked");
        std::fs::create_dir_all(&profile).expect("recreate profile");
        let foreign = launch_identity(4242, 7, "foreign-uuid");
        write_profile_marker_atomic(&profile, &marker("other-key", &foreign))
            .expect("write foreign marker");
        let err =
            prepare_profile_dir_for_launch(root.path(), session_key).expect_err("foreign refused");
        assert!(err.to_string().contains("belongs to session key other-key"));

        std::fs::remove_dir_all(&profile).expect("remove foreign");
        std::fs::create_dir_all(&profile).expect("recreate profile");
        let live = BrowserLaunchIdentity {
            launch_uuid: "live-uuid".to_string(),
            chrome_process: phoenix_core::process_identity::current_process_identity(
                std::process::id(),
            ),
        };
        if let Some(live_marker) = BrowserProfileMarker::from_launch(session_key, &live) {
            write_profile_marker_atomic(&profile, &live_marker).expect("write live marker");
            let err =
                prepare_profile_dir_for_launch(root.path(), session_key).expect_err("live refused");
            assert!(err.to_string().contains("still owned by live Chrome"));
        }
    }

    #[test]
    fn dead_identity_preserves_matching_profile_for_reuse() {
        let root = tempfile::tempdir().expect("temp root");
        let session_key = "scope-key";
        let profile = super::user_data_dir_for_key(root.path(), session_key);
        std::fs::create_dir_all(&profile).expect("create profile");
        std::fs::write(profile.join("stale.txt"), "stale").expect("write stale file");
        write_profile_marker_atomic(
            &profile,
            &marker(session_key, &launch_identity(999_999, 1, "dead-uuid")),
        )
        .expect("write dead marker");

        let prepared =
            prepare_profile_dir_for_launch(root.path(), session_key).expect("reuse prior epoch");
        assert_eq!(prepared, profile);
        assert_eq!(
            std::fs::read_to_string(prepared.join("stale.txt")).expect("preserved contents"),
            "stale"
        );
        assert_eq!(
            read_profile_marker(&prepared).expect("read retained marker"),
            Some(marker(
                session_key,
                &launch_identity(999_999, 1, "dead-uuid")
            ))
        );
    }

    #[test]
    fn deletion_requires_exact_marker_and_dead_identity() {
        let root = tempfile::tempdir().expect("temp root");
        let session_key = "scope-key";
        let profile = super::user_data_dir_for_key(root.path(), session_key);
        let launched = launch_identity(999_998, 2, "launch-uuid");

        std::fs::create_dir_all(&profile).expect("create profile");
        write_profile_marker_atomic(&profile, &marker(session_key, &launched))
            .expect("write marker");
        delete_profile_if_owned_and_stopped(
            &profile,
            session_key,
            &launched,
            super::ProfileDeletionProof::RootOnly,
        )
        .expect("delete exact dead profile");
        assert!(!profile.exists());

        std::fs::create_dir_all(&profile).expect("recreate profile");
        write_profile_marker_atomic(&profile, &marker(session_key, &launched))
            .expect("write marker again");
        let replacement = launch_identity(999_997, 3, "replacement-uuid");
        let err = delete_profile_if_owned_and_stopped(
            &profile,
            session_key,
            &replacement,
            super::ProfileDeletionProof::RootOnly,
        )
        .expect_err("mismatched replacement refused");
        assert!(err.to_string().contains("marker no longer matches"));
        assert!(profile.exists(), "mismatched delete must preserve profile");
    }

    #[test]
    fn launch_group_profile_requires_retained_group_drain_authority() {
        let root = tempfile::tempdir().expect("profile root");
        let key = "group-profile";
        let profile = prepare_profile_dir_for_launch(root.path(), key).unwrap();
        let identity = launch_identity(999_998, 2, "group-launch");
        let mut owned = marker(key, &identity);
        owned.process_boundary = super::ProfileProcessBoundary::LaunchGroup;
        write_profile_marker_atomic(&profile, &owned).unwrap();
        let error = delete_profile_if_owned_and_stopped(
            &profile,
            key,
            &identity,
            super::ProfileDeletionProof::RootOnly,
        )
        .expect_err("root exit is not launch-group drain");
        assert!(error.to_string().contains("group drain not proven"));
        assert!(profile_marker_path(&profile).exists());
        assert!(profile.exists());
        let error = prepare_profile_dir_for_launch(root.path(), key)
            .expect_err("stale group marker cannot synthesize drain authority");
        assert!(error
            .to_string()
            .contains("no retained launch-group drain authority"));
        assert!(profile_marker_path(&profile).exists());
        assert!(profile.exists());
    }

    #[test]
    fn malformed_marker_is_refused_and_preserved() {
        let root = tempfile::tempdir().expect("temp root");
        let session_key = "scope-key";
        let profile = super::user_data_dir_for_key(root.path(), session_key);
        std::fs::create_dir_all(&profile).expect("create profile");
        std::fs::write(profile_marker_path(&profile), "{not json").expect("write malformed marker");

        let err = prepare_profile_dir_for_launch(root.path(), session_key)
            .expect_err("malformed refused");
        assert!(err.to_string().contains("malformed marker"));
        assert_eq!(PROFILE_MARKER_VERSION, 1);
        assert!(profile.exists(), "malformed profile must be preserved");
    }
}

#[cfg(test)]
mod lifecycle_hook_tests {
    //! Tests for the lifecycle-event sink — exercises only the manager
    //! plumbing that doesn't require a real chromium process. The "create
    //! emits exactly once" path is covered by the chrome-gated integration
    //! tests in `super::tests`.

    use super::{
        BrowserSession, BrowserSessionAudience, BrowserSessionLifecycleEvent,
        BrowserSessionLifecycleKind, BrowserSessionLifecycleSink, BrowserSessionManager,
    };
    use phoenix_core::work_scope::{
        EffectiveResourceAccess, ResourceAuthority, ResourceScopeKey, WorkScopeId,
    };
    use phoenix_time::Instant;
    use std::sync::Arc;
    use tokio::sync::RwLock;

    fn install_sink() -> (
        Arc<BrowserSessionManager>,
        tokio::sync::mpsc::UnboundedReceiver<BrowserSessionLifecycleEvent>,
    ) {
        let (tx, rx): (
            BrowserSessionLifecycleSink,
            tokio::sync::mpsc::UnboundedReceiver<BrowserSessionLifecycleEvent>,
        ) = tokio::sync::mpsc::unbounded_channel();
        (BrowserSessionManager::with_lifecycle_sink(Some(tx)), rx)
    }

    fn scope(id: &str) -> ResourceScopeKey {
        ResourceScopeKey::Work(WorkScopeId::parse(id).unwrap())
    }

    #[test]
    fn chrome_profiles_derive_from_the_resolved_phoenix_tmp_root() {
        let root = tempfile::tempdir().expect("temp root");
        let runtime_env =
            phoenix_core::runtime_env::PhoenixRuntimeEnvironment::with_root(root.path());
        let scope_key = "work:test-scope";

        let profile = super::user_data_dir_for_key(runtime_env.tmp_root(), scope_key);

        assert_eq!(profile.parent(), Some(runtime_env.tmp_root()));
        assert!(profile
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| name.starts_with(super::USER_DATA_DIR_PREFIX)));
        assert_eq!(
            super::user_data_dir_glob(&runtime_env),
            runtime_env.tmp_root().join("phoenix-chrome-*")
        );
        assert_eq!(
            profile,
            super::user_data_dir_for_key(runtime_env.tmp_root(), scope_key),
            "same session identity must keep deterministic profile reuse within one runtime root"
        );
        let other_root = tempfile::tempdir().expect("other temp root");
        let other_env =
            phoenix_core::runtime_env::PhoenixRuntimeEnvironment::with_root(other_root.path());
        assert_ne!(
            profile,
            super::user_data_dir_for_key(other_env.tmp_root(), scope_key),
            "matching scope IDs in isolated deployments must not share a Chrome profile"
        );
    }

    #[test]
    fn kill_attempt_result_is_immutable_across_retry() {
        let failed = super::KillAttempt::new();
        let retry = super::KillAttempt::new();

        assert!(failed.complete(Err("first attempt failed".to_string())));
        assert!(retry.complete(Ok(())));
        assert!(!failed.complete(Ok(())));

        assert!(matches!(
            failed.result(),
            Some(Err(error)) if error == "first attempt failed"
        ));
        assert!(matches!(retry.result(), Some(Ok(()))));
    }

    #[test]
    fn viewer_activity_distinguishes_initial_teardown_from_failed_retry() {
        assert!(BrowserSessionLifecycleKind::Active.viewer_active());
        assert!(BrowserSessionLifecycleKind::TeardownPending.viewer_active());
        assert!(!BrowserSessionLifecycleKind::TeardownRetryPending.viewer_active());
        assert!(!BrowserSessionLifecycleKind::TeardownFailed.viewer_active());
        assert!(!BrowserSessionLifecycleKind::Inactive.viewer_active());
    }

    #[tokio::test]
    async fn begin_retirement_fences_scope_admission_until_reopened() {
        let manager = Arc::new(BrowserSessionManager::default());
        let scope = scope("browser-retirement-fence");

        let permit = manager.begin_retirement(&scope).await;

        assert_eq!(permit.work_scope, scope);
        assert_eq!(permit.generation().get(), 1);
        assert!(permit.instances.is_empty());
        assert!(manager.is_retirement_fenced(&scope).await);
        assert!(matches!(
            manager.get_session(&scope).await,
            Err(super::BrowserError::RetirementFenced { work_scope }) if work_scope == scope
        ));

        manager.reopen_after_repair(&scope).await;
        assert!(!manager.is_retirement_fenced(&scope).await);
    }

    #[tokio::test]
    async fn begin_retirement_fences_actor_admission_until_reopened() {
        let manager = Arc::new(BrowserSessionManager::default());
        let scope = scope("browser-actor-retirement-fence");
        let actor = EffectiveResourceAccess::new("restricted-child", ResourceAuthority::Restricted);

        let permit = manager.begin_retirement_for_actor(&scope, &actor).await;

        assert_eq!(permit.work_scope, scope);
        assert_eq!(permit.generation().get(), 1);
        assert_eq!(
            permit.actor_session_key,
            Some(super::session_key(&scope, &actor))
        );
        assert!(permit.instances.is_empty());
        assert!(manager.is_retirement_fenced_for_actor(&scope, &actor).await);
        assert!(matches!(
            manager.get_session_for_actor(&scope, &actor).await,
            Err(super::BrowserError::RetirementFenced { work_scope }) if work_scope == scope
        ));

        manager.reopen_after_repair_for_actor(&scope, &actor).await;
        assert!(!manager.is_retirement_fenced_for_actor(&scope, &actor).await);
    }

    #[tokio::test]
    async fn existing_actor_lookup_rejects_scope_and_actor_retirement_fences() {
        let manager = BrowserSessionManager::default();
        let scope = scope("browser-existing-retirement-fence");
        let work_actor = EffectiveResourceAccess::new("owner", ResourceAuthority::Work);
        let restricted_actor =
            EffectiveResourceAccess::new("restricted", ResourceAuthority::Restricted);

        let scope_permit = manager.begin_retirement(&scope).await;
        assert!(matches!(
            manager.get_existing_for_actor(&scope, &work_actor).await,
            Err(super::BrowserError::RetirementFenced { work_scope }) if work_scope == scope
        ));
        manager.reopen_after_repair(&scope).await;

        let actor_permit = manager
            .begin_retirement_for_actor(&scope, &restricted_actor)
            .await;
        assert!(matches!(
            manager
                .get_existing_for_actor(&scope, &restricted_actor)
                .await,
            Err(super::BrowserError::RetirementFenced { work_scope }) if work_scope == scope
        ));

        assert_eq!(scope_permit.work_scope, scope);
        assert_eq!(actor_permit.work_scope, scope);
    }

    #[tokio::test]
    async fn retirement_permit_from_matching_foreign_fence_has_no_authority() {
        let issuer = Arc::new(BrowserSessionManager::default());
        let foreign = Arc::new(BrowserSessionManager::default());
        let scope = scope("browser-foreign-retirement-permit");
        let permit = issuer.begin_retirement(&scope).await;
        let matching_foreign_fence = foreign.begin_retirement(&scope).await;

        assert_eq!(permit.generation().get(), 1);
        assert_eq!(permit.generation(), matching_foreign_fence.generation());
        assert_ne!(permit, matching_foreign_fence);
        assert_eq!(
            foreign.verify_exact_absence(&permit).await,
            BrowserSessionManager::invalid_permit_outcome()
        );
        assert_eq!(
            foreign.complete_retirement(&permit).await,
            super::BrowserRetirementOutcome::Residual {
                reason: "browser retirement permit issuer or identity projection is invalid"
                    .to_string()
            }
        );
        foreign.reopen_after_permit(permit).await;
        assert!(issuer.is_retirement_fenced(&scope).await);
        assert!(foreign.is_retirement_fenced(&scope).await);
    }

    #[tokio::test]
    async fn mutated_retirement_projection_cannot_redirect_completion_or_reopen() {
        let manager = Arc::new(BrowserSessionManager::default());
        let original_scope = scope("browser-original-retirement-projection");
        let redirected_scope = scope("browser-redirected-retirement-projection");
        let mut permit = manager.begin_retirement(&original_scope).await;
        let _redirected_fence = manager.begin_retirement(&redirected_scope).await;
        permit.work_scope = redirected_scope.clone();

        assert_eq!(
            manager.complete_retirement(&permit).await,
            super::BrowserRetirementOutcome::Residual {
                reason: "browser retirement permit issuer or identity projection is invalid"
                    .to_string()
            }
        );
        manager.reopen_after_permit(permit).await;
        assert!(manager.is_retirement_fenced(&original_scope).await);
        assert!(manager.is_retirement_fenced(&redirected_scope).await);
    }

    #[tokio::test]
    async fn stale_retirement_generation_spoof_cannot_complete_or_reopen_newer_fence() {
        let manager = Arc::new(BrowserSessionManager::default());
        let scope = scope("browser-spoofed-retirement-generation");
        let mut stale = manager.begin_retirement(&scope).await;
        let current = manager.begin_retirement(&scope).await;
        assert_ne!(stale.generation, current.generation);
        stale.generation = current.generation;

        assert_eq!(
            manager.complete_retirement(&stale).await,
            super::BrowserRetirementOutcome::Residual {
                reason: "browser retirement permit issuer or identity projection is invalid"
                    .to_string()
            }
        );
        manager.reopen_after_permit(stale).await;
        assert!(manager.is_retirement_fenced(&scope).await);
    }

    #[tokio::test]
    async fn complete_retirement_verifies_absence_and_preserves_fence_until_reopened() {
        let manager = Arc::new(BrowserSessionManager::default());
        let scope = scope("browser-absence-verify");
        let permit = manager.begin_retirement(&scope).await;

        assert_eq!(
            manager.complete_retirement(&permit).await,
            super::BrowserRetirementOutcome::AbsenceVerified
        );
        assert!(manager.is_retirement_fenced(&scope).await);
        assert!(matches!(
            manager.get_session(&scope).await,
            Err(super::BrowserError::RetirementFenced { work_scope }) if work_scope == scope
        ));

        manager.reopen_after_repair(&scope).await;
        assert!(!manager.is_retirement_fenced(&scope).await);
    }

    #[tokio::test]
    async fn stale_scope_permit_must_not_clear_newer_fence() {
        let manager = Arc::new(BrowserSessionManager::default());
        let scope = scope("browser-stale-retirement");
        let stale = manager.begin_retirement(&scope).await;
        let current = manager.begin_retirement(&scope).await;

        assert_eq!(stale.generation().get(), 1);
        assert_eq!(current.generation().get(), 2);
        assert_eq!(
            manager.complete_retirement(&stale).await,
            super::BrowserRetirementOutcome::Residual {
                reason: "browser retirement generation is stale".to_string()
            }
        );
        assert!(manager.is_retirement_fenced(&scope).await);
        assert!(matches!(
            manager.get_session(&scope).await,
            Err(super::BrowserError::RetirementFenced { work_scope }) if work_scope == scope
        ));
    }

    #[tokio::test]
    async fn stale_teardown_reopen_resuming_after_newer_fence_is_a_noop() {
        let entered = Arc::new(tokio::sync::Notify::new());
        let release = Arc::new(tokio::sync::Notify::new());
        let mut manager = BrowserSessionManager::default();
        manager.set_reopen_permit_test_hook(Arc::clone(&entered), Arc::clone(&release));
        let manager = Arc::new(manager);
        let scope = scope("browser-stale-teardown-reopen");
        let stale = manager.begin_retirement(&scope).await;
        let reopening = {
            let manager = Arc::clone(&manager);
            tokio::spawn(async move { manager.reopen_after_permit(stale).await })
        };
        phoenix_time::timer::timeout(std::time::Duration::from_secs(1), entered.notified())
            .await
            .expect("stale reopen reached the deterministic barrier");

        let current = manager.begin_retirement(&scope).await;
        release.notify_one();
        reopening.await.expect("stale cancellation task");

        assert_eq!(current.generation().get(), 2);
        assert!(manager.is_retirement_fenced(&scope).await);
        assert!(matches!(
            manager.get_session(&scope).await,
            Err(super::BrowserError::RetirementFenced { work_scope }) if work_scope == scope
        ));
    }

    #[tokio::test]
    async fn completed_destination_retirement_rejects_preexisting_promotion_generation() {
        let manager = Arc::new(BrowserSessionManager::default());
        let scope = scope("browser-destination-retirement-generation");
        let work_actor = EffectiveResourceAccess::new("owner", ResourceAuthority::Work);
        let destination_key = super::session_key(&scope, &work_actor);
        let preexisting_generation = {
            let state = manager.state.read().await;
            BrowserSessionManager::retirement_generation(
                &state,
                &super::BrowserRetirementFenceKey::Session(destination_key.clone()),
            )
        };

        let permit = manager
            .begin_retirement_for_actor(&scope, &work_actor)
            .await;
        assert_eq!(
            manager.complete_retirement(&permit).await,
            super::BrowserRetirementOutcome::AbsenceVerified
        );
        manager.reopen_after_permit(permit).await;

        let state = manager.state.read().await;
        assert!(!BrowserSessionManager::destination_generation_is_current(
            &state,
            &destination_key,
            preexisting_generation,
        ));
        let current_generation = BrowserSessionManager::retirement_generation(
            &state,
            &super::BrowserRetirementFenceKey::Session(destination_key.clone()),
        );
        assert!(BrowserSessionManager::destination_generation_is_current(
            &state,
            &destination_key,
            current_generation,
        ));
    }

    #[tokio::test]
    async fn exact_browser_residual_cancellation_reopens_admission() {
        let manager = Arc::new(BrowserSessionManager::default());
        let scope = scope("browser-exact-cancel-reopen");
        let permit = manager.begin_retirement(&scope).await;
        assert_eq!(
            manager.complete_retirement(&permit).await,
            super::BrowserRetirementOutcome::AbsenceVerified
        );

        manager.reopen_after_permit(permit).await;

        assert!(!manager.is_retirement_fenced(&scope).await);
    }

    #[tokio::test]
    async fn shutdown_all_closes_session_admission() {
        let manager = BrowserSessionManager::new();
        manager.shutdown_all().await.expect("empty shutdown");

        let Err(error) = manager.get_session(&scope("after-shutdown")).await else {
            panic!("shutdown manager must reject new sessions");
        };
        assert!(error.to_string().contains("shutting down"));
    }

    /// `kill_session` on a manager that never had a session for this scope
    /// must not emit a lifecycle edge — the UI never saw the up-edge, so
    /// emitting a down-edge would falsely signal a transition.
    #[tokio::test]
    async fn kill_session_no_op_does_not_emit() {
        let (manager, mut rx) = install_sink();
        let scope = scope("conv-never-existed");
        manager
            .kill_session(&scope)
            .await
            .expect("browser shutdown");
        assert!(
            rx.try_recv().is_err(),
            "kill_session on absent scope must not emit a lifecycle event"
        );
        assert!(!manager.is_active(&scope).await);
    }

    fn real_chrome_lifecycle_tests_configured() -> bool {
        static INSTALL_SHIM: std::sync::Once = std::sync::Once::new();
        if std::env::var_os("PHOENIX_CHROME_EXECUTABLE").is_none() {
            return false;
        }
        INSTALL_SHIM.call_once(|| {
            let executable = std::env::var_os("PHOENIX_TEST_CHROME_SHIM_EXECUTABLE")
                .expect("real Chrome lifecycle tests require a matched Chrome exec shim");
            crate::process_group::ChromeExecShim::install_external_qualification_executable(
                std::path::Path::new(&executable),
            )
            .expect("install real Chrome lifecycle test shim");
        });
        true
    }

    #[tokio::test]
    async fn shutdown_all_waits_for_process_exit_and_profile_removal() {
        if !real_chrome_lifecycle_tests_configured() {
            return;
        }

        let scope = ResourceScopeKey::Work(WorkScopeId::new());
        let profile = super::user_data_dir_for_key(
            super::default_environment().tmp_root(),
            &scope.stable_key(),
        );
        let _ = std::fs::remove_dir_all(&profile);
        let manager = BrowserSessionManager::new();
        let session = manager.get_session(&scope).await.expect("launch browser");
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        assert!(session.read().await.owned_group.is_some());

        manager.shutdown_all().await.expect("browser shutdown");

        assert!(!manager.is_active(&scope).await);
        assert!(!std::path::Path::new(&profile).exists());
        assert!(
            session
                .write()
                .await
                .browser
                .try_wait()
                .expect("read browser process status")
                .is_some(),
            "shutdown_all returned before Chrome exited"
        );
    }

    #[tokio::test]
    async fn get_session_evicts_and_relaunches_after_chrome_process_exits() {
        if !real_chrome_lifecycle_tests_configured() {
            return;
        }

        let scope = ResourceScopeKey::Work(WorkScopeId::new());
        let manager = BrowserSessionManager::new();
        let first = manager.get_session(&scope).await.expect("launch first");
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        assert!(first.read().await.owned_group.is_some());
        let first_pid = first
            .read()
            .await
            .chrome_process()
            .expect("chrome process identity")
            .pid;

        // Kill only the root; retirement must drain the owned group before reaping it.
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        assert_eq!(
            unsafe { libc::kill(i32::try_from(first_pid).unwrap(), libc::SIGKILL) },
            0,
            "kill Chrome root"
        );
        phoenix_time::timer::timeout(std::time::Duration::from_secs(10), async {
            while first
                .write()
                .await
                .is_running()
                .expect("observe Chrome root")
            {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("observe killed Chrome root exit without reaping");
        assert!(
            first.write().await.is_dead(),
            "killed Chrome process must be detected as dead"
        );

        let second = manager
            .get_session(&scope)
            .await
            .expect("relaunch after Chrome exit");
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        assert!(second.read().await.owned_group.is_some());
        assert!(
            !Arc::ptr_eq(&first, &second),
            "dead session must be replaced with a fresh session"
        );
        let value: i64 = second
            .read()
            .await
            .page
            .evaluate("1 + 1")
            .await
            .expect("evaluate on relaunched session")
            .into_value()
            .expect("numeric result");
        assert_eq!(value, 2);

        manager.shutdown_all().await.expect("cleanup");
    }

    #[tokio::test]
    async fn get_session_evicts_and_relaunches_when_cdp_handler_exits() {
        if !real_chrome_lifecycle_tests_configured() {
            return;
        }

        let scope = ResourceScopeKey::Work(WorkScopeId::new());
        let manager = BrowserSessionManager::new();
        let first = manager.get_session(&scope).await.expect("launch first");
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        assert!(first.read().await.owned_group.is_some());

        first.read().await.handler_task.abort();
        let deadline = Instant::now() + std::time::Duration::from_secs(2);
        while Instant::now() < deadline {
            if first.write().await.is_dead() {
                break;
            }
            tokio::task::yield_now().await;
        }
        assert!(
            first.write().await.is_dead(),
            "finished CDP handler must mark session dead"
        );

        let second = manager
            .get_session(&scope)
            .await
            .expect("relaunch after CDP handler exit");
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        assert!(second.read().await.owned_group.is_some());
        assert!(
            !Arc::ptr_eq(&first, &second),
            "session with exited CDP handler must be replaced"
        );
        let value: i64 = second
            .read()
            .await
            .page
            .evaluate("2 + 3")
            .await
            .expect("evaluate on relaunched session")
            .into_value()
            .expect("numeric result");
        assert_eq!(value, 5);

        manager.shutdown_all().await.expect("cleanup");
    }

    /// `rekey_scope` on a manager with no session for `old` is a no-op:
    /// returns `false` and creates nothing under `new`. (The move and
    /// occupied-destination branches share the same map-level logic as the
    /// bash/tmux registries, which test those branches with constructible
    /// entries; a real `BrowserSession` needs a live chromium, so it cannot be
    /// staged here.)
    /// `is_active` must reflect the underlying `HashMap`. We can't create a
    /// real `BrowserSession` without chrome, so this just exercises the
    /// "absent" branch for both scope variants.
    #[tokio::test]
    async fn is_active_reflects_hashmap_membership() {
        let (manager, _rx) = install_sink();
        assert!(!manager.is_active(&scope("conv-1")).await);
        assert!(!manager.is_active(&scope("/tmp/wt-1")).await);
    }

    /// Distinct opaque work IDs and the structurally separate global terminal
    /// occupy disjoint resource namespaces.
    #[tokio::test]
    async fn is_active_disjoint_namespaces() {
        let (manager, _rx) = install_sink();
        let first = scope("opaque-a");
        let second = scope("opaque-b");
        let global = ResourceScopeKey::GlobalTerminal;
        assert!(!manager.is_active(&first).await);
        assert!(!manager.is_active(&second).await);
        assert!(!manager.is_active(&global).await);
        assert_ne!(first.stable_key(), second.stable_key());
        assert_ne!(first.stable_key(), global.stable_key());
        assert_ne!(second.stable_key(), global.stable_key());
    }

    #[test]
    fn restricted_actors_receive_isolated_keys_in_shared_scope() {
        let shared = scope("shared-work-scope");
        let work = EffectiveResourceAccess::new("work-parent", ResourceAuthority::Work);
        let restricted_a =
            EffectiveResourceAccess::new("explore-child-a", ResourceAuthority::Restricted);
        let restricted_b =
            EffectiveResourceAccess::new("explore-child-b", ResourceAuthority::Restricted);

        let work_key = super::session_key(&shared, &work);
        let first_child_key = super::session_key(&shared, &restricted_a);
        let sibling_key = super::session_key(&shared, &restricted_b);

        assert_ne!(work_key, first_child_key);
        assert_ne!(first_child_key, sibling_key);
        assert_eq!(first_child_key, super::session_key(&shared, &restricted_a));
    }

    #[test]
    fn actor_specific_stop_targets_only_restricted_actor_key() {
        let shared = scope("shared-stop-scope");
        let restricted_a =
            EffectiveResourceAccess::new("explore-child-a", ResourceAuthority::Restricted);
        let restricted_b =
            EffectiveResourceAccess::new("explore-child-b", ResourceAuthority::Restricted);
        assert_ne!(
            super::session_key(&shared, &restricted_a),
            super::session_key(&shared, &restricted_b)
        );
    }

    #[test]
    fn pre_rekey_explore_stop_targets_only_its_private_actor_key() {
        let shared = scope("pre-rekey-conversation-scope");
        let user_explore =
            EffectiveResourceAccess::new("user-explore", ResourceAuthority::Restricted);
        let same_user = EffectiveResourceAccess::new("user-explore", ResourceAuthority::Restricted);
        let private_sub_agent =
            EffectiveResourceAccess::new("explore-child", ResourceAuthority::Restricted);
        let work_actor = EffectiveResourceAccess::new("work-parent", ResourceAuthority::Work);

        assert_eq!(
            super::session_key(&shared, &user_explore),
            super::session_key(&shared, &same_user)
        );
        assert_ne!(
            super::session_key(&shared, &user_explore),
            super::session_key(&shared, &private_sub_agent)
        );
        assert_ne!(
            super::session_key(&shared, &user_explore),
            super::session_key(&shared, &work_actor)
        );
    }

    /// Test the full create-emit + kill-emit pair end-to-end using a
    /// hand-rolled `BrowserSession` substitute is not possible without a
    /// real chrome (the struct's fields require live `Browser` and `Page`
    /// values from chromiumoxide). This test instead directly exercises
    /// `emit_lifecycle` to confirm the sink wiring round-trips correctly.
    #[tokio::test]
    async fn emit_lifecycle_round_trips_through_sink() {
        let (manager, mut rx) = install_sink();
        let a = scope("conv-A");
        let b = scope("conv-B");
        manager.emit_lifecycle(
            &a,
            BrowserSessionAudience::Scope,
            BrowserSessionLifecycleKind::Active,
        );
        manager.emit_lifecycle(
            &a,
            BrowserSessionAudience::Scope,
            BrowserSessionLifecycleKind::Inactive,
        );
        manager.emit_lifecycle(
            &b,
            BrowserSessionAudience::Scope,
            BrowserSessionLifecycleKind::Active,
        );

        let e1 = rx.try_recv().expect("first event missing");
        assert_eq!(e1.work_scope, a);
        assert!(matches!(e1.kind, BrowserSessionLifecycleKind::Active));
        let e2 = rx.try_recv().expect("second event missing");
        assert_eq!(e2.work_scope, a);
        assert!(matches!(e2.kind, BrowserSessionLifecycleKind::Inactive));
        let e3 = rx.try_recv().expect("third event missing");
        assert_eq!(e3.work_scope, b);
        assert!(matches!(e3.kind, BrowserSessionLifecycleKind::Active));
        assert!(rx.try_recv().is_err(), "no more events expected");
    }

    /// When no sink is configured (`Default::default`), `emit_lifecycle` is
    /// a no-op — must not panic and must not allocate a phantom event.
    #[tokio::test]
    async fn emit_lifecycle_without_sink_is_no_op() {
        let manager = BrowserSessionManager::default();
        let scope = scope("conv-X");
        manager.emit_lifecycle(
            &scope,
            BrowserSessionAudience::Scope,
            BrowserSessionLifecycleKind::Active,
        );
        assert!(!manager.is_active(&scope).await);
    }

    /// Belt-and-braces: keep the unused-import lints quiet. `BrowserSession`
    /// / `RwLock` / `Instant` are pulled in for symmetry with future
    /// chrome-gated tests.
    #[allow(dead_code)]
    fn _phantom_uses(_b: Option<BrowserSession>, _r: Option<RwLock<()>>, _i: Option<Instant>) {}

    /// With no scope-liveness hook installed, every idle candidate is
    /// reapable — the historical age-only behavior must be preserved for the
    /// default / tool-level-test constructors.
    #[tokio::test]
    async fn filter_reapable_without_hook_reaps_all() {
        let manager = BrowserSessionManager::default();
        let candidates = vec![
            ("k1".to_string(), scope("conv-1"), None),
            ("k2".to_string(), scope("/tmp/wt-2"), None),
        ];
        let reap = manager.filter_reapable(candidates).await;
        assert_eq!(reap, vec!["k1".to_string(), "k2".to_string()]);
    }

    /// An idle session whose scope IS live is NOT reaped; an idle session
    /// whose scope is NOT live IS reaped. The hook stands in for the runtime's
    /// "does any non-terminal conversation resolve to this scope?" predicate.
    #[tokio::test]
    async fn filter_reapable_skips_live_scope_reaps_dead_scope() {
        let manager = BrowserSessionManager::default();
        let live = scope("alive");
        let dead = scope("abandoned");

        // Stub predicate: only `alive` is live.
        let live_key = live.stable_key();
        let hook: super::ScopeLivenessHook = Arc::new(
            move |scope: ResourceScopeKey, _restricted_creator: Option<String>| {
                let is_live = scope.stable_key() == live_key;
                Box::pin(async move { is_live }) as futures::future::BoxFuture<'static, bool>
            },
        );
        manager.set_scope_liveness_hook(hook);

        let candidates = vec![
            ("k-alive".to_string(), live, None),
            ("k-dead".to_string(), dead, None),
        ];
        let reap = manager.filter_reapable(candidates).await;

        // Live scope preserved, dead scope reaped.
        assert_eq!(
            reap,
            vec!["k-dead".to_string()],
            "live scope must be skipped, abandoned scope must be reaped"
        );
    }

    #[tokio::test]
    async fn filter_reapable_checks_restricted_creator_not_shared_scope() {
        let manager = BrowserSessionManager::default();
        let shared = scope("shared");
        let hook: super::ScopeLivenessHook = Arc::new(
            |_scope: ResourceScopeKey, restricted_creator: Option<String>| {
                Box::pin(async move { restricted_creator.as_deref() == Some("live-child") })
                    as futures::future::BoxFuture<'static, bool>
            },
        );
        manager.set_scope_liveness_hook(hook);

        let candidates = vec![
            ("live".into(), shared.clone(), Some("live-child".into())),
            ("done".into(), shared, Some("done-child".into())),
        ];

        assert_eq!(manager.filter_reapable(candidates).await, vec!["done"]);
    }

    /// `set_scope_liveness_hook` is set-once: the first install wins and a
    /// second call is a silent no-op (does not panic, does not replace).
    #[tokio::test]
    async fn scope_liveness_hook_is_set_once() {
        let manager = BrowserSessionManager::default();
        // First hook: everything live (nothing reapable).
        let first: super::ScopeLivenessHook = Arc::new(
            |_scope: ResourceScopeKey, _restricted_creator: Option<String>| {
                Box::pin(async { true }) as futures::future::BoxFuture<'static, bool>
            },
        );
        manager.set_scope_liveness_hook(first);
        // Second hook would say nothing is live — must be ignored.
        let second: super::ScopeLivenessHook = Arc::new(
            |_scope: ResourceScopeKey, _restricted_creator: Option<String>| {
                Box::pin(async { false }) as futures::future::BoxFuture<'static, bool>
            },
        );
        manager.set_scope_liveness_hook(second);

        let candidates = vec![("k".to_string(), scope("c"), None)];
        let reap = manager.filter_reapable(candidates).await;
        assert!(
            reap.is_empty(),
            "first hook (all-live) must win; second hook ignored"
        );
    }
}

#[cfg(test)]
mod console_level_tests {
    use super::ConsoleLevel;
    use chromiumoxide::cdp::js_protocol::runtime::ConsoleApiCalledType;

    /// All 18 CDP variants round-trip through the typed conversion to the
    /// canonical CDP wire identifier. If chromiumoxide adds a variant, the
    /// `From<ConsoleApiCalledType>` impl stops compiling — guaranteeing the
    /// "stringly-typed level" bug class cannot regress.
    #[test]
    fn from_cdp_total_and_canonical() {
        let cases = [
            (ConsoleApiCalledType::Log, "log"),
            (ConsoleApiCalledType::Debug, "debug"),
            (ConsoleApiCalledType::Info, "info"),
            (ConsoleApiCalledType::Warning, "warning"),
            (ConsoleApiCalledType::Error, "error"),
            (ConsoleApiCalledType::Dir, "dir"),
            (ConsoleApiCalledType::Dirxml, "dirxml"),
            (ConsoleApiCalledType::Table, "table"),
            (ConsoleApiCalledType::Trace, "trace"),
            (ConsoleApiCalledType::Clear, "clear"),
            (ConsoleApiCalledType::StartGroup, "startGroup"),
            (
                ConsoleApiCalledType::StartGroupCollapsed,
                "startGroupCollapsed",
            ),
            (ConsoleApiCalledType::EndGroup, "endGroup"),
            (ConsoleApiCalledType::Assert, "assert"),
            (ConsoleApiCalledType::Profile, "profile"),
            (ConsoleApiCalledType::ProfileEnd, "profileEnd"),
            (ConsoleApiCalledType::Count, "count"),
            (ConsoleApiCalledType::TimeEnd, "timeEnd"),
        ];
        for (cdp, expected) in cases {
            let level: ConsoleLevel = cdp.into();
            assert_eq!(level.as_str(), expected, "wrong wire form for {expected}");
        }
    }

    /// Wire serialization matches `as_str` so consumers downstream of
    /// `json!({"level": entry.level})` see the canonical identifier and not
    /// the `Debug` spelling the previous `format!("{:?}", …).to_lowercase()`
    /// produced (e.g. `"startgroup"` rather than CDP's `"startGroup"`).
    #[test]
    fn serializes_as_canonical_string() {
        let value = serde_json::to_value(ConsoleLevel::StartGroup).unwrap();
        assert_eq!(value, serde_json::Value::String("startGroup".into()));
        let value = serde_json::to_value(ConsoleLevel::Error).unwrap();
        assert_eq!(value, serde_json::Value::String("error".into()));
    }
}

#[cfg(test)]
mod console_arg_tests {
    use super::{extract_console_arg_text, truncate_unicode_safe, MAX_CAPTURE_ARG_BYTES};
    use chromiumoxide::cdp::js_protocol::runtime::RemoteObject;
    use serde_json::json;

    #[allow(clippy::needless_pass_by_value)]
    fn make_arg(value: Option<serde_json::Value>, description: Option<&str>) -> RemoteObject {
        serde_json::from_value(json!({
            "type": "string",
            "value": value,
            "description": description,
        }))
        .unwrap()
    }

    #[test]
    fn test_string_primitive() {
        let arg = make_arg(Some(json!("hello world")), None);
        assert_eq!(extract_console_arg_text(&arg), "hello world");
    }

    #[test]
    fn test_number_primitive() {
        let arg = make_arg(Some(json!(42)), None);
        assert_eq!(extract_console_arg_text(&arg), "42");
    }

    #[test]
    fn test_boolean_primitive() {
        let arg = make_arg(Some(json!(true)), None);
        assert_eq!(extract_console_arg_text(&arg), "true");
    }

    #[test]
    fn test_null_value() {
        // console.log(null): CDP sends description "null", value is absent (None after serde)
        let arg = make_arg(None, Some("null"));
        assert_eq!(extract_console_arg_text(&arg), "null");
    }

    #[test]
    fn test_json_object_in_value() {
        // When Chrome does serialize the value (e.g. simple JSON objects)
        let arg = make_arg(Some(json!({"foo": "bar"})), None);
        let result = extract_console_arg_text(&arg);
        assert!(result.contains("foo"), "Expected JSON, got: {result}");
        assert!(result.contains("bar"), "Expected JSON, got: {result}");
    }

    #[test]
    fn test_object_with_preview() {
        // console.log({foo: 'bar'}) — Chrome omits value but provides preview
        let arg: RemoteObject = serde_json::from_value(json!({
            "type": "object",
            "description": "Object",
            "preview": {
                "type": "object",
                "overflow": false,
                "properties": [
                    {"name": "foo", "type": "string", "value": "'bar'"}
                ]
            }
        }))
        .unwrap();
        let result = extract_console_arg_text(&arg);
        assert!(
            result.contains("foo"),
            "Expected property name, got: {result}"
        );
        assert!(
            result.contains("bar"),
            "Expected property value, got: {result}"
        );
        assert!(
            result.starts_with('{'),
            "Expected object notation: {result}"
        );
    }

    #[test]
    fn test_array_with_preview() {
        // console.log([1, 2, 3])
        let arg: RemoteObject = serde_json::from_value(json!({
            "type": "object",
            "subtype": "array",
            "description": "Array(3)",
            "preview": {
                "type": "object",
                "subtype": "array",
                "overflow": false,
                "properties": [
                    {"name": "0", "type": "number", "value": "1"},
                    {"name": "1", "type": "number", "value": "2"},
                    {"name": "2", "type": "number", "value": "3"}
                ]
            }
        }))
        .unwrap();
        let result = extract_console_arg_text(&arg);
        assert_eq!(result, "[1, 2, 3]");
    }

    #[test]
    fn test_object_overflow_in_preview() {
        let arg: RemoteObject = serde_json::from_value(json!({
            "type": "object",
            "description": "Object",
            "preview": {
                "type": "object",
                "overflow": true,
                "properties": [
                    {"name": "a", "type": "number", "value": "1"}
                ]
            }
        }))
        .unwrap();
        let result = extract_console_arg_text(&arg);
        assert!(
            result.contains('…'),
            "Expected overflow indicator: {result}"
        );
    }

    #[test]
    fn test_description_fallback_when_no_preview() {
        // Object with no preview — falls back to description
        let arg: RemoteObject = serde_json::from_value(json!({
            "type": "object",
            "description": "MyClass"
        }))
        .unwrap();
        assert_eq!(extract_console_arg_text(&arg), "MyClass");
    }

    #[test]
    fn test_short_string_not_truncated() {
        let arg = make_arg(Some(json!("hello")), None);
        assert_eq!(extract_console_arg_text(&arg), "hello");
    }

    #[test]
    fn test_memory_cap_applied_at_capture() {
        // Strings over MAX_CAPTURE_ARG_BYTES are capped in the buffer (memory protection)
        let huge = "x".repeat(MAX_CAPTURE_ARG_BYTES + 500);
        let arg = make_arg(Some(serde_json::Value::String(huge)), None);
        let result = extract_console_arg_text(&arg);
        assert!(
            result.len() <= MAX_CAPTURE_ARG_BYTES + 4,
            "Memory cap should apply"
        );
        assert!(result.ends_with('…'), "Should end with ellipsis");
    }

    #[test]
    fn test_moderate_string_not_capped() {
        // Strings under the display limit (500) pass through completely intact
        let medium = "a".repeat(600);
        let arg = make_arg(Some(serde_json::Value::String(medium.clone())), None);
        // 600 < MAX_CAPTURE_ARG_BYTES (10_000), so no cap applied
        assert_eq!(extract_console_arg_text(&arg), medium);
    }

    #[test]
    fn test_truncate_unicode_safe_ascii() {
        let s = "a".repeat(600);
        let result = truncate_unicode_safe(s, 500);
        assert!(result.ends_with('…'));
        assert!(result.len() <= 504); // 500 bytes + 3-byte ellipsis
    }

    #[test]
    fn test_truncate_unicode_safe_multibyte() {
        // Each '€' is 3 bytes; 167 of them = 501 bytes, just over the 500-byte limit
        let s = "€".repeat(167);
        let result = truncate_unicode_safe(s, 500);
        // Should cut at 166 chars (498 bytes) and append …
        assert!(result.ends_with('…'));
        assert!(
            !result.contains('\u{FFFD}'),
            "No replacement chars — unicode safe"
        );
        // The slice must be valid UTF-8
        let _ = result.as_str();
    }

    #[test]
    fn test_truncate_unicode_safe_fits_exactly() {
        let s = "hello".to_string();
        assert_eq!(truncate_unicode_safe(s.clone(), 5), s);
    }

    #[test]
    fn test_unserializable_undefined() {
        let arg: RemoteObject = serde_json::from_value(json!({
            "type": "undefined",
            "unserializableValue": "undefined"
        }))
        .unwrap();
        assert_eq!(extract_console_arg_text(&arg), "undefined");
    }
}
