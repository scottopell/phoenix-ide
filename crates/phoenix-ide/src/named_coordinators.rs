//! Operator configuration for tool-only named Coordinators.

use crate::coordinator_extensions::{PathTrust, TrustError};
use phoenix_core::domain::product_conversation::ProductConversationId;
use phoenix_db::{named_coordinators::is_valid_coordinator_name, Database, DbResult};
use phoenix_llm::ModelRegistry;
use serde::Deserialize;
use std::{
    cell::OnceCell,
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
    sync::Arc,
};

const FILE: &str = "coordinators.toml";
const MAX_BYTES: u64 = 64 * 1024;
const MAX_INSTRUCTION_BYTES: usize = 8 * 1024;
const MAX_MODEL_ID_BYTES: usize = 256;

#[derive(Default)]
pub(crate) struct NamedCoordinators(BTreeMap<String, EnabledCoordinator>);

struct EnabledCoordinator {
    instructions: Arc<str>,
    model_pin: Option<NamedModelPin>,
    mcp_catalog: McpCatalog,
    predecessor_history: bool,
}

pub(crate) struct NamedModelPin {
    model: String,
    access_plan: phoenix_llm::AccessPlanName,
}

impl NamedModelPin {
    fn from_config(route: ModelRoute) -> Result<Self, String> {
        let invalid = || format!("invalid model route in {FILE}");
        if route.model.is_empty()
            || route.model.len() > MAX_MODEL_ID_BYTES
            || route
                .model
                .chars()
                .any(|c| c.is_whitespace() || c.is_control())
        {
            return Err(invalid());
        }
        Ok(Self {
            model: route.model,
            access_plan: phoenix_llm::AccessPlanName::parse(&route.access_plan)
                .map_err(|_| invalid())?,
        })
    }

    pub(crate) fn model(&self) -> &str {
        &self.model
    }

    pub(crate) fn access_plan(&self) -> &str {
        self.access_plan.as_str()
    }

