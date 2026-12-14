use crate::builtin_models::BuiltinModelId;

/// Returns whether the resolved built-in parent can orchestrate parallel Work.
#[must_use]
pub fn supports_parallel_work_subagents(resolved_parent_model_id: &str) -> bool {
    BuiltinModelId::from_id(resolved_parent_model_id).is_some_and(|model| {
        let id = model.as_str();
        model == BuiltinModelId::Gpt62Sol || (id.starts_with("gpt-") && id.ends_with("-astra"))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::builtin_models::RetiredModelId;

    #[test]
    fn qualification_is_identical_at_every_supported_effort() {
        use crate::domain::llm_types::ModelEffort;

        for effort in ModelEffort::ALL {
            for model in ["gpt-6.2-sol", "gpt-6.2-astra", "gpt-6.3-astra"] {
                assert!(
                    supports_parallel_work_subagents(model),
                    "{model} at {effort}"
                );
            }
            assert!(!supports_parallel_work_subagents("gpt-6-luna"));
        }
    }

    #[test]
    fn only_builtin_astra_lineage_and_qualified_sol_are_admitted() {
        for model in BuiltinModelId::ALL {
            assert_eq!(
                supports_parallel_work_subagents(model.as_str()),
                matches!(
                    model,
                    BuiltinModelId::Gpt62Sol
                        | BuiltinModelId::Gpt62Astra
                        | BuiltinModelId::Gpt63Astra
                ),
                "{model}"
            );
        }
        for retired in RetiredModelId::ALL {
            assert!(
                !supports_parallel_work_subagents(retired.as_str()),
                "retired {retired} must not stay qualified"
            );
        }
        for unqualified in [
            "gpt-6.2-sol-preview",
            "GPT-6.2-SOL",
            "openai/gpt-6.2-sol",
            "custom/gpt-6.2-sol",
            "gpt-9-astra",
            "gpt-6.3-astra-preview",
            "openai/gpt-6.3-astra",
            "custom/gpt-6.3-astra",
            "claude-opus-5",
            "",
        ] {
            assert!(
                !supports_parallel_work_subagents(unqualified),
                "{unqualified} must not inherit qualification"
            );
        }
    }
}
