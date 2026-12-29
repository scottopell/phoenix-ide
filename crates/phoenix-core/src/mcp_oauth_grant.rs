//! Stable identity of one saved MCP OAuth authorization, not an account ID.

use std::{fmt, str::FromStr};

use serde::{Deserialize, Serialize};
use uuid::Uuid;

#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, PartialEq, Serialize)]
#[serde(transparent)]
pub struct McpOAuthGrantId(Uuid);

impl McpOAuthGrantId {
    #[must_use]
    pub fn generate() -> Self {
        Self(Uuid::new_v4())
    }

    #[must_use]
    pub const fn from_bytes(bytes: [u8; 16]) -> Self {
        Self(Uuid::from_bytes(bytes))
    }

    #[must_use]
    pub const fn as_bytes(&self) -> &[u8; 16] {
        self.0.as_bytes()
    }
}

impl fmt::Display for McpOAuthGrantId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(&self.0, f)
    }
}

impl FromStr for McpOAuthGrantId {
    type Err = uuid::Error;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        value.parse().map(Self)
    }
}

/// Scope membership for a guarded replacement, never for ordinary admission or a broker pin.
#[derive(Clone, Copy)]
pub enum ReadyReplacementScopeCeiling<'a> {
    Literal(&'a [String]),
    LegacyGoogleIdentity(&'a [String]),
}

impl<'a> ReadyReplacementScopeCeiling<'a> {
    #[must_use]
    pub const fn raw(self) -> &'a [String] {
        match self {
            Self::Literal(scopes) | Self::LegacyGoogleIdentity(scopes) => scopes,
        }
    }

    #[must_use]
    pub fn covers(self, scope_text: &str) -> bool {
        match self {
            Self::Literal(ceiling) => scope_text
                .split(' ')
                .all(|scope| !scope.is_empty() && ceiling.iter().any(|allowed| allowed == scope)),
            Self::LegacyGoogleIdentity(ceiling) => {
                use crate::domain::mcp_consent::exact_scope_tokens_v1;
                let raw_ceiling = ceiling.join(" ");
                let (Some(requested), Some(allowed)) = (
                    exact_scope_tokens_v1(scope_text),
                    exact_scope_tokens_v1(&raw_ceiling),
                ) else {
                    return false;
                };
                let count = requested.len();
                let requested: std::collections::BTreeSet<_> =
                    requested.into_iter().map(google_identity_scope).collect();
                let allowed = allowed.into_iter().map(google_identity_scope).collect();
                requested.len() == count && requested.is_subset(&allowed)
            }
        }
    }
}

fn google_identity_scope(scope: &str) -> &str {
    match scope {
        "https://www.googleapis.com/auth/userinfo.email" => "email",
        "https://www.googleapis.com/auth/userinfo.profile" => "profile",
        _ => scope,
    }
}

/// The protected Gmail Desktop grant kinds the direct owner can remove locally.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RemovableGmailDesktopGrantKind {
    Management,
    BlockedLegacy,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
pub struct RemovableGmailDesktopGrant {
    pub grant_id: McpOAuthGrantId,
    pub kind: RemovableGmailDesktopGrantKind,
}

/// Nonsecret fingerprint binding a Gmail Desktop grant to its opened-file facts.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum GmailDesktopBinding {
    Configured([u8; 32]),
    SharedManagement([u8; 32]),
}

impl GmailDesktopBinding {
    #[must_use]
    pub const fn from_bytes(bytes: [u8; 32]) -> Self {
        Self::Configured(bytes)
    }

    #[must_use]
    pub const fn as_bytes(&self) -> &[u8; 32] {
        match self {
            Self::Configured(bytes) | Self::SharedManagement(bytes) => bytes,
        }
    }

    #[must_use]
    pub const fn is_management(self) -> bool {
        matches!(self, Self::SharedManagement(_))
    }
}

pub const GMAIL_DESKTOP_READ_SCOPES: [&str; 2] = [
    "https://www.googleapis.com/auth/gmail.messages.readonly",
    "https://www.googleapis.com/auth/gmail.labels.readonly",
];

pub const GMAIL_DESKTOP_MANAGEMENT_SCOPES: [&str; 4] = [
    GMAIL_DESKTOP_READ_SCOPES[0],
    GMAIL_DESKTOP_READ_SCOPES[1],
    "https://www.googleapis.com/auth/gmail.messages.modify",
    "https://www.googleapis.com/auth/gmail.settings.filters.readonly",
];

#[must_use]
pub fn exact_gmail_desktop_scopes<'a>(
    scopes: impl Iterator<Item = &'a str>,
    expected: &[&str],
) -> bool {
    let actual: Vec<_> = scopes.take(expected.len().saturating_add(1)).collect();
    actual.len() == expected.len() && expected.iter().all(|scope| actual.contains(scope))
}

/// The only cross-scope Desktop replacement. Its target is distinct from a
/// Desktop grant saved by ordinary configured-scope consent.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct GmailDesktopManagementUpgrade {
    predecessor: GmailDesktopBinding,
}

impl GmailDesktopManagementUpgrade {
    #[must_use]
    pub const fn new(predecessor: GmailDesktopBinding) -> Option<Self> {
        match predecessor {
            GmailDesktopBinding::Configured(_) => Some(Self { predecessor }),
            GmailDesktopBinding::SharedManagement(_) => None,
        }
    }

    #[must_use]
    pub const fn predecessor(self) -> GmailDesktopBinding {
        self.predecessor
    }

    #[must_use]
    pub fn target(self) -> GmailDesktopBinding {
        use sha2::{Digest, Sha256};
        let mut hash = Sha256::new();
        hash.update(b"phoenix-gmail-desktop-shared-management-v1\0");
        hash.update(self.predecessor.as_bytes());
        for scope in GMAIL_DESKTOP_MANAGEMENT_SCOPES {
            hash.update(scope.as_bytes());
            hash.update([0]);
        }
        GmailDesktopBinding::SharedManagement(hash.finalize().into())
    }
}

/// Saved grant metadata for a native pin, without credential material.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum NativeOAuthGrantCandidate {
    RefreshBound(McpOAuthGrantId),
    Legacy(McpOAuthGrantId),
}

/// Authorization-code exchange target that a pinned native refresh may reuse.
#[derive(Clone, PartialEq, Eq)]
pub struct McpOAuthRefreshTarget {
    pub issuer: String,
    pub token_endpoint: String,
    pub client_id: String,
}
