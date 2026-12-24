use super::{check_metadata, Eligibility};
use phoenix_db::{Database, McpBrokerGrantState, McpOAuthGrantId};
use phoenix_mcp::{BrokerReviewSource, McpClientManager};
use serde::Serialize;

#[derive(Clone, Copy, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Reason {
    VerifyAccountScopesAndTools,
    UnknownSlot,
    Stdio,
    StaticAuth,
    NonHttps,
    Disabled,
    RemovalPending,
    RotationPending,
    GrantMissing,
    GrantExpired,
    ResourceMismatch,
    ScopesMissing,
    MetadataUnavailable,
    ScopeMetadataInvalid,
    ScopeMetadataTooLarge,
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    Unavailable,
}

#[derive(Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub(crate) enum Inspection {
    ReviewRequired {
        reason: Reason,
        grant_id: McpOAuthGrantId,
        granted_scopes: Vec<String>,
    },
    NotEligible {
        reason: Reason,
    },
}

pub(crate) async fn inspect(db: &Database, manager: &McpClientManager, slot: &str) -> Inspection {
    match review(db, manager, slot).await {
        Ok((grant_id, granted_scopes)) => Inspection::ReviewRequired {
            reason: Reason::VerifyAccountScopesAndTools,
            grant_id,
            granted_scopes,
        },
        Err(reason) => Inspection::NotEligible { reason },
    }
}

async fn review(
    db: &Database,
    manager: &McpClientManager,
    slot: &str,
) -> Result<(McpOAuthGrantId, Vec<String>), Reason> {
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    return Err(Reason::Unavailable);
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    {
        let endpoint = match manager.broker_review_source(slot).await {
            BrokerReviewSource::Unknown => return Err(Reason::UnknownSlot),
            BrokerReviewSource::Stdio => return Err(Reason::Stdio),
            BrokerReviewSource::Static => return Err(Reason::StaticAuth),
            BrokerReviewSource::Http(endpoint) => {
                super::policy::parse_endpoint(&endpoint).ok_or(Reason::NonHttps)?
            }
        };
        let grant = match db
            .mcp_broker_grant_metadata(slot)
            .await
            .map_err(|_| Reason::MetadataUnavailable)?
        {
            McpBrokerGrantState::Available(grant) => grant,
            McpBrokerGrantState::RemovalPending => return Err(Reason::RemovalPending),
            McpBrokerGrantState::Disabled => return Err(Reason::Disabled),
            McpBrokerGrantState::RotationPending(metadata) => {
                check_metadata(&metadata, &endpoint).map_err(|error| match error {
                    Eligibility::Expired => Reason::GrantExpired,
                    Eligibility::ResourceMismatch => Reason::ResourceMismatch,
                })?;
                return Err(Reason::RotationPending);
            }
            McpBrokerGrantState::Missing => return Err(Reason::GrantMissing),
            McpBrokerGrantState::ScopesMissing => return Err(Reason::ScopesMissing),
            McpBrokerGrantState::ScopeMetadataInvalid => return Err(Reason::ScopeMetadataInvalid),
            McpBrokerGrantState::ScopeMetadataTooLarge => {
                return Err(Reason::ScopeMetadataTooLarge)
            }
        };
        check_metadata(&grant, &endpoint).map_err(|error| match error {
            Eligibility::Expired => Reason::GrantExpired,
            Eligibility::ResourceMismatch => Reason::ResourceMismatch,
        })?;
        Ok((grant.grant_id, grant.scopes.into_vec()))
    }
}
