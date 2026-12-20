use super::{
    AcknowledgedEventOutcome, ConvState, ConversationRuntime, CreationSettlementDisposition,
    Effect, LlmClient, LocalTerminalAuthority, RuntimeExitDisposition, StepResult, Storage,
    ToolExecutor, CANCELLATION_DEADLINE,
};
use crate::runtime::cancellation_inbox::{CancellationInput, CancellationReceipt};
use phoenix_core::domain::sm_state::AssistantMessage;
use std::{future::Future, sync::Arc};
use tokio::sync::mpsc;

pub(super) struct ObservedCancellation {
    input: CancellationInput,
    cutoff: Option<CancellationCutoff>,
}

pub(super) fn refuse_during_exit(input: CancellationInput) {
    use crate::state_machine::event::CancelCause;

    let bound_stop = matches!(
        input.cause(),
        CancelCause::OwnerStop { .. } | CancelCause::OwnerRuntimeStop { .. }
    );
    if let (
        _,
        CancellationReceipt::Acknowledged {
            acknowledgement, ..
        },
    ) = input.into_parts()
    {
        let outcome = if bound_stop {
            Ok(AcknowledgedEventOutcome::StopOccurrenceRetired)
        } else {
            Err("runtime is exiting".into())
        };
        let _ = acknowledgement.send(outcome);
    }
}

fn refuse_with_error(input: CancellationInput, message: &str) {
    if let (
        _,
        CancellationReceipt::Acknowledged {
            acknowledgement, ..
        },
    ) = input.into_parts()
    {
        let _ = acknowledgement.send(Err(message.into()));
    }
}

pub(super) struct CancellationCutoff {
    origin: Arc<AssistantMessage>,
    at: phoenix_time::timer::Instant,
    phase: CutoffPhase,
}

enum CutoffPhase {
    Pending,
    Serviced,
}

#[derive(Default)]
pub(super) enum CancellationCustody {
    #[default]
    Idle,
    Pending(ObservedCancellation),
    Applying(Option<CancellationCutoff>),
    Closing(CancellationCutoff),
}

impl CancellationCustody {
    pub(super) fn release_closing_origin(&mut self, origin: &Arc<AssistantMessage>) {
        if matches!(self, Self::Closing(cutoff) if Arc::ptr_eq(&cutoff.origin, origin)) {
            *self = Self::Idle;
        }
    }

    pub(super) fn pending_cutoff(&self) -> Option<phoenix_time::timer::Instant> {
        let cutoff = match self {
            Self::Pending(observed) => observed.cutoff.as_ref(),
            Self::Applying(cutoff) => cutoff.as_ref(),
            Self::Closing(cutoff) => Some(cutoff),
            Self::Idle => None,
        }?;
        matches!(cutoff.phase, CutoffPhase::Pending).then_some(cutoff.at)
    }

    fn cutoff_mut(&mut self) -> Option<&mut CancellationCutoff> {
        match self {
            Self::Pending(observed) => observed.cutoff.as_mut(),
            Self::Applying(cutoff) => cutoff.as_mut(),
            Self::Closing(cutoff) => Some(cutoff),
            Self::Idle => None,
        }
    }

    fn take_closing(&mut self) -> Option<CancellationCutoff> {
        if !matches!(self, Self::Closing(_)) {
            return None;
        }
        let Self::Closing(cutoff) = std::mem::take(self) else {
            unreachable!()
        };
        Some(cutoff)
    }

    fn take_pending(&mut self) -> Option<ObservedCancellation> {
        if !matches!(self, Self::Pending(_)) {
            return None;
        }
        let Self::Pending(observed) = std::mem::take(self) else {
            unreachable!()
        };
        Some(observed)
    }

    pub(super) fn refuse_pending_during_exit(&mut self) {
        if let Some(observed) = self.take_pending() {
            refuse_during_exit(observed.input);
        }
    }

    pub(super) fn refuse_pending_during_fatal_exit(&mut self) {
        if let Some(observed) = self.take_pending() {
            refuse_with_error(
                observed.input,
                "runtime processing closed after fatal local authority loss",
            );
        }
    }
}

#[cfg(test)]
#[test]
fn exiting_executor_retires_exact_stop_without_claiming_settlement() {
    use crate::runtime::cancellation_inbox::UserCancellation;
    use crate::state_machine::event::CancelCause;
    use tokio::sync::oneshot;

    for (cause, expected) in [
        (
            CancelCause::OwnerRuntimeStop {
                occurrence: uuid::Uuid::nil(),
            },
            Ok(AcknowledgedEventOutcome::StopOccurrenceRetired),
        ),
        (
            CancelCause::OwnerStop {
                turn_id: 1,
                generation: 1,
                authenticated: true,
            },
            Ok(AcknowledgedEventOutcome::StopOccurrenceRetired),
        ),
        (CancelCause::UserRequested, Err("runtime is exiting".into())),
    ] {
        let (acknowledgement, mut response) = oneshot::channel();
        let (_retire, retirement) = oneshot::channel();
        refuse_during_exit(CancellationInput::Acknowledged {
            cancellation: UserCancellation {
                reason: None,
                cause,
            },
            acknowledgement,
            retirement,
        });
        assert_eq!(response.try_recv().unwrap(), expected);
    }
}

