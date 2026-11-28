//! Source-owned explicit retry admission followed by execution of only a new successor.

use super::native_close::{ArmedNativeAdmission, NativeAdmissionCustody};
#[cfg(test)]
use super::RuntimeSettlementAuthority;
use super::{CancellationToken, ConversationRuntime, LlmClient, Storage, ToolExecutor};
use crate::runtime::native_close_application::{
    retry_command_from_executing_source, NativeCloseApplicationError,
};
use phoenix_core::domain::close::CloseRunRef;
#[cfg(test)]
use phoenix_core::domain::close::{CloseAttemptId, CloseRunOrdinal};
#[cfg(test)]
use phoenix_core::domain::db_schema::SourceToolCall;
#[cfg(test)]
use phoenix_core::domain::product_conversation::ProductConversationId;
use phoenix_db::native_close::{
    NativeCloseCommand, NativeCloseIntent, NativeCloseRetryOriginKind, NativeCloseRetryResult,
    NativeCloseRetrySourceAssessment,
};
use phoenix_db::workflow::LocalAuthorityResult;
use phoenix_db::{
    AdmitCloseSafeRetryRequest, CloseRetryRequestedBy, StoppedCloseOriginalRetirementProof,
};
use std::sync::Arc;

#[derive(Debug)]
pub(crate) enum NativeRetryExecutionError {
    ResourceFailure(String),
    TerminalizedFailure(String),
    Unclassified,
}

mod admitted;
#[cfg(test)]
pub(crate) mod test_hooks;
pub(super) use admitted::AdmittedRetryCursor;

pub(super) struct NativeCloseRetryAssessment {
    command: NativeCloseCommand,
    original: crate::runtime::close_retirement::NativeCloseRetryAssessment,
    request: AdmitCloseSafeRetryRequest,
}

pub(super) enum NativeCloseRetryOriginAssessment {
    Anchored(Box<NativeCloseRetryAssessment>),
    CapturedLoss(
        Box<crate::runtime::close_retirement::captured_loss_retry::CapturedLossRetryAssessment>,
    ),
}

pub(super) struct NativeCloseRetryContinuation {
    command: NativeCloseCommand,
    request: crate::runtime::native_close_application::NativeCloseRetryRequest,
    worker: tokio::task::JoinHandle<
        Result<NativeCloseRetryOriginAssessment, NativeCloseApplicationError>,
    >,
}

impl NativeCloseRetryContinuation {
    pub(super) async fn ready(
        &mut self,
    ) -> Result<NativeCloseRetryOriginAssessment, NativeCloseApplicationError> {
        match (&mut self.worker).await {
            Ok(result) => result,
            Err(error) => {
                tracing::warn!(%error, "native Close retry assessment worker failed");
                Err(NativeCloseApplicationError::Storage)
            }
        }
    }

    pub(super) async fn join_before_exit(mut self) {
        // Do not abort: assessment may itself be awaiting blocking read-only probes.
        let _ = self.ready().await;
        let _ = self
            .request
            .response
            .send(Err(NativeCloseApplicationError::SourceRefused));
    }
}

impl NativeCloseRetrySourceAssessment for NativeCloseRetryAssessment {
    fn command(&self) -> &NativeCloseCommand {
        &self.command
    }

    fn original_proof(&self) -> &StoppedCloseOriginalRetirementProof {
        &self.original.original
    }

    fn request(&self) -> &AdmitCloseSafeRetryRequest {
        &self.request
    }
}

