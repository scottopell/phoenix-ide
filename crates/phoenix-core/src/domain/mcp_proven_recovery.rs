//! Plan only from proven, exact evidence. No I/O, consent start or permission to dispatch.

use std::collections::BTreeSet;

use super::mcp_consent::{
    exact_scope_tokens_v1, ConsentRequestV1, ConsentSource, EffectiveScopeV1, IssuedScopeEvidence,
};
use super::mcp_permission_comparison::{GrantBinding, RenewalEvidence};

#[derive(Clone, Copy, PartialEq, Eq)]
pub struct ExchangeTarget<'a> {
    pub issuer: &'a str,
    pub endpoint: &'a str,
    pub client: &'a str,
}

/// Callers must distinguish an actual, issuer-scoped account verification from
/// a lineage ID, receipt, or generic confirmation. This type does not verify it.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum AccountEvidence<'a> {
    Unverified,
    VerifiedSubject {
        subject: &'a str,
        tenant: TenantEvidence<'a>,
    },
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum TenantEvidence<'a> {
    /// Only for a provider contract that establishes there is no separate tenant.
    NotApplicable,
    Verified(&'a str),
    Unverified,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub struct GrantFacts<'a> {
    pub binding: GrantBinding<'a>,
    pub target: Option<ExchangeTarget<'a>>,
    pub account: AccountEvidence<'a>,
    pub scope_text: &'a str,
    pub scope_evidence: IssuedScopeEvidence,
    pub renewal_evidence: RenewalEvidence,
    pub expires_at: Option<i64>,
    pub revoked_locally: bool,
}

/// Response evidence established separately from compatibility fallback values.
#[derive(Clone, Copy)]
pub struct RecoveryResponse<'a> {
    pub grant: GrantFacts<'a>,
    pub lifetime: LifetimeEvidence,
    pub refresh: RefreshCredentialEvidence,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum LifetimeEvidence {
    ProviderReported,
    Unproven,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum RefreshCredentialEvidence {
    ProviderIssued,
    RetainedFromImmediatePredecessor,
    Unproven,
}

/// The recorded request bound to the exact exchange and grant it produced.
#[derive(Clone, Copy)]
pub struct OriginalConsent<'a> {
    pub binding: GrantBinding<'a>,
    pub target: ExchangeTarget<'a>,
    pub evidence: &'a ConsentRequestV1,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecoveryBlock {
    OriginalRequestUnproven,
    ProviderDefaultsUnbounded,
    IssuedScopesUnproven,
    ScopeOutsideReview,
    RequiredScopeMissing,
    ExchangeTargetUnproven,
    BindingChanged,
    AccountUnverified,
    AccountChanged,
    RenewalUnproven,
    RenewalScopesChanged,
    SavedGrantRevoked,
    ReplacementExpiryUnproven,
    ReplacementExpired,
}

pub struct ReplacementPlan<'a> {
    predecessor: GrantFacts<'a>,
    original_scope_text: &'a str,
    requested: BTreeSet<&'a str>,
    required: &'a [&'a str],
}

pub struct RenewalPlan<'a> {
    predecessor: GrantFacts<'a>,
    scope_ceiling: BTreeSet<&'a str>,
}

