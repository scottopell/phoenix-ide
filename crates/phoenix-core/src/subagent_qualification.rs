use crate::builtin_models::BuiltinModelId;

/// Built-in parent models manually qualified, by a live overlapping-Work probe,
/// to orchestrate parallel Work sub-agents.
pub const PARALLEL_WORK_QUALIFIED_MODELS: &[BuiltinModelId] = &[BuiltinModelId::Gpt62Sol];

/// Returns whether the exact resolved parent model is manually qualified to
/// orchestrate parallel Work sub-agents.
///
/// Unknown and newly introduced model IDs fail closed. Child execution choices
/// and parent reasoning effort do not participate in this decision.
#[must_use]
pub fn supports_parallel_work_subagents(resolved_parent_model_id: &str) -> bool {
    BuiltinModelId::from_id(resolved_parent_model_id)
        .is_some_and(|model| PARALLEL_WORK_QUALIFIED_MODELS.contains(&model))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::builtin_models::RetiredModelId;

    #[test]
    fn qualification_is_identical_at_every_supported_effort() {
        use crate::domain::llm_types::ModelEffort;

        for effort in ModelEffort::ALL {
            assert!(
                supports_parallel_work_subagents("gpt-6.2-sol"),
                "gpt-6.2-sol at {effort}"
            );
            for model in ["gpt-6-luna", "gpt-6.2-astra"] {
                assert!(
                    !supports_parallel_work_subagents(model),
                    "{model} at {effort}"
                );
            }
        }
    }

    #[test]
    fn exact_allowlist_fails_closed() {
        for model in BuiltinModelId::ALL {
            assert_eq!(
                supports_parallel_work_subagents(model.as_str()),
                *model == BuiltinModelId::Gpt62Sol,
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
