use std::collections::HashMap;
use std::sync::Arc;

use phoenix_core::domain::close::{CloseAttemptId, CloseObligation, TranscriptConversationId};
use phoenix_core::domain::product_conversation::ProductConversationId;
use phoenix_db::native_close::{
    NativeCloseCapturedLossRetryAssessment, NativeCloseCommand, NativeCloseInitialResult,
    NativeCloseIntent, NativeCloseReceipt, NativeCloseRetryResult, NativeCloseRetrySourceAssessment,
    NativeCloseRunRef,
};
use phoenix_db::workflow::LocalAuthorityResult;
use tokio::sync::OwnedMutexGuard;

use super::close_retirement::GenericCloseIngressError;
use super::{CloseSettlementDelivery, RuntimeManager};
use crate::db::{Database, DbResult, GenericCloseAdmission};

pub(super) enum GenericCloseAuthorityAdmission {
    Settle(GenericCloseSettlementOwner),
    Observe(Box<CloseObligation>),
}

pub(super) struct GenericCloseSettlementOwner {
    settlement: crate::db::GenericCloseSettlement,
    deliveries: HashMap<u64, CloseSettlementDelivery>,
}

pub(super) struct ActiveGenericCloseSettlement {
    execution: CloseAttemptOwner,
    owner: GenericCloseSettlementOwner,
}

impl ActiveGenericCloseSettlement {
    pub(super) fn into_parts(self) -> (CloseAttemptOwner, GenericCloseSettlementOwner) {
        (self.execution, self.owner)
    }
}

impl GenericCloseSettlementOwner {
    pub(super) fn settlement_and_deliveries(
        &mut self,
    ) -> (
        &crate::db::GenericCloseSettlement,
        &mut HashMap<u64, CloseSettlementDelivery>,
    ) {
        (&self.settlement, &mut self.deliveries)
    }

    pub(super) fn activate(
        self,
        execution: CloseAttemptOwner,
    ) -> Result<ActiveGenericCloseSettlement, String> {
        execution.require_exact(self.settlement.obligation().attempt_id())?;
        Ok(ActiveGenericCloseSettlement {
            execution,
            owner: self,
        })
    }
}

pub(crate) struct CloseAttemptOwner {
    attempt: CloseAttemptId,
    lease: Arc<OwnedMutexGuard<()>>,
}

impl CloseAttemptOwner {
    pub(super) fn retain_lease(&self) -> Arc<OwnedMutexGuard<()>> {
        Arc::clone(&self.lease)
    }

    pub(super) fn attempt(&self) -> &CloseAttemptId {
        &self.attempt
    }

    pub(super) fn require_exact(&self, attempt: &CloseAttemptId) -> Result<(), String> {
        if attempt != self.attempt() {
            return Err("Close continuation is not owned by this attempt".into());
        }
        Ok(())
    }
}

pub(super) enum NativeAdmission<Observed> {
    Admitted {
        receipt: NativeCloseReceipt,
        worker: ExactCloseRunWorker,
    },
    Observed(Observed),
}

/// Exclusive attempt custody bound to a positively admitted native run.
pub(crate) struct ExactCloseRunWorker {
    lease: Arc<OwnedMutexGuard<()>>,
    run: NativeCloseRunRef,
}

impl CloseAttemptOwner {
    fn bind_native_admission<T>(
        &self,
        receipt: NativeCloseReceipt,
    ) -> LocalAuthorityResult<DbResult<NativeAdmission<T>>> {
        if self.require_exact(&receipt.admitted.attempt_id).is_err() {
            return LocalAuthorityResult::DurableFactUnclassified;
        }
        LocalAuthorityResult::DurableFactEstablished(Ok(NativeAdmission::Admitted {
            worker: ExactCloseRunWorker {
                lease: self.retain_lease(),
                run: receipt.admitted.clone(),
            },
            receipt,
        }))
    }

