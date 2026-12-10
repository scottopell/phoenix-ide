//! LLM error types

use super::rate_limit::QuotaDetails;
use super::retry_guidance::RetryAfter;
use chrono::{DateTime, Datelike, Local, Utc};
use thiserror::Error;

/// LLM error with classification
#[derive(Debug, Error)]
#[error("{message}")]
pub struct LlmError {
    pub kind: LlmErrorKind,
    pub message: String,
    /// When true, a recovery mechanism (e.g. credential helper) is actively
    /// running and may resolve this error. The state machine should wait
    /// rather than treat it as terminal.
    pub recovery_in_progress: bool,
    /// Present iff `kind == UsageLimitReached`. Structured payload extracted
    /// from the codex backend's 429 response (body + headers). Used to render
    /// plan-aware messages and (later) drive a quota status indicator. Boxed
    /// because `UsageLimitReached` is the rare path and this keeps `LlmError`
    /// small enough that `Result<_, LlmError>` stays under clippy's
    /// `result_large_err` threshold across the LLM hot path.
    pub quota: Option<Box<QuotaDetails>>,
    retry_after: Option<RetryAfter>,
    credential_rejected: bool,
    sign_in_required: bool,
    input_context_overflow: Option<InputContextOverflow>,
}

#[derive(Debug, Clone, Copy)]
pub struct InputContextOverflow {
    input_tokens: u32,
    limit_tokens: u32,
}

impl InputContextOverflow {
    #[must_use]
    pub fn input_tokens(self) -> u32 {
        self.input_tokens
    }

    #[must_use]
    pub fn limit_tokens(self) -> u32 {
        self.limit_tokens
    }
}

impl LlmError {
    pub fn new(kind: LlmErrorKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
            recovery_in_progress: false,
            quota: None,
            retry_after: None,
            credential_rejected: false,
            sign_in_required: false,
            input_context_overflow: None,
        }
    }

    pub fn network(message: impl Into<String>) -> Self {
        Self::new(LlmErrorKind::Network, message)
    }

    pub fn timed_out(message: impl Into<String>) -> Self {
        Self::new(LlmErrorKind::TimedOut, message)
    }

    pub fn rate_limit(message: impl Into<String>) -> Self {
        Self::new(LlmErrorKind::RateLimit, message)
    }

    pub fn server_error(message: impl Into<String>) -> Self {
        Self::new(LlmErrorKind::ServerError, message)
    }

    pub fn server_overloaded(message: impl Into<String>) -> Self {
        Self::server_overloaded_with_retry_after(message, None)
    }

    pub(crate) fn server_overloaded_with_retry_after(
        message: impl Into<String>,
        retry_after: Option<RetryAfter>,
    ) -> Self {
        Self {
            kind: LlmErrorKind::ServerOverloaded,
            message: message.into(),
            recovery_in_progress: false,
            quota: None,
            retry_after,
            credential_rejected: false,
            sign_in_required: false,
            input_context_overflow: None,
        }
    }

    #[must_use]
    pub fn retry_after(&self) -> Option<RetryAfter> {
        self.retry_after
    }

    #[must_use]
    pub fn usage_limit_reached(quota: QuotaDetails) -> Self {
        let message = render_usage_limit_message(&quota);
        Self {
            kind: LlmErrorKind::UsageLimitReached,
            message,
            recovery_in_progress: false,
            quota: Some(Box::new(quota)),
            retry_after: None,
            credential_rejected: false,
            sign_in_required: false,
            input_context_overflow: None,
        }
    }

    pub fn auth(message: impl Into<String>) -> Self {
        Self::new(LlmErrorKind::Auth, message)
    }

    pub(crate) fn rejected_credential(message: impl Into<String>) -> Self {
        Self {
            credential_rejected: true,
            ..Self::auth(message)
        }
    }

    /// An auth failure whose credential source explicitly reports that a human
    /// must sign in. Never combined with `recovery_in_progress`: nothing is
    /// recovering on its own, so a waiting caller must not wait.
    pub fn sign_in_required(message: impl Into<String>) -> Self {
        Self {
            sign_in_required: true,
            ..Self::auth(message)
        }
    }

    /// Whether the credential source explicitly asked for a human sign-in.
    #[must_use]
    pub fn requires_sign_in(&self) -> bool {
        self.sign_in_required
    }

    pub(crate) fn credential_rejected(&self) -> bool {
        self.credential_rejected
    }

    pub fn invalid_request(message: impl Into<String>) -> Self {
        Self::new(LlmErrorKind::InvalidRequest, message)
    }

    pub fn prompt_rejected(message: impl Into<String>) -> Self {
        Self::new(LlmErrorKind::PromptRejected, message)
    }

    #[allow(dead_code)] // Will be used when providers detect content filter responses
    pub fn content_filter(message: impl Into<String>) -> Self {
        Self::new(LlmErrorKind::ContentFilter, message)
    }

    #[allow(dead_code)] // Will be used when providers detect context window errors
    pub fn context_window_exceeded(message: impl Into<String>) -> Self {
        Self::new(LlmErrorKind::ContextWindowExceeded, message)
    }

    #[must_use]
    pub fn input_context_overflow(&self) -> Option<InputContextOverflow> {
        self.input_context_overflow
    }

    /// The model stopped at the request's output-token budget (Chat
    /// `finish_reason=length`, Responses `incomplete/max_output_tokens`,
    /// Anthropic `stop_reason=max_tokens`). Terminal for auto-retry,
    /// user-resumable.
    pub fn output_tokens_exhausted(message: impl Into<String>) -> Self {
        Self::new(LlmErrorKind::OutputTokensExhausted, message)
    }

    /// Network failure on a plan whose connectivity probe reports it unreachable.
    pub fn connectivity_unavailable(message: impl Into<String>) -> Self {
        Self::new(LlmErrorKind::ConnectivityUnavailable, message)
    }
}

