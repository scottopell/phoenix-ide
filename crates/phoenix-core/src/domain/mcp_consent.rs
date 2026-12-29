//! Nonsecret, observational evidence. None of these values authorizes dispatch.

pub const MAX_CONSENT_SCOPE_BYTES: usize = 16 * 1024;

/// The inputs to request selection, not an assertion that the provider accepted them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConsentSource {
    Ordinary {
        configured: bool,
        challenge: bool,
        metadata: bool,
        prior: bool,
    },
    SavedGrant,
    DesktopConfiguration,
    /// Reserved persisted source for explicit owner review; no producer until
    /// that flow ships. Keep the v1 discriminants and migration stable.
    OwnerReviewedFreshRequest,
}

impl ConsentSource {
    #[must_use]
    pub fn as_v1(self) -> i64 {
        match self {
            Self::Ordinary {
                configured,
                challenge,
                metadata,
                prior,
            } => {
                i64::from(configured)
                    | (i64::from(challenge) << 1)
                    | (i64::from(metadata) << 2)
                    | (i64::from(prior) << 3)
            }
            Self::SavedGrant => 16,
            Self::DesktopConfiguration => 17,
            Self::OwnerReviewedFreshRequest => 18,
        }
    }

    #[must_use]
    pub fn from_v1(bits: i64) -> Option<Self> {
        match bits {
            0..=15 => Some(Self::Ordinary {
                configured: bits & 1 != 0,
                challenge: bits & 2 != 0,
                metadata: bits & 4 != 0,
                prior: bits & 8 != 0,
            }),
            16 => Some(Self::SavedGrant),
            17 => Some(Self::DesktopConfiguration),
            18 => Some(Self::OwnerReviewedFreshRequest),
            _ => None,
        }
    }
}

#[derive(Clone, PartialEq, Eq)]
pub enum EffectiveScopeV1 {
    Unproven,
    Omitted,
    Explicit(String),
}

impl std::fmt::Debug for EffectiveScopeV1 {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Unproven => "Unproven",
            Self::Omitted => "Omitted",
            Self::Explicit(_) => "Explicit([redacted])",
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConsentRequestV1 {
    pub source: ConsentSource,
    pub scope: EffectiveScopeV1,
}

/// Classification of the provider's scope member, not the legacy decoder's fallback.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
#[repr(i64)]
pub enum ScopeObservation {
    #[default]
    Unproven = 0,
    Reported = 1,
    Omitted = 2,
}

/// Scope evidence already saved alongside the current grant's effective permissions.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(i64)]
pub enum IssuedScopeEvidence {
    Unproven = 0,
    Reported = 1,
    InheritedRequest = 2,
    InheritedPredecessor = 3,
}

/// Parse version-one evidence, not the older flow's compatibility decoder.
/// Commas are literal; only ASCII spaces separate tokens.
#[must_use]
pub fn exact_scope_tokens_v1(text: &str) -> Option<std::collections::BTreeSet<&str>> {
    if text.len() > MAX_CONSENT_SCOPE_BYTES {
        return None;
    }
    let mut tokens = std::collections::BTreeSet::new();
    for token in text.split(' ') {
        if token.is_empty()
            || !token
                .bytes()
                .all(|b| matches!(b, b'!' | b'#'..=b'[' | b']'..=b'~'))
            || !tokens.insert(token)
        {
            return None;
        }
    }
    Some(tokens)
}

/// Exact, bounded saved metadata for an owner-only legacy replacement.
pub struct LegacyScopeSnapshot {
    pub scopes: String,
    pub expires_at: i64,
    pub loopback_registration_id: Option<i64>,
}