impl<S, L, T> ConversationRuntime<S, L, T>
where
    S: Storage + Clone + 'static,
    L: LlmClient + 'static,
    T: ToolExecutor + 'static,
{
    pub(super) async fn begin_native_close_retry(
        &mut self,
        request: crate::runtime::native_close_application::NativeCloseRetryRequest,
    ) -> Option<NativeCloseRetryContinuation> {
        let command = (|| {
            if !self.context.is_coordinator
                || self.context.is_sub_agent
                || self
                    .fatal_external_effect_cancellation
                    .as_ref()
                    .is_some_and(CancellationToken::is_cancelled)
            {
                return Err(NativeCloseApplicationError::SourceRefused);
            }
            self.check_native_close_backend(request.backend.db())?;
            retry_command_from_executing_source(
                &self.state,
                &self.context.conversation_id,
                &request.source,
                request.target.clone(),
                request.attempt_id.clone(),
                request.failed_run_ordinal,
            )
            .map_err(|_| NativeCloseApplicationError::SourceRefused)
        })();
        let command = match command {
            Ok(command) => command,
            Err(error) => {
                let _ = request.response.send(Err(error));
                return None;
            }
        };
        match request
            .backend
            .db()
            .read_native_close_explicit_retry_receipt(&command)
            .await
        {
            Ok(Some(admitted)) => {
                let _ = request.response.send(Ok(NativeCloseRetryResult::Replay(
                    phoenix_db::native_close::NativeCloseReceipt {
                        request_id: command.request_id(),
                        admitted,
                    },
                )));
                return None;
            }
            Ok(None) => {}
            Err(error) => {
                tracing::warn!(%error, "native Close retry receipt lookup failed");
                let _ = request
                    .response
                    .send(Err(NativeCloseApplicationError::Storage));
                return None;
            }
        }
        let backend = Arc::clone(&request.backend);
        let exact_command = command.clone();
        let runtime = tokio::runtime::Handle::current();
        #[cfg(test)]
        let hooks = test_hooks::Hooks::current();
        let worker = tokio::task::spawn_blocking(move || {
            runtime.block_on(async {
                let assessment = assess_retry_origin(&backend, &exact_command).await;
                #[cfg(test)]
                if matches!(
                    &assessment,
                    Ok(NativeCloseRetryOriginAssessment::CapturedLoss(_))
                ) {
                    test_hooks::checkpoint(
                        hooks.as_ref(),
                        test_hooks::Point::CapturedLossAssessmentReady,
                    )
                    .await;
                }
                assessment
            })
        });
        Some(NativeCloseRetryContinuation {
            command,
            request,
            worker,
        })
    }

    #[allow(clippy::too_many_lines)]
    pub(super) async fn finish_native_close_retry(
        &mut self,
        continuation: NativeCloseRetryContinuation,
        assessment: Result<NativeCloseRetryOriginAssessment, NativeCloseApplicationError>,
    ) -> (bool, Option<AdmittedRetryCursor>) {
        if !super::native_close::source_entry::source_matches(&self.state, &continuation.command) {
            let _ = continuation
                .request
                .response
                .send(Err(NativeCloseApplicationError::SourceRefused));
            return (false, None);
        }
        let assessment = match assessment {
            Ok(assessment) => assessment,
            Err(error) => {
                let _ = continuation.request.response.send(Err(error));
                return (false, None);
            }
        };
        let NativeCloseRetryContinuation {
            command, request, ..
        } = continuation;
        let crate::runtime::native_close_application::NativeCloseRetryRequest {
            backend,
            admitted,
            target_gate,
            attempt_gate,
            response,
            ..
        } = request;
        // Admission is still source-actor owned and follows queued Stop events.
        let custody = ArmedNativeAdmission::new(
            NativeAdmissionCustody {
                admitted,
                attempt_owner: attempt_gate,
                target_gate,
                response: Some(response),
            },
            "native_close_retry_admission_unclassified",
        );
        let admission = match &assessment {
            NativeCloseRetryOriginAssessment::Anchored(assessment) => {
                backend
                    .db()
                    .apply_native_close_explicit_retry(assessment.as_ref())
                    .await
            }
            NativeCloseRetryOriginAssessment::CapturedLoss(assessment) => {
                backend
                    .db()
                    .apply_native_close_captured_loss_retry(assessment.as_ref())
                    .await
            }
        };
        match admission {
            LocalAuthorityResult::DurableFactUnclassified => (true, None),
            LocalAuthorityResult::DurableFactEstablished(Err(error)) => {
                tracing::warn!(%error, "native retry admission refused");
                let response = custody.classify().response;
                if let Some(response) = response {
                    let _ = response.send(Err(NativeCloseApplicationError::Storage));
                }
                (false, None)
            }
            LocalAuthorityResult::DurableFactEstablished(Ok(NativeCloseRetryResult::Replay(
                receipt,
            ))) => {
                let response = custody.classify().response;
                if let Some(response) = response {
                    let _ = response.send(Ok(NativeCloseRetryResult::Replay(receipt)));
                }
                (false, None)
            }
            LocalAuthorityResult::DurableFactEstablished(Ok(
                NativeCloseRetryResult::NewlyAdmitted(receipt),
            )) => {
                #[cfg(test)]
                if let Some(hooks) = test_hooks::Hooks::current() {
                    hooks
                        .checkpoint(test_hooks::Point::RetryAdmissionCommittedBeforeTransfer)
                        .await;
                }
                if custody
                    .attempt_owner()
                    .require_exact(&receipt.admitted.attempt_id)
                    .is_err()
                {
                    backend.signal_fatal_local_authority(
                        "native_close_retry_admission_owner_mismatch",
                    );
                    return (true, None);
                }
                let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(60);
                let mut controller = super::native_close::source_entry::SourceEntryController::new(
                    command.clone(),
                    deadline,
                );
                let _ = controller.revalidate(&self.state, &command);
                let worker = controller.worker();
                self.native_close_source_entry = Some(controller);
                let NativeAdmissionCustody {
                    admitted,
                    attempt_owner,
                    target_gate,
                    response,
                } = custody.classify();
                (
                    false,
                    Some(AdmittedRetryCursor::new(
                        command,
                        receipt,
                        backend,
                        admitted,
                        target_gate,
                        attempt_owner,
                        response.expect("armed Retry admission owns its reply"),
                        worker,
                        deadline.into_std(),
                    )),
                )
            }
        }
    }

    #[cfg(test)]
    pub(super) async fn handle_native_close_retry(
        &mut self,
        request: crate::runtime::native_close_application::NativeCloseRetryRequest,
    ) -> bool {
        self.handle_native_close_retry_prepared(request, None).await
    }

    #[cfg(test)]
    async fn handle_native_close_retry_prepared(
        &mut self,
        request: crate::runtime::native_close_application::NativeCloseRetryRequest,
        prepared: Option<(NativeCloseCommand, NativeCloseRetryOriginAssessment)>,
    ) -> bool {
        let crate::runtime::native_close_application::NativeCloseRetryRequest {
            source,
            target,
            attempt_id,
            failed_run_ordinal,
            backend,
            admitted,
            target_gate,
            attempt_gate,
            response,
        } = request;
        let result = self
            .execute_native_close_retry(
                source,
                target,
                attempt_id,
                failed_run_ordinal,
                backend,
                admitted,
                target_gate,
                attempt_gate,
                prepared,
            )
            .await;
        let fatal = matches!(result, Err(NativeCloseApplicationError::FatalAuthority));
        let _ = response.send(result);
        fatal
    }
}