    pub(super) async fn admit_native_initial(
        &self,
        db: &Database,
        command: &NativeCloseCommand,
    ) -> LocalAuthorityResult<DbResult<NativeAdmission<NativeCloseInitialResult>>> {
        use LocalAuthorityResult::{DurableFactEstablished, DurableFactUnclassified};
        match db.apply_native_close_initial_for_attempt(command, self.attempt()).await {
            DurableFactEstablished(Ok(NativeCloseInitialResult::NewlyAdmitted(receipt))) => {
                self.bind_native_admission(receipt)
            }
            DurableFactEstablished(result) => {
                DurableFactEstablished(result.map(NativeAdmission::Observed))
            }
            DurableFactUnclassified => DurableFactUnclassified,
        }
    }

    fn require_retry_command(&self, command: &NativeCloseCommand) -> DbResult<()> {
        match command.intent() {
            NativeCloseIntent::ExplicitRetry { attempt_id, .. } => self
                .require_exact(attempt_id)
                .map_err(crate::db::DbError::CloseFoundationPrecondition),
            _ => Err(crate::db::DbError::CloseFoundationPrecondition(
                "Native Close Retry admission requires an explicit Retry command".into(),
            )),
        }
    }

    pub(super) async fn admit_native_retry(
        &self,
        db: &Database,
        assessment: &impl NativeCloseRetrySourceAssessment,
    ) -> LocalAuthorityResult<DbResult<NativeAdmission<NativeCloseRetryResult>>> {
        if let Err(error) = self.require_retry_command(assessment.command()) {
            return LocalAuthorityResult::DurableFactEstablished(Err(error));
        }
        self.classify_native_retry(db.apply_native_close_explicit_retry(assessment).await)
    }

    pub(super) async fn admit_native_captured_loss_retry(
        &self,
        db: &Database,
        assessment: &impl NativeCloseCapturedLossRetryAssessment,
    ) -> LocalAuthorityResult<DbResult<NativeAdmission<NativeCloseRetryResult>>> {
        if let Err(error) = self.require_retry_command(assessment.command()) {
            return LocalAuthorityResult::DurableFactEstablished(Err(error));
        }
        self.classify_native_retry(db.apply_native_close_captured_loss_retry(assessment).await)
    }

    fn classify_native_retry(
        &self,
        result: LocalAuthorityResult<DbResult<NativeCloseRetryResult>>,
    ) -> LocalAuthorityResult<DbResult<NativeAdmission<NativeCloseRetryResult>>> {
        use LocalAuthorityResult::{DurableFactEstablished, DurableFactUnclassified};
        match result {
            DurableFactEstablished(Ok(NativeCloseRetryResult::NewlyAdmitted(receipt))) => {
                self.bind_native_admission(receipt)
            }
            DurableFactEstablished(result) => {
                DurableFactEstablished(result.map(NativeAdmission::Observed))
            }
            DurableFactUnclassified => DurableFactUnclassified,
        }
    }
}

impl ExactCloseRunWorker {
    pub(super) fn admitted(&self) -> &NativeCloseRunRef {
        &self.run
    }

    pub(super) fn retain_lease(&self) -> Arc<OwnedMutexGuard<()>> {
        Arc::clone(&self.lease)
    }

    pub(super) fn owns(&self, receipt: &NativeCloseReceipt) -> bool {
        receipt.admitted == self.run
    }

    pub(super) fn start_retained_native_effect<T>(
        &self,
        receipt: &NativeCloseReceipt,
        start: impl FnOnce(Arc<OwnedMutexGuard<()>>) -> T,
    ) -> Result<T, String> {
        self.start_native_effect(receipt, || start(self.retain_lease()))
    }

    pub(super) fn start_native_effect<T>(
        &self,
        receipt: &NativeCloseReceipt,
        start: impl FnOnce() -> T,
    ) -> Result<T, String> {
        if !self.owns(receipt) {
            return Err("Native Close effect is not owned by this exact run".into());
        }
        Ok(start())
    }
}