impl<S: Storage + Clone + 'static, L: LlmClient + 'static, T: ToolExecutor + 'static>
    ConversationRuntime<S, L, T>
{
    pub(crate) fn with_cancellation_input_receiver(
        mut self,
        receiver: mpsc::Receiver<CancellationInput>,
    ) -> Self {
        self.cancellation_input_rx = Some(receiver);
        self
    }

    pub(super) fn retain_cancellation_input(&mut self, input: CancellationInput) {
        debug_assert!(!self.has_pending_cancellation());
        if self.stale_owner_stop(input.cause()) {
            let (_, receipt) = input.into_parts();
            if let CancellationReceipt::Acknowledged {
                acknowledgement, ..
            } = receipt
            {
                let _ = acknowledgement.send(Ok(AcknowledgedEventOutcome::StopOccurrenceRetired));
            }
            return;
        }
        let retained = self.cancellation_custody.take_closing().filter(|cutoff| {
            let current = self.foreground_dispatch.owns_batch_origin(&cutoff.origin);
            if !current {
                tracing::error!("retained cancellation resource origin was replaced");
            }
            current
        });
        let cutoff = retained.or_else(|| {
            let origin = self.foreground_dispatch.open_batch_origin()?;
            let at = phoenix_time::timer::Instant::now() + CANCELLATION_DEADLINE;
            self.cancel_ordinary_batch();
            Some(CancellationCutoff {
                origin,
                at,
                phase: CutoffPhase::Pending,
            })
        });
        self.cancellation_custody =
            CancellationCustody::Pending(ObservedCancellation { input, cutoff });
    }

    pub(super) fn service_cancellation_resource_cutoff(&mut self) {
        let Some(cutoff) = self.cancellation_custody.cutoff_mut() else {
            return;
        };
        if !matches!(cutoff.phase, CutoffPhase::Pending) {
            return;
        }
        if self.foreground_dispatch.owns_batch_origin(&cutoff.origin) {
            self.foreground_dispatch.force_retire_batch_resources();
        } else {
            tracing::error!("cancellation resource cutoff lost its exact batch origin");
        }
        cutoff.phase = CutoffPhase::Serviced;
    }

    pub(super) async fn await_commit_with_cancellation(
        &mut self,
        write: impl Future<Output = Result<(), String>> + Send,
    ) -> Result<(), String> {
        tokio::pin!(write);
        loop {
            let model_save = self.state.allows_user_cancel()
                && self
                    .required_settlement_authority
                    .as_ref()
                    .is_some_and(|scope| {
                        matches!(scope.boundary, super::RequiredSettlementBoundary::Model)
                    });
            let observe = (model_save || self.foreground_dispatch.has_open_batch_controls())
                && matches!(
                    self.cancellation_custody,
                    CancellationCustody::Idle | CancellationCustody::Closing(_)
                )
                && self.cancellation_input_rx.is_some();
            let cancellation_cutoff = self.cancellation_custody.pending_cutoff();
            let resource_deadline =
                cancellation_cutoff.or_else(|| self.foreground_dispatch.batch_deadline());
            tokio::select! {
                biased;
                input = async { self.cancellation_input_rx.as_mut().expect("open cancellation inbox").recv().await }, if observe => {
                    match input {
                        Some(input) => self.retain_cancellation_input(input),
                        None => self.cancellation_input_rx = None,
                    }
                }
                () = async {
                    phoenix_time::timer::sleep_until(resource_deadline.expect("owned resource deadline")).await;
                }, if resource_deadline.is_some() => {
                    if cancellation_cutoff.is_some() {
                        self.service_cancellation_resource_cutoff();
                    } else {
                        self.foreground_dispatch.retire_expired_wait_resources();
                    }
                }
                result = &mut write => return result,
            }
        }
    }

    fn retain_original_cancellation_cutoff(
        &mut self,
        cutoff: Option<phoenix_time::timer::Instant>,
    ) {
        if matches!(self.state, ConvState::CancellingTool { .. }) {
            if let Some(cutoff) = cutoff {
                self.deadline = Some(self.deadline.map_or(cutoff, |current| current.min(cutoff)));
            }
        }
    }

    pub(super) async fn settle_cancellation_input(&mut self) -> Option<RuntimeExitDisposition> {
        let ObservedCancellation { input, cutoff } = self
            .cancellation_custody
            .take_pending()
            .expect("retained cancellation receipt");
        let (event, receipt) = input.into_parts();
        self.cancellation_custody = CancellationCustody::Applying(cutoff);
        if self
            .cancellation_custody
            .pending_cutoff()
            .is_some_and(|cutoff| cutoff <= phoenix_time::timer::Instant::now())
        {
            self.service_cancellation_resource_cutoff();
        }
        let mut result = if self
            .fatal_local_authority_fence
            .fatal_authority_loss_is_latched()
        {
            Err("runtime processing closed after fatal local authority loss".into())
        } else if matches!(&receipt, CancellationReceipt::Acknowledged { .. }) {
            self.process_acknowledged_event(event).await
        } else {
            self.process_event(event)
                .await
                .map(|()| AcknowledgedEventOutcome::Settled)
        };
        let CancellationCustody::Applying(cutoff) = std::mem::take(&mut self.cancellation_custody)
        else {
            unreachable!("one semantic cancellation owns its custody")
        };
        let original_cutoff = cutoff.as_ref().map(|cutoff| cutoff.at);
        self.retain_original_cancellation_cutoff(original_cutoff);
        if original_cutoff.is_some_and(|cutoff| cutoff <= phoenix_time::timer::Instant::now())
            && matches!(self.state, ConvState::CancellingTool { .. })
            && !self
                .fatal_local_authority_fence
                .fatal_authority_loss_is_latched()
        {
            self.handle_cancelling_tool_timeout().await;
        }
        let fatal = self
            .fatal_local_authority_fence
            .fatal_authority_loss_is_latched()
            || self.local_terminal_authority == LocalTerminalAuthority::Fatal;
        if fatal && result.is_ok() {
            result = Err("runtime processing closed after fatal local authority loss".into());
        }
        if !fatal {
            if let Some(cutoff) =
                cutoff.filter(|cutoff| self.foreground_dispatch.owns_batch_origin(&cutoff.origin))
            {
                self.cancellation_custody = CancellationCustody::Closing(cutoff);
            }
        }
        let terminal = matches!(self.state.step_result(), StepResult::Terminal(_));
        if terminal && !fatal {
            self.emit_terminal_lifecycle_event();
        }
        let interrupted =
            self.creation_settlement_disposition == CreationSettlementDisposition::StaleAuthority;
        match receipt {
            CancellationReceipt::Addressed => {
                if let Err(error) = result {
                    tracing::error!(%error, "failed to settle addressed cancellation");
                }
            }
            CancellationReceipt::Acknowledged {
                acknowledgement,
                retirement,
            } => {
                let _ = acknowledgement.send(result);
                if interrupted && !fatal {
                    let _ = retirement.await;
                }
            }
        }
        if fatal {
            return Some(RuntimeExitDisposition::FatalLocalAuthorityLoss);
        }
        if interrupted {
            return Some(RuntimeExitDisposition::Interrupted);
        }
        terminal.then_some(RuntimeExitDisposition::Terminal)
    }

    pub(super) async fn settle_retained_model_stop(&mut self) -> Result<(), String> {
        if !matches!(
            self.cancellation_custody,
            CancellationCustody::Pending(ObservedCancellation { cutoff: None, .. })
        ) {
            return Ok(());
        }
        let observed = self
            .cancellation_custody
            .take_pending()
            .expect("retained Stop");
        if self.stale_owner_stop(observed.input.cause()) {
            refuse_during_exit(observed.input);
            return Ok(());
        }
        let (event, receipt) = observed.input.into_parts();
        self.cancellation_custody = CancellationCustody::Applying(None);
        let had_retry = self.terminal_transition_retry.is_some();
        let result =
            Box::pin(self.process_event_with_authority(
                event,
                super::TransitionAuthority::RequiredSettlement,
            ))
            .await;
        self.cancellation_custody = CancellationCustody::Idle;
        if let CancellationReceipt::Acknowledged {
            acknowledgement, ..
        } = receipt
        {
            let _ =
                acknowledgement.send(result.clone().map(|()| AcknowledgedEventOutcome::Settled));
        }
        match result {
            Err(error)
                if !had_retry
                    && self.terminal_transition_retry.is_some()
                    && self.registered_followup_owner_is_usable(
                        super::TransitionAuthority::OwnedCompletionFollowup,
                        &error,
                    ) =>
            {
                Ok(())
            }
            other => other,
        }
    }

    pub(super) fn cancellation_defers_dispatch(&mut self, effect: &Effect) -> Result<bool, String> {
        if !self.has_pending_cancellation() {
            return Ok(false);
        }
        if matches!(effect, Effect::ExecuteTool { .. }) {
            self.retain_unissued_round()?;
            return Ok(true);
        }
        Ok(matches!(
            effect,
            Effect::RequestLlm | Effect::RequestContinuation { .. }
        ))
    }

    pub(super) fn has_pending_cancellation(&self) -> bool {
        matches!(self.cancellation_custody, CancellationCustody::Pending(_))
    }
}
