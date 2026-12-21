use std::collections::BTreeSet;

pub(super) const SCOPE_BYTE_LIMIT: u16 = 16 * 1024;

/// Maximum bytes of space-joined scope tokens in a broker approval or saved row.
pub const MCP_BROKER_SCOPE_MAX_BYTES: usize = SCOPE_BYTE_LIMIT as usize;

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum McpBrokerScopeError {
    #[error("broker scopes are missing")]
    Missing,
    #[error("broker scope token is invalid")]
    Invalid,
    #[error("broker approval contains a duplicate scope")]
    Duplicate,
    #[error("broker scope metadata exceeds the byte limit")]
    TooLarge,
}

/// Nonempty, bounded set of exact scope tokens that can be approved by the broker.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct McpBrokerScopes(BTreeSet<String>);

impl McpBrokerScopes {
    /// Validate the complete scope set named by the operator.
    ///
    /// # Errors
    ///
    /// Returns an error for an empty list, invalid token, duplicate, or a set
    /// whose space-joined tokens exceed [`MCP_BROKER_SCOPE_MAX_BYTES`].
    pub fn from_approved(scopes: Vec<String>) -> Result<Self, McpBrokerScopeError> {
        let mut set = BTreeSet::new();
        let mut bytes = 0;
        for scope in scopes {
            bytes += scope.len() + usize::from(!set.is_empty());
            if bytes > MCP_BROKER_SCOPE_MAX_BYTES {
                return Err(McpBrokerScopeError::TooLarge);
            }
            if !valid_scope_token(&scope) {
                return Err(McpBrokerScopeError::Invalid);
            }
            if !set.insert(scope) {
                return Err(McpBrokerScopeError::Duplicate);
            }
        }
        Self::nonempty(set)
    }

    pub(super) fn from_saved(raw: &str) -> Result<Self, McpBrokerScopeError> {
        if raw.len() > MCP_BROKER_SCOPE_MAX_BYTES {
            return Err(McpBrokerScopeError::TooLarge);
        }
        let mut set = BTreeSet::new();
        // Repeated ASCII separators and duplicate saved tokens have no effect on set membership.
        for scope in raw.split(' ').filter(|scope| !scope.is_empty()) {
            if !valid_scope_token(scope) {
                return Err(McpBrokerScopeError::Invalid);
            }
            set.insert(scope.to_owned());
        }
        Self::nonempty(set)
    }

    fn nonempty(set: BTreeSet<String>) -> Result<Self, McpBrokerScopeError> {
        if set.is_empty() {
            Err(McpBrokerScopeError::Missing)
        } else {
            Ok(Self(set))
        }
    }

    #[must_use]
    pub fn as_set(&self) -> &BTreeSet<String> {
        &self.0
    }

    #[must_use]
    pub fn into_vec(self) -> Vec<String> {
        self.0.into_iter().collect()
    }
}

fn valid_scope_token(scope: &str) -> bool {
    // RFC 6749 §3.3 scope-token, minus the wildcard the broker cannot approve.
    !scope.is_empty()
        && scope
            .bytes()
            .all(|byte| byte != b'*' && matches!(byte, 0x21 | 0x23..=0x5b | 0x5d..=0x7e))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mcp_broker_approvals_require_exact_nonempty_literals() {
        assert_eq!(
            McpBrokerScopes::from_approved(Vec::new()),
            Err(McpBrokerScopeError::Missing),
        );
        assert_eq!(
            McpBrokerScopes::from_approved(vec!["read".into(), "read".into()]),
            Err(McpBrokerScopeError::Duplicate),
        );
        for scope in [
            "",
            "read write",
            "read\twrite",
            "réad",
            "read*",
            "read\"",
            "read\\",
        ] {
            assert_eq!(
                McpBrokerScopes::from_approved(vec![scope.into()]),
                Err(McpBrokerScopeError::Invalid),
            );
        }
        let approved =
            McpBrokerScopes::from_approved(vec!["write".into(), "Read:all!".into()]).unwrap();
        assert_eq!(approved.into_vec(), ["Read:all!", "write"]);
    }

    #[test]
    fn mcp_broker_approvals_count_canonical_separators_in_byte_cap() {
        let token = "x".repeat(MCP_BROKER_SCOPE_MAX_BYTES - 2);
        assert!(McpBrokerScopes::from_approved(vec![token.clone(), "y".into()]).is_ok());
        assert_eq!(
            McpBrokerScopes::from_approved(vec![token, "yz".into()]),
            Err(McpBrokerScopeError::TooLarge),
        );
    }
}