impl<S, L, T> ConversationRuntime<S, L, T>
where
    S: Storage + Clone + 'static,
    L: LlmClient + 'static,
    T: ToolExecutor + 'static,
{
    /// Runs the retry solely in the acknowledged source actor; gate ownership
    /// transferred with the request is retained through durable classification.
    #[cfg(test)]
    #[allow(clippy::too_many_arguments, clippy::too_many_lines)]
    async fn execute_native_close_retry(
        &mut self,
        source: SourceToolCall,
        target: ProductConversationId,
        attempt_id: CloseAttemptId,
        failed_run_ordinal: CloseRunOrdinal,
        backend: Arc<crate::runtime::RuntimeManager>,
        admitted: crate::runtime::AdmittedOperation,
        _target_gate: tokio::sync::OwnedMutexGuard<()>,
        _attempt_gate: crate::runtime::close_authority::CloseAttemptOwner,
        prepared: Option<(NativeCloseCommand, NativeCloseRetryOriginAssessment)>,
    ) -> Result<NativeCloseRetryResult, NativeCloseApplicationError> {
        if !self.context.is_coordinator
            || self.context.is_sub_agent
            || self
                .fatal_external_effect_cancellation
                .as_ref()
                .is_some_and(CancellationToken::is_cancelled)
        {
            return Err(NativeCloseApplicationError::SourceRefused);
        }
        self.check_native_close_backend(backend.db())?;
        let command = retry_command_from_executing_source(
            &self.state,
            &self.context.conversation_id,
            &source,
            target,
            attempt_id,
            failed_run_ordinal,
        )
        .map_err(|_| NativeCloseApplicationError::SourceRefused)?;

        // Recheck receipts after assessment; the actor may have serviced events.
        if let Some(admitted_run) = backend
            .db()
            .read_native_close_explicit_retry_receipt(&command)
            .await
            .map_err(|error| {
                tracing::warn!(%error, "native Close retry receipt lookup failed");
                #[cfg(test)]
                eprintln!("native Close retry receipt lookup failed: {error}");
                NativeCloseApplicationError::Storage
            })?
        {
            return Ok(NativeCloseRetryResult::Replay(
                phoenix_db::native_close::NativeCloseReceipt {
                    request_id: command.request_id(),
                    admitted: admitted_run,
                },
            ));
        }

        let assessment = match prepared {
            Some((exact_command, assessment)) if exact_command == command => assessment,
            Some(_) => return Err(NativeCloseApplicationError::SourceRefused),
            None => assess_retry_origin(&backend, &command).await?,
        };
        if self
            .fatal_external_effect_cancellation
            .as_ref()
            .is_some_and(CancellationToken::is_cancelled)
        {
            return Err(NativeCloseApplicationError::SourceRefused);
        }

        let mut authority = RuntimeSettlementAuthority {
            owner: Some(admitted),
            abandoned_reason: "native Close retry admission or execution owner disappeared",
        };
        let admission = match &assessment {
            NativeCloseRetryOriginAssessment::Anchored(assessment) => {
                backend
                    .db()
                    .apply_native_close_explicit_retry(assessment.as_ref())
                    .await
            }
            NativeCloseRetryOriginAssessment::CapturedLoss(assessment) => {
                backend
                    .db()
                    .apply_native_close_captured_loss_retry(assessment.as_ref())
                    .await
            }
        };
        match admission {
            LocalAuthorityResult::DurableFactUnclassified => {
                Err(NativeCloseApplicationError::FatalAuthority)
            }
            LocalAuthorityResult::DurableFactEstablished(Err(error)) => {
                tracing::warn!(%error, "native Close retry admission failed");
                #[cfg(test)]
                eprintln!("native Close retry admission failed: {error}");
                authority.owner = None;
                Err(NativeCloseApplicationError::Storage)
            }
            LocalAuthorityResult::DurableFactEstablished(Ok(NativeCloseRetryResult::Replay(
                receipt,
            ))) => {
                authority.owner = None;
                Ok(NativeCloseRetryResult::Replay(receipt))
            }
            LocalAuthorityResult::DurableFactEstablished(Ok(
                NativeCloseRetryResult::NewlyAdmitted(receipt),
            )) => {
                match backend
                    .execute_native_close_retry(&command, &receipt.admitted)
                    .await
                {
                    LocalAuthorityResult::DurableFactEstablished(Ok(())) => {
                        authority.owner = None;
                        Ok(NativeCloseRetryResult::NewlyAdmitted(receipt))
                    }
                    LocalAuthorityResult::DurableFactEstablished(Err(_)) => {
                        authority.owner = None;
                        Err(NativeCloseApplicationError::Storage)
                    }
                    LocalAuthorityResult::DurableFactUnclassified => {
                        Err(NativeCloseApplicationError::FatalAuthority)
                    }
                }
            }
        }
    }
}

