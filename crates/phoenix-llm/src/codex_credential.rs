//! `ChatGPT` `OAuth` credential source bridged from the local `Codex` CLI.
//!
//! Reads `~/.phoenix-ide/codex-auth.json` (written by `codex login` against a `ChatGPT`
//! Plus/Pro/Team/Enterprise account), returns the access token for use with
//! the `ChatGPT`-backend Responses API at `https://chatgpt.com/backend-api/codex`,
//! and refreshes the token via the `OpenAI` `OAuth` endpoint when it nears expiry.
//!
//! Modelled after Simon Willison's `llm-openai-via-codex` plugin.
//!
//! # Wire details
//! - Refresh URL: `https://auth.openai.com/oauth/token`
//! - Client ID: `app_EMoamEEZ73f0CkXaXp7hrann`
//! - Grant: `refresh_token` with JSON body `{client_id, grant_type, refresh_token}`
//! - Backend URL: `https://chatgpt.com/backend-api/codex/responses`
//! - Per-request header: `chatgpt-account-id: <account_id>`

use crate::registry::{CredentialSource, RejectionRecovery, RejectionTerminal};
use base64::Engine;
use phoenix_core::runtime_env::PhoenixRuntimeEnvironment;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex as StdMutex, MutexGuard};
use tokio::sync::Mutex;

const REFRESH_URL: &str = "https://auth.openai.com/oauth/token";
const CLIENT_ID: &str = "app_EMoamEEZ73f0CkXaXp7hrann";
const REFRESH_SKEW_SECS: i64 = 30;
static AUTH_FILE_PUBLICATION: StdMutex<()> = StdMutex::new(());
pub const CODEX_BACKEND_URL: &str = "https://chatgpt.com/backend-api/codex/responses";
pub const CODEX_USAGE_URL: &str = "https://chatgpt.com/backend-api/wham/usage";

/// Context-window cap enforced by the ChatGPT-backend codex bridge,
/// regardless of the model's platform-API ceiling. Sourced from
/// `~/.codex/models_cache.json` — every gpt-5.x model lists `context_window:
/// 272000`, and the bridge returns `context_length_exceeded` past that point
/// even when the underlying model supports more (gpt-5.5 supports 1M via
/// the platform API). Applied at registry construction when the bridge route
/// is selected for an `OpenAI` model.
pub const CODEX_BRIDGE_CONTEXT_WINDOW: usize = 272_000;

#[derive(Debug, thiserror::Error)]
pub enum CodexAuthError {
    #[error("codex auth file not found at {0:?} — sign in with Codex from Phoenix first")]
    NotFound(PathBuf),
    #[error("expected auth_mode 'chatgpt' in {path:?}, got {found:?} — this provider only supports ChatGPT OAuth tokens")]
    WrongAuthMode {
        path: PathBuf,
        found: Option<String>,
    },
    #[error("no access_token in {0:?}")]
    NoAccessToken(PathBuf),
    #[error("Codex account changed before its model catalog was published")]
    AccountMismatch,
    #[error("Codex credential was replaced during refresh")]
    RefreshSuperseded,
    #[error("no refresh_token in {0:?} — sign in with Codex from Phoenix again")]
    NoRefreshToken(PathBuf),
    #[error(
        "refresh token rejected ({reason}) — sign in with Codex from Phoenix to re-authenticate"
    )]
    RefreshTokenInvalid { reason: String },
    #[error("token refresh failed: {0}")]
    RefreshFailed(String),
    #[error("io error on {path:?}: {err}")]
    Io { path: PathBuf, err: std::io::Error },
    #[error("json parse error in {path:?}: {err}")]
    ParseAuthFile {
        path: PathBuf,
        err: serde_json::Error,
    },
}

impl CodexAuthError {
    /// Whether only a human sign-in can repair this failure. Transient,
    /// superseded and I/O failures are not sign-in requests.
    fn requires_sign_in(&self) -> bool {
        match self {
            CodexAuthError::NotFound(_)
            | CodexAuthError::WrongAuthMode { .. }
            | CodexAuthError::NoAccessToken(_)
            | CodexAuthError::NoRefreshToken(_)
            | CodexAuthError::RefreshTokenInvalid { .. } => true,
            CodexAuthError::AccountMismatch
            | CodexAuthError::RefreshSuperseded
            | CodexAuthError::RefreshFailed(_)
            | CodexAuthError::Io { .. }
            | CodexAuthError::ParseAuthFile { .. } => false,
        }
    }
}

#[derive(Debug, Deserialize, Serialize, PartialEq)]
struct AuthFile {
    auth_mode: Option<String>,
    tokens: Option<AuthTokens>,
    last_refresh: Option<String>,
    #[serde(flatten)]
    other: serde_json::Map<String, serde_json::Value>,
}

#[derive(Debug, Deserialize, Serialize, PartialEq)]
struct AuthTokens {
    access_token: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    id_token: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    refresh_token: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    account_id: Option<String>,
    #[serde(flatten)]
    other: serde_json::Map<String, serde_json::Value>,
}

#[derive(Debug, Serialize)]
struct RefreshRequest<'a> {
    client_id: &'a str,
    grant_type: &'a str,
    refresh_token: &'a str,
}

#[derive(Debug, Deserialize)]
#[allow(clippy::struct_field_names)] // mirrors the OAuth response shape
struct RefreshResponse {
    #[serde(default)]
    access_token: Option<String>,
    #[serde(default)]
    id_token: Option<String>,
    #[serde(default)]
    refresh_token: Option<String>,
}

#[derive(Debug, Deserialize)]
struct RefreshError {
    error: Option<String>,
}

/// Return Phoenix's native Codex credential path when it exists.
#[must_use]
pub fn resolve_active_auth_path(env: &PhoenixRuntimeEnvironment) -> Option<PathBuf> {
    env.codex_auth_path()
        .exists()
        .then(|| env.codex_auth_path())
}

