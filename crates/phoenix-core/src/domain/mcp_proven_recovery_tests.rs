use super::super::mcp_consent::ConsentSource;
use super::*;
use crate::mcp_oauth_grant::McpOAuthGrantId;

const TARGET: ExchangeTarget<'static> = ExchangeTarget {
    issuer: "https://issuer.invalid",
    endpoint: "https://issuer.invalid/token",
    client: "fixture-client",
};

fn facts() -> GrantFacts<'static> {
    GrantFacts {
        binding: GrantBinding {
            slot: "calendar",
            resource: "https://provider.invalid/mcp",
            grant: McpOAuthGrantId::from_bytes([1; 16]),
        },
        target: Some(TARGET),
        account: AccountEvidence::VerifiedSubject {
            subject: "fixture-subject",
            tenant: TenantEvidence::NotApplicable,
        },
        scope_text: "read detail",
        scope_evidence: IssuedScopeEvidence::Reported,
        renewal_evidence: RenewalEvidence::CredentialAndTargetRecorded,
        expires_at: Some(30),
        revoked_locally: false,
    }
}

fn response(grant: GrantFacts<'_>) -> RecoveryResponse<'_> {
    RecoveryResponse {
        grant,
        lifetime: LifetimeEvidence::ProviderReported,
        refresh: RefreshCredentialEvidence::ProviderIssued,
    }
}

fn receipt<'a>(saved: GrantFacts<'a>, evidence: &'a ConsentRequestV1) -> OriginalConsent<'a> {
    OriginalConsent {
        binding: saved.binding,
        target: TARGET,
        evidence,
    }
}

#[test]
fn replacement_replays_the_original_request_and_not_issued_permissions() {
    let saved = facts();
    // The original request was narrower than the saved grant. Do not request `detail`.
    let evidence = ConsentRequestV1 {
        source: ConsentSource::DesktopConfiguration,
        scope: EffectiveScopeV1::Explicit("read".into()),
    };
    let ceiling = BTreeSet::from(["read", "detail"]);
    let plan =
        plan_replacement(saved, Some(receipt(saved, &evidence)), &ceiling, &["read"]).unwrap();
    assert_eq!(plan.explicit_scope_request(), "read");
    let candidate = GrantFacts {
        binding: GrantBinding {
            grant: McpOAuthGrantId::from_bytes([2; 16]),
            ..saved.binding
        },
        scope_text: "read",
        ..saved
    };
    assert_eq!(
        plan.check_candidate(saved, response(candidate), 30),
        Err(RecoveryBlock::ReplacementExpired)
    );
    assert_eq!(
        plan.check_candidate(
            saved,
            response(GrantFacts {
                renewal_evidence: RenewalEvidence::Unverified,
                ..candidate
            }),
            10,
        ),
        Err(RecoveryBlock::RenewalUnproven)
    );
    assert_eq!(plan.check_candidate(saved, response(candidate), 10), Ok(()));
    assert_eq!(
        plan.check_candidate(
            saved,
            response(GrantFacts {
                scope_text: "read detail",
                ..candidate
            }),
            10,
        ),
        Err(RecoveryBlock::ScopeOutsideReview)
    );
    assert_eq!(
        plan.check_candidate(
            saved,
            response(GrantFacts {
                account: AccountEvidence::Unverified,
                ..candidate
            }),
            10,
        ),
        Err(RecoveryBlock::AccountUnverified)
    );
    assert_eq!(
        plan.check_candidate(
            saved,
            response(GrantFacts {
                account: AccountEvidence::VerifiedSubject {
                    subject: "another",
                    tenant: TenantEvidence::NotApplicable
                },
                ..candidate
            }),
            10,
        ),
        Err(RecoveryBlock::AccountChanged)
    );
    assert_eq!(
        plan.check_candidate(candidate, response(candidate), 10),
        Err(RecoveryBlock::BindingChanged)
    );
    assert_eq!(
        plan.check_candidate(saved, response(saved), 10),
        Err(RecoveryBlock::BindingChanged)
    );
}

#[test]
fn replacement_does_not_guess_for_legacy_defaults_or_changed_scope() {
    let saved = GrantFacts {
        scope_text: "a.read,b.read",
        ..facts()
    };
    let ceiling = BTreeSet::from(["a.read,b.read"]);
    assert_eq!(
        plan_replacement(saved, None, &ceiling, &[]).err(),
        Some(RecoveryBlock::OriginalRequestUnproven)
    );
    let reconstructed = ConsentRequestV1 {
        source: ConsentSource::SavedGrant,
        scope: EffectiveScopeV1::Explicit("a.read,b.read".into()),
    };
    assert_eq!(
        plan_replacement(saved, Some(receipt(saved, &reconstructed)), &ceiling, &[]).err(),
        Some(RecoveryBlock::OriginalRequestUnproven)
    );
    for (scope, expected) in [
        (
            EffectiveScopeV1::Unproven,
            RecoveryBlock::OriginalRequestUnproven,
        ),
        (
            EffectiveScopeV1::Omitted,
            RecoveryBlock::ProviderDefaultsUnbounded,
        ),
        (
            EffectiveScopeV1::Explicit("b.read,a.read".into()),
            RecoveryBlock::ScopeOutsideReview,
        ),
        (
            EffectiveScopeV1::Explicit("a.read,b.read a.read,b.read".into()),
            RecoveryBlock::OriginalRequestUnproven,
        ),
    ] {
        let evidence = ConsentRequestV1 {
            source: ConsentSource::DesktopConfiguration,
            scope,
        };
        assert_eq!(
            plan_replacement(saved, Some(receipt(saved, &evidence)), &ceiling, &[]).err(),
            Some(expected)
        );
    }
    let evidence = ConsentRequestV1 {
        source: ConsentSource::DesktopConfiguration,
        scope: EffectiveScopeV1::Explicit("a.read,b.read".into()),
    };
    let original = Some(receipt(saved, &evidence));
    assert_eq!(
        plan_replacement(saved, original, &ceiling, &["a.read"]).err(),
        Some(RecoveryBlock::RequiredScopeMissing)
    );
    assert_eq!(
        plan_replacement(
            GrantFacts {
                scope_evidence: IssuedScopeEvidence::Unproven,
                ..saved
            },
            original,
            &ceiling,
            &[]
        )
        .err(),
        Some(RecoveryBlock::IssuedScopesUnproven)
    );
    assert_eq!(
        plan_replacement(
            GrantFacts {
                target: Some(ExchangeTarget {
                    client: "changed",
                    ..TARGET
                }),
                ..saved
            },
            original,
            &ceiling,
            &[]
        )
        .err(),
        Some(RecoveryBlock::BindingChanged)
    );
}

#[test]
fn renewal_preserves_an_exact_set_and_does_not_skip_unknown_predecessors() {
    let saved = facts();
    let plan = plan_renewal(saved).unwrap();
    let rotated = GrantFacts {
        scope_text: "detail read",
        scope_evidence: IssuedScopeEvidence::Reported,
        ..saved
    };
    assert_eq!(plan.check_rotation(saved, response(rotated), 10), Ok(()));
    assert_eq!(
        plan.check_rotation(
            saved,
            response(GrantFacts {
                scope_evidence: IssuedScopeEvidence::InheritedPredecessor,
                ..rotated
            }),
            10
        ),
        Err(RecoveryBlock::IssuedScopesUnproven)
    );
    assert_eq!(
        plan.check_rotation(
            saved,
            response(GrantFacts {
                scope_text: "read",
                ..rotated
            }),
            10,
        ),
        Err(RecoveryBlock::RenewalScopesChanged)
    );
    let unproven = GrantFacts {
        scope_evidence: IssuedScopeEvidence::Unproven,
        ..saved
    };
    let omitted = GrantFacts {
        scope_evidence: IssuedScopeEvidence::InheritedPredecessor,
        ..saved
    };
    assert_eq!(
        plan.check_rotation(unproven, response(omitted), 10),
        Err(RecoveryBlock::BindingChanged)
    );
    assert_eq!(
        plan_renewal(unproven).err(),
        Some(RecoveryBlock::IssuedScopesUnproven)
    );
    assert_eq!(
        plan_renewal(GrantFacts {
            renewal_evidence: RenewalEvidence::Unverified,
            ..saved
        })
        .err(),
        Some(RecoveryBlock::RenewalUnproven)
    );
}

#[test]
fn replacement_requires_exact_inherited_scopes_and_proven_response() {
    let saved = facts();
    let evidence = ConsentRequestV1 {
        source: ConsentSource::DesktopConfiguration,
        scope: EffectiveScopeV1::Explicit("read detail".into()),
    };
    let original = Some(receipt(saved, &evidence));
    let ceiling = BTreeSet::from(["read", "detail"]);
    let plan = plan_replacement(saved, original, &ceiling, &["read"]).unwrap();
    let candidate = GrantFacts {
        binding: GrantBinding {
            grant: McpOAuthGrantId::from_bytes([2; 16]),
            ..saved.binding
        },
        scope_text: "read",
        scope_evidence: IssuedScopeEvidence::InheritedRequest,
        ..saved
    };
    assert_eq!(
        plan.check_candidate(saved, response(candidate), 10),
        Err(RecoveryBlock::IssuedScopesUnproven)
    );
    let candidate = response(GrantFacts {
        scope_text: "read detail",
        ..candidate
    });
    assert_eq!(plan.check_candidate(saved, candidate, 10), Ok(()));
    assert_eq!(
        plan.check_candidate(
            saved,
            RecoveryResponse {
                lifetime: LifetimeEvidence::Unproven,
                ..candidate
            },
            10
        ),
        Err(RecoveryBlock::ReplacementExpiryUnproven)
    );
    assert_eq!(
        plan.check_candidate(
            saved,
            RecoveryResponse {
                refresh: RefreshCredentialEvidence::RetainedFromImmediatePredecessor,
                ..candidate
            },
            10
        ),
        Err(RecoveryBlock::RenewalUnproven)
    );
}

#[test]
fn renewal_checks_revocation_tenant_account_target_and_lineage() {
    let saved = facts();
    assert_eq!(
        plan_renewal(GrantFacts {
            revoked_locally: true,
            ..saved
        })
        .err(),
        Some(RecoveryBlock::SavedGrantRevoked)
    );
    let tenant_grant = GrantFacts {
        account: AccountEvidence::VerifiedSubject {
            subject: "fixture-subject",
            tenant: TenantEvidence::Verified("tenant-a"),
        },
        ..saved
    };
    let tenant_renewal = plan_renewal(tenant_grant).unwrap();
    let different_tenant = GrantFacts {
        account: AccountEvidence::VerifiedSubject {
            subject: "fixture-subject",
            tenant: TenantEvidence::Verified("tenant-b"),
        },
        ..saved
    };
    assert_eq!(
        tenant_renewal.check_rotation(tenant_grant, response(different_tenant), 10),
        Err(RecoveryBlock::AccountChanged)
    );
    assert_eq!(
        plan_renewal(GrantFacts {
            account: AccountEvidence::VerifiedSubject {
                subject: "fixture-subject",
                tenant: TenantEvidence::Unverified,
            },
            ..saved
        })
        .err(),
        Some(RecoveryBlock::AccountUnverified)
    );
    let renewal = plan_renewal(saved).unwrap();
    let rotated = RecoveryResponse {
        refresh: RefreshCredentialEvidence::RetainedFromImmediatePredecessor,
        ..response(saved)
    };
    assert_eq!(renewal.check_rotation(saved, rotated, 10), Ok(()));
    assert_eq!(
        renewal.check_rotation(
            saved,
            response(GrantFacts {
                account: AccountEvidence::VerifiedSubject {
                    subject: "different",
                    tenant: TenantEvidence::NotApplicable
                },
                ..saved
            }),
            10
        ),
        Err(RecoveryBlock::AccountChanged)
    );
    assert_eq!(
        renewal.check_rotation(
            saved,
            response(GrantFacts {
                target: Some(ExchangeTarget {
                    client: "different",
                    ..TARGET
                }),
                ..saved
            }),
            10
        ),
        Err(RecoveryBlock::BindingChanged)
    );
    assert_eq!(
        renewal.check_rotation(
            saved,
            response(GrantFacts {
                binding: GrantBinding {
                    grant: McpOAuthGrantId::from_bytes([2; 16]),
                    ..saved.binding
                },
                ..saved
            }),
            10
        ),
        Err(RecoveryBlock::BindingChanged)
    );
}