impl RuntimeManager {
    async fn apply_generic_close_settlement(
        &self,
        settlement: &crate::db::GenericCloseSettlement,
        deliveries: &mut HashMap<u64, CloseSettlementDelivery>,
    ) -> Result<crate::db::GenericCloseSettlementAdvance, super::GenericCloseApplyError> {
        use crate::db::GenericCloseSettlementAdvance;

        use phoenix_db::workflow::LocalAuthorityResult::{
            DurableFactEstablished, DurableFactUnclassified,
        };
        match self.db.cancel_generic_close_provisioning(settlement).await {
            DurableFactEstablished(Ok(true)) => {}
            DurableFactEstablished(Ok(false)) => {
                return Ok(GenericCloseSettlementAdvance::NoTransition)
            }
            DurableFactEstablished(Err(error)) => return Err(error.to_string().into()),
            DurableFactUnclassified => {
                self.signal_fatal_local_authority("generic_close_provisioning_unclassified");
                return Err(super::GenericCloseApplyError::Unclassified);
            }
        }
        self.kick_creation_worker();
        if self
            .settle_close_direct_turn_targets(settlement, deliveries)
            .await?
            == super::CloseTurnDispatchPass::NoTransition
        {
            return Ok(GenericCloseSettlementAdvance::NoTransition);
        }
        match self
            .db
            .finish_generic_close_settlement_classified(settlement)
            .await
        {
            phoenix_db::workflow::LocalAuthorityResult::DurableFactEstablished(result) => {
                result.map_err(|error| super::GenericCloseApplyError::Definite(error.to_string()))
            }
            phoenix_db::workflow::LocalAuthorityResult::DurableFactUnclassified => {
                self.signal_fatal_local_authority("generic_close_settlement_unclassified");
                Err(super::GenericCloseApplyError::Unclassified)
            }
        }
    }

    pub(super) async fn settle_close_obligation(
        self: &Arc<Self>,
        active: ActiveGenericCloseSettlement,
    ) -> Result<bool, String> {
        let (execution, mut owner) = active.into_parts();
        let (settlement, deliveries) = owner.settlement_and_deliveries();
        match self
            .apply_generic_close_settlement(settlement, deliveries)
            .await
        {
            Ok(crate::db::GenericCloseSettlementAdvance::Inspect(inspection)) => {
                self.continue_settled_generic_close(&execution, inspection)
                    .await?;
                Ok(true)
            }
            Ok(crate::db::GenericCloseSettlementAdvance::Interrupted(run)) => {
                self.classify_generic_close_interruption(&run).await?;
                Ok(true)
            }
            Ok(crate::db::GenericCloseSettlementAdvance::Cancelled) => Ok(true),
            Ok(crate::db::GenericCloseSettlementAdvance::NoTransition) => Ok(false),
            Ok(crate::db::GenericCloseSettlementAdvance::WaitingForQuiescence) => {
                let attempt = settlement.obligation().attempt_id().clone();
                self.waiting_generic_close_owners
                    .lock()
                    .await
                    .insert(attempt.clone(), owner);
                self.schedule_generic_close_recheck(attempt);
                Ok(false)
            }
            Err(super::GenericCloseApplyError::Unclassified) => {
                Err("Close could not classify the captured turn cancellation commit".to_string())
            }
            Err(super::GenericCloseApplyError::Definite(error)) => {
                use crate::db::GenericCloseSettlementFailure::{Classified, NoTransition};
                use phoenix_core::domain::close::CloseRunStatus::{Completed, Running, Stopped};

                match self
                    .db
                    .fail_generic_close_settlement(settlement, &error)
                    .await
                {
                    Ok(Classified) => {
                        self.kick_direct_turn_worker();
                        Err(error)
                    }
                    Ok(NoTransition(Stopped | Completed)) => Err(error),
                    Ok(NoTransition(Running)) => {
                        // The failed handoff did not deliver an inspection witness to this owner.
                        self.signal_fatal_local_authority("generic_close_settlement_unclassified");
                        Err(format!(
                            "{error}; Close run is still running outside settlement"
                        ))
                    }
                    Err(storage_error) => {
                        self.signal_fatal_local_authority("generic_close_settlement_unclassified");
                        Err(format!("{error}; Close settlement failure could not be recorded: {storage_error}"))
                    }
                }
            }
        }
    }