// LlmErrorKind / LlmAttemptReason are co-owned by the llm layer (producer),
// the runtime/state-machine (retry classification), and api/wire
// (serialization). They live in the base crate; re-export so
// `crate::error::…` and `crate::…` paths are unchanged.
pub use phoenix_core::domain::llm_error_kind::{LlmAttemptReason, LlmErrorKind};

impl LlmError {
    pub fn invalid_response(message: impl Into<String>) -> Self {
        Self::new(LlmErrorKind::InvalidResponse, message)
    }

    #[must_use]
    pub fn from_http_status(status: u16, body: &str) -> Self {
        if status == 400 {
            if let Some(overflow) = gateway_input_context_overflow(body) {
                return Self {
                    input_context_overflow: Some(overflow),
                    ..Self::context_window_exceeded(format!("Bad request ({status}): {body}"))
                };
            }
        }
        match status {
            401 | 403 => Self::auth(format!("Authentication failed: {body}")),
            429 => Self::rate_limit(format!("Rate limited: {body}")),
            400..=499 => Self::invalid_request(format!("Bad request ({status}): {body}")),
            500..=599 => Self::server_error(format!("Server error ({status}): {body}")),
            _ => Self::server_error(format!("Unexpected HTTP {status}: {body}")),
        }
    }
}

fn gateway_input_context_overflow(body: &str) -> Option<InputContextOverflow> {
    let envelope: serde_json::Value = serde_json::from_str(body).ok()?;
    envelope
        .get("errors")?
        .as_array()?
        .iter()
        .find_map(|error| {
            let detail = error.get("detail")?.as_str()?;
            let (route, payload) = detail.split_once(" returned 400 for model ")?;
            let (_, payload) = payload.split_once(": ")?;
            let provider: serde_json::Value = serde_json::from_str(payload).ok()?;
            let (input, limit) = match route {
                "Provider 'gemini'" => {
                    let message = provider.pointer("/0/error/message")?.as_str()?;
                    let (limit, input) = message
                        .strip_prefix(
                            "The input token count exceeds the maximum number of tokens allowed (",
                        )?
                        .split_once("); input token count: ")?;
                    (input.strip_suffix('.')?, limit)
                }
                "Provider 'bedrock-anthropic'" => {
                    let message = provider.get("message")?.as_str()?;
                    message
                        .strip_prefix("prompt is too long: ")?
                        .strip_suffix(" maximum")?
                        .split_once(" tokens > ")?
                }
                _ => return None,
            };
            let input_tokens = input.parse().ok()?;
            let limit_tokens = limit.parse().ok()?;
            (input_tokens > limit_tokens && limit_tokens > 0).then_some(InputContextOverflow {
                input_tokens,
                limit_tokens,
            })
        })
}

