#[cfg(test)]
use super::ToolCall;
use super::{
    ConvState, ConversationRuntime, Effect, Event, LlmClient, PendingSubAgentActivation, Storage,
    ToolExecutor, ToolResult,
};
use crate::runtime::{
    NativeSpawnClosureReceipt, NativeSpawnControl, NativeSpawnTerminalEvidence,
    SubAgentAdmissionReceipt, SubAgentAdmissionResponse,
};
use std::sync::Arc;
use tokio::sync::oneshot;

type NativeSubmissionFuture =
    std::pin::Pin<Box<dyn std::future::Future<Output = Result<(), String>> + Send>>;

fn continuation_member(
    run_id: String,
    child_id: String,
    mode: phoenix_core::domain::sm_state::SubAgentMode,
) -> phoenix_core::domain::sm_state::PendingSubAgent {
    phoenix_core::domain::sm_state::PendingSubAgent {
        child_id: Some(child_id),
        agent_id: run_id,
        task: "Continue sub-agent".into(),
        mode,
    }
}

pub(super) enum NativeSpawnPhase {
    Submission {
        send: std::sync::Mutex<NativeSubmissionFuture>,
        response: oneshot::Receiver<SubAgentAdmissionReceipt>,
        activation: oneshot::Sender<()>,
    },
    Admission {
        response: oneshot::Receiver<SubAgentAdmissionReceipt>,
        activation: oneshot::Sender<()>,
    },
    Admitted {
        activation: oneshot::Sender<()>,
    },
    Adopting {
        expected_parent: Box<ConvState>,
        activation: oneshot::Sender<()>,
    },
    ActivationOwnerLost,
    Closing,
}

#[cfg(test)]
mod tests;

pub(super) struct NativeSpawnHandoff {
    pub(super) invocation: phoenix_db::SubAgentSpawnInvocation,
    pub(super) members: Vec<crate::state_machine::state::PendingSubAgent>,
    pub(super) control: Arc<NativeSpawnControl>,
    pub(super) phase: NativeSpawnPhase,
    pub(super) closure: oneshot::Receiver<NativeSpawnClosureReceipt>,
    pub(super) cancel_persistence_failure: Option<String>,
}

pub(super) enum NativeSpawnObservation {
    Admission(Result<SubAgentAdmissionReceipt, oneshot::error::RecvError>),
    Closure(Result<NativeSpawnClosureReceipt, oneshot::error::RecvError>),
}

pub(super) enum NativeSpawnCutoff {
    Reconciled,
    Stop,
}

impl NativeSpawnHandoff {
    pub(super) fn request_cancel(&mut self) {
        self.control.request_cancel();
        self.phase = NativeSpawnPhase::Closing;
    }

    pub(super) async fn observe(&mut self) -> NativeSpawnObservation {
        loop {
            match &mut self.phase {
                NativeSpawnPhase::Submission { send, .. } => {
                    let submitted = send
                        .get_mut()
                        .expect("native submission future poisoned")
                        .as_mut()
                        .await;
                    let phase = std::mem::replace(&mut self.phase, NativeSpawnPhase::Closing);
                    let NativeSpawnPhase::Submission {
                        response,
                        activation,
                        ..
                    } = phase
                    else {
                        unreachable!("submission phase remains exclusively borrowed");
                    };
                    if let Err(error) = submitted {
                        self.control
                            .publish(NativeSpawnTerminalEvidence::NotAdmitted);
                        return NativeSpawnObservation::Admission(Ok(SubAgentAdmissionReceipt {
                            invocation: self.invocation.clone(),
                            outcome: SubAgentAdmissionResponse::Rejected(error),
                        }));
                    }
                    self.phase = NativeSpawnPhase::Admission {
                        response,
                        activation,
                    };
                }
                NativeSpawnPhase::Admission { response, .. } => {
                    return NativeSpawnObservation::Admission(response.await);
                }
                NativeSpawnPhase::Closing
                | NativeSpawnPhase::Admitted { .. }
                | NativeSpawnPhase::Adopting { .. }
                | NativeSpawnPhase::ActivationOwnerLost => {
                    return NativeSpawnObservation::Closure((&mut self.closure).await);
                }
            }
        }
    }
}

