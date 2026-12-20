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