/// Render a plan-aware "usage limit reached" message for the codex backend.
///
/// Wording mirrors the codex CLI's `UsageLimitReachedError::fmt`
/// (`/tmp/codex/codex-rs/protocol/src/error.rs:453-517`) verbatim so users see
/// the same recovery instructions across tools.
fn render_usage_limit_message(quota: &QuotaDetails) -> String {
    // 1. Per-model limit override: when `limit_name` is set and isn't the
    //    generic "codex" family, the user can switch models to keep working.
    if let Some(limit_name) = quota
        .limit_name
        .as_deref()
        .map(str::trim)
        .filter(|n| !n.is_empty())
    {
        if !limit_name.eq_ignore_ascii_case("codex") {
            return format!(
                "You've hit your usage limit for {limit_name}. Switch to another model now,{}",
                retry_suffix_after_or(quota.resets_at.as_ref())
            );
        }
    }

    if matches!(
        quota.rate_limit_reached_type,
        Some(crate::rate_limit::RateLimitReachedType::WorkspaceOwnerCreditsDepleted)
    ) {
        return format!(
            "Your workspace has run out of Codex credits. Visit https://chatgpt.com/codex/settings/usage to purchase more credits{}",
            retry_suffix_after_or(quota.resets_at.as_ref())
        );
    }

    if matches!(
        quota.rate_limit_reached_type,
        Some(crate::rate_limit::RateLimitReachedType::WorkspaceOwnerUsageLimitReached)
    ) {
        return format!(
            "Your workspace usage limit has been reached. Visit https://chatgpt.com/codex/settings/usage to manage the limit{}",
            retry_suffix_after_or(quota.resets_at.as_ref())
        );
    }

    // 2. Backend-provided promo message wins over plan-specific defaults.
    if let Some(promo) = quota.promo_message.as_deref() {
        return format!(
            "You've hit your usage limit. {promo},{}",
            retry_suffix_after_or(quota.resets_at.as_ref())
        );
    }

    // 3. Plan-aware defaults. Plan-type strings are matched case-insensitively
    //    against the values the codex backend sends.
    let plan = quota.plan_type.as_deref().map(str::to_ascii_lowercase);
    match plan.as_deref() {
        Some("plus") => format!(
            "You've hit your usage limit. Upgrade to Pro (https://chatgpt.com/explore/pro), visit https://chatgpt.com/codex/settings/usage to purchase more credits{}",
            retry_suffix_after_or(quota.resets_at.as_ref())
        ),
        Some(
            "team"
            | "business"
            | "self_serve_business_usage_based"
            | "enterprise_cbp_usage_based",
        ) => format!(
            "You've hit your usage limit. To get more access now, send a request to your admin{}",
            retry_suffix_after_or(quota.resets_at.as_ref())
        ),
        Some("free" | "go") => format!(
            "You've hit your usage limit. Upgrade to Plus to continue using Codex (https://chatgpt.com/explore/plus),{}",
            retry_suffix_after_or(quota.resets_at.as_ref())
        ),
        Some("pro" | "pro_lite") => format!(
            "You've hit your usage limit. Visit https://chatgpt.com/codex/settings/usage to purchase more credits{}",
            retry_suffix_after_or(quota.resets_at.as_ref())
        ),
        // Enterprise / Edu and unknown / absent plans all collapse to the
        // generic wording. Codex CLI keeps these as separate match arms for
        // documentation; we merge to satisfy clippy::match_same_arms.
        _ => format!(
            "You've hit your usage limit.{}",
            retry_suffix(quota.resets_at.as_ref())
        ),
    }
}

