//! LLM error classification: the retry-taxonomy enum (`LlmErrorKind`) and the
//! wire-level retryable-reason projection (`LlmAttemptReason`).
//!
//! Both are co-owned by the llm layer (which produces them), the runtime /
//! state machine (which classify retries from them), and the api/wire layer
//! (which serializes `LlmAttemptReason`). They live in the base crate so those
//! layers depend *down* onto a common vocabulary instead of onto each other.

use crate::domain::retry_policy::{
    AutoRetryPolicy, UserResumePolicy, GENERIC_MAX_ATTEMPTS, OVERLOAD_MAX_ATTEMPTS,
};

/// Error classification for retry logic.
///
/// No `Unknown` variant. No `#[non_exhaustive]`. Adding a new error class
/// requires adding a variant here and handling it in every consumer — the
/// compiler forces it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LlmErrorKind {
    /// Network issues - retryable.
    Network,
    /// Phoenix's absolute provider-attempt deadline elapsed - retryable.
    TimedOut,
    /// Transient rate-limit throttle (per-minute, per-second windows) - retryable with backoff
    RateLimit,
    /// Quota window exhausted (plan-level cap hit, credits depleted, etc.) - NOT retryable
    UsageLimitReached,
    /// Server error (5xx) - retryable
    ServerError,
    /// Selected model is at capacity (`server_is_overloaded` / `slow_down`).
    /// Retried under its own bounded capacity policy.
    ServerOverloaded,
    /// Authentication failed (401, 403) - not retryable
    Auth,
    /// Bad request (400) - not retryable
    InvalidRequest,
    /// The provider rejected the assembled prompt under its prompt policy.
    /// Retrying the identical in-flight request is unsafe, but the user may
    /// recover in the same conversation with a revised message or an explicit
    /// continuation turn.
    PromptRejected,
    /// Provider returned bytes we could not parse or understand (malformed SSE
    /// event, unparseable body, unexpected content-block shape). The request
    /// was accepted; the *response* is at fault — a transient server/transport
    /// problem (often a transparent base-URL gateway), so it is retryable and
    /// user-resumable.
    InvalidResponse,
    /// Content filter or safety block - not retryable
    #[allow(dead_code)] // Will be used when providers detect content filter responses
    ContentFilter,
    /// Context window exceeded - not retryable in current conversation
    #[allow(dead_code)] // Will be used when providers detect context window errors
    ContextWindowExceeded,
    /// The model stopped because it reached the request's output-token budget
    /// (Chat `finish_reason=length`, Responses `incomplete/max_output_tokens`,
    /// Anthropic `stop_reason=max_tokens`). A well-formed, budget-limited
    /// provider response, not a transport fault: NOT auto-retried (an
    /// unchanged request would exhaust again), but user-resumable because a
    /// revised message or settings can free output room. Distinct from
    /// `ContextWindowExceeded` and `InvalidResponse`.
    OutputTokensExhausted,
    /// A network failure on a plan whose connectivity probe reports the plan
    /// unreachable (e.g. VPN down). NOT auto-retried — retrying cannot succeed
    /// until the user fixes connectivity — but user-resumable once they do.
    ConnectivityUnavailable,
}

/// The retryable-error classification that ships on the wire as part of
/// `SseWireEvent::LlmAttempt`. Mirrors the retryable subset of
/// `LlmErrorKind` exactly — adding a new retryable kind requires adding
/// a variant here and updating `LlmAttemptReason::from_kind`, which the
/// compiler forces via exhaustive `match`.
///
/// Specs: `specs/llm-retry-visibility/`. The wire-level `snake_case` is
/// emitted by `serde` via the `rename_all` attribute so the JSON values
/// match the retry-visibility spec's closed reason set.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize, ts_rs::TS)]
#[ts(export, export_to = "../../../ui/src/generated/")]
#[serde(rename_all = "snake_case")]
pub enum LlmAttemptReason {
    /// Server returned 429 (rate-limit throttle). Transient — the
    /// state machine schedules a retry with exponential backoff.
    RateLimit,
    /// Server returned 5xx. Retryable; same backoff as `RateLimit`.
    ServerError,
    /// Selected model is temporarily at capacity.
    ServerOverloaded,
    /// Network failure. Retryable.
    Network,
    /// Phoenix's absolute provider-attempt deadline elapsed. Retryable.
    TimedOut,
}

impl LlmAttemptReason {
    /// Project an `LlmErrorKind` onto the retryable subset. Returns `None`
    /// for non-retryable kinds (the state machine's
    /// `error_kind.is_retryable()` guard ensures `Effect::ScheduleRetry`
    /// is only fired for retryable kinds, so the `None` branch is
    /// structurally unreachable from the runtime; callers still
    /// gracefully `unwrap_or` so a future code change doesn't panic).
    ///
    /// Currently the runtime threads `db::ErrorKind` through
    /// `Event::LlmError` rather than `LlmErrorKind`, so the projection
    /// helper `state_machine::transition::error_kind_to_attempt_reason`
    /// is what the wire emission actually calls. This `from_kind` is
    /// retained for callers that hold an `LlmErrorKind` directly
    /// (tests, future producers).
    #[allow(dead_code)]
    #[must_use]
    pub fn from_kind(kind: LlmErrorKind) -> Option<Self> {
        match kind {
            LlmErrorKind::Network => Some(Self::Network),
            LlmErrorKind::TimedOut => Some(Self::TimedOut),
            LlmErrorKind::RateLimit => Some(Self::RateLimit),
            // A malformed response is retryable; on the wire its transient
            // retry banner reuses the `server_error` reason (it is a
            // server/transport fault from the client's view) rather than
            // adding another retry-visibility reason.
            LlmErrorKind::ServerError | LlmErrorKind::InvalidResponse => Some(Self::ServerError),
            LlmErrorKind::ServerOverloaded => Some(Self::ServerOverloaded),
            // Non-retryable kinds never reach Effect::ScheduleRetry.
            LlmErrorKind::UsageLimitReached
            | LlmErrorKind::Auth
            | LlmErrorKind::InvalidRequest
            | LlmErrorKind::PromptRejected
            | LlmErrorKind::ContentFilter
            | LlmErrorKind::ContextWindowExceeded
            | LlmErrorKind::OutputTokensExhausted
            | LlmErrorKind::ConnectivityUnavailable => None,
        }
    }
}

