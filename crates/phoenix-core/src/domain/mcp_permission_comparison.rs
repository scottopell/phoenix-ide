//! Compare saved review facts. There is intentionally no dispatch decision here.

use std::collections::BTreeSet;

use super::mcp_consent::IssuedScopeEvidence;
use crate::mcp_oauth_grant::McpOAuthGrantId;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Consumer<'a> {
    Ordinary,
    OrdinarySharingEmber,
    Ember,
    Named(&'a str),
    Broker(&'a str),
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub struct GrantBinding<'a> {
    pub slot: &'a str,
    /// The caller's already-configured comparison resource. The broker uses
    /// its resource URI; native selection uses its exact configured endpoint.
    pub resource: &'a str,
    pub grant: McpOAuthGrantId,
}

#[derive(Clone, Copy)]
pub struct ToolReference<'a> {
    pub binding: GrantBinding<'a>,
    pub tools: &'a BTreeSet<String>,
}

#[derive(Clone, Copy)]
pub enum Review<'a> {
    Ember(ToolReference<'a>),
    Named {
        product: &'a str,
        reference: ToolReference<'a>,
    },
    Broker {
        client: &'a str,
        reference: ToolReference<'a>,
        scopes: &'a BTreeSet<String>,
    },
}

#[derive(Clone, Copy)]
pub struct SavedFacts<'a> {
    pub binding: GrantBinding<'a>,
    /// The already parsed exact set. This comparator never interprets a comma
    /// or changes the broker's existing parser or equality rules.
    pub scopes: Option<&'a BTreeSet<String>>,
    pub scope_evidence: IssuedScopeEvidence,
    pub expires_at: Option<i64>,
    pub renewal_evidence: RenewalEvidence,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RenewalEvidence {
    Unverified,
    CredentialAndTargetRecorded,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SavedExpiry {
    Unknown,
    NotExpired,
    Expired,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReviewComparison {
    NotRequiredByIndependentOrdinary,
    MissingReview,
    DifferentConsumer,
    NoSavedGrant,
    DifferentGrant,
    DifferentResource,
    ScopesUnavailable,
    DifferentScopes,
    ToolNotSelected,
    /// Saved review fields match; this does not establish input limits, account
    /// identity, freshness of the serving catalog, or authority to send/use data.
    ReferenceMatches,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Comparison {
    pub review: ReviewComparison,
    pub saved_expiry: SavedExpiry,
    pub renewal_evidence: RenewalEvidence,
    pub issued_scope_evidence: Option<IssuedScopeEvidence>,
}

/// Compare one consumer's existing review vocabulary against local observations.
/// A matching name is not proof that tool effects or every input were reviewed.
#[must_use]
pub fn compare(
    consumer: Consumer<'_>,
    review: Option<Review<'_>>,
    saved: Option<SavedFacts<'_>>,
    tool: &str,
    now: i64,
) -> Comparison {
    Comparison {
        review: compare_reference(consumer, review, saved, tool),
        saved_expiry: match saved.and_then(|facts| facts.expires_at) {
            Some(expires_at) if expires_at <= now => SavedExpiry::Expired,
            Some(_) => SavedExpiry::NotExpired,
            None => SavedExpiry::Unknown,
        },
        renewal_evidence: saved.map_or(RenewalEvidence::Unverified, |facts| facts.renewal_evidence),
        issued_scope_evidence: saved.map(|facts| facts.scope_evidence),
    }
}

fn compare_reference(
    consumer: Consumer<'_>,
    review: Option<Review<'_>>,
    saved: Option<SavedFacts<'_>>,
    tool: &str,
) -> ReviewComparison {
    use ReviewComparison::{
        DifferentConsumer, DifferentGrant, DifferentResource, DifferentScopes, MissingReview,
        NoSavedGrant, NotRequiredByIndependentOrdinary, ReferenceMatches, ScopesUnavailable,
        ToolNotSelected,
    };
    if consumer == Consumer::Ordinary {
        return NotRequiredByIndependentOrdinary;
    }
    let Some(review) = review else {
        return MissingReview;
    };
    let (reference, scopes) = match (consumer, review) {
        (Consumer::Ember | Consumer::OrdinarySharingEmber, Review::Ember(reference)) => {
            (reference, None)
        }
        (Consumer::Named(caller), Review::Named { product, reference }) if caller == product => {
            (reference, None)
        }
        (
            Consumer::Broker(caller),
            Review::Broker {
                client,
                reference,
                scopes,
            },
        ) if caller == client => (reference, Some(scopes)),
        _ => return DifferentConsumer,
    };
    let Some(saved) = saved else {
        return NoSavedGrant;
    };
    if saved.binding.grant != reference.binding.grant {
        return DifferentGrant;
    }
    if saved.binding.slot != reference.binding.slot
        || saved.binding.resource != reference.binding.resource
    {
        return DifferentResource;
    }
    if let Some(scopes) = scopes {
        match saved.scopes {
            None => return ScopesUnavailable,
            Some(actual) if actual != scopes => return DifferentScopes,
            Some(_) => {}
        }
    }
    if reference.tools.contains(tool) {
        ReferenceMatches
    } else {
        ToolNotSelected
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recorded_renewal_details_do_not_prove_a_matching_approval_or_a_live_bearer() {
        let binding = GrantBinding {
            slot: "fixture",
            resource: "https://fixture.invalid",
            grant: McpOAuthGrantId::from_bytes([1; 16]),
        };
        let tools = BTreeSet::from(["read".into()]);
        let reference = ToolReference {
            binding,
            tools: &tools,
        };
        let pin = Some(Review::Ember(reference));
        let saved = SavedFacts {
            binding,
            scopes: None,
            scope_evidence: IssuedScopeEvidence::Reported,
            expires_at: Some(10),
            renewal_evidence: RenewalEvidence::CredentialAndTargetRecorded,
        };
        let expired = compare(Consumer::Ember, pin, Some(saved), "read", 10);
        assert_eq!(expired.review, ReviewComparison::ReferenceMatches);
        assert_eq!(expired.saved_expiry, SavedExpiry::Expired);
        assert_eq!(
            expired.renewal_evidence,
            RenewalEvidence::CredentialAndTargetRecorded
        );
        let absent = compare(Consumer::Ember, pin, None, "read", 10);
        assert_eq!(absent.review, ReviewComparison::NoSavedGrant);
        assert_eq!(absent.saved_expiry, SavedExpiry::Unknown);
        let changed = SavedFacts {
            binding: GrantBinding {
                grant: McpOAuthGrantId::from_bytes([2; 16]),
                ..binding
            },
            ..saved
        };
        assert_eq!(
            compare(Consumer::Ember, pin, Some(changed), "read", 1).review,
            ReviewComparison::DifferentGrant
        );
    }

    #[test]
    fn scope_difference_is_visible_without_changing_native_review_fields() {
        let binding = GrantBinding {
            slot: "fixture",
            resource: "https://fixture.invalid",
            grant: McpOAuthGrantId::from_bytes([1; 16]),
        };
        let tools = BTreeSet::from(["read".into()]);
        let reference = ToolReference {
            binding,
            tools: &tools,
        };
        let pinned = BTreeSet::from(["a.read,b.read".into()]);
        let reordered = BTreeSet::from(["b.read,a.read".into()]);
        let facts = Some(SavedFacts {
            binding,
            scopes: Some(&reordered),
            scope_evidence: IssuedScopeEvidence::Unproven,
            expires_at: Some(5),
            renewal_evidence: RenewalEvidence::Unverified,
        });
        let named = Review::Named {
            product: "helper",
            reference,
        };
        let broker = Review::Broker {
            client: "job",
            reference,
            scopes: &pinned,
        };
        let named_result = compare(Consumer::Named("helper"), Some(named), facts, "read", 5);
        assert_eq!(named_result.review, ReviewComparison::ReferenceMatches);
        assert_eq!(named_result.saved_expiry, SavedExpiry::Expired);
        assert_eq!(named_result.renewal_evidence, RenewalEvidence::Unverified);
        assert_eq!(
            named_result.issued_scope_evidence,
            Some(IssuedScopeEvidence::Unproven)
        );
        for (consumer, review, expected) in [
            (
                Consumer::Broker("job"),
                Some(broker),
                ReviewComparison::DifferentScopes,
            ),
            (
                Consumer::Broker("other"),
                Some(broker),
                ReviewComparison::DifferentConsumer,
            ),
            (
                Consumer::Named("other"),
                Some(named),
                ReviewComparison::DifferentConsumer,
            ),
            (
                Consumer::Named("helper"),
                Some(broker),
                ReviewComparison::DifferentConsumer,
            ),
            (
                Consumer::Ordinary,
                None,
                ReviewComparison::NotRequiredByIndependentOrdinary,
            ),
            (
                Consumer::OrdinarySharingEmber,
                None,
                ReviewComparison::MissingReview,
            ),
            (
                Consumer::OrdinarySharingEmber,
                Some(named),
                ReviewComparison::DifferentConsumer,
            ),
            (
                Consumer::OrdinarySharingEmber,
                Some(Review::Ember(reference)),
                ReviewComparison::ReferenceMatches,
            ),
        ] {
            assert_eq!(compare(consumer, review, facts, "read", 1).review, expected);
        }
        assert_eq!(
            compare(Consumer::Named("helper"), Some(named), facts, "write", 1).review,
            ReviewComparison::ToolNotSelected
        );
    }
}