/// Read `auth.json` and validate it's a ChatGPT-mode file.
fn read_auth_file(path: &PathBuf) -> Result<AuthFile, CodexAuthError> {
    if !path.exists() {
        return Err(CodexAuthError::NotFound(path.clone()));
    }
    let bytes = std::fs::read(path).map_err(|err| CodexAuthError::Io {
        path: path.clone(),
        err,
    })?;
    let auth: AuthFile =
        serde_json::from_slice(&bytes).map_err(|err| CodexAuthError::ParseAuthFile {
            path: path.clone(),
            err,
        })?;
    if auth.auth_mode.as_deref() != Some("chatgpt") {
        return Err(CodexAuthError::WrongAuthMode {
            path: path.clone(),
            found: auth.auth_mode.clone(),
        });
    }
    Ok(auth)
}

/// Drop guard that removes a staging temp file if atomic publication fails before rename.
struct AuthTempFileGuard {
    path: Option<PathBuf>,
}

impl AuthTempFileGuard {
    fn new(path: PathBuf) -> Self {
        Self { path: Some(path) }
    }

    fn disarm(&mut self) {
        self.path = None;
    }
}

impl Drop for AuthTempFileGuard {
    fn drop(&mut self) {
        if let Some(path) = self.path.take() {
            let _ = std::fs::remove_file(path);
        }
    }
}

/// Error returned by [`write_auth_bytes_atomic`], distinguishing pre-rename
/// failures (old file untouched) from post-rename directory durability sync
/// failures (new credentials already published on disk).
#[derive(Debug)]
pub(crate) enum AuthWriteError {
    BeforeCommit(std::io::Error),
    DurabilitySyncFailed(std::io::Error),
}

impl std::fmt::Display for AuthWriteError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::BeforeCommit(err) => write!(f, "{err}"),
            Self::DurabilitySyncFailed(err) => {
                write!(
                    f,
                    "credentials written but directory durability sync failed: {err}"
                )
            }
        }
    }
}

#[cfg(unix)]
fn sync_auth_dir(dir: &Path) -> std::io::Result<()> {
    let target = if dir.as_os_str().is_empty() {
        Path::new(".")
    } else {
        dir
    };
    std::fs::File::open(target)?.sync_all()
}

#[cfg(not(unix))]
fn sync_auth_dir(_dir: &Path) -> std::io::Result<()> {
    Ok(())
}

/// Atomically write credential bytes to `path` with mode `0600` using a unique
/// sibling temp file (`O_CREAT | O_EXCL`), `sync_all`, `rename`, and parent
/// directory `fsync`. Cleans up the temp file on any pre-rename error so
/// credentials are never left behind on disk.
pub(crate) fn write_auth_bytes_atomic(path: &Path, bytes: &[u8]) -> Result<(), AuthWriteError> {
    write_auth_bytes_atomic_with_dir_sync(path, bytes, sync_auth_dir)
}

fn write_auth_bytes_atomic_with_dir_sync<F>(
    path: &Path,
    bytes: &[u8],
    mut dir_sync: F,
) -> Result<(), AuthWriteError>
where
    F: FnMut(&Path) -> std::io::Result<()>,
{
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));

    let mut missing_ancestors = Vec::new();
    let mut cursor = parent;
    while !cursor.exists() {
        missing_ancestors.push(cursor.to_path_buf());
        match cursor.parent().filter(|p| !p.as_os_str().is_empty()) {
            Some(next) => cursor = next,
            None => break,
        }
    }
    if !missing_ancestors.is_empty() {
        std::fs::create_dir_all(parent).map_err(AuthWriteError::BeforeCommit)?;
    }

    let tmp = parent.join(format!(".codex-auth-{}.tmp", uuid::Uuid::new_v4()));
    let mut guard = AuthTempFileGuard::new(tmp.clone());

    #[cfg(unix)]
    {
        use std::io::Write;
        use std::os::unix::fs::OpenOptionsExt;
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&tmp)
            .map_err(AuthWriteError::BeforeCommit)?;
        file.write_all(bytes)
            .map_err(AuthWriteError::BeforeCommit)?;
        file.sync_all().map_err(AuthWriteError::BeforeCommit)?;
    }
    #[cfg(not(unix))]
    {
        use std::io::Write;
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp)
            .map_err(AuthWriteError::BeforeCommit)?;
        file.write_all(bytes)
            .map_err(AuthWriteError::BeforeCommit)?;
        file.sync_all().map_err(AuthWriteError::BeforeCommit)?;
    }

    std::fs::rename(&tmp, path).map_err(AuthWriteError::BeforeCommit)?;
    guard.disarm();

    let sync_result = (|| -> std::io::Result<()> {
        dir_sync(parent)?;
        if let Some((_, intermediate_created)) = missing_ancestors.split_first() {
            for dir in intermediate_created {
                dir_sync(dir)?;
            }
        }
        if let Some(top_created) = missing_ancestors.last() {
            if let Some(existing_parent) = top_created.parent() {
                dir_sync(existing_parent)?;
            }
        }
        Ok(())
    })();
    if let Err(err) = sync_result {
        return Err(AuthWriteError::DurabilitySyncFailed(err));
    }
    Ok(())
}

/// Atomically write `auth.json` with mode 0600.
fn write_auth_file(path: &Path, auth: &AuthFile) -> Result<(), CodexAuthError> {
    let bytes = serde_json::to_vec_pretty(auth).map_err(|err| CodexAuthError::ParseAuthFile {
        path: path.to_path_buf(),
        err,
    })?;
    match write_auth_bytes_atomic(path, &bytes) {
        Ok(()) => Ok(()),
        Err(AuthWriteError::BeforeCommit(err)) => Err(CodexAuthError::Io {
            path: path.to_path_buf(),
            err,
        }),
        Err(AuthWriteError::DurabilitySyncFailed(err)) => {
            tracing::warn!(
                path = %path.display(),
                error = %err,
                "codex auth file committed on disk, but parent directory fsync failed"
            );
            Ok(())
        }
    }
}

pub(crate) fn lock_auth_file_publication() -> MutexGuard<'static, ()> {
    AUTH_FILE_PUBLICATION
        .lock()
        .expect("auth file publication mutex poisoned")
}

/// Remove Phoenix's native Codex credential.
///
/// # Errors
/// Returns the filesystem error if the file cannot be removed.
pub fn remove_auth_file(path: &Path) -> std::io::Result<()> {
    let _publication = lock_auth_file_publication();
    std::fs::remove_file(path)
}

