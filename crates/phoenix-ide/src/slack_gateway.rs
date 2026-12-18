//! Slack-owned discovery and delivery; native services own all agent execution.
mod driver;
#[cfg(test)]
mod envelope_tests;
pub(crate) mod http;
mod notification;
pub(crate) mod reply;
#[cfg(test)]
mod scheduling_tests;
mod slack;
use serde::{Deserialize, Serialize};
use sqlx::Row;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Config {
    pub enabled: bool,
    pub saved_enabled: bool,
    pub inbox_channel: Option<String>,
    pub mcp_server: String,
    pub owner: String,
    /// Exact Slack permalink host, used to reject other workspaces.
    pub workspace: String,
    pub timezone: String,
    pub phoenix_url: String,
    pub trigger_emoji: String,
    /// Owner-configured executable and arguments; notification content uses stdin.
    pub notification_command: Option<Vec<String>>,
}
impl Config {
    fn normalized(mut self) -> Result<Self, String> {
        self.inbox_channel = self
            .inbox_channel
            .map(|v| v.trim().to_owned())
            .filter(|v| !v.is_empty());
        self.trigger_emoji = phoenix_db::normalize_slack_trigger_emoji(&self.trigger_emoji)
            .map_err(|e| e.to_string())?;
        self.validate()?;
        Ok(self)
    }

    pub fn validate(&self) -> Result<(), String> {
        if self.inbox_channel.as_ref().is_some_and(|v| {
            !v.starts_with('C') || v.len() < 2 || !v.chars().all(|c| c.is_ascii_alphanumeric())
        }) {
            return Err("Expected a Slack submission channel ID beginning with C".into());
        }
        phoenix_db::normalize_slack_trigger_emoji(&self.trigger_emoji)
            .map_err(|e| e.to_string())?;
        if !(self.owner.starts_with('U') || self.owner.starts_with('W'))
            || !self.owner.chars().all(|c| c.is_ascii_alphanumeric())
        {
            return Err("Expected a Slack owner user ID".into());
        }
        if !self.workspace.ends_with(".slack.com") || self.workspace.contains('/') {
            return Err("workspace must be an exact Slack permalink host".into());
        }
        self.timezone
            .parse::<chrono_tz::Tz>()
            .map_err(|_| "Unknown IANA timezone")?;
        let url = reqwest::Url::parse(&self.phoenix_url).map_err(|_| "Invalid Phoenix URL")?;
        if !matches!(url.scheme(), "https" | "http")
            || url.host_str().is_none()
            || !url.username().is_empty()
            || url.password().is_some()
            || url.path() != "/"
            || url.query().is_some()
            || url.fragment().is_some()
        {
            return Err(
                "Expected an HTTP(S) Phoenix origin without credentials, path, query or fragment"
                    .into(),
            );
        }
        if self.mcp_server.trim().is_empty() {
            return Err("Expected an existing MCP server name".into());
        }
        if let Some(command) = &self.notification_command {
            if command.is_empty()
                || command.len() > 16
                || !std::path::Path::new(&command[0]).is_absolute()
                || command
                    .iter()
                    .any(|arg| arg.contains('\0') || arg.len() > 4096)
            {
                return Err(
                    "Expected an absolute notification executable and at most 15 arguments".into(),
                );
            }
        }
        Ok(())
    }
}
pub(crate) async fn has_explicit_binding(
    db: &crate::db::Database,
    product: &str,
) -> Result<bool, String> {
    sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM slack_gateway_bindings WHERE product_id=?1 AND kind='explicit')").bind(product).fetch_one(db.pool()).await.map_err(|e|e.to_string())
}
pub(crate) async fn config(db: &crate::db::Database) -> Result<Option<Config>, String> {
    db.slack_configuration()
        .await
        .map_err(|e| e.to_string())?
        .map(|v| serde_json::from_str(&v).map_err(|e| e.to_string()))
        .transpose()
}
pub(crate) async fn status(
    db: &crate::db::Database,
    manager: &phoenix_tools::mcp::McpClientManager,
) -> Result<serde_json::Value, String> {
    let conf = config(db).await?;
    let Some(c) = conf else {
        return Ok(
            serde_json::json!({"config":null,"status":"disabled","requests":[],"returns":[]}),
        );
    };
    let account=sqlx::query("SELECT status,last_scan_at_unix_micros,last_error,baseline_complete,calls_last_pass,pages_last_pass,retry_at_us FROM slack_gateway_accounts WHERE workspace=?1 AND owner=?2").bind(&c.workspace).bind(&c.owner).fetch_optional(db.pool()).await.map_err(|e|e.to_string())?;
    let scan=account.map(|r|serde_json::json!({"status":r.get::<String,_>("status"),"last_scan_at_unix_micros":r.get::<Option<i64>,_>("last_scan_at_unix_micros"),"last_error":r.get::<Option<String>,_>("last_error"),"baseline_complete":r.get::<bool,_>("baseline_complete"),"calls_last_pass":r.get::<i64,_>("calls_last_pass"),"pages_last_pass":r.get::<i64,_>("pages_last_pass"),"retry_at_us":r.get::<Option<i64>,_>("retry_at_us")}));
    let saved_scan = db
        .slack_saved_inbox(&c.workspace, &c.owner)
        .await
        .map_err(|e| e.to_string())?;
    let inbox_scan = if let Some(channel) = &c.inbox_channel {
        db.slack_channel_inbox(&c.workspace, &c.owner, channel)
            .await
            .map_err(|e| e.to_string())?
    } else {
        None
    };
    let connection = manager
        .status()
        .await
        .into_iter()
        .find(|server| server.name == c.mcp_server);
    let stale_scan_warning = c
        .timezone
        .parse::<chrono_tz::Tz>()
        .ok()
        .is_some_and(|timezone| {
            scan.as_ref()
                .and_then(|scan| scan["last_scan_at_unix_micros"].as_i64())
                .and_then(chrono::DateTime::from_timestamp_micros)
                .is_some_and(|scan| {
                    scan.with_timezone(&timezone).date_naive()
                        < phoenix_time::utc_now()
                            .with_timezone(&timezone)
                            .date_naive()
                            - chrono::Days::new(3)
                })
        });
    Ok(
        serde_json::json!({"config":c,"scan":scan,"saved_scan":saved_scan,"inbox_scan":inbox_scan,"connection":connection,"stale_scan_warning":stale_scan_warning,"requests":db.slack_requests(&c.workspace,&c.owner).await.map_err(|e|e.to_string())?,"returns":db.slack_returns(&c.workspace,&c.owner).await.map_err(|e|e.to_string())?}),
    )
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum QueryKind {
    Prefix,
    Reaction,
    Saved,
    Inbox,
}
impl QueryKind {
    #[cfg(test)]
    pub fn emoji(reactions: bool) -> Self {
        if reactions {
            Self::Reaction
        } else {
            Self::Prefix
        }
    }
    pub fn next(self, saved_enabled: bool, inbox_enabled: bool) -> Self {
        match self {
            Self::Prefix => Self::Reaction,
            Self::Reaction if saved_enabled => Self::Saved,
            Self::Reaction | Self::Saved if inbox_enabled => Self::Inbox,
            Self::Reaction | Self::Saved | Self::Inbox => Self::Prefix,
        }
    }
    pub fn trigger(self) -> phoenix_db::SlackTriggerKind {
        match self {
            Self::Prefix => phoenix_db::SlackTriggerKind::Prefix,
            Self::Reaction => phoenix_db::SlackTriggerKind::Reaction,
            Self::Saved => phoenix_db::SlackTriggerKind::Saved,
            Self::Inbox => phoenix_db::SlackTriggerKind::Inbox,
        }
    }
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Prefix => "prefix",
            Self::Reaction => "reaction",
            Self::Saved => "saved",
            Self::Inbox => "inbox",
        }
    }
}

