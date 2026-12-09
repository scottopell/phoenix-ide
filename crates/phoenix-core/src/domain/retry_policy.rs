//! Retry/resume classification for LLM errors. Co-owned by the llm error
//! taxonomy and the persisted error-kind schema, so it lives in the base crate.

pub const GENERIC_MAX_ATTEMPTS: u32 = 3;
pub const OVERLOAD_MAX_ATTEMPTS: u32 = 5;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AutoRetryPolicy {
    /// Existing transient-error policy: three total attempts.
    Generic {
        max_attempts: u32,
    },
    /// Capacity-specific policy, kept distinct from generic transient failures.
    ServerOverloaded {
        max_attempts: u32,
    },
    NoAutoRetry,
}

impl AutoRetryPolicy {
    #[must_use]
    pub fn allows_auto_retry(self) -> bool {
        !matches!(self, Self::NoAutoRetry)
    }

    #[must_use]
    pub fn max_attempts(self) -> Option<u32> {
        match self {
            Self::Generic { max_attempts } | Self::ServerOverloaded { max_attempts } => {
                Some(max_attempts)
            }
            Self::NoAutoRetry => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UserResumePolicy {
    Resumable,
    NotResumable,
}

impl UserResumePolicy {
    #[must_use]
    pub fn allows_user_resume(self) -> bool {
        matches!(self, Self::Resumable)
    }
}

/// Minimum silent attempt duration that makes an identical retry pointless.
pub const SILENT_STALL_THRESHOLD: std::time::Duration = std::time::Duration::from_secs(120);

/// Wall-clock duration and provider stream events of one LLM attempt, or of a
/// retry episode when summed across attempts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LlmAttemptTiming {
    pub elapsed_ms: u64,
    pub provider_event_count: u32,
}

impl LlmAttemptTiming {
    /// No provider event arrived for at least [`SILENT_STALL_THRESHOLD`].
    #[must_use]
    pub fn is_silent_stall(&self) -> bool {
        self.provider_event_count == 0
            && u128::from(self.elapsed_ms) >= SILENT_STALL_THRESHOLD.as_millis()
    }
}

/// Timing of a failed streaming LLM attempt. `episode` spans attempt 1's
/// dispatch to this failure, backoff included, with events summed across
/// attempts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LlmFailureObservation {
    pub attempt: LlmAttemptTiming,
    pub episode: LlmAttemptTiming,
}

impl LlmFailureObservation {
    #[must_use]
    pub fn is_silent_stall(&self) -> bool {
        self.attempt.is_silent_stall()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn timing(elapsed_ms: u64, provider_event_count: u32) -> LlmAttemptTiming {
        LlmAttemptTiming {
            elapsed_ms,
            provider_event_count,
        }
    }

    #[test]
    fn silent_stall_threshold_is_inclusive() {
        assert!(!timing(119_999, 0).is_silent_stall());
        assert!(timing(120_000, 0).is_silent_stall());
        assert!(timing(301_000, 0).is_silent_stall());
    }

    #[test]
    fn any_provider_event_rules_out_silent_stall() {
        assert!(!timing(600_000, 1).is_silent_stall());
    }

    #[test]
    fn observation_judges_the_attempt_not_the_episode() {
        let observation = LlmFailureObservation {
            attempt: timing(2_000, 0),
            episode: timing(300_000, 0),
        };
        assert!(!observation.is_silent_stall());
        let observation = LlmFailureObservation {
            attempt: timing(300_000, 0),
            episode: timing(310_000, 12),
        };
        assert!(observation.is_silent_stall());
    }
}