    fn is_registered(&self, models: &ModelRegistry) -> bool {
        models
            .get_execution_service(self.model(), self.access_plan())
            .is_some()
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Entry {
    enabled: bool,
    instructions: Option<String>,
    model_route: Option<ModelRoute>,
    #[serde(default)]
    mcp_catalog: McpCatalog,
    #[serde(default)]
    predecessor_history: bool,
}

#[derive(Clone, Copy, Default, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum McpCatalog {
    #[default]
    ExtensionsOnly,
    FollowUser,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ModelRoute {
    model: String,
    access_plan: String,
}

impl NamedCoordinators {
    pub(crate) fn load_production(
        authenticated: bool,
        user_config_path: impl FnOnce() -> Result<PathBuf, String>,
    ) -> Self {
        if !authenticated {
            return Self::default();
        }
        let Ok(user_config) = user_config_path() else {
            tracing::warn!("Named execution disabled: invalid Phoenix user configuration path");
            return Self::default();
        };
        Self::load_sources(
            Path::new(crate::coordinator_extensions::SYSTEM_ROOT),
            user_config
                .parent()
                .expect("Phoenix config path includes its directory"),
            &PathTrust::production(),
        )
    }

    pub(crate) fn load_sources(system_root: &Path, user_root: &Path, trust: &PathTrust) -> Self {
        let user = match read_config(trust.resolve_override_dir(user_root), trust)
            .and_then(|body| body.as_deref().map(parse_entries).transpose())
        {
            Ok(entries) => entries.unwrap_or_default(),
            Err(error) => {
                tracing::warn!(%error, "Named execution disabled: unusable user configuration");
                return Self::default();
            }
        };
        let mut effective = match read_config(trust.resolve_dir(system_root), trust)
            .and_then(|body| body.as_deref().map(Self::parse).transpose())
        {
            Ok(named) => named.unwrap_or_default(),
            Err(error) => {
                tracing::warn!(%error, "Ignoring unusable system Named Coordinator configuration");
                Self::default()
            }
        };
        for (name, entry) in user {
            // The key claims the exact name even when the entry disables it or is invalid.
            effective.0.remove(&name);
            match parse_entry(&name, entry) {
                Ok(Some(entry)) => {
                    effective.0.insert(name, entry);
                }
                Ok(None) => {}
                Err(error) => {
                    tracing::warn!(%error, "Ignoring invalid user Named Coordinator entry without system fallback");
                }
            }
        }
        effective
    }

    pub(crate) fn parse(content: &str) -> Result<Self, String> {
        let mut enabled = BTreeMap::new();
        for (name, entry) in parse_entries(content)? {
            if let Some(entry) = parse_entry(&name, entry)? {
                enabled.insert(name, entry);
            }
        }
        Ok(Self(enabled))
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub(crate) fn follows_user_mcp_catalog(&self, name: &str) -> bool {
        self.0
            .get(name)
            .is_some_and(|entry| entry.mcp_catalog == McpCatalog::FollowUser)
    }

    pub(crate) fn permits_predecessor_history(&self, name: &str) -> bool {
        self.0
            .get(name)
            .is_some_and(|entry| entry.predecessor_history)
    }

    pub(crate) fn instructions(&self, name: &str) -> Option<Arc<str>> {
        self.0
            .get(name)
            .map(|entry| Arc::clone(&entry.instructions))
    }

    pub(crate) fn model_pin(&self, name: &str) -> Option<&NamedModelPin> {
        self.0.get(name)?.model_pin.as_ref()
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
        let default_route = OnceCell::new();
        for (name, entry) in &self.0 {
            let (model, plan) = match &entry.model_pin {
                Some(pin) if pin.is_registered(models) => (pin.model(), pin.access_plan()),
                Some(_) => {
                    tracing::warn!(
                        "Exact model route unavailable; skipping named Coordinator provisioning"
                    );
                    continue;
                }
                None => {
                    let Some((model, plan)) = default_route.get_or_init(|| {
                        let model = models.default_model_id();
                        let Some(plan) = models.default_plan_for(&model) else {
                            tracing::warn!("No default model route; unprovisioned named Coordinators without a model pin remain unavailable");
                            return None;
                        };
                        Some((model, plan))
                    }) else {
                        continue;
                    };
                    (model.as_str(), plan.as_str())
                }
            };
            db.provision_named_coordinator(
                name,
                model,
                crate::llm_language::LlmLanguage::default(),
                plan,
            )
            .await?;
        }
        Ok(())
    }
}

fn read_config(
    root: Result<PathBuf, TrustError>,
    trust: &PathTrust,
) -> Result<Option<String>, String> {
    match root.and_then(|dir| trust.read_file(&dir, FILE, MAX_BYTES)) {
        Ok(content) => Ok(Some(content)),
        Err(TrustError::Missing) => Ok(None),
        Err(error) => Err(error.to_string()),
    }
}

fn parse_entries(content: &str) -> Result<BTreeMap<String, toml_edit::Item>, String> {
    let document: toml_edit::DocumentMut =
        content.parse().map_err(|error: toml_edit::TomlError| {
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
    let mut root = document.into_table();
    if root
        .remove("version")
        .as_ref()
        .and_then(toml_edit::Item::as_integer)
        != Some(1)
    {
        return Err(format!("unsupported {FILE} version"));
    }
    let entries = root.remove("coordinators");
    if !root.is_empty() {
        return Err(format!("invalid {FILE} root"));
    }
    let Some(entries) = entries else {
        return Ok(BTreeMap::new());
    };
    let table = entries
        .into_table()
        .map_err(|_| format!("invalid coordinators table in {FILE}"))?;
    Ok(table
        .into_iter()
        .map(|(name, entry)| (name.to_string(), entry))
        .collect())
}

fn parse_entry(name: &str, item: toml_edit::Item) -> Result<Option<EnabledCoordinator>, String> {
    if !is_valid_coordinator_name(name) || name == "ember" {
        return Err(format!("invalid or reserved name in {FILE}"));
    }
    let invalid = || format!("invalid entry in {FILE}");
    let table = item.into_table().map_err(|_| invalid())?;
    if table
        .get("model_route")
        .is_some_and(|route| route.as_table_like().is_none())
    {
        return Err(invalid());
    }
    let entry: Entry =
        toml_edit::de::from_document(toml_edit::DocumentMut::from(table)).map_err(|_| invalid())?;
    let model_pin = entry
        .model_route
        .map(NamedModelPin::from_config)
        .transpose()?;
    if !entry.enabled {
        return Ok(None);
    }
    let instructions = entry
        .instructions
        .filter(|text| !text.trim().is_empty() && text.len() <= MAX_INSTRUCTION_BYTES)
        .ok_or_else(|| format!("invalid instructions in {FILE}"))?;
    Ok(Some(EnabledCoordinator {
        instructions: Arc::from(instructions),
        model_pin,
        mcp_catalog: entry.mcp_catalog,
        predecessor_history: entry.predecessor_history,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    struct ConfigFixture {
        _dir: tempfile::TempDir,
        system: PathBuf,
        user: PathBuf,
        trust: PathTrust,
    }

    impl ConfigFixture {
        fn new() -> Self {
            use std::os::unix::fs::MetadataExt as _;
            let dir = tempfile::tempdir().unwrap();
            let base = dir.path().canonicalize().unwrap();
            let system = base.join("system");
            let user = base.join("user");
            std::fs::create_dir(&system).unwrap();
            std::fs::create_dir(&user).unwrap();
            let uid = std::fs::metadata(&base).unwrap().uid();
            let trust = PathTrust::anchored(&base, vec![uid]);
            std::fs::write(
                system.join(FILE),
                r#"
                version = 1
                [coordinators.helper]
                enabled = true
                instructions = "System helper"
                mcp_catalog = "follow_user"
                model_route = { model = "exact-model", access_plan = "exact-plan" }
                [coordinators.other]
                enabled = true
                instructions = "System other"
            "#,
            )
            .unwrap();
            Self {
                _dir: dir,
                system,
                user,
                trust,
            }
        }

        fn snapshot(&self) -> NamedCoordinators {
            NamedCoordinators::load_sources(&self.system, &self.user, &self.trust)
        }

        fn set_user(&self, body: &str) {
            std::fs::write(self.user.join(FILE), body).unwrap();
        }
    }

    #[test]
    fn predecessor_history_is_opt_in_on_the_winning_entry() {
        let files = ConfigFixture::new();
        assert!(!files.snapshot().permits_predecessor_history("helper"));
        files.set_user(
            r#"
            version = 1
            [coordinators.helper]
            enabled = true
            instructions = "User helper"
            mcp_catalog = "follow_user"
            predecessor_history = true
            "#,
        );
        let config = files.snapshot();
        assert!(config.follows_user_mcp_catalog("helper"));
        assert!(config.permits_predecessor_history("helper"));
        assert!(!config.permits_predecessor_history("other"));
        files.set_user(
            r#"
            version = 1
            [coordinators.helper]
            enabled = false
            predecessor_history = true
            "#,
        );
        assert!(!files.snapshot().permits_predecessor_history("helper"));
    }

    #[test]
    fn user_entry_wins_whole_and_invalid_entry_masks_only_its_exact_name() {
        let files = ConfigFixture::new();
        let system = files.snapshot();
        assert!(system.follows_user_mcp_catalog("helper"));
        assert!(system.model_pin("helper").is_some());
        files.set_user(
            r#"
            version = 1
            [coordinators.helper]
            enabled = true
            instructions = "User helper"
            [coordinators.ember]
            enabled = true
            instructions = "Not the global Coordinator"
        "#,
        );
        let user = files.snapshot();
        assert_eq!(user.instructions("helper").as_deref(), Some("User helper"));
        assert!(!user.follows_user_mcp_catalog("helper"));
        assert!(user.model_pin("helper").is_none());
        assert!(user.instructions("ember").is_none());
        assert_eq!(user.instructions("other").as_deref(), Some("System other"));
        for entry in [
            "enabled = false",
            "enabled = false\nmcp_catalog = 'typo'",
            "enabled = 'false'",
            "enabled = true",
            "enabled = true\nmodel_route = { model = 'incomplete' }",
            "enabled = true\ninstructions = 2026-12-31",
            "enabled = true\ninstructions = 'Synthetic'\nmodel_route = ['exact-model', 'exact-plan']",
            "\"$__toml_private_datetime\" = true\nenabled = false",
            "enabled = true\ninstructions = 'Synthetic'\nmodel_route = { model = 2026-12-31, access_plan = 'exact-plan' }",
        ] {
            files.set_user(&format!("version = 1\n[coordinators.helper]\n{entry}"));
            let user = files.snapshot();
            assert!(user.instructions("helper").is_none(), "{entry}");
            assert_eq!(user.instructions("other").as_deref(), Some("System other"));
        }
        files.set_user("version = 1\n[coordinators]\n\"$__toml_private_datetime\" = true\n[coordinators.helper]\nenabled = false");
        assert!(files.snapshot().instructions("helper").is_none());
        assert!(files.snapshot().instructions("other").is_some());
        files.set_user("version = 1\n[coordinators.Helper]\nenabled = false");
        assert_eq!(
            files.snapshot().instructions("helper").as_deref(),
            Some("System helper")
        );
    }

    #[test]
    fn unusable_user_file_never_reenables_system_names_but_absence_does() {
        use std::os::unix::fs::{symlink, PermissionsExt};
        let files = ConfigFixture::new();
        for body in [
            "version = 2",
            "version = 1\n[coordinators.helper",
            "version = 1\ncoordinators = false",
            "version = 1\ncoordinators = 2026-12-31",
        ] {
            files.set_user(body);
            assert!(files.snapshot().is_empty());
        }
        files.set_user("version = 1");
        let path = files.user.join(FILE);
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o666)).unwrap();
        assert!(files.snapshot().is_empty());
        std::fs::remove_file(&path).unwrap();
        symlink(files.system.join(FILE), &path).unwrap();
        assert!(files.snapshot().is_empty());
        std::fs::remove_file(&path).unwrap();
        assert!(files.snapshot().instructions("helper").is_some());
        // A malformed system file does not discard independently trusted user entries.
        std::fs::write(files.system.join(FILE), "version = 2").unwrap();
        files.set_user(
            "version = 1\n[coordinators.helper]\nenabled = true\ninstructions = 'User helper'",
        );
        assert_eq!(
            files.snapshot().instructions("helper").as_deref(),
            Some("User helper")
        );
    }

    #[test]
    fn malformed_system_entry_discards_the_system_file() {
        let files = ConfigFixture::new();
        std::fs::write(
            files.system.join(FILE),
            r#"
            version = 1
            [coordinators.helper]
            enabled = true
            instructions = 2026-12-31
            [coordinators.other]
            enabled = true
            instructions = "System other"
        "#,
        )
        .unwrap();
        assert!(files.snapshot().is_empty());
    }

    #[test]
    fn absent_user_root_is_distinct_from_a_dangling_directory_link() {
        use std::os::unix::fs::symlink;
        let files = ConfigFixture::new();
        std::fs::remove_dir(&files.user).unwrap();
        assert!(files.snapshot().instructions("helper").is_some());
        symlink("missing", &files.user).unwrap();
        assert!(files.snapshot().is_empty());
        std::fs::remove_file(&files.user).unwrap();
        std::fs::create_dir(files.user.with_file_name("trusted")).unwrap();
        symlink("trusted", &files.user).unwrap();
        assert!(files.snapshot().instructions("helper").is_some());
        files.set_user("version = 1\n[coordinators.helper]\nenabled = false");
        assert!(files.snapshot().instructions("helper").is_none());
    }

    #[test]
    fn no_owner_auth_does_not_load_either_named_source() {
        assert!(NamedCoordinators::load_production(false, || panic!(
            "must not resolve the user file"
        ))
        .is_empty());
    }

    #[test]
    fn user_mcp_catalog_opt_in_is_per_enabled_name_and_defaults_off() {
        let config = NamedCoordinators::parse(
            r#"
            version = 1
            [coordinators.helper]
            enabled = true
            instructions = "Help with approved work."
            mcp_catalog = "follow_user"
            [coordinators.other]
            enabled = true
            instructions = "Use the available extensions."
            [coordinators.disabled]
            enabled = false
            mcp_catalog = "follow_user"
        "#,
        )
        .unwrap();
        assert!(config.follows_user_mcp_catalog("helper"));
        for name in ["other", "disabled", "ember", "missing"] {
            assert!(!config.follows_user_mcp_catalog(name));
        }
    }

    fn parse_pin(model_route: &str) -> Result<NamedCoordinators, String> {
        NamedCoordinators::parse(&format!(
            "version = 1\n[coordinators.helper]\nenabled = true\ninstructions = 'Fixture'\nmodel_route = {model_route}"
        ))
    }

    #[test]
    fn model_pin_preserves_the_literal_pair_and_is_visible_through_the_runtime() {
        let config =
            parse_pin("{ model = 'Gateway/Code-Model', access_plan = 'exact-plan' }").unwrap();
        let runtime =
            crate::coordinator_extensions::ExtensionRuntime::with_named_instructions_for_test(
                config,
            );
        let pin = runtime.named_model_pin("helper").unwrap();
        assert_eq!(pin.model(), "Gateway/Code-Model");
        assert_eq!(pin.access_plan(), "exact-plan");
        assert!(runtime.named_model_pin("Helper").is_none());
    }

    #[test]
    fn incomplete_blank_or_oversized_model_routes_invalidate_the_config() {
        for route in [
            "{ model = 'private-fixture' }",
            "{ access_plan = 'private-fixture' }",
            "{ model = ' ', access_plan = 'private-fixture' }",
            "{ model = 'private-fixture', access_plan = '' }",
            "{ model = 'private-fixture', access_plan = 'Uppercase' }",
            "{ model = 'private fixture', access_plan = 'exact-plan' }",
            "{ model = 'private-fixture', access_plan = 'exact-plan', fallback = 'default' }",
        ] {
            let error = parse_pin(route).err().unwrap();
            assert!(!error.contains("private-fixture"));
        }
        let model = "m".repeat(MAX_MODEL_ID_BYTES);
        let plan = "p".repeat(64);
        assert!(parse_pin(&format!("{{ model = '{model}', access_plan = '{plan}' }}")).is_ok());
        assert!(parse_pin(&format!("{{ model = '{model}m', access_plan = '{plan}' }}")).is_err());
        assert!(parse_pin(&format!("{{ model = '{model}', access_plan = '{plan}p' }}")).is_err());
    }

    async fn persisted_route(db: &Database, product: &ProductConversationId) -> (String, String) {
        let snapshot = db
            .read_coordinator_product_snapshot_by_id(product, None, 0)
            .await
            .unwrap();
        let id = snapshot.aggregate.latest_transcript_row_id;
        let model = db.get_conversation(&id).await.unwrap().model.unwrap();
        let plan = db.get_conversation_access_plan(&id).await.unwrap().unwrap();
        (model, plan)
    }

    #[tokio::test]
    async fn provision_uses_exact_routes_without_fallback_or_rewriting_existing_rows() {
        let registry = ModelRegistry::for_test_declared(
            r#"
            [access.primary]
            auth = { kind = "env", var = "PRIMARY_KEY" }
            endpoints = { anthropic = "https://example.test/v1/messages" }
            include = ["claude-sonnet-5-5", "claude-haiku-5-5"]

            [access.secondary]
            auth = { kind = "env", var = "SECONDARY_KEY" }
            endpoints = { anthropic = "https://example.test/v1/messages" }
            include = ["claude-haiku-5-5"]

            [routing]
            default = ["primary", "secondary"]
            "#,
            &[
                ("PRIMARY_KEY", "fake-primary"),
                ("SECONDARY_KEY", "fake-secondary"),
            ],
        );
        let db = Database::open_in_memory().await.unwrap();
        let existing = db
            .provision_named_coordinator(
                "existing",
                "fixture-model",
                crate::llm_language::LlmLanguage::default(),
                "fixture-plan",
            )
            .await
            .unwrap();
        let config = NamedCoordinators::parse(
            r#"
            version = 1
            [coordinators.alias]
            enabled = true
            instructions = "Fixture"
            model_route = { model = "claude-haiku-4-5", access_plan = "secondary" }
            [coordinators.existing]
            enabled = true
            instructions = "Fixture"
            model_route = { model = "claude-haiku-5-5", access_plan = "secondary" }
            [coordinators.pinned]
            enabled = true
            instructions = "Fixture"
            model_route = { model = "claude-haiku-5-5", access_plan = "secondary" }
            [coordinators.unpinned]
            enabled = true
            instructions = "Fixture"
            "#,
        )
        .unwrap();
        config.provision(&db, &registry).await.unwrap();
        assert!(db
            .coordinator_product_id_by_name("alias")
            .await
            .unwrap()
            .is_none());
        assert_eq!(
            db.coordinator_product_id_by_name("existing").await.unwrap(),
            Some(existing.clone())
        );
        assert_eq!(
            persisted_route(&db, &existing).await,
            ("fixture-model".into(), "fixture-plan".into())
        );
        for (name, model, plan) in [
            ("pinned", "claude-haiku-5-5", "secondary"),
            ("unpinned", "claude-sonnet-5-5", "primary"),
        ] {
            let product = db
                .coordinator_product_id_by_name(name)
                .await
                .unwrap()
                .unwrap();
            assert_eq!(
                persisted_route(&db, &product).await,
                (model.into(), plan.into())
            );
        }
    }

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
            model_route = { model = "fixture-model", access_plan = "fixture-plan" }
        "#,
        )
        .unwrap();
        assert_eq!(
            config.instructions("helper").as_deref(),
            Some("Only save a synthetic proposal.")
        );
        assert!(config.instructions("offline").is_none());
        assert!(config.instructions("Helper").is_none());
        assert!(config.model_pin("helper").is_none());
        assert!(config.model_pin("offline").is_none());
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