fn publish_refresh(
    path: &PathBuf,
    mut previous: AuthFile,
    response: RefreshResponse,
) -> Result<(AuthFile, Option<phoenix_time::SystemTime>), CodexAuthError> {
    let _publication = lock_auth_file_publication();
    match read_auth_file(path) {
        Ok(current) if current == previous => {}
        Ok(_) | Err(CodexAuthError::NotFound(_)) => return Err(CodexAuthError::RefreshSuperseded),
        Err(error) => return Err(error),
    }
    apply_refresh_response(&mut previous, response);
    write_auth_file(path, &previous)?;
    Ok((previous, file_mtime(path)))
}

/// Decode a JWT's `exp` claim (seconds since epoch). Returns `None` for any parse failure.
fn jwt_exp(token: &str) -> Option<i64> {
    let payload_b64 = token.split('.').nth(1)?;
    // JWTs use URL-safe base64 without padding.
    let payload = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(payload_b64.as_bytes())
        .ok()?;
    let value: serde_json::Value = serde_json::from_slice(&payload).ok()?;
    value.get("exp").and_then(serde_json::Value::as_i64)
}

fn now_unix() -> i64 {
    phoenix_time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(0))
}

fn now_iso8601_utc() -> String {
    phoenix_time::utc_now()
        .format("%Y-%m-%dT%H:%M:%S+00:00")
        .to_string()
}

/// Call `OpenAI`'s `OAuth` token endpoint to refresh.
async fn refresh_tokens(refresh_token: &str) -> Result<RefreshResponse, CodexAuthError> {
    let body = RefreshRequest {
        client_id: CLIENT_ID,
        grant_type: "refresh_token",
        refresh_token,
    };
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(30))
        .build()
        .map_err(|e| CodexAuthError::RefreshFailed(format!("client build failed: {e}")))?;

    let response = client
        .post(REFRESH_URL)
        .header("Content-Type", "application/json")
        .json(&body)
        .send()
        .await
        .map_err(|e| CodexAuthError::RefreshFailed(format!("network error: {e}")))?;

    let status = response.status();
    let text = response
        .text()
        .await
        .map_err(|e| CodexAuthError::RefreshFailed(format!("read body failed: {e}")))?;

    if !status.is_success() {
        // Distinguish "user must re-login" from transient failures.
        let reason = serde_json::from_str::<RefreshError>(&text)
            .ok()
            .and_then(|e| e.error)
            .unwrap_or_default();
        if matches!(
            reason.as_str(),
            "refresh_token_expired" | "refresh_token_reused" | "refresh_token_invalidated"
        ) {
            return Err(CodexAuthError::RefreshTokenInvalid { reason });
        }
        // Don't put the response body in the error: the OAuth endpoint may
        // emit token-bearing payloads under malformed-success conditions, and
        // this error string ends up in `tracing::warn!` output. Log only what
        // is safe to log.
        return Err(CodexAuthError::RefreshFailed(format!(
            "HTTP {status} (body redacted)"
        )));
    }

    let parsed: RefreshResponse = serde_json::from_str(&text)
        .map_err(|e| CodexAuthError::RefreshFailed(format!("response parse: {e}")))?;
    // Reject success responses missing an access_token. Without this check,
    // `apply_refresh_response` would preserve the old (expired) token and the
    // service would happily keep using it.
    if parsed.access_token.as_deref().is_none_or(str::is_empty) {
        return Err(CodexAuthError::RefreshFailed(
            "OAuth endpoint returned success with empty/missing access_token".to_string(),
        ));
    }
    Ok(parsed)
}

#[derive(Debug, Clone)]
struct CachedToken {
    access_token: String,
    /// `exp` from the JWT, in seconds since epoch. May be `None` if unparseable —
    /// in that case we always treat it as expired and re-read the file.
    exp: Option<i64>,
    /// Mtime of `auth.json` when this entry was cached. On the next fetch we
    /// stat the file and force a re-read if the mtime has changed, so a
    /// `codex login` against a different account mid-session is picked up
    /// even if the previously-cached token is still within its `exp` window.
    file_mtime: Option<phoenix_time::SystemTime>,
}

/// State protected by the inner mutex. Holding the mutex through the entire
/// `fetch()` body serialises concurrent refreshes — the OAuth server rotates
/// refresh tokens and rejects replays as `refresh_token_reused`, so racing two
/// refreshes for the same expired token would fail one of them.
#[derive(Default)]
struct InnerState {
    cached: Option<CachedToken>,
    force_refresh: Option<ForceRefresh>,
    revoked: bool,
}

enum ForceRefresh {
    Unconditional,
    RejectedToken(String),
}

/// Return the file mtime, or `None` if it can't be read (the caller treats
/// `None` as "file changed" so a stat failure forces a re-read rather than
/// silently serving a stale cache).
fn file_mtime(path: &PathBuf) -> Option<phoenix_time::SystemTime> {
    std::fs::metadata(path).ok().and_then(|m| m.modified().ok())
}

/// Credential source for Phoenix's native `ChatGPT` OAuth session.
pub struct CodexCredential {
    auth_path: PathBuf,
    inner: Mutex<InnerState>,
    /// `account_id` mirrored from the most recent file read. Updated by
    /// `fetch()` so per-request callers (`account_id()`) see the current
    /// account after a native Codex login mid-session.
    account_id: StdMutex<Option<String>>,
    /// Most recent fetch failure message, surfaced via the `CredentialSource`
    /// `last_error_hint()` trait method so the UI shows actionable recovery
    /// guidance ("sign in with Codex from Phoenix") instead of the generic auth-failure
    /// message.
    last_error: StdMutex<Option<LastFailure>>,
}

/// The most recent fetch failure: its user-facing hint and whether that
/// failure explicitly needs a human sign-in.
struct LastFailure {
    hint: String,
    sign_in_required: bool,
}

/// Credential view pinned to the account whose model catalog populated a
/// registry generation. If the underlying auth file switches accounts before
/// the registry reload publishes that account's catalog, requests fail closed
/// instead of pairing one account's token with another account's model list.
pub(crate) struct AccountBoundCodexCredential {
    source: Arc<CodexCredential>,
    account_id: String,
}