#[derive(Clone, Copy)]
pub(super) enum Pass {
    Discovery { first: QueryKind },
    Delivery,
}

pub(crate) struct BudgetWindow {
    started: phoenix_time::timer::Instant,
    calls: std::sync::Arc<std::sync::atomic::AtomicU32>,
}
pub(crate) fn access_gate() -> std::sync::Arc<tokio::sync::Mutex<BudgetWindow>> {
    std::sync::Arc::new(tokio::sync::Mutex::new(BudgetWindow::new()))
}

async fn retry_deadline(db: &crate::db::Database, c: &Config) -> Result<Option<i64>, String> {
    sqlx::query_scalar("SELECT MAX(retry_at_us) FROM slack_gateway_accounts WHERE workspace=?1 AND owner=?2 AND retry_at_us>?3")
        .bind(&c.workspace).bind(&c.owner).bind(phoenix_time::utc_now().timestamp_micros())
        .fetch_one(db.pool())
        .await
        .map_err(|e| e.to_string())
}

async fn record_backoff(
    db: &crate::db::Database,
    c: &Config,
    slack: &slack::Slack,
    succeeded: bool,
) -> Result<(), String> {
    let seconds = slack.retry_after.load(std::sync::atomic::Ordering::Relaxed);
    let retry = (seconds > 0).then(|| {
        phoenix_time::utc_now().timestamp_micros().saturating_add(
            i64::try_from(seconds)
                .unwrap_or(i64::MAX)
                .saturating_mul(1_000_000),
        )
    });
    sqlx::query("UPDATE slack_gateway_accounts SET retry_at_us=CASE WHEN ?3 IS NOT NULL THEN ?3 WHEN ?5 AND retry_at_us<=?4 THEN NULL ELSE retry_at_us END,status=CASE WHEN ?3 IS NOT NULL THEN 'backing_off' ELSE status END,last_error=CASE WHEN ?3 IS NOT NULL THEN COALESCE(last_error,'Slack requested a retry delay') ELSE last_error END WHERE workspace=?1 AND owner=?2")
        .bind(&c.workspace).bind(&c.owner).bind(retry).bind(phoenix_time::utc_now().timestamp_micros()).bind(succeeded).execute(db.pool()).await.map_err(|e| e.to_string())?;
    Ok(())
}
impl BudgetWindow {
    fn new() -> Self {
        Self {
            started: phoenix_time::timer::Instant::now(),
            calls: std::sync::Arc::new(std::sync::atomic::AtomicU32::new(0)),
        }
    }
    fn current(&mut self) -> std::sync::Arc<std::sync::atomic::AtomicU32> {
        if self.started.elapsed() >= std::time::Duration::from_secs(60) {
            self.started = phoenix_time::timer::Instant::now();
            self.calls = std::sync::Arc::new(std::sync::atomic::AtomicU32::new(0));
        }
        self.calls.clone()
    }
}
pub(crate) fn start(state: crate::api::AppState) {
    tokio::spawn(phoenix_db::operation("slack_gateway", async move {
        let mut recovered = false;
        let mut timer = phoenix_time::timer::interval(std::time::Duration::from_secs(60));
        timer.set_missed_tick_behavior(phoenix_time::timer::MissedTickBehavior::Skip);
        let mut recovery = phoenix_time::timer::interval(std::time::Duration::from_secs(2));
        recovery.set_missed_tick_behavior(phoenix_time::timer::MissedTickBehavior::Skip);
        let wakeup = state.db.slack_gateway_wakeup();
        let mut next_first = QueryKind::Reaction;
        loop {
            let pass = tokio::select! {
                biased;
                _ = timer.tick() => {
                    Pass::Discovery { first: next_first }
                },
                () = wakeup.notified() => Pass::Delivery,
                _ = recovery.tick() => Pass::Delivery,
            };
            let Ok(_authority) = state.runtime.acquire_local_authority_pass() else {
                return;
            };
            let mut budget = state.slack_gateway_access.lock().await;
            let c = match config(&state.db).await {
                Ok(Some(c)) => c,
                Ok(_) => continue,
                Err(e) => {
                    tracing::warn!(error=%e,"Slack gateway configuration unavailable");
                    continue;
                }
            };
            if let Pass::Discovery { first } = pass {
                next_first = first.next(c.saved_enabled, c.inbox_channel.is_some());
            }
            if !recovered {
                let recovery_result = async {
                    state
                        .db
                        .slack_baseline_complete(&c.workspace, &c.owner)
                        .await?;
                    state.db.slack_recover_returns().await
                }
                .await;
                if let Err(error) = recovery_result {
                    tracing::error!(%error,"Slack return recovery will retry");
                    let _ = state
                        .db
                        .slack_scan_status(
                            &c.workspace,
                            &c.owner,
                            false,
                            "failed",
                            Some(&error.to_string()),
                        )
                        .await;
                    continue;
                }
                recovered = true;
            }
            let slack = slack::Slack::with_budget(state.mcp_manager.clone(), &c, budget.current());
            let calls_before = slack.calls.load(std::sync::atomic::Ordering::Relaxed);
            let started = phoenix_time::Instant::now();
            if let Err(error) = driver::tick(&state, &c, &slack, pass).await {
                tracing::warn!(%error,"Slack gateway pass failed");
                let _ = state
                    .db
                    .slack_scan_status(
                        &c.workspace,
                        &c.owner,
                        false,
                        slack.failure_status(&error).await,
                        Some(&error),
                    )
                    .await;
            }
            let calls = slack
                .calls
                .load(std::sync::atomic::Ordering::Relaxed)
                .saturating_sub(calls_before);
            if calls > 0 {
                tracing::info!(
                    discovery = matches!(pass, Pass::Discovery { .. }),
                    calls,
                    pages = slack.pages.load(std::sync::atomic::Ordering::Relaxed),
                    elapsed_ms = started.elapsed().as_millis(),
                    "Slack gateway pass completed"
                );
            }
        }
    }));
}
