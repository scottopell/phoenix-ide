//! The state-by-state record of who can move a conversation out of each
//! persisted state, checked against the production Coordinator tool registry.
//! A new `ConvStateKind` fails to compile here until it is classified.

use phoenix_core::domain::sm_state::ConvStateKind;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Actor {
    /// The runtime moves on without anyone acting.
    Automatic,
    /// The Coordinator can act with this native tool, locally and on capable peers.
    Coordinator(&'static str),
    /// Only the user can act, deliberately: Stop and unrecoverable errors.
    Human,
    /// Something outside Phoenix must change first.
    External,
    /// The state has no outgoing transition.
    Final,
}

#[derive(Clone, Copy)]
struct Exit {
    actor: Actor,
    transition: &'static str,
}

struct Row {
    kind: ConvStateKind,
    exits: Vec<Exit>,
}

const fn exit(actor: Actor, transition: &'static str) -> Exit {
    Exit { actor, transition }
}

const STOP: Exit = exit(Actor::Human, "UserCancel (Stop)");

#[allow(clippy::too_many_lines)]
fn row(kind: ConvStateKind) -> Row {
    use Actor::{Automatic, Coordinator, External, Final, Human};
    let exits: Vec<Exit> = match kind {
        ConvStateKind::Idle => vec![exit(
            Coordinator("send_conversation_message"),
            "UserMessage -> LlmRequesting",
        )],
        ConvStateKind::LlmRequesting => vec![
            exit(Automatic, "LlmResponse -> ToolExecuting | Idle"),
            exit(Automatic, "LlmError -> ServerOverloadRetrying | Error"),
            STOP,
        ],
        ConvStateKind::SeededLlmRequesting => vec![
            exit(Automatic, "LlmResponse -> ToolExecuting | Idle"),
            exit(Automatic, "LlmError -> ServerOverloadRetrying | Error"),
        ],
        ConvStateKind::ServerOverloadRetrying => vec![
            exit(Automatic, "RetryTimeout -> LlmRequesting"),
            exit(Automatic, "OverloadRetryDeadlineExpired -> Error"),
            STOP,
        ],
        ConvStateKind::ToolExecuting => vec![
            exit(Automatic, "ToolComplete -> LlmRequesting"),
            exit(Automatic, "propose_task -> AwaitingTaskApproval"),
            exit(Automatic, "ask_user_question -> AwaitingUserResponse"),
            STOP,
        ],
        ConvStateKind::CancellingTool | ConvStateKind::CancellingSubAgents => {
            vec![exit(Automatic, "ToolAborted | SubAgentResult -> Idle")]
        }
        ConvStateKind::AwaitingSubAgents => {
            vec![exit(Automatic, "SubAgentResult -> LlmRequesting"), STOP]
        }
        ConvStateKind::AwaitingContinuation => vec![
            exit(
                Automatic,
                "ContinuationResponse -> ContextExhausted | handoff",
            ),
            exit(
                Automatic,
                "ContinuationError -> RecoverableContinuationFailure",
            ),
        ],
        ConvStateKind::RecoverableContinuationFailure => vec![exit(
            Human,
            "UserTriggerContinuation -> AwaitingContinuation (retry in the UI)",
        )],
        ConvStateKind::AwaitingRecovery => vec![
            exit(Automatic, "CredentialBecameAvailable -> resume"),
            exit(Automatic, "CredentialHelperFailed -> Error"),
            exit(External, "an operator restores the credential or helper"),
            STOP,
        ],
        ConvStateKind::Error => vec![
            exit(
                Coordinator("send_conversation_message"),
                "UserMessage -> LlmRequesting (user-resumable errors only)",
            ),
            exit(Human, "DismissError -> Idle (user-resumable errors only)"),
            exit(External, "a non-resumable error needs its cause fixed"),
        ],
        ConvStateKind::AwaitingTaskApproval => vec![
            exit(
                Coordinator("decide_task_proposal"),
                "approve -> LlmRequesting",
            ),
            exit(Coordinator("decide_task_proposal"), "reject -> Idle"),
            exit(
                Coordinator("decide_task_proposal"),
                "request_changes -> LlmRequesting",
            ),
            exit(Human, "approve with compact-and-continue handoff"),
            STOP,
        ],
        ConvStateKind::AwaitingUserResponse => vec![
            exit(
                Coordinator("answer_conversation_question"),
                "UserQuestionResponse -> LlmRequesting (watched questions only)",
            ),
            exit(Human, "UserQuestionDismissed -> Idle"),
            exit(Human, "answer a question the Coordinator was not handed"),
        ],
        ConvStateKind::ContextExhausted => vec![
            exit(
                Coordinator("continue_conversation"),
                "create the successor transcript",
            ),
            exit(Automatic, "automatic continuation when enabled"),
            exit(Human, "TaskResolved -> Terminal"),
        ],
        ConvStateKind::HandedOff
        | ConvStateKind::Terminal
        | ConvStateKind::Completed
        | ConvStateKind::Failed => vec![exit(Final, "none")],
        ConvStateKind::Provisioning => vec![
            exit(Automatic, "creation job provisions -> LlmRequesting"),
            exit(
                Coordinator("create_conversation"),
                "retry the creation request id",
            ),
        ],
        ConvStateKind::CreationFailed | ConvStateKind::CreationCancelled => vec![exit(
            Coordinator("create_conversation"),
            "a new creation request",
        )],
    };
    Row { kind, exits }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;

    const EXECUTIVE: &str = include_str!("../../../specs/blocking-waits/executive.md");

    #[test]
    fn every_state_is_classified_with_at_least_one_exit() {
        for kind in ConvStateKind::ALL {
            let row = row(*kind);
            assert_eq!(row.kind, *kind);
            assert!(!row.exits.is_empty(), "{kind:?} has no classified exit");
        }
    }

    #[test]
    fn the_executive_matrix_names_every_state() {
        for kind in ConvStateKind::ALL {
            assert!(
                EXECUTIVE.contains(&format!("`{}`", kind.as_str())),
                "specs/blocking-waits/executive.md lacks a row for {}",
                kind.as_str()
            );
        }
    }

    #[tokio::test]
    async fn every_coordinator_exit_names_a_registered_production_tool() {
        let state = crate::api::handlers::hard_delete_cascade_tests::make_test_state().await;
        let coordinator = state
            .db
            .get_or_create_coordinator(None, phoenix_core::llm_language::LlmLanguage::default())
            .await
            .unwrap();
        let registry = state
            .runtime
            .coordinator_tool_registry(&coordinator.id, None)
            .await
            .unwrap();
        let registered: BTreeSet<String> = registry
            .definitions()
            .iter()
            .map(|definition| definition.name.clone())
            .collect();
        for kind in ConvStateKind::ALL {
            for exit in row(*kind).exits {
                if let Actor::Coordinator(tool) = exit.actor {
                    assert!(
                        registered.contains(tool),
                        "{kind:?}: {} names unregistered tool {tool}",
                        exit.transition
                    );
                }
            }
        }
    }

    #[test]
    fn stop_is_never_a_coordinator_action() {
        for kind in ConvStateKind::ALL {
            for exit in row(*kind).exits {
                if exit.transition.contains("UserCancel") {
                    assert_eq!(exit.actor, Actor::Human, "{kind:?}");
                }
            }
        }
    }
}