impl AccountBoundCodexCredential {
    #[must_use]
    pub(crate) fn new(source: Arc<CodexCredential>, account_id: String) -> Option<Self> {
        (!account_id.trim().is_empty()).then_some(Self { source, account_id })
    }

    #[must_use]
    pub(crate) fn account_id(&self) -> &str {
        &self.account_id
    }
}

impl std::fmt::Debug for AccountBoundCodexCredential {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AccountBoundCodexCredential")
            .field("account_id", &"[redacted]")
            .finish_non_exhaustive()
    }
}

#[async_trait::async_trait]
impl CredentialSource for AccountBoundCodexCredential {
    async fn get(&self) -> Option<String> {
        self.source
            .get_for_account(Some(&self.account_id))
            .await
            .map(|(token, _)| token)
    }

    async fn invalidate(&self) -> bool {
        // The account-bound route must identify the bearer the provider rejected.
        false
    }

    async fn on_rejected(&self, rejected: &str) -> RejectionRecovery {
        const TERMINAL: RejectionRecovery =
            RejectionRecovery::Terminal(RejectionTerminal::NotRefreshable);
        let mut state = self.source.inner.lock().await;
        if self.source.account_id().as_deref() != Some(self.account_id.as_str()) {
            return TERMINAL;
        }
        let Some(cached) = state
            .cached
            .take_if(|cached| cached.access_token == rejected)
        else {
            return TERMINAL;
        };
        state.force_refresh = Some(ForceRefresh::RejectedToken(cached.access_token));
        RejectionRecovery::RetryNow
    }

    async fn sign_in_required(&self) -> bool {
        self.source.sign_in_required().await
    }

    async fn last_error_hint(&self) -> Option<String> {
        self.source.last_error_hint().await
    }
}

impl std::fmt::Debug for CodexCredential {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CodexCredential")
            .field("auth_path", &self.auth_path)
            .field("inner", &"[redacted]")
            .field(
                "account_id",
                &self.account_id.lock().ok().map(|g| g.is_some()),
            )
            .field(
                "last_error",
                &self.last_error.lock().ok().map(|g| g.is_some()),
            )
            .finish()
    }
}

impl CodexCredential {
    #[must_use]
    pub fn new(auth_path: PathBuf) -> Self {
        Self {
            auth_path,
            inner: Mutex::new(InnerState::default()),
            account_id: StdMutex::new(None),
            last_error: StdMutex::new(None),
        }
    }

    /// Read `auth.json` once at construction and pull the `account_id` for header injection.
    /// Returns the credential plus the `account_id` (caller wires it into `chatgpt-account-id`).
    ///
    /// # Errors
    /// Returns a [`CodexAuthError`] if `auth.json` is missing, is not a valid
    /// ChatGPT-mode file, or carries no (or an empty) access token.
    pub fn load(auth_path: PathBuf) -> Result<(Arc<Self>, Option<String>), CodexAuthError> {
        let auth = read_auth_file(&auth_path)?;
        let tokens = auth
            .tokens
            .as_ref()
            .ok_or_else(|| CodexAuthError::NoAccessToken(auth_path.clone()))?;
        if tokens.access_token.is_empty() {
            return Err(CodexAuthError::NoAccessToken(auth_path.clone()));
        }
        let account_id = tokens.account_id.clone();
        let cred = Arc::new(Self::new(auth_path));
        if let Ok(mut guard) = cred.account_id.lock() {
            (*guard).clone_from(&account_id);
        }
        Ok((cred, account_id))
    }

    /// Snapshot the current `account_id` without forcing a file read.
    pub fn account_id(&self) -> Option<String> {
        self.account_id.lock().ok().and_then(|g| g.clone())
    }

    /// Read the on-disk `id_token` without instantiating a credential. Used by
    /// the login preflight to extract human-friendly identity claims (email,
    /// name) for the sidebar account chip without exposing the JWT itself
    /// or coupling the API layer to the on-disk schema.
    #[must_use]
    pub fn read_id_token(auth_path: &PathBuf) -> Option<String> {
        let auth = read_auth_file(auth_path).ok()?;
        auth.tokens.and_then(|t| t.id_token)
    }

    /// Acquire a valid access token, refreshing if needed. The mutex is held
    /// for the full body so concurrent callers that arrive with an expired
    /// token serialise behind a single refresh — the second caller sees the
    /// freshly-cached token and returns without issuing its own refresh.
    ///
    /// A failed refresh keeps the refresh requirement for the rejected token.
    async fn fetch(
        &self,
        expected_account: Option<&str>,
    ) -> Result<(String, Option<String>), CodexAuthError> {
        let mut state = self.inner.lock().await;
        if state.revoked {
            return Err(CodexAuthError::RefreshFailed(
                "credential signed out".to_string(),
            ));
        }
        let current_mtime = file_mtime(&self.auth_path);

        // Recheck the file's mtime before handing out a cached token.
        if state.force_refresh.is_none() {
            if let Some(c) = state.cached.as_ref() {
                if c.file_mtime == current_mtime {
                    if let Some(exp) = c.exp {
                        if now_unix() < exp - REFRESH_SKEW_SECS {
                            let account_id = self.account_id();
                            check_account(expected_account, account_id.as_deref())?;
                            return Ok((c.access_token.clone(), account_id));
                        }
                    }
                }
            }
        }

        let (auth, post_read_mtime) = {
            let _publication = lock_auth_file_publication();
            (
                read_auth_file(&self.auth_path)?,
                file_mtime(&self.auth_path),
            )
        };
        let tokens = auth
            .tokens
            .as_ref()
            .ok_or_else(|| CodexAuthError::NoAccessToken(self.auth_path.clone()))?;

        check_account(expected_account, tokens.account_id.as_deref())?;
        if let Ok(mut guard) = self.account_id.lock() {
            (*guard).clone_from(&tokens.account_id);
        }

        // A bearer rejected before its JWT expiry still needs a refresh.
        let forced = match &state.force_refresh {
            None => false,
            Some(ForceRefresh::Unconditional) => true,
            Some(ForceRefresh::RejectedToken(rejected)) => rejected == &tokens.access_token,
        };
        if !forced {
            if let Some(exp_unix) = jwt_exp(&tokens.access_token) {
                if now_unix() < exp_unix - REFRESH_SKEW_SECS {
                    let token = tokens.access_token.clone();
                    state.cached = Some(CachedToken {
                        access_token: token.clone(),
                        exp: Some(exp_unix),
                        file_mtime: post_read_mtime,
                    });
                    state.force_refresh = None;
                    return Ok((token, tokens.account_id.clone()));
                }
            }
        }

        let refresh_token = tokens
            .refresh_token
            .clone()
            .filter(|s| !s.is_empty())
            .ok_or_else(|| CodexAuthError::NoRefreshToken(self.auth_path.clone()))?;

        tracing::info!("codex_credential: refreshing access token");
        let new_tokens = refresh_tokens(&refresh_token).await?;
        let publication = publish_refresh(&self.auth_path, auth, new_tokens);
        if matches!(publication, Err(CodexAuthError::RefreshSuperseded)) {
            state.cached = None;
            state.force_refresh = None;
        }
        let (auth, published_mtime) = publication?;

        let new_token = auth
            .tokens
            .as_ref()
            .map(|t| t.access_token.clone())
            .unwrap_or_default();
        let new_exp = jwt_exp(&new_token);
        state.cached = Some(CachedToken {
            access_token: new_token.clone(),
            exp: new_exp,
            file_mtime: published_mtime,
        });
        // Successful refresh — clear the force_refresh flag set by invalidate().
        state.force_refresh = None;
        let account_id = auth
            .tokens
            .as_ref()
            .and_then(|tokens| tokens.account_id.clone());
        Ok((new_token, account_id))
    }

