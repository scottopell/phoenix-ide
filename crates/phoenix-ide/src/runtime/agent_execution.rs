use std::collections::BTreeMap;

use phoenix_agents::{AgentConfig, AgentDefinition, ExecutionCandidate, ExecutionSelection};
use phoenix_core::domain::llm_types::ModelEffort;
use phoenix_llm::{legacy_model_replacement, EffortCapabilities, ExecutionRoute};

#[derive(Clone)]
struct ResolvedAgent {
    definition: AgentDefinition,
    execution: Option<ExecutionCandidate>,
}

#[derive(Clone, Default)]
pub(super) struct SpawnCatalog {
    agents: BTreeMap<String, ResolvedAgent>,
    unavailable_agents: BTreeMap<String, String>,
    tiers: BTreeMap<String, ExecutionCandidate>,
    routes: Vec<ExecutionRoute>,
}

pub(super) struct SelectedWorker {
    pub execution: ExecutionCandidate,
    pub name: Option<String>,
    pub persona: Option<String>,
}

impl SpawnCatalog {
    pub fn resolve(config: &AgentConfig, routes: Vec<ExecutionRoute>) -> Self {
        let mut catalog = Self {
            routes,
            ..Self::default()
        };
        for agent in &config.agents {
            let execution = match agent.execution.as_deref() {
                Some(candidates) => match catalog.first_available(candidates) {
                    Ok(candidate) => Some(candidate),
                    Err(error) => {
                        tracing::warn!(agent = %agent.name, %error, "named worker unavailable; excluded from spawn choices");
                        catalog.unavailable_agents.insert(agent.name.clone(), error);
                        continue;
                    }
                },
                None => None,
            };
            catalog.agents.insert(
                agent.name.clone(),
                ResolvedAgent {
                    definition: agent.clone(),
                    execution,
                },
            );
        }
        for (name, candidates) in &config.tiers {
            match catalog.first_available(candidates) {
                Ok(candidate) => {
                    catalog.tiers.insert(name.clone(), candidate);
                }
                Err(error) => {
                    tracing::warn!(tier = %name, %error, "execution tier unavailable; excluded from spawn choices");
                }
            }
        }
        catalog
    }

    fn first_available(
        &self,
        candidates: &[ExecutionCandidate],
    ) -> Result<ExecutionCandidate, String> {
        for (index, candidate) in candidates.iter().enumerate() {
            let Some(candidate) = self.resolve_candidate(candidate)? else {
                continue;
            };
            self.validate(&candidate)?;
            if index > 0 {
                tracing::info!(model = %candidate.model, connection = %candidate.connection, skipped = index, "selected configured execution fallback");
            }
            return Ok(candidate);
        }
        Err("No configured model/connection candidate is available".to_string())
    }

    fn route(&self, model: &str, connection: &str) -> Option<&ExecutionRoute> {
        self.routes
            .iter()
            .find(|route| route.model == model && route.connection == connection)
    }

    fn resolve_candidate(
        &self,
        candidate: &ExecutionCandidate,
    ) -> Result<Option<ExecutionCandidate>, String> {
        if self
            .route(&candidate.model, &candidate.connection)
            .is_some()
        {
            return Ok(Some(candidate.clone()));
        }
        let Some(replacement) = legacy_model_replacement(&candidate.model) else {
            return Ok(None);
        };
        let Some(replacement_route) = self.route(replacement, &candidate.connection) else {
            return Err(self.execution_error(&format!(
                "Retired model '{}' requires replacement '{}' through '{}', but that route is unavailable",
                candidate.model, replacement, candidate.connection
            )));
        };
        if let Some(effort) = candidate.reasoning_effort {
            if !replacement_route.supported_efforts.supports(effort) {
                return Err(self.execution_error(&format!(
                    "Retired model '{}' requires replacement '{}' through '{}', which does not support effort '{effort}'; choose a supported effort or remove it",
                    candidate.model, replacement, candidate.connection
                )));
            }
        }
        let mut resolved = candidate.clone();
        resolved.model = replacement.to_string();
        Ok(Some(resolved))
    }