fn retry_suffix(resets_at: Option<&DateTime<Utc>>) -> String {
    match resets_at {
        Some(ts) => format!(" Try again at {}.", format_retry_timestamp(ts)),
        None => " Try again later.".to_string(),
    }
}

fn retry_suffix_after_or(resets_at: Option<&DateTime<Utc>>) -> String {
    match resets_at {
        Some(ts) => format!(" or try again at {}.", format_retry_timestamp(ts)),
        None => " or try again later.".to_string(),
    }
}

fn format_retry_timestamp(resets_at: &DateTime<Utc>) -> String {
    let local_reset = resets_at.with_timezone(&Local);
    let local_now = now_for_retry().with_timezone(&Local);
    if local_reset.date_naive() == local_now.date_naive() {
        local_reset.format("%-I:%M %p").to_string()
    } else {
        let suffix = day_suffix(local_reset.day());
        local_reset
            .format(&format!("%b %-d{suffix}, %Y %-I:%M %p"))
            .to_string()
    }
}

fn day_suffix(day: u32) -> &'static str {
    match day {
        11..=13 => "th",
        _ => match day % 10 {
            1 => "st",
            2 => "nd",
            3 => "rd",
            _ => "th",
        },
    }
}

#[cfg(test)]
thread_local! {
    static NOW_OVERRIDE: std::cell::RefCell<Option<DateTime<Utc>>> =
        const { std::cell::RefCell::new(None) };
}

fn now_for_retry() -> DateTime<Utc> {
    #[cfg(test)]
    {
        if let Some(now) = NOW_OVERRIDE.with(|cell| *cell.borrow()) {
            return now;
        }
    }
    phoenix_time::utc_now()
}

