//! Operator configuration for tool-only named Coordinators.

use crate::coordinator_extensions::{PathTrust, TrustError};
use phoenix_core::domain::product_conversation::ProductConversationId;
use phoenix_db::{named_coordinators::is_valid_coordinator_name, Database, DbResult};
use phoenix_llm::ModelRegistry;
use serde::Deserialize;
use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
    sync::Arc,
};

const FILE: &str = "coordinators.toml";
const MAX_BYTES: u64 = 64 * 1024;
const MAX_INSTRUCTION_BYTES: usize = 8 * 1024;

#[derive(Default)]
pub(crate) struct NamedCoordinators(BTreeMap<String, Arc<str>>);

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Config {
    version: u32,
    #[serde(default)]
    coordinators: BTreeMap<String, Entry>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Entry {
    enabled: bool,
    instructions: Option<String>,
}

impl NamedCoordinators {
    pub(crate) fn load_production(authenticated: bool) -> Self {
        if !authenticated {
            return Self::default();
        }
        let root = Path::new(crate::coordinator_extensions::SYSTEM_ROOT);
        match Self::load(root, &PathTrust::production()) {
            Ok(config) => config,
            Err(error) => {
                tracing::warn!(%error, "Named Coordinator configuration ignored");
                Self::default()
            }
        }
    }

    fn load(root: &Path, trust: &PathTrust) -> Result<Self, String> {
        match trust
            .resolve_dir(root)
            .and_then(|dir| trust.read_file(&dir, FILE, MAX_BYTES))
        {
            Ok(content) => Self::parse(&content),
            Err(TrustError::Missing) => Ok(Self::default()),
            Err(error) => Err(error.to_string()),
        }
    }

    pub(crate) fn parse(content: &str) -> Result<Self, String> {
        let config: Config = toml::from_str(content).map_err(|error: toml::de::Error| {
            let line = error.span().map_or(1, |span| {
                1 + content
                    .as_bytes()
                    .iter()
                    .take(span.start)
                    .filter(|byte| **byte == b'\n')
                    .count()
            });
            format!("invalid {FILE} at line {line}")
        })?;
        if config.version != 1 {
            return Err(format!("unsupported {FILE} version"));
        }
        let mut instructions = BTreeMap::new();
        for (name, entry) in config.coordinators {
            if !is_valid_coordinator_name(&name) || name == "ember" {
                return Err(format!("invalid or reserved name in {FILE}"));
            }
            if entry.enabled {
                let content = entry
                    .instructions
                    .filter(|text| !text.trim().is_empty() && text.len() <= MAX_INSTRUCTION_BYTES)
                    .ok_or_else(|| format!("invalid instructions in {FILE}"))?;
                instructions.insert(name, Arc::from(content));
            }
        }
        Ok(Self(instructions))
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub(crate) fn instructions(&self, name: &str) -> Option<Arc<str>> {
        self.0.get(name).cloned()
    }

    pub(crate) async fn bound_products(
        &self,
        db: &Database,
    ) -> DbResult<BTreeSet<ProductConversationId>> {
        let mut bound = BTreeSet::new();
        for name in self.0.keys() {
            if let Some(product) = db.coordinator_product_id_by_name(name).await? {
                bound.insert(product);
            }
        }
        Ok(bound)
    }

    pub(crate) async fn provision(&self, db: &Database, models: &ModelRegistry) -> DbResult<()> {
        if self.is_empty() {
            return Ok(());
        }
        let model = models.default_model_id();
        let Some(plan) = models.default_plan_for(&model) else {
            tracing::warn!(
                "No default model route; unprovisioned named Coordinators remain unavailable"
            );
            return Ok(());
        };
        for name in self.0.keys() {
            db.provision_named_coordinator(
                name,
                &model,
                crate::llm_language::LlmLanguage::default(),
                plan.as_str(),
            )
            .await?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn missing_default_model_route_does_not_block_startup_or_rebind_names() {
        let db = Database::open_in_memory().await.unwrap();
        let existing = db
            .provision_named_coordinator(
                "helper",
                "fixture-model",
                crate::llm_language::LlmLanguage::default(),
                "fixture-plan",
            )
            .await
            .unwrap();
        let config = NamedCoordinators::parse(
            r#"
            version = 1
            [coordinators.helper]
            enabled = true
            instructions = "Use approved tools only."
            [coordinators.other]
            enabled = true
            instructions = "Use approved tools only."
        "#,
        )
        .unwrap();
        let registry = ModelRegistry::new(&phoenix_llm::LlmConfig::default());
        assert!(registry
            .default_plan_for(&registry.default_model_id())
            .is_none());
        config.provision(&db, &registry).await.unwrap();
        assert_eq!(
            db.coordinator_product_id_by_name("helper").await.unwrap(),
            Some(existing)
        );
        assert_eq!(
            db.coordinator_product_id_by_name("other").await.unwrap(),
            None
        );
    }

    #[test]
    fn only_valid_enabled_names_load_and_errors_disclose_no_values() {
        let config = NamedCoordinators::parse(
            r#"
            version = 1
            [coordinators.helper]
            enabled = true
            instructions = "Only save a synthetic proposal."
            [coordinators.offline]
            enabled = false
        "#,
        )
        .unwrap();
        assert_eq!(
            config.instructions("helper").as_deref(),
            Some("Only save a synthetic proposal.")
        );
        assert!(config.instructions("offline").is_none());
        assert!(config.instructions("Helper").is_none());
        assert!(
            NamedCoordinators::parse("version = 1\n[coordinators.ember]\nenabled = false").is_err()
        );
        assert!(
            NamedCoordinators::parse("version = 1\n[coordinators.helper]\nenabled = true").is_err()
        );
        let error = NamedCoordinators::parse("version = 'example-secret'")
            .err()
            .unwrap();
        assert!(!error.contains("example-secret"));
    }
}