    pub async fn revoke(&self) {
        let mut state = self.inner.lock().await;
        state.revoked = true;
        state.cached = None;
    }

    pub async fn get_with_account_id(&self) -> Option<(String, Option<String>)> {
        self.get_for_account(None).await
    }

    async fn get_for_account(
        &self,
        expected_account: Option<&str>,
    ) -> Option<(String, Option<String>)> {
        match self.fetch(expected_account).await {
            Ok(snapshot) => {
                if let Ok(mut guard) = self.last_error.lock() {
                    *guard = None;
                }
                Some(snapshot)
            }
            Err(error) => {
                let failure = LastFailure {
                    hint: error_hint(&error),
                    sign_in_required: error.requires_sign_in(),
                };
                tracing::warn!(%error, "codex_credential: get() failed");
                if let Ok(mut guard) = self.last_error.lock() {
                    *guard = Some(failure);
                }
                None
            }
        }
    }
}

fn check_account(expected: Option<&str>, actual: Option<&str>) -> Result<(), CodexAuthError> {
    if expected.is_some() && expected != actual {
        return Err(CodexAuthError::AccountMismatch);
    }
    Ok(())
}

/// Apply a refresh response to an in-memory `AuthFile`, preserving any
/// non-rotated token fields and stamping `last_refresh`. Pure so it can be
/// unit-tested without a live OAuth endpoint.
fn apply_refresh_response(auth: &mut AuthFile, response: RefreshResponse) {
    if let Some(tokens) = auth.tokens.as_mut() {
        if let Some(at) = response.access_token {
            tokens.access_token = at;
        }
        if let Some(it) = response.id_token {
            tokens.id_token = Some(it);
        }
        if let Some(rt) = response.refresh_token {
            tokens.refresh_token = Some(rt);
        }
    }
    auth.last_refresh = Some(now_iso8601_utc());
}

/// Convert a `CodexAuthError` into a short, user-actionable hint string for
/// `LlmAuth::resolve()` to display. Pure mapping — keeps the trait method
/// non-async and avoids holding any locks while formatting.
fn error_hint(err: &CodexAuthError) -> String {
    match err {
        CodexAuthError::NotFound(_) => {
            "ChatGPT credentials not found at ~/.phoenix-ide/codex-auth.json — sign in with Codex from Phoenix".to_string()
        }
        CodexAuthError::WrongAuthMode { .. } => {
            "~/.phoenix-ide/codex-auth.json is in API-key mode, not ChatGPT — sign in with Codex from Phoenix to switch"
                .to_string()
        }
        CodexAuthError::AccountMismatch => {
            "Codex account changed — retry after Phoenix finishes updating its model routes".to_string()
        }
        CodexAuthError::RefreshSuperseded => {
            "Codex sign-in changed during token refresh. Retry with the current credential.".to_string()
        }
        CodexAuthError::NoAccessToken(_) | CodexAuthError::NoRefreshToken(_) => {
            "Codex credentials are missing fields — sign in with Codex from Phoenix to refresh".to_string()
        }
        CodexAuthError::RefreshTokenInvalid { reason } => {
            format!(
                "ChatGPT refresh token rejected ({reason}) — sign in with Codex from Phoenix to re-authenticate"
            )
        }
        CodexAuthError::RefreshFailed(msg) => {
            format!("ChatGPT token refresh failed: {msg}")
        }
        CodexAuthError::Io { err, .. } => {
            format!("Could not read ~/.phoenix-ide/codex-auth.json: {err}")
        }
        CodexAuthError::ParseAuthFile { err, .. } => {
            format!("~/.phoenix-ide/codex-auth.json is malformed: {err}")
        }
    }
}

#[async_trait::async_trait]
impl CredentialSource for CodexCredential {
    async fn get(&self) -> Option<String> {
        self.get_with_account_id().await.map(|(token, _)| token)
    }

    async fn invalidate(&self) -> bool {
        // Always set force_refresh so the next fetch() rotates via the refresh
        // token, even if `cached` was empty (e.g. the previous fetch failed
        // before populating it) or the JWT `exp` is still in the future. The
        // caller relies on a true return for retry; we return true whenever
        // force_refresh was newly set OR a cache existed.
        let mut state = self.inner.lock().await;
        let had_cache = state.cached.take().is_some();
        let was_already_forced = state.force_refresh.is_some();
        state.force_refresh = Some(ForceRefresh::Unconditional);
        had_cache || !was_already_forced
    }