impl LlmErrorKind {
    #[must_use]
    pub fn auto_retry_policy(self) -> AutoRetryPolicy {
        match self {
            Self::Network
            | Self::TimedOut
            | Self::RateLimit
            | Self::ServerError
            | Self::InvalidResponse => AutoRetryPolicy::Generic {
                max_attempts: GENERIC_MAX_ATTEMPTS,
            },
            Self::ServerOverloaded => AutoRetryPolicy::ServerOverloaded {
                max_attempts: OVERLOAD_MAX_ATTEMPTS,
            },
            Self::UsageLimitReached
            | Self::Auth
            | Self::InvalidRequest
            | Self::PromptRejected
            | Self::ContentFilter
            | Self::ContextWindowExceeded
            | Self::OutputTokensExhausted
            | Self::ConnectivityUnavailable => AutoRetryPolicy::NoAutoRetry,
        }
    }

    #[must_use]
    pub fn is_auto_retryable(self) -> bool {
        self.auto_retry_policy().allows_auto_retry()
    }

    #[must_use]
    pub fn user_resume_policy(self) -> UserResumePolicy {
        match self {
            // A usage-limit window resets on a clock boundary ("try again at
            // 1:01 AM"). It remains user-resumable even though it is never
            // auto-retried; overload is also resumable after its bounded
            // automatic policy is exhausted.
            Self::Auth
            | Self::Network
            | Self::TimedOut
            | Self::RateLimit
            | Self::ServerError
            | Self::InvalidResponse
            | Self::ServerOverloaded
            | Self::UsageLimitReached
            | Self::InvalidRequest
            // An output-token-budget stop is terminal for automatic retry, but
            // the user recovers by freeing output room with a revised message
            // or settings within the same conversation.
            | Self::OutputTokensExhausted
            | Self::ConnectivityUnavailable
            | Self::PromptRejected => UserResumePolicy::Resumable,
            Self::ContentFilter | Self::ContextWindowExceeded => UserResumePolicy::NotResumable,
        }
    }

    #[must_use]
    pub fn is_user_resumable(self) -> bool {
        self.user_resume_policy().allows_user_resume()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const GENERIC: AutoRetryPolicy = AutoRetryPolicy::Generic {
        max_attempts: GENERIC_MAX_ATTEMPTS,
    };
    const OVERLOAD: AutoRetryPolicy = AutoRetryPolicy::ServerOverloaded {
        max_attempts: OVERLOAD_MAX_ATTEMPTS,
    };

    #[test]
    fn all_llm_error_kinds_have_explicit_auto_retry_and_user_resume_policy() {
        use LlmErrorKind::{
            Auth, ConnectivityUnavailable, ContentFilter, ContextWindowExceeded, InvalidRequest,
            InvalidResponse, Network, OutputTokensExhausted, PromptRejected, RateLimit,
            ServerError, ServerOverloaded, UsageLimitReached,
        };

        let cases = [
            (Network, GENERIC, UserResumePolicy::Resumable),
            (RateLimit, GENERIC, UserResumePolicy::Resumable),
            (
                UsageLimitReached,
                AutoRetryPolicy::NoAutoRetry,
                UserResumePolicy::Resumable,
            ),
            (ServerError, GENERIC, UserResumePolicy::Resumable),
            (ServerOverloaded, OVERLOAD, UserResumePolicy::Resumable),
            (
                Auth,
                AutoRetryPolicy::NoAutoRetry,
                UserResumePolicy::Resumable,
            ),
            (
                InvalidRequest,
                AutoRetryPolicy::NoAutoRetry,
                UserResumePolicy::Resumable,
            ),
            (
                PromptRejected,
                AutoRetryPolicy::NoAutoRetry,
                UserResumePolicy::Resumable,
            ),
            (InvalidResponse, GENERIC, UserResumePolicy::Resumable),
            (
                ContentFilter,
                AutoRetryPolicy::NoAutoRetry,
                UserResumePolicy::NotResumable,
            ),
            (
                ContextWindowExceeded,
                AutoRetryPolicy::NoAutoRetry,
                UserResumePolicy::NotResumable,
            ),
            (
                OutputTokensExhausted,
                AutoRetryPolicy::NoAutoRetry,
                UserResumePolicy::Resumable,
            ),
            (
                ConnectivityUnavailable,
                AutoRetryPolicy::NoAutoRetry,
                UserResumePolicy::Resumable,
            ),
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

        assert_eq!(
            LlmAttemptReason::from_kind(ServerOverloaded),
            Some(LlmAttemptReason::ServerOverloaded)
        );
        assert_eq!(LlmAttemptReason::from_kind(PromptRejected), None);
    }
}
