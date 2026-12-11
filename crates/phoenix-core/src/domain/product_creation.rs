//! `ProductConversation` creation provisioning vocabulary.

use serde::{Deserialize, Serialize};
use ts_rs::TS;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[ts(export, export_to = "../../../ui/src/generated/")]
#[serde(rename_all = "snake_case")]
pub enum ProductCreationProvisioningStage {
    ValidateIntent,
    ResolveRepository,
    ResolveStartingPin,
    MaterializeWorktree,
    FinalizeAttachments,
    CommitMetadata,
    BootstrapInitialTurn,
    FinalizePublication,
}

impl ProductCreationProvisioningStage {
    #[must_use]
    pub fn predecessor(self) -> Option<Self> {
        match self {
            Self::ValidateIntent => None,
            Self::ResolveRepository => Some(Self::ValidateIntent),
            Self::ResolveStartingPin => Some(Self::ResolveRepository),
            Self::MaterializeWorktree => Some(Self::ResolveStartingPin),
            Self::FinalizeAttachments => Some(Self::MaterializeWorktree),
            Self::CommitMetadata => Some(Self::FinalizeAttachments),
            Self::BootstrapInitialTurn => Some(Self::CommitMetadata),
            Self::FinalizePublication => Some(Self::BootstrapInitialTurn),
        }
    }

    #[must_use]
    pub fn rank(self) -> u8 {
        match self.predecessor() {
            None => 0,
            Some(previous) => previous.rank() + 1,
        }
    }

    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::ValidateIntent => "validate_intent",
            Self::ResolveRepository => "resolve_repository",
            Self::ResolveStartingPin => "resolve_starting_pin",
            Self::MaterializeWorktree => "materialize_worktree",
            Self::FinalizeAttachments => "finalize_attachments",
            Self::CommitMetadata => "commit_metadata",
            Self::BootstrapInitialTurn => "bootstrap_initial_turn",
            Self::FinalizePublication => "finalize_publication",
        }
    }
}

/// Where a Git-backed conversation works: in a Phoenix-owned worktree, or in
/// the selected checkout without Phoenix claiming it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize, TS)]
#[ts(export, export_to = "../../../ui/src/generated/")]
#[serde(rename_all = "snake_case")]
pub enum ProductCreationWorkspace {
    #[default]
    ManagedWorktree,
    UseThisCheckout,
}

impl ProductCreationWorkspace {
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::ManagedWorktree => "managed_worktree",
            Self::UseThisCheckout => "use_this_checkout",
        }
    }

    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "managed_worktree" => Some(Self::ManagedWorktree),
            "use_this_checkout" => Some(Self::UseThisCheckout),
            _ => None,
        }
    }
}

#[cfg(test)]
mod workspace_tests {
    use super::ProductCreationWorkspace;

    #[test]
    fn wire_names_round_trip_and_default_is_managed() {
        for workspace in [
            ProductCreationWorkspace::ManagedWorktree,
            ProductCreationWorkspace::UseThisCheckout,
        ] {
            assert_eq!(
                ProductCreationWorkspace::parse(workspace.as_str()),
                Some(workspace)
            );
            assert_eq!(
                serde_json::to_string(&workspace).unwrap(),
                format!("\"{}\"", workspace.as_str())
            );
        }
        assert_eq!(ProductCreationWorkspace::parse("worktree"), None);
        assert_eq!(
            ProductCreationWorkspace::default(),
            ProductCreationWorkspace::ManagedWorktree
        );
    }
}