    async fn on_rejected(&self, _rejected: &str) -> RejectionRecovery {
        if self.invalidate().await {
            RejectionRecovery::RetryNow
        } else {
            RejectionRecovery::Terminal(RejectionTerminal::NotRefreshable)
        }
    }

    async fn sign_in_required(&self) -> bool {
        self.last_error
            .lock()
            .ok()
            .is_some_and(|g| g.as_ref().is_some_and(|failure| failure.sign_in_required))
    }

    async fn last_error_hint(&self) -> Option<String> {
        self.last_error
            .lock()
            .ok()
            .and_then(|g| g.as_ref().map(|failure| failure.hint.clone()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use base64::engine::general_purpose::URL_SAFE_NO_PAD;

    fn fake_jwt(exp: i64) -> String {
        let header = URL_SAFE_NO_PAD.encode(br#"{"alg":"none"}"#);
        let payload = URL_SAFE_NO_PAD.encode(format!(r#"{{"exp":{exp}}}"#).as_bytes());
        format!("{header}.{payload}.")
    }

    #[test]
    fn jwt_exp_extracts_exp_claim() {
        assert_eq!(jwt_exp(&fake_jwt(1_700_000_000)), Some(1_700_000_000));
    }

    #[test]
    fn jwt_exp_returns_none_for_garbage() {
        assert_eq!(jwt_exp("not.a.jwt"), None);
        assert_eq!(jwt_exp("nodot"), None);
    }

    #[test]
    fn read_auth_file_rejects_wrong_auth_mode() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("auth.json");
        std::fs::write(
            &path,
            br#"{"auth_mode":"apikey","tokens":{"access_token":"x"}}"#,
        )
        .unwrap();
        let err = read_auth_file(&path).unwrap_err();
        assert!(matches!(err, CodexAuthError::WrongAuthMode { .. }));
    }

    #[test]
    fn read_auth_file_accepts_chatgpt_mode() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("auth.json");
        std::fs::write(
            &path,
            br#"{"auth_mode":"chatgpt","tokens":{"access_token":"x","refresh_token":"r","account_id":"acc-1"}}"#,
        )
        .unwrap();
        let auth = read_auth_file(&path).unwrap();
        assert_eq!(auth.auth_mode.as_deref(), Some("chatgpt"));
        let tokens = auth.tokens.unwrap();
        assert_eq!(tokens.access_token, "x");
        assert_eq!(tokens.refresh_token.as_deref(), Some("r"));
        assert_eq!(tokens.account_id.as_deref(), Some("acc-1"));
    }

    #[test]
    fn write_auth_file_round_trips_and_preserves_unknown_fields() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("auth.json");
        let original = br#"{"auth_mode":"chatgpt","extra_field":"keep_me","tokens":{"access_token":"x","refresh_token":"r","account_id":"acc-1","custom":"k"}}"#;
        std::fs::write(&path, original).unwrap();
        let auth = read_auth_file(&path).unwrap();
        write_auth_file(&path, &auth).unwrap();
        let written = std::fs::read_to_string(&path).unwrap();
        assert!(written.contains("extra_field"));
        assert!(written.contains("keep_me"));
        assert!(written.contains("custom"));
        let entries: Vec<_> = std::fs::read_dir(dir.path())
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(entries.len(), 1, "must not leave staging temp files behind");
    }

    #[test]
    fn write_auth_bytes_atomic_cleans_temp_file_when_rename_target_is_directory() {
        let dir = tempfile::tempdir().unwrap();
        let target_dir = dir.path().join("auth-as-dir");
        std::fs::create_dir(&target_dir).unwrap();

        let err = write_auth_bytes_atomic(&target_dir, br#"{"secret":"token"}"#)
            .expect_err("renaming a file over a directory must fail");
        assert!(matches!(err, AuthWriteError::BeforeCommit(_)));
        let leftovers: Vec<_> = std::fs::read_dir(dir.path())
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .filter(|name| name.to_string_lossy().starts_with(".codex-auth-"))
            .collect();
        assert!(
            leftovers.is_empty(),
            "staging temp file leaked after failed rename: {leftovers:?}"
        );
    }

    #[test]
    fn write_auth_bytes_atomic_reports_post_rename_sync_failure_distinctly() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("auth.json");
        let err = write_auth_bytes_atomic_with_dir_sync(&path, br#"{"token":"v2"}"#, |_| {
            Err(std::io::Error::other("injected dir fsync EIO"))
        })
        .expect_err("post-rename dir sync failure must surface");
        assert!(matches!(err, AuthWriteError::DurabilitySyncFailed(_)));
        assert_eq!(std::fs::read_to_string(&path).unwrap(), r#"{"token":"v2"}"#);
    }

    #[test]
    fn refresh_publication_preserves_new_sign_in_and_sign_out() {
        use crate::codex_login::{self, LoginResult};
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("auth.json");
        let sign_in = |token: &str| {
            codex_login::write_auth_file(
                &path,
                &LoginResult {
                    id_token: "id".into(),
                    access_token: token.into(),
                    refresh_token: "refresh".into(),
                    account_id: Some("same-account".into()),
                    auth_path: path.clone(),
                },
            )
            .unwrap();
        };
        let completed_refresh = || RefreshResponse {
            access_token: Some("late-refresh".into()),
            id_token: None,
            refresh_token: Some("rotated".into()),
        };

        sign_in("first-sign-in");
        let original = read_auth_file(&path).unwrap();
        sign_in("second-sign-in");
        assert!(matches!(
            publish_refresh(&path, original, completed_refresh()),
            Err(CodexAuthError::RefreshSuperseded)
        ));
        let current = read_auth_file(&path).unwrap();
        assert_eq!(
            current.tokens.as_ref().unwrap().access_token,
            "second-sign-in"
        );
        remove_auth_file(&path).unwrap();
        assert!(matches!(
            publish_refresh(&path, current, completed_refresh()),
            Err(CodexAuthError::RefreshSuperseded)
        ));
        assert!(!path.exists());
    }

    #[test]
    fn only_failures_that_need_a_human_request_sign_in() {
        let path = || PathBuf::from("auth.json");
        assert!(CodexAuthError::NotFound(path()).requires_sign_in());
        assert!(CodexAuthError::NoRefreshToken(path()).requires_sign_in());
        assert!(CodexAuthError::RefreshTokenInvalid {
            reason: "revoked".into()
        }
        .requires_sign_in());
        assert!(!CodexAuthError::AccountMismatch.requires_sign_in());
        assert!(!CodexAuthError::RefreshSuperseded.requires_sign_in());
        assert!(!CodexAuthError::RefreshFailed("503".into()).requires_sign_in());
        assert!(!CodexAuthError::Io {
            path: path(),
            err: std::io::Error::other("disk"),
        }
        .requires_sign_in());
    }

    #[tokio::test]
    async fn missing_auth_file_reports_sign_in_required_through_the_source() {
        let dir = tempfile::tempdir().unwrap();
        let credential = CodexCredential::new(dir.path().join("absent.json"));
        assert!(!credential.sign_in_required().await, "nothing failed yet");
        assert!(credential.get().await.is_none());
        assert!(credential.sign_in_required().await);
        assert!(credential
            .last_error_hint()
            .await
            .unwrap()
            .contains("sign in with Codex from Phoenix"));
    }

    #[tokio::test]
    async fn load_returns_account_id() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("auth.json");
        let jwt = fake_jwt(now_unix() + 3600);
        let body = format!(
            r#"{{"auth_mode":"chatgpt","tokens":{{"access_token":"{jwt}","refresh_token":"r","account_id":"acc-xyz"}}}}"#
        );
        std::fs::write(&path, body).unwrap();
        let (_cred, account_id) = CodexCredential::load(path).unwrap();
        assert_eq!(account_id.as_deref(), Some("acc-xyz"));
    }

    #[tokio::test]
    async fn fetch_returns_cached_token_when_unexpired() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("auth.json");
        let jwt = fake_jwt(now_unix() + 3600);
        let body = format!(
            r#"{{"auth_mode":"chatgpt","tokens":{{"access_token":"{jwt}","refresh_token":"r","account_id":"a"}}}}"#
        );
        std::fs::write(&path, body).unwrap();
        let (cred, _) = CodexCredential::load(path).unwrap();
        let token = cred.get().await.unwrap();
        assert_eq!(token, jwt);
    }

    #[tokio::test]
    async fn account_bound_credential_rejects_source_account_mismatch() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("auth.json");
        let first_jwt = fake_jwt(now_unix() + 3600);
        std::fs::write(
            &path,
            format!(
                r#"{{"auth_mode":"chatgpt","tokens":{{"access_token":"{first_jwt}","refresh_token":"r","account_id":"account-a"}}}}"#
            ),
        )
        .unwrap();
        let (credential, account_id) = CodexCredential::load(path.clone()).unwrap();
        let bound = AccountBoundCodexCredential::new(credential, account_id.unwrap()).unwrap();
        assert_eq!(bound.get().await.as_deref(), Some(first_jwt.as_str()));

        let second_jwt = fake_jwt(now_unix() + 7200);
        std::fs::write(
            &path,
            format!(
                r#"{{"auth_mode":"chatgpt","tokens":{{"access_token":"{second_jwt}","refresh_token":"r","account_id":"account-b"}}}}"#
            ),
        )
        .unwrap();
        std::fs::File::options()
            .write(true)
            .open(&path)
            .unwrap()
            .set_modified(std::time::UNIX_EPOCH)
            .unwrap();
        assert_eq!(bound.get().await, None);
        assert_eq!(
            bound.source.get().await.as_deref(),
            Some(second_jwt.as_str())
        );
        assert_eq!(
            bound.on_rejected(&first_jwt).await,
            RejectionRecovery::Terminal(RejectionTerminal::NotRefreshable)
        );
        assert_eq!(bound.account_id(), "account-a");
    }