impl<S, L, T> ConversationRuntime<S, L, T>
where
    S: Storage + Clone + 'static,
    L: LlmClient + 'static,
    T: ToolExecutor + 'static,
{
    pub(super) fn interrupt_native_before_cancellation_checkpoint(
        &mut self,
        event: &Event,
        next: &ConvState,
    ) {
        if !matches!(event, Event::UserCancel { .. })
            || !matches!(self.state, ConvState::ToolExecuting { .. })
            || !matches!(next, ConvState::CancellingTool { .. })
        {
            return;
        }
        if let Some(handoff) = self.native_spawn_handoff.as_mut() {
            if handoff.invocation.parent_conversation_id == self.context.conversation_id
                && handoff.invocation.owns_state(&self.state)
                && handoff.invocation.owns_state(next)
            {
                handoff.request_cancel();
            }
        }
    }

    pub(super) fn observe_native_cancel_persistence_failure(&mut self, event: &Event, error: &str) {
        if !matches!(event, Event::UserCancel { .. }) {
            return;
        }
        if let Some(handoff) = self.native_spawn_handoff.as_mut() {
            if handoff.control.is_cancelled() && handoff.invocation.owns_state(&self.state) {
                handoff
                    .cancel_persistence_failure
                    .get_or_insert_with(|| error.to_owned());
            }
        }
    }

    pub(super) async fn classify_native_spawn_cutoff(
        &mut self,
        expected_tool: &str,
    ) -> NativeSpawnCutoff {
        let Some(handoff) = self.native_spawn_handoff.as_mut() else {
            return NativeSpawnCutoff::Stop;
        };
        handoff.request_cancel();
        match handoff.closure.try_recv() {
            Ok(receipt) => match self
                .native_spawn_observed(NativeSpawnObservation::Closure(Ok(receipt)))
                .await
            {
                Ok(Some(Event::ToolAborted { tool_use_id })) if tool_use_id == expected_tool => {
                    NativeSpawnCutoff::Reconciled
                }
                Ok(Some(event @ Event::SubAgentResult { .. })) => {
                    if let Err(error) = Box::pin(self.process_event(event)).await {
                        tracing::error!(%error, "continuation cancellation could not settle");
                    }
                    NativeSpawnCutoff::Stop
                }
                Ok(_) => NativeSpawnCutoff::Stop,
                Err(error) => {
                    tracing::error!(%error, "native spawn cutoff could not establish reconciliation");
                    NativeSpawnCutoff::Stop
                }
            },
            Err(oneshot::error::TryRecvError::Empty) => {
                self.fatal_local_authority_fence
                    .close("native_spawn_cancellation_deadline");
                NativeSpawnCutoff::Stop
            }
            Err(oneshot::error::TryRecvError::Closed) => {
                if let Err(error) = self
                    .fail_native_spawn(
                        "native spawn owner disappeared without classified closure".into(),
                    )
                    .await
                {
                    tracing::error!(%error, "native spawn cutoff failure could not settle");
                }
                NativeSpawnCutoff::Stop
            }
        }
    }

    pub(super) fn native_spawn_adoption_matches(&self, proposed: &ConvState) -> bool {
        self.native_spawn_handoff.as_ref().is_some_and(|handoff| {
            if let NativeSpawnPhase::Adopting {
                expected_parent, ..
            } = &handoff.phase
            {
                let original_selection = matches!(&self.state, ConvState::ToolExecuting { current_tool, assistant_message, .. }
                    if current_tool.id == handoff.invocation.tool_use_id && assistant_message.message_id == handoff.invocation.assistant_message_id);
                return **expected_parent == *proposed && (**expected_parent == self.state || original_selection);
            }
            matches!(handoff.phase, NativeSpawnPhase::Admitted { .. })
                && handoff.invocation.owns_state(&self.state)
                && match proposed {
                    ConvState::ToolExecuting {
                        pending_sub_agents, ..
                    } => handoff
                        .members
                        .iter()
                        .all(|member| pending_sub_agents.contains(member)),
                    ConvState::AwaitingSubAgents { pending, .. } => handoff
                        .members
                        .iter()
                        .all(|member| pending.contains(member)),
                    _ => false,
                }
        })
    }

    pub(super) fn authorize_native_spawn_adoption(&mut self, proposed: &ConvState) {
        let Some(handoff) = self.native_spawn_handoff.as_mut() else {
            return;
        };
        let phase = std::mem::replace(&mut handoff.phase, NativeSpawnPhase::Closing);
        let NativeSpawnPhase::Admitted { activation } = phase else {
            handoff.phase = phase;
            return;
        };
        handoff.phase = NativeSpawnPhase::Adopting {
            expected_parent: Box::new(proposed.clone()),
            activation,
        };
    }

    pub(super) fn native_spawn_activation_pending(&self) -> bool {
        self.native_spawn_handoff.as_ref().is_some_and(|handoff| {
            matches!(
                handoff.phase,
                NativeSpawnPhase::Admitted { .. } | NativeSpawnPhase::Adopting { .. }
            )
        })
    }

    pub(super) fn take_native_spawn_activation(&mut self) -> Option<PendingSubAgentActivation> {
        let handoff = self.native_spawn_handoff.as_ref()?;
        let replaced = match &handoff.phase {
            NativeSpawnPhase::Admitted { .. } => !handoff.invocation.owns_state(&self.state),
            NativeSpawnPhase::Adopting {
                expected_parent, ..
            } => **expected_parent != self.state,
            _ => false,
        };
        if replaced {
            tracing::error!(invocation = ?handoff.invocation, "native spawn activation projection was replaced; withholding activation");
            self.native_spawn_handoff = None;
            return None;
        }
        let handoff = self.native_spawn_handoff.as_mut()?;
        if !matches!(handoff.phase, NativeSpawnPhase::Adopting { .. }) {
            return None;
        }
        let phase = std::mem::replace(&mut handoff.phase, NativeSpawnPhase::Closing);
        let NativeSpawnPhase::Adopting { activation, .. } = phase else {
            unreachable!("adoption phase checked");
        };
        Some(PendingSubAgentActivation {
            child_ids: handoff
                .members
                .iter()
                .map(|member| member.agent_id.clone())
                .collect(),
            sender: activation,
        })
    }

    #[cfg(test)]
    pub(super) fn install_native_activation_for_test(
        &mut self,
        sender: oneshot::Sender<()>,
        expected_parent: ConvState,
    ) {
        let ConvState::ToolExecuting {
            current_tool,
            assistant_message,
            pending_sub_agents,
            ..
        } = &self.state
        else {
            panic!("activation fixture requires tool round");
        };
        let invocation = phoenix_db::SubAgentSpawnInvocation {
            parent_conversation_id: self.context.conversation_id.clone(),
            assistant_message_id: assistant_message.message_id.clone(),
            tool_use_id: current_tool.id.clone(),
            batch_id: "fixture-batch".into(),
        };
        let (reply, closure) = oneshot::channel();
        let control = Arc::new(NativeSpawnControl::new(invocation.clone(), reply));
        assert!(control.try_issue());
        self.native_spawn_handoff = Some(NativeSpawnHandoff {
            invocation,
            members: pending_sub_agents.clone(),
            control,
            phase: NativeSpawnPhase::Adopting {
                expected_parent: Box::new(expected_parent),
                activation: sender,
            },
            closure,
            cancel_persistence_failure: None,
        });
    }

    pub(super) fn release_native_spawn_activation(
        &mut self,
        activation: PendingSubAgentActivation,
    ) {
        if activation.sender.send(()).is_err() {
            if let Some(handoff) = self.native_spawn_handoff.as_mut() {
                handoff.phase = NativeSpawnPhase::ActivationOwnerLost;
                return;
            }
        }
        self.native_spawn_handoff = None;
    }

    #[cfg(test)]
    pub(super) async fn observe_native_spawn(&mut self) -> NativeSpawnObservation {
        match self.native_spawn_handoff.as_mut() {
            Some(handoff) => handoff.observe().await,
            None => std::future::pending().await,
        }
    }

    #[allow(clippy::too_many_lines)]
    pub(super) async fn native_spawn_observed(
        &mut self,
        observation: NativeSpawnObservation,
    ) -> Result<Option<Event>, String> {
        if matches!(
            &observation,
            NativeSpawnObservation::Admission(Ok(SubAgentAdmissionReceipt {
                outcome: SubAgentAdmissionResponse::Unclassified,
                ..
            })) | NativeSpawnObservation::Closure(Ok(NativeSpawnClosureReceipt {
                evidence: NativeSpawnTerminalEvidence::Unclassified,
                ..
            }))
        ) {
            self.fatal_local_authority_fence
                .close("native_spawn_authority");
            return Err("FATAL_LOCAL_AUTHORITY_UNCLASSIFIED: native spawn operation".into());
        }
        if self.fatal_local_authority_fence.is_closed() {
            return Err(
                "native spawn observation interrupted because local write admission is closed"
                    .into(),
            );
        }
        let Some(handoff) = self.native_spawn_handoff.as_ref() else {
            tracing::error!("native spawn observation lost its originating owner");
            return Ok(None);
        };
        let origin = handoff.invocation.clone();
        if origin.parent_conversation_id != self.context.conversation_id
            || !origin.owns_state(&self.state)
        {
            tracing::error!(?origin, state = self.state.variant_name(), "native spawn origin was abnormally replaced; activation withheld and durable evidence retained");
            self.native_spawn_handoff = None;
            return Ok(None);
        }
        match observation {
            NativeSpawnObservation::Admission(Ok(receipt)) if receipt.invocation != origin => {
                self.fail_native_spawn(
                    "native spawn admission carried a different invocation".into(),
                )
                .await?;
                Ok(None)
            }
            NativeSpawnObservation::Admission(Ok(receipt)) => match receipt.outcome {
                SubAgentAdmissionResponse::Admitted => self.native_sub_agent_admitted(origin),
                SubAgentAdmissionResponse::Continued {
                    run_id,
                    mode,
                    replayed,
                    outcome,
                } => {
                    let child = self.continuation_input(&origin)?.child_id;
                    if replayed {
                        self.native_spawn_handoff = None;
                        if let Some(outcome) = outcome {
                            if self.storage.sub_agent_terminal_is_accepted(&run_id).await? {
                                return Ok(Some(Event::ToolComplete {
                                    tool_use_id: origin.tool_use_id.clone(),
                                    result: phoenix_core::domain::sub_agent_result::continued_child_result(
                                        origin.tool_use_id,
                                        &child, &run_id, &outcome,
                                    ),
                                }));
                            }
                            self.sub_agent_result_buffer.push(Event::SubAgentResult {
                                agent_id: run_id.clone(),
                                outcome,
                            });
                        }
                        return Ok(Some(Event::SpawnAgentsComplete {
                            tool_use_id: origin.tool_use_id.clone(),
                            result: ToolResult::success(
                                origin.tool_use_id,
                                "Waiting for sub-agent".into(),
                            ),
                            spawned: vec![continuation_member(run_id, child, mode)],
                        }));
                    }
                    self.native_spawn_handoff
                        .as_mut()
                        .expect("origin retained")
                        .members = vec![continuation_member(run_id, child, mode)];
                    self.native_sub_agent_admitted(origin)
                }
                SubAgentAdmissionResponse::Rejected(error) => {
                    self.native_spawn_handoff = None;
                    Ok(Some(Event::ToolComplete {
                        tool_use_id: origin.tool_use_id.clone(),
                        result: ToolResult::error(origin.tool_use_id, error),
                    }))
                }
                SubAgentAdmissionResponse::Unclassified => {
                    self.fatal_local_authority_fence
                        .close("native_spawn_admission");
                    Err("FATAL_LOCAL_AUTHORITY_UNCLASSIFIED: native spawn admission".into())
                }
            },
            NativeSpawnObservation::Admission(Err(_)) => {
                self.native_spawn_handoff
                    .as_mut()
                    .expect("origin retained")
                    .request_cancel();
                Ok(None)
            }
            NativeSpawnObservation::Closure(Err(error)) => {
                self.fail_native_spawn(format!(
                    "native spawn owner disappeared without a classified closure: {error}"
                ))
                .await?;
                Ok(None)
            }
            NativeSpawnObservation::Closure(Ok(receipt)) => {
                if receipt.invocation != origin {
                    self.fail_native_spawn(
                        "native spawn closure carried a different invocation".into(),
                    )
                    .await?;
                    return Ok(None);
                }
                match receipt.evidence {
                    NativeSpawnTerminalEvidence::Unclassified => {
                        self.fatal_local_authority_fence
                            .close("native_spawn_closure");
                        return Err(
                            "FATAL_LOCAL_AUTHORITY_UNCLASSIFIED: native spawn closure".into()
                        );
                    }
                    NativeSpawnTerminalEvidence::Failed(error) => {
                        self.fail_native_spawn(error).await?;
                        return Ok(None);
                    }
                    NativeSpawnTerminalEvidence::NotAdmitted => {}
                    NativeSpawnTerminalEvidence::Terminal(terminals) => {
                        let handoff = self.native_spawn_handoff.as_mut().expect("origin retained");
                        if handoff.members.is_empty() {
                            handoff.members = terminals
                                .iter()
                                .map(|terminal| {
                                    continuation_member(
                                        terminal.run_id.clone(),
                                        terminal.child_conversation_id.clone(),
                                        terminal.mode,
                                    )
                                })
                                .collect();
                        }
                        let members = &handoff.members;
                        if !terminals
                            .iter()
                            .map(|terminal| &terminal.run_id)
                            .eq(members.iter().map(|member| &member.agent_id))
                        {
                            self.fail_native_spawn(
                                "native spawn closure omitted exact admitted membership".into(),
                            )
                            .await?;
                            return Ok(None);
                        }
                        let membership = phoenix_db::UnactivatedSubAgentMembership {
                            invocation: origin.clone(),
                            previous_state: self.state.clone(),
                            members: members.clone(),
                        };
                        let updated_at = self.state_updated_at;
                        let owner = self.admit_authoritative_effect()?;
                        let mut authority = super::super::native_spawn::NativeSpawnWriteAuthority {
                            owner: Some(owner),
                        };
                        let established = self
                            .storage
                            .establish_unactivated_sub_agent_membership(&membership, updated_at)
                            .await;
                        if matches!(
                            established,
                            phoenix_db::workflow::LocalAuthorityResult::DurableFactUnclassified
                        ) {
                            self.fatal_local_authority_fence
                                .close("native_spawn_parent_membership");
                        }
                        authority.owner = None;
                        match established {
                            phoenix_db::workflow::LocalAuthorityResult::DurableFactEstablished(
                                Ok(state),
                            ) => {
                                self.state = state;
                                self.state_updated_at = updated_at;
                            }
                            phoenix_db::workflow::LocalAuthorityResult::DurableFactEstablished(
                                Err(error),
                            ) => {
                                self.fail_native_spawn(error).await?;
                                return Ok(None);
                            }
                            phoenix_db::workflow::LocalAuthorityResult::DurableFactUnclassified => {
                                self.fatal_local_authority_fence
                                    .close("native_spawn_parent_membership");
                                return Err("FATAL_LOCAL_AUTHORITY_UNCLASSIFIED: native spawn parent membership".into());
                            }
                        }
                        self.sub_agent_result_buffer
                            .extend(terminals.into_iter().map(|terminal| Event::SubAgentResult {
                                agent_id: terminal.run_id,
                                outcome: terminal.outcome,
                            }));
                    }
                }
                if let Some(error) = self
                    .native_spawn_handoff
                    .as_mut()
                    .and_then(|handoff| handoff.cancel_persistence_failure.take())
                {
                    self.fail_native_spawn(error).await?;
                    return Ok(None);
                }
                self.native_spawn_handoff = None;
                if self.selected_continued_run().is_some() {
                    let result = self
                        .drain_buffer_for_round()
                        .into_iter()
                        .next()
                        .ok_or("continuation closure omitted the exact run outcome")?;
                    Ok(Some(result))
                } else if matches!(self.state, ConvState::CancellingTool { .. }) {
                    Ok(Some(Event::ToolAborted {
                        tool_use_id: origin.tool_use_id,
                    }))
                } else {
                    Ok(Some(Event::ToolComplete {
                        tool_use_id: origin.tool_use_id.clone(),
                        result: ToolResult::error(
                            origin.tool_use_id,
                            "Sub-agent activation cancelled before parent adoption".into(),
                        ),
                    }))
                }
            }
        }
    }

    fn continuation_input(
        &self,
        origin: &phoenix_db::SubAgentSpawnInvocation,
    ) -> Result<phoenix_core::domain::sm_state::ContinueSubagentInput, String> {
        let (ConvState::ToolExecuting {
            assistant_message, ..
        }
        | ConvState::CancellingTool {
            assistant_message, ..
        }) = &self.state
        else {
            return Err("continuation has no retained tool round".into());
        };
        assistant_message
            .tool_uses()
            .iter()
            .find_map(|block| {
                let super::ContentBlock::ToolUse { id, name, input } = block else {
                    return None;
                };
                if id != &origin.tool_use_id || name != "continue_subagent" {
                    return None;
                }
                serde_json::from_value(input.clone()).ok()
            })
            .ok_or_else(|| "continuation origin no longer has its typed input".into())
    }

    fn native_sub_agent_admitted(
        &mut self,
        origin: phoenix_db::SubAgentSpawnInvocation,
    ) -> Result<Option<Event>, String> {
        let handoff = self.native_spawn_handoff.as_mut().expect("origin retained");
        if matches!(self.state, ConvState::CancellingTool { .. }) || handoff.control.is_cancelled()
        {
            handoff.request_cancel();
            return Ok(None);
        }
        let phase = std::mem::replace(&mut handoff.phase, NativeSpawnPhase::Closing);
        let NativeSpawnPhase::Admission { activation, .. } = phase else {
            handoff.phase = phase;
            return Ok(None);
        };
        handoff.phase = NativeSpawnPhase::Admitted { activation };
        Ok(Some(Event::SpawnAgentsComplete {
            tool_use_id: origin.tool_use_id.clone(),
            result: ToolResult::success(
                origin.tool_use_id,
                format!(
                    "Spawning {} sub-agent(s): {}",
                    handoff.members.len(),
                    handoff
                        .members
                        .iter()
                        .map(|member| member.agent_id.as_str())
                        .collect::<Vec<_>>()
                        .join(", ")
                ),
            ),
            spawned: handoff.members.clone(),
        }))
    }

    pub(super) async fn fail_native_spawn(&mut self, error: String) -> Result<(), String> {
        let mut handoff = self.native_spawn_handoff.take();
        let error = match handoff
            .as_mut()
            .and_then(|handoff| handoff.cancel_persistence_failure.take())
        {
            Some(cause) => format!("{cause}; native reconciliation failed: {error}"),
            None => error,
        };
        tracing::error!(invocation = ?handoff.as_ref().map(|owner| &owner.invocation), %error, "native spawn cannot complete its live handoff");
        let new_state = ConvState::Error {
            message: error,
            error_kind: crate::db::ErrorKind::SubAgentError,
            resets_at: None,
        };
        self.classify_active_direct_turn_state_terminal(&new_state);
        let transition = crate::state_machine::transition::TransitionResult {
            new_state,
            effects: vec![Effect::PersistState, Effect::notify_state_change()],
        };
        let result = Box::pin(self.apply_transition_result(transition)).await;
        if result.is_err() {
            self.fatal_local_authority_fence
                .close("native_spawn_failure_settlement");
        }
        result.map(|_| ())
    }

    #[cfg(test)]
    pub(super) async fn prepare_spawn_and_wait(
        &mut self,
        tool: ToolCall,
    ) -> Result<Option<Event>, String> {
        let ConvState::ToolExecuting {
            current_tool,
            assistant_message,
            ..
        } = &mut self.state
        else {
            return Err("native fixture requires an executing selection".into());
        };
        assert_eq!(current_tool.id, tool.id);
        *current_tool = tool.clone();
        let selected_block = assistant_message.content.iter_mut().find(|block| matches!(block, phoenix_llm::ContentBlock::ToolUse { id, .. } if id == &tool.id)).expect("native fixture holds the selected tool use");
        *selected_block =
            phoenix_llm::ContentBlock::tool_use(&tool.id, tool.name(), tool.input.to_value());
        let event = self.start_spawn_agents_tool(&tool)?;
        if event.is_some() {
            return Ok(event);
        }
        let observation = self.observe_native_spawn().await;
        self.native_spawn_observed(observation).await
    }
}