/// Plan the single supported replay case: a bounded, exact original request
/// that still fits the separately reviewed ceiling, current grant and minimum.
///
/// # Errors
/// Refuses missing or ambiguous evidence, provider defaults, binding changes and scope changes.
pub fn plan_replacement<'a>(
    saved: GrantFacts<'a>,
    original: Option<OriginalConsent<'a>>,
    reviewed_ceiling: &BTreeSet<&str>,
    required: &'a [&'a str],
) -> Result<ReplacementPlan<'a>, RecoveryBlock> {
    use RecoveryBlock::{BindingChanged, OriginalRequestUnproven, ProviderDefaultsUnbounded};
    let original = original.ok_or(OriginalRequestUnproven)?;
    // Recording a compatibility replacement does not make its reconstructed
    // request the original consent intent for later replay.
    if original.evidence.source == ConsentSource::SavedGrant {
        return Err(OriginalRequestUnproven);
    }
    check_not_revoked(saved)?;
    let original_scope_text = match &original.evidence.scope {
        EffectiveScopeV1::Explicit(text) => text.as_str(),
        EffectiveScopeV1::Omitted => return Err(ProviderDefaultsUnbounded),
        EffectiveScopeV1::Unproven => return Err(OriginalRequestUnproven),
    };
    if original.binding != saved.binding || original.target != proven_target(saved)? {
        return Err(BindingChanged);
    }
    verified_subject(saved.account)?;
    let requested = exact_scope_tokens_v1(original_scope_text).ok_or(OriginalRequestUnproven)?;
    let issued = proven_scopes(saved)?;
    if !requested.is_subset(reviewed_ceiling) || !requested.is_subset(&issued) {
        return Err(RecoveryBlock::ScopeOutsideReview);
    }
    check_minimum(&requested, required)?;
    Ok(ReplacementPlan {
        predecessor: saved,
        original_scope_text,
        requested,
        required,
    })
}

impl ReplacementPlan<'_> {
    /// Only the original text is replayable, not the currently granted strings.
    #[must_use]
    pub const fn explicit_scope_request(&self) -> &str {
        self.original_scope_text
    }

    /// Compare a candidate after exchange. The owning runtime must still check
    /// owner intent, the actual outgoing URL, connection epoch and conditional save.
    ///
    /// # Errors
    /// Refuses a stale predecessor, an unverified or changed account, or a grant
    /// outside the request or missing required scopes.
    pub fn check_candidate(
        &self,
        current: GrantFacts<'_>,
        response: RecoveryResponse<'_>,
        now: i64,
    ) -> Result<(), RecoveryBlock> {
        let candidate = response.grant;
        if self.predecessor != current
            || candidate.binding.slot != current.binding.slot
            || candidate.binding.resource != current.binding.resource
            || candidate.binding.grant == current.binding.grant
        {
            return Err(RecoveryBlock::BindingChanged);
        }
        check_same_authority(current, candidate)?;
        check_usable_response(response, now)?;
        if response.refresh != RefreshCredentialEvidence::ProviderIssued {
            return Err(RecoveryBlock::RenewalUnproven);
        }
        if candidate.scope_evidence == IssuedScopeEvidence::InheritedPredecessor
            || (candidate.scope_evidence == IssuedScopeEvidence::InheritedRequest
                && candidate.scope_text != self.original_scope_text)
        {
            return Err(RecoveryBlock::IssuedScopesUnproven);
        }
        let issued = proven_scopes(candidate)?;
        if !issued.is_subset(&self.requested) {
            return Err(RecoveryBlock::ScopeOutsideReview);
        }
        check_minimum(&issued, self.required)
    }
}

/// Plan a same-grant renewal only when the existing grant's evidence is proven.
/// This never starts consent or interprets an omitted response itself.
///
/// # Errors
/// Refuses missing renewal evidence, missing account, or unproven scopes or target.
pub fn plan_renewal(saved: GrantFacts<'_>) -> Result<RenewalPlan<'_>, RecoveryBlock> {
    check_not_revoked(saved)?;
    if saved.renewal_evidence != RenewalEvidence::CredentialAndTargetRecorded {
        return Err(RecoveryBlock::RenewalUnproven);
    }
    proven_target(saved)?;
    verified_subject(saved.account)?;
    Ok(RenewalPlan {
        predecessor: saved,
        scope_ceiling: proven_scopes(saved)?,
    })
}

impl RenewalPlan<'_> {
    /// Compare the effective response after the protocol's evidence check.
    /// Do not use this to revive a prior review after a change or unknown gap.
    ///
    /// # Errors
    /// Refuses a stale predecessor, changed lineage, account, target or scopes.
    pub fn check_rotation(
        &self,
        current: GrantFacts<'_>,
        response: RecoveryResponse<'_>,
        now: i64,
    ) -> Result<(), RecoveryBlock> {
        let renewed = response.grant;
        if self.predecessor != current || current.binding != renewed.binding {
            return Err(RecoveryBlock::BindingChanged);
        }
        check_same_authority(current, renewed)?;
        check_usable_response(response, now)?;
        if renewed.scope_evidence == IssuedScopeEvidence::InheritedRequest
            || (renewed.scope_evidence == IssuedScopeEvidence::InheritedPredecessor
                && renewed.scope_text != current.scope_text)
        {
            return Err(RecoveryBlock::IssuedScopesUnproven);
        }
        if proven_scopes(renewed)? != self.scope_ceiling {
            return Err(RecoveryBlock::RenewalScopesChanged);
        }
        Ok(())
    }
}

