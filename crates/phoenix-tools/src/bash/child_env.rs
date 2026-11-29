//! Work-bash credential grants on top of the shared child environment (REQ-BASH-019).

use std::ffi::OsString;

/// Local Phoenix API credential documented for Coordinator API recipes.
pub(crate) const COORDINATOR_API_CREDENTIAL_VAR: &str = "PHOENIX_PASSWORD";

/// Credentials a bash child receives beyond the passthrough set.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum BashCredentialGrant {
    None,
    LocalPhoenixApi,
}

impl BashCredentialGrant {
    fn names(self) -> &'static [&'static str] {
        match self {
            Self::None => &[],
            Self::LocalPhoenixApi => &[COORDINATOR_API_CREDENTIAL_VAR],
        }
    }
}

/// Build the child environment from the current server process environment.
pub(crate) fn bash_child_env(grant: BashCredentialGrant) -> Vec<(OsString, OsString)> {
    phoenix_core::child_env::child_env(grant.names())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_coordinator_grant_names_the_local_api_credential() {
        assert!(BashCredentialGrant::None.names().is_empty());
        assert_eq!(
            BashCredentialGrant::LocalPhoenixApi.names(),
            [COORDINATOR_API_CREDENTIAL_VAR]
        );
    }
}