    #[tokio::test]
    async fn account_bound_rejection_forces_refresh_only_for_the_rejected_bearer() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("auth.json");
        let write_token = |token: &str, account: &str| {
            // Replace the file with a distinct mtime so cache behavior is deterministic.
            let file = std::fs::File::create(&path).unwrap();
            serde_json::to_writer(
                &file,
                &serde_json::json!({
                    "auth_mode": "chatgpt",
                    "tokens": { "access_token": token, "account_id": account },
                }),
            )
            .unwrap();
            let timestamp = std::time::UNIX_EPOCH
                + std::time::Duration::from_secs(u64::try_from(jwt_exp(token).unwrap()).unwrap());
            file.set_modified(timestamp).unwrap();
        };
        let bearer = fake_jwt(now_unix() + 3600);
        write_token(&bearer, "account-a");
        let (source, _) = CodexCredential::load(path.clone()).unwrap();
        let bound =
            AccountBoundCodexCredential::new(Arc::clone(&source), "account-a".into()).unwrap();

        assert_eq!(bound.get().await.as_deref(), Some(bearer.as_str()));
        assert_eq!(
            bound.on_rejected(&bearer).await,
            RejectionRecovery::RetryNow
        );
        assert!(bound.get().await.is_none());
        assert!(matches!(
            source.fetch(Some("account-a")).await,
            Err(CodexAuthError::NoRefreshToken(_))
        ));

        let renewed = fake_jwt(now_unix() + 7200);
        write_token(&renewed, "account-a");
        assert_eq!(bound.get().await.as_deref(), Some(renewed.as_str()));
        assert_eq!(
            bound.on_rejected(&bearer).await,
            RejectionRecovery::Terminal(RejectionTerminal::NotRefreshable)
        );
        assert_eq!(bound.get().await.as_deref(), Some(renewed.as_str()));