    pub(super) async fn acquire_close_attempt(&self, attempt: CloseAttemptId) -> CloseAttemptOwner {
        let lease = self.close_retirement_execution.lock(attempt.as_str()).await;
        CloseAttemptOwner {
            attempt,
            lease: Arc::new(lease),
        }
    }

    pub(super) async fn reserve_native_initial_attempt(&self) -> Option<CloseAttemptOwner> {
        let attempt =
            CloseAttemptId::parse(uuid::Uuid::new_v4().to_string()).expect("UUID is an attempt ID");
        let lease = self
            .close_retirement_execution
            .try_lock(attempt.as_str())
            .await?;
        Some(CloseAttemptOwner {
            attempt,
            lease: Arc::new(lease),
        })
    }

    pub(super) async fn admit_generic_close(
        &self,
        owner: &CloseAttemptOwner,
        target: &ProductConversationId,
        latest: &TranscriptConversationId,
        stop_guard: Option<OwnedMutexGuard<()>>,
    ) -> Result<GenericCloseAuthorityAdmission, GenericCloseIngressError> {
        let result = if let Some(stop_guard) = stop_guard {
            let result = self
                .db()
                .confirm_generic_close_stop_work_classified(target, latest, owner.attempt())
                .await;
            let settlement = match result {
                LocalAuthorityResult::DurableFactEstablished(result) => {
                    result.map_err(GenericCloseIngressError::Admission)?
                }
                LocalAuthorityResult::DurableFactUnclassified => {
                    self.signal_fatal_local_authority(
                        "generic_close_stop_confirmation_unclassified",
                    );
                    return Err(
                        "generic Close stop-work transaction release is unclassified"
                            .to_string()
                            .into(),
                    );
                }
            };
            drop(stop_guard);
            GenericCloseAdmission::InsertedSettling(settlement)
        } else {
            match self
                .db()
                .begin_generic_close_settlement_classified(target, latest, owner.attempt())
                .await
            {
                LocalAuthorityResult::DurableFactEstablished(result) => {
                    result.map_err(GenericCloseIngressError::Admission)?
                }
                LocalAuthorityResult::DurableFactUnclassified => {
                    self.signal_fatal_local_authority(
                        "generic_close_initial_admission_unclassified",
                    );
                    return Err(
                        "generic Close Initial admission transaction release is unclassified"
                            .to_string()
                            .into(),
                    );
                }
            }
        };
        match result {
            GenericCloseAdmission::InsertedSettling(settlement) => {
                if let Err(error) = owner.require_exact(settlement.obligation().attempt_id()) {
                    self.signal_fatal_local_authority("generic_close_admission_owner_mismatch");
                    return Err(error.into());
                }
                Ok(GenericCloseAuthorityAdmission::Settle(
                    GenericCloseSettlementOwner {
                        settlement,
                        deliveries: HashMap::default(),
                    },
                ))
            }
            GenericCloseAdmission::InsertedAwaitingStopWork(obligation)
            | GenericCloseAdmission::Existing(obligation) => Ok(
                GenericCloseAuthorityAdmission::Observe(Box::new(obligation)),
            ),
        }
    }

    pub(crate) async fn recover_interrupted_close_runs(
        &self,
        after_commit: impl FnMut(),
    ) -> Result<usize, Box<dyn std::error::Error>> {
        self.restore_close_admission_fences()
            .await
            .map_err(std::io::Error::other)?;
        // Startup classifies interrupted owners; it does not create a continuation.
        observe_running_close_runs(self.db(), after_commit).await
    }
}

pub(crate) async fn observe_running_close_runs(
    db: &Database,
    mut after_commit: impl FnMut(),
) -> Result<usize, Box<dyn std::error::Error>> {
    let running = db.list_running_close_runs().await?;
    let mut classified = 0;
    for run in running {
        db.classify_interrupted_close_run(&run).await?;
        classified += 1;
        after_commit();
    }
    Ok(classified)
}