async fn assess_retry_origin(
    backend: &crate::runtime::RuntimeManager,
    command: &NativeCloseCommand,
) -> Result<NativeCloseRetryOriginAssessment, NativeCloseApplicationError> {
    let NativeCloseIntent::ExplicitRetry {
        attempt_id,
        failed_run_ordinal,
        target,
    } = command.intent()
    else {
        return Err(NativeCloseApplicationError::SourceRefused);
    };
    let failed_run = CloseRunRef {
        attempt_id: attempt_id.clone(),
        ordinal: *failed_run_ordinal,
    };
    let origin = backend
        .db()
        .read_native_close_retry_origin_kind(target, &failed_run)
        .await
        .map_err(|error| {
            tracing::warn!(%error, "native Close retry origin lookup failed");
            NativeCloseApplicationError::Storage
        })?;
    let assessment = match origin {
        NativeCloseRetryOriginKind::CapturedLoss => NativeCloseRetryOriginAssessment::CapturedLoss(
            Box::new(
                backend
                    .assess_native_close_captured_loss_retry(command)
                    .await
                    .map_err(|error| {
                        tracing::warn!(%error, "native Close captured-loss retry assessment failed");
                        map_retry_assessment_error(error)
                    })?,
            ),
        ),
        NativeCloseRetryOriginKind::Anchored => {
            let original = backend
                .assess_native_close_retry(&failed_run)
                .await
                .map_err(|error| {
                    tracing::warn!(%error, "native Close retry assessment failed");
                    map_retry_assessment_error(error)
                })?;
            let request = AdmitCloseSafeRetryRequest {
                failed_run,
                requested_by: CloseRetryRequestedBy::User,
                observed_at_us: chrono::Utc::now().timestamp_micros(),
                precondition_resolution:
                    "explicit retry source and current retirement state revalidated".into(),
                safety_evidence: original.safety_evidence.clone(),
                remaining_effects: original.remaining_effects.clone(),
            };
            NativeCloseRetryOriginAssessment::Anchored(Box::new(NativeCloseRetryAssessment {
                command: command.clone(),
                original,
                request,
            }))
        }
    };
    Ok(assessment)
}