        assert_eq!(
            bound.on_rejected(&renewed).await,
            RejectionRecovery::RetryNow
        );
        let other = fake_jwt(now_unix() + 10_800);
        write_token(&other, "account-b");
        assert!(matches!(
            source.fetch(Some("account-a")).await,
            Err(CodexAuthError::AccountMismatch)
        ));
        assert_eq!(source.get().await.as_deref(), Some(other.as_str()));
    }

    #[tokio::test]
    async fn unbound_credential_can_load_without_account_identity() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("auth.json");
        let jwt = fake_jwt(now_unix() + 3600);
        std::fs::write(
            &path,
            format!(
                r#"{{"auth_mode":"chatgpt","tokens":{{"access_token":"{jwt}","refresh_token":"r"}}}}"#
            ),
        )
        .unwrap();
        let (credential, account_id) = CodexCredential::load(path).unwrap();
        assert!(account_id.is_none());
        assert_eq!(credential.get().await.as_deref(), Some(jwt.as_str()));
    }

    #[tokio::test]
    async fn invalidate_clears_cache() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("auth.json");
        let jwt = fake_jwt(now_unix() + 3600);
        let body = format!(
            r#"{{"auth_mode":"chatgpt","tokens":{{"access_token":"{jwt}","refresh_token":"r","account_id":"a"}}}}"#
        );
        std::fs::write(&path, body).unwrap();
        let (cred, _) = CodexCredential::load(path).unwrap();
        let _ = cred.get().await;
        assert!(cred.invalidate().await);
        // Subsequent invalidate is a no-op once cache is cleared and force_refresh already set.
        assert!(!cred.invalidate().await);
    }

    /// After `invalidate()` (e.g. on a 401), the next fetch must rotate via the
    /// refresh token even if the cached JWT's `exp` claim is still in the
    /// future — otherwise a server-side revocation would never get replaced.
    /// We observe the rotation attempt by removing the `refresh_token` from the
    /// file: the second `get()` should fail with `NoRefreshToken`, proving we
    /// reached the refresh branch instead of returning the (revoked) token.
    #[tokio::test]
    async fn invalidate_forces_refresh_even_if_jwt_still_fresh() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("auth.json");
        let jwt = fake_jwt(now_unix() + 3600);
        let body = format!(
            r#"{{"auth_mode":"chatgpt","tokens":{{"access_token":"{jwt}","account_id":"a"}}}}"#
        );
        std::fs::write(&path, body).unwrap();
        let (cred, _) = CodexCredential::load(path).unwrap();

        // First call succeeds via the JWT-still-fresh shortcut.
        assert_eq!(cred.get().await.as_deref(), Some(jwt.as_str()));

        // After invalidate, force_refresh skips the shortcut and reaches the
        // refresh path, which fails because no refresh_token is present.
        cred.invalidate().await;
        assert!(cred.get().await.is_none());
        let err = cred.fetch(None).await.unwrap_err();
        assert!(matches!(err, CodexAuthError::NoRefreshToken(_)));
    }

    #[test]
    fn apply_refresh_response_rotates_all_three_tokens() {
        let mut auth = AuthFile {
            auth_mode: Some("chatgpt".into()),
            tokens: Some(AuthTokens {
                access_token: "old_at".into(),
                id_token: Some("old_it".into()),
                refresh_token: Some("old_rt".into()),
                account_id: Some("acc".into()),
                other: serde_json::Map::default(),
            }),
            last_refresh: None,
            other: serde_json::Map::default(),
        };
        let response = RefreshResponse {
            access_token: Some("new_at".into()),
            id_token: Some("new_it".into()),
            refresh_token: Some("new_rt".into()),
        };
        apply_refresh_response(&mut auth, response);
        let tokens = auth.tokens.unwrap();
        assert_eq!(tokens.access_token, "new_at");
        assert_eq!(tokens.id_token.as_deref(), Some("new_it"));
        assert_eq!(tokens.refresh_token.as_deref(), Some("new_rt"));
        // account_id is untouched by refresh.
        assert_eq!(tokens.account_id.as_deref(), Some("acc"));
        assert!(auth.last_refresh.is_some());
    }

    #[test]
    fn apply_refresh_response_preserves_omitted_fields() {
        let mut auth = AuthFile {
            auth_mode: Some("chatgpt".into()),
            tokens: Some(AuthTokens {
                access_token: "old_at".into(),
                id_token: Some("old_it".into()),
                refresh_token: Some("old_rt".into()),
                account_id: Some("acc".into()),
                other: serde_json::Map::default(),
            }),
            last_refresh: None,
            other: serde_json::Map::default(),
        };
        // Only access_token rotates; id_token and refresh_token preserved.
        let response = RefreshResponse {
            access_token: Some("new_at".into()),
            id_token: None,
            refresh_token: None,
        };
        apply_refresh_response(&mut auth, response);
        let tokens = auth.tokens.unwrap();
        assert_eq!(tokens.access_token, "new_at");
        assert_eq!(tokens.id_token.as_deref(), Some("old_it"));
        assert_eq!(tokens.refresh_token.as_deref(), Some("old_rt"));
    }

    #[test]
    fn apply_refresh_response_stamps_last_refresh_even_with_empty_response() {
        let mut auth = AuthFile {
            auth_mode: Some("chatgpt".into()),
            tokens: Some(AuthTokens {
                access_token: "x".into(),
                id_token: None,
                refresh_token: None,
                account_id: None,
                other: serde_json::Map::default(),
            }),
            last_refresh: None,
            other: serde_json::Map::default(),
        };
        apply_refresh_response(
            &mut auth,
            RefreshResponse {
                access_token: None,
                id_token: None,
                refresh_token: None,
            },
        );
        assert!(auth.last_refresh.is_some());
    }

    #[test]
    fn resolve_active_auth_path_uses_only_phoenix_native_auth() {
        let dir = tempfile::tempdir().unwrap();
        let env = PhoenixRuntimeEnvironment::with_root(dir.path());
        assert!(resolve_active_auth_path(&env).is_none());

        let codex_dir = dir.path().join(".codex");
        std::fs::create_dir_all(&codex_dir).unwrap();
        std::fs::write(codex_dir.join("auth.json"), b"{}").unwrap();
        assert!(resolve_active_auth_path(&env).is_none());

        let phoenix_dir = dir.path().join(".phoenix-ide");
        std::fs::create_dir_all(&phoenix_dir).unwrap();
        std::fs::write(phoenix_dir.join("codex-auth.json"), b"{}").unwrap();
        assert_eq!(
            resolve_active_auth_path(&env).as_deref(),
            Some(phoenix_dir.join("codex-auth.json").as_path())
        );
    }
}