fn check_not_revoked(facts: GrantFacts<'_>) -> Result<(), RecoveryBlock> {
    if facts.revoked_locally {
        return Err(RecoveryBlock::SavedGrantRevoked);
    }
    Ok(())
}

fn check_usable_response(response: RecoveryResponse<'_>, now: i64) -> Result<(), RecoveryBlock> {
    let facts = response.grant;
    check_not_revoked(facts)?;
    if response.lifetime != LifetimeEvidence::ProviderReported {
        return Err(RecoveryBlock::ReplacementExpiryUnproven);
    }
    let expiry = facts
        .expires_at
        .ok_or(RecoveryBlock::ReplacementExpiryUnproven)?;
    if expiry <= now {
        return Err(RecoveryBlock::ReplacementExpired);
    }
    if facts.renewal_evidence != RenewalEvidence::CredentialAndTargetRecorded
        || response.refresh == RefreshCredentialEvidence::Unproven
    {
        return Err(RecoveryBlock::RenewalUnproven);
    }
    Ok(())
}

fn proven_target(facts: GrantFacts<'_>) -> Result<ExchangeTarget<'_>, RecoveryBlock> {
    facts
        .target
        .filter(|t| !t.issuer.is_empty() && !t.endpoint.is_empty() && !t.client.is_empty())
        .ok_or(RecoveryBlock::ExchangeTargetUnproven)
}

fn verified_subject(
    account: AccountEvidence<'_>,
) -> Result<(&str, TenantEvidence<'_>), RecoveryBlock> {
    if let AccountEvidence::VerifiedSubject { subject, tenant } = account {
        let known_tenant = match tenant {
            TenantEvidence::NotApplicable => true,
            TenantEvidence::Verified(id) => !id.is_empty(),
            TenantEvidence::Unverified => false,
        };
        if known_tenant && !subject.is_empty() {
            return Ok((subject, tenant));
        }
    }
    Err(RecoveryBlock::AccountUnverified)
}

fn check_same_authority(
    before: GrantFacts<'_>,
    after: GrantFacts<'_>,
) -> Result<(), RecoveryBlock> {
    if proven_target(before)? != proven_target(after)? {
        return Err(RecoveryBlock::BindingChanged);
    }
    if verified_subject(before.account)? != verified_subject(after.account)? {
        return Err(RecoveryBlock::AccountChanged);
    }
    Ok(())
}

fn proven_scopes(facts: GrantFacts<'_>) -> Result<BTreeSet<&str>, RecoveryBlock> {
    if facts.scope_evidence == IssuedScopeEvidence::Unproven {
        return Err(RecoveryBlock::IssuedScopesUnproven);
    }
    exact_scope_tokens_v1(facts.scope_text).ok_or(RecoveryBlock::IssuedScopesUnproven)
}

fn check_minimum(scopes: &BTreeSet<&str>, required: &[&str]) -> Result<(), RecoveryBlock> {
    if required.iter().all(|scope| scopes.contains(scope)) {
        Ok(())
    } else {
        Err(RecoveryBlock::RequiredScopeMissing)
    }
}

#[cfg(test)]
#[path = "mcp_proven_recovery_tests.rs"]
mod tests;
