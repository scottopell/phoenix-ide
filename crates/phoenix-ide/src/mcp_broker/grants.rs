//! The dispatch path can look up an access grant, not mutate OAuth state.

use phoenix_db::{Database, DbResult, McpBrokerGrant};

pub(super) struct SavedGrants(Database);

impl SavedGrants {
    pub(super) fn new(db: Database) -> Self {
        Self(db)
    }

    pub(super) async fn lookup(&self, slot: &str) -> DbResult<McpBrokerGrant> {
        self.0.mcp_broker_grant(slot).await
    }
}
