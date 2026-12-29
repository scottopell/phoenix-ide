//! Actionable, redacted status for one already-selected consumer and operation.
//! Keep the current admission observation separate from a saved-facts comparison.

use super::mcp_permission_comparison::{Comparison, ReviewComparison, SavedExpiry};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LocalCheck {
    NotChecked,
    LocallyCleared,
    ReviewRequired,
    SignInRequired,
    Unavailable,
}

/// An observation from the current recovery owner, not inferred from the
/// presence or absence of a refresh token, target or consent receipt.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecoveryStatus {
    NotEstablished,
    VerifiedRenewalPath,
    OwnerSignInAvailable,
    ProviderRefusedPermissions,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ConsumerStatus {
    CachedOrdinaryToolAvailable,
    CachedOrdinaryToolLoginExpired,
    NotChecked,
    LocalChecksPassed,
    ReviewAccess,
    AccessExpiredRenewalUnverified,
    AccessExpiredVerifiedRenewal,
    VerifiedRenewalAvailable,
    AskOwnerToSignIn,
    CheckProviderPermissions,
    SignInPathUnverified,
    Unavailable,
}

impl ConsumerStatus {
    #[must_use]
    pub const fn message(self) -> &'static str {
        match self {
            Self::CachedOrdinaryToolAvailable => "The ordinary tool is in the current local catalog. Provider access and results have not been verified.",
            Self::CachedOrdinaryToolLoginExpired => "The tool is listed, but the saved login expired. Access and automatic renewal have not been verified.",
            Self::NotChecked => "Access not checked for this consumer.",
            Self::LocalChecksPassed => "Local access checks passed. Provider access and results have not been verified.",
            Self::ReviewAccess => "Review this consumer’s access to the current login and operation.",
            Self::AccessExpiredRenewalUnverified => "Saved access expired. Automatic renewal isn’t verified for this consumer.",
            Self::AccessExpiredVerifiedRenewal => "Saved access expired. This consumer can ask the existing renewal path to check again.",
            Self::VerifiedRenewalAvailable => "This consumer does not have usable access. The existing renewal path is available.",
            Self::AskOwnerToSignIn => "Ask the owner to sign in using the available control. Approval won’t transfer to the new login.",
            Self::CheckProviderPermissions => "The provider refused the requested permissions. Check what the provider accepts before trying again.",
            Self::SignInPathUnverified => "This consumer needs sign-in, but a supported recovery action hasn’t been verified.",
            Self::Unavailable => "Access couldn’t be checked for this consumer. Check the connection or try checking status later.",
        }
    }
}

/// Project a status without calling the provider, granting access, or authorizing
/// the next action. Supply check and recovery observations for the *same*
/// consumer, operation and snapshot. Connection Ready is not an input.
#[must_use]
pub fn consumer_status(
    comparison: Comparison,
    check: LocalCheck,
    recovery: RecoveryStatus,
) -> ConsumerStatus {
    if matches!(check, LocalCheck::ReviewRequired) {
        return ConsumerStatus::ReviewAccess;
    }
    if matches!(check, LocalCheck::Unavailable) {
        return ConsumerStatus::Unavailable;
    }
    if matches!(check, LocalCheck::SignInRequired) {
        return match recovery {
            RecoveryStatus::ProviderRefusedPermissions => ConsumerStatus::CheckProviderPermissions,
            RecoveryStatus::OwnerSignInAvailable => ConsumerStatus::AskOwnerToSignIn,
            RecoveryStatus::VerifiedRenewalPath
                if matches!(comparison.saved_expiry, SavedExpiry::Expired) =>
            {
                ConsumerStatus::AccessExpiredVerifiedRenewal
            }
            RecoveryStatus::NotEstablished
                if matches!(comparison.saved_expiry, SavedExpiry::Expired) =>
            {
                ConsumerStatus::AccessExpiredRenewalUnverified
            }
            RecoveryStatus::VerifiedRenewalPath => ConsumerStatus::VerifiedRenewalAvailable,
            RecoveryStatus::NotEstablished => ConsumerStatus::SignInPathUnverified,
        };
    }
    if matches!(check, LocalCheck::LocallyCleared) {
        if !matches!(
            comparison.review,
            ReviewComparison::ReferenceMatches | ReviewComparison::NotRequiredByIndependentOrdinary
        ) {
            return ConsumerStatus::Unavailable;
        }
        return ConsumerStatus::LocalChecksPassed;
    }
    ConsumerStatus::NotChecked
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::mcp_permission_comparison::RenewalEvidence;

    fn matching(expiry: SavedExpiry) -> Comparison {
        Comparison {
            review: ReviewComparison::ReferenceMatches,
            saved_expiry: expiry,
            renewal_evidence: RenewalEvidence::CredentialAndTargetRecorded,
            issued_scope_evidence: None,
        }
    }

    #[test]
    fn a_matching_expired_grant_with_recorded_details_does_not_promise_renewal() {
        let saved = matching(SavedExpiry::Expired);
        assert_eq!(
            consumer_status(
                saved,
                LocalCheck::SignInRequired,
                RecoveryStatus::NotEstablished
            ),
            ConsumerStatus::AccessExpiredRenewalUnverified
        );
        assert_eq!(
            consumer_status(
                saved,
                LocalCheck::SignInRequired,
                RecoveryStatus::VerifiedRenewalPath
            ),
            ConsumerStatus::AccessExpiredVerifiedRenewal
        );
        assert_eq!(
            consumer_status(
                saved,
                LocalCheck::SignInRequired,
                RecoveryStatus::ProviderRefusedPermissions
            ),
            ConsumerStatus::CheckProviderPermissions
        );
        assert_eq!(
            consumer_status(
                saved,
                LocalCheck::SignInRequired,
                RecoveryStatus::OwnerSignInAvailable
            ),
            ConsumerStatus::AskOwnerToSignIn
        );
    }

    #[test]
    fn local_check_is_consumer_specific_and_not_result_evidence() {
        let saved = matching(SavedExpiry::NotExpired);
        assert_eq!(
            consumer_status(
                saved,
                LocalCheck::SignInRequired,
                RecoveryStatus::VerifiedRenewalPath
            ),
            ConsumerStatus::VerifiedRenewalAvailable
        );
        assert_eq!(
            consumer_status(
                saved,
                LocalCheck::NotChecked,
                RecoveryStatus::NotEstablished
            ),
            ConsumerStatus::NotChecked
        );
        assert_eq!(
            consumer_status(
                saved,
                LocalCheck::LocallyCleared,
                RecoveryStatus::NotEstablished
            ),
            ConsumerStatus::LocalChecksPassed
        );
        let different = Comparison {
            review: ReviewComparison::DifferentConsumer,
            ..saved
        };
        assert_eq!(
            consumer_status(
                different,
                LocalCheck::LocallyCleared,
                RecoveryStatus::NotEstablished
            ),
            ConsumerStatus::Unavailable
        );
        assert_eq!(
            consumer_status(
                different,
                LocalCheck::ReviewRequired,
                RecoveryStatus::NotEstablished
            ),
            ConsumerStatus::ReviewAccess
        );
    }
}