fn map_retry_assessment_error(
    error: crate::runtime::close_retirement::RetryAssessmentError,
) -> NativeCloseApplicationError {
    match error {
        crate::runtime::close_retirement::RetryAssessmentError::WriterInspectionGap(gap) => {
            NativeCloseApplicationError::RetryInspectionBlocked(gap)
        }
        crate::runtime::close_retirement::RetryAssessmentError::Other(_) => {
            NativeCloseApplicationError::Storage
        }
    }
}

#[cfg(test)]
mod retry_assessment_error_tests {
    use super::*;
    use crate::db::{CloseWriterDetector, CloseWriterGap};
    use crate::runtime::close_retirement::{RetryAssessmentError, WriterInspectionGap};

    #[test]
    fn only_typed_inspection_gaps_are_exposed_as_inspection_blocked() {
        let unrelated =
            RetryAssessmentError::Other("unavailable gap while inspecting writer".to_owned());
        assert_eq!(
            map_retry_assessment_error(unrelated),
            NativeCloseApplicationError::Storage
        );

        for pid in [None, Some(42)] {
            let error = RetryAssessmentError::WriterInspectionGap(WriterInspectionGap {
                path: std::path::PathBuf::from("/captured/worktree"),
                detector: CloseWriterDetector::LinuxDescriptor,
                reason: CloseWriterGap::Unavailable,
                pid,
            });
            let NativeCloseApplicationError::RetryInspectionBlocked(gap) =
                map_retry_assessment_error(error)
            else {
                panic!("typed inspection gap was not preserved");
            };
            assert_eq!(gap.pid, pid);
        }
    }
}