#[cfg(test)]
pub(crate) fn set_now_override(now: Option<DateTime<Utc>>) {
    NOW_OVERRIDE.with(|cell| *cell.borrow_mut() = now);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rate_limit::QuotaDetails;
    use chrono::TimeZone;

    fn quota(plan: Option<&str>, resets_at: Option<DateTime<Utc>>) -> QuotaDetails {
        QuotaDetails {
            plan_type: plan.map(str::to_string),
            resets_at,
            limit_id: None,
            limit_name: None,
            primary: None,
            secondary: None,
            additional_limits: Vec::new(),
            credits: None,
            individual_limit: None,
            promo_message: None,
            rate_limit_reached_type: None,
        }
    }

    /// Pin "now" to a fixed UTC moment so `format_retry_timestamp`'s
    /// same-day-vs-cross-day branch is deterministic regardless of when tests run.
    fn with_fixed_now<F: FnOnce()>(now: DateTime<Utc>, f: F) {
        set_now_override(Some(now));
        f();
        set_now_override(None);
    }

    /// Render the same reset timestamp the message tests use, so wording
    /// assertions can interpolate the host's local-tz rendering without
    /// caring what timezone the test runs in.
    fn rendered_reset_time(now: DateTime<Utc>, resets: DateTime<Utc>) -> String {
        set_now_override(Some(now));
        let s = format_retry_timestamp(&resets);
        set_now_override(None);
        s
    }

    const PLUS_MSG: &str = "You've hit your usage limit. Upgrade to Pro (https://chatgpt.com/explore/pro), visit https://chatgpt.com/codex/settings/usage to purchase more credits";
    const TEAM_MSG: &str =
        "You've hit your usage limit. To get more access now, send a request to your admin";
    const PRO_MSG: &str = "You've hit your usage limit. Visit https://chatgpt.com/codex/settings/usage to purchase more credits";
    const FREE_MSG: &str = "You've hit your usage limit. Upgrade to Plus to continue using Codex (https://chatgpt.com/explore/plus),";

    #[test]
    fn http_status_classification_preserves_actionable_provider_detail() {
        let cases = [
            (
                401,
                LlmErrorKind::Auth,
                "Authentication failed: invalid API key",
            ),
            (
                429,
                LlmErrorKind::RateLimit,
                "Rate limited: retry after 30 seconds",
            ),
            (
                400,
                LlmErrorKind::InvalidRequest,
                "Bad request (400): context window exceeded",
            ),
            (
                503,
                LlmErrorKind::ServerError,
                "Server error (503): overloaded",
            ),
            (
                302,
                LlmErrorKind::ServerError,
                "Unexpected HTTP 302: redirect rejected",
            ),
        ];

        for (status, kind, expected) in cases {
            let detail = expected
                .rsplit_once(": ")
                .map_or(expected, |(_, detail)| detail);
            let error = LlmError::from_http_status(status, detail);
            assert_eq!(error.kind, kind);
            assert_eq!(error.message, expected);
        }
    }

    #[test]
    fn plus_plan_full_string_matches_codex_cli_verbatim() {
        let now = Utc.with_ymd_and_hms(2026, 5, 11, 12, 0, 0).unwrap();
        let resets = Utc.with_ymd_and_hms(2026, 5, 11, 23, 42, 0).unwrap();
        let time = rendered_reset_time(now, resets);
        with_fixed_now(now, || {
            let msg = render_usage_limit_message(&quota(Some("plus"), Some(resets)));
            assert_eq!(msg, format!("{PLUS_MSG} or try again at {time}."));
        });
    }

    #[test]
    fn workspace_owner_credit_depletion_uses_purchase_guidance() {
        let mut details = quota(Some("team"), None);
        details.rate_limit_reached_type =
            Some(crate::rate_limit::RateLimitReachedType::WorkspaceOwnerCreditsDepleted);
        let message = render_usage_limit_message(&details);
        assert!(message.contains("purchase more credits"));
        assert!(!message.contains("request to your admin"));
    }

    #[test]
    fn team_plan_full_string_matches_codex_cli_verbatim() {
        let msg = render_usage_limit_message(&quota(Some("team"), None));
        assert_eq!(msg, format!("{TEAM_MSG} or try again later."));
    }

    #[test]
    fn business_plan_renders_admin_path() {
        let msg = render_usage_limit_message(&quota(Some("business"), None));
        assert_eq!(msg, format!("{TEAM_MSG} or try again later."));
    }

    #[test]
    fn pro_plan_full_string_matches_codex_cli_verbatim() {
        let msg = render_usage_limit_message(&quota(Some("pro"), None));
        assert_eq!(msg, format!("{PRO_MSG} or try again later."));
    }

    #[test]
    fn pro_lite_plan_renders_credits_path() {
        let msg = render_usage_limit_message(&quota(Some("pro_lite"), None));
        assert_eq!(msg, format!("{PRO_MSG} or try again later."));
    }

    #[test]
    fn free_plan_full_string_matches_codex_cli_verbatim() {
        let msg = render_usage_limit_message(&quota(Some("free"), None));
        assert_eq!(msg, format!("{FREE_MSG} or try again later."));
    }

    #[test]
    fn go_plan_renders_plus_upgrade() {
        let msg = render_usage_limit_message(&quota(Some("go"), None));
        assert_eq!(msg, format!("{FREE_MSG} or try again later."));
    }

    #[test]
    fn enterprise_plan_omits_recovery_action() {
        // Enterprise/Edu use `retry_suffix` (no "or") — distinct from
        // consumer/workspace branches that use `retry_suffix_after_or`.
        let msg = render_usage_limit_message(&quota(Some("enterprise"), None));
        assert_eq!(msg, "You've hit your usage limit. Try again later.");
    }

    #[test]
    fn unknown_plan_falls_back_to_generic() {
        let msg = render_usage_limit_message(&quota(Some("mysteryplan"), None));
        assert_eq!(msg, "You've hit your usage limit. Try again later.");
    }

    #[test]
    fn none_plan_falls_back_to_generic() {
        let msg = render_usage_limit_message(&quota(None, None));
        assert_eq!(msg, "You've hit your usage limit. Try again later.");
    }

    #[test]
    fn promo_message_overrides_plan_wording_exact_string() {
        let mut q = quota(Some("plus"), None);
        q.promo_message = Some("Upgrade to Pro at chatgpt.com/explore/pro".to_string());
        let msg = render_usage_limit_message(&q);
        assert_eq!(
            msg,
            "You've hit your usage limit. Upgrade to Pro at chatgpt.com/explore/pro, or try again later."
        );
    }

    #[test]
    fn limit_name_other_than_codex_suggests_switching_models_exact_string() {
        let mut q = quota(Some("plus"), None);
        q.limit_name = Some("gpt-5.2-codex-sonic".to_string());
        let msg = render_usage_limit_message(&q);
        assert_eq!(
            msg,
            "You've hit your usage limit for gpt-5.2-codex-sonic. Switch to another model now, or try again later."
        );
    }

    #[test]
    fn limit_name_equal_to_codex_falls_through_to_plan_branch() {
        // Falls through to the Plus branch — same wording as without limit_name.
        let mut q = quota(Some("plus"), None);
        q.limit_name = Some("codex".to_string());
        let msg = render_usage_limit_message(&q);
        assert_eq!(msg, format!("{PLUS_MSG} or try again later."));
    }

    #[test]
    fn same_day_reset_renders_time_only() {
        let now = Utc.with_ymd_and_hms(2026, 5, 11, 12, 0, 0).unwrap();
        let resets = Utc.with_ymd_and_hms(2026, 5, 11, 23, 42, 0).unwrap();
        with_fixed_now(now, || {
            let formatted = format_retry_timestamp(&resets);
            // Local timezone may shift the rendered hour; verify shape only.
            assert!(
                formatted.contains(":42 PM") || formatted.contains(":42 AM"),
                "expected HH:MM AM/PM, got {formatted}"
            );
        });
    }

    #[test]
    fn day_suffix_matches_codex_cli() {
        assert_eq!(day_suffix(1), "st");
        assert_eq!(day_suffix(2), "nd");
        assert_eq!(day_suffix(3), "rd");
        assert_eq!(day_suffix(4), "th");
        assert_eq!(day_suffix(11), "th");
        assert_eq!(day_suffix(12), "th");
        assert_eq!(day_suffix(13), "th");
        assert_eq!(day_suffix(21), "st");
        assert_eq!(day_suffix(22), "nd");
        assert_eq!(day_suffix(23), "rd");
    }

    #[test]
    fn all_error_kinds_have_explicit_auto_retry_and_user_resume_policy() {
        use phoenix_core::domain::retry_policy::{
            AutoRetryPolicy, UserResumePolicy, GENERIC_MAX_ATTEMPTS, OVERLOAD_MAX_ATTEMPTS,
        };
        use AutoRetryPolicy::NoAutoRetry;
        use LlmErrorKind::{
            Auth, ContentFilter, ContextWindowExceeded, InvalidRequest, InvalidResponse, Network,
            RateLimit, ServerError, ServerOverloaded, UsageLimitReached,
        };
        use UserResumePolicy::{NotResumable, Resumable};
        const GENERIC: AutoRetryPolicy = AutoRetryPolicy::Generic {
            max_attempts: GENERIC_MAX_ATTEMPTS,
        };
        const OVERLOAD: AutoRetryPolicy = AutoRetryPolicy::ServerOverloaded {
            max_attempts: OVERLOAD_MAX_ATTEMPTS,
        };

        let cases = [
            (Network, GENERIC, Resumable),
            (RateLimit, GENERIC, Resumable),
            (UsageLimitReached, NoAutoRetry, Resumable),
            (ServerError, GENERIC, Resumable),
            (InvalidResponse, GENERIC, Resumable),
            (ServerOverloaded, OVERLOAD, Resumable),
            (Auth, NoAutoRetry, Resumable),
            (InvalidRequest, NoAutoRetry, Resumable),
            (ContentFilter, NoAutoRetry, NotResumable),
            (ContextWindowExceeded, NoAutoRetry, NotResumable),
        ];

        for (kind, auto_retry, user_resume) in cases {
            assert_eq!(
                kind.auto_retry_policy(),
                auto_retry,
                "auto retry for {kind:?}"
            );
            assert_eq!(
                kind.user_resume_policy(),
                user_resume,
                "user resume for {kind:?}"
            );
        }
    }
}