    fn validate(&self, candidate: &ExecutionCandidate) -> Result<(), String> {
        let route = self
            .route(&candidate.model, &candidate.connection)
            .ok_or_else(|| {
                self.execution_error(&format!(
                    "Model '{}' through '{}' was not advertised",
                    candidate.model, candidate.connection
                ))
            })?;
        if let Some(effort) = candidate.reasoning_effort {
            if !route.supported_efforts.supports(effort) {
                return Err(self.execution_error(&format!(
                    "Model '{}' through '{}' does not support effort '{effort}'",
                    candidate.model, candidate.connection
                )));
            }
        }
        Ok(())
    }

    fn execution_error(&self, reason: &str) -> String {
        let tiers = self.tiers.keys().cloned().collect::<Vec<_>>().join(", ");
        let models = self
            .routes
            .iter()
            .map(|route| format!("{} through {}", route.model, route.connection))
            .collect::<Vec<_>>()
            .join(", ");
        format!(
            "{reason}. Callable tiers: {}. Explicit model/connection choices: {}. Omit reasoning_effort for the selected model's native default.",
            if tiers.is_empty() { "none" } else { &tiers },
            if models.is_empty() { "none" } else { &models },
        )
    }

    pub fn select(
        &self,
        agent_type: Option<&str>,
        selection: Option<&ExecutionSelection>,
        parent_model: &str,
        parent_plan: Option<&str>,
        parent_effort: Option<ModelEffort>,
    ) -> Result<SelectedWorker, String> {
        let agent = agent_type
            .map(|name| {
                self.agents.get(name).ok_or_else(|| {
                    if let Some(error) = self.unavailable_agents.get(name) {
                        return format!("Agent '{name}' is unavailable: {error}");
                    }
                    let alternatives = if self.agents.is_empty() {
                        "No named workers are callable. Omit agent_type for a generic worker."
                            .to_string()
                    } else {
                        format!(
                            "Callable agents: {}. Omit agent_type for a generic worker.",
                            self.agents.keys().cloned().collect::<Vec<_>>().join(", ")
                        )
                    };
                    format!("Unknown or unavailable agent_type '{name}'. {alternatives}")
                })
            })
            .transpose()?;
        let execution = match selection {
            Some(ExecutionSelection::Tier { name }) => {
                self.tiers.get(name).cloned().ok_or_else(|| {
                    self.execution_error(&format!("Unknown or unavailable execution tier '{name}'"))
                })?
            }
            Some(ExecutionSelection::Model {
                model,
                connection,
                reasoning_effort,
            }) => {
                let requested = ExecutionCandidate {
                    model: model.clone(),
                    connection: connection.clone(),
                    reasoning_effort: *reasoning_effort,
                };
                if self.route(model, connection).is_none() {
                    return Err(self.execution_error(&format!(
                        "Model '{model}' through '{connection}' was not advertised"
                    )));
                }
                requested
            }
            None => {
                if let Some(execution) = agent.and_then(|agent| agent.execution.clone()) {
                    execution
                } else {
                    let route = parent_plan
                        .and_then(|plan| self.route(parent_model, plan))
                        .ok_or_else(|| {
                            self.execution_error(&format!(
                                "Parent route '{parent_model}' through '{}' is unavailable",
                                parent_plan.unwrap_or("no access plan")
                            ))
                        })?;
                    ExecutionCandidate {
                        model: route.model.clone(),
                        connection: route.connection.clone(),
                        reasoning_effort: parent_effort,
                    }
                }
            }
        };
        self.validate(&execution)?;
        Ok(SelectedWorker {
            execution,
            name: agent.map(|a| a.definition.name.clone()),
            persona: agent.map(|a| a.definition.body.clone()),
        })
    }

    pub fn tool_definition(
        &self,
        resolved_parent_model_id: &str,
        parent_is_builtin: bool,
        is_coordinator: bool,
    ) -> phoenix_core::domain::llm_types::ToolDefinition {
        use phoenix_tools::Tool;
        use phoenix_tools::{SpawnAgentsTool, SpawnModelChoice};
        let choices = self
            .routes
            .iter()
            .map(|route| SpawnModelChoice {
                model: route.model.clone(),
                connection: route.connection.clone(),
                efforts: match &route.supported_efforts {
                    EffortCapabilities::Supported(capabilities) => capabilities.levels().to_vec(),
                    EffortCapabilities::Unknown | EffortCapabilities::Unsupported => Vec::new(),
                },
            })
            .collect();
        let tool = SpawnAgentsTool::with_execution_choices(
            self.agents.values().map(|a| a.definition.clone()).collect(),
            self.tiers.keys().cloned().collect(),
            choices,
        )
        .with_parallel_work_capability(if parent_is_builtin {
            resolved_parent_model_id
        } else {
            ""
        });
        let tool = if is_coordinator {
            tool.for_coordinator()
        } else {
            tool
        };
        phoenix_core::domain::llm_types::ToolDefinition {
            name: tool.name().to_string(),
            description: tool.description(),
            input_schema: tool.input_schema(),
            defer_loading: false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use phoenix_llm::NativeDefault;

    fn route(model: &str, connection: &str) -> ExecutionRoute {
        ExecutionRoute {
            model: model.to_string(),
            connection: connection.to_string(),
            supported_efforts: EffortCapabilities::supported(
                &[ModelEffort::Low, ModelEffort::High],
                NativeDefault::Known(ModelEffort::Low),
            ),
        }
    }

    fn config() -> AgentConfig {
        phoenix_agents::parse_config(
            r#"
version = 1
[agents.reviewer]
description = "Find defects"
instructions = "Review the task carefully."
execution = [
 { model = "opus", connection = "anthropic", reasoning_effort = "high" },
 { model = "sol", connection = "codex", reasoning_effort = "high" }
]
[agents.unavailable]
description = "Unavailable worker"
instructions = "Review."
execution = [{model = "opus", connection = "anthropic"}]
[tiers.fast]
execution = [{model = "luna", connection = "codex", reasoning_effort = "low"}]
"#,
        )
        .unwrap()
    }

    #[test]
    fn codex_only_catalog_prevents_hidden_opus_failure() {
        let catalog = SpawnCatalog::resolve(
            &config(),
            vec![route("sol", "codex"), route("luna", "codex")],
        );
        let selected = catalog
            .select(Some("reviewer"), None, "luna", Some("codex"), None)
            .unwrap();
        assert_eq!(selected.execution.model, "sol");
        assert_eq!(selected.execution.connection, "codex");
        assert_eq!(selected.execution.reasoning_effort, Some(ModelEffort::High));
        assert_eq!(
            selected.persona.as_deref(),
            Some("Review the task carefully.")
        );
        assert!(catalog
            .select(Some("unavailable"), None, "sol", Some("codex"), None)
            .is_err());
        let definition = catalog.tool_definition("gpt-6-luna", true, false);
        let agents = &definition.input_schema["properties"]["tasks"]["items"]["properties"]
            ["agent_type"]["enum"];
        assert_eq!(agents, &serde_json::json!(["reviewer"]));
        assert!(!definition.input_schema.to_string().contains("opus"));
    }

    #[test]
    fn tool_definition_uses_one_qualification_for_description_and_schema() {
        let catalog =
            SpawnCatalog::resolve(&AgentConfig::default(), vec![route("gpt-6.2-sol", "codex")]);
        for model in ["gpt-6.2-sol", "gpt-6.2-astra", "gpt-6.3-astra"] {
            let qualified = catalog.tool_definition(model, true, false);
            assert!(qualified.description.contains("may run in parallel"));
            assert!(qualified
                .input_schema
                .to_string()
                .contains("may run in parallel"));
        }

        for definition in [
            catalog.tool_definition("gpt-6-luna", true, false),
            catalog.tool_definition("gpt-9-astra", false, false),
            catalog.tool_definition("gpt-6.3-astra", false, false),
            catalog.tool_definition("gpt-6-sol", true, false),
            catalog.tool_definition("gpt-6.1-sol", true, false),
            catalog.tool_definition("gpt-6.2-sol", false, false),
        ] {
            assert!(definition.description.contains("one at a time per parent"));
            assert!(definition
                .input_schema
                .to_string()
                .contains("one at a time per parent"));
        }
    }

    #[test]
    fn coordinator_schema_preserves_execution_choices_without_work_or_cwd() {
        let catalog =
            SpawnCatalog::resolve(&AgentConfig::default(), vec![route("gpt-6-luna", "codex")]);
        let definition = catalog.tool_definition("gpt-6.2-sol", true, true);
        let props = &definition.input_schema["properties"]["tasks"]["items"]["properties"];
        assert!(props.get("cwd").is_none());
        assert_eq!(props["mode"]["enum"], serde_json::json!(["explore"]));
        assert!(props["execution"].to_string().contains("gpt-6-luna"));
        assert!(definition.description.contains("trusted inline agents"));
    }

    #[test]
    fn generic_omission_inherits_parent_execution() {
        let catalog = SpawnCatalog::resolve(&AgentConfig::default(), vec![route("sol", "codex")]);
        let selected = catalog
            .select(None, None, "sol", Some("codex"), Some(ModelEffort::High))
            .unwrap();
        assert_eq!(selected.execution.model, "sol");
        assert_eq!(selected.execution.connection, "codex");
        assert_eq!(selected.execution.reasoning_effort, Some(ModelEffort::High));
        assert!(selected.persona.is_none());
    }

    #[test]
    fn generic_omission_inherits_exact_parent_plan_without_substitution() {
        let catalog = SpawnCatalog::resolve(
            &AgentConfig::default(),
            vec![route("sol", "openai"), route("sol", "codex")],
        );
        let selected = catalog
            .select(None, None, "sol", Some("codex"), None)
            .unwrap();
        assert_eq!(selected.execution.connection, "codex");
        let catalog = SpawnCatalog::resolve(&AgentConfig::default(), vec![route("sol", "openai")]);
        let error = catalog
            .select(None, None, "sol", Some("codex"), None)
            .err()
            .expect("a vanished parent route must not be substituted");
        assert!(error.contains("Parent route 'sol' through 'codex' is unavailable"));
        assert!(catalog.select(None, None, "sol", None, None).is_err());
    }

    #[test]
    fn unknown_worker_lists_only_callable_alternatives() {
        let catalog = SpawnCatalog::resolve(&config(), vec![route("sol", "codex")]);
        let error = catalog
            .select(Some("ghost"), None, "sol", Some("codex"), None)
            .err()
            .expect("unknown worker must be rejected");
        assert_eq!(
            error,
            "Unknown or unavailable agent_type 'ghost'. Callable agents: reviewer. Omit agent_type for a generic worker."
        );
        assert!(catalog
            .select(Some("reviewer"), None, "sol", Some("codex"), None)
            .is_ok());
    }

    #[test]
    fn unknown_worker_with_empty_catalog_explains_generic_selection() {
        let catalog = SpawnCatalog::resolve(&AgentConfig::default(), vec![route("sol", "codex")]);
        let error = catalog
            .select(Some("ghost"), None, "sol", Some("codex"), None)
            .err()
            .expect("unknown worker must be rejected");
        assert_eq!(
            error,
            "Unknown or unavailable agent_type 'ghost'. No named workers are callable. Omit agent_type for a generic worker."
        );
        assert!(catalog
            .select(None, None, "sol", Some("codex"), None)
            .is_ok());
    }

    #[test]
    fn invalid_execution_suggests_only_advertised_tiers_and_routes() {
        let catalog = SpawnCatalog::resolve(&config(), vec![route("luna", "codex")]);
        for selection in [
            ExecutionSelection::Tier {
                name: "stale".into(),
            },
            ExecutionSelection::Model {
                model: "luna".into(),
                connection: "anthropic".into(),
                reasoning_effort: None,
            },
            ExecutionSelection::Model {
                model: "luna".into(),
                connection: "codex".into(),
                reasoning_effort: Some(ModelEffort::Max),
            },
        ] {
            let error = catalog
                .select(None, Some(&selection), "luna", Some("codex"), None)
                .err()
                .unwrap();
            let suggestions = error.split_once("Callable tiers:").unwrap().1;
            assert!(suggestions.contains("fast"));
            assert!(suggestions.contains("luna through codex"));
            assert!(!suggestions.contains("opus"));
            assert!(!suggestions.contains("anthropic"));
            assert!(catalog
                .select(
                    None,
                    Some(&ExecutionSelection::Tier {
                        name: "fast".into()
                    }),
                    "luna",
                    Some("codex"),
                    None
                )
                .is_ok());
        }
        let catalog = SpawnCatalog::resolve(&AgentConfig::default(), vec![route("luna", "codex")]);
        let error = catalog
            .select(
                None,
                Some(&ExecutionSelection::Tier {
                    name: "stale".into(),
                }),
                "luna",
                Some("codex"),
                None,
            )
            .err()
            .unwrap();
        assert!(error.contains("Callable tiers: none"));
        assert!(error.contains("Explicit model/connection choices: luna through codex"));
        assert!(catalog
            .select(
                None,
                Some(&ExecutionSelection::Model {
                    model: "luna".into(),
                    connection: "codex".into(),
                    reasoning_effort: None,
                }),
                "luna",
                Some("codex"),
                None
            )
            .is_ok());
    }

    #[test]
    fn override_replaces_execution_and_keeps_persona() {
        let catalog = SpawnCatalog::resolve(
            &config(),
            vec![route("sol", "codex"), route("luna", "codex")],
        );
        let explicit = ExecutionSelection::Model {
            model: "luna".into(),
            connection: "codex".into(),
            reasoning_effort: None,
        };
        let selected = catalog
            .select(
                Some("reviewer"),
                Some(&explicit),
                "sol",
                Some("codex"),
                Some(ModelEffort::High),
            )
            .unwrap();
        assert_eq!(selected.execution.model, "luna");
        assert_eq!(selected.execution.reasoning_effort, None);
        assert!(selected.persona.is_some());
        let tier = ExecutionSelection::Tier {
            name: "fast".into(),
        };
        let selected = catalog
            .select(
                Some("reviewer"),
                Some(&tier),
                "sol",
                Some("codex"),
                Some(ModelEffort::High),
            )
            .unwrap();
        assert_eq!(selected.execution.reasoning_effort, Some(ModelEffort::Low));
        assert!(selected.persona.is_some());
    }

    #[test]
    fn invalid_reached_effort_does_not_fall_through() {
        let mut config = config();
        config.agents[0].execution.as_mut().unwrap()[0].reasoning_effort = Some(ModelEffort::Max);
        let catalog = SpawnCatalog::resolve(
            &config,
            vec![route("opus", "anthropic"), route("sol", "codex")],
        );
        assert!(catalog
            .select(Some("reviewer"), None, "sol", Some("codex"), None)
            .is_err());
    }

    #[test]
    fn explicit_connection_is_exact_and_never_falls_back() {
        let catalog = SpawnCatalog::resolve(&config(), vec![route("sol", "codex")]);
        let selection = ExecutionSelection::Model {
            model: "sol".into(),
            connection: "openai_responses".into(),
            reasoning_effort: None,
        };
        assert!(catalog
            .select(
                Some("reviewer"),
                Some(&selection),
                "sol",
                Some("codex"),
                None
            )
            .is_err());
    }

    #[test]
    fn retired_named_pin_uses_exact_replacement() {
        let config = phoenix_agents::parse_config(
            r#"
version = 1
[agents.legacy]
description = "Legacy worker"
instructions = "Review."
execution = [{model = "gpt-5.4-mini", connection = "codex", reasoning_effort = "low"}]
"#,
        )
        .unwrap();
        let catalog = SpawnCatalog::resolve(&config, vec![route("gpt-6-luna", "codex")]);
        let named = catalog
            .select(Some("legacy"), None, "gpt-6-luna", Some("codex"), None)
            .unwrap();
        assert_eq!(named.execution.model, "gpt-6-luna");
    }

    #[test]
    fn retired_named_pin_with_effort_unsupported_by_replacement_requires_reselection() {
        let config = phoenix_agents::parse_config(
            r#"
version = 1
[agents.legacy]
description = "Legacy worker"
instructions = "Review."
execution = [
 {model = "gpt-6-sol", connection = "codex", reasoning_effort = "none"},
 {model = "gpt-6-luna", connection = "codex"}
]
"#,
        )
        .unwrap();
        let catalog = SpawnCatalog::resolve(
            &config,
            vec![route("gpt-6.2-sol", "codex"), route("gpt-6-luna", "codex")],
        );
        let Err(error) = catalog.select(Some("legacy"), None, "gpt-6-luna", Some("codex"), None)
        else {
            panic!(
                "an effort the replacement cannot represent must fail at the replacement boundary"
            );
        };
        assert!(
            error.contains(
                "Retired model 'gpt-6-sol' requires replacement 'gpt-6.2-sol' through 'codex', which does not support effort 'none'"
            ),
            "{error}"
        );
    }

    #[test]
    fn explicit_retired_model_does_not_remap_to_available_replacement() {
        let catalog =
            SpawnCatalog::resolve(&AgentConfig::default(), vec![route("gpt-6.2-sol", "codex")]);
        let selection = ExecutionSelection::Model {
            model: "gpt-5.4".to_string(),
            connection: "codex".to_string(),
            reasoning_effort: None,
        };

        let Err(error) = catalog.select(None, Some(&selection), "gpt-6.2-sol", Some("codex"), None)
        else {
            panic!("explicit unavailable model must not be remapped");
        };
        assert!(error.contains("Model 'gpt-5.4' through 'codex' was not advertised"));
    }

    #[test]
    fn retired_unavailable_replacement_stops_before_later_candidate() {
        let config = phoenix_agents::parse_config(
            r#"
version = 1
[agents.legacy]
description = "Legacy worker"
instructions = "Review."
execution = [
 {model = "gpt-5.4", connection = "codex"},
 {model = "gpt-6-luna", connection = "codex"}
]
"#,
        )
        .unwrap();
        let catalog = SpawnCatalog::resolve(
            &config,
            vec![
                route("gpt-6-luna", "codex"),
                route("gpt-6.2-sol", "openai_responses"),
            ],
        );
        let Err(error) = catalog.select(Some("legacy"), None, "gpt-6-luna", Some("codex"), None)
        else {
            panic!("unavailable required replacement must stop fallback");
        };
        assert!(error.contains("requires replacement 'gpt-6.2-sol' through 'codex'"));
    }

    #[test]
    fn configured_exact_route_precedes_legacy_pin_replacement() {
        let explicit = ExecutionSelection::Model {
            model: "gpt-5.5".into(),
            connection: "openai_responses".into(),
            reasoning_effort: Some(ModelEffort::High),
        };
        let catalog = SpawnCatalog::resolve(
            &AgentConfig::default(),
            vec![
                route("gpt-5.5", "openai_responses"),
                route("gpt-6.2-sol", "codex"),
            ],
        );

        let selected = catalog
            .select(None, Some(&explicit), "gpt-6.2-sol", Some("codex"), None)
            .unwrap();
        assert_eq!(selected.execution.model, "gpt-5.5");
        assert_eq!(selected.execution.connection, "openai_responses");
    }

    #[test]
    fn advertisement_snapshot_does_not_reresolve_a_worker() {
        let config = config();
        let first = SpawnCatalog::resolve(&config, vec![route("sol", "codex")]);
        let next = SpawnCatalog::resolve(
            &config,
            vec![route("opus", "anthropic"), route("sol", "codex")],
        );
        assert_eq!(
            first
                .select(Some("reviewer"), None, "sol", Some("codex"), None)
                .unwrap()
                .execution
                .model,
            "sol"
        );
        assert_eq!(
            next.select(Some("reviewer"), None, "sol", Some("codex"), None)
                .unwrap()
                .execution
                .model,
            "opus"
        );
    }
}
