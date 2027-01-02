#[cfg(test)]
mod managed_file_effect_tests;

use super::WorkflowRepository;
use crate::sqlite_telemetry::{SqliteOperation, SqlitePhase};
use crate::{require_product_conversation_admission_tx, DbError, DbResult};
use chrono::{DateTime, Utc};
use phoenix_core::domain::db_schema::{
    ConvState, FileAttachment, ImageData, Message, MessageContent,
};
use phoenix_core::domain::sm_event::{
    DirectTurnAttemptAuthority, PreparedDirectTurnPayload, SubmittedDirectTurnFileAttachment,
    SubmittedDirectTurnIdentity,
};
use phoenix_workflow::{
    direct_turn_profile, AcceptedDisposition, AttemptId, AttemptStatus, AuthorityOutcome,
    CanonicalMessageId, ClaimOutcome, ClientTurnKey, ConversationAuthority, DeliveryId,
    DurableTurn, EffectId, EffectRole, EffectStatus, ExecutionCapability, Generation, LeaseExpiry,
    Materialization, PreparedTurn, ProcessIncarnation, ReceiptId, Timestamp, TurnAuthorityId,
    TurnCommand, TurnConflict, TurnLifecycle, TurnOutcome, TurnStep, TurnTerminal, Version,
    WorkflowId, WorkflowStatus,
};
use sqlx::{Connection, Row};

use super::{
    CommitTransitionPlanCas, CreateWorkflowWithExternalAcceptance, DeliveryResolutionDecision,
    DeliveryResolutionPlan, LocalAttemptAuthority, LocalCodec, LocalEffectDecl,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TransactionCut {
    None,
    BeforeCommit,
    AfterCommit,
}

const DIRECT_TURN_ACCEPTED_TRANSITION_ID: u64 = 1;
const DIRECT_TURN_MATERIALIZED_TRANSITION_ID: u64 = 2;
const DIRECT_TURN_TERMINAL_TRANSITION_ID: u64 = 3;
const DIRECT_TURN_REARMED_TRANSITION_ID: u64 = 4;
const DIRECT_TURN_EFFECT_ID: u64 = 1;

enum TurnAdmission<'a> {
    Ordinary,
    PrivateProject(&'a PrivateProjectFollowup),
    Federated(&'a crate::FederationSendAuthority),
    EmberLiveness {
        candidate: &'a crate::ember_liveness::LivenessCandidate,
        now: phoenix_core::domain::reminder::ReminderTimestampUs,
        remote_enabled: bool,
    },
}

/// A physically verified, delivered private Project member. Constructed by the
/// repository; the runtime must also retain and validate the matching idle handle.
#[derive(Debug, Clone)]
pub struct PrivateProjectFollowup {
    request_id: String,
    conversation_id: String,
    workspace: String,
    policy: ProjectFollowupPolicy,
    message_id: String,
}

#[derive(Debug, Clone, Copy)]
enum ProjectFollowupPolicy {
    Managed,
    Supplied,
}

impl ProjectFollowupPolicy {
    fn as_str(self) -> &'static str {
        match self {
            Self::Managed => "managed",
            Self::Supplied => "direct",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AcceptAuthoritativeTurn {
    pub client_key: ClientTurnKey,
    pub prepared: PreparedTurn,
    pub disposition: AcceptedDisposition,
    pub accepted_at: phoenix_workflow::Timestamp,
}

impl AcceptAuthoritativeTurn {
    #[must_use]
    pub fn conversation(&self) -> &ConversationAuthority {
        self.prepared.target()
    }
}

fn classify_managed_admission(result: DbResult<bool>) -> super::LocalAuthorityResult<bool> {
    match result {
        Ok(admitted) => super::LocalAuthorityResult::DurableFactEstablished(admitted),
        Err(error) => {
            tracing::error!(%error, "managed file effect admission unclassified");
            super::LocalAuthorityResult::DurableFactUnclassified
        }
    }
}

fn classify_managed_settlement(result: DbResult<bool>) -> super::LocalAuthorityResult<()> {
    match result {
        Ok(true) => super::LocalAuthorityResult::DurableFactEstablished(()),
        Ok(false) => {
            tracing::error!("managed file effect settlement matched no admitted row");
            super::LocalAuthorityResult::DurableFactUnclassified
        }
        Err(error) => {
            tracing::error!(%error, "managed file effect settlement unclassified");
            super::LocalAuthorityResult::DurableFactUnclassified
        }
    }
}

#[derive(Debug, Clone)]
pub struct ManagedEditAdmission<'a> {
    pub effect: ManagedFileEffectAdmission<'a>,
    pub custody_workspace: &'a str,
    pub custody_workspace_identity: &'a str,
    pub expected_sha256: &'a str,
    pub expected_length: u64,
}

#[derive(Debug, Clone, Copy)]
pub enum ManagedEditOutcome<'a> {
    Refused(&'a str),
    Exchanged,
    Conflict(&'a str),
    Uncertain(&'a str),
}

#[derive(Debug, Clone)]
pub struct ManagedFileEffectAdmission<'a> {
    pub token: &'a str,
    pub request_id: &'a str,
    pub conversation_id: &'a str,
    pub turn_id: TurnAuthorityId,
    pub authority: &'a LocalAttemptAuthority,
    pub tool_use_id: &'a str,
    pub checkout_ordinal: i64,
    pub checkout_path: &'a str,
    pub checkout_identity: &'a str,
    pub leaf_name: &'a str,
    pub content_sha256: &'a str,
    pub content_length: u64,
}

#[derive(Debug, Clone, Copy)]
pub enum ManagedFileEffectOutcome<'a> {
    Created,
    Refused(&'a str),
    Uncertain(&'a str),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClaimAuthoritativeTurnInput {
    pub turn_id: TurnAuthorityId,
    pub workflow_id: WorkflowId,
    pub process_incarnation: ProcessIncarnation,
    pub now: Timestamp,
    pub lease_until: LeaseExpiry,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClaimAuthoritativeTurnResult {
    pub outcome: ClaimOutcome,
    pub authority: Option<super::LocalAttemptAuthority>,
    pub attempt: Option<super::LocalAttemptRecord>,
    pub canonical_turn: Option<DurableTurn>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClaimAuthoritativeTurnEstablishment {
    Established(Box<ClaimAuthoritativeTurnResult>),
    KnownNotCommitted(String),
    Unclassifiable(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReleaseAuthoritativeTurnInput {
    pub authority: super::LocalAttemptAuthority,
    pub now: Timestamp,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RearmAuthoritativeTurnInput {
    pub turn_id: TurnAuthorityId,
    pub expected_generation: u64,
    pub rearmed_at: Timestamp,
}

#[derive(Debug, thiserror::Error)]
pub enum RearmAuthoritativeTurnError {
    #[error(transparent)]
    Database(#[from] DbError),
    #[error(transparent)]
    Sqlx(#[from] sqlx::Error),
    #[error("durable rearm outcome could not be classified: {0}")]
    DurableFactUnclassified(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RearmAuthoritativeTurnOutcome {
    Rearmed { turn: DurableTurn },
    ExactReplay { turn: DurableTurn },
    Rejected(TurnConflict),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DirectTurnDiscoveryCursor {
    pub turn_id: TurnAuthorityId,
    pub workflow_id: WorkflowId,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiscoverableAcceptedTurn {
    pub turn_id: TurnAuthorityId,
    pub workflow_id: WorkflowId,
    pub conversation: ConversationAuthority,
    pub prepared: PreparedTurn,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiscoverableAcceptedTurnPage {
    pub candidates: Vec<DiscoverableAcceptedTurn>,
    pub next_cursor: Option<DirectTurnDiscoveryCursor>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiscoverableTerminalObligation {
    pub turn_id: TurnAuthorityId,
    pub conversation: ConversationAuthority,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SubmittedIdentityChanged {
    pub turn: DurableTurn,
    pub stored: SubmittedDirectTurnIdentity,
}

#[derive(Debug, thiserror::Error)]
pub enum ScopedDirectTurnReplayError {
    #[error(transparent)]
    Db(#[from] DbError),
    #[error("submitted direct-turn identity changed for turn {turn_id:?}")]
    SubmittedIdentityChanged {
        turn_id: TurnAuthorityId,
        changed: Box<SubmittedIdentityChanged>,
    },
}

impl From<SubmittedIdentityChanged> for ScopedDirectTurnReplayError {
    fn from(changed: SubmittedIdentityChanged) -> Self {
        Self::SubmittedIdentityChanged {
            turn_id: changed.turn.id,
            changed: Box::new(changed),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ScopedDirectTurnReplayLookup {
    Missing,
    Exact {
        turn: DurableTurn,
        prepared: Box<PreparedDirectTurnPayload>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreflightDirectTurnMaterializationInput {
    pub turn_id: TurnAuthorityId,
    pub authority: super::LocalAttemptAuthority,
    pub prepared: PreparedDirectTurnPayload,
    pub now: Timestamp,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DirectTurnMaterializationEligibility {
    Fresh,
    ExactReplay,
    StaleAuthority,
}

#[derive(Debug, Clone, PartialEq)]
pub struct MaterializeAuthoritativeTurnInput {
    pub turn_id: TurnAuthorityId,
    pub authority: super::LocalAttemptAuthority,
    pub prepared: PreparedDirectTurnPayload,
    pub sequence_id: i64,
    pub created_at: Timestamp,
    pub accepted_state: ConvState,
    pub state_updated_at: DateTime<Utc>,
    pub now: Timestamp,
}

#[derive(Debug, Clone)]
pub struct AuthoritativeTurnMaterialization {
    pub message: Box<Message>,
    pub turn_id: TurnAuthorityId,
    pub generation: u64,
}

#[derive(Debug, Clone)]
pub enum MaterializeAuthoritativeTurnOutcome {
    Materialized(AuthoritativeTurnMaterialization),
    ExactReplay(AuthoritativeTurnMaterialization),
    ClassifiedCommitted(AuthoritativeTurnMaterialization),
    NotCommitted,
    StaleAuthority,
    CommandRejected(TurnConflict),
}

pub type MaterializeAuthoritativeTurnResult =
    super::LocalAuthorityResult<MaterializeAuthoritativeTurnOutcome>;

#[derive(Debug, Clone, PartialEq)]
pub struct PersistedConversationProjection {
    pub state: ConvState,
    pub state_updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CancelUnboundPrivateFollowupInput {
    pub turn_id: TurnAuthorityId,
    pub authority: super::LocalAttemptAuthority,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CancelUnboundPrivateFollowupOutcome {
    Cancelled,
    StaleAuthority,
    Materialized,
    Terminal,
    NotPrivate,
}

#[derive(Debug, Clone, PartialEq)]
pub struct TerminalizeAuthoritativeTurnInput {
    pub command: TurnCommand,
    pub projection: Option<PersistedConversationProjection>,
    pub provider_replay_settlement: phoenix_core::domain::provider_replay::ProviderReplaySettlement,
}

#[derive(Debug, Clone, PartialEq)]
pub struct DirectTurnTerminalObligationInput {
    pub turn_id: TurnAuthorityId,
    pub expected_generation: u64,
    pub terminal: TurnTerminal,
    pub projection: PersistedConversationProjection,
    pub response_message_id: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TerminalEvidenceProbe {
    Established { transcript_generation: Option<i64> },
    KnownNotCommitted,
    Incomplete,
    Retired,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TerminalProjectionProbe {
    Missing,
    Current,
    Superseded,
    StillOwed,
    Unclassifiable,
}

#[derive(Debug, Clone)]
pub enum TerminalEvidenceExpectation {
    ObligationOnly {
        conversation_id: String,
    },
    Messages(Vec<Message>),
    MessageMutation {
        conversation_id: String,
        message_id: String,
        content: MessageContent,
        display_data: serde_json::Value,
    },
}

impl TerminalEvidenceExpectation {
    #[must_use]
    pub fn conversation_id(&self) -> &str {
        expected_conversation_id(self)
    }

    #[must_use]
    pub fn is_message_mutation(&self) -> bool {
        matches!(self, Self::MessageMutation { .. })
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct DirectTurnTerminalObligation {
    pub turn_id: TurnAuthorityId,
    pub expected_generation: u64,
    pub terminal: TurnTerminal,
    pub projection: PersistedConversationProjection,
    pub response_message_id: Option<String>,
}

#[derive(Debug, Clone)]
pub struct AtomicContinuationSettlementInput {
    pub conversation_id: String,
    pub operation_id: String,
    pub message: Message,
    pub completed_state: ConvState,
    pub state_updated_at: DateTime<Utc>,
    pub command: TurnCommand,
}

fn authority_event(
    authority: &super::LocalAttemptAuthority,
    turn_id: TurnAuthorityId,
) -> DirectTurnAttemptAuthority {
    DirectTurnAttemptAuthority::new(
        authority.workflow_id.0,
        turn_id.0,
        authority.effect_id.0,
        authority.attempt_id.0,
        authority.declared_workflow_version.0,
        authority.generation.0,
        authority.process_incarnation.0,
    )
}

async fn require_private_project_followup_tx(
    connection: &mut sqlx::SqliteConnection,
    authority: &PrivateProjectFollowup,
    conversation_id: &str,
) -> DbResult<()> {
    let valid: i64 = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM conversations c
         JOIN work_scopes s ON s.id = c.work_scope_id
         JOIN valid_project_workspace_bindings b ON b.work_scope_id = s.id
         JOIN product_creation_jobs j ON j.request_id = b.request_id
         JOIN product_creation_projects p ON p.request_id = j.request_id
         JOIN steering_acceptance_receipts r ON r.conversation_id = c.id
          AND r.message_id = j.request_id AND r.request_fingerprint = 'product-create:' || j.request_id
         WHERE c.id = ?1 AND j.request_id = ?2 AND b.destination = ?3 AND s.cwd = ?3
          AND j.status = 'published' AND p.git_policy = ?4
          AND j.published_conversation_id = c.id AND c.archived = 0)"
    ).bind(conversation_id).bind(&authority.request_id).bind(&authority.workspace).bind(authority.policy.as_str())
        .fetch_one(connection).await?;
    if authority.conversation_id != conversation_id || valid == 0 {
        return Err(DbError::Serialization(
            "private Project follow-up binding is invalid".into(),
        ));
    }
    Ok(())
}

impl crate::Database {
    #[cfg(unix)]
    pub async fn prepare_private_project_followup(
        &self,
        conversation_id: &str,
        request_id: &str,
        message_id: &str,
    ) -> DbResult<PrivateProjectFollowup> {
        let policy: String = sqlx::query_scalar("SELECT p.git_policy FROM product_creation_projects p JOIN managed_project_members m ON m.request_id=p.request_id WHERE p.request_id=?1")
            .bind(request_id).fetch_one(&self.pool).await?;
        let (policy, workspace) = match policy.as_str() {
            "managed" => (
                ProjectFollowupPolicy::Managed,
                self.verify_published_managed_project_workspace(request_id)
                    .await?,
            ),
            "direct" => (
                ProjectFollowupPolicy::Supplied,
                self.verify_published_direct_project_workspace(request_id)
                    .await?,
            ),
            _ => return Err(DbError::Serialization("unsupported Project policy".into())),
        };
        self.prepare_verified_project_followup(
            conversation_id,
            request_id,
            message_id,
            policy,
            workspace,
        )
        .await
    }

    #[cfg(all(unix, feature = "test-support"))]
    pub async fn prepare_fixture_managed_project_followup(
        &self,
        conversation_id: &str,
        request_id: &str,
        message_id: &str,
    ) -> DbResult<PrivateProjectFollowup> {
        let workspace = self
            .verify_published_managed_project_workspace(request_id)
            .await?;
        self.prepare_verified_project_followup(
            conversation_id,
            request_id,
            message_id,
            ProjectFollowupPolicy::Managed,
            workspace,
        )
        .await
    }

    #[cfg(unix)]
    async fn prepare_verified_project_followup(
        &self,
        conversation_id: &str,
        request_id: &str,
        message_id: &str,
        policy: ProjectFollowupPolicy,
        workspace: String,
    ) -> DbResult<PrivateProjectFollowup> {
        let authority = PrivateProjectFollowup {
            request_id: request_id.to_owned(),
            conversation_id: conversation_id.to_owned(),
            workspace,
            policy,
            message_id: message_id.to_owned(),
        };
        let mut connection = self.pool.acquire().await?;
        require_private_project_followup_tx(&mut connection, &authority, conversation_id).await?;
        Ok(authority)
    }
}

async fn require_named_direct_input_tx(
    connection: &mut sqlx::SqliteConnection,
    input: &AcceptAuthoritativeTurn,
    payload: &PreparedDirectTurnPayload,
) -> DbResult<()> {
    use phoenix_core::domain::db_schema::InputOrigin;
    use phoenix_core::domain::sm_event::SubmittedDirectTurnExpansionPolicy;
    let submitted = &payload.submitted;
    let delivery = &payload.delivery;
    if !submitted.images.is_empty()
        || !submitted.files.is_empty()
        || submitted.skill_invocation.is_some()
        || !delivery.images.is_empty()
        || !delivery.files.is_empty()
        || delivery.skill_invocation.is_some()
        || delivery.text != submitted.text
        || input.disposition != AcceptedDisposition::Runtime
    {
        return Err(DbError::NamedCoordinatorInputRejected);
    }
    let qualified_id = qualify_direct_message_id(&input.conversation().0, &submitted.message_id);
    match (&submitted.origin, submitted.expansion_policy) {
        (InputOrigin::UserApi, SubmittedDirectTurnExpansionPolicy::LiteralText)
            if delivery.llm_text.is_none() =>
        {
            crate::named_coordinators::require_named_owner_chat_id_tx(
                connection,
                &submitted.message_id,
            )
            .await?;
            crate::named_coordinators::require_unused_named_chat_id_tx(
                connection,
                &qualified_id,
                None,
            )
            .await?;
            crate::product_conversation_read::require_no_pending_named_opening_tx(
                connection,
                &input.conversation().0,
            )
            .await
        }
        (
            InputOrigin::SystemGenerated,
            SubmittedDirectTurnExpansionPolicy::GeneratedPredecessorContext,
        ) => {
            let reserved: bool = sqlx::query_scalar(
                "SELECT EXISTS (SELECT 1 FROM continuation_dispatch_intents
                 WHERE successor_conversation_id = ?1 AND message_id = ?2
                   AND handoff = ?3 AND user_agent IS ?4
                   AND opening_authority = 'generated_predecessor_context')",
            )
            .bind(&input.conversation().0)
            .bind(&submitted.message_id)
            .bind(&submitted.text)
            .bind(&submitted.user_agent)
            .fetch_one(&mut *connection)
            .await?;
            if !reserved {
                return Err(DbError::NamedCoordinatorInputRejected);
            }
            crate::named_coordinators::require_unused_named_chat_id_tx(
                connection,
                &submitted.message_id,
                Some(&input.conversation().0),
            )
            .await?;
            crate::named_coordinators::require_unused_named_chat_id_tx(
                connection,
                &qualified_id,
                Some(&input.conversation().0),
            )
            .await
        }
        _ => Err(DbError::NamedCoordinatorInputRejected),
    }
}

pub struct SettledDirectTurnCancellation {
    pub transcript_id: String,
    pub turn_id: TurnAuthorityId,
    pub settled_generation: u64,
    pub source: Option<phoenix_workflow::CancellationSource>,
}

impl WorkflowRepository {
    pub async fn accept_authoritative_turn(
        &self,
        input: &AcceptAuthoritativeTurn,
    ) -> super::LocalAuthorityResult<DbResult<TurnStep>> {
        self.accept_authoritative_turn_with_admission(
            input,
            TransactionCut::None,
            TurnAdmission::Ordinary,
        )
        .await
    }

    pub async fn accept_federated_authoritative_turn(
        &self,
        input: &AcceptAuthoritativeTurn,
        authority: &crate::FederationSendAuthority,
    ) -> super::LocalAuthorityResult<DbResult<TurnStep>> {
        self.accept_authoritative_turn_with_admission(
            input,
            TransactionCut::None,
            TurnAdmission::Federated(authority),
        )
        .await
    }

    pub async fn accept_private_project_followup(
        &self,
        input: &AcceptAuthoritativeTurn,
        authority: &PrivateProjectFollowup,
    ) -> super::LocalAuthorityResult<DbResult<TurnStep>> {
        self.accept_authoritative_turn_with_admission(
            input,
            TransactionCut::None,
            TurnAdmission::PrivateProject(authority),
        )
        .await
    }

    #[cfg(test)]
    async fn accept_authoritative_turn_at_cut(
        &self,
        input: &AcceptAuthoritativeTurn,
        cut: TransactionCut,
    ) -> super::LocalAuthorityResult<DbResult<TurnStep>> {
        self.accept_authoritative_turn_with_admission(input, cut, TurnAdmission::Ordinary)
            .await
    }

    pub async fn accept_ember_liveness_turn(
        &self,
        input: &AcceptAuthoritativeTurn,
        candidate: &crate::ember_liveness::LivenessCandidate,
        now: phoenix_core::domain::reminder::ReminderTimestampUs,
        remote_enabled: bool,
    ) -> super::LocalAuthorityResult<DbResult<TurnStep>> {
        self.accept_authoritative_turn_with_admission(
            input,
            TransactionCut::None,
            TurnAdmission::EmberLiveness {
                candidate,
                now,
                remote_enabled,
            },
        )
        .await
    }

    async fn accept_authoritative_turn_with_admission(
        &self,
        input: &AcceptAuthoritativeTurn,
        cut: TransactionCut,
        admission: TurnAdmission<'_>,
    ) -> super::LocalAuthorityResult<DbResult<TurnStep>> {
        let mut tx = match self.begin_immediate_tx().await {
            Ok(tx) => tx,
            Err(error) => {
                return crate::workflow::LocalAuthorityResult::DurableFactEstablished(Err(error));
            }
        };
        let result = self
            .accept_authoritative_turn_tx(&mut tx, input, admission)
            .await;
        let step = match result {
            Ok(step) => step,
            Err(error) => {
                return match tx.rollback().await {
                    Ok(()) => {
                        crate::workflow::LocalAuthorityResult::DurableFactEstablished(Err(error))
                    }
                    Err(rollback_error) => {
                        tracing::warn!(%error, %rollback_error,
                            "direct-turn acceptance rejection rollback acknowledgement failed");
                        crate::workflow::LocalAuthorityResult::DurableFactUnclassified
                    }
                };
            }
        };
        if cut == TransactionCut::BeforeCommit {
            return match tx.rollback().await {
                Ok(()) => crate::workflow::LocalAuthorityResult::DurableFactEstablished(Err(
                    injected_cut(cut),
                )),
                Err(_) => crate::workflow::LocalAuthorityResult::DurableFactUnclassified,
            };
        }
        if let Err(error) = tx.commit().await {
            tracing::warn!(%error, "direct-turn acceptance commit acknowledgement failed");
            return crate::workflow::LocalAuthorityResult::DurableFactUnclassified;
        }
        if cut == TransactionCut::AfterCommit {
            return crate::workflow::LocalAuthorityResult::DurableFactUnclassified;
        }
        crate::workflow::LocalAuthorityResult::DurableFactEstablished(Ok(step))
    }

    #[allow(clippy::too_many_lines)]
    async fn accept_authoritative_turn_tx(
        &self,
        tx: &mut super::WorkflowTx<'_>,
        input: &AcceptAuthoritativeTurn,
        admission: TurnAdmission<'_>,
    ) -> DbResult<TurnStep> {
        let authority = match &admission {
            TurnAdmission::Federated(authority) => Some(*authority),
            TurnAdmission::Ordinary
            | TurnAdmission::PrivateProject(_)
            | TurnAdmission::EmberLiveness { .. } => None,
        };
        if let TurnAdmission::EmberLiveness {
            candidate,
            now,
            remote_enabled,
        } = &admission
        {
            if candidate.transcript_id() != input.conversation().0
                || candidate.input_id() != input.client_key.as_str()
                || input.disposition != AcceptedDisposition::Runtime
            {
                return Err(DbError::EmberLivenessStale);
            }
            crate::ember_liveness::spend_tx(&mut tx.tx, candidate, *now, *remote_enabled).await?;
        }
        if authority.is_some() {
            crate::federation_enrollment::require_federation_send_identity_owner_tx(
                &mut tx.tx,
                input.client_key.as_str(),
                &input.conversation().0,
                crate::federation_enrollment::FederationSendIdentityJournal::DirectTurn,
            )
            .await?;
        }
        if let TurnAdmission::PrivateProject(authority) = &admission {
            if input.client_key.as_str() != authority.message_id
                || input.disposition != AcceptedDisposition::Runtime
            {
                return Err(DbError::Serialization(
                    "private Project follow-up turn mismatch".into(),
                ));
            }
            require_private_project_followup_tx(&mut tx.tx, authority, &input.conversation().0)
                .await?;
        }
        if let Some(existing) = load_by_scoped_key(
            &self.pool,
            &mut tx.tx,
            input.conversation(),
            &input.client_key,
        )
        .await?
        {
            if existing.prepared != input.prepared
                || existing.lifecycle
                    != (TurnLifecycle::Accepted {
                        disposition: input.disposition,
                    })
            {
                return Err(prepared_semantics_changed(&existing.prepared));
            }
            return Ok(TurnStep {
                outcome: TurnOutcome::ExactReplay {
                    turn_id: existing.id,
                    disposition: input.disposition,
                },
                owed_effects: Vec::new(),
            });
        }
        if !matches!(admission, TurnAdmission::EmberLiveness { .. })
            && crate::ember_liveness::is_reserved_input_id(input.client_key.as_str())
        {
            return Err(DbError::EmberLivenessStale);
        }
        if let Some(authority) = authority {
            crate::federation_enrollment::require_federation_send_authority_tx(
                &mut tx.tx, authority,
            )
            .await?;
        }
        match admission {
            TurnAdmission::EmberLiveness { .. } | TurnAdmission::PrivateProject(_) => {}
            TurnAdmission::Ordinary | TurnAdmission::Federated(_) => {
                crate::require_ordinary_project_chat_admission_tx(
                    &mut tx.tx,
                    &input.conversation().0,
                )
                .await?;
            }
        }
        if let Err(error) =
            require_product_conversation_admission_tx(&mut tx.tx, &input.conversation().0).await
        {
            return Err(error);
        }

        let prepared_payload = PreparedDirectTurnPayload::from_exact_bytes(
            input.prepared.payload(),
        )
        .map_err(|_| {
            conflict(TurnConflict::CorruptAggregate(
                "prepared payload decode failed",
            ))
        })?;
        let submitted_message_id = prepared_payload.message_id();
        if let TurnAdmission::PrivateProject(authority) = &admission {
            if submitted_message_id != authority.message_id {
                return Err(DbError::Serialization(
                    "private Project follow-up message mismatch".into(),
                ));
            }
        }
        if matches!(admission, TurnAdmission::EmberLiveness { .. }) {
            if submitted_message_id != input.client_key.as_str()
                || prepared_payload.submitted.origin
                    != phoenix_core::domain::db_schema::InputOrigin::SystemGenerated
            {
                return Err(DbError::EmberLivenessStale);
            }
        } else if crate::ember_liveness::is_reserved_input_id(submitted_message_id) {
            return Err(DbError::EmberLivenessStale);
        }
        if crate::named_coordinators::fence_named_coordinator_admission_tx(
            &mut tx.tx,
            &input.conversation().0,
        )
        .await?
        {
            require_named_direct_input_tx(&mut tx.tx, input, &prepared_payload).await?;
        }
        let legacy_message_exists = sqlx::query_scalar::<_, i64>(
            "SELECT EXISTS(
                 SELECT 1 FROM messages
                 WHERE conversation_id = ?1 AND message_id = ?2
             )",
        )
        .bind(&input.conversation().0)
        .bind(submitted_message_id)
        .fetch_one(&mut *tx.tx)
        .await?
            != 0;
        if legacy_message_exists {
            return Err(prepared_semantics_changed(&input.prepared));
        }
        if input.disposition == AcceptedDisposition::Runtime {
            if let Some(owner) = sqlx::query_scalar::<_, i64>(
                "SELECT turn_id FROM durable_turns WHERE conversation_id = ?1 AND owns_conversation = 1",
            )
            .bind(&input.conversation().0)
            .fetch_optional(&mut *tx.tx)
            .await?
            {
                return Err(conflict(TurnConflict::ConversationAlreadyOwned {
                    owner: TurnAuthorityId(to_u64(owner, "turn_id")?),
                }));
            }
        } else if let Some(owner) =
            load_active_runtime_turn_tx(&self.pool, &mut tx.tx, input.conversation()).await?
        {
            if owner.conversation != *input.conversation() {
                return Err(DbError::Serialization(
                    "active runtime owner rehydrated under wrong conversation".to_string(),
                ));
            }
        }
        let turn_id = next_direct_turn_id_tx(tx).await?;
        let workflow_id = super::next_global_workflow_id_tx(tx).await?;
        insert_direct_turn_workflow_tx(tx, workflow_id, turn_id, input).await?;
        let disposition = disposition_sql(input.disposition);
        sqlx::query(
            "INSERT INTO durable_turns (
                turn_id, conversation_id, client_turn_key, prepared_fingerprint,
                prepared_payload, disposition, generation, terminal_kind,
                terminal_reason, owns_conversation, canonical_message_id, workflow_id,
                origin_kind, origin_product_conversation_id, origin_transcript_id, origin_subscription_event_id, origin_source_instance_id, origin_source_message_id, origin_source_tool_use_id, origin_slack_request_id, origin_reminder_id
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, 0, NULL, NULL, ?7, NULL, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17)",
        )
        .bind(to_i64(turn_id.0, "turn_id")?)
        .bind(&input.conversation().0)
        .bind(input.client_key.as_str())
        .bind(input.prepared.fingerprint())
        .bind(
            prepared_payload
                .to_normalized_bytes_without_attachments()
                .map_err(|error| DbError::Serialization(error.to_string()))?,
        )
        .bind(disposition)
        .bind(i64::from(input.disposition == AcceptedDisposition::Runtime))
        .bind(to_i64(workflow_id.0, "workflow_id")?)
        .bind(prepared_payload.submitted.origin.db_parts().0)
        .bind(prepared_payload.submitted.origin.db_parts().1)
        .bind(prepared_payload.submitted.origin.db_parts().2)
        .bind(prepared_payload.submitted.origin.db_parts().3)
        .bind(prepared_payload.submitted.origin.db_parts().4)
    .bind(prepared_payload.submitted.origin.source_call().map(|call| call.message_id.as_str()))
    .bind(prepared_payload.submitted.origin.source_call().map(|call| call.tool_use_id.as_str()))
    .bind(prepared_payload.submitted.origin.slack_request_id())
    .bind(prepared_payload.submitted.origin.reminder_id())
        .execute(&mut *tx.tx)
        .await
        .map_err(map_constraint)?;
        if matches!(admission, TurnAdmission::PrivateProject(_)) {
            sqlx::query("INSERT INTO private_project_followup_turns (turn_id) VALUES (?1)")
                .bind(to_i64(turn_id.0, "turn_id")?)
                .execute(&mut *tx.tx)
                .await?;
        }
        if input.disposition == AcceptedDisposition::Runtime {
            let execution = phoenix_core::domain::conversation_goal::GoalExecution::parse(
                to_i64(workflow_id.0, "workflow_id")?,
                to_i64(turn_id.0, "turn_id")?,
            )
            .map_err(|error| DbError::Serialization(error.to_string()))?;
            crate::conversation_goals::control::capture_runtime_control_tx(
                &mut tx.tx,
                execution,
                self.goal_control_installation,
            )
            .await
            .map_err(crate::conversation_goals::control::db_error)?;
            crate::conversation_goals::capture_goal_at_new_turn_tx(&mut tx.tx, execution).await?;
        }
        insert_prepared_turn_attachments_tx(&mut tx.tx, turn_id, &prepared_payload).await?;
        let mut model = phoenix_workflow::DurableTurnModel::default();
        model
            .apply(TurnCommand::Accept {
                turn_id,
                conversation: input.conversation().clone(),
                client_key: input.client_key.clone(),
                prepared: input.prepared.clone(),
                disposition: input.disposition,
            })
            .map_err(conflict)
    }

    pub async fn exact_turn_retired(
        &self,
        turn_id: TurnAuthorityId,
        conversation_id: &str,
    ) -> DbResult<bool> {
        Ok(sqlx::query_scalar::<_, i64>(
            "SELECT EXISTS(
                SELECT 1 FROM direct_turn_retirements
                WHERE turn_id = ?1 AND conversation_id = ?2
             )",
        )
        .bind(to_i64(turn_id.0, "turn_id")?)
        .bind(conversation_id)
        .fetch_one(&self.pool)
        .await?
            != 0)
    }

    pub async fn last_direct_turn_cancellation(
        &self,
        transcript_id: &str,
    ) -> DbResult<Option<SettledDirectTurnCancellation>> {
        let row = sqlx::query_as::<_, (String, i64, i64, Option<String>)>(
            "SELECT t.conversation_id, t.turn_id, t.generation, t.cancellation_source
             FROM conversations requested
             JOIN conversations member ON member.product_conversation_id = requested.product_conversation_id
             JOIN durable_turns t ON t.conversation_id = member.id
             WHERE requested.id = ?1 AND t.terminal_kind = 'Cancelled'
             ORDER BY t.turn_id DESC LIMIT 1",
        )
        .bind(transcript_id)
        .fetch_optional(&self.pool)
        .await?;
        row.map(|(transcript_id, turn_id, generation, source)| {
            Ok(SettledDirectTurnCancellation {
                transcript_id,
                turn_id: TurnAuthorityId(to_u64(turn_id, "turn_id")?),
                settled_generation: to_u64(generation, "generation")?,
                source: source
                    .map(|code| {
                        phoenix_workflow::CancellationSource::from_code(&code).ok_or_else(|| {
                            DbError::Serialization(format!("invalid cancellation source: {code}"))
                        })
                    })
                    .transpose()?,
            })
        })
        .transpose()
    }

    pub async fn load_owning_authoritative_turn(
        &self,
        conversation: &ConversationAuthority,
    ) -> DbResult<Option<DurableTurn>> {
        let turn_id: Option<i64> = sqlx::query_scalar(
            "SELECT turn_id FROM durable_turns
             WHERE conversation_id = ?1 AND owns_conversation = 1
               AND terminal_kind IS NULL
             ORDER BY turn_id DESC LIMIT 1",
        )
        .bind(&conversation.0)
        .fetch_optional(&self.pool)
        .await?;
        let Some(turn_id) = turn_id else {
            return Ok(None);
        };
        self.load_authoritative_turn(TurnAuthorityId(to_u64(turn_id, "turn_id")?))
            .await
    }

    pub async fn load_authoritative_turn(
        &self,
        turn_id: TurnAuthorityId,
    ) -> DbResult<Option<DurableTurn>> {
        let row = sqlx::query("SELECT * FROM durable_turns WHERE turn_id = ?1")
            .bind(to_i64(turn_id.0, "turn_id")?)
            .fetch_optional(&self.pool)
            .await?;
        match row {
            Some(row) => Ok(Some(row_to_turn_pool(&self.pool, row).await?)),
            None => Ok(None),
        }
    }

    pub async fn lookup_scoped_direct_turn_replay(
        &self,
        conversation: &ConversationAuthority,
        client_key: &ClientTurnKey,
        submitted: &SubmittedDirectTurnIdentity,
    ) -> Result<ScopedDirectTurnReplayLookup, ScopedDirectTurnReplayError> {
        let Some(turn) = load_by_scoped_key_pool(&self.pool, conversation, client_key).await?
        else {
            return Ok(ScopedDirectTurnReplayLookup::Missing);
        };
        let stored = load_prepared_payload_pool(&self.pool, turn.id).await?;
        PreparedTurn::rehydrate(
            &turn.conversation,
            turn.prepared.fingerprint().to_string(),
            turn.prepared.payload().to_vec(),
        )
        .map_err(DbError::DirectTurnConflict)?;
        if !stored.submitted_identity_matches(submitted) {
            return Err(SubmittedIdentityChanged {
                turn,
                stored: stored.submitted,
            }
            .into());
        }
        Ok(ScopedDirectTurnReplayLookup::Exact {
            turn,
            prepared: Box::new(stored),
        })
    }

    pub async fn workflow_id_for_turn(
        &self,
        turn_id: TurnAuthorityId,
    ) -> DbResult<Option<WorkflowId>> {
        let workflow_id = sqlx::query_scalar::<_, Option<i64>>(
            "SELECT workflow_id FROM durable_turns WHERE turn_id = ?1",
        )
        .bind(to_i64(turn_id.0, "turn_id")?)
        .fetch_optional(&self.pool)
        .await?
        .flatten();
        workflow_id
            .map(|value| to_u64(value, "workflow_id").map(WorkflowId))
            .transpose()
    }

    pub async fn rearm_terminal_runtime_direct_turn(
        &self,
        input: &RearmAuthoritativeTurnInput,
    ) -> Result<RearmAuthoritativeTurnOutcome, RearmAuthoritativeTurnError> {
        self.rearm_terminal_runtime_direct_turn_inner(input, None)
            .await
    }

    pub async fn rearm_terminal_runtime_direct_turn_for_automatic_continuation(
        &self,
        input: &RearmAuthoritativeTurnInput,
        predecessor_conversation_id: &str,
    ) -> Result<RearmAuthoritativeTurnOutcome, RearmAuthoritativeTurnError> {
        self.rearm_terminal_runtime_direct_turn_inner(input, Some(predecessor_conversation_id))
            .await
    }

    async fn rearm_terminal_runtime_direct_turn_inner(
        &self,
        input: &RearmAuthoritativeTurnInput,
        automatic_continuation_predecessor: Option<&str>,
    ) -> Result<RearmAuthoritativeTurnOutcome, RearmAuthoritativeTurnError> {
        let mut tx = self.begin_immediate_tx().await?;
        let row = sqlx::query("SELECT * FROM durable_turns WHERE turn_id = ?1")
            .bind(to_i64(input.turn_id.0, "turn_id")?)
            .fetch_optional(&mut *tx.tx)
            .await?;
        let Some(row) = row else {
            tx.rollback().await?;
            return Ok(RearmAuthoritativeTurnOutcome::Rejected(
                TurnConflict::UnknownTurn,
            ));
        };
        let turn = row_to_turn_tx(&mut tx.tx, row).await?;
        let workflow_id = workflow_id_for_turn_tx(&mut tx.tx, turn.id).await?;
        require_product_conversation_admission_tx(&mut tx.tx, &turn.conversation.0).await?;
        let mut turns = vec![turn.clone()];
        if let Some(owner) =
            load_active_runtime_turn_tx(&self.pool, &mut tx.tx, &turn.conversation).await?
        {
            if owner.id != turn.id {
                turns.push(owner);
            }
        }
        let mut model = phoenix_workflow::DurableTurnModel::from_turns(turns).map_err(conflict)?;
        let step = match model.apply(TurnCommand::Rearm {
            turn_id: turn.id,
            expected_generation: input.expected_generation,
        }) {
            Ok(step) => step,
            Err(rejected) => {
                tx.rollback().await?;
                return Ok(RearmAuthoritativeTurnOutcome::Rejected(rejected));
            }
        };
        if matches!(step.outcome, TurnOutcome::RearmReplay { .. }) {
            let exact = load_exact_rearmed_turn_tx(
                &mut tx.tx,
                turn.id,
                workflow_id,
                input.expected_generation.saturating_add(1),
            )
            .await?;
            let Some(exact) = exact else {
                tx.rollback().await?;
                return Ok(RearmAuthoritativeTurnOutcome::Rejected(
                    TurnConflict::StaleGeneration {
                        actual: turn.generation,
                    },
                ));
            };
            if let Some(predecessor_conversation_id) = automatic_continuation_predecessor {
                let reopened = ensure_rearmed_automatic_continuation_tx(
                    &mut tx.tx,
                    predecessor_conversation_id,
                    input.rearmed_at,
                )
                .await?;
                if !reopened {
                    tx.rollback().await?;
                    return Ok(RearmAuthoritativeTurnOutcome::Rejected(
                        TurnConflict::RearmRequiresTerminal,
                    ));
                }
                if let Err(commit_error) = tx.commit().await {
                    return self
                        .classify_rearmed_turn_after_commit_error(
                            input,
                            workflow_id,
                            automatic_continuation_predecessor,
                            commit_error,
                        )
                        .await;
                }
            } else {
                tx.rollback().await?;
            }
            return Ok(RearmAuthoritativeTurnOutcome::ExactReplay { turn: exact });
        }

        let head = tx
            .fetch_workflow_head(workflow_id)
            .await?
            .ok_or_else(|| DbError::Serialization("direct-turn workflow missing".to_string()))?;
        if head.generation.0 != input.expected_generation || head.status == WorkflowStatus::Active {
            tx.rollback().await?;
            return Ok(RearmAuthoritativeTurnOutcome::Rejected(
                TurnConflict::StaleGeneration {
                    actual: turn.generation,
                },
            ));
        }
        if load_live_attempt_for_workflow_tx(&mut tx.tx, workflow_id)
            .await?
            .is_some()
        {
            tx.rollback().await?;
            return Ok(RearmAuthoritativeTurnOutcome::Rejected(
                TurnConflict::RearmRequiresTerminal,
            ));
        }

        let next_generation = input.expected_generation.saturating_add(1);
        let effect_id = next_available_effect_id_tx(&mut tx.tx, workflow_id).await?;
        let transition_id = next_available_transition_id_tx(
            &mut tx.tx,
            workflow_id,
            DIRECT_TURN_REARMED_TRANSITION_ID,
        )
        .await?;
        let snapshot = direct_turn_profile::DirectTurnSnapshot { turn_id: turn.id.0 };
        let event = direct_turn_profile::DirectTurnEvent::Rearmed {
            turn_id: turn.id.0,
            generation: next_generation,
        };
        let intent = direct_turn_profile::RuntimeTurnIntent {
            turn_id: turn.id.0,
            conversation_id: turn.conversation.0.clone(),
            client_turn_key: turn.client_key.as_str().to_string(),
            prepared_fingerprint: turn.prepared.fingerprint().to_string(),
        };
        let plan = CommitTransitionPlanCas {
            workflow_id,
            expected_version: head.version,
            transition_id: phoenix_workflow::TransitionId(transition_id),
            generation: Generation(next_generation),
            next_status: WorkflowStatus::Active,
            event_codec: local_codec(&direct_turn_profile::event_codec()),
            event_payload: serde_json::to_vec(&event).map_err(|error| {
                DbError::Serialization(format!("encode direct-turn rearmed event: {error}"))
            })?,
            next_snapshot_codec: local_codec(&direct_turn_profile::snapshot_codec()),
            next_snapshot_payload: serde_json::to_vec(&snapshot).map_err(|error| {
                DbError::Serialization(format!("encode direct-turn snapshot: {error}"))
            })?,
            committed_at: input.rearmed_at,
            effects: vec![LocalEffectDecl {
                effect_id: EffectId(effect_id),
                declared_workflow_version: head.version.next(),
                family: "direct_turn.delivery".to_string(),
                kind: "deliver_runtime_turn".to_string(),
                intent_codec: local_codec(&direct_turn_profile::intent_codec()),
                intent_payload: serde_json::to_vec(&intent).map_err(|error| {
                    DbError::Serialization(format!("encode direct-turn intent: {error}"))
                })?,
                generation: Generation(next_generation),
                role: EffectRole::Required,
                capability: ExecutionCapability::ReclaimableObservation,
                next_eligible_at: None,
                destructive_resource: None,
                status: EffectStatus::Eligible,
            }],
            dependencies: vec![],
            barriers: vec![],
            barrier_members: vec![],
            deliveries: vec![],
            schedules: vec![],
        };
        if tx.commit_transition_plan(&plan).await? != phoenix_workflow::CommitOutcome::Committed {
            tx.rollback().await?;
            return Ok(RearmAuthoritativeTurnOutcome::Rejected(
                TurnConflict::StaleGeneration {
                    actual: turn.generation,
                },
            ));
        }
        let updated = sqlx::query(
            "UPDATE durable_turns
             SET generation = ?2, terminal_kind = NULL, terminal_reason = NULL, cancellation_source = NULL,
                 owns_conversation = 1
             WHERE turn_id = ?1 AND generation = ?3 AND terminal_kind IS NOT NULL
               AND disposition = 'Runtime' AND canonical_message_id IS NULL
               AND NOT EXISTS (
                   SELECT 1 FROM durable_turns owner
                   WHERE owner.conversation_id = durable_turns.conversation_id
                     AND owner.owns_conversation = 1
               )",
        )
        .bind(to_i64(turn.id.0, "turn_id")?)
        .bind(to_i64(next_generation, "generation")?)
        .bind(to_i64(input.expected_generation, "expected_generation")?)
        .execute(&mut *tx.tx)
        .await?
        .rows_affected();
        if updated != 1 {
            tx.rollback().await?;
            return Ok(RearmAuthoritativeTurnOutcome::Rejected(
                TurnConflict::StaleGeneration {
                    actual: turn.generation,
                },
            ));
        }
        if let Some(predecessor_conversation_id) = automatic_continuation_predecessor {
            if !ensure_rearmed_automatic_continuation_tx(
                &mut tx.tx,
                predecessor_conversation_id,
                input.rearmed_at,
            )
            .await?
            {
                tx.rollback().await?;
                return Ok(RearmAuthoritativeTurnOutcome::Rejected(
                    TurnConflict::RearmRequiresTerminal,
                ));
            }
        }
        let rearmed = load_turn_for_workflow_tx(&self.pool, &mut tx.tx, turn.id, workflow_id)
            .await?
            .ok_or_else(|| DbError::Serialization("rearmed direct turn missing".to_string()))?;
        if let Err(commit_error) = tx.commit().await {
            return self
                .classify_rearmed_turn_after_commit_error(
                    input,
                    workflow_id,
                    automatic_continuation_predecessor,
                    commit_error,
                )
                .await;
        }
        Ok(RearmAuthoritativeTurnOutcome::Rearmed { turn: rearmed })
    }

    async fn classify_rearmed_turn_after_commit_error(
        &self,
        input: &RearmAuthoritativeTurnInput,
        workflow_id: WorkflowId,
        automatic_continuation_predecessor: Option<&str>,
        commit_error: DbError,
    ) -> Result<RearmAuthoritativeTurnOutcome, RearmAuthoritativeTurnError> {
        let mut classification = self.begin_tx().await.map_err(|error| {
            RearmAuthoritativeTurnError::DurableFactUnclassified(format!(
                "rearm commit failed ({commit_error}); classification could not start: {error}"
            ))
        })?;
        let exact = load_exact_rearmed_turn_tx(
            &mut classification.tx,
            input.turn_id,
            workflow_id,
            input.expected_generation.saturating_add(1),
        )
        .await
        .map_err(|error| {
            RearmAuthoritativeTurnError::DurableFactUnclassified(format!(
                "rearm commit failed ({commit_error}); exact turn classification failed: {error}"
            ))
        })?;
        let admission_rearmed = if let Some(predecessor) = automatic_continuation_predecessor {
            sqlx::query_scalar::<_, i64>(
                "SELECT EXISTS(
                     SELECT 1 FROM automatic_continuation_admissions
                     WHERE predecessor_conversation_id = ?1
                       AND phase IN ('dispatch_accepted', 'message_settled', 'superseded')
                       AND (phase != 'dispatch_accepted' OR last_error IS NULL)
                 )",
            )
            .bind(predecessor)
            .fetch_one(&mut *classification.tx)
            .await
            .map_err(|error| {
                RearmAuthoritativeTurnError::DurableFactUnclassified(format!(
                    "rearm commit failed ({commit_error}); admission classification failed: {error}"
                ))
            })? != 0
        } else {
            true
        };
        if let Err(error) = classification.rollback().await {
            tracing::warn!(%error, "rearm classification rollback failed after authority was read");
        }
        match exact {
            Some(turn) if admission_rearmed => Ok(RearmAuthoritativeTurnOutcome::Rearmed { turn }),
            _ => Err(RearmAuthoritativeTurnError::Database(commit_error)),
        }
    }

    #[cfg(test)]
    async fn establish_authoritative_turn_claim_at_cut(
        &self,
        input: &ClaimAuthoritativeTurnInput,
        cut: TransactionCut,
    ) -> ClaimAuthoritativeTurnEstablishment {
        self.establish_authoritative_turn_claim_with_cut(input, cut)
            .await
    }

    pub async fn establish_authoritative_turn_claim(
        &self,
        input: &ClaimAuthoritativeTurnInput,
    ) -> ClaimAuthoritativeTurnEstablishment {
        self.establish_authoritative_turn_claim_with_cut(input, TransactionCut::None)
            .await
    }

    async fn establish_authoritative_turn_claim_with_cut(
        &self,
        input: &ClaimAuthoritativeTurnInput,
        cut: TransactionCut,
    ) -> ClaimAuthoritativeTurnEstablishment {
        let mut tx = match self.begin_tx().await {
            Ok(tx) => tx,
            Err(error) => {
                return ClaimAuthoritativeTurnEstablishment::KnownNotCommitted(error.to_string());
            }
        };
        let result = match self.claim_authoritative_turn_in_tx(&mut tx, input).await {
            Ok(result) => result,
            Err(error) => {
                return ClaimAuthoritativeTurnEstablishment::KnownNotCommitted(error.to_string());
            }
        };
        if result.outcome != ClaimOutcome::Started {
            return match tx.rollback().await {
                Ok(()) => ClaimAuthoritativeTurnEstablishment::Established(Box::new(result)),
                Err(error) => {
                    ClaimAuthoritativeTurnEstablishment::KnownNotCommitted(error.to_string())
                }
            };
        }
        if cut == TransactionCut::BeforeCommit {
            let _ = tx.rollback().await;
            return ClaimAuthoritativeTurnEstablishment::KnownNotCommitted(
                "injected claim before-commit cut".to_string(),
            );
        }
        let commit = tx.commit().await;
        let commit = if cut == TransactionCut::AfterCommit {
            Err(DbError::Serialization(
                "injected claim after-commit acknowledgement loss".to_string(),
            ))
        } else {
            commit
        };
        match commit {
            Ok(()) => ClaimAuthoritativeTurnEstablishment::Established(Box::new(result)),
            Err(error) => match self.probe_authoritative_turn_claim(input).await {
                Ok(Some(result)) => {
                    ClaimAuthoritativeTurnEstablishment::Established(Box::new(result))
                }
                Ok(None) => {
                    ClaimAuthoritativeTurnEstablishment::KnownNotCommitted(error.to_string())
                }
                Err(probe_error) => ClaimAuthoritativeTurnEstablishment::Unclassifiable(format!(
                    "direct-turn claim commit acknowledgement failed: {error}; exact claim probe failed: {probe_error}"
                )),
            },
        }
    }

    async fn probe_authoritative_turn_claim(
        &self,
        input: &ClaimAuthoritativeTurnInput,
    ) -> DbResult<Option<ClaimAuthoritativeTurnResult>> {
        let mut tx = self.pool.begin().await?;
        let canonical_turn =
            load_turn_for_workflow_tx(&self.pool, &mut tx, input.turn_id, input.workflow_id)
                .await?;
        let Some(effect_id) =
            current_runtime_effect_id_tx(&mut tx, input.workflow_id, input.turn_id).await?
        else {
            tx.commit().await?;
            return Ok(None);
        };
        let attempt = load_live_attempt_tx(&mut tx, input.workflow_id, effect_id.0).await?;
        tx.commit().await?;
        let Some(attempt) = attempt else {
            return Ok(None);
        };
        let exact = attempt.authority.process_incarnation == input.process_incarnation
            && attempt
                .lease
                .as_ref()
                .is_some_and(|lease| lease.lease_until == input.lease_until);
        if !exact {
            return Ok(None);
        }
        let Some(canonical_turn) = canonical_turn else {
            return Err(DbError::Serialization(
                "established direct-turn claim is missing its canonical turn".to_string(),
            ));
        };
        Ok(Some(ClaimAuthoritativeTurnResult {
            outcome: ClaimOutcome::Started,
            authority: Some(attempt.authority.clone()),
            attempt: Some(attempt),
            canonical_turn: Some(canonical_turn),
        }))
    }

    pub async fn claim_authoritative_turn(
        &self,
        input: &ClaimAuthoritativeTurnInput,
    ) -> DbResult<ClaimAuthoritativeTurnResult> {
        let mut tx = self.begin_tx().await?;
        let result = self.claim_authoritative_turn_in_tx(&mut tx, input).await?;
        if result.outcome == ClaimOutcome::Started {
            tx.commit().await?;
        } else {
            tx.rollback().await?;
        }
        Ok(result)
    }

    async fn claim_authoritative_turn_in_tx(
        &self,
        tx: &mut super::WorkflowTx<'_>,
        input: &ClaimAuthoritativeTurnInput,
    ) -> DbResult<ClaimAuthoritativeTurnResult> {
        let Some(canonical_turn) =
            load_turn_for_workflow_tx(&self.pool, &mut tx.tx, input.turn_id, input.workflow_id)
                .await?
        else {
            return Ok(ClaimAuthoritativeTurnResult {
                outcome: ClaimOutcome::Ineligible,
                authority: None,
                attempt: None,
                canonical_turn: None,
            });
        };
        let Some(effect_id) =
            current_runtime_effect_id_tx(&mut tx.tx, input.workflow_id, input.turn_id).await?
        else {
            return Ok(ClaimAuthoritativeTurnResult {
                outcome: ClaimOutcome::Ineligible,
                authority: None,
                attempt: None,
                canonical_turn: Some(canonical_turn),
            });
        };
        let Some(existing_live_attempt) =
            load_live_attempt_tx(&mut tx.tx, input.workflow_id, effect_id.0).await?
        else {
            let attempt_id = next_attempt_id_tx(tx).await?;
            let result = tx
                .begin_attempt(&super::BeginAttemptInput {
                    workflow_id: input.workflow_id,
                    effect_id,
                    attempt_id,
                    process_incarnation: input.process_incarnation,
                    now: input.now,
                    lease_until: Some(input.lease_until),
                })
                .await?;
            return Ok(ClaimAuthoritativeTurnResult {
                outcome: result.outcome,
                authority: result.authority,
                attempt: result.attempt,
                canonical_turn: Some(canonical_turn),
            });
        };
        if let Some(lease_until) = existing_live_attempt
            .lease
            .as_ref()
            .map(|lease| lease.lease_until)
        {
            if lease_until.is_live_at(input.now) {
                return Ok(ClaimAuthoritativeTurnResult {
                    outcome: ClaimOutcome::AuthorityConflict,
                    authority: None,
                    attempt: None,
                    canonical_turn: Some(canonical_turn),
                });
            }
        }
        let expired = expire_direct_turn_lease_in_tx(
            tx,
            &super::ExpireLeaseInput {
                workflow_id: input.workflow_id,
                effect_id,
                attempt_id: existing_live_attempt.id,
                now: input.now,
            },
        )
        .await?;
        if expired != AuthorityOutcome::Authorized {
            return Ok(ClaimAuthoritativeTurnResult {
                outcome: ClaimOutcome::Ineligible,
                authority: None,
                attempt: None,
                canonical_turn: Some(canonical_turn),
            });
        }
        let attempt_id = next_attempt_id_tx(tx).await?;
        let result = tx
            .begin_attempt(&super::BeginAttemptInput {
                workflow_id: input.workflow_id,
                effect_id,
                attempt_id,
                process_incarnation: input.process_incarnation,
                now: input.now,
                lease_until: Some(input.lease_until),
            })
            .await?;
        Ok(ClaimAuthoritativeTurnResult {
            outcome: result.outcome,
            authority: result.authority,
            attempt: result.attempt,
            canonical_turn: Some(canonical_turn),
        })
    }

    pub async fn release_authoritative_turn_dispatch_failure(
        &self,
        input: &ReleaseAuthoritativeTurnInput,
    ) -> DbResult<AuthorityOutcome> {
        let mut tx = self.begin_tx().await?;
        let updated = sqlx::query(
            "DELETE FROM workflow_reclaimable_leases
             WHERE workflow_id = ?1 AND attempt_id = ?2 AND lease_until > ?3
               AND EXISTS (
                   SELECT 1 FROM workflow_attempts a
                   WHERE a.workflow_id = workflow_reclaimable_leases.workflow_id
                     AND a.attempt_id = workflow_reclaimable_leases.attempt_id
                     AND a.effect_id = ?4
                     AND a.declared_workflow_version = ?5
                     AND a.generation = ?6
                     AND a.process_incarnation = ?7
                     AND a.status IN ('Begun', 'ObservationRecorded')
               )",
        )
        .bind(to_i64(input.authority.workflow_id.0, "workflow_id")?)
        .bind(to_i64(input.authority.attempt_id.0, "attempt_id")?)
        .bind(to_i64(input.now.0, "now")?)
        .bind(to_i64(input.authority.effect_id.0, "effect_id")?)
        .bind(to_i64(
            input.authority.declared_workflow_version.0,
            "declared_workflow_version",
        )?)
        .bind(to_i64(input.authority.generation.0, "generation")?)
        .bind(to_i64(
            input.authority.process_incarnation.0,
            "process_incarnation",
        )?)
        .execute(&mut *tx.tx)
        .await?
        .rows_affected();
        if updated == 0 {
            tx.rollback().await?;
            return Ok(AuthorityOutcome::StaleAuthority);
        }
        let attempts_updated = sqlx::query(
            "UPDATE workflow_attempts
             SET status = 'AuthorityLost'
             WHERE workflow_id = ?1 AND attempt_id = ?2 AND effect_id = ?3
               AND declared_workflow_version = ?4 AND generation = ?5
               AND process_incarnation = ?6 AND status IN ('Begun', 'ObservationRecorded')",
        )
        .bind(to_i64(input.authority.workflow_id.0, "workflow_id")?)
        .bind(to_i64(input.authority.attempt_id.0, "attempt_id")?)
        .bind(to_i64(input.authority.effect_id.0, "effect_id")?)
        .bind(to_i64(
            input.authority.declared_workflow_version.0,
            "declared_workflow_version",
        )?)
        .bind(to_i64(input.authority.generation.0, "generation")?)
        .bind(to_i64(
            input.authority.process_incarnation.0,
            "process_incarnation",
        )?)
        .execute(&mut *tx.tx)
        .await?
        .rows_affected();
        let effects_updated = sqlx::query(
            "UPDATE workflow_effects
             SET status = 'Eligible'
             WHERE workflow_id = ?1 AND effect_id = ?2
               AND declared_workflow_version = ?3 AND generation = ?4
               AND status = 'Executing'",
        )
        .bind(to_i64(input.authority.workflow_id.0, "workflow_id")?)
        .bind(to_i64(input.authority.effect_id.0, "effect_id")?)
        .bind(to_i64(
            input.authority.declared_workflow_version.0,
            "declared_workflow_version",
        )?)
        .bind(to_i64(input.authority.generation.0, "generation")?)
        .execute(&mut *tx.tx)
        .await?
        .rows_affected();
        if attempts_updated != 1 || effects_updated != 1 {
            tx.rollback().await?;
            return Ok(AuthorityOutcome::StaleAuthority);
        }
        tx.commit().await?;
        Ok(AuthorityOutcome::Authorized)
    }

    pub async fn load_active_runtime_turn(
        &self,
        conversation: &ConversationAuthority,
    ) -> DbResult<Option<DurableTurn>> {
        let mut tx =
            crate::settlement_acquire::begin_settlement_read(&self.pool, &self.pool_observer)
                .await?;
        let turn = load_active_runtime_turn_tx(&self.pool, &mut tx, conversation).await?;
        tx.rollback().await?;
        Ok(turn)
    }

    pub async fn list_discoverable_accepted_turns(
        &self,
        conversation: &ConversationAuthority,
    ) -> DbResult<Vec<(TurnAuthorityId, WorkflowId)>> {
        let rows = sqlx::query(
            "SELECT turn_id, workflow_id FROM durable_turns
             WHERE conversation_id = ?1 AND terminal_kind IS NULL AND workflow_id IS NOT NULL
             ORDER BY turn_id",
        )
        .bind(&conversation.0)
        .fetch_all(&self.pool)
        .await?;
        rows.into_iter()
            .map(|row| {
                Ok((
                    TurnAuthorityId(to_u64(row.get("turn_id"), "turn_id")?),
                    WorkflowId(to_u64(row.get("workflow_id"), "workflow_id")?),
                ))
            })
            .collect()
    }

    pub async fn list_discoverable_accepted_runtime_direct_turns(
        &self,
        cursor: Option<DirectTurnDiscoveryCursor>,
        limit: usize,
    ) -> DbResult<DiscoverableAcceptedTurnPage> {
        if limit == 0 {
            return Ok(DiscoverableAcceptedTurnPage {
                candidates: Vec::new(),
                next_cursor: cursor,
            });
        }
        let capped_limit = i64::try_from(limit).unwrap_or(i64::MAX);
        let (cursor_turn_id, cursor_workflow_id) = cursor.map_or((0_i64, 0_i64), |cursor| {
            (
                i64::try_from(cursor.turn_id.0).unwrap_or(i64::MAX),
                i64::try_from(cursor.workflow_id.0).unwrap_or(i64::MAX),
            )
        });
        let rows = sqlx::query(
            "SELECT durable_turns.turn_id, durable_turns.workflow_id,
                    durable_turns.conversation_id, durable_turns.prepared_fingerprint,
                    durable_turns.prepared_payload
             FROM durable_turns INDEXED BY durable_turns_one_live_owner
             JOIN conversations ON conversations.id = durable_turns.conversation_id
             JOIN product_conversations product
               ON product.id = conversations.product_conversation_id
             WHERE owns_conversation = 1
               AND disposition = 'Runtime'
               AND (
                 (product.kind = 'ordinary' AND product.ordinary_lifecycle = 'open'
                   AND (
                     conversations.runtime_role = 'sub_agent'
                     OR conversations.id = (
                       SELECT latest.id FROM conversations latest
                       WHERE latest.product_conversation_id = product.id
                         AND latest.runtime_role = 'user'
                         AND latest.parent_conversation_id IS NULL
                         AND latest.continued_in_conv_id IS NULL
                       ORDER BY latest.created_at DESC, latest.id DESC LIMIT 1
                     )
                   ))
                 OR (product.kind <> 'ordinary' AND conversations.archived = 0)
               )
               AND terminal_kind IS NULL
               AND canonical_message_id IS NULL
               AND workflow_id IS NOT NULL
               AND (durable_turns.turn_id > ?1 OR (durable_turns.turn_id = ?1 AND durable_turns.workflow_id > ?2))
             ORDER BY durable_turns.turn_id, durable_turns.workflow_id
             LIMIT ?3",
        )
        .bind(cursor_turn_id)
        .bind(cursor_workflow_id)
        .bind(capped_limit)
        .fetch_all(&self.pool)
        .await?;
        let next_cursor = rows
            .last()
            .map(|row| {
                Ok::<DirectTurnDiscoveryCursor, DbError>(DirectTurnDiscoveryCursor {
                    turn_id: TurnAuthorityId(to_u64(row.get("turn_id"), "turn_id")?),
                    workflow_id: WorkflowId(to_u64(row.get("workflow_id"), "workflow_id")?),
                })
            })
            .transpose()?;
        let mut out = Vec::with_capacity(rows.len());
        for row in rows {
            let turn_id = TurnAuthorityId(to_u64(row.get("turn_id"), "turn_id")?);
            let workflow_id = WorkflowId(to_u64(row.get("workflow_id"), "workflow_id")?);
            match load_prepared_turn_from_row(&self.pool, &row).await {
                Ok(prepared) => out.push(DiscoverableAcceptedTurn {
                    turn_id,
                    workflow_id,
                    conversation: ConversationAuthority(row.get("conversation_id")),
                    prepared,
                }),
                Err(error) => {
                    tracing::error!(turn_id = turn_id.0, workflow_id = workflow_id.0, error = %error, "quarantining corrupt direct-turn payload during discovery");
                    match self
                        .quarantine_corrupt_direct_turn(
                            turn_id,
                            format!("prepared payload cannot be decoded: {error}"),
                        )
                        .await
                    {
                        Ok(_) => {}
                        Err(quarantine_error) => tracing::error!(
                            turn_id = turn_id.0,
                            workflow_id = workflow_id.0,
                            error = %quarantine_error,
                            "failed to quarantine corrupt direct-turn payload"
                        ),
                    }
                }
            }
        }
        Ok(DiscoverableAcceptedTurnPage {
            candidates: out,
            next_cursor,
        })
    }

    pub async fn quarantine_corrupt_direct_turn(
        &self,
        turn_id: TurnAuthorityId,
        reason: String,
    ) -> DbResult<TurnStep> {
        let generation =
            sqlx::query_scalar::<_, i64>("SELECT generation FROM durable_turns WHERE turn_id = ?1")
                .bind(
                    i64::try_from(turn_id.0)
                        .map_err(|_| DbError::Serialization("turn id overflow".to_string()))?,
                )
                .fetch_one(&self.pool)
                .await?;
        self.terminate_authoritative_turn(TurnCommand::Fail {
            turn_id,
            expected_generation: u64::try_from(generation).map_err(|_| {
                DbError::Serialization("negative direct-turn generation".to_string())
            })?,
            reason,
        })
        .await
    }

    pub async fn preflight_direct_turn_materialization(
        &self,
        input: &PreflightDirectTurnMaterializationInput,
    ) -> DbResult<DirectTurnMaterializationEligibility> {
        let mut tx = self.begin_tx().await?;
        let eligibility = self
            .preflight_direct_turn_materialization_tx(&mut tx, input)
            .await?;
        tx.rollback().await?;
        Ok(eligibility)
    }

    async fn preflight_direct_turn_materialization_tx(
        &self,
        tx: &mut super::WorkflowTx<'_>,
        input: &PreflightDirectTurnMaterializationInput,
    ) -> DbResult<DirectTurnMaterializationEligibility> {
        let Some(row) = sqlx::query(
            "SELECT * FROM durable_turns
             WHERE turn_id = ?1 AND workflow_id = ?2 AND workflow_id IS NOT NULL",
        )
        .bind(to_i64(input.turn_id.0, "turn_id")?)
        .bind(to_i64(input.authority.workflow_id.0, "workflow_id")?)
        .fetch_optional(&mut *tx.tx)
        .await?
        else {
            return Ok(DirectTurnMaterializationEligibility::StaleAuthority);
        };
        let turn = row_to_turn_tx(&mut tx.tx, row).await?;
        let stored_prepared = load_prepared_payload_tx(&mut tx.tx, turn.id).await?;
        verify_prepared_payload(&turn, &stored_prepared, &input.prepared)?;
        if !matches!(turn.lifecycle, TurnLifecycle::Accepted { .. })
            || turn.generation != input.authority.generation.0
        {
            return Ok(DirectTurnMaterializationEligibility::StaleAuthority);
        }
        if let Materialization::Materialized { message_id } = &turn.materialization {
            let message = load_message_by_id_tx(&mut tx.tx, &message_id.0).await?;
            verify_existing_materialized_message_without_sequence(
                &message,
                &turn,
                &input.prepared,
            )?;
            return Ok(DirectTurnMaterializationEligibility::ExactReplay);
        }

        let Some(authority_row) = sqlx::query(
            "SELECT e.status AS effect_status, a.status AS attempt_status, l.lease_until
             FROM workflow_effects e
             JOIN workflow_attempts a
               ON a.workflow_id = e.workflow_id AND a.attempt_id = ?3
             LEFT JOIN workflow_reclaimable_leases l
               ON l.workflow_id = a.workflow_id AND l.attempt_id = a.attempt_id
             WHERE e.workflow_id = ?1 AND e.effect_id = ?2
               AND e.declared_workflow_version = ?4 AND e.generation = ?5
               AND a.effect_id = ?2 AND a.declared_workflow_version = ?4
               AND a.generation = ?5 AND a.process_incarnation = ?6",
        )
        .bind(to_i64(input.authority.workflow_id.0, "workflow_id")?)
        .bind(to_i64(input.authority.effect_id.0, "effect_id")?)
        .bind(to_i64(input.authority.attempt_id.0, "attempt_id")?)
        .bind(to_i64(
            input.authority.declared_workflow_version.0,
            "declared_workflow_version",
        )?)
        .bind(to_i64(input.authority.generation.0, "generation")?)
        .bind(to_i64(
            input.authority.process_incarnation.0,
            "process_incarnation",
        )?)
        .fetch_optional(&mut *tx.tx)
        .await?
        else {
            return Ok(DirectTurnMaterializationEligibility::StaleAuthority);
        };
        if authority_row.get::<String, _>("effect_status") != "Executing"
            || !matches!(
                authority_row.get::<String, _>("attempt_status").as_str(),
                "Begun" | "ObservationRecorded"
            )
            || authority_row
                .get::<Option<i64>, _>("lease_until")
                .and_then(|value| to_u64(value, "lease_until").ok())
                .is_none_or(|lease_until| !LeaseExpiry(lease_until).is_live_at(input.now))
        {
            return Ok(DirectTurnMaterializationEligibility::StaleAuthority);
        }
        Ok(DirectTurnMaterializationEligibility::Fresh)
    }

    pub async fn materialize_authoritative_turn(
        &self,
        input: &MaterializeAuthoritativeTurnInput,
    ) -> MaterializeAuthoritativeTurnResult {
        self.materialize_authoritative_turn_at_cut(input, TransactionCut::None)
            .await
    }

    async fn materialize_authoritative_turn_at_cut(
        &self,
        input: &MaterializeAuthoritativeTurnInput,
        cut: TransactionCut,
    ) -> MaterializeAuthoritativeTurnResult {
        match self
            .materialize_authoritative_turn_command(input, cut)
            .await
        {
            Ok(outcome) => crate::workflow::LocalAuthorityResult::DurableFactEstablished(outcome),
            Err(DbError::DirectTurnConflict(conflict)) => {
                crate::workflow::LocalAuthorityResult::DurableFactEstablished(
                    MaterializeAuthoritativeTurnOutcome::CommandRejected(conflict),
                )
            }
            Err(command_error) => {
                tracing::error!(
                    turn_id = input.turn_id.0,
                    workflow_id = input.authority.workflow_id.0,
                    error = %command_error,
                    "direct-turn materialization returned no typed result; classifying once"
                );
                match self
                    .classify_authoritative_turn_materialization(input)
                    .await
                {
                    Ok(outcome) => {
                        crate::workflow::LocalAuthorityResult::DurableFactEstablished(outcome)
                    }
                    Err(classification_error) => {
                        tracing::error!(
                            turn_id = input.turn_id.0,
                            workflow_id = input.authority.workflow_id.0,
                            error = %classification_error,
                            "direct-turn materialization durable fact remains unclassified"
                        );
                        crate::workflow::LocalAuthorityResult::DurableFactUnclassified
                    }
                }
            }
        }
    }

    async fn classify_authoritative_turn_materialization(
        &self,
        input: &MaterializeAuthoritativeTurnInput,
    ) -> DbResult<MaterializeAuthoritativeTurnOutcome> {
        let mut tx = self.begin_tx().await?;
        let outcome = self
            .classify_authoritative_turn_materialization_tx(&mut tx, input)
            .await;
        tx.rollback().await?;
        outcome
    }

    async fn classify_authoritative_turn_materialization_tx(
        &self,
        tx: &mut super::WorkflowTx<'_>,
        input: &MaterializeAuthoritativeTurnInput,
    ) -> DbResult<MaterializeAuthoritativeTurnOutcome> {
        let row = sqlx::query(
            "SELECT dt.conversation_id, dt.prepared_fingerprint, dt.generation,
                    dt.terminal_kind, dt.canonical_message_id,
                    c.state AS conversation_state,
                    EXISTS (
                        SELECT 1
                        FROM workflow_effects e
                        JOIN workflow_attempts a
                          ON a.workflow_id = e.workflow_id AND a.attempt_id = ?4
                        LEFT JOIN workflow_reclaimable_leases l
                          ON l.workflow_id = a.workflow_id AND l.attempt_id = a.attempt_id
                        WHERE e.workflow_id = ?2 AND e.effect_id = ?3
                          AND e.declared_workflow_version = ?5 AND e.generation = ?6
                          AND e.status = 'Executing'
                          AND a.effect_id = ?3 AND a.declared_workflow_version = ?5
                          AND a.generation = ?6 AND a.process_incarnation = ?7
                          AND a.status IN ('Begun', 'ObservationRecorded')
                          AND l.lease_until > ?8
                    ) AS authority_live,
                    EXISTS (
                        SELECT 1 FROM workflow_receipts r
                        JOIN workflow_deliveries d
                          ON d.workflow_id = r.workflow_id AND d.effect_id = r.effect_id
                        JOIN workflow_transitions t
                          ON t.workflow_id = r.workflow_id
                         AND t.transition_id = d.accepted_by_transition_id
                        WHERE r.workflow_id = ?2 AND r.effect_id = ?3
                          AND r.attempt_id = ?4 AND r.declared_workflow_version = ?5
                          AND r.generation = ?6 AND r.process_incarnation = ?7
                          AND d.status = 'Accepted'
                          AND d.runtime_acceptance_status = 'Accepted'
                          AND t.transition_id = ?9
                    ) AS materialization_committed,
                    m.message_id, m.sequence_id, m.message_type, m.content,
                    m.display_data, m.usage_data, m.created_at,
                    m.origin_kind, m.origin_product_conversation_id, m.origin_transcript_id, m.origin_subscription_event_id, m.origin_source_instance_id, m.origin_source_message_id, m.origin_source_tool_use_id, m.origin_slack_request_id, m.origin_reminder_id
             FROM durable_turns dt
             JOIN conversations c ON c.id = dt.conversation_id
             LEFT JOIN messages m ON m.message_id = dt.canonical_message_id
             WHERE dt.turn_id = ?1 AND dt.workflow_id = ?2",
        )
        .bind(to_i64(input.turn_id.0, "turn_id")?)
        .bind(to_i64(input.authority.workflow_id.0, "workflow_id")?)
        .bind(to_i64(input.authority.effect_id.0, "effect_id")?)
        .bind(to_i64(input.authority.attempt_id.0, "attempt_id")?)
        .bind(to_i64(
            input.authority.declared_workflow_version.0,
            "declared_workflow_version",
        )?)
        .bind(to_i64(input.authority.generation.0, "generation")?)
        .bind(to_i64(
            input.authority.process_incarnation.0,
            "process_incarnation",
        )?)
        .bind(to_i64(input.now.0, "now")?)
        .bind(to_i64(
            DIRECT_TURN_MATERIALIZED_TRANSITION_ID,
            "direct_turn_materialized_transition_id",
        )?)
        .fetch_optional(&mut *tx.tx)
        .await?;
        let Some(row) = row else {
            return Ok(MaterializeAuthoritativeTurnOutcome::StaleAuthority);
        };
        let conversation = ConversationAuthority(row.get("conversation_id"));
        let expected_prepared = PreparedTurn::from_exact_payload(
            &conversation,
            input
                .prepared
                .to_exact_bytes()
                .map_err(|error| DbError::Serialization(error.to_string()))?,
        );
        if row.get::<String, _>("prepared_fingerprint") != expected_prepared.fingerprint() {
            return Ok(MaterializeAuthoritativeTurnOutcome::CommandRejected(
                TurnConflict::PreparedSemanticsChanged {
                    authoritative_fingerprint: row.get("prepared_fingerprint"),
                },
            ));
        }
        let generation = to_u64(row.get("generation"), "generation")?;
        let canonical_message_id = row.get::<Option<String>, _>("canonical_message_id");
        if let Some(message_id) = canonical_message_id {
            if generation != input.authority.generation.0
                || row.get::<Option<String>, _>("terminal_kind").is_some()
                || row.get::<i64, _>("materialization_committed") == 0
            {
                return Err(DbError::Serialization(
                    "canonical direct-turn message exists without exact committed authority facts"
                        .to_string(),
                ));
            }
            let persisted_state: ConvState =
                serde_json::from_str(&row.get::<String, _>("conversation_state"))
                    .map_err(|error| DbError::Serialization(error.to_string()))?;
            if persisted_state != input.accepted_state {
                return Err(DbError::Serialization(
                    "materialized direct-turn projection does not match proposed state".to_string(),
                ));
            }
            let mut message = crate::parse_message_row(row).map_err(DbError::Sqlx)?;
            if message.message_id != message_id {
                return Err(DbError::Serialization(
                    "materialized direct-turn message identity mismatch".to_string(),
                ));
            }
            crate::message_attachments::hydrate(&mut tx.tx, std::slice::from_mut(&mut message))
                .await?;
            let expected_content = input.prepared.message_content_and_display_data();
            if message.conversation_id != conversation.0
                || message.origin != input.prepared.submitted.origin
                || message.content != expected_content.0
                || message.display_data != expected_content.1
            {
                return Err(DbError::Serialization(
                    "materialized direct-turn canonical message payload mismatch".to_string(),
                ));
            }
            return Ok(MaterializeAuthoritativeTurnOutcome::ClassifiedCommitted(
                AuthoritativeTurnMaterialization {
                    message: Box::new(message),
                    turn_id: input.turn_id,
                    generation,
                },
            ));
        }
        let persisted_state: ConvState =
            serde_json::from_str(&row.get::<String, _>("conversation_state"))
                .map_err(|error| DbError::Serialization(error.to_string()))?;
        if persisted_state == input.accepted_state {
            return Err(DbError::Serialization(
                "proposed direct-turn state exists without canonical materialization".to_string(),
            ));
        }
        if generation == input.authority.generation.0
            && row.get::<Option<String>, _>("terminal_kind").is_none()
            && row.get::<i64, _>("authority_live") != 0
        {
            Ok(MaterializeAuthoritativeTurnOutcome::NotCommitted)
        } else {
            Ok(MaterializeAuthoritativeTurnOutcome::StaleAuthority)
        }
    }

    async fn materialize_authoritative_turn_command(
        &self,
        input: &MaterializeAuthoritativeTurnInput,
        cut: TransactionCut,
    ) -> DbResult<MaterializeAuthoritativeTurnOutcome> {
        let mut tx = self.begin_immediate_tx().await?;
        let turn_id = input.turn_id;
        let turn =
            load_turn_for_workflow_tx(&self.pool, &mut tx.tx, turn_id, input.authority.workflow_id)
                .await?
                .ok_or_else(|| conflict(TurnConflict::UnknownTurn))?;
        let stored_prepared = load_prepared_payload_tx(&mut tx.tx, turn.id).await?;
        verify_prepared_payload(&turn, &stored_prepared, &input.prepared)?;
        let canonical_message_id = canonical_message_id_for_turn(&turn, &input.prepared);
        let mut model =
            phoenix_workflow::DurableTurnModel::from_turns([turn.clone()]).map_err(conflict)?;
        let step = model
            .apply(TurnCommand::Materialize {
                turn_id,
                expected_generation: input.authority.generation.0,
                message_id: canonical_message_id.clone(),
            })
            .map_err(conflict)?;
        if matches!(step.outcome, TurnOutcome::MaterializationReplay { .. }) {
            let existing = load_message_by_id_tx(&mut tx.tx, &canonical_message_id.0).await?;
            verify_existing_materialized_message_without_sequence(
                &existing,
                &turn,
                &input.prepared,
            )?;
            tx.rollback().await?;
            return Ok(MaterializeAuthoritativeTurnOutcome::ExactReplay(
                AuthoritativeTurnMaterialization {
                    message: Box::new(existing),
                    turn_id: turn.id,
                    generation: turn.generation,
                },
            ));
        }
        let receipt_id = next_workflow_sequence_tx(&mut tx, input.authority.workflow_id, "receipt")
            .await
            .map(ReceiptId)?;
        let delivery_id =
            next_workflow_sequence_tx(&mut tx, input.authority.workflow_id, "delivery")
                .await
                .map(DeliveryId)?;
        let acceptance = tx
            .accept_receipt_and_delivery(&super::AcceptReceiptInput {
                authority: input.authority.clone(),
                receipt_id,
                delivery_id,
                attempt_id: Some(input.authority.attempt_id),
                origin: phoenix_workflow::ReceiptOrigin::Execution,
                receipt_codec: local_codec_owned(&direct_turn_profile::receipt_codec()),
                receipt_payload: serde_json::to_vec(&direct_turn_profile::DirectTurnReceipt {
                    turn_id: turn_id.0,
                    canonical_message_id: canonical_message_id.0.clone(),
                })
                .map_err(|e| DbError::Serialization(format!("encode direct-turn receipt: {e}")))?,
                receipt_event_codec: local_codec_owned(&direct_turn_profile::receipt_event_codec()),
                receipt_event_payload: serde_json::to_vec(
                    &direct_turn_profile::DirectTurnReceiptEvent::Materialized {
                        canonical_message_id: canonical_message_id.0.clone(),
                    },
                )
                .map_err(|e| {
                    DbError::Serialization(format!("encode direct-turn receipt event: {e}"))
                })?,
                receipt_event_requires_runtime_acceptance: true,
                request_runtime_acceptance_for_cancellation: false,
            })
            .await?;
        if acceptance.outcome != AuthorityOutcome::Authorized {
            tx.rollback().await?;
            return Ok(MaterializeAuthoritativeTurnOutcome::StaleAuthority);
        }
        let message = insert_canonical_message_tx(
            &mut tx,
            &turn,
            &canonical_message_id,
            input.sequence_id,
            input.created_at,
            &input.prepared,
        )
        .await?;
        let updated = sqlx::query(
            "UPDATE durable_turns SET canonical_message_id = ?2, materialized = 1
                 WHERE turn_id = ?1 AND generation = ?3 AND terminal_kind IS NULL
                   AND canonical_message_id IS NULL AND workflow_id = ?4",
        )
        .bind(to_i64(turn_id.0, "turn_id")?)
        .bind(&message.message_id)
        .bind(to_i64(input.authority.generation.0, "generation")?)
        .bind(to_i64(input.authority.workflow_id.0, "workflow_id")?)
        .execute(&mut *tx.tx)
        .await
        .map_err(map_constraint)?
        .rows_affected();
        if updated != 1 {
            tx.rollback().await?;
            return Err(conflict(TurnConflict::StaleGeneration {
                actual: turn.generation,
            }));
        }
        update_conversation_state_for_adoption_tx(&mut tx, &turn.conversation, input).await?;
        if matches!(step.outcome, TurnOutcome::Materialized { .. }) {
            let snapshot = direct_turn_profile::DirectTurnSnapshot { turn_id: turn_id.0 };
            let delivered = direct_turn_profile::DirectTurnReceiptEvent::Materialized {
                canonical_message_id: canonical_message_id.0.clone(),
            };
            let event = direct_turn_profile::DirectTurnEvent::Delivered(delivered);
            let event_codec = local_codec_owned(&direct_turn_profile::event_codec());
            let snapshot_codec = local_codec_owned(&direct_turn_profile::snapshot_codec());
            let event_payload = serde_json::to_vec(&event).map_err(|error| {
                DbError::Serialization(format!("encode direct-turn delivered event: {error}"))
            })?;
            let snapshot_payload = serde_json::to_vec(&snapshot).map_err(|error| {
                DbError::Serialization(format!("encode direct-turn snapshot: {error}"))
            })?;
            let outcome = tx
                .resolve_deliveries_exact(DeliveryResolutionPlan {
                    workflow_id: input.authority.workflow_id,
                    expected_version: input.authority.declared_workflow_version,
                    transition_id: phoenix_workflow::TransitionId(
                        DIRECT_TURN_MATERIALIZED_TRANSITION_ID,
                    ),
                    generation: input.authority.generation,
                    next_status: WorkflowStatus::Active,
                    event_codec: &event_codec,
                    event_payload: &event_payload,
                    next_snapshot_codec: &snapshot_codec,
                    next_snapshot_payload: &snapshot_payload,
                    committed_at: input.now,
                    exact_delivery_ids: &[delivery_id],
                    decision: DeliveryResolutionDecision::Accept,
                })
                .await?;
            if outcome != phoenix_workflow::CommitOutcome::Committed {
                tx.rollback().await?;
                return Err(DbError::Serialization(format!(
                    "direct-turn runtime acceptance was rejected: {outcome:?}"
                )));
            }
        }
        let canonical_turn =
            load_turn_for_workflow_tx(&self.pool, &mut tx.tx, turn_id, input.authority.workflow_id)
                .await?
                .ok_or_else(|| {
                    DbError::Serialization("direct-turn missing after materialization".to_string())
                })?;
        let outcome =
            MaterializeAuthoritativeTurnOutcome::Materialized(AuthoritativeTurnMaterialization {
                message: Box::new(message),
                turn_id: canonical_turn.id,
                generation: canonical_turn.generation,
            });
        finish_workflow_transaction_at_cut(tx, cut).await?;
        Ok(outcome)
    }

    pub async fn admit_managed_file_effect(
        &self,
        input: &ManagedFileEffectAdmission<'_>,
    ) -> DbResult<bool> {
        let authority = input.authority;
        let result = sqlx::query(
            "INSERT OR IGNORE INTO managed_direct_turn_file_effects
             (effect_token, request_id, conversation_id, turn_id, workflow_id,
              workflow_version, generation, effect_id, attempt_id, process_incarnation,
              tool_use_id, checkout_path, checkout_identity, leaf_name, content_sha256, content_length, outcome)
             SELECT ?1, ?2, ?3, dt.turn_id, dt.workflow_id, ?6, dt.generation, ?8, ?9,
                    ?10, ?11, ?12, ?13, ?14, ?16, ?17, 'admitted'
             FROM durable_turns dt
             JOIN conversations conversation ON conversation.id = dt.conversation_id
             JOIN product_conversations product ON product.id = conversation.product_conversation_id AND product.kind = 'ordinary' AND product.ordinary_lifecycle = 'open'
             JOIN private_project_followup_turns private ON private.turn_id = dt.turn_id
             JOIN product_creation_jobs j ON j.request_id = ?2 AND j.published_conversation_id = dt.conversation_id AND j.status = 'published'
             JOIN managed_project_members member ON member.request_id = j.request_id
             JOIN product_creation_projects project ON project.request_id = j.request_id
             JOIN product_creation_project_roots captured ON captured.request_id = j.request_id AND captured.ordinal = ?18 AND captured.kind = 'git_checkout'
             LEFT JOIN product_creation_project_root_starts root ON root.request_id = captured.request_id AND root.ordinal = captured.ordinal
             LEFT JOIN product_creation_resource_reservations reservation ON reservation.id = root.reservation_id AND reservation.request_id = j.request_id AND reservation.status = 'present'
             LEFT JOIN product_creation_project_physical_evidence physical ON physical.reservation_id = reservation.id
             JOIN workflow_receipts receipt ON receipt.workflow_id = dt.workflow_id AND receipt.effect_id = ?8
             JOIN workflow_deliveries delivery ON delivery.workflow_id = receipt.workflow_id AND delivery.effect_id = receipt.effect_id
             JOIN workflow_transitions transition ON transition.workflow_id = delivery.workflow_id AND transition.transition_id = delivery.accepted_by_transition_id
             WHERE dt.turn_id = ?4 AND dt.workflow_id = ?5 AND dt.conversation_id = ?3
               AND dt.generation = ?7 AND dt.owns_conversation = 1 AND dt.terminal_kind IS NULL AND dt.canonical_message_id IS NOT NULL
               AND dt.canonical_message_id = (SELECT message_id FROM messages WHERE conversation_id = ?3 AND message_type IN ('user', 'skill') ORDER BY sequence_id DESC LIMIT 1)
               AND NOT EXISTS (SELECT 1 FROM steering_messages WHERE conversation_id = ?3)
               AND ((project.git_policy='managed' AND reservation.resource_identity = ?12 AND physical.checkout_identity = ?13)
                 OR (project.git_policy='direct' AND captured.resolved_path = ?12 AND captured.checkout_identity = ?13
                     AND EXISTS (SELECT 1 FROM project_supplied_preparations supplied JOIN valid_project_workspace_bindings binding ON binding.request_id=supplied.request_id WHERE supplied.request_id=j.request_id)))
               AND NOT EXISTS (SELECT 1 FROM managed_direct_turn_edits edit WHERE (edit.checkout_identity = ?13 AND edit.outcome IN ('admitted','uncertain')) OR (edit.conversation_id = ?3 AND edit.turn_id = ?4 AND edit.tool_use_id = ?11))
               AND receipt.attempt_id = ?9 AND receipt.generation = ?7 AND receipt.declared_workflow_version = ?6 AND receipt.process_incarnation = ?10
               AND delivery.status = 'Accepted' AND delivery.runtime_acceptance_status = 'Accepted' AND transition.transition_id = ?15",
        )
        .bind(input.token).bind(input.request_id).bind(input.conversation_id)
        .bind(to_i64(input.turn_id.0, "turn_id")?)
        .bind(to_i64(authority.workflow_id.0, "workflow_id")?)
        .bind(to_i64(authority.declared_workflow_version.0, "workflow_version")?)
        .bind(to_i64(authority.generation.0, "generation")?)
        .bind(to_i64(authority.effect_id.0, "effect_id")?)
        .bind(to_i64(authority.attempt_id.0, "attempt_id")?)
        .bind(to_i64(authority.process_incarnation.0, "process_incarnation")?)
        .bind(input.tool_use_id).bind(input.checkout_path).bind(input.checkout_identity).bind(input.leaf_name)
        .bind(to_i64(DIRECT_TURN_MATERIALIZED_TRANSITION_ID, "transition_id")?)
        .bind(input.content_sha256)
        .bind(to_i64(input.content_length, "content_length")?)
        .bind(input.checkout_ordinal)
        .execute(&self.pool).await?;
        Ok(result.rows_affected() == 1)
    }

    pub async fn admit_managed_edit(&self, input: &ManagedEditAdmission<'_>) -> DbResult<bool> {
        let effect = &input.effect;
        let authority = effect.authority;
        let result = sqlx::query(
            "INSERT OR IGNORE INTO managed_direct_turn_edits
             (effect_token, request_id, conversation_id, turn_id, workflow_id,
              workflow_version, generation, effect_id, attempt_id, process_incarnation,
              tool_use_id, checkout_path, checkout_identity, leaf_name, replacement_sha256, replacement_length, custody_workspace, custody_workspace_identity, expected_sha256, expected_length, outcome)
             SELECT ?1, ?2, ?3, dt.turn_id, dt.workflow_id, ?6, dt.generation, ?8, ?9,
                    ?10, ?11, ?12, ?13, ?14, ?16, ?17, ?18, ?19, ?20, ?21, 'admitted'
             FROM durable_turns dt
             JOIN conversations conversation ON conversation.id = dt.conversation_id
             JOIN product_conversations product ON product.id = conversation.product_conversation_id AND product.kind = 'ordinary' AND product.ordinary_lifecycle = 'open'
             JOIN private_project_followup_turns private ON private.turn_id = dt.turn_id
             JOIN product_creation_jobs j ON j.request_id = ?2 AND j.published_conversation_id = dt.conversation_id AND j.status = 'published'
             JOIN managed_project_members member ON member.request_id = j.request_id
             JOIN product_creation_projects project ON project.request_id = j.request_id
             JOIN product_creation_project_roots captured ON captured.request_id = j.request_id AND captured.ordinal = ?22 AND captured.kind = 'git_checkout'
             LEFT JOIN product_creation_project_root_starts root ON root.request_id = captured.request_id AND root.ordinal = captured.ordinal
             LEFT JOIN product_creation_resource_reservations reservation ON reservation.id = root.reservation_id AND reservation.request_id = j.request_id AND reservation.status = 'present'
             LEFT JOIN product_creation_project_physical_evidence physical ON physical.reservation_id = reservation.id
             JOIN workflow_receipts receipt ON receipt.workflow_id = dt.workflow_id AND receipt.effect_id = ?8
             JOIN workflow_deliveries delivery ON delivery.workflow_id = receipt.workflow_id AND delivery.effect_id = receipt.effect_id
             JOIN workflow_transitions transition ON transition.workflow_id = delivery.workflow_id AND transition.transition_id = delivery.accepted_by_transition_id
             WHERE dt.turn_id = ?4 AND dt.workflow_id = ?5 AND dt.conversation_id = ?3
               AND dt.generation = ?7 AND dt.owns_conversation = 1 AND dt.terminal_kind IS NULL AND dt.canonical_message_id IS NOT NULL
               AND dt.canonical_message_id = (SELECT message_id FROM messages WHERE conversation_id = ?3 AND message_type IN ('user', 'skill') ORDER BY sequence_id DESC LIMIT 1)
               AND NOT EXISTS (SELECT 1 FROM steering_messages WHERE conversation_id = ?3)
               AND ((project.git_policy='managed' AND reservation.resource_identity = ?12 AND physical.checkout_identity = ?13)
                 OR (project.git_policy='direct' AND captured.resolved_path = ?12 AND captured.checkout_identity = ?13
                     AND EXISTS (SELECT 1 FROM project_supplied_preparations supplied JOIN valid_project_workspace_bindings binding ON binding.request_id=supplied.request_id WHERE supplied.request_id=j.request_id)))
               AND NOT EXISTS (SELECT 1 FROM managed_direct_turn_file_effects effect WHERE (effect.checkout_identity = ?13 AND effect.outcome IN ('admitted','uncertain')) OR (effect.conversation_id = ?3 AND effect.turn_id = ?4 AND effect.tool_use_id = ?11))
               AND ((project.git_policy='managed' AND EXISTS (SELECT 1 FROM project_parent_first_preparations prep WHERE prep.request_id = j.request_id AND ((prep.checkout_is_root=0 AND prep.destination = ?18 AND prep.directory_identity = ?19) OR (prep.checkout_is_root=1 AND prep.destination || '-custody' = ?18 AND prep.custody_identity = ?19))))
                 OR (project.git_policy='direct' AND EXISTS (SELECT 1 FROM project_supplied_preparations prep WHERE prep.request_id=j.request_id AND ((prep.directory_identity IS NOT NULL AND prep.destination=?18 AND prep.directory_identity=?19) OR (prep.custody_identity IS NOT NULL AND prep.custody_destination=?18 AND prep.custody_identity=?19)))))
               AND receipt.attempt_id = ?9 AND receipt.generation = ?7 AND receipt.declared_workflow_version = ?6 AND receipt.process_incarnation = ?10
               AND delivery.status = 'Accepted' AND delivery.runtime_acceptance_status = 'Accepted' AND transition.transition_id = ?15",
        )
        .bind(effect.token).bind(effect.request_id).bind(effect.conversation_id)
        .bind(to_i64(effect.turn_id.0, "turn_id")?)
        .bind(to_i64(authority.workflow_id.0, "workflow_id")?)
        .bind(to_i64(authority.declared_workflow_version.0, "workflow_version")?)
        .bind(to_i64(authority.generation.0, "generation")?)
        .bind(to_i64(authority.effect_id.0, "effect_id")?)
        .bind(to_i64(authority.attempt_id.0, "attempt_id")?)
        .bind(to_i64(authority.process_incarnation.0, "process_incarnation")?)
        .bind(effect.tool_use_id).bind(effect.checkout_path).bind(effect.checkout_identity).bind(effect.leaf_name)
        .bind(to_i64(DIRECT_TURN_MATERIALIZED_TRANSITION_ID, "transition_id")?)
        .bind(effect.content_sha256)
        .bind(to_i64(effect.content_length, "content_length")?)
        .bind(input.custody_workspace).bind(input.custody_workspace_identity).bind(input.expected_sha256)
        .bind(to_i64(input.expected_length, "expected_length")?)
        .bind(effect.checkout_ordinal)
        .execute(&self.pool).await?;
        Ok(result.rows_affected() == 1)
    }

    pub async fn managed_edit_workspace(
        &self,
        request_id: &str,
    ) -> DbResult<Option<(String, String)>> {
        Ok(sqlx::query_as("SELECT destination,directory_identity FROM project_parent_first_preparations WHERE request_id=?1 AND checkout_is_root=0 AND directory_identity IS NOT NULL")
            .bind(request_id).fetch_optional(&self.pool).await?)
    }

    pub async fn admit_managed_edit_authoritative(
        &self,
        input: &ManagedEditAdmission<'_>,
    ) -> super::LocalAuthorityResult<bool> {
        classify_managed_admission(self.admit_managed_edit(input).await)
    }

    pub async fn managed_edit_blocker(
        &self,
        checkout_identity: &str,
    ) -> DbResult<Option<(String, String, String, String)>> {
        Ok(sqlx::query_as("SELECT effect_token,custody_workspace,custody_workspace_identity,outcome FROM managed_direct_turn_edits WHERE checkout_identity=?1 AND outcome IN ('admitted','uncertain') LIMIT 1")
            .bind(checkout_identity).fetch_optional(&self.pool).await?)
    }

    pub async fn settle_managed_edit_authoritative(
        &self,
        token: &str,
        outcome: ManagedEditOutcome<'_>,
    ) -> super::LocalAuthorityResult<()> {
        let (code, detail) = match outcome {
            ManagedEditOutcome::Refused(detail) => ("refused", Some(detail)),
            ManagedEditOutcome::Exchanged => ("exchanged", None),
            ManagedEditOutcome::Conflict(detail) => ("conflict", Some(detail)),
            ManagedEditOutcome::Uncertain(detail) => ("uncertain", Some(detail)),
        };
        let result = sqlx::query("UPDATE managed_direct_turn_edits SET outcome = ?2, detail = ?3 WHERE effect_token = ?1 AND outcome = 'admitted'")
            .bind(token).bind(code).bind(detail).execute(&self.pool).await.map(|result| result.rows_affected() == 1).map_err(Into::into);
        classify_managed_settlement(result)
    }

    pub async fn admit_managed_file_effect_authoritative(
        &self,
        input: &ManagedFileEffectAdmission<'_>,
    ) -> super::LocalAuthorityResult<bool> {
        classify_managed_admission(self.admit_managed_file_effect(input).await)
    }

    pub async fn settle_managed_file_effect_authoritative(
        &self,
        token: &str,
        outcome: ManagedFileEffectOutcome<'_>,
    ) -> super::LocalAuthorityResult<()> {
        classify_managed_settlement(self.settle_managed_file_effect(token, outcome).await)
    }

    pub async fn managed_file_effect_blocker(
        &self,
        checkout_identity: &str,
        conversation_id: &str,
        turn_id: TurnAuthorityId,
        tool_use_id: &str,
        leaf_name: &str,
    ) -> DbResult<Option<(String, String, String, String)>> {
        Ok(sqlx::query_as(
            "SELECT effect_token, checkout_path, leaf_name, outcome FROM managed_direct_turn_file_effects
             WHERE (conversation_id = ?1 AND turn_id = ?2 AND tool_use_id = ?3)
                OR (checkout_identity = ?4 AND (outcome IN ('admitted', 'uncertain') OR (leaf_name = ?5 AND outcome = 'created')))
             ORDER BY CASE WHEN outcome IN ('admitted', 'uncertain') THEN 0 ELSE 1 END LIMIT 1",
        )
        .bind(conversation_id)
        .bind(to_i64(turn_id.0, "turn_id")?)
        .bind(tool_use_id)
        .bind(checkout_identity)
        .bind(leaf_name)
        .fetch_optional(&self.pool)
        .await?)
    }

    pub async fn settle_managed_file_effect(
        &self,
        token: &str,
        outcome: ManagedFileEffectOutcome<'_>,
    ) -> DbResult<bool> {
        let (code, detail) = match outcome {
            ManagedFileEffectOutcome::Created => ("created", None),
            ManagedFileEffectOutcome::Refused(detail) => ("refused", Some(detail)),
            ManagedFileEffectOutcome::Uncertain(detail) => ("uncertain", Some(detail)),
        };
        let result = sqlx::query("UPDATE managed_direct_turn_file_effects SET outcome = ?2, detail = ?3 WHERE effect_token = ?1 AND outcome = 'admitted'")
            .bind(token).bind(code).bind(detail).execute(&self.pool).await?;
        Ok(result.rows_affected() == 1)
    }

    pub async fn adopted_direct_turn_attempt_is_active(
        &self,
        turn_id: TurnAuthorityId,
        authority: &LocalAttemptAuthority,
    ) -> DbResult<bool> {
        let active: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM durable_turns dt
             JOIN workflow_receipts r ON r.workflow_id = dt.workflow_id
             JOIN workflow_deliveries d ON d.workflow_id = r.workflow_id AND d.effect_id = r.effect_id
             JOIN workflow_transitions t ON t.workflow_id = d.workflow_id AND t.transition_id = d.accepted_by_transition_id
             WHERE dt.turn_id = ?1 AND dt.workflow_id = ?2 AND dt.generation = ?5
               AND dt.owns_conversation = 1 AND dt.terminal_kind IS NULL AND dt.canonical_message_id IS NOT NULL
               AND r.effect_id = ?3 AND r.attempt_id = ?4 AND r.generation = ?5
               AND r.declared_workflow_version = ?6 AND r.process_incarnation = ?7
               AND d.status = 'Accepted' AND d.runtime_acceptance_status = 'Accepted'
               AND t.transition_id = ?8)",
        )
        .bind(to_i64(turn_id.0, "turn_id")?)
        .bind(to_i64(authority.workflow_id.0, "workflow_id")?)
        .bind(to_i64(authority.effect_id.0, "effect_id")?)
        .bind(to_i64(authority.attempt_id.0, "attempt_id")?)
        .bind(to_i64(authority.generation.0, "generation")?)
        .bind(to_i64(authority.declared_workflow_version.0, "declared_workflow_version")?)
        .bind(to_i64(authority.process_incarnation.0, "process_incarnation")?)
        .bind(to_i64(DIRECT_TURN_MATERIALIZED_TRANSITION_ID, "transition_id")?)
        .fetch_one(&self.pool)
        .await?;
        Ok(active)
    }

    pub async fn local_attempt_authority_is_live(
        &self,
        authority: &LocalAttemptAuthority,
    ) -> DbResult<bool> {
        let now = terminal_commit_timestamp();
        let live: i64 = sqlx::query_scalar(
            "SELECT EXISTS (
                SELECT 1
                FROM workflow_effects e
                JOIN workflows w ON w.workflow_id = e.workflow_id
                JOIN workflow_attempts a
                  ON a.workflow_id = e.workflow_id AND a.attempt_id = ?2
                JOIN workflow_reclaimable_leases l
                  ON l.workflow_id = a.workflow_id AND l.attempt_id = a.attempt_id
                WHERE e.workflow_id = ?1 AND e.effect_id = ?3
                  AND e.declared_workflow_version = ?4 AND e.generation = ?5
                  AND e.status = 'Executing'
                  AND w.version = ?4 AND w.generation = ?5 AND w.status = 'Active'
                  AND a.effect_id = ?3 AND a.declared_workflow_version = ?4
                  AND a.generation = ?5 AND a.process_incarnation = ?6
                  AND a.status IN ('Begun', 'ObservationRecorded')
                  AND l.lease_until > ?7
            )",
        )
        .bind(to_i64(authority.workflow_id.0, "workflow_id")?)
        .bind(to_i64(authority.attempt_id.0, "attempt_id")?)
        .bind(to_i64(authority.effect_id.0, "effect_id")?)
        .bind(to_i64(
            authority.declared_workflow_version.0,
            "declared_workflow_version",
        )?)
        .bind(to_i64(authority.generation.0, "generation")?)
        .bind(to_i64(
            authority.process_incarnation.0,
            "process_incarnation",
        )?)
        .bind(to_i64(now.0, "now")?)
        .fetch_one(&self.pool)
        .await?;
        Ok(live != 0)
    }

    pub async fn cancel_unbound_private_followup(
        &self,
        input: &CancelUnboundPrivateFollowupInput,
    ) -> DbResult<CancelUnboundPrivateFollowupOutcome> {
        let mut tx = self.begin_immediate_tx().await?;
        let now = terminal_commit_timestamp();
        let turn_id = to_i64(input.turn_id.0, "turn_id")?;
        let authority = &input.authority;
        let row = sqlx::query(
            "SELECT dt.generation, dt.terminal_kind, dt.canonical_message_id,
                    dt.disposition, dt.owns_conversation, dt.materialized,
                    EXISTS (SELECT 1 FROM private_project_followup_turns p
                            WHERE p.turn_id = dt.turn_id) AS private_marker,
                    EXISTS (
                        SELECT 1 FROM workflow_effects e
                        JOIN workflows w ON w.workflow_id = e.workflow_id
                        JOIN workflow_attempts a
                          ON a.workflow_id = e.workflow_id AND a.attempt_id = ?5
                        JOIN workflow_reclaimable_leases l
                          ON l.workflow_id = a.workflow_id AND l.attempt_id = a.attempt_id
                        WHERE e.workflow_id = ?2 AND e.effect_id = ?4
                          AND e.declared_workflow_version = ?3 AND e.generation = ?6
                          AND e.status = 'Executing'
                          AND w.version = ?3 AND w.generation = ?6 AND w.status = 'Active'
                          AND a.effect_id = ?4 AND a.declared_workflow_version = ?3
                          AND a.generation = ?6 AND a.process_incarnation = ?7
                          AND a.status IN ('Begun', 'ObservationRecorded')
                          AND l.lease_until > ?8
                    ) AS authority_live
             FROM durable_turns dt
             WHERE dt.turn_id = ?1 AND dt.workflow_id = ?2",
        )
        .bind(turn_id)
        .bind(to_i64(authority.workflow_id.0, "workflow_id")?)
        .bind(to_i64(
            authority.declared_workflow_version.0,
            "declared_workflow_version",
        )?)
        .bind(to_i64(authority.effect_id.0, "effect_id")?)
        .bind(to_i64(authority.attempt_id.0, "attempt_id")?)
        .bind(to_i64(authority.generation.0, "generation")?)
        .bind(to_i64(
            authority.process_incarnation.0,
            "process_incarnation",
        )?)
        .bind(to_i64(now.0, "now")?)
        .fetch_optional(&mut *tx.tx)
        .await?;
        let Some(row) = row else {
            tx.rollback().await?;
            return Ok(CancelUnboundPrivateFollowupOutcome::StaleAuthority);
        };
        if row.get::<i64, _>("private_marker") == 0 {
            tx.rollback().await?;
            return Ok(CancelUnboundPrivateFollowupOutcome::NotPrivate);
        }
        if row.get::<Option<String>, _>("terminal_kind").is_some() {
            tx.rollback().await?;
            return Ok(CancelUnboundPrivateFollowupOutcome::Terminal);
        }
        if row
            .get::<Option<String>, _>("canonical_message_id")
            .is_some()
            || row.get::<i64, _>("materialized") != 0
        {
            tx.rollback().await?;
            return Ok(CancelUnboundPrivateFollowupOutcome::Materialized);
        }
        if row.get::<i64, _>("generation") != to_i64(authority.generation.0, "generation")?
            || row.get::<String, _>("disposition") != "Runtime"
            || row.get::<i64, _>("owns_conversation") == 0
            || row.get::<i64, _>("authority_live") == 0
        {
            tx.rollback().await?;
            return Ok(CancelUnboundPrivateFollowupOutcome::StaleAuthority);
        }
        let command = TurnCommand::Cancel {
            turn_id: input.turn_id,
            expected_generation: authority.generation.0,
        };
        let terminal_input = TerminalizeAuthoritativeTurnInput {
            command,
            projection: None,
            provider_replay_settlement:
                phoenix_core::domain::provider_replay::ProviderReplaySettlement::Preserve,
        };
        let step = self
            .terminalize_authoritative_turn_in_tx(&mut tx, &terminal_input)
            .await?;
        let cancelled = matches!(
            step.outcome,
            TurnOutcome::Terminal {
                terminal: TurnTerminal::Cancelled | TurnTerminal::CancelledWithSource { .. },
                ..
            } | TurnOutcome::TerminalReplay {
                terminal: TurnTerminal::Cancelled | TurnTerminal::CancelledWithSource { .. },
                ..
            }
        );
        if !cancelled {
            return Err(DbError::Serialization(
                "private follow-up cancellation produced a non-cancelled terminal outcome".into(),
            ));
        }
        tx.commit().await?;
        Ok(CancelUnboundPrivateFollowupOutcome::Cancelled)
    }

    pub async fn terminate_authoritative_turn(&self, command: TurnCommand) -> DbResult<TurnStep> {
        self.terminalize_authoritative_turn(&TerminalizeAuthoritativeTurnInput {
            command,
            projection: None,
            provider_replay_settlement:
                phoenix_core::domain::provider_replay::ProviderReplaySettlement::Preserve,
        })
        .await
    }

    pub async fn terminalize_authoritative_turn(
        &self,
        input: &TerminalizeAuthoritativeTurnInput,
    ) -> DbResult<TurnStep> {
        match self
            .terminalize_authoritative_turn_with_occurrence_at_cut(
                input,
                None,
                None,
                TransactionCut::None,
            )
            .await?
        {
            TerminalizeAuthoritativeTurnOutcome::Settled(step) => Ok(step),
            TerminalizeAuthoritativeTurnOutcome::OccurrenceChanged => {
                unreachable!("settlement without an occurrence identity cannot become stale")
            }
        }
    }

    pub async fn terminalize_authoritative_turn_with_occurrence(
        &self,
        input: &TerminalizeAuthoritativeTurnInput,
        execution_occurrence_message_id: Option<&str>,
    ) -> DbResult<TurnStep> {
        match self
            .terminalize_authoritative_turn_with_occurrence_at_cut(
                input,
                execution_occurrence_message_id,
                None,
                TransactionCut::None,
            )
            .await?
        {
            TerminalizeAuthoritativeTurnOutcome::Settled(step) => Ok(step),
            TerminalizeAuthoritativeTurnOutcome::OccurrenceChanged => {
                unreachable!("unfenced occurrence settlement cannot become stale")
            }
        }
    }

    pub async fn terminalize_authoritative_turn_if_occurrence_unchanged(
        &self,
        input: &TerminalizeAuthoritativeTurnInput,
        expectation: ExecutionOccurrenceExpectation<'_>,
    ) -> DbResult<TerminalizeAuthoritativeTurnOutcome> {
        let execution_occurrence_message_id = match expectation {
            ExecutionOccurrenceExpectation::Absent => None,
            ExecutionOccurrenceExpectation::Exact(message_id) => Some(message_id),
        };
        self.terminalize_authoritative_turn_with_occurrence_at_cut(
            input,
            execution_occurrence_message_id,
            Some(expectation),
            TransactionCut::None,
        )
        .await
    }

    pub async fn settle_failed_continuation_start_atomically(
        &self,
        input: &AtomicContinuationSettlementInput,
    ) -> DbResult<crate::ContinuationCommitOutcome> {
        let telemetry = self.sqlite_telemetry(SqliteOperation::DirectTurnTerminalSettlement);
        let (mut connection, pool_timing) = telemetry
            .observe_pool_acquisition_sqlx(self.pool.acquire())
            .await?;
        let (mut tx, transaction_timing) = telemetry
            .observe_transaction_admission_db(pool_timing, async {
                Ok(super::WorkflowTx::new(
                    connection.begin_with("BEGIN IMMEDIATE").await?,
                ))
            })
            .await?;
        let outcome = telemetry
            .observe_db(SqlitePhase::Statement, async {
                let outcome = crate::persist_continuation_start_tx(
                    &mut tx.tx,
                    &input.conversation_id,
                    &input.operation_id,
                    &input.message,
                    &input.completed_state,
                    input.state_updated_at,
                )
                .await?;
                if outcome == crate::ContinuationCommitOutcome::Applied {
                    self.terminalize_authoritative_turn_in_tx(
                        &mut tx,
                        &TerminalizeAuthoritativeTurnInput {
                            command: input.command.clone(),
                            projection: Some(PersistedConversationProjection {
                                state: input.completed_state.clone(),
                                state_updated_at: input.state_updated_at,
                            }),
                            provider_replay_settlement: phoenix_core::domain::provider_replay::ProviderReplaySettlement::for_conversation_state(
                                &input.conversation_id,
                                &input.completed_state,
                            ),
                        },
                    )
                    .await?;
                }
                Ok(outcome)
            })
            .await?;
        match outcome {
            crate::ContinuationCommitOutcome::Applied => {
                telemetry
                    .observe_commit_db(transaction_timing, tx.commit())
                    .await?;
            }
            crate::ContinuationCommitOutcome::Duplicate
            | crate::ContinuationCommitOutcome::Stale => {
                telemetry
                    .observe_rollback_db(transaction_timing, tx.rollback())
                    .await?;
            }
        }
        Ok(outcome)
    }

    pub(crate) async fn settle_question_atomically(
        &self,
        input: &crate::QuestionSettlementInput,
    ) -> DbResult<crate::question_resolutions::SettlementWrite> {
        use crate::question_resolutions::SettlementWrite;

        let telemetry = self.sqlite_telemetry(SqliteOperation::DirectTurnTerminalSettlement);
        let (mut connection, pool_timing) = telemetry
            .observe_pool_acquisition_sqlx(self.pool.acquire())
            .await?;
        let (mut tx, transaction_timing) = telemetry
            .observe_transaction_admission_db(pool_timing, async {
                Ok(super::WorkflowTx::new(
                    connection.begin_with("BEGIN IMMEDIATE").await?,
                ))
            })
            .await?;
        let write = telemetry
            .observe_db(SqlitePhase::Statement, async {
                let write =
                    crate::question_resolutions::record_settlement_tx(&mut tx.tx, input).await?;
                if write == SettlementWrite::NotWaiting {
                    return Ok(write);
                }
                if let Some(command) = &input.terminal {
                    let step = self.terminalize_authoritative_turn_in_tx(
                        &mut tx,
                        &TerminalizeAuthoritativeTurnInput {
                            command: command.clone(),
                            projection: Some(PersistedConversationProjection {
                                state: input.state.clone(),
                                state_updated_at: input.state_updated_at,
                            }),
                            provider_replay_settlement: phoenix_core::domain::provider_replay::ProviderReplaySettlement::for_conversation_state(
                                &input.message.conversation_id,
                                &input.state,
                            ),
                        },
                    )
                    .await?;
                    // A replay writes no projection, so it cannot carry the state.
                    if !matches!(step.outcome, TurnOutcome::Terminal { .. }) {
                        return Err(DbError::Serialization(
                            "question settlement did not end the turn it owns".to_string(),
                        ));
                    }
                } else {
                    crate::question_resolutions::write_settled_state_tx(&mut tx.tx, input).await?;
                }
                Ok(write)
            })
            .await?;
        if write == SettlementWrite::NotWaiting {
            telemetry
                .observe_rollback_db(transaction_timing, tx.rollback())
                .await?;
            return Ok(write);
        }
        telemetry
            .observe_commit_db(transaction_timing, tx.commit())
            .await?;
        Ok(write)
    }

    pub async fn reconcile_legacy_continuation_atomically(
        &self,
        conversation_id: &str,
        state_updated_at: DateTime<Utc>,
    ) -> DbResult<Option<String>> {
        let telemetry = self.sqlite_telemetry(SqliteOperation::DirectTurnTerminalSettlement);
        let (mut connection, pool_timing) = telemetry
            .observe_pool_acquisition_sqlx(self.pool.acquire())
            .await?;
        let (mut tx, transaction_timing) = telemetry
            .observe_transaction_admission_db(pool_timing, async {
                Ok(super::WorkflowTx::new(
                    connection.begin_with("BEGIN IMMEDIATE").await?,
                ))
            })
            .await?;
        let summary = telemetry
            .observe_db(SqlitePhase::Statement, async {
                let summary = crate::reconcile_legacy_half_committed_continuation_tx(
                    &mut tx.tx,
                    conversation_id,
                    state_updated_at,
                )
                .await?;
                let Some(summary) = summary else {
                    return Ok(None);
                };

                let conversation = ConversationAuthority(conversation_id.to_string());
                if let Some(turn) =
                    load_active_runtime_turn_tx(&self.pool, &mut tx.tx, &conversation).await?
                {
                    self.terminalize_authoritative_turn_in_tx(
                        &mut tx,
                        &TerminalizeAuthoritativeTurnInput {
                            command: TurnCommand::Fail {
                                turn_id: turn.id,
                                expected_generation: turn.generation,
                                reason: "legacy continuation operation interrupted after summary persistence"
                                    .to_string(),
                            },
                            projection: None,
                            provider_replay_settlement: phoenix_core::domain::provider_replay::ProviderReplaySettlement::Clear {
                                conversation_id: conversation_id.to_string(),
                            },
                        },
                    )
                    .await?;
                }
                Ok(Some(summary))
            })
            .await?;
        let Some(summary) = summary else {
            telemetry
                .observe_rollback_db(transaction_timing, tx.rollback())
                .await?;
            return Ok(None);
        };
        telemetry
            .observe_commit_db(transaction_timing, tx.commit())
            .await?;
        Ok(Some(summary))
    }

    pub async fn settle_continuation_direct_turn_atomically(
        &self,
        input: &AtomicContinuationSettlementInput,
    ) -> DbResult<crate::ContinuationCommitOutcome> {
        self.settle_continuation_direct_turn_at_cut(input, TransactionCut::None)
            .await
    }

    async fn settle_continuation_direct_turn_at_cut(
        &self,
        input: &AtomicContinuationSettlementInput,
        cut: TransactionCut,
    ) -> DbResult<crate::ContinuationCommitOutcome> {
        let telemetry = self.sqlite_telemetry(SqliteOperation::DirectTurnTerminalSettlement);
        let (mut connection, pool_timing) = telemetry
            .observe_pool_acquisition_sqlx(self.pool.acquire())
            .await?;
        let (mut tx, transaction_timing) = telemetry
            .observe_transaction_admission_db(pool_timing, async {
                Ok(super::WorkflowTx::new(
                    connection.begin_with("BEGIN IMMEDIATE").await?,
                ))
            })
            .await?;
        let outcome = telemetry
            .observe_db(SqlitePhase::Statement, async {
                let outcome = crate::commit_continuation_tx(
                    &mut tx.tx,
                    &input.conversation_id,
                    &input.operation_id,
                    &input.message,
                    &input.completed_state,
                    input.state_updated_at,
                )
                .await?;
                let projection = match outcome {
                    crate::ContinuationCommitOutcome::Applied => {
                        Some(PersistedConversationProjection {
                            state: input.completed_state.clone(),
                            state_updated_at: input.state_updated_at,
                        })
                    }
                    crate::ContinuationCommitOutcome::Duplicate => None,
                    crate::ContinuationCommitOutcome::Stale => return Ok(outcome),
                };
                let (turn_id, generation, _) = terminal_command_parts(&input.command)?;
                let response = crate::coordinator_watches::ending_evidence::capture_turn_response_tx(
                    &mut tx.tx, turn_id.0, generation,
                ).await?;
                self.terminalize_authoritative_turn_with_response_in_tx(
                    &mut tx,
                    &TerminalizeAuthoritativeTurnInput {
                        command: input.command.clone(),
                        projection,
                        provider_replay_settlement: phoenix_core::domain::provider_replay::ProviderReplaySettlement::for_conversation_state(
                            &input.conversation_id,
                            &input.completed_state,
                        ),
                    },
                    &response,
                    true,
                )
                .await?;
                Ok(outcome)
            })
            .await?;
        if outcome == crate::ContinuationCommitOutcome::Stale || cut == TransactionCut::BeforeCommit
        {
            telemetry
                .observe_rollback_db(transaction_timing, tx.rollback())
                .await?;
            if cut == TransactionCut::BeforeCommit {
                return Err(injected_cut(cut));
            }
        } else {
            telemetry
                .observe_commit_db(transaction_timing, tx.commit())
                .await?;
            if cut == TransactionCut::AfterCommit {
                return Err(injected_cut(cut));
            }
        }
        Ok(outcome)
    }

    #[cfg(test)]
    async fn terminate_authoritative_turn_at_cut(
        &self,
        command: TurnCommand,
        cut: TransactionCut,
    ) -> DbResult<TurnStep> {
        match self
            .terminalize_authoritative_turn_with_occurrence_at_cut(
                &TerminalizeAuthoritativeTurnInput {
                    command,
                    projection: None,
                    provider_replay_settlement:
                        phoenix_core::domain::provider_replay::ProviderReplaySettlement::Preserve,
                },
                None,
                None,
                cut,
            )
            .await?
        {
            TerminalizeAuthoritativeTurnOutcome::Settled(step) => Ok(step),
            TerminalizeAuthoritativeTurnOutcome::OccurrenceChanged => {
                unreachable!("settlement without an occurrence identity cannot become stale")
            }
        }
    }

    pub async fn list_discoverable_terminal_obligations(
        &self,
        limit: usize,
    ) -> DbResult<Vec<DiscoverableTerminalObligation>> {
        let limit = i64::try_from(limit)
            .map_err(|_| DbError::Serialization("terminal discovery limit overflow".to_string()))?;
        let rows: Vec<(i64, String)> = sqlx::query_as(
            "SELECT o.turn_id, t.conversation_id
             FROM direct_turn_terminal_obligations AS o
             JOIN durable_turns AS t ON t.turn_id = o.turn_id
             WHERE t.disposition = 'Runtime'
               AND t.terminal_kind IS NULL
               AND t.owns_conversation = 1
               AND t.generation = o.expected_generation
             ORDER BY o.turn_id ASC
             LIMIT ?1",
        )
        .bind(limit)
        .fetch_all(&self.pool)
        .await?;
        rows.into_iter()
            .map(|(turn_id, conversation_id)| {
                Ok(DiscoverableTerminalObligation {
                    turn_id: TurnAuthorityId(to_u64(turn_id, "turn_id")?),
                    conversation: ConversationAuthority(conversation_id),
                })
            })
            .collect()
    }

    pub async fn persist_terminal_obligation(
        &self,
        input: &DirectTurnTerminalObligationInput,
    ) -> DbResult<()> {
        let mut tx = self.pool.begin().await?;
        persist_terminal_obligation_tx(&mut tx, input).await?;
        tx.commit().await?;
        Ok(())
    }

    pub(crate) async fn persist_terminal_obligation_tx(
        tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
        input: &DirectTurnTerminalObligationInput,
    ) -> DbResult<()> {
        persist_terminal_obligation_tx(tx, input).await
    }

    pub async fn load_active_terminal_obligation(
        &self,
        conversation: &ConversationAuthority,
    ) -> DbResult<Option<DirectTurnTerminalObligation>> {
        let row = sqlx::query(
            "SELECT o.turn_id, o.expected_generation, o.terminal_kind, o.terminal_reason, o.cancellation_source,
                    o.target_state, o.target_state_updated_at_us, o.response_message_id
             FROM direct_turn_terminal_obligations AS o
             JOIN durable_turns AS t ON t.turn_id = o.turn_id
             WHERE t.conversation_id = ?1 AND t.disposition = 'Runtime'
               AND t.terminal_kind IS NULL AND t.owns_conversation = 1
               AND t.generation = o.expected_generation",
        )
        .bind(&conversation.0)
        .fetch_optional(&self.pool)
        .await?;
        row.map(|row| parse_terminal_obligation_row(&row))
            .transpose()
    }

    pub async fn probe_terminal_evidence(
        &self,
        conversation_id: &str,
        message_id: &str,
        expected: &DirectTurnTerminalObligationInput,
    ) -> DbResult<TerminalEvidenceProbe> {
        self.probe_terminal_evidence_expectation(
            &TerminalEvidenceExpectation::Messages(vec![Message {
                origin: phoenix_core::domain::db_schema::InputOrigin::UnknownHistorical,
                message_id: message_id.to_string(),
                conversation_id: conversation_id.to_string(),
                sequence_id: 0,
                message_type: phoenix_core::domain::db_schema::MessageType::System,
                content: MessageContent::system("probe-by-identity"),
                display_data: None,
                usage_data: None,
                created_at: DateTime::<Utc>::UNIX_EPOCH,
            }]),
            expected,
            true,
        )
        .await
    }

    pub async fn probe_exact_terminal_evidence(
        &self,
        evidence: &TerminalEvidenceExpectation,
        expected: &DirectTurnTerminalObligationInput,
    ) -> DbResult<TerminalEvidenceProbe> {
        self.probe_terminal_evidence_expectation(evidence, expected, false)
            .await
    }

    async fn probe_terminal_evidence_expectation(
        &self,
        evidence: &TerminalEvidenceExpectation,
        expected: &DirectTurnTerminalObligationInput,
        identity_only: bool,
    ) -> DbResult<TerminalEvidenceProbe> {
        let mut tx = self.pool.begin().await?;
        let evidence_matches = match evidence {
            TerminalEvidenceExpectation::ObligationOnly { .. } => true,
            TerminalEvidenceExpectation::Messages(messages) => {
                let mut matches = true;
                for expected_message in messages {
                    let actual =
                        load_optional_message_by_id_tx(&mut tx, &expected_message.message_id)
                            .await?;
                    matches &= actual.as_ref().is_some_and(|actual| {
                        actual.conversation_id == expected_message.conversation_id
                            && (identity_only
                                || (actual.sequence_id == expected_message.sequence_id
                                    && actual.message_type == expected_message.message_type
                                    && actual.content == expected_message.content
                                    && actual.display_data == expected_message.display_data
                                    && actual.usage_data == expected_message.usage_data
                                    && actual.created_at == expected_message.created_at))
                    });
                }
                matches
            }
            TerminalEvidenceExpectation::MessageMutation {
                conversation_id,
                message_id,
                content,
                display_data,
            } => load_optional_message_by_id_tx(&mut tx, message_id)
                .await?
                .is_some_and(|message| {
                    message.conversation_id == *conversation_id
                        && message.content == *content
                        && message.display_data.as_ref() == Some(display_data)
                }),
        };
        let conversation_exists: i64 =
            sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM conversations WHERE id = ?1)")
                .bind(expected_conversation_id(evidence))
                .fetch_one(&mut *tx)
                .await?;
        let obligation = load_terminal_obligation_for_turn_tx(&mut tx, expected.turn_id).await?;
        let settled_row = sqlx::query(
            "SELECT t.generation, t.terminal_kind, t.terminal_reason, t.cancellation_source, t.owns_conversation,
                    c.state, c.state_updated_at, c.transcript_generation
             FROM durable_turns AS t
             JOIN conversations AS c ON c.id = t.conversation_id
             WHERE t.turn_id = ?1",
        )
        .bind(to_i64(expected.turn_id.0, "turn_id")?)
        .fetch_optional(&mut *tx)
        .await?;
        let exact_retirement_exists: i64 = sqlx::query_scalar(
            "SELECT EXISTS(
                SELECT 1 FROM direct_turn_retirements
                WHERE turn_id = ?1 AND conversation_id = ?2
             )",
        )
        .bind(to_i64(expected.turn_id.0, "turn_id")?)
        .bind(expected_conversation_id(evidence))
        .fetch_one(&mut *tx)
        .await?;
        if conversation_exists == 0
            && settled_row.is_none()
            && obligation.is_none()
            && exact_retirement_exists != 0
        {
            tx.commit().await?;
            return Ok(TerminalEvidenceProbe::Retired);
        }
        let settled_row = settled_row.ok_or_else(|| {
            DbError::Serialization("terminal evidence lost its authoritative turn".to_string())
        })?;
        tx.commit().await?;
        let obligation_matches = obligation.as_ref().is_some_and(|obligation| {
            obligation.turn_id == expected.turn_id
                && obligation.expected_generation == expected.expected_generation
                && obligation.terminal == expected.terminal
                && projections_match(&obligation.projection, &expected.projection)
                && obligation.response_message_id == expected.response_message_id
        });
        let settled_terminal_kind: Option<String> = settled_row.try_get("terminal_kind")?;
        let settled_terminal = terminal_from_sql(
            settled_terminal_kind.as_deref(),
            settled_row.try_get("terminal_reason")?,
            settled_row
                .try_get::<Option<String>, _>("cancellation_source")?
                .as_deref(),
        )?;
        let settled_state_json: String = settled_row.try_get("state")?;
        let settled_state = serde_json::from_str(&settled_state_json).map_err(|error| {
            DbError::Serialization(format!(
                "decode settled direct-turn conversation state: {error}"
            ))
        })?;
        let settled_state_updated_at =
            DateTime::parse_from_rfc3339(&settled_row.try_get::<String, _>("state_updated_at")?)
                .map_err(|error| {
                    DbError::Serialization(format!(
                        "decode settled direct-turn conversation timestamp: {error}"
                    ))
                })?
                .with_timezone(&Utc);
        let settled_matches = to_u64(settled_row.try_get("generation")?, "generation")?
            == expected.expected_generation.saturating_add(1)
            && settled_terminal.as_ref() == Some(&expected.terminal)
            && settled_row.try_get::<i64, _>("owns_conversation")? == 0
            && projections_match(
                &PersistedConversationProjection {
                    state: settled_state,
                    state_updated_at: settled_state_updated_at,
                },
                &expected.projection,
            );
        Ok(
            match (
                evidence_matches,
                obligation_matches || settled_matches,
                obligation.is_some(),
                settled_matches,
            ) {
                (true, true, _, _) => TerminalEvidenceProbe::Established {
                    transcript_generation: evidence
                        .is_message_mutation()
                        .then(|| settled_row.try_get("transcript_generation"))
                        .transpose()?,
                },
                (false, false, false, false) => TerminalEvidenceProbe::KnownNotCommitted,
                (true, false, false, false)
                    if matches!(evidence, TerminalEvidenceExpectation::ObligationOnly { .. }) =>
                {
                    TerminalEvidenceProbe::KnownNotCommitted
                }
                _ => TerminalEvidenceProbe::Incomplete,
            },
        )
    }

    pub async fn probe_terminal_projection(
        &self,
        expected: &DirectTurnTerminalObligation,
    ) -> DbResult<TerminalProjectionProbe> {
        let mut tx = self.pool.begin().await?;
        let row = sqlx::query(
            "SELECT t.generation, t.disposition, t.terminal_kind, t.terminal_reason, t.cancellation_source,
                    t.owns_conversation, t.conversation_id,
                    c.state, c.state_updated_at,
                    EXISTS(
                        SELECT 1 FROM durable_turns AS current
                        WHERE current.conversation_id = t.conversation_id
                          AND current.owns_conversation = 1
                          AND current.terminal_kind IS NULL
                    ) AS has_current_owner
             FROM durable_turns AS t
             JOIN conversations AS c ON c.id = t.conversation_id
             WHERE t.turn_id = ?1",
        )
        .bind(to_i64(expected.turn_id.0, "turn_id")?)
        .fetch_optional(&mut *tx)
        .await?;
        tx.commit().await?;
        let Some(row) = row else {
            return Ok(TerminalProjectionProbe::Missing);
        };
        let generation = to_u64(row.try_get("generation")?, "generation")?;
        let disposition: String = row.try_get("disposition")?;
        let owns_conversation: i64 = row.try_get("owns_conversation")?;
        let terminal = terminal_from_sql(
            row.try_get::<Option<String>, _>("terminal_kind")?
                .as_deref(),
            row.try_get("terminal_reason")?,
            row.try_get::<Option<String>, _>("cancellation_source")?
                .as_deref(),
        )?;
        if generation == expected.expected_generation
            && disposition == "Runtime"
            && owns_conversation == 1
            && terminal.is_none()
        {
            return Ok(TerminalProjectionProbe::StillOwed);
        }
        if generation != expected.expected_generation.saturating_add(1)
            || owns_conversation != 0
            || terminal.as_ref() != Some(&expected.terminal)
        {
            return Ok(TerminalProjectionProbe::Unclassifiable);
        }
        let state_json: String = row.try_get("state")?;
        let state: ConvState = serde_json::from_str(&state_json).map_err(|error| {
            DbError::Serialization(format!("decode terminal projection state: {error}"))
        })?;
        let state_updated_at =
            DateTime::parse_from_rfc3339(&row.try_get::<String, _>("state_updated_at")?)
                .map_err(|error| {
                    DbError::Serialization(format!("decode terminal projection timestamp: {error}"))
                })?
                .with_timezone(&Utc);
        let current = row.try_get::<i64, _>("has_current_owner")? == 0
            && projections_match(
                &PersistedConversationProjection {
                    state,
                    state_updated_at,
                },
                &expected.projection,
            );
        Ok(if current {
            TerminalProjectionProbe::Current
        } else {
            TerminalProjectionProbe::Superseded
        })
    }

    async fn terminalize_authoritative_turn_with_occurrence_at_cut(
        &self,
        input: &TerminalizeAuthoritativeTurnInput,
        execution_occurrence_message_id: Option<&str>,
        occurrence_expectation: Option<ExecutionOccurrenceExpectation<'_>>,
        cut: TransactionCut,
    ) -> DbResult<TerminalizeAuthoritativeTurnOutcome> {
        let telemetry = self.sqlite_telemetry(SqliteOperation::DirectTurnTerminalSettlement);
        let (mut connection, pool_timing) = telemetry
            .observe_pool_acquisition_sqlx(self.pool.acquire())
            .await?;
        let (mut tx, transaction_timing) = telemetry
            .observe_transaction_admission_db(pool_timing, async {
                Ok(super::WorkflowTx::new(
                    connection.begin_with("BEGIN IMMEDIATE").await?,
                ))
            })
            .await?;
        let occurrence =
            load_exact_execution_occurrence_tx(&mut tx.tx, input, execution_occurrence_message_id)
                .await?;
        let occurrence_changed = match occurrence_expectation {
            None => false,
            Some(ExecutionOccurrenceExpectation::Exact(_)) => occurrence.is_none(),
            Some(ExecutionOccurrenceExpectation::Absent) => {
                has_execution_occurrence_for_turn_tx(&mut tx.tx, input).await?
            }
        };
        if occurrence_changed {
            telemetry
                .observe_commit_db(transaction_timing, tx.commit())
                .await?;
            return Ok(TerminalizeAuthoritativeTurnOutcome::OccurrenceChanged);
        }
        let (turn_id, generation, _) = terminal_command_parts(&input.command)?;
        let ending_response =
            crate::coordinator_watches::ending_evidence::capture_turn_response_tx(
                &mut tx.tx, turn_id.0, generation,
            )
            .await?;
        let step = match telemetry
            .observe_db(
                SqlitePhase::Statement,
                self.terminalize_authoritative_turn_with_response_in_tx(
                    &mut tx,
                    input,
                    &ending_response,
                    occurrence.is_some(),
                ),
            )
            .await
        {
            Ok(step) => step,
            Err(error @ DbError::DirectTurnConflict(TurnConflict::AlreadyTerminal))
                if occurrence.is_some() =>
            {
                let terminal = persisted_turn_terminal_tx(&mut tx.tx, &input.command).await?;
                settle_captured_execution_occurrence_tx(
                    &mut tx.tx,
                    occurrence.expect("guarded occurrence"),
                    &terminal,
                    &ending_response,
                )
                .await?;
                telemetry
                    .observe_commit_db(transaction_timing, tx.commit())
                    .await?;
                return Err(error);
            }
            Err(error) => return Err(error),
        };
        if let Some(occurrence) = occurrence {
            let (TurnOutcome::Terminal { terminal, .. }
            | TurnOutcome::TerminalReplay { terminal, .. }) = &step.outcome
            else {
                return Err(DbError::Serialization(
                    "terminal command produced nonterminal outcome".to_string(),
                ));
            };
            settle_captured_execution_occurrence_tx(
                &mut tx.tx,
                occurrence,
                terminal,
                &ending_response,
            )
            .await?;
        }
        if cut == TransactionCut::BeforeCommit {
            telemetry
                .observe_rollback_db(transaction_timing, tx.rollback())
                .await?;
            return Err(injected_cut(cut));
        }
        telemetry
            .observe_commit_db(transaction_timing, tx.commit())
            .await?;
        if cut == TransactionCut::AfterCommit {
            return Err(injected_cut(cut));
        }
        Ok(TerminalizeAuthoritativeTurnOutcome::Settled(step))
    }

    async fn clear_provider_replay_for_settlement(
        tx: &mut sqlx::SqliteConnection,
        settlement: &phoenix_core::domain::provider_replay::ProviderReplaySettlement,
    ) -> DbResult<()> {
        if let phoenix_core::domain::provider_replay::ProviderReplaySettlement::Clear {
            conversation_id,
        } = settlement
        {
            sqlx::query("DELETE FROM active_responses_replay_sets WHERE conversation_id = ?1")
                .bind(conversation_id)
                .execute(&mut *tx)
                .await?;
            sqlx::query("DELETE FROM active_provider_replay_state WHERE conversation_id = ?1")
                .bind(conversation_id)
                .execute(tx)
                .await?;
        }
        Ok(())
    }

    async fn terminalize_authoritative_turn_in_tx(
        &self,
        tx: &mut super::WorkflowTx<'_>,
        input: &TerminalizeAuthoritativeTurnInput,
    ) -> DbResult<TurnStep> {
        let (turn_id, generation, _) = terminal_command_parts(&input.command)?;
        let response = crate::coordinator_watches::ending_evidence::capture_turn_response_tx(
            &mut tx.tx, turn_id.0, generation,
        )
        .await?;
        self.terminalize_authoritative_turn_with_response_in_tx(tx, input, &response, false)
            .await
    }

    #[allow(clippy::too_many_lines)]
    async fn terminalize_authoritative_turn_with_response_in_tx(
        &self,
        tx: &mut super::WorkflowTx<'_>,
        input: &TerminalizeAuthoritativeTurnInput,
        ending_response: &crate::EndingResponse,
        skip_direct_input_liveness: bool,
    ) -> DbResult<TurnStep> {
        let command = input.command.clone();
        let (turn_id, expected_generation, terminal) = terminal_command_parts(&command)?;
        let row = sqlx::query("SELECT * FROM durable_turns WHERE turn_id = ?1")
            .bind(to_i64(turn_id.0, "turn_id")?)
            .fetch_optional(&mut *tx.tx)
            .await?
            .ok_or_else(|| conflict(TurnConflict::UnknownTurn))?;
        let canonical_message_id = row.get::<Option<String>, _>("canonical_message_id");
        let turn = row_to_turn_tx(&mut tx.tx, row).await?;
        let workflow_id = workflow_id_for_turn_tx(&mut tx.tx, turn_id).await?;
        let head = tx
            .fetch_workflow_head(workflow_id)
            .await?
            .ok_or_else(|| DbError::Serialization("direct-turn workflow missing".to_string()))?;
        let mut model =
            phoenix_workflow::DurableTurnModel::from_turns([turn.clone()]).map_err(conflict)?;
        let step = model.apply(command).map_err(conflict)?;
        if matches!(step.outcome, TurnOutcome::TerminalReplay { .. }) {
            Self::clear_provider_replay_for_settlement(
                &mut tx.tx,
                &input.provider_replay_settlement,
            )
            .await?;
            return Ok(step);
        }
        let obligation = load_terminal_obligation_for_turn_tx(&mut tx.tx, turn_id).await?;
        if obligation.is_some_and(|obligation| {
            obligation.expected_generation != expected_generation
                || obligation.terminal != terminal
                || !input
                    .projection
                    .as_ref()
                    .is_some_and(|projection| projections_match(projection, &obligation.projection))
        }) {
            return Err(DbError::Serialization(
                "direct-turn settlement conflicts with established terminal obligation".to_string(),
            ));
        }
        let (terminal_kind, reason) = terminal_sql(&terminal);
        let next_generation = expected_generation.saturating_add(1);
        let snapshot = direct_turn_profile::DirectTurnSnapshot { turn_id: turn_id.0 };
        let terminal_event = direct_turn_profile::DirectTurnEvent::Terminal(
            direct_turn_profile::DirectTurnTerminalEvent {
                terminal: terminal_event_kind(&terminal),
            },
        );
        let event_codec = local_codec(&direct_turn_profile::event_codec());
        let snapshot_codec = local_codec(&direct_turn_profile::snapshot_codec());
        let event_payload = serde_json::to_vec(&terminal_event).map_err(|e| {
            DbError::Serialization(format!("encode direct-turn terminal event: {e}"))
        })?;
        let snapshot_payload = serde_json::to_vec(&snapshot)
            .map_err(|e| DbError::Serialization(format!("encode direct-turn snapshot: {e}")))?;
        let transition_id = next_available_transition_id_tx(
            &mut tx.tx,
            workflow_id,
            DIRECT_TURN_TERMINAL_TRANSITION_ID,
        )
        .await?;
        let committed = tx
            .commit_transition_head_cas(
                workflow_id,
                head.version,
                Generation(next_generation),
                workflow_status_for_terminal(&terminal),
                &event_codec,
                &event_payload,
                &snapshot_codec,
                &snapshot_payload,
                phoenix_workflow::TransitionId(transition_id),
                terminal_commit_timestamp(),
            )
            .await?;
        if !committed {
            return Err(conflict(TurnConflict::StaleGeneration {
                actual: turn.generation,
            }));
        }
        let updated = sqlx::query(
            "UPDATE durable_turns
             SET generation = generation + 1, terminal_kind = ?3,
                 terminal_reason = ?4, cancellation_source = ?5, owns_conversation = 0
             WHERE turn_id = ?1 AND generation = ?2 AND terminal_kind IS NULL",
        )
        .bind(to_i64(turn_id.0, "turn_id")?)
        .bind(to_i64(expected_generation, "generation")?)
        .bind(terminal_kind)
        .bind(reason)
        .bind(
            terminal
                .cancellation_source()
                .map(phoenix_workflow::CancellationSource::code),
        )
        .execute(&mut *tx.tx)
        .await?;
        if updated.rows_affected() != 1 {
            return Err(conflict(TurnConflict::StaleGeneration {
                actual: turn.generation,
            }));
        }
        if let Some(projection) = &input.projection {
            update_conversation_projection_tx(tx, &turn.conversation, projection).await?;
        }
        if !skip_direct_input_liveness {
            use crate::ember_liveness::Settlement;
            let settlement = match (&terminal, input.projection.as_ref().map(|p| &p.state)) {
                (TurnTerminal::Completed, Some(ConvState::Idle)) => Some(Settlement::Completed),
                (TurnTerminal::Completed, _) => None,
                (TurnTerminal::Cancelled | TurnTerminal::CancelledWithSource { .. }, _) => {
                    Some(Settlement::Stopped)
                }
                (TurnTerminal::Failed { .. }, _) => Some(Settlement::Failed),
            };
            if let Some(settlement) = settlement {
                let unmaterialized;
                let source = if settlement == Settlement::Completed
                    || canonical_message_id.is_some()
                {
                    canonical_message_id.as_deref()
                } else {
                    unmaterialized =
                        qualify_direct_message_id(&turn.conversation.0, turn.client_key.as_str());
                    Some(unmaterialized.as_str())
                };
                crate::ember_liveness::settle_tx(
                    &mut tx.tx,
                    &turn.conversation.0,
                    source,
                    settlement,
                )
                .await?;
            }
        }
        if let Some(canonical_message_id) = canonical_message_id {
            sqlx::query(
                "DELETE FROM steering_execution_occurrences
                 WHERE conversation_id = ?1
                   AND message_id IN (
                       SELECT occurrence.message_id
                       FROM steering_execution_occurrences occurrence
                       JOIN messages source ON source.message_id = occurrence.message_id
                       JOIN messages turn_input ON turn_input.message_id = ?2
                       WHERE occurrence.conversation_id = ?1
                         AND occurrence.source_kind IN ('steering', 'seeded_fork', 'interaction_response')
                         AND (
                           occurrence.source_kind = 'interaction_response'
                           OR source.sequence_id <= turn_input.sequence_id
                         )
                   )",
            )
            .bind(&turn.conversation.0)
            .bind(&canonical_message_id)
            .execute(&mut *tx.tx)
            .await?;
        }
        crate::coordinator_watches::record_terminal_event_with_response_tx(
            &mut tx.tx,
            turn_id.0,
            expected_generation,
            &turn.conversation.0,
            terminal_kind,
            reason,
            matches!(
                input
                    .projection
                    .as_ref()
                    .map(|projection| &projection.state),
                Some(ConvState::ContextExhausted { .. })
            ),
            ending_response,
            terminal.cancellation_source(),
        )
        .await?;
        sqlx::query("DELETE FROM direct_turn_terminal_obligations WHERE turn_id = ?1")
            .bind(to_i64(turn_id.0, "turn_id")?)
            .execute(&mut *tx.tx)
            .await?;
        if let Some(parent_id) = sqlx::query_scalar::<_, String>(
            "SELECT parent_conversation_id FROM conversations
             WHERE id = ?1 AND parent_conversation_id IS NOT NULL",
        )
        .bind(&turn.conversation.0)
        .fetch_optional(&mut *tx.tx)
        .await?
        {
            sqlx::query(
                "INSERT OR REPLACE INTO startup_parent_actions
                     (conversation_id, action, transcript_generation,
                      turn_id, turn_generation, created_at)
                 SELECT c.id, 'Reconcile', c.transcript_generation,
                        CASE WHEN a.conversation_id IS NULL THEN t.turn_id ELSE a.turn_id END,
                        CASE WHEN a.conversation_id IS NULL THEN t.generation ELSE a.turn_generation END,
                        ?2
                 FROM conversations AS c
                 LEFT JOIN startup_parent_actions AS a ON a.conversation_id = c.id
                 LEFT JOIN durable_turns AS t ON t.conversation_id = c.id
                     AND t.owns_conversation = 1 AND t.terminal_kind IS NULL
                 WHERE c.id = ?1",
            )
            .bind(parent_id)
            .bind(phoenix_time::utc_now().to_rfc3339())
            .execute(&mut *tx.tx)
            .await?;
        }
        mark_active_attempts_authority_lost_tx(tx, workflow_id).await?;
        delete_reclaimable_leases_tx(tx, workflow_id).await?;
        Self::clear_provider_replay_for_settlement(&mut tx.tx, &input.provider_replay_settlement)
            .await?;
        tx.invalidate_nonterminal_effects(workflow_id).await?;
        Ok(step)
    }
}

async fn workflow_id_for_turn_tx(
    tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
    turn_id: TurnAuthorityId,
) -> DbResult<WorkflowId> {
    let workflow_id =
        sqlx::query_scalar::<_, i64>("SELECT workflow_id FROM durable_turns WHERE turn_id = ?1")
            .bind(to_i64(turn_id.0, "turn_id")?)
            .fetch_one(&mut **tx)
            .await?;
    Ok(WorkflowId(to_u64(workflow_id, "workflow_id")?))
}

async fn current_runtime_effect_id_tx(
    tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
    workflow_id: WorkflowId,
    turn_id: TurnAuthorityId,
) -> DbResult<Option<EffectId>> {
    let row = sqlx::query_scalar::<_, i64>(
        "SELECT e.effect_id
         FROM workflow_effects e
         JOIN workflows w ON w.workflow_id = e.workflow_id
         JOIN durable_turns t ON t.workflow_id = w.workflow_id
         WHERE e.workflow_id = ?1 AND t.turn_id = ?2
           AND e.generation = t.generation AND e.generation = w.generation
           AND e.kind = 'deliver_runtime_turn' AND e.status IN ('Eligible', 'Executing')
         ORDER BY e.effect_id DESC LIMIT 1",
    )
    .bind(to_i64(workflow_id.0, "workflow_id")?)
    .bind(to_i64(turn_id.0, "turn_id")?)
    .fetch_optional(&mut **tx)
    .await?;
    row.map(|value| to_u64(value, "effect_id").map(EffectId))
        .transpose()
}

async fn load_live_attempt_for_workflow_tx(
    tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
    workflow_id: WorkflowId,
) -> DbResult<Option<AttemptId>> {
    let value = sqlx::query_scalar::<_, i64>(
        "SELECT attempt_id FROM workflow_attempts
         WHERE workflow_id = ?1 AND status IN ('Begun', 'ObservationRecorded')
         LIMIT 1",
    )
    .bind(to_i64(workflow_id.0, "workflow_id")?)
    .fetch_optional(&mut **tx)
    .await?;
    value
        .map(|value| to_u64(value, "attempt_id").map(AttemptId))
        .transpose()
}

async fn next_available_effect_id_tx(
    tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
    workflow_id: WorkflowId,
) -> DbResult<u64> {
    let value = sqlx::query_scalar::<_, i64>(
        "SELECT COALESCE(MAX(effect_id), 0) + 1 FROM workflow_effects WHERE workflow_id = ?1",
    )
    .bind(to_i64(workflow_id.0, "workflow_id")?)
    .fetch_one(&mut **tx)
    .await?;
    to_u64(value, "effect_id")
}

async fn next_available_transition_id_tx(
    tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
    workflow_id: WorkflowId,
    minimum: u64,
) -> DbResult<u64> {
    let value = sqlx::query_scalar::<_, i64>(
        "SELECT MAX(COALESCE((SELECT MAX(transition_id) + 1 FROM workflow_transitions
                              WHERE workflow_id = ?1), 1), ?2)",
    )
    .bind(to_i64(workflow_id.0, "workflow_id")?)
    .bind(to_i64(minimum, "minimum_transition_id")?)
    .fetch_one(&mut **tx)
    .await?;
    to_u64(value, "transition_id")
}

async fn ensure_rearmed_automatic_continuation_tx(
    tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
    predecessor_conversation_id: &str,
    rearmed_at: Timestamp,
) -> DbResult<bool> {
    Ok(sqlx::query(
        "UPDATE automatic_continuation_admissions
         SET phase = 'dispatch_accepted', resume_phase = 'dispatch_accepted',
             no_progress_attempts = 0, last_error = NULL, updated_at_unix_micros = ?2
         WHERE predecessor_conversation_id = ?1
           AND phase IN ('failed', 'dispatch_accepted')",
    )
    .bind(predecessor_conversation_id)
    .bind(to_i64(
        rearmed_at.0.saturating_mul(1_000_000),
        "rearmed_at_unix_micros",
    )?)
    .execute(&mut **tx)
    .await?
    .rows_affected()
        == 1)
}

async fn load_exact_rearmed_turn_tx(
    tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
    turn_id: TurnAuthorityId,
    workflow_id: WorkflowId,
    generation: u64,
) -> DbResult<Option<DurableTurn>> {
    let exact: i64 = sqlx::query_scalar(
        "SELECT EXISTS(
             SELECT 1 FROM workflows w
             JOIN workflow_transitions tr ON tr.workflow_id = w.workflow_id
             JOIN workflow_effects e ON e.workflow_id = w.workflow_id
             JOIN durable_turns t ON t.workflow_id = w.workflow_id
             WHERE w.workflow_id = ?1 AND w.generation = ?2
               AND tr.generation = ?2 AND tr.event_codec_family = 'direct_turn.event'
               AND e.generation = ?2 AND e.kind = 'deliver_runtime_turn'
               AND t.turn_id = ?3 AND t.generation = ?2
               AND t.disposition = 'Runtime'
               AND (
                   (w.status = 'Active' AND t.terminal_kind IS NULL
                    AND e.status IN ('Eligible', 'Executing'))
                   OR t.canonical_message_id IS NOT NULL
                   OR e.status = 'Completed'
               )
         )",
    )
    .bind(to_i64(workflow_id.0, "workflow_id")?)
    .bind(to_i64(generation, "generation")?)
    .bind(to_i64(turn_id.0, "turn_id")?)
    .fetch_one(&mut **tx)
    .await?;
    if exact == 0 {
        return Ok(None);
    }
    let row = sqlx::query("SELECT * FROM durable_turns WHERE turn_id = ?1")
        .bind(to_i64(turn_id.0, "turn_id")?)
        .fetch_one(&mut **tx)
        .await?;
    row_to_turn_tx(tx, row).await.map(Some)
}

async fn next_direct_turn_id_tx(tx: &mut super::WorkflowTx<'_>) -> DbResult<TurnAuthorityId> {
    Ok(TurnAuthorityId(
        super::next_global_sequence_value_tx(tx, "direct_turn", "turn_id").await?,
    ))
}

async fn insert_direct_turn_workflow_tx(
    tx: &mut super::WorkflowTx<'_>,
    workflow_id: WorkflowId,
    turn_id: TurnAuthorityId,
    input: &AcceptAuthoritativeTurn,
) -> DbResult<()> {
    let snapshot = direct_turn_profile::DirectTurnSnapshot { turn_id: turn_id.0 };
    let intent = direct_turn_profile::RuntimeTurnIntent {
        turn_id: turn_id.0,
        conversation_id: input.conversation().0.clone(),
        client_turn_key: input.client_key.as_str().to_string(),
        prepared_fingerprint: input.prepared.fingerprint().to_string(),
    };
    let create = CreateWorkflowWithExternalAcceptance {
        workflow_id,
        profile: direct_turn_profile::profile(),
        acceptance: direct_turn_profile::acceptance_profile().erase(),
        target_scope: phoenix_workflow::ScopeId::new(format!("direct-turn:{}", turn_id.0))
            .ok_or_else(|| DbError::Serialization("empty direct-turn scope".to_string()))?,
        idempotency_key: phoenix_workflow::NonEmptyExternalKey::new(format!(
            "turn:{}:{}",
            input.conversation().0,
            input.client_key.as_str()
        ))
        .ok_or_else(|| DbError::Serialization("empty direct-turn key".to_string()))?,
        intent_fingerprint: input.prepared.fingerprint().to_string(),
        snapshot_codec: direct_turn_profile::snapshot_codec(),
        snapshot_payload: serde_json::to_vec(&snapshot)
            .map_err(|e| DbError::Serialization(format!("encode direct-turn snapshot: {e}")))?,
        receipt_handle: serde_json::to_vec(&turn_id.0).map_err(|e| {
            DbError::Serialization(format!("encode direct-turn receipt handle: {e}"))
        })?,
        disposition_handle: serde_json::to_vec(&authority_event(
            &super::LocalAttemptAuthority {
                workflow_id,
                declared_workflow_version: Version(1),
                generation: Generation(0),
                effect_id: EffectId(DIRECT_TURN_EFFECT_ID),
                attempt_id: AttemptId(0),
                process_incarnation: ProcessIncarnation(0),
            },
            turn_id,
        ))
        .map_err(|e| {
            DbError::Serialization(format!("encode direct-turn disposition handle: {e}"))
        })?,
        now: input.accepted_at,
    };
    tx.insert_workflow(&create).await?;
    let plan = CommitTransitionPlanCas {
        workflow_id,
        expected_version: Version(0),
        transition_id: phoenix_workflow::TransitionId(DIRECT_TURN_ACCEPTED_TRANSITION_ID),
        generation: Generation(0),
        next_status: WorkflowStatus::Active,
        event_codec: local_codec(&direct_turn_profile::event_codec()),
        event_payload: serde_json::to_vec(&direct_turn_profile::DirectTurnEvent::Accepted)
            .map_err(|e| DbError::Serialization(format!("encode direct-turn event: {e}")))?,
        next_snapshot_codec: local_codec(&direct_turn_profile::snapshot_codec()),
        next_snapshot_payload: serde_json::to_vec(&snapshot)
            .map_err(|e| DbError::Serialization(format!("encode direct-turn snapshot: {e}")))?,
        committed_at: input.accepted_at,
        effects: vec![LocalEffectDecl {
            effect_id: phoenix_workflow::EffectId(DIRECT_TURN_EFFECT_ID),
            declared_workflow_version: Version(1),
            family: "direct_turn.delivery".to_string(),
            kind: match input.disposition {
                AcceptedDisposition::Runtime => "deliver_runtime_turn",
                AcceptedDisposition::Steering => "enqueue_steering_turn",
            }
            .to_string(),
            intent_codec: local_codec(&direct_turn_profile::intent_codec()),
            intent_payload: serde_json::to_vec(&intent)
                .map_err(|e| DbError::Serialization(format!("encode direct-turn intent: {e}")))?,
            generation: Generation(0),
            role: EffectRole::Required,
            capability: ExecutionCapability::ReclaimableObservation,
            next_eligible_at: None,
            destructive_resource: None,
            status: EffectStatus::Eligible,
        }],
        dependencies: vec![],
        barriers: vec![],
        barrier_members: vec![],
        deliveries: vec![],
        schedules: vec![],
    };
    match tx.commit_transition_plan(&plan).await? {
        phoenix_workflow::CommitOutcome::Committed => Ok(()),
        other @ (phoenix_workflow::CommitOutcome::VersionConflict
        | phoenix_workflow::CommitOutcome::InvalidPlan
        | phoenix_workflow::CommitOutcome::UnsupportedCodec) => Err(DbError::Serialization(
            format!("direct-turn transition was rejected: {other:?}"),
        )),
    }
}

pub(crate) fn qualify_direct_message_id(transcript_id: &str, submitted_id: &str) -> String {
    format!("{transcript_id}:{submitted_id}")
}

fn canonical_message_id_for_turn(
    turn: &DurableTurn,
    prepared: &PreparedDirectTurnPayload,
) -> CanonicalMessageId {
    CanonicalMessageId(qualify_direct_message_id(
        &turn.conversation.0,
        prepared.message_id(),
    ))
}

async fn load_terminal_obligation_for_turn_tx(
    tx: &mut sqlx::SqliteConnection,
    turn_id: TurnAuthorityId,
) -> DbResult<Option<DirectTurnTerminalObligation>> {
    let row = sqlx::query(
        "SELECT turn_id, expected_generation, terminal_kind, terminal_reason, cancellation_source,
                target_state, target_state_updated_at_us, response_message_id
         FROM direct_turn_terminal_obligations WHERE turn_id = ?1",
    )
    .bind(to_i64(turn_id.0, "turn_id")?)
    .fetch_optional(tx)
    .await?;
    row.as_ref().map(parse_terminal_obligation_row).transpose()
}

async fn persist_terminal_obligation_tx(
    tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
    input: &DirectTurnTerminalObligationInput,
) -> DbResult<()> {
    if input.projection.state_updated_at.timestamp_micros() < 0 {
        return Err(DbError::Serialization(
            "direct-turn terminal target timestamp must be nonnegative".to_string(),
        ));
    }
    let (terminal_kind, terminal_reason) = terminal_sql(&input.terminal);
    let target_state = serde_json::to_string(&input.projection.state).map_err(|error| {
        DbError::Serialization(format!("encode direct-turn terminal target state: {error}"))
    })?;
    let updated = sqlx::query(
        "INSERT INTO direct_turn_terminal_obligations
         (turn_id, expected_generation, terminal_kind, terminal_reason, target_state,
          target_state_updated_at_us, response_message_id, cancellation_source)
         SELECT turn_id, generation, ?3, ?4, ?5, ?6, ?7, ?8
         FROM durable_turns
         WHERE turn_id = ?1 AND generation = ?2 AND terminal_kind IS NULL
           AND owns_conversation = 1
         ON CONFLICT(turn_id) DO NOTHING",
    )
    .bind(to_i64(input.turn_id.0, "turn_id")?)
    .bind(to_i64(input.expected_generation, "generation")?)
    .bind(terminal_kind)
    .bind(terminal_reason)
    .bind(target_state)
    .bind(input.projection.state_updated_at.timestamp_micros())
    .bind(&input.response_message_id)
    .bind(
        input
            .terminal
            .cancellation_source()
            .map(phoenix_workflow::CancellationSource::code),
    )
    .execute(&mut **tx)
    .await?;
    if updated.rows_affected() != 1 {
        let Some(existing) = load_terminal_obligation_for_turn_tx(tx, input.turn_id).await? else {
            return Err(conflict(TurnConflict::StaleGeneration {
                actual: input.expected_generation,
            }));
        };
        if existing.expected_generation != input.expected_generation
            || existing.terminal != input.terminal
            || !projections_match(&existing.projection, &input.projection)
            || existing.response_message_id != input.response_message_id
        {
            return Err(DbError::Serialization(
                "direct-turn terminal obligation conflicts with first durable payload".to_string(),
            ));
        }
    }
    Ok(())
}

fn expected_conversation_id(evidence: &TerminalEvidenceExpectation) -> &str {
    match evidence {
        TerminalEvidenceExpectation::Messages(messages) => messages
            .first()
            .map_or("", |message| message.conversation_id.as_str()),
        TerminalEvidenceExpectation::ObligationOnly { conversation_id }
        | TerminalEvidenceExpectation::MessageMutation {
            conversation_id, ..
        } => conversation_id,
    }
}

fn projections_match(
    actual: &PersistedConversationProjection,
    expected: &PersistedConversationProjection,
) -> bool {
    actual.state == expected.state
        && actual.state_updated_at.timestamp_micros()
            == expected.state_updated_at.timestamp_micros()
}

fn terminal_from_sql(
    terminal_kind: Option<&str>,
    terminal_reason: Option<String>,
    cancellation_source: Option<&str>,
) -> DbResult<Option<TurnTerminal>> {
    match terminal_kind {
        None => Ok(None),
        Some("Completed") => Ok(Some(TurnTerminal::Completed)),
        Some("Cancelled") => Ok(Some(cancelled_from_sql(cancellation_source))),
        Some("Failed") => Ok(Some(TurnTerminal::Failed {
            reason: terminal_reason.ok_or_else(|| {
                DbError::Serialization("failed terminal turn missing reason".to_string())
            })?,
        })),
        Some(other) => Err(DbError::Serialization(format!(
            "unknown direct-turn terminal kind: {other}"
        ))),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExecutionOccurrenceExpectation<'a> {
    Absent,
    Exact(&'a str),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TerminalizeAuthoritativeTurnOutcome {
    Settled(TurnStep),
    OccurrenceChanged,
}

struct CapturedExecutionOccurrence {
    source_kind: String,
    conversation_id: String,
    message_id: String,
}

async fn load_exact_execution_occurrence_tx(
    tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
    input: &TerminalizeAuthoritativeTurnInput,
    message_id: Option<&str>,
) -> DbResult<Option<CapturedExecutionOccurrence>> {
    let (turn_id, _, _) = terminal_command_parts(&input.command)?;
    let occurrence = sqlx::query_as::<_, (String, String, String)>(
        "SELECT occurrence.source_kind, occurrence.conversation_id, occurrence.message_id
         FROM steering_execution_occurrences occurrence
         WHERE occurrence.source_kind IN ('steering', 'seeded_fork', 'interaction_response')
           AND occurrence.conversation_id = (
               SELECT conversation_id FROM durable_turns WHERE turn_id = ?2
           )
           AND (
               occurrence.message_id = ?1
               OR (
                   ?1 IS NULL
                   AND occurrence.source_kind = 'interaction_response'
                   AND EXISTS (
                       SELECT 1 FROM durable_turns owner
                       WHERE owner.turn_id = ?2
                         AND owner.owns_conversation = 1
                         AND owner.terminal_kind IS NULL
                   )
               )
           )",
    )
    .bind(message_id)
    .bind(to_i64(turn_id.0, "turn_id")?)
    .fetch_optional(&mut **tx)
    .await?;
    Ok(occurrence.map(
        |(source_kind, conversation_id, message_id)| CapturedExecutionOccurrence {
            source_kind,
            conversation_id,
            message_id,
        },
    ))
}

async fn has_execution_occurrence_for_turn_tx(
    tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
    input: &TerminalizeAuthoritativeTurnInput,
) -> DbResult<bool> {
    let (turn_id, _, _) = terminal_command_parts(&input.command)?;
    sqlx::query_scalar(
        "SELECT EXISTS(
             SELECT 1
             FROM steering_execution_occurrences occurrence
             WHERE occurrence.source_kind IN ('steering', 'seeded_fork', 'interaction_response')
               AND occurrence.conversation_id = (
                 SELECT conversation_id FROM durable_turns WHERE turn_id = ?1
             )
         )",
    )
    .bind(to_i64(turn_id.0, "turn_id")?)
    .fetch_one(&mut **tx)
    .await
    .map_err(Into::into)
}

fn cancelled_from_sql(code: Option<&str>) -> TurnTerminal {
    code.and_then(phoenix_workflow::CancellationSource::from_code)
        .map_or(TurnTerminal::Cancelled, |source| {
            TurnTerminal::CancelledWithSource { source }
        })
}

async fn persisted_turn_terminal_tx(
    tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
    command: &TurnCommand,
) -> DbResult<TurnTerminal> {
    let (turn_id, _, _) = terminal_command_parts(command)?;
    let (kind, reason, source): (String, Option<String>, Option<String>) = sqlx::query_as(
        "SELECT terminal_kind, terminal_reason, cancellation_source FROM durable_turns WHERE turn_id = ?1",
    )
    .bind(to_i64(turn_id.0, "turn_id")?)
    .fetch_one(&mut **tx)
    .await?;
    match kind.as_str() {
        "Completed" => Ok(TurnTerminal::Completed),
        "Cancelled" => Ok(cancelled_from_sql(source.as_deref())),
        "Failed" => Ok(TurnTerminal::Failed {
            reason: reason.unwrap_or_else(|| "turn failed".to_string()),
        }),
        other => Err(DbError::Serialization(format!(
            "unknown durable turn terminal kind: {other}"
        ))),
    }
}

async fn settle_captured_execution_occurrence_tx(
    tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
    occurrence: CapturedExecutionOccurrence,
    terminal: &TurnTerminal,
    ending_response: &crate::EndingResponse,
) -> DbResult<()> {
    let (terminal_kind, terminal_reason) = match terminal {
        TurnTerminal::Completed => ("Completed", None),
        TurnTerminal::Cancelled | TurnTerminal::CancelledWithSource { .. } => ("Cancelled", None),
        TurnTerminal::Failed { reason } => ("Failed", Some(reason.as_str())),
    };
    let source_kind =
        crate::coordinator_watches::MessageExecutionSource::from_db(&occurrence.source_kind)?;
    if matches!(
        &source_kind,
        crate::coordinator_watches::MessageExecutionSource::Steering
    ) {
        crate::product_creation::record_initial_execution_receipt_tx(
            tx,
            &occurrence.conversation_id,
            &occurrence.message_id,
            terminal,
        )
        .await?;
    }
    crate::coordinator_watches::record_steering_event_with_response_tx(
        tx,
        source_kind,
        &occurrence.message_id,
        &occurrence.conversation_id,
        terminal_kind,
        terminal_reason,
        ending_response,
    )
    .await?;
    sqlx::query("DELETE FROM steering_execution_occurrences WHERE message_id = ?1")
        .bind(&occurrence.message_id)
        .execute(&mut **tx)
        .await?;
    Ok(())
}

fn terminal_command_parts(command: &TurnCommand) -> DbResult<(TurnAuthorityId, u64, TurnTerminal)> {
    match command {
        TurnCommand::Complete {
            turn_id,
            expected_generation,
        } => Ok((*turn_id, *expected_generation, TurnTerminal::Completed)),
        TurnCommand::Cancel {
            turn_id,
            expected_generation,
        } => Ok((*turn_id, *expected_generation, TurnTerminal::Cancelled)),
        TurnCommand::CancelWithSource {
            turn_id,
            expected_generation,
            source,
        } => Ok((
            *turn_id,
            *expected_generation,
            TurnTerminal::CancelledWithSource { source: *source },
        )),
        TurnCommand::Fail {
            turn_id,
            expected_generation,
            reason,
        } => Ok((
            *turn_id,
            *expected_generation,
            TurnTerminal::Failed {
                reason: reason.clone(),
            },
        )),
        TurnCommand::Accept { .. }
        | TurnCommand::Materialize { .. }
        | TurnCommand::Rearm { .. } => Err(DbError::Serialization(
            "terminal repository command required".to_string(),
        )),
    }
}

fn parse_terminal_obligation_row(
    row: &sqlx::sqlite::SqliteRow,
) -> DbResult<DirectTurnTerminalObligation> {
    let terminal_kind: String = row.try_get("terminal_kind")?;
    let terminal = terminal_from_sql(
        Some(&terminal_kind),
        row.try_get("terminal_reason")?,
        row.try_get::<Option<String>, _>("cancellation_source")?
            .as_deref(),
    )?
    .ok_or_else(|| {
        DbError::Serialization("terminal obligation is missing terminal kind".to_string())
    })?;
    let target_state_json: String = row.try_get("target_state")?;
    let state = serde_json::from_str(&target_state_json).map_err(|error| {
        DbError::Serialization(format!("decode direct-turn terminal target state: {error}"))
    })?;
    let timestamp_us: i64 = row.try_get("target_state_updated_at_us")?;
    let state_updated_at =
        DateTime::<Utc>::from_timestamp_micros(timestamp_us).ok_or_else(|| {
            DbError::Serialization(format!(
                "direct-turn terminal target timestamp is out of range: {timestamp_us}"
            ))
        })?;
    Ok(DirectTurnTerminalObligation {
        turn_id: TurnAuthorityId(to_u64(row.try_get("turn_id")?, "turn_id")?),
        expected_generation: to_u64(row.try_get("expected_generation")?, "expected_generation")?,
        terminal,
        projection: PersistedConversationProjection {
            state,
            state_updated_at,
        },
        response_message_id: row.try_get("response_message_id")?,
    })
}

fn terminal_commit_timestamp() -> Timestamp {
    let seconds = phoenix_time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or(0);
    Timestamp(seconds)
}

impl crate::Database {
    /// Read the phase and its materialized runtime turn from one `SQLite` snapshot.
    pub async fn get_conversation_with_active_runtime_turn(
        &self,
        conversation_id: &str,
    ) -> DbResult<(crate::Conversation, Option<(TurnAuthorityId, u64)>)> {
        let mut tx =
            crate::settlement_acquire::begin_settlement_read(&self.pool, &self.pool_observer)
                .await?;
        let conversation = Self::get_conversation_on(&mut *tx, conversation_id).await?;
        let active = if conversation.state.allows_user_cancel() {
            sqlx::query_as::<_, (i64, i64)>(
                "SELECT turn_id, generation FROM durable_turns
                 WHERE conversation_id = ?1 AND disposition = 'Runtime'
                   AND terminal_kind IS NULL AND owns_conversation = 1
                   AND canonical_message_id IS NOT NULL",
            )
            .bind(conversation_id)
            .fetch_optional(&mut *tx)
            .await?
            .map(|(turn, generation)| {
                Ok::<_, DbError>((
                    TurnAuthorityId(to_u64(turn, "turn_id")?),
                    to_u64(generation, "generation")?,
                ))
            })
            .transpose()?
        } else {
            None
        };
        tx.rollback().await?;
        Ok((conversation, active))
    }
}

async fn load_active_runtime_turn_tx(
    _pool: &sqlx::SqlitePool,
    tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
    conversation: &ConversationAuthority,
) -> DbResult<Option<DurableTurn>> {
    let row = sqlx::query(
        "SELECT * FROM durable_turns
         WHERE conversation_id = ?1
           AND disposition = 'Runtime'
           AND terminal_kind IS NULL
           AND owns_conversation = 1",
    )
    .bind(&conversation.0)
    .fetch_optional(&mut **tx)
    .await?;
    match row {
        Some(row) => Ok(Some(row_to_turn_tx(tx, row).await?)),
        None => Ok(None),
    }
}

async fn load_turn_for_workflow_tx(
    _pool: &sqlx::SqlitePool,
    tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
    turn_id: TurnAuthorityId,
    workflow_id: WorkflowId,
) -> DbResult<Option<DurableTurn>> {
    let row = sqlx::query("SELECT * FROM durable_turns WHERE turn_id = ?1 AND workflow_id = ?2")
        .bind(to_i64(turn_id.0, "turn_id")?)
        .bind(to_i64(workflow_id.0, "workflow_id")?)
        .fetch_optional(&mut **tx)
        .await?;
    match row {
        Some(row) => Ok(Some(row_to_turn_tx(tx, row).await?)),
        None => Ok(None),
    }
}

fn local_codec_owned(codec: &phoenix_workflow::CodecRef) -> LocalCodec {
    LocalCodec {
        family: codec.family.to_string(),
        version: codec.version,
    }
}

fn timestamp_to_datetime(timestamp: Timestamp) -> DateTime<Utc> {
    DateTime::from_timestamp(i64::try_from(timestamp.0).unwrap_or(0), 0)
        .unwrap_or(DateTime::<Utc>::UNIX_EPOCH)
}

fn rehydrate_prepared_from_parts(
    fingerprint: String,
    conversation: &ConversationAuthority,
    payload: &PreparedDirectTurnPayload,
) -> DbResult<PreparedTurn> {
    let exact = payload
        .to_exact_bytes()
        .map_err(|error| DbError::Serialization(error.to_string()))?;
    match PreparedTurn::rehydrate(conversation, fingerprint.clone(), exact) {
        Ok(prepared) => Ok(prepared),
        Err(original_error) => {
            let historical = payload
                .pre_source_call_exact_bytes()
                .map_err(|error| DbError::Serialization(error.to_string()))?;
            match historical {
                Some(exact) => {
                    PreparedTurn::rehydrate(conversation, fingerprint, exact).map_err(conflict)
                }
                None => Err(conflict(original_error)),
            }
        }
    }
}

async fn load_prepared_turn_from_row(
    pool: &sqlx::SqlitePool,
    row: &sqlx::sqlite::SqliteRow,
) -> DbResult<PreparedTurn> {
    let conversation = ConversationAuthority(row.get("conversation_id"));
    let payload = load_prepared_payload_pool(
        pool,
        TurnAuthorityId(to_u64(row.get("turn_id"), "turn_id")?),
    )
    .await?;
    rehydrate_prepared_from_parts(row.get("prepared_fingerprint"), &conversation, &payload)
}

fn verify_prepared_payload(
    turn: &DurableTurn,
    stored: &PreparedDirectTurnPayload,
    prepared: &PreparedDirectTurnPayload,
) -> DbResult<()> {
    if prepared != stored {
        return Err(prepared_semantics_changed(&turn.prepared));
    }
    Ok(())
}

fn prepared_semantics_changed(prepared: &PreparedTurn) -> DbError {
    conflict(TurnConflict::PreparedSemanticsChanged {
        authoritative_fingerprint: prepared.fingerprint().to_string(),
    })
}

fn decode_prepared_payload_with_normalized_attachments(
    payload: &[u8],
    origin: phoenix_core::domain::db_schema::InputOrigin,
    submitted_images: Vec<ImageData>,
    submitted_files: Vec<SubmittedDirectTurnFileAttachment>,
    delivery_images: Vec<ImageData>,
    delivery_files: Vec<FileAttachment>,
) -> DbResult<PreparedDirectTurnPayload> {
    let has_normalized_attachments = !submitted_images.is_empty()
        || !submitted_files.is_empty()
        || !delivery_images.is_empty()
        || !delivery_files.is_empty();
    if !has_normalized_attachments {
        if let Ok(mut legacy) = PreparedDirectTurnPayload::from_exact_bytes(payload) {
            legacy.submitted.origin = origin;
            return Ok(legacy);
        }
    }
    let mut prepared = PreparedDirectTurnPayload::rehydrate_from_normalized_bytes(
        payload,
        submitted_images,
        submitted_files,
        delivery_images,
        delivery_files,
    )
    .map_err(|error| DbError::Serialization(error.to_string()))?;
    prepared.submitted.origin = origin;
    Ok(prepared)
}

async fn load_prepared_payload_pool(
    pool: &sqlx::SqlitePool,
    turn_id: TurnAuthorityId,
) -> DbResult<PreparedDirectTurnPayload> {
    let row = sqlx::query("SELECT prepared_payload, origin_kind, origin_product_conversation_id, origin_transcript_id, origin_subscription_event_id, origin_source_instance_id, origin_source_message_id, origin_source_tool_use_id, origin_slack_request_id, origin_reminder_id FROM durable_turns WHERE turn_id = ?1")
        .bind(to_i64(turn_id.0, "turn_id")?)
        .fetch_one(pool)
        .await?;
    let payload: Vec<u8> = row.try_get("prepared_payload")?;
    let origin = super::super::decode_origin(&row)?;
    let submitted_images = load_prepared_turn_submitted_images(pool, turn_id).await?;
    let submitted_files = load_prepared_turn_submitted_files(pool, turn_id).await?;
    let delivery_images = load_prepared_turn_delivery_images(pool, turn_id).await?;
    let delivery_files = load_prepared_turn_delivery_files(pool, turn_id).await?;
    decode_prepared_payload_with_normalized_attachments(
        &payload,
        origin,
        submitted_images,
        submitted_files,
        delivery_images,
        delivery_files,
    )
}

async fn load_prepared_payload_tx(
    tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
    turn_id: TurnAuthorityId,
) -> DbResult<PreparedDirectTurnPayload> {
    let row = sqlx::query("SELECT prepared_payload, origin_kind, origin_product_conversation_id, origin_transcript_id, origin_subscription_event_id, origin_source_instance_id, origin_source_message_id, origin_source_tool_use_id, origin_slack_request_id, origin_reminder_id FROM durable_turns WHERE turn_id = ?1")
        .bind(to_i64(turn_id.0, "turn_id")?)
        .fetch_one(&mut **tx)
        .await?;
    let payload: Vec<u8> = row.try_get("prepared_payload")?;
    let origin = super::super::decode_origin(&row)?;
    let submitted_images = load_prepared_turn_submitted_images(tx.as_mut(), turn_id).await?;
    let submitted_files = load_prepared_turn_submitted_files(tx.as_mut(), turn_id).await?;
    let delivery_images = load_prepared_turn_delivery_images(tx.as_mut(), turn_id).await?;
    let delivery_files = load_prepared_turn_delivery_files(tx.as_mut(), turn_id).await?;
    decode_prepared_payload_with_normalized_attachments(
        &payload,
        origin,
        submitted_images,
        submitted_files,
        delivery_images,
        delivery_files,
    )
}

async fn load_prepared_turn_submitted_images<'c, E>(
    executor: E,
    turn_id: TurnAuthorityId,
) -> DbResult<Vec<ImageData>>
where
    E: sqlx::Executor<'c, Database = sqlx::Sqlite>,
{
    sqlx::query("SELECT media_type, data FROM durable_turn_submitted_images WHERE turn_id = ?1 ORDER BY ordinal")
        .bind(to_i64(turn_id.0, "turn_id")?)
        .map(|row: sqlx::sqlite::SqliteRow| ImageData {
            data: row.get("data"),
            media_type: row.get("media_type"),
        })
        .fetch_all(executor)
        .await
        .map_err(DbError::Sqlx)
}

async fn load_prepared_turn_submitted_files<'c, E>(
    executor: E,
    turn_id: TurnAuthorityId,
) -> DbResult<Vec<SubmittedDirectTurnFileAttachment>>
where
    E: sqlx::Executor<'c, Database = sqlx::Sqlite>,
{
    sqlx::query(
        "SELECT original_name, media_type, size_bytes, stored_path
         FROM durable_turn_submitted_files WHERE turn_id = ?1 ORDER BY ordinal",
    )
    .bind(to_i64(turn_id.0, "turn_id")?)
    .map(
        |row: sqlx::sqlite::SqliteRow| SubmittedDirectTurnFileAttachment {
            original_name: row.get("original_name"),
            media_type: row.get("media_type"),
            size_bytes: u64::try_from(row.get::<i64, _>("size_bytes")).unwrap_or(0),
            stored_path: row.get("stored_path"),
        },
    )
    .fetch_all(executor)
    .await
    .map_err(DbError::Sqlx)
}

async fn load_prepared_turn_delivery_images<'c, E>(
    executor: E,
    turn_id: TurnAuthorityId,
) -> DbResult<Vec<ImageData>>
where
    E: sqlx::Executor<'c, Database = sqlx::Sqlite>,
{
    sqlx::query("SELECT media_type, data FROM durable_turn_delivery_images WHERE turn_id = ?1 ORDER BY ordinal")
        .bind(to_i64(turn_id.0, "turn_id")?)
        .map(|row: sqlx::sqlite::SqliteRow| ImageData {
            data: row.get("data"),
            media_type: row.get("media_type"),
        })
        .fetch_all(executor)
        .await
        .map_err(DbError::Sqlx)
}

async fn load_prepared_turn_delivery_files<'c, E>(
    executor: E,
    turn_id: TurnAuthorityId,
) -> DbResult<Vec<FileAttachment>>
where
    E: sqlx::Executor<'c, Database = sqlx::Sqlite>,
{
    sqlx::query(
        "SELECT original_name, media_type, size_bytes, stored_path
         FROM durable_turn_delivery_files WHERE turn_id = ?1 ORDER BY ordinal",
    )
    .bind(to_i64(turn_id.0, "turn_id")?)
    .map(|row: sqlx::sqlite::SqliteRow| FileAttachment {
        original_name: row.get("original_name"),
        media_type: row.get("media_type"),
        size_bytes: u64::try_from(row.get::<i64, _>("size_bytes")).unwrap_or(0),
        stored_path: row.get("stored_path"),
    })
    .fetch_all(executor)
    .await
    .map_err(DbError::Sqlx)
}

async fn insert_prepared_turn_attachments_tx(
    tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
    turn_id: TurnAuthorityId,
    prepared: &PreparedDirectTurnPayload,
) -> DbResult<()> {
    for (ordinal, image) in prepared.submitted.images.iter().enumerate() {
        sqlx::query(
            "INSERT INTO durable_turn_submitted_images (turn_id, ordinal, media_type, data)
             VALUES (?1, ?2, ?3, ?4)",
        )
        .bind(to_i64(turn_id.0, "turn_id")?)
        .bind(i64::try_from(ordinal).unwrap_or(i64::MAX))
        .bind(&image.media_type)
        .bind(&image.data)
        .execute(&mut **tx)
        .await?;
    }
    for (ordinal, file) in prepared.submitted.files.iter().enumerate() {
        sqlx::query(
            "INSERT INTO durable_turn_submitted_files
             (turn_id, ordinal, original_name, media_type, size_bytes, stored_path)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        )
        .bind(to_i64(turn_id.0, "turn_id")?)
        .bind(i64::try_from(ordinal).unwrap_or(i64::MAX))
        .bind(&file.original_name)
        .bind(&file.media_type)
        .bind(i64::try_from(file.size_bytes).unwrap_or(i64::MAX))
        .bind(&file.stored_path)
        .execute(&mut **tx)
        .await?;
    }
    for (ordinal, image) in prepared.delivery.images.iter().enumerate() {
        sqlx::query(
            "INSERT INTO durable_turn_delivery_images (turn_id, ordinal, media_type, data)
             VALUES (?1, ?2, ?3, ?4)",
        )
        .bind(to_i64(turn_id.0, "turn_id")?)
        .bind(i64::try_from(ordinal).unwrap_or(i64::MAX))
        .bind(&image.media_type)
        .bind(&image.data)
        .execute(&mut **tx)
        .await?;
    }
    for (ordinal, file) in prepared.delivery.files.iter().enumerate() {
        sqlx::query(
            "INSERT INTO durable_turn_delivery_files
             (turn_id, ordinal, original_name, media_type, size_bytes, stored_path)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        )
        .bind(to_i64(turn_id.0, "turn_id")?)
        .bind(i64::try_from(ordinal).unwrap_or(i64::MAX))
        .bind(&file.original_name)
        .bind(&file.media_type)
        .bind(i64::try_from(file.size_bytes).unwrap_or(i64::MAX))
        .bind(&file.stored_path)
        .execute(&mut **tx)
        .await?;
    }
    Ok(())
}

async fn update_conversation_projection_tx(
    tx: &mut super::WorkflowTx<'_>,
    conversation: &ConversationAuthority,
    projection: &PersistedConversationProjection,
) -> DbResult<()> {
    let state_json = serde_json::to_string(&projection.state)
        .map_err(|error| DbError::Serialization(error.to_string()))?;
    let updated = crate::list_write::query(
        "UPDATE conversations
         SET state = ?1, state_kind = ?2, state_updated_at = ?3, updated_at = ?3
         WHERE id = ?4",
    )
    .bind(state_json)
    .bind(crate::conv_state_kind(&projection.state))
    .bind(projection.state_updated_at.to_rfc3339())
    .bind(&conversation.0)
    .execute(&mut *tx.tx)
    .await?
    .rows_affected();
    if updated != 1 {
        return Err(DbError::ConversationNotFound(conversation.0.clone()));
    }
    Ok(())
}

async fn update_conversation_state_for_adoption_tx(
    tx: &mut super::WorkflowTx<'_>,
    conversation: &ConversationAuthority,
    input: &MaterializeAuthoritativeTurnInput,
) -> DbResult<()> {
    let state_json = serde_json::to_string(&input.accepted_state)
        .map_err(|error| DbError::Serialization(error.to_string()))?;
    let updated = crate::list_write::query(
        "UPDATE conversations
         SET state = ?1, state_kind = ?2, state_updated_at = ?3, updated_at = ?3
         WHERE id = ?4",
    )
    .bind(state_json)
    .bind(crate::conv_state_kind(&input.accepted_state))
    .bind(input.state_updated_at.to_rfc3339())
    .bind(&conversation.0)
    .execute(&mut *tx.tx)
    .await?
    .rows_affected();
    if updated != 1 {
        return Err(DbError::ConversationNotFound(conversation.0.clone()));
    }
    Ok(())
}

async fn insert_canonical_message_tx(
    tx: &mut super::WorkflowTx<'_>,
    turn: &DurableTurn,
    canonical_message_id: &CanonicalMessageId,
    sequence_id: i64,
    created_at: Timestamp,
    prepared: &PreparedDirectTurnPayload,
) -> DbResult<Message> {
    let (content, display_data) = prepared.message_content_and_display_data();
    let created_at_dt = timestamp_to_datetime(created_at);
    let content_str = serde_json::to_string(&content.to_stored_json())
        .map_err(|e| DbError::Serialization(e.to_string()))?;
    let display_str = display_data
        .as_ref()
        .map(serde_json::to_string)
        .transpose()
        .map_err(|e| DbError::Serialization(e.to_string()))?;
    crate::list_write::query(
        "INSERT INTO messages (
            message_id, conversation_id, sequence_id, message_type, content, display_data, usage_data, created_at,
            origin_kind, origin_product_conversation_id, origin_transcript_id, origin_subscription_event_id, origin_source_instance_id, origin_source_message_id, origin_source_tool_use_id, origin_slack_request_id, origin_reminder_id
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, NULL, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16)",
    )
    .bind(&canonical_message_id.0)
    .bind(&turn.conversation.0)
    .bind(sequence_id)
    .bind(content.message_type().to_string())
    .bind(&content_str)
    .bind(&display_str)
    .bind(created_at_dt.to_rfc3339())
    .bind(prepared.submitted.origin.db_parts().0)
    .bind(prepared.submitted.origin.db_parts().1)
    .bind(prepared.submitted.origin.db_parts().2)
    .bind(prepared.submitted.origin.db_parts().3)
    .bind(prepared.submitted.origin.db_parts().4)
    .bind(prepared.submitted.origin.source_call().map(|call| call.message_id.as_str()))
    .bind(prepared.submitted.origin.source_call().map(|call| call.tool_use_id.as_str()))
    .bind(prepared.submitted.origin.slack_request_id())
    .bind(prepared.submitted.origin.reminder_id())
    .execute(&mut *tx.tx)
    .await
    .map_err(map_constraint)?;
    crate::message_attachments::insert(&mut tx.tx, &canonical_message_id.0, &content).await?;
    crate::list_write::query("UPDATE conversations SET updated_at = ?1 WHERE id = ?2")
        .bind(created_at_dt.to_rfc3339())
        .bind(&turn.conversation.0)
        .execute(&mut *tx.tx)
        .await?;
    if has_message_fts_tx(tx).await? {
        let message = Message {
            origin: prepared.submitted.origin.clone(),
            message_id: canonical_message_id.0.clone(),
            conversation_id: turn.conversation.0.clone(),
            sequence_id,
            message_type: content.message_type(),
            content: content.clone(),
            display_data: display_data.clone(),
            usage_data: None,
            created_at: created_at_dt,
        };
        crate::retrieval::fts_upsert_conn(
            &mut tx.tx,
            &message,
            crate::retrieval::FtsObservation::ParentTransaction(
                crate::sqlite_telemetry::ParentSqliteObserver::UninstrumentedNested,
            ),
        )
        .await?;
        Ok(message)
    } else {
        Ok(Message {
            origin: prepared.submitted.origin.clone(),
            message_id: canonical_message_id.0.clone(),
            conversation_id: turn.conversation.0.clone(),
            sequence_id,
            message_type: content.message_type(),
            content,
            display_data,
            usage_data: None,
            created_at: created_at_dt,
        })
    }
}

async fn load_optional_message_by_id_tx(
    tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
    message_id: &str,
) -> DbResult<Option<Message>> {
    let exists: i64 =
        sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM messages WHERE message_id = ?1)")
            .bind(message_id)
            .fetch_one(&mut **tx)
            .await?;
    if exists == 0 {
        return Ok(None);
    }
    load_message_by_id_tx(tx, message_id).await.map(Some)
}

async fn load_message_by_id_tx(
    tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
    message_id: &str,
) -> DbResult<Message> {
    let row = sqlx::query(
        "SELECT message_id, conversation_id, sequence_id, message_type, content, display_data, usage_data, created_at, origin_kind, origin_product_conversation_id, origin_transcript_id, origin_subscription_event_id, origin_source_instance_id, origin_source_message_id, origin_source_tool_use_id, origin_slack_request_id, origin_reminder_id
         FROM messages WHERE message_id = ?1",
    )
    .bind(message_id)
    .fetch_one(&mut **tx)
    .await
    .map_err(|e| {
        if matches!(e, sqlx::Error::RowNotFound) {
            DbError::MessageNotFound(message_id.to_string())
        } else {
            DbError::Sqlx(e)
        }
    })?;
    let mut message = crate::parse_message_row(row).map_err(DbError::Sqlx)?;
    crate::message_attachments::hydrate(tx, std::slice::from_mut(&mut message)).await?;
    Ok(message)
}

fn verify_existing_materialized_message_without_sequence(
    message: &Message,
    turn: &DurableTurn,
    prepared: &PreparedDirectTurnPayload,
) -> DbResult<()> {
    if message.conversation_id != turn.conversation.0 {
        return Err(prepared_semantics_changed(&turn.prepared));
    }
    let (expected_content, expected_display) = prepared.message_content_and_display_data();
    if message.content != expected_content || message.display_data != expected_display {
        return Err(prepared_semantics_changed(&turn.prepared));
    }
    Ok(())
}

async fn has_message_fts_tx(tx: &mut super::WorkflowTx<'_>) -> DbResult<bool> {
    let exists = sqlx::query_scalar::<_, i64>(
        "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = 'message_fts'",
    )
    .fetch_one(&mut *tx.tx)
    .await?;
    Ok(exists > 0)
}

async fn load_live_attempt_tx(
    tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
    workflow_id: WorkflowId,
    effect_id: u64,
) -> DbResult<Option<super::LocalAttemptRecord>> {
    let rows = sqlx::query(
        "SELECT a.attempt_id, a.ordinal, a.declared_workflow_version, a.generation,
                a.effect_id, a.process_incarnation, a.status, l.lease_until
         FROM workflow_attempts a
         LEFT JOIN workflow_reclaimable_leases l
           ON l.workflow_id = a.workflow_id AND l.attempt_id = a.attempt_id
         WHERE a.workflow_id = ?1 AND a.effect_id = ?2
           AND a.status IN ('Begun', 'ObservationRecorded')
         ORDER BY a.ordinal
         LIMIT 1",
    )
    .bind(to_i64(workflow_id.0, "workflow_id")?)
    .bind(to_i64(effect_id, "effect_id")?)
    .fetch_optional(&mut **tx)
    .await?;
    rows.map(|row| {
        let authority = super::LocalAttemptAuthority {
            workflow_id,
            declared_workflow_version: Version(to_u64(
                row.get::<i64, _>("declared_workflow_version"),
                "declared_workflow_version",
            )?),
            generation: Generation(to_u64(row.get::<i64, _>("generation"), "generation")?),
            effect_id: EffectId(to_u64(row.get::<i64, _>("effect_id"), "effect_id")?),
            attempt_id: AttemptId(to_u64(row.get::<i64, _>("attempt_id"), "attempt_id")?),
            process_incarnation: ProcessIncarnation(to_u64(
                row.get::<i64, _>("process_incarnation"),
                "process_incarnation",
            )?),
        };
        Ok(super::LocalAttemptRecord {
            id: authority.attempt_id,
            ordinal: u32::try_from(row.get::<i64, _>("ordinal"))
                .map_err(|_| DbError::Serialization("ordinal exceeds u32".to_string()))?,
            authority: authority.clone(),
            status: parse_attempt_status_local(&row.get::<String, _>("status"))?,
            lease: row
                .get::<Option<i64>, _>("lease_until")
                .map(|value| {
                    to_u64(value, "lease_until").map(|lease_until| super::LocalReclaimableLease {
                        attempt_id: authority.attempt_id,
                        lease_until: LeaseExpiry(lease_until),
                    })
                })
                .transpose()?,
        })
    })
    .transpose()
}

async fn next_attempt_id_tx(tx: &mut super::WorkflowTx<'_>) -> DbResult<AttemptId> {
    sqlx::query(
        "INSERT INTO workflow_global_sequences (sequence_name, next_value)
         VALUES ('attempt', 2)
         ON CONFLICT(sequence_name)
         DO UPDATE SET next_value = workflow_global_sequences.next_value + 1",
    )
    .execute(&mut *tx.tx)
    .await?;
    let next = sqlx::query_scalar::<_, i64>(
        "SELECT next_value - 1 FROM workflow_global_sequences WHERE sequence_name = 'attempt'",
    )
    .fetch_one(&mut *tx.tx)
    .await?;
    Ok(AttemptId(to_u64(next, "attempt_id")?))
}

async fn next_workflow_sequence_tx(
    tx: &mut super::WorkflowTx<'_>,
    workflow_id: WorkflowId,
    sequence_name: &str,
) -> DbResult<u64> {
    sqlx::query(
        "INSERT INTO workflow_sequences (workflow_id, sequence_name, next_value)
         VALUES (?1, ?2, 2)
         ON CONFLICT(workflow_id, sequence_name)
         DO UPDATE SET next_value = workflow_sequences.next_value + 1",
    )
    .bind(to_i64(workflow_id.0, "workflow_id")?)
    .bind(sequence_name)
    .execute(&mut *tx.tx)
    .await?;
    let next = sqlx::query_scalar::<_, i64>(
        "SELECT next_value - 1 FROM workflow_sequences
         WHERE workflow_id = ?1 AND sequence_name = ?2",
    )
    .bind(to_i64(workflow_id.0, "workflow_id")?)
    .bind(sequence_name)
    .fetch_one(&mut *tx.tx)
    .await?;
    to_u64(next, sequence_name)
}

async fn expire_direct_turn_lease_in_tx(
    tx: &mut super::WorkflowTx<'_>,
    input: &super::ExpireLeaseInput,
) -> DbResult<AuthorityOutcome> {
    let lease = sqlx::query("SELECT a.status as attempt_status, e.capability_kind FROM workflow_reclaimable_leases l JOIN workflow_attempts a ON a.workflow_id = l.workflow_id AND a.attempt_id = l.attempt_id JOIN workflow_effects e ON e.workflow_id = a.workflow_id AND e.effect_id = a.effect_id WHERE l.workflow_id = ?1 AND l.attempt_id = ?2 AND a.effect_id = ?3 AND l.lease_until <= ?4")
        .bind(to_i64(input.workflow_id.0, "workflow_id")?)
        .bind(to_i64(input.attempt_id.0, "attempt_id")?)
        .bind(to_i64(input.effect_id.0, "effect_id")?)
        .bind(to_i64(input.now.0, "now")?)
        .fetch_optional(&mut *tx.tx)
        .await?;
    let Some(lease) = lease else {
        return Ok(AuthorityOutcome::StaleAuthority);
    };
    if !matches!(
        lease.get::<String, _>("attempt_status").as_str(),
        "Begun" | "ObservationRecorded"
    ) {
        return Ok(AuthorityOutcome::StaleAuthority);
    }
    sqlx::query(
        "DELETE FROM workflow_reclaimable_leases WHERE workflow_id = ?1 AND attempt_id = ?2",
    )
    .bind(to_i64(input.workflow_id.0, "workflow_id")?)
    .bind(to_i64(input.attempt_id.0, "attempt_id")?)
    .execute(&mut *tx.tx)
    .await?;
    sqlx::query("UPDATE workflow_attempts SET status = 'AuthorityLost' WHERE workflow_id = ?1 AND attempt_id = ?2")
        .bind(to_i64(input.workflow_id.0, "workflow_id")?)
        .bind(to_i64(input.attempt_id.0, "attempt_id")?)
        .execute(&mut *tx.tx)
        .await?;
    sqlx::query("UPDATE workflow_effects SET status = 'Eligible' WHERE workflow_id = ?1 AND effect_id = ?2 AND status = 'Executing'")
        .bind(to_i64(input.workflow_id.0, "workflow_id")?)
        .bind(to_i64(input.effect_id.0, "effect_id")?)
        .execute(&mut *tx.tx)
        .await?;
    Ok(AuthorityOutcome::Authorized)
}

fn parse_attempt_status_local(raw: &str) -> DbResult<AttemptStatus> {
    match raw {
        "Begun" => Ok(AttemptStatus::Begun),
        "ObservationRecorded" => Ok(AttemptStatus::ObservationRecorded),
        "ReceiptAccepted" => Ok(AttemptStatus::ReceiptAccepted),
        "AuthorityLost" => Ok(AttemptStatus::AuthorityLost),
        other => Err(DbError::Serialization(format!(
            "unknown attempt status {other}"
        ))),
    }
}

fn local_codec(codec: &phoenix_workflow::CodecRef) -> LocalCodec {
    LocalCodec {
        family: codec.family.to_string(),
        version: codec.version,
    }
}

async fn load_by_scoped_key(
    _pool: &sqlx::SqlitePool,
    tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
    conversation: &ConversationAuthority,
    client_key: &ClientTurnKey,
) -> DbResult<Option<DurableTurn>> {
    let row = sqlx::query(
        "SELECT * FROM durable_turns WHERE conversation_id = ?1 AND client_turn_key = ?2",
    )
    .bind(&conversation.0)
    .bind(client_key.as_str())
    .fetch_optional(&mut **tx)
    .await?;
    match row {
        Some(row) => Ok(Some(row_to_turn_tx(tx, row).await?)),
        None => Ok(None),
    }
}

async fn load_by_scoped_key_pool(
    pool: &sqlx::SqlitePool,
    conversation: &ConversationAuthority,
    client_key: &ClientTurnKey,
) -> DbResult<Option<DurableTurn>> {
    let row = sqlx::query(
        "SELECT * FROM durable_turns WHERE conversation_id = ?1 AND client_turn_key = ?2",
    )
    .bind(&conversation.0)
    .bind(client_key.as_str())
    .fetch_optional(pool)
    .await?;
    match row {
        Some(row) => Ok(Some(row_to_turn_pool(pool, row).await?)),
        None => Ok(None),
    }
}

#[allow(clippy::needless_pass_by_value)]
fn row_to_turn_stub(
    row: sqlx::sqlite::SqliteRow,
) -> DbResult<(
    TurnAuthorityId,
    ConversationAuthority,
    ClientTurnKey,
    u64,
    TurnLifecycle,
    Materialization,
)> {
    let disposition = match row.get::<String, _>("disposition").as_str() {
        "Runtime" => AcceptedDisposition::Runtime,
        "Steering" => AcceptedDisposition::Steering,
        other => {
            return Err(DbError::Serialization(format!(
                "unknown disposition {other}"
            )));
        }
    };
    let terminal_kind = row.get::<Option<String>, _>("terminal_kind");
    let terminal_reason = row.get::<Option<String>, _>("terminal_reason");
    let owns_conversation = row.get::<bool, _>("owns_conversation");
    let lifecycle = match terminal_kind.as_deref() {
        None => {
            if terminal_reason.is_some() {
                return Err(DbError::Serialization(
                    "non-terminal turn has terminal reason".to_string(),
                ));
            }
            TurnLifecycle::Accepted { disposition }
        }
        Some("Completed") => {
            if terminal_reason.is_some() {
                return Err(DbError::Serialization(
                    "completed turn must not have terminal reason".to_string(),
                ));
            }
            TurnLifecycle::Terminal {
                terminal: TurnTerminal::Completed,
                disposition,
            }
        }
        Some("Cancelled") => {
            if terminal_reason.is_some() {
                return Err(DbError::Serialization(
                    "cancelled turn must not have terminal reason".to_string(),
                ));
            }
            TurnLifecycle::Terminal {
                terminal: cancelled_from_sql(
                    row.get::<Option<String>, _>("cancellation_source")
                        .as_deref(),
                ),
                disposition,
            }
        }
        Some("Failed") => TurnLifecycle::Terminal {
            terminal: TurnTerminal::Failed {
                reason: terminal_reason.ok_or_else(|| {
                    DbError::Serialization("failed turn missing reason".to_string())
                })?,
            },
            disposition,
        },
        Some(other) => {
            return Err(DbError::Serialization(format!(
                "unknown terminal kind {other}"
            )));
        }
    };
    let expected_owns_conversation = matches!(
        lifecycle,
        TurnLifecycle::Accepted {
            disposition: AcceptedDisposition::Runtime
        }
    );
    if owns_conversation != expected_owns_conversation {
        return Err(DbError::Serialization(
            "owns_conversation disagrees with turn lifecycle".to_string(),
        ));
    }
    Ok((
        TurnAuthorityId(to_u64(row.get("turn_id"), "turn_id")?),
        ConversationAuthority(row.get("conversation_id")),
        ClientTurnKey::try_from(row.get::<String, _>("client_turn_key"))
            .map_err(|e| DbError::Serialization(e.to_string()))?,
        to_u64(row.get("generation"), "generation")?,
        lifecycle,
        row.get::<Option<String>, _>("canonical_message_id").map_or(
            Materialization::Unmaterialized,
            |message_id| Materialization::Materialized {
                message_id: CanonicalMessageId(message_id),
            },
        ),
    ))
}

async fn row_to_turn_tx(
    tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
    row: sqlx::sqlite::SqliteRow,
) -> DbResult<DurableTurn> {
    let fingerprint: String = row.get("prepared_fingerprint");
    let (id, conversation, client_key, generation, lifecycle, materialization) =
        row_to_turn_stub(row)?;
    let prepared = load_prepared_payload_tx(tx, id).await?;
    Ok(DurableTurn {
        id,
        conversation: conversation.clone(),
        client_key,
        prepared: rehydrate_prepared_from_parts(fingerprint, &conversation, &prepared)?,
        generation,
        lifecycle,
        materialization,
    })
}

async fn row_to_turn_pool(
    pool: &sqlx::SqlitePool,
    row: sqlx::sqlite::SqliteRow,
) -> DbResult<DurableTurn> {
    let (id, conversation, client_key, generation, lifecycle, materialization) =
        row_to_turn_stub(row)?;
    let fingerprint_row =
        sqlx::query("SELECT prepared_fingerprint FROM durable_turns WHERE turn_id = ?1")
            .bind(to_i64(id.0, "turn_id")?)
            .fetch_one(pool)
            .await?;
    let prepared = load_prepared_payload_pool(pool, id).await?;
    Ok(DurableTurn {
        id,
        conversation: conversation.clone(),
        client_key,
        prepared: rehydrate_prepared_from_parts(
            fingerprint_row.get("prepared_fingerprint"),
            &conversation,
            &prepared,
        )?,
        generation,
        lifecycle,
        materialization,
    })
}

fn disposition_sql(disposition: AcceptedDisposition) -> &'static str {
    match disposition {
        AcceptedDisposition::Runtime => "Runtime",
        AcceptedDisposition::Steering => "Steering",
    }
}

fn terminal_sql(terminal: &TurnTerminal) -> (&'static str, Option<&str>) {
    match terminal {
        TurnTerminal::Completed => ("Completed", None),
        TurnTerminal::Cancelled | TurnTerminal::CancelledWithSource { .. } => ("Cancelled", None),
        TurnTerminal::Failed { reason } => ("Failed", Some(reason.as_str())),
    }
}

fn workflow_status_for_terminal(terminal: &TurnTerminal) -> WorkflowStatus {
    match terminal {
        TurnTerminal::Completed => WorkflowStatus::Completed,
        TurnTerminal::Cancelled | TurnTerminal::CancelledWithSource { .. } => {
            WorkflowStatus::Cancelled
        }
        TurnTerminal::Failed { .. } => WorkflowStatus::Failed,
    }
}

fn terminal_event_kind(terminal: &TurnTerminal) -> direct_turn_profile::DirectTurnTerminalKind {
    match terminal {
        TurnTerminal::Completed => direct_turn_profile::DirectTurnTerminalKind::Completed,
        TurnTerminal::Cancelled | TurnTerminal::CancelledWithSource { .. } => {
            direct_turn_profile::DirectTurnTerminalKind::Cancelled
        }
        TurnTerminal::Failed { reason } => direct_turn_profile::DirectTurnTerminalKind::Failed {
            reason: reason.clone(),
        },
    }
}

async fn mark_active_attempts_authority_lost_tx(
    tx: &mut super::WorkflowTx<'_>,
    workflow_id: WorkflowId,
) -> DbResult<()> {
    sqlx::query(
        "UPDATE workflow_attempts
         SET status = 'AuthorityLost'
         WHERE workflow_id = ?1 AND status IN ('Begun', 'ObservationRecorded')",
    )
    .bind(to_i64(workflow_id.0, "workflow_id")?)
    .execute(&mut *tx.tx)
    .await?;
    Ok(())
}

async fn delete_reclaimable_leases_tx(
    tx: &mut super::WorkflowTx<'_>,
    workflow_id: WorkflowId,
) -> DbResult<()> {
    sqlx::query("DELETE FROM workflow_reclaimable_leases WHERE workflow_id = ?1")
        .bind(to_i64(workflow_id.0, "workflow_id")?)
        .execute(&mut *tx.tx)
        .await?;
    Ok(())
}

fn to_i64(value: u64, field: &str) -> DbResult<i64> {
    i64::try_from(value).map_err(|_| DbError::Serialization(format!("{field} exceeds i64")))
}

fn to_u64(value: i64, field: &str) -> DbResult<u64> {
    u64::try_from(value).map_err(|_| DbError::Serialization(format!("negative {field}")))
}

async fn finish_workflow_transaction_at_cut(
    tx: super::WorkflowTx<'_>,
    cut: TransactionCut,
) -> DbResult<()> {
    if cut == TransactionCut::BeforeCommit {
        tx.rollback().await?;
        return Err(injected_cut(cut));
    }
    tx.commit().await?;
    if cut == TransactionCut::AfterCommit {
        return Err(injected_cut(cut));
    }
    Ok(())
}

fn injected_cut(cut: TransactionCut) -> DbError {
    DbError::Serialization(format!("injected transaction cut: {cut:?}"))
}

#[allow(clippy::needless_pass_by_value)]
fn conflict(conflict: TurnConflict) -> DbError {
    DbError::DirectTurnConflict(conflict)
}

#[allow(clippy::wildcard_enum_match_arm)]
fn map_constraint(error: sqlx::Error) -> DbError {
    match error {
        sqlx::Error::Database(database) if database.is_unique_violation() => {
            DbError::DirectTurnConflict(TurnConflict::PreparedSemanticsChanged {
                authoritative_fingerprint: "sqlite constraint".to_string(),
            })
        }
        other => DbError::Sqlx(other),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::migrations::run_pending_migrations;
    use crate::sqlite_telemetry::test_support::EventCapture;
    use crate::Database;
    use crate::LocalAttemptAuthority;
    use sqlx::sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions};
    use std::str::FromStr;
    use tracing_subscriber::prelude::*;

    async fn repo() -> WorkflowRepository {
        let db = Database::open_in_memory().await.unwrap();
        db.create_conversation("conv-a", "A", "/tmp", true, None, None)
            .await
            .unwrap();
        db.create_conversation("conv-b", "B", "/tmp", true, None, None)
            .await
            .unwrap();
        db.create_conversation("conv-c", "C", "/tmp", true, None, None)
            .await
            .unwrap();
        db.create_conversation("conv-d", "D", "/tmp", true, None, None)
            .await
            .unwrap();
        db.create_conversation("conv-replay", "Replay", "/tmp", true, None, None)
            .await
            .unwrap();
        db.create_conversation("conv-a-scope", "A scope", "/tmp", true, None, None)
            .await
            .unwrap();
        db.create_conversation("conv-b-scope", "B scope", "/tmp", true, None, None)
            .await
            .unwrap();
        WorkflowRepository::new(db.pool().clone())
    }

    async fn setup_repo_schema(pool: &sqlx::SqlitePool) {
        sqlx::query("CREATE TABLE conversations (id TEXT PRIMARY KEY, slug TEXT, title TEXT NOT NULL DEFAULT '', conv_mode TEXT NOT NULL DEFAULT '{\"mode\":\"Explore\"}', state TEXT NOT NULL DEFAULT '{\"type\":\"idle\"}', cwd TEXT NOT NULL DEFAULT '/tmp', parent_conversation_id TEXT, project_id TEXT, user_initiated BOOLEAN NOT NULL DEFAULT 1, archived BOOLEAN NOT NULL DEFAULT 0, model TEXT, steering_queue TEXT NOT NULL DEFAULT '[]', state_updated_at TEXT NOT NULL DEFAULT '2025-01-01', desired_base_branch TEXT, created_at TEXT NOT NULL DEFAULT '2025-01-01', updated_at TEXT NOT NULL DEFAULT '2025-01-01')").execute(pool).await.unwrap();
        sqlx::query("CREATE TABLE projects (id TEXT PRIMARY KEY, canonical_path TEXT UNIQUE NOT NULL, main_ref TEXT NOT NULL DEFAULT 'main', created_at TEXT NOT NULL DEFAULT '2025-01-01')").execute(pool).await.unwrap();
        sqlx::query("CREATE TABLE messages (message_id TEXT PRIMARY KEY, conversation_id TEXT NOT NULL, sequence_id INTEGER NOT NULL DEFAULT 1, message_type TEXT NOT NULL, content TEXT NOT NULL, display_data TEXT, usage_data TEXT, created_at TEXT NOT NULL DEFAULT '2025-01-01')").execute(pool).await.unwrap();
        run_pending_migrations(pool).await.unwrap();
        seed_repo_conversations(pool).await;
    }

    async fn seed_repo_conversations(pool: &sqlx::SqlitePool) {
        let db = crate::Database::from_pool_for_tests(pool.clone(), String::new());
        for (conversation_id, title) in [
            ("conv-a", "A"),
            ("conv-b", "B"),
            ("conv-c", "C"),
            ("conv-d", "D"),
            ("conv-replay", "Replay"),
            ("conv-a-scope", "A scope"),
            ("conv-b-scope", "B scope"),
        ] {
            db.create_conversation(conversation_id, title, "/tmp", true, None, None)
                .await
                .unwrap();
        }
    }

    #[tokio::test]
    async fn deferred_settlement_snapshot_fails_at_first_write_after_competing_commit() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("busy-snapshot.db");
        let options = SqliteConnectOptions::from_str(&format!("sqlite://{}", path.display()))
            .unwrap()
            .create_if_missing(true)
            .journal_mode(SqliteJournalMode::Wal)
            .busy_timeout(std::time::Duration::from_secs(1));
        let mut settlement = sqlx::SqliteConnection::connect_with(&options)
            .await
            .unwrap();
        let mut competitor = sqlx::SqliteConnection::connect_with(&options)
            .await
            .unwrap();
        sqlx::query(
            "CREATE TABLE workflow_heads (id INTEGER PRIMARY KEY, version INTEGER NOT NULL)",
        )
        .execute(&mut settlement)
        .await
        .unwrap();
        sqlx::query("INSERT INTO workflow_heads (id, version) VALUES (1, 0)")
            .execute(&mut settlement)
            .await
            .unwrap();

        let mut stale_settlement = sqlx::Connection::begin(&mut settlement).await.unwrap();
        let version: i64 = sqlx::query_scalar("SELECT version FROM workflow_heads WHERE id = 1")
            .fetch_one(&mut *stale_settlement)
            .await
            .unwrap();
        assert_eq!(version, 0);
        sqlx::query("UPDATE workflow_heads SET version = version + 1 WHERE id = 1")
            .execute(&mut competitor)
            .await
            .unwrap();

        let error = sqlx::query(
            "UPDATE workflow_heads SET version = version + 1 WHERE id = 1 AND version = 0",
        )
        .execute(&mut *stale_settlement)
        .await
        .unwrap_err();
        let database_error = error.as_database_error().unwrap();
        assert_eq!(database_error.code().as_deref(), Some("517"));
    }

    #[tokio::test]
    async fn terminal_evidence_probe_classifies_absent_established_and_incomplete() {
        let repo = repo().await;
        let (turn_id, _) = created_turn(&repo, "terminal-evidence-probe", 71).await;
        let expected = DirectTurnTerminalObligationInput {
            turn_id,
            expected_generation: 0,
            terminal: TurnTerminal::Completed,
            projection: PersistedConversationProjection {
                state: ConvState::Idle,
                state_updated_at: phoenix_time::utc_now(),
            },
            response_message_id: Some("response-terminal-evidence".to_string()),
        };
        assert_eq!(
            repo.probe_terminal_evidence("conv-a", "response-terminal-evidence", &expected)
                .await
                .unwrap(),
            TerminalEvidenceProbe::KnownNotCommitted
        );

        let mut tx = repo.pool.begin().await.unwrap();
        WorkflowRepository::persist_terminal_obligation_tx(&mut tx, &expected)
            .await
            .unwrap();
        tx.commit().await.unwrap();
        assert_eq!(
            repo.probe_terminal_evidence("conv-a", "response-terminal-evidence", &expected)
                .await
                .unwrap(),
            TerminalEvidenceProbe::Incomplete
        );

        sqlx::query(
            "INSERT INTO messages
             (message_id, conversation_id, sequence_id, message_type, content, created_at)
             VALUES (?1, 'conv-a', 9001, 'agent', '[]', '2025-01-01')",
        )
        .bind("response-terminal-evidence")
        .execute(&repo.pool)
        .await
        .unwrap();
        assert_eq!(
            repo.probe_terminal_evidence("conv-a", "response-terminal-evidence", &expected)
                .await
                .unwrap(),
            TerminalEvidenceProbe::Established {
                transcript_generation: None
            }
        );
    }

    #[tokio::test]
    async fn terminal_evidence_probe_classifies_exact_hard_delete_as_retired() {
        let repo = repo().await;
        let (turn_id, _) = created_turn(&repo, "terminal-evidence-retired", 73).await;
        let expected = DirectTurnTerminalObligationInput {
            turn_id,
            expected_generation: 0,
            terminal: TurnTerminal::Cancelled,
            projection: PersistedConversationProjection {
                state: ConvState::Idle,
                state_updated_at: phoenix_time::utc_now(),
            },
            response_message_id: Some("response-terminal-retired".to_string()),
        };
        sqlx::query(
            "INSERT INTO direct_turn_retirements (turn_id, conversation_id)
             VALUES (?1, 'conv-a')",
        )
        .bind(i64::try_from(turn_id.0).unwrap())
        .execute(&repo.pool)
        .await
        .unwrap();
        sqlx::query("DELETE FROM conversations WHERE id = 'conv-a'")
            .execute(&repo.pool)
            .await
            .unwrap();

        assert_eq!(
            repo.probe_terminal_evidence("conv-a", "response-terminal-retired", &expected)
                .await
                .unwrap(),
            TerminalEvidenceProbe::Retired
        );

        let unrelated = DirectTurnTerminalObligationInput {
            turn_id: TurnAuthorityId(turn_id.0 + 999),
            ..expected
        };
        assert!(repo
            .probe_terminal_evidence("conv-a", "response-terminal-retired", &unrelated)
            .await
            .is_err());
    }

    #[tokio::test]
    async fn terminal_obligation_replay_cannot_mutate_first_payload() {
        let repo = repo().await;
        let (turn_id, _) = created_turn(&repo, "obligation-immutable", 75).await;
        let original = DirectTurnTerminalObligationInput {
            turn_id,
            expected_generation: 0,
            terminal: TurnTerminal::Failed {
                reason: "first".to_string(),
            },
            projection: PersistedConversationProjection {
                state: ConvState::Idle,
                state_updated_at: DateTime::<Utc>::from_timestamp_micros(1).unwrap(),
            },
            response_message_id: Some("first-response".to_string()),
        };
        repo.persist_terminal_obligation(&original).await.unwrap();
        repo.persist_terminal_obligation(&original).await.unwrap();
        let mut different_timestamp = original.clone();
        different_timestamp.projection.state_updated_at += chrono::Duration::microseconds(1);
        assert!(repo
            .persist_terminal_obligation(&different_timestamp)
            .await
            .is_err());
        let differing = DirectTurnTerminalObligationInput {
            terminal: TurnTerminal::Failed {
                reason: "second".to_string(),
            },
            projection: PersistedConversationProjection {
                state: ConvState::Idle,
                state_updated_at: DateTime::<Utc>::from_timestamp_micros(2).unwrap(),
            },
            response_message_id: Some("second-response".to_string()),
            ..original.clone()
        };
        assert!(repo.persist_terminal_obligation(&differing).await.is_err());
        let row = sqlx::query(
            "SELECT turn_id, expected_generation, terminal_kind, terminal_reason, cancellation_source,
                    target_state, target_state_updated_at_us, response_message_id
             FROM direct_turn_terminal_obligations WHERE turn_id = ?1",
        )
        .bind(i64::try_from(turn_id.0).unwrap())
        .fetch_one(&repo.pool)
        .await
        .unwrap();
        let stored = parse_terminal_obligation_row(&row).unwrap();
        assert_eq!(stored.terminal, original.terminal);
        assert!(projections_match(&stored.projection, &original.projection));
        assert_eq!(stored.response_message_id, original.response_message_id);
    }

    #[tokio::test]
    async fn negative_terminal_obligation_timestamp_is_rejected() {
        let repo = repo().await;
        let (turn_id, _) = created_turn(&repo, "negative-terminal-time", 74).await;
        let input = DirectTurnTerminalObligationInput {
            turn_id,
            expected_generation: 0,
            terminal: TurnTerminal::Completed,
            projection: PersistedConversationProjection {
                state: ConvState::Idle,
                state_updated_at: DateTime::<Utc>::from_timestamp_micros(-1).unwrap(),
            },
            response_message_id: None,
        };
        let error = repo.persist_terminal_obligation(&input).await.unwrap_err();
        assert!(error.to_string().contains("must be nonnegative"));
        let count: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM direct_turn_terminal_obligations WHERE turn_id = ?1",
        )
        .bind(i64::try_from(turn_id.0).unwrap())
        .fetch_one(&repo.pool)
        .await
        .unwrap();
        assert_eq!(count, 0);
    }

    #[tokio::test]
    async fn terminal_evidence_probe_recognizes_concurrently_settled_exact_turn() {
        let repo = repo().await;
        let (turn_id, _) = created_turn(&repo, "terminal-evidence-settled", 72).await;
        let expected = DirectTurnTerminalObligationInput {
            turn_id,
            expected_generation: 0,
            terminal: TurnTerminal::Cancelled,
            projection: PersistedConversationProjection {
                state: ConvState::Idle,
                state_updated_at: phoenix_time::utc_now(),
            },
            response_message_id: Some("response-terminal-settled".to_string()),
        };
        let mut tx = repo.pool.begin().await.unwrap();
        sqlx::query(
            "INSERT INTO messages
             (message_id, conversation_id, sequence_id, message_type, content, created_at)
             VALUES (?1, 'conv-a', 9002, 'agent', '[]', '2025-01-01')",
        )
        .bind("response-terminal-settled")
        .execute(&mut *tx)
        .await
        .unwrap();
        WorkflowRepository::persist_terminal_obligation_tx(&mut tx, &expected)
            .await
            .unwrap();
        tx.commit().await.unwrap();
        repo.terminalize_authoritative_turn(&TerminalizeAuthoritativeTurnInput {
            command: TurnCommand::Cancel {
                turn_id,
                expected_generation: 0,
            },
            projection: Some(expected.projection.clone()),
            provider_replay_settlement:
                phoenix_core::domain::provider_replay::ProviderReplaySettlement::Preserve,
        })
        .await
        .unwrap();

        assert_eq!(
            repo.probe_terminal_evidence("conv-a", "response-terminal-settled", &expected)
                .await
                .unwrap(),
            TerminalEvidenceProbe::Established {
                transcript_generation: None
            }
        );
    }

    #[tokio::test]
    async fn coordinator_language_refuses_accepted_undispatched_turn() {
        use phoenix_core::llm_language::LlmLanguage;
        let db = Database::open_in_memory().await.unwrap();
        let coordinator = db
            .get_or_create_coordinator(None, LlmLanguage::Adhd)
            .await
            .unwrap();
        let repo = db.workflow_repository();
        let accepted = repo
            .accept_authoritative_turn(&input(&coordinator.id, "pending-language", 1))
            .await
            .established()
            .unwrap()
            .unwrap();
        let TurnOutcome::Created { turn_id, .. } = accepted.outcome else {
            panic!("expected accepted turn")
        };
        assert_eq!(
            db.get_conversation(&coordinator.id).await.unwrap().state,
            ConvState::Idle
        );
        assert!(!db
            .set_idle_coordinator_language(&coordinator.id, LlmLanguage::Caveman)
            .await
            .unwrap());
        assert_eq!(
            db.get_conversation(&coordinator.id)
                .await
                .unwrap()
                .llm_language,
            LlmLanguage::Adhd
        );
        repo.terminalize_authoritative_turn(&TerminalizeAuthoritativeTurnInput {
            command: TurnCommand::Cancel {
                turn_id,
                expected_generation: 0,
            },
            projection: None,
            provider_replay_settlement:
                phoenix_core::domain::provider_replay::ProviderReplaySettlement::Preserve,
        })
        .await
        .unwrap();
        assert!(db
            .set_idle_coordinator_language(&coordinator.id, LlmLanguage::Caveman)
            .await
            .unwrap());
    }

    #[tokio::test]
    async fn immediate_settlement_transaction_prevents_snapshot_invalidation() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("immediate-settlement.db");
        let options = SqliteConnectOptions::from_str(&format!("sqlite://{}", path.display()))
            .unwrap()
            .create_if_missing(true)
            .journal_mode(SqliteJournalMode::Wal)
            .busy_timeout(std::time::Duration::ZERO);
        let mut settlement = sqlx::SqliteConnection::connect_with(&options)
            .await
            .unwrap();
        let mut competitor = sqlx::SqliteConnection::connect_with(&options)
            .await
            .unwrap();
        sqlx::query(
            "CREATE TABLE workflow_heads (id INTEGER PRIMARY KEY, version INTEGER NOT NULL)",
        )
        .execute(&mut settlement)
        .await
        .unwrap();
        sqlx::query("INSERT INTO workflow_heads (id, version) VALUES (1, 0)")
            .execute(&mut settlement)
            .await
            .unwrap();

        let mut reserved_settlement = settlement.begin_with("BEGIN IMMEDIATE").await.unwrap();
        let version: i64 = sqlx::query_scalar("SELECT version FROM workflow_heads WHERE id = 1")
            .fetch_one(&mut *reserved_settlement)
            .await
            .unwrap();
        assert_eq!(version, 0);
        let competitor_error =
            sqlx::query("UPDATE workflow_heads SET version = version + 1 WHERE id = 1")
                .execute(&mut competitor)
                .await
                .unwrap_err();
        assert_eq!(
            competitor_error
                .as_database_error()
                .unwrap()
                .code()
                .as_deref(),
            Some("5")
        );
        sqlx::query("UPDATE workflow_heads SET version = version + 1 WHERE id = 1")
            .execute(&mut *reserved_settlement)
            .await
            .unwrap();
        reserved_settlement.commit().await.unwrap();
    }

    async fn open_workflow_repo_pair() -> (tempfile::TempDir, WorkflowRepository, WorkflowRepository)
    {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("direct-turn.db");
        let seeded = crate::in_memory_template::seed_migrated_file_for_test(&path)
            .await
            .unwrap();
        let url = format!("sqlite://{}", path.display());
        let open = || async {
            let opts = SqliteConnectOptions::from_str(&url)
                .unwrap()
                .create_if_missing(true)
                .journal_mode(SqliteJournalMode::Wal)
                .busy_timeout(std::time::Duration::from_secs(5));
            let pool = SqlitePoolOptions::new()
                .max_connections(1)
                .connect_with(opts)
                .await
                .unwrap();
            sqlx::query("PRAGMA foreign_keys = ON")
                .execute(&pool)
                .await
                .unwrap();
            if seeded {
                if sqlx::query_scalar::<_, i64>(
                    "SELECT COUNT(*) FROM conversations WHERE id = 'conv-a'",
                )
                .fetch_one(&pool)
                .await
                .unwrap()
                    == 0
                {
                    seed_repo_conversations(&pool).await;
                }
            } else if sqlx::query_scalar::<_, i64>(
                "SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name='conversations'",
            )
            .fetch_one(&pool)
            .await
            .unwrap()
                == 0
            {
                setup_repo_schema(&pool).await;
            }
            WorkflowRepository::new(pool)
        };
        (dir, open().await, open().await)
    }

    fn input(conversation: &str, key: &str, seed: u8) -> AcceptAuthoritativeTurn {
        input_with_disposition(conversation, key, seed, AcceptedDisposition::Runtime)
    }

    fn input_with_disposition(
        conversation: &str,
        key: &str,
        seed: u8,
        disposition: AcceptedDisposition,
    ) -> AcceptAuthoritativeTurn {
        let conversation = ConversationAuthority(conversation.to_string());
        AcceptAuthoritativeTurn {
            client_key: ClientTurnKey::new(key).unwrap(),
            prepared: prepared_turn(&conversation, &format!("message-{}-{key}", conversation.0)),
            disposition,
            accepted_at: phoenix_workflow::Timestamp(u64::from(seed)),
        }
    }

    async fn created_turn(
        repo: &WorkflowRepository,
        key: &str,
        seed: u8,
    ) -> (TurnAuthorityId, WorkflowId) {
        let created = repo
            .accept_authoritative_turn(&input("conv-a", key, seed))
            .await
            .established()
            .expect("acceptance durability is established")
            .unwrap();
        let TurnOutcome::Created { turn_id, .. } = created.outcome else {
            panic!("expected created turn")
        };
        let workflow_id = repo.workflow_id_for_turn(turn_id).await.unwrap().unwrap();
        (turn_id, workflow_id)
    }

    async fn workflow_status_version_generation_transition_count(
        repo: &WorkflowRepository,
        workflow_id: WorkflowId,
    ) -> (String, i64, i64, i64) {
        sqlx::query_as(
            "SELECT w.status, w.version, w.generation, COUNT(t.transition_id)
             FROM workflows w
             LEFT JOIN workflow_transitions t ON t.workflow_id = w.workflow_id
             WHERE w.workflow_id = ?1
             GROUP BY w.workflow_id",
        )
        .bind(i64::try_from(workflow_id.0).unwrap())
        .fetch_one(&repo.pool)
        .await
        .unwrap()
    }

    fn claim_input(
        workflow_id: WorkflowId,
        turn_id: TurnAuthorityId,
        now: u64,
    ) -> ClaimAuthoritativeTurnInput {
        ClaimAuthoritativeTurnInput {
            turn_id,
            workflow_id,
            process_incarnation: ProcessIncarnation(now),
            now: Timestamp(now),
            lease_until: LeaseExpiry(now + 10),
        }
    }

    fn prepared_payload(message_id: &str) -> PreparedDirectTurnPayload {
        PreparedDirectTurnPayload::from_parts(
            phoenix_core::domain::sm_event::SubmittedDirectTurnIdentity {
                origin: phoenix_core::domain::db_schema::InputOrigin::UnknownHistorical,
                text: format!("text-{message_id}"),
                images: Vec::new(),
                files: Vec::new(),
                message_id: message_id.to_string(),
                user_agent: Some("agent/test".to_string()),
                skill_invocation: None,
                expansion_policy: phoenix_core::domain::sm_event::SubmittedDirectTurnExpansionPolicy::ExpandReferences,
            },
            phoenix_core::domain::sm_event::PreparedDirectTurnDelivery {
                text: format!("text-{message_id}"),
                llm_text: None,
                images: Vec::new(),
                files: Vec::new(),
                user_agent: Some("agent/test".to_string()),
                skill_invocation: None,
            },
        )
    }

    fn prepared_payload_with_attachments(message_id: &str) -> PreparedDirectTurnPayload {
        PreparedDirectTurnPayload::from_parts(
            phoenix_core::domain::sm_event::SubmittedDirectTurnIdentity {
                origin: phoenix_core::domain::db_schema::InputOrigin::UnknownHistorical,
                text: format!("submitted-{message_id}"),
                images: vec![ImageData {
                    data: "SUBMITTED_IMAGE".to_string(),
                    media_type: "image/png".to_string(),
                }],
                files: vec![SubmittedDirectTurnFileAttachment {
                    original_name: "submitted.txt".to_string(),
                    media_type: "text/plain".to_string(),
                    size_bytes: 3,
                    stored_path: "/tmp/submitted.txt".to_string(),
                }],
                message_id: message_id.to_string(),
                user_agent: Some("agent/test".to_string()),
                skill_invocation: None,
                expansion_policy: phoenix_core::domain::sm_event::SubmittedDirectTurnExpansionPolicy::ExpandReferences,
            },
            phoenix_core::domain::sm_event::PreparedDirectTurnDelivery {
                text: format!("delivery-{message_id}"),
                llm_text: Some(format!("expanded-{message_id}")),
                images: vec![ImageData {
                    data: "DELIVERY_IMAGE".to_string(),
                    media_type: "image/jpeg".to_string(),
                }],
                files: vec![FileAttachment {
                    original_name: "delivery.txt".to_string(),
                    media_type: "text/plain".to_string(),
                    size_bytes: 5,
                    stored_path: "/tmp/delivery.txt".to_string(),
                }],
                user_agent: Some("agent/test".to_string()),
                skill_invocation: None,
            },
        )
    }

    fn prepared_turn(target: &ConversationAuthority, message_id: &str) -> PreparedTurn {
        PreparedTurn::from_exact_payload(
            target,
            prepared_payload(message_id).to_exact_bytes().unwrap(),
        )
    }

    fn canonical_message_id(conversation: &str, submitted_message_id: &str) -> String {
        format!("{conversation}:{submitted_message_id}")
    }

    fn materialize_input(
        turn_id: TurnAuthorityId,
        authority: LocalAttemptAuthority,
        _receipt_id: u64,
        _delivery_id: u64,
        message_id: &str,
        now: u64,
    ) -> MaterializeAuthoritativeTurnInput {
        MaterializeAuthoritativeTurnInput {
            turn_id,
            authority,
            prepared: prepared_payload(message_id),
            sequence_id: i64::try_from(now).unwrap(),
            created_at: Timestamp(now),
            accepted_state: ConvState::LlmRequesting { attempt: 1 },
            state_updated_at: timestamp_to_datetime(Timestamp(now)),
            now: Timestamp(now),
        }
    }

    fn preflight_input(
        turn_id: TurnAuthorityId,
        authority: LocalAttemptAuthority,
        message_id: &str,
        now: u64,
    ) -> PreflightDirectTurnMaterializationInput {
        PreflightDirectTurnMaterializationInput {
            turn_id,
            authority,
            prepared: prepared_payload(message_id),
            now: Timestamp(now),
        }
    }

    #[tokio::test]
    async fn accept_classifies_acknowledged_validation_and_lost_commit_ack() {
        let repo = repo().await;
        let accepted_input = input("conv-a", "classified", 1);
        let first = repo
            .accept_authoritative_turn(&accepted_input)
            .await
            .established()
            .expect("acceptance durability is established")
            .unwrap();
        let TurnOutcome::Created { turn_id, .. } = first.outcome else {
            panic!("expected created turn");
        };

        let replay = repo
            .accept_authoritative_turn(&accepted_input)
            .await
            .established()
            .expect("acceptance durability is established")
            .unwrap();
        assert!(matches!(
            replay.outcome,
            TurnOutcome::ExactReplay { turn_id: replay_id, .. } if replay_id == turn_id
        ));

        let invalid_retry =
            input_with_disposition("conv-a", "classified", 2, AcceptedDisposition::Steering);
        assert!(matches!(
            repo.accept_authoritative_turn(&invalid_retry).await,
            crate::workflow::LocalAuthorityResult::DurableFactEstablished(Err(_))
        ));
        let still_one_winner = repo
            .accept_authoritative_turn(&accepted_input)
            .await
            .established()
            .expect("acceptance durability is established")
            .unwrap();
        assert!(matches!(
            still_one_winner.outcome,
            TurnOutcome::ExactReplay { turn_id: replay_id, .. } if replay_id == turn_id
        ));

        let lost_ack_input = input("conv-b", "lost-ack", 3);
        assert!(matches!(
            repo.accept_authoritative_turn_at_cut(&lost_ack_input, TransactionCut::AfterCommit)
                .await,
            crate::workflow::LocalAuthorityResult::DurableFactUnclassified
        ));
        let recovered = repo
            .accept_authoritative_turn(&lost_ack_input)
            .await
            .established()
            .expect("acceptance durability is established")
            .unwrap();
        let TurnOutcome::ExactReplay {
            turn_id: committed_id,
            ..
        } = recovered.outcome
        else {
            panic!("lost commit acknowledgement must replay the committed winner");
        };
        let count: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM durable_turns WHERE conversation_id = ?1 AND client_turn_key = ?2",
        )
        .bind("conv-b")
        .bind("lost-ack")
        .fetch_one(&repo.pool)
        .await
        .unwrap();
        assert_eq!(count, 1);
        assert_ne!(committed_id, turn_id);
    }

    #[tokio::test]
    async fn federated_direct_turn_serializes_revocation_with_admission_but_replays_prior_turn() {
        use phoenix_core::domain::instance_identity::{FederationCredentialVerifier, InstanceId};
        let repo = repo().await;
        let caller = InstanceId::new();
        let verifier = FederationCredentialVerifier::from_bearer(b"direct-token");
        let authority = crate::FederationSendAuthority::new(caller, verifier.clone());
        sqlx::query("INSERT INTO federation_enrollments (id, caller_instance_id, caller_display_name, credential_verifier, created_at_us) VALUES (?1, ?2, 'peer', ?3, 1)")
            .bind(uuid::Uuid::new_v4().to_string())
            .bind(caller.to_string())
            .bind(verifier.to_string())
            .execute(&repo.pool).await.unwrap();
        let first = input("conv-a", "admitted", 1);
        assert!(matches!(
            repo.accept_federated_authoritative_turn(&first, &authority)
                .await
                .established()
                .expect("transaction result should be classified")
                .unwrap()
                .outcome,
            TurnOutcome::Created { .. }
        ));
        let mut revocation = repo.pool.begin_with("BEGIN IMMEDIATE").await.unwrap();
        sqlx::query(
            "UPDATE federation_enrollments SET revoked_at_us = 2 WHERE caller_instance_id = ?1",
        )
        .bind(caller.to_string())
        .execute(&mut *revocation)
        .await
        .unwrap();
        revocation.commit().await.unwrap();
        let rejected = input("conv-b", "denied", 2);
        assert!(matches!(
            repo.accept_federated_authoritative_turn(&rejected, &authority)
                .await
                .established(),
            Some(Err(DbError::FederationSendAuthorityInactive))
        ));
        assert!(repo
            .list_discoverable_accepted_turns(&ConversationAuthority("conv-b".into()))
            .await
            .unwrap()
            .is_empty());
        assert!(matches!(
            repo.accept_federated_authoritative_turn(&first, &authority)
                .await
                .established()
                .expect("transaction result should be classified")
                .unwrap()
                .outcome,
            TurnOutcome::ExactReplay { .. }
        ));
    }

    #[tokio::test]
    async fn accept_refines_before_and_after_commit_crash_cuts() {
        let before_repo = repo().await;
        let before_input = input("conv-a", "before", 1);
        assert!(matches!(
            before_repo
                .accept_authoritative_turn_at_cut(&before_input, TransactionCut::BeforeCommit)
                .await,
            crate::workflow::LocalAuthorityResult::DurableFactEstablished(Err(_))
        ));
        assert!(matches!(
            before_repo
                .accept_authoritative_turn(&before_input)
                .await
                .established()
                .expect("acceptance durability is established")
                .unwrap()
                .outcome,
            TurnOutcome::Created { .. }
        ));

        let after_repo = repo().await;
        let after_input = input("conv-a", "after", 2);
        assert!(matches!(
            after_repo
                .accept_authoritative_turn_at_cut(&after_input, TransactionCut::AfterCommit)
                .await,
            crate::workflow::LocalAuthorityResult::DurableFactUnclassified
        ));
        assert!(matches!(
            after_repo
                .accept_authoritative_turn(&after_input)
                .await
                .established()
                .expect("acceptance durability is established")
                .unwrap()
                .outcome,
            TurnOutcome::ExactReplay { .. }
        ));
    }

    #[tokio::test]
    async fn replacement_repository_reconstructs_only_committed_direct_turn_state() {
        let (_dir, writer, replacement) = open_workflow_repo_pair().await;
        let (turn_id, workflow_id) = created_turn(&writer, "replacement", 17).await;
        let authority = writer
            .claim_authoritative_turn(&claim_input(workflow_id, turn_id, 10))
            .await
            .unwrap()
            .authority
            .unwrap();
        assert!(matches!(
            writer
                .materialize_authoritative_turn_at_cut(
                    &materialize_input(turn_id, authority, 1, 1, "message-conv-a-replacement", 10,),
                    TransactionCut::BeforeCommit,
                )
                .await,
            crate::workflow::LocalAuthorityResult::DurableFactEstablished(
                MaterializeAuthoritativeTurnOutcome::NotCommitted
            )
        ));

        let persisted_state: String =
            sqlx::query_scalar("SELECT state FROM conversations WHERE id = 'conv-a'")
                .fetch_one(replacement.pool())
                .await
                .unwrap();
        let message_count: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM messages WHERE conversation_id = 'conv-a'")
                .fetch_one(replacement.pool())
                .await
                .unwrap();
        let obligations: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM durable_turns
             WHERE conversation_id = 'conv-a' AND terminal_kind IS NULL",
        )
        .fetch_one(replacement.pool())
        .await
        .unwrap();

        assert_eq!(
            serde_json::from_str::<ConvState>(&persisted_state).unwrap(),
            ConvState::Idle
        );
        assert_eq!(message_count, 0);
        assert_eq!(obligations, 1);
    }

    #[tokio::test]
    async fn unavailable_authority_database_returns_unclassified() {
        let repo = repo().await;
        let (turn_id, workflow_id) = created_turn(&repo, "unclassified", 18).await;
        let authority = repo
            .claim_authoritative_turn(&claim_input(workflow_id, turn_id, 10))
            .await
            .unwrap()
            .authority
            .unwrap();
        repo.pool.close().await;

        assert!(matches!(
            repo.materialize_authoritative_turn(&materialize_input(
                turn_id,
                authority,
                1,
                1,
                "message-conv-a-unclassified",
                10,
            ))
            .await,
            crate::workflow::LocalAuthorityResult::DurableFactUnclassified
        ));
    }

    #[tokio::test]
    async fn committed_canonical_payload_mismatch_is_classification_error() {
        let repo = repo().await;
        let (turn_id, workflow_id) = created_turn(&repo, "payload-drift", 28).await;
        let authority = repo
            .claim_authoritative_turn(&claim_input(workflow_id, turn_id, 10))
            .await
            .unwrap()
            .authority
            .unwrap();
        let input = materialize_input(
            turn_id,
            authority.clone(),
            1,
            1,
            "message-conv-a-payload-drift",
            10,
        );
        assert!(matches!(
            repo.materialize_authoritative_turn(&input).await,
            crate::workflow::LocalAuthorityResult::DurableFactEstablished(
                MaterializeAuthoritativeTurnOutcome::Materialized(_)
            )
        ));
        sqlx::query("UPDATE messages SET content = ?1 WHERE message_id = ?2")
            .bind(serde_json::to_string(&MessageContent::user("drifted payload")).unwrap())
            .bind(canonical_message_id(
                "conv-a",
                "message-conv-a-payload-drift",
            ))
            .execute(repo.pool())
            .await
            .unwrap();

        assert!(matches!(
            repo.classify_authoritative_turn_materialization(&input).await,
            Err(DbError::Serialization(message))
                if message.contains("canonical message payload mismatch")
        ));
    }

    #[tokio::test]
    async fn materialization_classifier_uses_one_read_snapshot_for_canonical_rows() {
        let (_dir, repo, second) = open_workflow_repo_pair().await;
        let conversation = ConversationAuthority("conv-a".to_string());
        let payload = prepared_payload_with_attachments("message-conv-a-snapshot");
        let created = repo
            .accept_authoritative_turn(&AcceptAuthoritativeTurn {
                client_key: ClientTurnKey::new("classifier-snapshot").unwrap(),
                prepared: PreparedTurn::from_exact_payload(
                    &conversation,
                    payload.to_exact_bytes().unwrap(),
                ),
                disposition: AcceptedDisposition::Runtime,
                accepted_at: Timestamp(29),
            })
            .await
            .established()
            .expect("acceptance durability is established")
            .unwrap();
        let TurnOutcome::Created { turn_id, .. } = created.outcome else {
            panic!("expected created turn")
        };
        let workflow_id = repo.workflow_id_for_turn(turn_id).await.unwrap().unwrap();
        let authority = repo
            .claim_authoritative_turn(&claim_input(workflow_id, turn_id, 30))
            .await
            .unwrap()
            .authority
            .unwrap();
        let input = MaterializeAuthoritativeTurnInput {
            turn_id,
            authority,
            prepared: payload,
            sequence_id: 30,
            created_at: Timestamp(30),
            accepted_state: ConvState::LlmRequesting { attempt: 1 },
            state_updated_at: timestamp_to_datetime(Timestamp(30)),
            now: Timestamp(30),
        };
        assert!(matches!(
            repo.materialize_authoritative_turn(&input).await,
            crate::workflow::LocalAuthorityResult::DurableFactEstablished(
                MaterializeAuthoritativeTurnOutcome::Materialized(_)
            )
        ));

        let mut snapshot = repo.begin_tx().await.unwrap();
        sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM durable_turns")
            .fetch_one(&mut *snapshot.tx)
            .await
            .unwrap();
        sqlx::query("DELETE FROM message_files WHERE message_id = ?1")
            .bind(canonical_message_id("conv-a", "message-conv-a-snapshot"))
            .execute(second.pool())
            .await
            .unwrap();

        assert!(matches!(
            repo.classify_authoritative_turn_materialization_tx(&mut snapshot, &input)
                .await
                .unwrap(),
            MaterializeAuthoritativeTurnOutcome::ClassifiedCommitted(_)
        ));
        snapshot.rollback().await.unwrap();
    }

    #[tokio::test]
    async fn committed_canonical_attachment_drift_is_classification_error() {
        let repo = repo().await;
        let conversation = ConversationAuthority("conv-a".to_string());
        let payload = prepared_payload_with_attachments("message-conv-a-attachment-drift");
        let created = repo
            .accept_authoritative_turn(&AcceptAuthoritativeTurn {
                client_key: ClientTurnKey::new("attachment-drift").unwrap(),
                prepared: PreparedTurn::from_exact_payload(
                    &conversation,
                    payload.to_exact_bytes().unwrap(),
                ),
                disposition: AcceptedDisposition::Runtime,
                accepted_at: Timestamp(29),
            })
            .await
            .established()
            .expect("acceptance durability is established")
            .unwrap();
        let TurnOutcome::Created { turn_id, .. } = created.outcome else {
            panic!("expected created turn")
        };
        let workflow_id = repo.workflow_id_for_turn(turn_id).await.unwrap().unwrap();
        let authority = repo
            .claim_authoritative_turn(&claim_input(workflow_id, turn_id, 30))
            .await
            .unwrap()
            .authority
            .unwrap();
        let input = MaterializeAuthoritativeTurnInput {
            turn_id,
            authority,
            prepared: payload,
            sequence_id: 30,
            created_at: Timestamp(30),
            accepted_state: ConvState::LlmRequesting { attempt: 1 },
            state_updated_at: timestamp_to_datetime(Timestamp(30)),
            now: Timestamp(30),
        };
        assert!(matches!(
            repo.materialize_authoritative_turn(&input).await,
            crate::workflow::LocalAuthorityResult::DurableFactEstablished(
                MaterializeAuthoritativeTurnOutcome::Materialized(_)
            )
        ));
        let message_id = canonical_message_id("conv-a", "message-conv-a-attachment-drift");
        sqlx::query("DELETE FROM message_files WHERE message_id = ?1")
            .bind(message_id)
            .execute(repo.pool())
            .await
            .unwrap();

        assert!(matches!(
            repo.classify_authoritative_turn_materialization(&input).await,
            Err(DbError::Serialization(message))
                if message.contains("canonical message payload mismatch")
        ));
    }

    #[tokio::test]
    async fn materialization_persists_typed_receipt_payloads() {
        let repo = repo().await;
        let (turn_id, workflow_id) = created_turn(&repo, "typed-receipt", 19).await;
        let claim = repo
            .claim_authoritative_turn(&claim_input(workflow_id, turn_id, 10))
            .await
            .unwrap()
            .authority
            .unwrap();
        let attempt_id = claim.attempt_id;
        let effect_id = claim.effect_id;
        assert!(matches!(
            repo.materialize_authoritative_turn(&materialize_input(
                turn_id,
                claim,
                1,
                1,
                "message-conv-a-typed-receipt",
                10,
            ))
            .await,
            crate::workflow::LocalAuthorityResult::DurableFactEstablished(
                MaterializeAuthoritativeTurnOutcome::Materialized(_)
            )
        ));
        let (materialized, stored_message): (i64, Option<String>) = sqlx::query_as(
            "SELECT materialized, canonical_message_id FROM durable_turns WHERE turn_id = ?",
        )
        .bind(i64::try_from(turn_id.0).unwrap())
        .fetch_one(&repo.pool)
        .await
        .unwrap();
        assert_eq!(materialized, 1);
        assert_eq!(
            stored_message.as_deref(),
            Some(canonical_message_id("conv-a", "message-conv-a-typed-receipt").as_str())
        );
        let result = sqlx::query(
            "SELECT r.receipt_payload, d.delivery_id, d.payload_blob
             FROM workflow_receipts r
             JOIN workflow_deliveries d
               ON d.workflow_id = r.workflow_id AND d.effect_id = r.effect_id
             WHERE r.workflow_id = ?1 AND r.effect_id = ?2 AND r.attempt_id = ?3",
        )
        .bind(i64::try_from(workflow_id.0).unwrap())
        .bind(i64::try_from(effect_id.0).unwrap())
        .bind(i64::try_from(attempt_id.0).unwrap())
        .fetch_one(&repo.pool)
        .await
        .unwrap();
        let receipt: direct_turn_profile::DirectTurnReceipt =
            serde_json::from_slice(&result.get::<Vec<u8>, _>("receipt_payload")).unwrap();
        assert_eq!(receipt.turn_id, turn_id.0);
        assert_eq!(
            receipt.canonical_message_id,
            canonical_message_id("conv-a", "message-conv-a-typed-receipt")
        );
        let event: direct_turn_profile::DirectTurnReceiptEvent =
            serde_json::from_slice(&result.get::<Vec<u8>, _>("payload_blob")).unwrap();
        assert_eq!(
            event,
            direct_turn_profile::DirectTurnReceiptEvent::Materialized {
                canonical_message_id: canonical_message_id(
                    "conv-a",
                    "message-conv-a-typed-receipt"
                ),
            }
        );
        let delivery = sqlx::query(
            "SELECT status, runtime_acceptance_status, accepted_by_transition_id
             FROM workflow_deliveries WHERE workflow_id = ?1 AND delivery_id = ?2",
        )
        .bind(i64::try_from(workflow_id.0).unwrap())
        .bind(result.get::<i64, _>("delivery_id"))
        .fetch_one(&repo.pool)
        .await
        .unwrap();
        assert_eq!(delivery.get::<String, _>("status"), "Accepted");
        assert_eq!(
            delivery.get::<Option<String>, _>("runtime_acceptance_status"),
            Some("Accepted".to_string())
        );
        assert_eq!(
            delivery.get::<Option<i64>, _>("accepted_by_transition_id"),
            Some(i64::try_from(DIRECT_TURN_MATERIALIZED_TRANSITION_ID).unwrap())
        );
    }

    #[tokio::test(flavor = "current_thread")]
    async fn materialization_acquires_write_intent_before_authority_reads() {
        let (_dir, blocker, contender) = open_workflow_repo_pair().await;
        let (turn_id, workflow_id) = created_turn(&blocker, "write-intent", 20).await;
        let authority = blocker
            .claim_authoritative_turn(&claim_input(workflow_id, turn_id, 10))
            .await
            .unwrap()
            .authority
            .unwrap();
        let input = materialize_input(turn_id, authority, 1, 1, "message-conv-a-write-intent", 10);
        let mut write_lock = blocker.pool.acquire().await.unwrap();
        sqlx::query("BEGIN IMMEDIATE")
            .execute(&mut *write_lock)
            .await
            .unwrap();

        let materialization =
            tokio::spawn(async move { contender.materialize_authoritative_turn(&input).await });
        tokio::task::yield_now().await;
        assert!(!materialization.is_finished());

        sqlx::query("ROLLBACK")
            .execute(&mut *write_lock)
            .await
            .unwrap();
        assert!(matches!(
            materialization.await.unwrap(),
            crate::workflow::LocalAuthorityResult::DurableFactEstablished(
                MaterializeAuthoritativeTurnOutcome::Materialized(_)
            )
        ));
    }

    #[tokio::test]
    async fn materialization_refines_before_and_after_commit_crash_cuts() {
        let before_repo = repo().await;
        let created = before_repo
            .accept_authoritative_turn(&input("conv-a", "materialize-before", 3))
            .await
            .established()
            .expect("acceptance durability is established")
            .unwrap();
        let TurnOutcome::Created { turn_id, .. } = created.outcome else {
            panic!("expected created turn")
        };
        let workflow_id = before_repo
            .workflow_id_for_turn(turn_id)
            .await
            .unwrap()
            .unwrap();
        let claim = before_repo
            .claim_authoritative_turn(&claim_input(workflow_id, turn_id, 10))
            .await
            .unwrap();
        let authority = claim.authority.unwrap();
        assert!(matches!(
            before_repo
                .materialize_authoritative_turn_at_cut(
                    &materialize_input(
                        turn_id,
                        authority.clone(),
                        1,
                        1,
                        "message-conv-a-materialize-before",
                        10,
                    ),
                    TransactionCut::BeforeCommit,
                )
                .await,
            crate::workflow::LocalAuthorityResult::DurableFactEstablished(
                MaterializeAuthoritativeTurnOutcome::NotCommitted
            )
        ));
        assert!(matches!(
            before_repo
                .materialize_authoritative_turn(&materialize_input(
                    turn_id,
                    authority,
                    1,
                    1,
                    "message-conv-a-materialize-before",
                    10,
                ))
                .await,
            crate::workflow::LocalAuthorityResult::DurableFactEstablished(
                MaterializeAuthoritativeTurnOutcome::Materialized(_)
            )
        ));

        let after_repo = repo().await;
        let created = after_repo
            .accept_authoritative_turn(&input("conv-a", "materialize-after", 4))
            .await
            .established()
            .expect("acceptance durability is established")
            .unwrap();
        let TurnOutcome::Created { turn_id, .. } = created.outcome else {
            panic!("expected created turn")
        };
        let workflow_id = after_repo
            .workflow_id_for_turn(turn_id)
            .await
            .unwrap()
            .unwrap();
        let claim = after_repo
            .claim_authoritative_turn(&claim_input(workflow_id, turn_id, 11))
            .await
            .unwrap();
        let authority = claim.authority.unwrap();
        let after_commit = after_repo
            .materialize_authoritative_turn_at_cut(
                &materialize_input(
                    turn_id,
                    authority.clone(),
                    1,
                    1,
                    "message-conv-a-materialize-after",
                    11,
                ),
                TransactionCut::AfterCommit,
            )
            .await;
        assert!(
            matches!(
                after_commit,
                crate::workflow::LocalAuthorityResult::DurableFactEstablished(
                    MaterializeAuthoritativeTurnOutcome::ClassifiedCommitted(_)
                )
            ),
            "unexpected classified after-commit outcome: {after_commit:?}"
        );
        assert!(matches!(
            after_repo
                .materialize_authoritative_turn(&materialize_input(
                    turn_id,
                    authority,
                    2,
                    2,
                    "message-conv-a-materialize-after",
                    11,
                ))
                .await,
            crate::workflow::LocalAuthorityResult::DurableFactEstablished(
                MaterializeAuthoritativeTurnOutcome::ExactReplay(_)
            )
        ));
    }

    #[tokio::test]
    async fn terminal_refines_before_and_after_commit_crash_cuts() {
        let before_repo = repo().await;
        let created = before_repo
            .accept_authoritative_turn(&input("conv-a", "terminal-before", 5))
            .await
            .established()
            .expect("acceptance durability is established")
            .unwrap();
        let TurnOutcome::Created { turn_id, .. } = created.outcome else {
            panic!("expected created turn")
        };
        let command = TurnCommand::Cancel {
            turn_id,
            expected_generation: 0,
        };
        assert!(before_repo
            .terminate_authoritative_turn_at_cut(command.clone(), TransactionCut::BeforeCommit)
            .await
            .is_err());
        assert!(before_repo
            .terminate_authoritative_turn(command)
            .await
            .is_ok());

        let after_repo = repo().await;
        let created = after_repo
            .accept_authoritative_turn(&input("conv-a", "terminal-after", 6))
            .await
            .established()
            .expect("acceptance durability is established")
            .unwrap();
        let TurnOutcome::Created { turn_id, .. } = created.outcome else {
            panic!("expected created turn")
        };
        assert!(after_repo
            .terminate_authoritative_turn_at_cut(
                TurnCommand::Cancel {
                    turn_id,
                    expected_generation: 0,
                },
                TransactionCut::AfterCommit,
            )
            .await
            .is_err());
        let persisted = after_repo
            .load_authoritative_turn(turn_id)
            .await
            .unwrap()
            .unwrap();
        assert!(matches!(
            persisted.lifecycle,
            TurnLifecycle::Terminal {
                terminal: TurnTerminal::Cancelled,
                ..
            }
        ));
        assert_eq!(persisted.generation, 1);
    }

    #[tokio::test]
    async fn terminal_projection_and_owner_release_commit_atomically() {
        let repo = repo().await;
        let created = repo
            .accept_authoritative_turn(&input("conv-a", "terminal-projection", 7))
            .await
            .established()
            .expect("acceptance durability is established")
            .unwrap();
        let TurnOutcome::Created { turn_id, .. } = created.outcome else {
            panic!("expected created turn")
        };
        sqlx::query(
            "UPDATE conversations SET state = ?1, state_kind = 'llm_requesting' WHERE id = 'conv-a'",
        )
            .bind(serde_json::to_string(&ConvState::LlmRequesting { attempt: 0 }).unwrap())
            .execute(&repo.pool)
            .await
            .unwrap();
        sqlx::query(
            "INSERT INTO active_provider_replay_state (conversation_id, provider, model, response_id, payload) VALUES ('conv-a','anthropic','claude-opus-5-5','resp','{\"response_sets\":[]}')",
        )
        .execute(&repo.pool)
        .await
        .unwrap();
        let projection = PersistedConversationProjection {
            state: ConvState::Idle,
            state_updated_at: phoenix_time::utc_now(),
        };
        let input = TerminalizeAuthoritativeTurnInput {
            command: TurnCommand::Complete {
                turn_id,
                expected_generation: 0,
            },
            projection: Some(projection.clone()),
            provider_replay_settlement:
                phoenix_core::domain::provider_replay::ProviderReplaySettlement::Clear {
                    conversation_id: "conv-a".to_string(),
                },
        };

        assert!(repo
            .terminalize_authoritative_turn_with_occurrence_at_cut(
                &input,
                None,
                None,
                TransactionCut::BeforeCommit,
            )
            .await
            .is_err());
        let after_cut = repo
            .load_authoritative_turn(turn_id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(after_cut.generation, 0);
        assert!(after_cut.owns_conversation());
        let state_after_cut: String =
            sqlx::query_scalar("SELECT state FROM conversations WHERE id = 'conv-a'")
                .fetch_one(&repo.pool)
                .await
                .unwrap();
        assert!(matches!(
            serde_json::from_str::<ConvState>(&state_after_cut).unwrap(),
            ConvState::LlmRequesting { .. }
        ));
        let replay_after_cut: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM active_provider_replay_state WHERE conversation_id='conv-a'",
        )
        .fetch_one(&repo.pool)
        .await
        .unwrap();
        assert_eq!(replay_after_cut, 1);

        repo.terminalize_authoritative_turn(&input).await.unwrap();
        let committed = repo
            .load_authoritative_turn(turn_id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(committed.generation, 1);
        assert!(!committed.owns_conversation());
        let state_after_commit: String =
            sqlx::query_scalar("SELECT state FROM conversations WHERE id = 'conv-a'")
                .fetch_one(&repo.pool)
                .await
                .unwrap();
        assert_eq!(
            serde_json::from_str::<ConvState>(&state_after_commit).unwrap(),
            projection.state
        );
        let replay_after_commit: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM active_provider_replay_state WHERE conversation_id='conv-a'",
        )
        .fetch_one(&repo.pool)
        .await
        .unwrap();
        assert_eq!(replay_after_commit, 0);
    }

    #[tokio::test]
    async fn historical_wake_pointer_does_not_fence_or_settle_direct_turn() {
        let repo = repo().await;
        let (turn_id, workflow_id) = created_turn(&repo, "historical-pointer", 19).await;
        sqlx::query("INSERT INTO messages (message_id, conversation_id, sequence_id, message_type, content, created_at) VALUES ('historical-pointer', 'conv-a', 1, 'user', '{\"text\":\"historical observation\",\"is_meta\":true}', '2025-01-01')")
            .execute(&repo.pool).await.unwrap();
        sqlx::query("INSERT INTO steering_execution_occurrences (conversation_id, message_id, source_kind) VALUES ('conv-a', 'historical-pointer', 'wake')")
            .execute(&repo.pool).await.unwrap();
        let claim = repo
            .claim_authoritative_turn(&claim_input(workflow_id, turn_id, 10))
            .await
            .unwrap()
            .authority
            .unwrap();
        assert!(matches!(
            repo.materialize_authoritative_turn(&materialize_input(
                turn_id,
                claim,
                1,
                1,
                "message-conv-a-historical-pointer",
                10
            ))
            .await,
            crate::workflow::LocalAuthorityResult::DurableFactEstablished(
                MaterializeAuthoritativeTurnOutcome::Materialized(_)
            )
        ));
        let terminal = TerminalizeAuthoritativeTurnInput {
            command: TurnCommand::Complete {
                turn_id,
                expected_generation: 0,
            },
            projection: Some(PersistedConversationProjection {
                state: ConvState::Idle,
                state_updated_at: phoenix_time::utc_now(),
            }),
            provider_replay_settlement:
                phoenix_core::domain::provider_replay::ProviderReplaySettlement::Preserve,
        };
        let mut tx = repo.pool.begin().await.unwrap();
        assert!(
            load_exact_execution_occurrence_tx(&mut tx, &terminal, Some("historical-pointer"))
                .await
                .unwrap()
                .is_none()
        );
        assert!(!has_execution_occurrence_for_turn_tx(&mut tx, &terminal)
            .await
            .unwrap());
        tx.commit().await.unwrap();
        assert!(matches!(
            repo.terminalize_authoritative_turn_if_occurrence_unchanged(
                &terminal,
                ExecutionOccurrenceExpectation::Absent
            )
            .await
            .unwrap(),
            TerminalizeAuthoritativeTurnOutcome::Settled(_)
        ));
        let pointer: String = sqlx::query_scalar("SELECT source_kind FROM steering_execution_occurrences WHERE conversation_id = 'conv-a'")
            .fetch_one(&repo.pool).await.unwrap();
        assert_eq!(pointer, "wake");
        assert!(!repo
            .load_authoritative_turn(turn_id)
            .await
            .unwrap()
            .unwrap()
            .owns_conversation());
    }

    #[tokio::test]
    async fn ending_response_threads_through_direct_and_adopted_settlement_without_replay_borrowing(
    ) {
        let repo = repo().await;
        let (turn_id, _) = created_turn(&repo, "ending-binding", 28).await;
        sqlx::query("INSERT INTO coordinator_watches(source_product_conversation_id,enrolled_at_us) SELECT product_conversation_id,1 FROM conversations WHERE id='conv-a'")
            .execute(&repo.pool).await.unwrap();
        for (id, sequence, message_type, content) in [
            (
                "ending-input",
                1,
                "user",
                r#"{"text":"additional input","is_meta":false}"#,
            ),
            (
                "ending-response",
                2,
                "agent",
                r#"[{"type":"text","text":"exact first ending"}]"#,
            ),
        ] {
            sqlx::query("INSERT INTO messages(message_id,conversation_id,sequence_id,message_type,content,created_at,origin_kind) VALUES (?1,'conv-a',?2,?3,?4,'2026-11-16T00:00:00Z',?5)")
                .bind(id).bind(sequence).bind(message_type).bind(content)
                .bind(if message_type=="user" { "user_api" } else { "system_generated" })
                .execute(&repo.pool).await.unwrap();
        }
        sqlx::query("INSERT INTO steering_execution_occurrences(conversation_id,message_id,source_kind) VALUES ('conv-a','ending-input','interaction_response')")
            .execute(&repo.pool).await.unwrap();
        let projection = PersistedConversationProjection {
            state: ConvState::Idle,
            state_updated_at: phoenix_time::utc_now(),
        };
        repo.persist_terminal_obligation(&DirectTurnTerminalObligationInput {
            turn_id,
            expected_generation: 0,
            terminal: TurnTerminal::Completed,
            projection: projection.clone(),
            response_message_id: Some("ending-response".into()),
        })
        .await
        .unwrap();
        let input = TerminalizeAuthoritativeTurnInput {
            command: TurnCommand::Complete {
                turn_id,
                expected_generation: 0,
            },
            projection: Some(projection),
            provider_replay_settlement:
                phoenix_core::domain::provider_replay::ProviderReplaySettlement::Preserve,
        };
        assert!(repo
            .terminalize_authoritative_turn_with_occurrence_at_cut(
                &input,
                Some("ending-input"),
                None,
                TransactionCut::BeforeCommit
            )
            .await
            .is_err());
        let count: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM coordinator_watch_ending_evidence")
                .fetch_one(&repo.pool)
                .await
                .unwrap();
        assert_eq!(count, 0);
        repo.terminalize_authoritative_turn_with_occurrence(&input, Some("ending-input"))
            .await
            .unwrap();
        let evidence: Vec<(String,String,Option<String>,Option<String>)> = sqlx::query_as(
            "SELECT e.source_occurrence_kind,v.response_state,v.response_message_id,v.excerpt FROM coordinator_watch_events e JOIN coordinator_watch_ending_evidence v ON v.event_id=e.event_id ORDER BY e.source_occurrence_kind",
        ).fetch_all(&repo.pool).await.unwrap();
        assert_eq!(evidence.len(), 2);
        assert!(evidence
            .iter()
            .all(|(_, state, id, text)| state == "captured"
                && id.as_deref() == Some("ending-response")
                && text.as_deref() == Some("exact first ending")));
        let remaining: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM direct_turn_terminal_obligations")
                .fetch_one(&repo.pool)
                .await
                .unwrap();
        assert_eq!(remaining, 0);
        repo.terminalize_authoritative_turn_with_occurrence(&input, Some("ending-input"))
            .await
            .unwrap();
        sqlx::query("INSERT INTO messages(message_id,conversation_id,sequence_id,message_type,content,created_at,origin_kind) VALUES ('later-adopted-input','conv-a',3,'user','{\"text\":\"later\",\"is_meta\":false}','2026-11-16T00:00:01Z','user_api')")
            .execute(&repo.pool).await.unwrap();
        sqlx::query("INSERT INTO steering_execution_occurrences(conversation_id,message_id,source_kind) VALUES ('conv-a','later-adopted-input','interaction_response')")
            .execute(&repo.pool).await.unwrap();
        repo.terminalize_authoritative_turn_with_occurrence(&input, Some("later-adopted-input"))
            .await
            .unwrap();
        let later_state: String = sqlx::query_scalar("SELECT v.response_state FROM coordinator_watch_events e JOIN coordinator_watch_ending_evidence v ON v.event_id=e.event_id WHERE e.source_occurrence_id='later-adopted-input'")
            .fetch_one(&repo.pool).await.unwrap();
        assert_eq!(later_state, "no_carrier");
        let retained: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM coordinator_watch_ending_evidence WHERE response_message_id='ending-response' AND excerpt='exact first ending'")
            .fetch_one(&repo.pool).await.unwrap();
        assert_eq!(retained, 2);
    }

    #[tokio::test]
    async fn new_occurrence_fences_expected_absence_terminalization() {
        let repo = repo().await;
        let created = repo
            .accept_authoritative_turn(&input("conv-a", "occurrence-absence-fence", 17))
            .await
            .established()
            .expect("acceptance durability is established")
            .unwrap();
        let TurnOutcome::Created { turn_id, .. } = created.outcome else {
            panic!("expected created turn")
        };
        sqlx::query(
            "INSERT INTO messages
                 (message_id, conversation_id, sequence_id, message_type, content, created_at)
             VALUES ('new-occurrence', 'conv-a', 1, 'user', '{\"text\":\"seeded input\",\"is_meta\":false}', '2025-01-01')",
        )
        .execute(&repo.pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO steering_execution_occurrences
                 (conversation_id, message_id, source_kind)
             VALUES ('conv-a', 'new-occurrence', 'seeded_fork')",
        )
        .execute(&repo.pool)
        .await
        .unwrap();
        let outcome = repo
            .terminalize_authoritative_turn_if_occurrence_unchanged(
                &TerminalizeAuthoritativeTurnInput {
                    command: TurnCommand::Fail {
                        turn_id,
                        expected_generation: 0,
                        reason: "restart loop".to_string(),
                    },
                    projection: Some(PersistedConversationProjection {
                        state: ConvState::Error {
                            message: "restart loop".to_string(),
                            error_kind: phoenix_core::domain::db_schema::ErrorKind::InvalidRequest,
                            resets_at: None,
                        },
                        state_updated_at: phoenix_time::utc_now(),
                    }),
                    provider_replay_settlement:
                        phoenix_core::domain::provider_replay::ProviderReplaySettlement::Preserve,
                },
                ExecutionOccurrenceExpectation::Absent,
            )
            .await
            .unwrap();

        assert_eq!(
            outcome,
            TerminalizeAuthoritativeTurnOutcome::OccurrenceChanged
        );
        assert!(repo
            .load_authoritative_turn(turn_id)
            .await
            .unwrap()
            .unwrap()
            .owns_conversation());
        assert_eq!(
            sqlx::query_scalar::<_, String>(
                "SELECT message_id FROM steering_execution_occurrences WHERE conversation_id = 'conv-a'",
            )
            .fetch_one(&repo.pool)
            .await
            .unwrap(),
            "new-occurrence"
        );
        assert_eq!(
            sqlx::query_scalar::<_, String>(
                "SELECT state_kind FROM conversations WHERE id = 'conv-a'",
            )
            .fetch_one(&repo.pool)
            .await
            .unwrap(),
            "idle"
        );
    }

    #[tokio::test]
    async fn exact_occurrence_change_fences_turn_terminalization() {
        let repo = repo().await;
        let created = repo
            .accept_authoritative_turn(&input("conv-a", "occurrence-fence", 18))
            .await
            .established()
            .expect("acceptance durability is established")
            .unwrap();
        let TurnOutcome::Created { turn_id, .. } = created.outcome else {
            panic!("expected created turn")
        };
        for (message_id, sequence_id) in
            [("classified-occurrence", 1), ("replacement-occurrence", 2)]
        {
            sqlx::query(
                "INSERT INTO messages
                     (message_id, conversation_id, sequence_id, message_type, content, created_at)
                 VALUES (?1, 'conv-a', ?2, 'user', '{\"text\":\"seeded input\",\"is_meta\":false}', '2025-01-01')",
            )
            .bind(message_id)
            .bind(sequence_id)
            .execute(&repo.pool)
            .await
            .unwrap();
        }
        sqlx::query(
            "INSERT INTO steering_execution_occurrences
                 (conversation_id, message_id, source_kind)
             VALUES ('conv-a', 'replacement-occurrence', 'seeded_fork')",
        )
        .execute(&repo.pool)
        .await
        .unwrap();
        let outcome = repo
            .terminalize_authoritative_turn_if_occurrence_unchanged(
                &TerminalizeAuthoritativeTurnInput {
                    command: TurnCommand::Fail {
                        turn_id,
                        expected_generation: 0,
                        reason: "initialization failed".to_string(),
                    },
                    projection: Some(PersistedConversationProjection {
                        state: ConvState::Error {
                            message: "initialization failed".to_string(),
                            error_kind: phoenix_core::domain::db_schema::ErrorKind::InvalidRequest,
                            resets_at: None,
                        },
                        state_updated_at: phoenix_time::utc_now(),
                    }),
                    provider_replay_settlement:
                        phoenix_core::domain::provider_replay::ProviderReplaySettlement::Preserve,
                },
                ExecutionOccurrenceExpectation::Exact("classified-occurrence"),
            )
            .await
            .unwrap();

        assert_eq!(
            outcome,
            TerminalizeAuthoritativeTurnOutcome::OccurrenceChanged
        );
        let turn = repo
            .load_authoritative_turn(turn_id)
            .await
            .unwrap()
            .unwrap();
        assert!(turn.owns_conversation());
        let occurrence: String = sqlx::query_scalar(
            "SELECT message_id FROM steering_execution_occurrences WHERE conversation_id = 'conv-a'",
        )
        .fetch_one(&repo.pool)
        .await
        .unwrap();
        assert_eq!(occurrence, "replacement-occurrence");
        let state_kind: String =
            sqlx::query_scalar("SELECT state_kind FROM conversations WHERE id = 'conv-a'")
                .fetch_one(&repo.pool)
                .await
                .unwrap();
        assert_eq!(state_kind, "idle");
    }

    #[tokio::test]
    async fn resumable_error_terminalization_preserves_provider_replay() {
        let repo = repo().await;
        let created = repo
            .accept_authoritative_turn(&input("conv-a", "resumable-error", 8))
            .await
            .established()
            .expect("acceptance durability is established")
            .unwrap();
        let TurnOutcome::Created { turn_id, .. } = created.outcome else {
            panic!("expected created turn")
        };
        sqlx::query(
            "INSERT INTO active_provider_replay_state (conversation_id, provider, model, response_id, payload) VALUES ('conv-a','anthropic','claude-opus-5-5','resp-error','{\"response_sets\":[]}')",
        )
        .execute(&repo.pool)
        .await
        .unwrap();
        let error_state = ConvState::Error {
            message: "retryable".into(),
            error_kind: phoenix_core::domain::db_schema::ErrorKind::ServerError,
            resets_at: None,
        };
        repo.terminalize_authoritative_turn(&TerminalizeAuthoritativeTurnInput {
            command: TurnCommand::Fail {
                turn_id,
                expected_generation: 0,
                reason: "retryable".into(),
            },
            projection: Some(PersistedConversationProjection {
                state: error_state,
                state_updated_at: phoenix_time::utc_now(),
            }),
            provider_replay_settlement:
                phoenix_core::domain::provider_replay::ProviderReplaySettlement::Preserve,
        })
        .await
        .unwrap();
        let replay_count: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM active_provider_replay_state WHERE conversation_id='conv-a'",
        )
        .fetch_one(&repo.pool)
        .await
        .unwrap();
        assert_eq!(replay_count, 1);
    }

    #[tokio::test]
    async fn child_terminal_reconcile_rotates_id_and_preserves_originating_authority() {
        let repo = repo().await;
        let db = Database::from_pool_for_tests(repo.pool.clone(), String::new());
        db.delete_conversation("conv-a").await.unwrap();
        db.create_conversation_with_project(
            "conv-a",
            "A",
            "/tmp",
            false,
            Some("conv-b"),
            None,
            None,
            &phoenix_core::domain::db_schema::ConvMode::Explore {
                worktree_path: None,
                next_taskmd_id_hint: None,
            },
            None,
            None,
            None,
            phoenix_core::llm_language::LlmLanguage::default(),
            None,
        )
        .await
        .unwrap();
        let original_parent = repo
            .accept_authoritative_turn(&input("conv-b", "original-parent-turn", 6))
            .await
            .established()
            .expect("acceptance durability is established")
            .unwrap();
        let TurnOutcome::Created {
            turn_id: original_parent_turn_id,
            ..
        } = original_parent.outcome
        else {
            panic!("expected original parent turn")
        };
        sqlx::query(
            "INSERT INTO startup_parent_actions
                 (conversation_id, action, transcript_generation,
                  turn_id, turn_generation, created_at)
             SELECT c.id, 'Resume', c.transcript_generation,
                    t.turn_id, t.generation, '2025-01-01'
             FROM conversations AS c
             JOIN durable_turns AS t ON t.conversation_id = c.id
                 AND t.owns_conversation = 1 AND t.terminal_kind IS NULL
             WHERE c.id = 'conv-b'",
        )
        .execute(&repo.pool)
        .await
        .unwrap();
        let original_id: i64 = sqlx::query_scalar(
            "SELECT action_id FROM startup_parent_actions WHERE conversation_id = 'conv-b'",
        )
        .fetch_one(&repo.pool)
        .await
        .unwrap();
        repo.terminalize_authoritative_turn(&TerminalizeAuthoritativeTurnInput {
            command: TurnCommand::Complete {
                turn_id: original_parent_turn_id,
                expected_generation: 0,
            },
            projection: Some(PersistedConversationProjection {
                state: ConvState::Idle,
                state_updated_at: phoenix_time::utc_now(),
            }),
            provider_replay_settlement:
                phoenix_core::domain::provider_replay::ProviderReplaySettlement::Preserve,
        })
        .await
        .unwrap();
        let later_parent = repo
            .accept_authoritative_turn(&input("conv-b", "later-parent-turn", 7))
            .await
            .established()
            .expect("acceptance durability is established")
            .unwrap();
        let TurnOutcome::Created {
            turn_id: later_parent_turn_id,
            ..
        } = later_parent.outcome
        else {
            panic!("expected later parent turn")
        };
        assert_ne!(later_parent_turn_id, original_parent_turn_id);

        let created = repo
            .accept_authoritative_turn(&input("conv-a", "child-terminal-action", 8))
            .await
            .established()
            .expect("acceptance durability is established")
            .unwrap();
        let TurnOutcome::Created { turn_id, .. } = created.outcome else {
            panic!("expected created turn")
        };

        repo.terminalize_authoritative_turn(&TerminalizeAuthoritativeTurnInput {
            command: TurnCommand::Complete {
                turn_id,
                expected_generation: 0,
            },
            projection: Some(PersistedConversationProjection {
                state: ConvState::Idle,
                state_updated_at: phoenix_time::utc_now(),
            }),
            provider_replay_settlement:
                phoenix_core::domain::provider_replay::ProviderReplaySettlement::Preserve,
        })
        .await
        .unwrap();

        let replacement: (i64, String, Option<i64>, Option<i64>) = sqlx::query_as(
            "SELECT action_id, action, turn_id, turn_generation
             FROM startup_parent_actions WHERE conversation_id = 'conv-b'",
        )
        .fetch_one(&repo.pool)
        .await
        .unwrap();
        assert_eq!(replacement.1, "Reconcile");
        assert_ne!(replacement.0, original_id);
        assert_eq!(
            replacement.2,
            Some(to_i64(original_parent_turn_id.0, "turn_id").unwrap())
        );
        assert_eq!(replacement.3, Some(0));
        assert_ne!(
            replacement.2,
            Some(to_i64(later_parent_turn_id.0, "turn_id").unwrap())
        );
    }

    #[tokio::test]
    async fn terminal_projection_probe_suppresses_a_superseded_projection() {
        let repo = repo().await;
        let created = repo
            .accept_authoritative_turn(&input("conv-a", "terminal-probe-old", 9))
            .await
            .established()
            .expect("acceptance durability is established")
            .unwrap();
        let TurnOutcome::Created { turn_id, .. } = created.outcome else {
            panic!("expected created turn")
        };
        let projection = PersistedConversationProjection {
            state: ConvState::Idle,
            state_updated_at: phoenix_time::utc_now(),
        };
        repo.terminalize_authoritative_turn(&TerminalizeAuthoritativeTurnInput {
            command: TurnCommand::Complete {
                turn_id,
                expected_generation: 0,
            },
            projection: Some(projection.clone()),
            provider_replay_settlement:
                phoenix_core::domain::provider_replay::ProviderReplaySettlement::Preserve,
        })
        .await
        .unwrap();
        let expected = DirectTurnTerminalObligation {
            turn_id,
            expected_generation: 0,
            terminal: TurnTerminal::Completed,
            projection,
            response_message_id: None,
        };
        assert_eq!(
            repo.probe_terminal_projection(&expected).await.unwrap(),
            TerminalProjectionProbe::Current
        );

        repo.accept_authoritative_turn(&input("conv-a", "terminal-probe-new", 10))
            .await
            .established()
            .expect("acceptance durability is established")
            .unwrap();
        assert_eq!(
            repo.probe_terminal_projection(&expected).await.unwrap(),
            TerminalProjectionProbe::Superseded
        );
    }

    #[tokio::test]
    async fn continuation_message_projection_and_owner_release_commit_atomically() {
        let repo = repo().await;
        sqlx::query("UPDATE product_conversations SET auto_continue_on_context_exhaustion = 1 WHERE id = (SELECT product_conversation_id FROM conversations WHERE id = 'conv-a')").execute(&repo.pool).await.unwrap();
        sqlx::query("INSERT INTO coordinator_watches(source_product_conversation_id,enrolled_at_us) SELECT product_conversation_id,0 FROM conversations WHERE id = 'conv-a'").execute(&repo.pool).await.unwrap();
        let created = repo
            .accept_authoritative_turn(&input("conv-a", "continuation-terminal", 8))
            .await
            .established()
            .expect("acceptance durability is established")
            .unwrap();
        let TurnOutcome::Created { turn_id, .. } = created.outcome else {
            panic!("expected created turn")
        };
        let operation_id = "continuation-operation";
        let awaiting = ConvState::AwaitingContinuation {
            request: phoenix_core::domain::sm_state::ContinuationSummaryRequest {
                operation_id: operation_id.to_string(),
                rejected_tool_calls: Vec::new(),
                attempt: 1,
            },
        };
        sqlx::query("UPDATE conversations SET state = ?1, state_kind = ?2 WHERE id = 'conv-a'")
            .bind(serde_json::to_string(&awaiting).unwrap())
            .bind("awaiting_continuation")
            .execute(&repo.pool)
            .await
            .unwrap();
        let completed = ConvState::ContextExhausted {
            summary: "durable summary".to_string(),
        };
        let content = crate::MessageContent::continuation("durable summary");
        let message = crate::Message {
            origin: phoenix_core::domain::db_schema::InputOrigin::UnknownHistorical,
            message_id: format!("continuation-conv-a-{operation_id}"),
            conversation_id: "conv-a".to_string(),
            sequence_id: 1,
            message_type: content.message_type(),
            content,
            display_data: None,
            usage_data: None,
            created_at: phoenix_time::utc_now(),
        };
        let input = AtomicContinuationSettlementInput {
            conversation_id: "conv-a".to_string(),
            operation_id: operation_id.to_string(),
            message,
            completed_state: completed.clone(),
            state_updated_at: phoenix_time::utc_now(),
            command: TurnCommand::Fail {
                turn_id,
                expected_generation: 0,
                reason: "context exhausted".into(),
            },
        };

        assert_eq!(
            repo.settle_continuation_direct_turn_atomically(&input)
                .await
                .unwrap(),
            crate::ContinuationCommitOutcome::Applied
        );
        let turn = repo
            .load_authoritative_turn(turn_id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(turn.generation, 1);
        assert!(!turn.owns_conversation());
        let (state_json, state_kind): (String, String) =
            sqlx::query_as("SELECT state, state_kind FROM conversations WHERE id = 'conv-a'")
                .fetch_one(&repo.pool)
                .await
                .unwrap();
        assert_eq!(
            serde_json::from_str::<ConvState>(&state_json).unwrap(),
            completed
        );
        let fence: (String, String) = sqlx::query_as("SELECT continuation_state, delivery_state FROM coordinator_watch_events WHERE source_transcript_id = 'conv-a'").fetch_one(&repo.pool).await.unwrap();
        assert_eq!(fence, ("awaiting".into(), "pending".into()));
        let claimable: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM coordinator_watch_events WHERE delivery_state = 'pending' AND continuation_state = 'none'").fetch_one(&repo.pool).await.unwrap();
        assert_eq!(claimable, 0);
        sqlx::query("UPDATE automatic_continuation_admissions SET phase = 'failed', last_error = 'continuation failed' WHERE predecessor_conversation_id = 'conv-a'").execute(&repo.pool).await.unwrap();
        let claimable: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM coordinator_watch_events WHERE delivery_state = 'pending' AND continuation_state = 'none'").fetch_one(&repo.pool).await.unwrap();
        assert_eq!(claimable, 1);
        assert_eq!(state_kind, "context_exhausted");
        let message_count: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM messages WHERE conversation_id = 'conv-a'")
                .fetch_one(&repo.pool)
                .await
                .unwrap();
        assert_eq!(message_count, 1);

        assert_eq!(
            repo.settle_continuation_direct_turn_atomically(&input)
                .await
                .unwrap(),
            crate::ContinuationCommitOutcome::Duplicate
        );
        assert_eq!(
            repo.load_authoritative_turn(turn_id)
                .await
                .unwrap()
                .unwrap()
                .generation,
            1
        );
    }

    #[tokio::test]
    async fn continuation_settlement_rollback_and_ambiguous_commit_retry_converge_exactly() {
        for (key, cut, expected_retry) in [
            (
                "continuation-before-commit",
                TransactionCut::BeforeCommit,
                crate::ContinuationCommitOutcome::Applied,
            ),
            (
                "continuation-after-commit",
                TransactionCut::AfterCommit,
                crate::ContinuationCommitOutcome::Duplicate,
            ),
        ] {
            let repo = repo().await;
            let created = repo
                .accept_authoritative_turn(&input("conv-a", key, 11))
                .await
                .established()
                .expect("acceptance durability is established")
                .unwrap();
            let TurnOutcome::Created { turn_id, .. } = created.outcome else {
                panic!("expected created turn")
            };
            let operation_id = format!("{key}-operation");
            let awaiting = ConvState::AwaitingContinuation {
                request: phoenix_core::domain::sm_state::ContinuationSummaryRequest {
                    operation_id: operation_id.clone(),
                    rejected_tool_calls: Vec::new(),
                    attempt: 1,
                },
            };
            sqlx::query("UPDATE conversations SET state = ?1, state_kind = ?2 WHERE id = 'conv-a'")
                .bind(serde_json::to_string(&awaiting).unwrap())
                .bind("awaiting_continuation")
                .execute(&repo.pool)
                .await
                .unwrap();
            let completed = ConvState::ContextExhausted {
                summary: "cut summary".to_string(),
            };
            let content = crate::MessageContent::continuation("cut summary");
            let settlement = AtomicContinuationSettlementInput {
                conversation_id: "conv-a".to_string(),
                operation_id: operation_id.clone(),
                message: crate::Message {
                    origin: phoenix_core::domain::db_schema::InputOrigin::UnknownHistorical,
                    message_id: format!("continuation-conv-a-{operation_id}"),
                    conversation_id: "conv-a".to_string(),
                    sequence_id: 1,
                    message_type: content.message_type(),
                    content,
                    display_data: None,
                    usage_data: None,
                    created_at: phoenix_time::utc_now(),
                },
                completed_state: completed,
                state_updated_at: phoenix_time::utc_now(),
                command: TurnCommand::Complete {
                    turn_id,
                    expected_generation: 0,
                },
            };

            assert!(repo
                .settle_continuation_direct_turn_at_cut(&settlement, cut)
                .await
                .is_err());
            let after_cut_turn = repo
                .load_authoritative_turn(turn_id)
                .await
                .unwrap()
                .unwrap();
            let after_cut_state: String =
                sqlx::query_scalar("SELECT state FROM conversations WHERE id = 'conv-a'")
                    .fetch_one(&repo.pool)
                    .await
                    .unwrap();
            let after_cut_messages: i64 =
                sqlx::query_scalar("SELECT COUNT(*) FROM messages WHERE message_id = ?1")
                    .bind(&settlement.message.message_id)
                    .fetch_one(&repo.pool)
                    .await
                    .unwrap();
            match cut {
                TransactionCut::BeforeCommit => {
                    assert_eq!(after_cut_turn.generation, 0);
                    assert!(after_cut_turn.owns_conversation());
                    assert_eq!(after_cut_messages, 0);
                    assert_eq!(
                        serde_json::from_str::<ConvState>(&after_cut_state).unwrap(),
                        awaiting
                    );
                }
                TransactionCut::AfterCommit => {
                    assert_eq!(after_cut_turn.generation, 1);
                    assert!(!after_cut_turn.owns_conversation());
                    assert!(matches!(
                        after_cut_turn.lifecycle,
                        TurnLifecycle::Terminal {
                            terminal: TurnTerminal::Completed,
                            ..
                        }
                    ));
                    assert_eq!(after_cut_messages, 1);
                    assert_eq!(
                        serde_json::from_str::<ConvState>(&after_cut_state).unwrap(),
                        settlement.completed_state
                    );
                }
                TransactionCut::None => unreachable!(),
            }
            assert_eq!(
                repo.settle_continuation_direct_turn_atomically(&settlement)
                    .await
                    .unwrap(),
                expected_retry
            );
            assert_eq!(
                sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM messages WHERE message_id = ?1")
                    .bind(&settlement.message.message_id)
                    .fetch_one(&repo.pool)
                    .await
                    .unwrap(),
                1
            );
            assert_eq!(
                repo.load_authoritative_turn(turn_id)
                    .await
                    .unwrap()
                    .unwrap()
                    .generation,
                1
            );
            let final_turn = repo
                .load_authoritative_turn(turn_id)
                .await
                .unwrap()
                .unwrap();
            assert!(!final_turn.owns_conversation());
            assert!(matches!(
                final_turn.lifecycle,
                TurnLifecycle::Terminal {
                    terminal: TurnTerminal::Completed,
                    ..
                }
            ));
            let final_state: String =
                sqlx::query_scalar("SELECT state FROM conversations WHERE id = 'conv-a'")
                    .fetch_one(&repo.pool)
                    .await
                    .unwrap();
            assert_eq!(
                serde_json::from_str::<ConvState>(&final_state).unwrap(),
                settlement.completed_state
            );
        }
    }

    #[tokio::test(flavor = "current_thread")]
    async fn continuation_settlement_contention_records_statement_failure() {
        let (directory, setup_repo, _) = open_workflow_repo_pair().await;
        let created = setup_repo
            .accept_authoritative_turn(&input("conv-a", "continuation-contention", 9))
            .await
            .established()
            .expect("acceptance durability is established")
            .unwrap();
        let TurnOutcome::Created { turn_id, .. } = created.outcome else {
            panic!("expected created turn")
        };
        let operation_id = "continuation-contention-operation";
        let awaiting = ConvState::AwaitingContinuation {
            request: phoenix_core::domain::sm_state::ContinuationSummaryRequest {
                operation_id: operation_id.to_string(),
                rejected_tool_calls: Vec::new(),
                attempt: 1,
            },
        };
        sqlx::query("UPDATE conversations SET state = ?1, state_kind = ?2 WHERE id = 'conv-a'")
            .bind(serde_json::to_string(&awaiting).unwrap())
            .bind("awaiting_continuation")
            .execute(&setup_repo.pool)
            .await
            .unwrap();
        let completed = ConvState::ContextExhausted {
            summary: "durable summary".to_string(),
        };
        let content = crate::MessageContent::continuation("durable summary");
        let settlement = AtomicContinuationSettlementInput {
            conversation_id: "conv-a".to_string(),
            operation_id: operation_id.to_string(),
            message: crate::Message {
                origin: phoenix_core::domain::db_schema::InputOrigin::UnknownHistorical,
                message_id: format!("continuation-conv-a-{operation_id}"),
                conversation_id: "conv-a".to_string(),
                sequence_id: 1,
                message_type: content.message_type(),
                content,
                display_data: None,
                usage_data: None,
                created_at: phoenix_time::utc_now(),
            },
            completed_state: completed,
            state_updated_at: phoenix_time::utc_now(),
            command: TurnCommand::Complete {
                turn_id,
                expected_generation: 0,
            },
        };

        let path = directory.path().join("direct-turn.db");
        let contending_pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(
                SqliteConnectOptions::from_str(&format!("sqlite://{}", path.display()))
                    .unwrap()
                    .journal_mode(SqliteJournalMode::Wal)
                    .busy_timeout(std::time::Duration::ZERO),
            )
            .await
            .unwrap();
        let contending_repo = WorkflowRepository::new(contending_pool);
        let mut writer = setup_repo.pool.acquire().await.unwrap();
        sqlx::query("BEGIN IMMEDIATE")
            .execute(&mut *writer)
            .await
            .unwrap();

        let capture = EventCapture::default();
        let subscriber = tracing_subscriber::registry().with(capture.clone());
        let subscriber_guard = tracing::subscriber::set_default(subscriber);
        let error = contending_repo
            .settle_continuation_direct_turn_atomically(&settlement)
            .await
            .unwrap_err();
        sqlx::query("ROLLBACK").execute(&mut *writer).await.unwrap();

        assert!(matches!(error, DbError::Sqlx(_)));
        let events = capture.events();
        assert_eq!(events.len(), 1);
        assert_eq!(
            events[0].get("db_operation").map(String::as_str),
            Some("direct_turn.terminal_settlement")
        );
        assert_eq!(
            events[0].get("db_phase").map(String::as_str),
            Some("transaction_acquisition")
        );
        assert_eq!(
            events[0].get("db_sqlite_primary_code").map(String::as_str),
            Some("5")
        );
        assert_eq!(
            events[0].get("db_sqlite_extended_code").map(String::as_str),
            Some("5")
        );
        drop(subscriber_guard);

        assert_eq!(
            contending_repo
                .settle_continuation_direct_turn_atomically(&settlement)
                .await
                .unwrap(),
            crate::ContinuationCommitOutcome::Applied
        );
        assert_eq!(
            contending_repo
                .settle_continuation_direct_turn_atomically(&settlement)
                .await
                .unwrap(),
            crate::ContinuationCommitOutcome::Duplicate
        );
    }

    #[tokio::test(flavor = "current_thread")]
    async fn continuation_start_contention_is_admission_failure_then_exact_retry() {
        let (directory, setup_repo, _) = open_workflow_repo_pair().await;
        let created = setup_repo
            .accept_authoritative_turn(&input("conv-a", "continuation-start-contention", 10))
            .await
            .established()
            .expect("acceptance durability is established")
            .unwrap();
        let TurnOutcome::Created { turn_id, .. } = created.outcome else {
            panic!("expected created turn")
        };
        let operation_id = "continuation-start-contention-operation";
        sqlx::query("INSERT INTO coordinator_watches(source_product_conversation_id,enrolled_at_us) SELECT product_conversation_id,0 FROM conversations WHERE id = 'conv-a'")
            .execute(&setup_repo.pool)
            .await
            .unwrap();

        let requesting = ConvState::LlmRequesting { attempt: 1 };
        sqlx::query("UPDATE conversations SET state = ?1, state_kind = ?2 WHERE id = 'conv-a'")
            .bind(serde_json::to_string(&requesting).unwrap())
            .bind("llm_requesting")
            .execute(&setup_repo.pool)
            .await
            .unwrap();
        let target_state = ConvState::RecoverableContinuationFailure {
            failure: phoenix_core::domain::sm_state::RecoverableContinuationFailure {
                request: phoenix_core::domain::sm_state::ContinuationSummaryRequest {
                    operation_id: operation_id.to_string(),
                    rejected_tool_calls: Vec::new(),
                    attempt: 1,
                },
                error_kind: phoenix_core::domain::db_schema::ErrorKind::ServerError,
                message: "continuation start failed".to_string(),
            },
        };
        let content = crate::MessageContent::continuation("failed start summary");
        let settlement = AtomicContinuationSettlementInput {
            conversation_id: "conv-a".to_string(),
            operation_id: operation_id.to_string(),
            message: crate::Message {
                origin: phoenix_core::domain::db_schema::InputOrigin::UnknownHistorical,
                message_id: format!("continuation-conv-a-{operation_id}"),
                conversation_id: "conv-a".to_string(),
                sequence_id: 1,
                message_type: content.message_type(),
                content,
                display_data: None,
                usage_data: None,
                created_at: phoenix_time::utc_now(),
            },
            completed_state: target_state,
            state_updated_at: phoenix_time::utc_now(),
            command: TurnCommand::Fail {
                turn_id,
                expected_generation: 0,
                reason: "continuation start failed".to_string(),
            },
        };
        let path = directory.path().join("direct-turn.db");
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(
                SqliteConnectOptions::from_str(&format!("sqlite://{}", path.display()))
                    .unwrap()
                    .journal_mode(SqliteJournalMode::Wal)
                    .busy_timeout(std::time::Duration::ZERO),
            )
            .await
            .unwrap();
        let contending_repo = WorkflowRepository::new(pool);
        let mut writer = setup_repo.pool.acquire().await.unwrap();
        sqlx::query("BEGIN IMMEDIATE")
            .execute(&mut *writer)
            .await
            .unwrap();

        let capture = EventCapture::default();
        let subscriber = tracing_subscriber::registry().with(capture.clone());
        let subscriber_guard = tracing::subscriber::set_default(subscriber);
        assert!(matches!(
            contending_repo
                .settle_failed_continuation_start_atomically(&settlement)
                .await,
            Err(DbError::Sqlx(_))
        ));
        sqlx::query("ROLLBACK").execute(&mut *writer).await.unwrap();
        let events = capture.events();
        assert_eq!(events.len(), 1);
        assert_eq!(
            events[0].get("db_phase").map(String::as_str),
            Some("transaction_acquisition")
        );
        assert_eq!(
            events[0].get("db_sqlite_primary_code").map(String::as_str),
            Some("5")
        );
        assert_eq!(
            events[0].get("db_sqlite_extended_code").map(String::as_str),
            Some("5")
        );
        drop(subscriber_guard);

        assert_eq!(
            contending_repo
                .settle_failed_continuation_start_atomically(&settlement)
                .await
                .unwrap(),
            crate::ContinuationCommitOutcome::Applied
        );
        assert_eq!(
            contending_repo
                .settle_failed_continuation_start_atomically(&settlement)
                .await
                .unwrap(),
            crate::ContinuationCommitOutcome::Duplicate
        );
        let turn = contending_repo
            .load_authoritative_turn(turn_id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(turn.generation, 1);
        assert!(!turn.owns_conversation());
        assert!(matches!(
            turn.lifecycle,
            TurnLifecycle::Terminal {
                terminal: TurnTerminal::Failed { .. },
                ..
            }
        ));
        let persisted_state: String =
            sqlx::query_scalar("SELECT state FROM conversations WHERE id = 'conv-a'")
                .fetch_one(&contending_repo.pool)
                .await
                .unwrap();
        assert_eq!(
            serde_json::from_str::<ConvState>(&persisted_state).unwrap(),
            settlement.completed_state
        );
        assert_eq!(
            sqlx::query_scalar::<_, i64>(
                "SELECT COUNT(*) FROM coordinator_watch_events WHERE source_transcript_id = 'conv-a' AND terminal_kind = 'failed'"
            )
            .fetch_one(&contending_repo.pool)
            .await
            .unwrap(),
            1
        );
        assert_eq!(
            sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM messages WHERE message_id = ?1")
                .bind(&settlement.message.message_id)
                .fetch_one(&contending_repo.pool)
                .await
                .unwrap(),
            1
        );
    }

    #[tokio::test(flavor = "current_thread")]
    async fn legacy_continuation_reconciliation_records_admission_failure() {
        let (directory, setup_repo, _) = open_workflow_repo_pair().await;
        let awaiting = ConvState::AwaitingContinuation {
            request: phoenix_core::domain::sm_state::ContinuationSummaryRequest {
                operation_id: phoenix_core::domain::sm_state::LEGACY_CONTINUATION_OPERATION_ID
                    .to_string(),
                rejected_tool_calls: Vec::new(),
                attempt: 1,
            },
        };
        sqlx::query("UPDATE conversations SET state = ?1, state_kind = ?2 WHERE id = 'conv-a'")
            .bind(serde_json::to_string(&awaiting).unwrap())
            .bind("awaiting_continuation")
            .execute(&setup_repo.pool)
            .await
            .unwrap();
        let content = crate::MessageContent::continuation("legacy durable summary");
        sqlx::query(
            "INSERT INTO messages
             (message_id, conversation_id, sequence_id, message_type, content, created_at)
             VALUES ('legacy-continuation', 'conv-a', 1, 'continuation', ?1, ?2)",
        )
        .bind(serde_json::to_string(&content.to_stored_json()).unwrap())
        .bind(phoenix_time::utc_now().to_rfc3339())
        .execute(&setup_repo.pool)
        .await
        .unwrap();

        let path = directory.path().join("direct-turn.db");
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(
                SqliteConnectOptions::from_str(&format!("sqlite://{}", path.display()))
                    .unwrap()
                    .journal_mode(SqliteJournalMode::Wal)
                    .busy_timeout(std::time::Duration::ZERO),
            )
            .await
            .unwrap();
        let contending_repo = WorkflowRepository::new(pool);
        let mut writer = setup_repo.pool.acquire().await.unwrap();
        sqlx::query("BEGIN IMMEDIATE")
            .execute(&mut *writer)
            .await
            .unwrap();

        let capture = EventCapture::default();
        let subscriber = tracing_subscriber::registry().with(capture.clone());
        let _subscriber_guard = tracing::subscriber::set_default(subscriber);
        let error = contending_repo
            .reconcile_legacy_continuation_atomically("conv-a", phoenix_time::utc_now())
            .await
            .unwrap_err();
        sqlx::query("ROLLBACK").execute(&mut *writer).await.unwrap();

        assert!(matches!(error, DbError::Sqlx(_)));
        let events = capture.events();
        assert_eq!(events.len(), 1);
        assert_eq!(
            events[0].get("db_operation").map(String::as_str),
            Some("direct_turn.terminal_settlement")
        );
        assert_eq!(
            events[0].get("db_phase").map(String::as_str),
            Some("transaction_acquisition")
        );
        assert_eq!(
            events[0].get("db_sqlite_primary_code").map(String::as_str),
            Some("5")
        );
    }

    #[tokio::test]
    async fn terminal_runtime_rearm_is_exact_idempotent_and_fences_old_authority() {
        let repo = repo().await;
        let (turn_id, workflow_id) = created_turn(&repo, "rearm-exact", 12).await;
        let before = repo
            .load_authoritative_turn(turn_id)
            .await
            .unwrap()
            .unwrap();
        let claim = repo
            .claim_authoritative_turn(&claim_input(workflow_id, turn_id, 20))
            .await
            .unwrap();
        let old_authority = claim.authority.unwrap();
        repo.terminate_authoritative_turn(TurnCommand::Fail {
            turn_id,
            expected_generation: 0,
            reason: "context exhausted".into(),
        })
        .await
        .unwrap();
        let old_counts: (i64, i64, i64) = sqlx::query_as(
            "SELECT
                 (SELECT COUNT(*) FROM workflow_transitions WHERE workflow_id = ?1),
                 (SELECT COUNT(*) FROM workflow_effects WHERE workflow_id = ?1),
                 (SELECT COUNT(*) FROM workflow_attempts WHERE workflow_id = ?1)",
        )
        .bind(i64::try_from(workflow_id.0).unwrap())
        .fetch_one(&repo.pool)
        .await
        .unwrap();

        let input = RearmAuthoritativeTurnInput {
            turn_id,
            expected_generation: 1,
            rearmed_at: Timestamp(30),
        };
        let RearmAuthoritativeTurnOutcome::Rearmed { turn } = repo
            .rearm_terminal_runtime_direct_turn(&input)
            .await
            .unwrap()
        else {
            panic!("expected exact rearm")
        };
        assert_eq!(turn.id, before.id);
        assert_eq!(turn.conversation, before.conversation);
        assert_eq!(turn.client_key, before.client_key);
        assert_eq!(turn.prepared, before.prepared);
        assert_eq!(turn.materialization, Materialization::Unmaterialized);
        assert_eq!(turn.generation, 2);
        assert_eq!(
            turn.lifecycle,
            TurnLifecycle::Accepted {
                disposition: AcceptedDisposition::Runtime,
            }
        );
        assert!(matches!(
            repo.rearm_terminal_runtime_direct_turn(&input).await.unwrap(),
            RearmAuthoritativeTurnOutcome::ExactReplay { turn } if turn.generation == 2
        ));

        let rows: Vec<(i64, i64, String, String)> = sqlx::query_as(
            "SELECT e.effect_id, e.generation, e.kind, e.status
             FROM workflow_effects e WHERE e.workflow_id = ?1 ORDER BY e.effect_id",
        )
        .bind(i64::try_from(workflow_id.0).unwrap())
        .fetch_all(&repo.pool)
        .await
        .unwrap();
        assert_eq!(
            rows,
            vec![
                (1, 0, "deliver_runtime_turn".into(), "Invalidated".into()),
                (2, 2, "deliver_runtime_turn".into(), "Eligible".into()),
            ]
        );
        let new_counts: (i64, i64, i64) = sqlx::query_as(
            "SELECT
                 (SELECT COUNT(*) FROM workflow_transitions WHERE workflow_id = ?1),
                 (SELECT COUNT(*) FROM workflow_effects WHERE workflow_id = ?1),
                 (SELECT COUNT(*) FROM workflow_attempts WHERE workflow_id = ?1)",
        )
        .bind(i64::try_from(workflow_id.0).unwrap())
        .fetch_one(&repo.pool)
        .await
        .unwrap();
        assert_eq!(old_counts, (2, 1, 1));
        assert_eq!(new_counts, (3, 2, 1));
        let transition: (i64, i64, Vec<u8>) = sqlx::query_as(
            "SELECT transition_id, generation, event_payload
             FROM workflow_transitions WHERE workflow_id = ?1 ORDER BY to_version DESC LIMIT 1",
        )
        .bind(i64::try_from(workflow_id.0).unwrap())
        .fetch_one(&repo.pool)
        .await
        .unwrap();
        assert_eq!(
            transition.0,
            i64::try_from(DIRECT_TURN_REARMED_TRANSITION_ID).unwrap()
        );
        assert_eq!(transition.1, 2);
        assert_eq!(
            serde_json::from_slice::<direct_turn_profile::DirectTurnEvent>(&transition.2).unwrap(),
            direct_turn_profile::DirectTurnEvent::Rearmed {
                turn_id: turn_id.0,
                generation: 2,
            }
        );

        let fresh_claim = repo
            .claim_authoritative_turn(&claim_input(workflow_id, turn_id, 40))
            .await
            .unwrap();
        let fresh_authority = fresh_claim.authority.unwrap();
        assert_eq!(fresh_authority.effect_id, EffectId(2));
        assert_eq!(fresh_authority.generation, Generation(2));
        assert_eq!(fresh_authority.declared_workflow_version, Version(3));
        assert_eq!(
            repo.preflight_direct_turn_materialization(&PreflightDirectTurnMaterializationInput {
                turn_id,
                authority: old_authority,
                prepared: prepared_payload("message-conv-a-rearm-exact"),
                now: Timestamp(41),
            })
            .await
            .unwrap(),
            DirectTurnMaterializationEligibility::StaleAuthority
        );
    }

    #[tokio::test]
    async fn terminal_rearm_rejects_live_materialized_steering_stale_and_competing_owner() {
        let repo = repo().await;

        let (live_id, _) = created_turn(&repo, "rearm-live", 1).await;
        assert!(matches!(
            repo.rearm_terminal_runtime_direct_turn(&RearmAuthoritativeTurnInput {
                turn_id: live_id,
                expected_generation: 0,
                rearmed_at: Timestamp(10),
            })
            .await
            .unwrap(),
            RearmAuthoritativeTurnOutcome::Rejected(TurnConflict::RearmRequiresTerminal)
        ));

        let materialized = repo
            .accept_authoritative_turn(&input("conv-b", "rearm-materialized", 2))
            .await
            .established()
            .expect("acceptance durability is established")
            .unwrap();
        let TurnOutcome::Created {
            turn_id: materialized_id,
            ..
        } = materialized.outcome
        else {
            panic!("expected materialized turn")
        };
        let materialized_workflow = repo
            .workflow_id_for_turn(materialized_id)
            .await
            .unwrap()
            .unwrap();
        let materialized_claim = repo
            .claim_authoritative_turn(&claim_input(materialized_workflow, materialized_id, 15))
            .await
            .unwrap();
        repo.materialize_authoritative_turn(&materialize_input(
            materialized_id,
            materialized_claim.authority.unwrap(),
            1,
            1,
            "message-conv-b-rearm-materialized",
            16,
        ))
        .await
        .established()
        .unwrap();
        repo.terminate_authoritative_turn(TurnCommand::Fail {
            turn_id: materialized_id,
            expected_generation: 0,
            reason: "failed".into(),
        })
        .await
        .unwrap();
        assert!(matches!(
            repo.rearm_terminal_runtime_direct_turn(&RearmAuthoritativeTurnInput {
                turn_id: materialized_id,
                expected_generation: 1,
                rearmed_at: Timestamp(11),
            })
            .await
            .unwrap(),
            RearmAuthoritativeTurnOutcome::Rejected(TurnConflict::RearmRequiresUnmaterialized)
        ));

        repo.terminate_authoritative_turn(TurnCommand::Fail {
            turn_id: live_id,
            expected_generation: 0,
            reason: "failed".into(),
        })
        .await
        .unwrap();
        let competitor = repo
            .accept_authoritative_turn(&input("conv-a", "rearm-competitor", 3))
            .await
            .established()
            .expect("acceptance durability is established")
            .unwrap();
        let TurnOutcome::Created {
            turn_id: competitor_id,
            ..
        } = competitor.outcome
        else {
            panic!("expected competitor")
        };
        assert!(matches!(
            repo.rearm_terminal_runtime_direct_turn(&RearmAuthoritativeTurnInput {
                turn_id: live_id,
                expected_generation: 1,
                rearmed_at: Timestamp(12),
            })
            .await
            .unwrap(),
            RearmAuthoritativeTurnOutcome::Rejected(TurnConflict::RearmOwnerConflict { owner })
                if owner == competitor_id
        ));
        assert!(matches!(
            repo.rearm_terminal_runtime_direct_turn(&RearmAuthoritativeTurnInput {
                turn_id: live_id,
                expected_generation: 0,
                rearmed_at: Timestamp(13),
            })
            .await
            .unwrap(),
            RearmAuthoritativeTurnOutcome::Rejected(TurnConflict::StaleGeneration { actual: 1 })
        ));

        let steering = repo
            .accept_authoritative_turn(&input("conv-d", "rearm-steering", 4))
            .await
            .established()
            .expect("acceptance durability is established")
            .unwrap();
        let TurnOutcome::Created {
            turn_id: steering_id,
            ..
        } = steering.outcome
        else {
            panic!("expected steering fixture")
        };
        repo.terminate_authoritative_turn(TurnCommand::Fail {
            turn_id: steering_id,
            expected_generation: 0,
            reason: "failed".into(),
        })
        .await
        .unwrap();
        sqlx::query("UPDATE durable_turns SET disposition = 'Steering' WHERE turn_id = ?1")
            .bind(i64::try_from(steering_id.0).unwrap())
            .execute(&repo.pool)
            .await
            .unwrap();
        assert!(matches!(
            repo.rearm_terminal_runtime_direct_turn(&RearmAuthoritativeTurnInput {
                turn_id: steering_id,
                expected_generation: 1,
                rearmed_at: Timestamp(14),
            })
            .await
            .unwrap(),
            RearmAuthoritativeTurnOutcome::Rejected(TurnConflict::RearmRequiresRuntime)
        ));
    }

    #[tokio::test]
    async fn terminal_cas_advances_status_version_generation_and_transition_rows() {
        for (key, command, expected_status, expected_terminal) in [
            (
                "complete-status",
                TurnCommand::Complete {
                    turn_id: TurnAuthorityId(0),
                    expected_generation: 0,
                },
                "Completed",
                TurnTerminal::Completed,
            ),
            (
                "cancel-status",
                TurnCommand::Cancel {
                    turn_id: TurnAuthorityId(0),
                    expected_generation: 0,
                },
                "Cancelled",
                TurnTerminal::Cancelled,
            ),
            (
                "fail-status",
                TurnCommand::Fail {
                    turn_id: TurnAuthorityId(0),
                    expected_generation: 0,
                    reason: "boom".to_string(),
                },
                "Failed",
                TurnTerminal::Failed {
                    reason: "boom".to_string(),
                },
            ),
        ] {
            let repo = repo().await;
            let (turn_id, workflow_id) = created_turn(&repo, key, 12).await;
            let command = match command {
                TurnCommand::Complete { .. } => TurnCommand::Complete {
                    turn_id,
                    expected_generation: 0,
                },
                TurnCommand::Cancel { .. } => TurnCommand::Cancel {
                    turn_id,
                    expected_generation: 0,
                },
                TurnCommand::Fail { reason, .. } => TurnCommand::Fail {
                    turn_id,
                    expected_generation: 0,
                    reason,
                },
                TurnCommand::Accept { .. }
                | TurnCommand::CancelWithSource { .. }
                | TurnCommand::Materialize { .. }
                | TurnCommand::Rearm { .. } => unreachable!(),
            };
            let step = repo.terminate_authoritative_turn(command).await.unwrap();
            assert_eq!(
                step.outcome,
                TurnOutcome::Terminal {
                    generation: 1,
                    terminal: expected_terminal,
                    disposition: AcceptedDisposition::Runtime,
                }
            );
            assert_eq!(
                workflow_status_version_generation_transition_count(&repo, workflow_id).await,
                (expected_status.to_string(), 2, 1, 2)
            );
        }
    }

    #[tokio::test]
    async fn repository_refines_scoped_accept_replay_and_owner_release() {
        let repo = repo().await;
        let created = repo
            .accept_authoritative_turn(&input("conv-a", "same", 1))
            .await
            .established()
            .expect("acceptance durability is established")
            .unwrap();
        let TurnOutcome::Created { turn_id, .. } = created.outcome else {
            panic!("expected created turn")
        };
        let workflow_id = repo.workflow_id_for_turn(turn_id).await.unwrap().unwrap();
        assert_eq!(
            repo.list_discoverable_accepted_turns(&ConversationAuthority("conv-a".to_string()))
                .await
                .unwrap(),
            vec![(turn_id, workflow_id)]
        );
        assert!(matches!(
            repo.accept_authoritative_turn(&input("conv-a", "same", 1))
                .await
                .established()
                .expect("acceptance durability is established")
                .unwrap()
                .outcome,
            TurnOutcome::ExactReplay { .. }
        ));
        assert!(repo
            .accept_authoritative_turn(&input("conv-a", "other", 2))
            .await
            .established()
            .expect("acceptance durability is established")
            .is_err());
        assert!(repo
            .accept_authoritative_turn(&input("conv-b", "same", 1))
            .await
            .established()
            .expect("acceptance durability is established")
            .is_ok());
        repo.terminate_authoritative_turn(TurnCommand::Cancel {
            turn_id,
            expected_generation: 0,
        })
        .await
        .unwrap();
        let workflow_id = repo.workflow_id_for_turn(turn_id).await.unwrap().unwrap();
        let (workflow_status, effect_status): (String, String) = sqlx::query_as(
            "SELECT wf.status, e.status
             FROM workflows wf
             JOIN workflow_effects e ON e.workflow_id = wf.workflow_id
             WHERE wf.workflow_id = ?1",
        )
        .bind(i64::try_from(workflow_id.0).unwrap())
        .fetch_one(&repo.pool)
        .await
        .unwrap();
        assert_eq!(workflow_status, "Cancelled");
        assert_eq!(effect_status, "Invalidated");
        assert!(repo
            .accept_authoritative_turn(&input("conv-a", "other", 2))
            .await
            .established()
            .expect("acceptance durability is established")
            .is_ok());
    }

    #[tokio::test]
    async fn terminal_replay_is_idempotent_and_different_terminal_conflicts() {
        let repo = repo().await;
        let created = repo
            .accept_authoritative_turn(&input("conv-a", "terminal-replay", 10))
            .await
            .established()
            .expect("acceptance durability is established")
            .unwrap();
        let TurnOutcome::Created { turn_id, .. } = created.outcome else {
            panic!("expected created turn")
        };
        repo.terminate_authoritative_turn(TurnCommand::Cancel {
            turn_id,
            expected_generation: 0,
        })
        .await
        .unwrap();
        let replay = repo
            .terminate_authoritative_turn(TurnCommand::Cancel {
                turn_id,
                expected_generation: 0,
            })
            .await
            .unwrap();
        assert_eq!(
            replay,
            TurnStep {
                outcome: TurnOutcome::TerminalReplay {
                    turn_id,
                    generation: 1,
                    terminal: TurnTerminal::Cancelled,
                    disposition: AcceptedDisposition::Runtime,
                },
                owed_effects: Vec::new(),
            }
        );
        assert!(repo
            .terminate_authoritative_turn(TurnCommand::Complete {
                turn_id,
                expected_generation: 0,
            })
            .await
            .is_err());
    }

    #[tokio::test]
    async fn failed_terminal_exact_reason_replays_and_different_reason_conflicts() {
        let repo = repo().await;
        let (turn_id, workflow_id) = created_turn(&repo, "failed-replay", 13).await;
        repo.terminate_authoritative_turn(TurnCommand::Fail {
            turn_id,
            expected_generation: 0,
            reason: "exact".to_string(),
        })
        .await
        .unwrap();
        let replay = repo
            .terminate_authoritative_turn(TurnCommand::Fail {
                turn_id,
                expected_generation: 0,
                reason: "exact".to_string(),
            })
            .await
            .unwrap();
        assert_eq!(
            replay.outcome,
            TurnOutcome::TerminalReplay {
                turn_id,
                generation: 1,
                terminal: TurnTerminal::Failed {
                    reason: "exact".to_string(),
                },
                disposition: AcceptedDisposition::Runtime,
            }
        );
        assert!(repo
            .terminate_authoritative_turn(TurnCommand::Fail {
                turn_id,
                expected_generation: 0,
                reason: "different".to_string(),
            })
            .await
            .is_err());
        assert_eq!(
            workflow_status_version_generation_transition_count(&repo, workflow_id).await,
            ("Failed".to_string(), 2, 1, 2)
        );
    }

    #[tokio::test]
    async fn competing_projected_settlement_cannot_consume_sourced_stop_obligation() {
        use phoenix_workflow::CancellationSource;

        let repo = repo().await;
        let (turn_id, workflow_id) = created_turn(&repo, "protected-stop", 14).await;
        let source = CancellationSource::OwnerAuthenticatedStop;
        let terminal = TurnTerminal::CancelledWithSource { source };
        let projection = PersistedConversationProjection {
            state: ConvState::Idle,
            state_updated_at: phoenix_time::utc_now(),
        };
        repo.persist_terminal_obligation(&DirectTurnTerminalObligationInput {
            turn_id,
            expected_generation: 0,
            terminal: terminal.clone(),
            projection: projection.clone(),
            response_message_id: None,
        })
        .await
        .unwrap();
        let before = workflow_status_version_generation_transition_count(&repo, workflow_id).await;
        let conversation = ConversationAuthority("conv-a".into());
        let matching = TurnCommand::CancelWithSource {
            turn_id,
            expected_generation: 0,
            source,
        };
        for (command, projection) in [
            (
                TurnCommand::Complete {
                    turn_id,
                    expected_generation: 0,
                },
                Some(projection.clone()),
            ),
            (
                TurnCommand::CancelWithSource {
                    turn_id,
                    expected_generation: 0,
                    source: CancellationSource::OwnerChannelStop,
                },
                Some(projection.clone()),
            ),
            (matching.clone(), None),
            (
                matching.clone(),
                Some(PersistedConversationProjection {
                    state: projection.state.clone(),
                    state_updated_at: projection.state_updated_at + chrono::Duration::seconds(1),
                }),
            ),
        ] {
            let result = repo
                .terminalize_authoritative_turn(&TerminalizeAuthoritativeTurnInput {
                    command,
                    projection,
                    provider_replay_settlement:
                        phoenix_core::domain::provider_replay::ProviderReplaySettlement::Preserve,
                })
                .await;
            assert!(
                matches!(result, Err(DbError::Serialization(message)) if message.contains("conflicts with established terminal obligation"))
            );
            assert_eq!(
                workflow_status_version_generation_transition_count(&repo, workflow_id).await,
                before
            );
        }
        let owed = repo
            .load_active_terminal_obligation(&conversation)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(owed.turn_id, turn_id);
        assert_eq!(owed.terminal, terminal);
        assert_eq!(owed.expected_generation, 0);
        assert!(projections_match(&owed.projection, &projection));
        let result = repo
            .terminalize_authoritative_turn(&TerminalizeAuthoritativeTurnInput {
                command: matching,
                projection: Some(owed.projection.clone()),
                provider_replay_settlement:
                    phoenix_core::domain::provider_replay::ProviderReplaySettlement::Preserve,
            })
            .await
            .unwrap();
        assert!(
            matches!(result.outcome, TurnOutcome::Terminal { terminal: actual, generation: 1, .. } if actual == terminal)
        );
        assert_eq!(
            repo.probe_terminal_projection(&owed).await.unwrap(),
            TerminalProjectionProbe::Current
        );
        let remaining: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM direct_turn_terminal_obligations")
                .fetch_one(&repo.pool)
                .await
                .unwrap();
        assert_eq!(remaining, 0);
    }

    #[tokio::test]
    async fn exact_cancellation_source_survives_reload_and_conflicting_requests() {
        use phoenix_workflow::CancellationSource;
        for terminal in [
            TurnTerminal::CancelledWithSource {
                source: CancellationSource::OwnerAuthenticatedStop,
            },
            TurnTerminal::CancelledWithSource {
                source: CancellationSource::RuntimeToolCycleCap,
            },
            TurnTerminal::Cancelled,
            TurnTerminal::Completed,
        ] {
            let db = Database::open_in_memory().await.unwrap();
            let conv = db
                .create_conversation("conv-a", "A", "/tmp", true, None, None)
                .await
                .unwrap();
            db.watch_product_conversation(&conv.product_conversation_id)
                .await
                .unwrap();
            let repo = db.workflow_repository();
            let (turn_id, _) = created_turn(&repo, "source", 14).await;
            let stale = repo
                .terminate_authoritative_turn(TurnCommand::CancelWithSource {
                    turn_id,
                    expected_generation: 42,
                    source: CancellationSource::OwnerChannelStop,
                })
                .await;
            assert!(matches!(
                stale,
                Err(DbError::DirectTurnConflict(
                    TurnConflict::StaleGeneration { .. }
                ))
            ));
            assert!(db
                .pending_coordinator_watch_events(16)
                .await
                .unwrap()
                .is_empty());
            let command = match &terminal {
                TurnTerminal::CancelledWithSource { source } => TurnCommand::CancelWithSource {
                    turn_id,
                    expected_generation: 0,
                    source: *source,
                },
                TurnTerminal::Cancelled => TurnCommand::Cancel {
                    turn_id,
                    expected_generation: 0,
                },
                TurnTerminal::Completed => TurnCommand::Complete {
                    turn_id,
                    expected_generation: 0,
                },
                TurnTerminal::Failed { .. } => unreachable!(),
            };
            let winning = repo
                .terminate_authoritative_turn(command.clone())
                .await
                .unwrap();
            assert!(
                matches!(winning.outcome, TurnOutcome::Terminal { terminal: actual, .. } if actual == terminal)
            );
            let late = repo
                .terminate_authoritative_turn(TurnCommand::Cancel {
                    turn_id,
                    expected_generation: 0,
                })
                .await;
            match &terminal {
                TurnTerminal::CancelledWithSource { source } => assert!(matches!(
                    late.unwrap().outcome,
                    TurnOutcome::TerminalReplay { terminal: TurnTerminal::CancelledWithSource { source: actual }, .. }
                        if actual == *source
                )),
                TurnTerminal::Cancelled => assert!(matches!(
                    late.unwrap().outcome,
                    TurnOutcome::TerminalReplay {
                        terminal: TurnTerminal::Cancelled,
                        ..
                    }
                )),
                TurnTerminal::Completed => assert!(matches!(
                    late,
                    Err(DbError::DirectTurnConflict(TurnConflict::AlreadyTerminal))
                )),
                TurnTerminal::Failed { .. } => unreachable!(),
            }
            if let TurnTerminal::CancelledWithSource { source } = &terminal {
                let conflicting_source = match *source {
                    CancellationSource::OwnerAuthenticatedStop => {
                        CancellationSource::OwnerChannelStop
                    }
                    CancellationSource::OwnerChannelStop
                    | CancellationSource::RuntimeToolCycleCap => {
                        CancellationSource::OwnerAuthenticatedStop
                    }
                };
                let conflict = repo
                    .terminate_authoritative_turn(TurnCommand::CancelWithSource {
                        turn_id,
                        expected_generation: 0,
                        source: conflicting_source,
                    })
                    .await;
                assert!(matches!(
                    conflict,
                    Err(DbError::DirectTurnConflict(TurnConflict::AlreadyTerminal))
                ));
            }
            let replay = repo.terminate_authoritative_turn(command).await.unwrap();
            assert!(
                matches!(replay.outcome, TurnOutcome::TerminalReplay { terminal: actual, .. } if actual == terminal)
            );
            let events = db.pending_coordinator_watch_events(16).await.unwrap();
            assert_eq!(events.len(), 1);
            let expected = match terminal {
                TurnTerminal::CancelledWithSource { source } => {
                    crate::WatchOutcome::CancelledWithSource { source }
                }
                TurnTerminal::Cancelled => crate::WatchOutcome::Cancelled,
                TurnTerminal::Completed => crate::WatchOutcome::Completed,
                TurnTerminal::Failed { .. } => unreachable!(),
            };
            assert_eq!(events[0].outcome, expected);
            let loaded = db
                .coordinator_watch_event_presentations(&[events[0].event_id.clone()])
                .await
                .unwrap();
            assert_eq!(loaded[&events[0].event_id].outcome, expected);
        }
    }

    #[tokio::test]
    async fn after_commit_terminal_retry_replays_without_second_write() {
        let repo = repo().await;
        let (turn_id, workflow_id) = created_turn(&repo, "terminal-after-replay", 14).await;
        assert!(repo
            .terminate_authoritative_turn_at_cut(
                TurnCommand::Complete {
                    turn_id,
                    expected_generation: 0,
                },
                TransactionCut::AfterCommit,
            )
            .await
            .is_err());
        let retry = repo
            .terminate_authoritative_turn(TurnCommand::Complete {
                turn_id,
                expected_generation: 0,
            })
            .await
            .unwrap();
        assert!(matches!(retry.outcome, TurnOutcome::TerminalReplay { .. }));
        assert_eq!(
            workflow_status_version_generation_transition_count(&repo, workflow_id).await,
            ("Completed".to_string(), 2, 1, 2)
        );
    }

    #[tokio::test]
    async fn terminal_cas_marks_active_attempts_authority_lost_removes_lease_and_invalidates_effect(
    ) {
        let repo = repo().await;
        let (turn_id, workflow_id) = created_turn(&repo, "authority-lost", 15).await;
        let attempt = repo
            .begin_attempt(&crate::workflow::BeginAttemptInput {
                workflow_id,
                effect_id: phoenix_workflow::EffectId(DIRECT_TURN_EFFECT_ID),
                attempt_id: phoenix_workflow::AttemptId(77),
                process_incarnation: phoenix_workflow::ProcessIncarnation(1),
                now: phoenix_workflow::Timestamp(1),
                lease_until: Some(phoenix_workflow::LeaseExpiry(99)),
            })
            .await
            .unwrap();
        let authority = attempt.authority.unwrap();
        repo.record_observation(&crate::workflow::RecordObservationInput {
            authority,
            observation_id: 1,
            now: phoenix_workflow::Timestamp(2),
            observed_at: phoenix_workflow::Timestamp(2),
            observation_codec: local_codec(&direct_turn_profile::intent_codec()),
            observation_payload: b"{}".to_vec(),
        })
        .await
        .unwrap();
        repo.terminate_authoritative_turn(TurnCommand::Cancel {
            turn_id,
            expected_generation: 0,
        })
        .await
        .unwrap();
        let (attempt_status, lease_count, effect_status): (String, i64, String) = sqlx::query_as(
            "SELECT a.status,
                    (SELECT COUNT(*) FROM workflow_reclaimable_leases l WHERE l.workflow_id = a.workflow_id),
                    e.status
             FROM workflow_attempts a
             JOIN workflow_effects e ON e.workflow_id = a.workflow_id AND e.effect_id = a.effect_id
             WHERE a.workflow_id = ?1 AND a.attempt_id = ?2",
        )
        .bind(i64::try_from(workflow_id.0).unwrap())
        .bind(77_i64)
        .fetch_one(&repo.pool)
        .await
        .unwrap();
        assert_eq!(attempt_status, "AuthorityLost");
        assert_eq!(lease_count, 0);
        assert_eq!(effect_status, "Invalidated");
    }

    #[tokio::test]
    async fn concurrent_terminal_allows_single_winner_and_loser_replays() {
        let repo = repo().await;
        let (turn_id, workflow_id) = created_turn(&repo, "concurrent-terminal", 16).await;
        let left_repo = repo.clone();
        let right_repo = repo.clone();
        let left = tokio::spawn(async move {
            left_repo
                .terminate_authoritative_turn(TurnCommand::Cancel {
                    turn_id,
                    expected_generation: 0,
                })
                .await
                .unwrap()
        });
        let right = tokio::spawn(async move {
            right_repo
                .terminate_authoritative_turn(TurnCommand::Cancel {
                    turn_id,
                    expected_generation: 0,
                })
                .await
                .unwrap()
        });
        let outcomes = [left.await.unwrap().outcome, right.await.unwrap().outcome];
        assert_eq!(
            outcomes
                .iter()
                .filter(|outcome| matches!(outcome, TurnOutcome::Terminal { .. }))
                .count(),
            1
        );
        assert_eq!(
            outcomes
                .iter()
                .filter(|outcome| matches!(outcome, TurnOutcome::TerminalReplay { .. }))
                .count(),
            1
        );
        assert_eq!(
            workflow_status_version_generation_transition_count(&repo, workflow_id).await,
            ("Cancelled".to_string(), 2, 1, 2)
        );
    }

    #[tokio::test]
    async fn acceptance_allows_same_client_message_identity_in_other_conversation() {
        let repo = repo().await;
        sqlx::query(
            "INSERT INTO messages
             (message_id, conversation_id, sequence_id, message_type, content, created_at)
             VALUES (?1, 'conv-b', 1, 'user', '[]', '2025-01-01T00:00:00Z')",
        )
        .bind(canonical_message_id(
            "conv-b",
            "message-conv-a-cross-conversation",
        ))
        .execute(&repo.pool)
        .await
        .unwrap();

        let step = repo
            .accept_authoritative_turn(&input("conv-a", "cross-conversation", 11))
            .await
            .established()
            .expect("acceptance durability is established")
            .unwrap();
        assert!(matches!(step.outcome, TurnOutcome::Created { .. }));
        assert_eq!(
            sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM durable_turns")
                .fetch_one(&repo.pool)
                .await
                .unwrap(),
            1
        );
    }

    #[tokio::test]
    async fn schema_rejects_cross_conversation_canonical_message() {
        let repo = repo().await;
        let created = repo
            .accept_authoritative_turn(&input("conv-a", "schema", 11))
            .await
            .established()
            .expect("acceptance durability is established")
            .unwrap();
        let TurnOutcome::Created { turn_id, .. } = created.outcome else {
            panic!("expected created turn")
        };
        sqlx::query(
            "INSERT INTO messages
             (message_id, conversation_id, sequence_id, message_type, content, created_at)
             VALUES (?1, 'conv-b', 1, 'user', '[]', '2025-01-01T00:00:00Z')",
        )
        .bind(canonical_message_id("conv-b", "foreign-message"))
        .execute(&repo.pool)
        .await
        .unwrap();
        assert!(sqlx::query(
            "UPDATE durable_turns SET canonical_message_id = ?2, materialized = 1 WHERE turn_id = ?1",
        )
        .bind(i64::try_from(turn_id.0).unwrap())
        .bind(canonical_message_id("conv-b", "foreign-message"))
        .execute(&repo.pool)
        .await
        .is_err());
    }

    #[tokio::test]
    async fn deleting_authoritative_turn_deletes_owned_workflow_and_effects() {
        let repo = repo().await;
        let created = repo
            .accept_authoritative_turn(&input("conv-a", "delete", 4))
            .await
            .established()
            .expect("acceptance durability is established")
            .unwrap();
        let TurnOutcome::Created { turn_id, .. } = created.outcome else {
            panic!("expected created turn")
        };
        let workflow_id = repo.workflow_id_for_turn(turn_id).await.unwrap().unwrap();
        sqlx::query("DELETE FROM durable_turns WHERE turn_id = ?1")
            .bind(i64::try_from(turn_id.0).unwrap())
            .execute(&repo.pool)
            .await
            .unwrap();
        let workflow_count: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM workflows WHERE workflow_id = ?1")
                .bind(i64::try_from(workflow_id.0).unwrap())
                .fetch_one(&repo.pool)
                .await
                .unwrap();
        assert_eq!(workflow_count, 0);
    }

    #[tokio::test]
    async fn accept_creates_atomic_workflow_child_effect_and_relation() {
        let repo = repo().await;
        let created = repo
            .accept_authoritative_turn(&input("conv-a", "runtime", 9))
            .await
            .established()
            .expect("acceptance durability is established")
            .unwrap();
        let TurnOutcome::Created { turn_id, .. } = created.outcome else {
            panic!("expected created turn")
        };
        let workflow_id = repo.workflow_id_for_turn(turn_id).await.unwrap().unwrap();

        let effect_count: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM workflow_effects WHERE workflow_id = ?1 AND effect_id = 1 AND status = 'Eligible'",
        )
        .bind(i64::try_from(workflow_id.0).unwrap())
        .fetch_one(&repo.pool)
        .await
        .unwrap();
        assert_eq!(effect_count, 1);

        let discoverable = repo
            .list_discoverable_accepted_turns(&ConversationAuthority("conv-a".to_string()))
            .await
            .unwrap();
        assert_eq!(discoverable, vec![(turn_id, workflow_id)]);
    }

    #[tokio::test]
    async fn global_discovery_is_bounded_cursor_ordered_and_filters_materialized_terminal_steering()
    {
        let repo = repo().await;
        let first = repo
            .accept_authoritative_turn(&input("conv-a", "first", 21))
            .await
            .established()
            .expect("acceptance durability is established")
            .unwrap();
        let TurnOutcome::Created {
            turn_id: first_id, ..
        } = first.outcome
        else {
            panic!("expected first runtime turn")
        };
        let first_workflow = repo.workflow_id_for_turn(first_id).await.unwrap().unwrap();
        let second = repo
            .accept_authoritative_turn(&input("conv-b", "second", 22))
            .await
            .established()
            .expect("acceptance durability is established")
            .unwrap();
        let TurnOutcome::Created {
            turn_id: second_id, ..
        } = second.outcome
        else {
            panic!("expected second runtime turn")
        };
        let second_workflow = repo.workflow_id_for_turn(second_id).await.unwrap().unwrap();
        let materialized = repo
            .accept_authoritative_turn(&input("conv-c", "materialized", 23))
            .await
            .established()
            .expect("acceptance durability is established")
            .unwrap();
        let TurnOutcome::Created {
            turn_id: materialized_id,
            ..
        } = materialized.outcome
        else {
            panic!("expected materialized runtime turn")
        };
        let materialized_workflow = repo
            .workflow_id_for_turn(materialized_id)
            .await
            .unwrap()
            .unwrap();
        let materialized_claim = repo
            .claim_authoritative_turn(&claim_input(materialized_workflow, materialized_id, 100))
            .await
            .unwrap();
        repo.materialize_authoritative_turn(&materialize_input(
            materialized_id,
            materialized_claim.authority.unwrap(),
            100,
            100,
            "message-conv-c-materialized",
            100,
        ))
        .await
        .established()
        .expect("classified direct-turn materialization");

        let first_page = repo
            .list_discoverable_accepted_runtime_direct_turns(None, 1)
            .await
            .unwrap();
        assert_eq!(
            first_page
                .candidates
                .iter()
                .map(|row| (row.turn_id, row.workflow_id, row.conversation.0.as_str()))
                .collect::<Vec<_>>(),
            vec![(first_id, first_workflow, "conv-a")]
        );
        let second_page = repo
            .list_discoverable_accepted_runtime_direct_turns(
                Some(DirectTurnDiscoveryCursor {
                    turn_id: first_id,
                    workflow_id: first_workflow,
                }),
                10,
            )
            .await
            .unwrap();
        assert_eq!(
            second_page
                .candidates
                .iter()
                .map(|row| (row.turn_id, row.workflow_id, row.conversation.0.as_str()))
                .collect::<Vec<_>>(),
            vec![(second_id, second_workflow, "conv-b")]
        );
        assert!(repo
            .list_discoverable_accepted_runtime_direct_turns(None, 0)
            .await
            .unwrap()
            .candidates
            .is_empty());
    }

    #[tokio::test]
    async fn discovery_work_does_not_grow_with_settled_turns() {
        use std::sync::atomic::{AtomicU64, Ordering};
        let repo = repo().await;
        let accepted = repo
            .accept_authoritative_turn(&input("conv-a", "live", 21))
            .await
            .established()
            .expect("acceptance durability is established")
            .unwrap();
        let TurnOutcome::Created { turn_id, .. } = accepted.outcome else {
            panic!("expected runtime turn")
        };
        let mut steps_by_history = Vec::new();
        for settled in [10_i64, 1_000] {
            let mut connection = repo.pool.acquire().await.unwrap();
            sqlx::query("PRAGMA foreign_keys = OFF")
                .execute(&mut *connection)
                .await
                .unwrap();
            sqlx::query(
                "WITH RECURSIVE n(i) AS (VALUES(1) UNION ALL SELECT i + 1 FROM n WHERE i < ?1)
                 INSERT OR IGNORE INTO durable_turns (
                     turn_id, workflow_id, conversation_id, client_turn_key, prepared_fingerprint,
                     prepared_payload, disposition, generation, terminal_kind, owns_conversation
                 ) SELECT 1000000 + i, 1000000 + i, 'conv-a', 'settled-' || i, 'fingerprint',
                          zeroblob(4096), 'Runtime', 1, 'Completed', 0 FROM n",
            )
            .bind(settled)
            .execute(&mut *connection)
            .await
            .unwrap();
            let rows: i64 = sqlx::query_scalar(
                "SELECT COUNT(*) FROM durable_turns WHERE terminal_kind = 'Completed'",
            )
            .fetch_one(&mut *connection)
            .await
            .unwrap();
            assert_eq!(rows, settled);
            let steps = std::sync::Arc::new(AtomicU64::new(0));
            let observed = std::sync::Arc::clone(&steps);
            connection
                .lock_handle()
                .await
                .unwrap()
                .set_progress_handler(1, move || {
                    observed.fetch_add(1, Ordering::Relaxed);
                    true
                });
            drop(connection);
            let page = repo
                .list_discoverable_accepted_runtime_direct_turns(None, 64)
                .await
                .unwrap();
            repo.pool
                .acquire()
                .await
                .unwrap()
                .lock_handle()
                .await
                .unwrap()
                .remove_progress_handler();
            assert_eq!(
                page.candidates
                    .iter()
                    .map(|row| row.turn_id)
                    .collect::<Vec<_>>(),
                vec![turn_id]
            );
            steps_by_history.push(steps.load(Ordering::Relaxed));
        }
        assert!(
            steps_by_history[0] > 0 && steps_by_history[1] <= steps_by_history[0] + 64,
            "discovery work grew with settled turns: {steps_by_history:?} VM steps"
        );
    }

    #[tokio::test]
    async fn every_live_runtime_turn_owns_its_conversation() {
        let repo = repo().await;
        repo.accept_authoritative_turn(&input("conv-a", "live", 21))
            .await
            .established()
            .expect("acceptance durability is established")
            .unwrap();
        for (conversation, disposition, terminal, owns, allowed) in [
            ("conv-b", "Runtime", None, 1, true),
            ("conv-c", "Runtime", None, 0, false),
            ("conv-c", "Runtime", Some("Completed"), 1, false),
            ("conv-c", "Runtime", Some("Completed"), 0, true),
            ("conv-c", "Steering", None, 1, false),
            ("conv-c", "Steering", None, 0, true),
        ] {
            let mut connection = repo.pool.acquire().await.unwrap();
            sqlx::query("PRAGMA foreign_keys = OFF")
                .execute(&mut *connection)
                .await
                .unwrap();
            let inserted = sqlx::query(
                "INSERT INTO durable_turns (
                     workflow_id, conversation_id, client_turn_key, prepared_fingerprint,
                     prepared_payload, disposition, generation, terminal_kind, owns_conversation
                 ) SELECT 1 + MAX(workflow_id), ?1, 'key-' || hex(randomblob(8)), 'fingerprint',
                          x'00', ?2, 1, ?3, ?4 FROM durable_turns",
            )
            .bind(conversation)
            .bind(disposition)
            .bind(terminal)
            .bind(owns)
            .execute(&mut *connection)
            .await;
            assert_eq!(
                inserted.is_ok(),
                allowed,
                "{disposition} {terminal:?} owns={owns}: {inserted:?}"
            );
        }
    }

    #[tokio::test]
    async fn global_discovery_uses_authoritative_live_leaf_despite_archived_drift() {
        let repo = repo().await;
        let db = Database::from_pool_for_tests(repo.pool.clone(), ":memory:".into());
        db.update_conversation_state(
            "conv-a",
            &ConvState::ContextExhausted {
                summary: "full".into(),
            },
        )
        .await
        .unwrap();
        let crate::ContinueOutcome::Created(leaf) =
            db.continue_conversation("conv-a").await.unwrap()
        else {
            panic!("continuation created");
        };
        sqlx::query("UPDATE conversations SET archived = 1 WHERE id IN ('conv-a', ?1)")
            .bind(&leaf.id)
            .execute(&repo.pool)
            .await
            .unwrap();
        let predecessor = repo
            .accept_authoritative_turn(&input("conv-a", "old", 31))
            .await
            .established()
            .expect("acceptance durability is established")
            .unwrap();
        let leaf = repo
            .accept_authoritative_turn(&input(&leaf.id, "live", 32))
            .await
            .established()
            .expect("acceptance durability is established")
            .unwrap();
        let TurnOutcome::Created {
            turn_id: predecessor_id,
            ..
        } = predecessor.outcome
        else {
            panic!("created predecessor")
        };
        let TurnOutcome::Created {
            turn_id: leaf_id, ..
        } = leaf.outcome
        else {
            panic!("created leaf")
        };

        let candidates = repo
            .list_discoverable_accepted_runtime_direct_turns(None, 10)
            .await
            .unwrap()
            .candidates;
        assert!(!candidates.iter().any(|row| row.turn_id == predecessor_id));
        assert_eq!(
            candidates
                .iter()
                .filter(|row| row.turn_id == leaf_id)
                .count(),
            1
        );
    }

    #[tokio::test]
    async fn restarted_worker_discovers_accepted_subordinate_direct_turn() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("subordinate-recovery.db");
        let db = Database::open_migrated_for_test(path.to_str().unwrap())
            .await
            .unwrap();
        db.create_conversation("conv-a", "A", "/tmp", true, None, None)
            .await
            .unwrap();
        let parent = db.get_conversation("conv-a").await.unwrap();
        db.create_subagent_conversation(
            "conv-a-subordinate",
            "conv-a-subordinate",
            "/tmp",
            "conv-a",
            "test-model",
            &crate::ConvMode::Direct,
            phoenix_core::llm_language::LlmLanguage::default(),
            parent.attached_work_scope_id.as_ref(),
            crate::SubAgentExecution {
                connection: "mock",
                effort: None,
                persona: None,
            },
        )
        .await
        .unwrap();
        let accepted = db
            .workflow_repository()
            .accept_authoritative_turn(&input("conv-a-subordinate", "subordinate", 33))
            .await
            .established()
            .expect("acceptance durability is established")
            .unwrap();
        let TurnOutcome::Created { turn_id, .. } = accepted.outcome else {
            panic!("created subordinate turn")
        };

        drop(db);
        let restarted = Database::open(path.to_str().unwrap()).await.unwrap();
        let candidates = restarted
            .workflow_repository()
            .list_discoverable_accepted_runtime_direct_turns(None, 10)
            .await
            .unwrap()
            .candidates;
        assert_eq!(
            candidates
                .iter()
                .filter(|candidate| candidate.turn_id == turn_id)
                .map(|candidate| candidate.conversation.0.as_str())
                .collect::<Vec<_>>(),
            vec!["conv-a-subordinate"],
        );
    }

    #[tokio::test]
    async fn concurrent_direct_turns_on_different_scoped_keys_allocate_distinct_ids() {
        let (_dir, first, second) = open_workflow_repo_pair().await;
        let left_input = input("conv-a", "left", 51);
        let right_input = input("conv-b", "right", 52);
        let (left, right) = tokio::join!(
            async { first.accept_authoritative_turn(&left_input).await },
            async { second.accept_authoritative_turn(&right_input).await }
        );
        let left = left
            .established()
            .expect("acceptance durability is established");
        let right = right
            .established()
            .expect("acceptance durability is established");
        let TurnOutcome::Created {
            turn_id: left_id, ..
        } = left.unwrap().outcome
        else {
            panic!("expected left creation")
        };
        let TurnOutcome::Created {
            turn_id: right_id, ..
        } = right.unwrap().outcome
        else {
            panic!("expected right creation")
        };
        let left_workflow = first.workflow_id_for_turn(left_id).await.unwrap().unwrap();
        let right_workflow = first.workflow_id_for_turn(right_id).await.unwrap().unwrap();

        assert_ne!(left_id, right_id);
        assert_ne!(left_workflow, right_workflow);
    }

    #[tokio::test]
    async fn concurrent_direct_turns_on_same_scoped_key_converge_to_created_and_exact_replay() {
        let (_dir, first, second) = open_workflow_repo_pair().await;
        let direct_input = input("conv-a", "same-concurrent", 61);
        let (left, right) = tokio::join!(
            async { first.accept_authoritative_turn(&direct_input).await },
            async { second.accept_authoritative_turn(&direct_input).await }
        );
        let left = left
            .established()
            .expect("acceptance durability is established");
        let right = right
            .established()
            .expect("acceptance durability is established");
        let left = left.unwrap().outcome;
        let right = right.unwrap().outcome;
        let created = [left.clone(), right.clone()]
            .into_iter()
            .filter(|outcome| matches!(outcome, TurnOutcome::Created { .. }))
            .count();
        let replay = [left, right]
            .into_iter()
            .filter(|outcome| matches!(outcome, TurnOutcome::ExactReplay { .. }))
            .count();

        assert_eq!(created, 1);
        assert_eq!(replay, 1);
    }

    #[tokio::test]
    async fn claim_establishment_classifies_before_and_after_commit_cuts() {
        let repo = repo().await;
        let created = repo
            .accept_authoritative_turn(&input("conv-a", "claim-cuts", 7))
            .await
            .established()
            .expect("acceptance durability is established")
            .unwrap();
        let TurnOutcome::Created { turn_id, .. } = created.outcome else {
            panic!("expected created turn")
        };
        let workflow_id = repo.workflow_id_for_turn(turn_id).await.unwrap().unwrap();
        let claim = claim_input(workflow_id, turn_id, 20);

        assert!(matches!(
            repo.establish_authoritative_turn_claim_at_cut(&claim, TransactionCut::BeforeCommit)
                .await,
            ClaimAuthoritativeTurnEstablishment::KnownNotCommitted(_)
        ));
        assert!(repo
            .list_attempts(workflow_id, EffectId(DIRECT_TURN_EFFECT_ID))
            .await
            .unwrap()
            .is_empty());

        let established = repo
            .establish_authoritative_turn_claim_at_cut(&claim, TransactionCut::AfterCommit)
            .await;
        let ClaimAuthoritativeTurnEstablishment::Established(established) = established else {
            panic!("after-commit acknowledgement loss must adopt exact claim")
        };
        assert_eq!(established.outcome, ClaimOutcome::Started);
        let attempts = repo
            .list_attempts(workflow_id, EffectId(DIRECT_TURN_EFFECT_ID))
            .await
            .unwrap();
        assert_eq!(attempts.len(), 1);
        assert_eq!(attempts[0].authority, established.authority.unwrap());
    }

    #[tokio::test]
    async fn claim_contention_and_expired_reclaim_are_deterministic() {
        let repo = repo().await;
        let created = repo
            .accept_authoritative_turn(&input("conv-a", "claim", 7))
            .await
            .established()
            .expect("acceptance durability is established")
            .unwrap();
        let TurnOutcome::Created { turn_id, .. } = created.outcome else {
            panic!("expected created turn")
        };
        let workflow_id = repo.workflow_id_for_turn(turn_id).await.unwrap().unwrap();

        let first = repo
            .claim_authoritative_turn(&claim_input(workflow_id, turn_id, 20))
            .await
            .unwrap();
        assert_eq!(first.outcome, ClaimOutcome::Started);
        let second = repo
            .claim_authoritative_turn(&claim_input(workflow_id, turn_id, 21))
            .await
            .unwrap();
        assert_eq!(second.outcome, ClaimOutcome::AuthorityConflict);

        let reclaimed = repo
            .claim_authoritative_turn(&ClaimAuthoritativeTurnInput {
                turn_id,
                workflow_id,
                process_incarnation: ProcessIncarnation(40),
                now: Timestamp(40),
                lease_until: LeaseExpiry(50),
            })
            .await
            .unwrap();
        assert_eq!(reclaimed.outcome, ClaimOutcome::Started);
        let attempts = repo
            .list_attempts(workflow_id, EffectId(DIRECT_TURN_EFFECT_ID))
            .await
            .unwrap();
        assert_eq!(attempts.len(), 2);
        assert_eq!(attempts[0].status, AttemptStatus::AuthorityLost);
        assert_eq!(attempts[1].status, AttemptStatus::Begun);
    }

    #[tokio::test]
    async fn private_unbound_settlement_fences_reclaimed_and_materialized_turns() {
        {
            let repo = repo().await;
            let (turn_id, workflow_id) = created_turn(&repo, "private-fence", 7).await;
            sqlx::query("INSERT INTO private_project_followup_turns (turn_id) VALUES (?1)")
                .bind(i64::try_from(turn_id.0).unwrap())
                .execute(&repo.pool)
                .await
                .unwrap();
            let now = terminal_commit_timestamp().0;
            let old = repo
                .claim_authoritative_turn(&claim_input(workflow_id, turn_id, now))
                .await
                .unwrap()
                .authority
                .unwrap();
            let current = repo
                .claim_authoritative_turn(&claim_input(workflow_id, turn_id, now + 11))
                .await
                .unwrap()
                .authority
                .unwrap();
            assert!(matches!(
                repo.cancel_unbound_private_followup(&CancelUnboundPrivateFollowupInput {
                    turn_id,
                    authority: old,
                })
                .await
                .unwrap(),
                CancelUnboundPrivateFollowupOutcome::StaleAuthority
            ));
            assert!(matches!(
                repo.cancel_unbound_private_followup(&CancelUnboundPrivateFollowupInput {
                    turn_id,
                    authority: current,
                })
                .await
                .unwrap(),
                CancelUnboundPrivateFollowupOutcome::Cancelled
            ));
        }
        let repo = repo().await;
        let (turn_id, workflow_id) = created_turn(&repo, "private-materialized", 8).await;
        sqlx::query("INSERT INTO private_project_followup_turns (turn_id) VALUES (?1)")
            .bind(i64::try_from(turn_id.0).unwrap())
            .execute(&repo.pool)
            .await
            .unwrap();
        let now = terminal_commit_timestamp().0;
        let authority = repo
            .claim_authoritative_turn(&claim_input(workflow_id, turn_id, now))
            .await
            .unwrap()
            .authority
            .unwrap();
        assert!(matches!(
            repo.materialize_authoritative_turn(&materialize_input(
                turn_id,
                authority.clone(),
                1,
                1,
                "message-conv-a-private-materialized",
                now,
            ))
            .await
            .established(),
            Some(MaterializeAuthoritativeTurnOutcome::Materialized(_))
        ));
        assert!(matches!(
            repo.cancel_unbound_private_followup(&CancelUnboundPrivateFollowupInput {
                turn_id,
                authority,
            })
            .await
            .unwrap(),
            CancelUnboundPrivateFollowupOutcome::Materialized
        ));
        let turn = repo
            .load_authoritative_turn(turn_id)
            .await
            .unwrap()
            .unwrap();
        assert!(matches!(turn.lifecycle, TurnLifecycle::Accepted { .. }));
    }

    #[tokio::test]
    async fn adopted_attempt_requires_exact_active_materialized_turn() {
        let repo = repo().await;
        let (turn_id, workflow_id) = created_turn(&repo, "adopted-fence", 7).await;
        let now = terminal_commit_timestamp().0;
        let old = repo
            .claim_authoritative_turn(&claim_input(workflow_id, turn_id, now))
            .await
            .unwrap()
            .authority
            .unwrap();
        let adopted = repo
            .claim_authoritative_turn(&claim_input(workflow_id, turn_id, now + 11))
            .await
            .unwrap()
            .authority
            .unwrap();
        assert!(!repo
            .adopted_direct_turn_attempt_is_active(turn_id, &adopted)
            .await
            .unwrap());
        assert!(matches!(
            repo.materialize_authoritative_turn(&materialize_input(
                turn_id,
                adopted.clone(),
                1,
                1,
                "message-conv-a-adopted-fence",
                now + 11,
            ))
            .await
            .established(),
            Some(MaterializeAuthoritativeTurnOutcome::Materialized(_))
        ));
        assert!(!repo
            .local_attempt_authority_is_live(&adopted)
            .await
            .unwrap());
        assert!(repo
            .adopted_direct_turn_attempt_is_active(turn_id, &adopted)
            .await
            .unwrap());
        assert!(!repo
            .adopted_direct_turn_attempt_is_active(turn_id, &old)
            .await
            .unwrap());
        let mut wrong = adopted.clone();
        wrong.effect_id = EffectId(wrong.effect_id.0 + 1);
        assert!(!repo
            .adopted_direct_turn_attempt_is_active(turn_id, &wrong)
            .await
            .unwrap());
        repo.terminate_authoritative_turn(TurnCommand::Cancel {
            turn_id,
            expected_generation: adopted.generation.0,
        })
        .await
        .unwrap();
        assert!(!repo
            .adopted_direct_turn_attempt_is_active(turn_id, &adopted)
            .await
            .unwrap());
    }

    #[tokio::test]
    async fn local_attempt_authority_live_fence_rejects_reclaimed_attempt() {
        let repo = repo().await;
        let (turn_id, workflow_id) = created_turn(&repo, "live-fence", 7).await;
        let now = terminal_commit_timestamp().0;
        let previous = repo
            .claim_authoritative_turn(&ClaimAuthoritativeTurnInput {
                turn_id,
                workflow_id,
                process_incarnation: ProcessIncarnation(40),
                now: Timestamp(now),
                lease_until: LeaseExpiry(now + 60_000),
            })
            .await
            .unwrap()
            .authority
            .expect("first claim starts an attempt");

        assert!(repo
            .local_attempt_authority_is_live(&previous)
            .await
            .unwrap());

        let reclaimed = repo
            .claim_authoritative_turn(&ClaimAuthoritativeTurnInput {
                turn_id,
                workflow_id,
                process_incarnation: ProcessIncarnation(41),
                now: Timestamp(now + 60_001),
                lease_until: LeaseExpiry(now + 120_000),
            })
            .await
            .unwrap()
            .authority
            .expect("expired claim is reclaimed");

        assert!(!repo
            .local_attempt_authority_is_live(&previous)
            .await
            .unwrap());
        assert!(repo
            .local_attempt_authority_is_live(&reclaimed)
            .await
            .unwrap());
    }

    /// A runtime paused past its claim's lease resumes with the clock it read before
    /// the pause, by which its own lease is still live. Only one attempt may win.
    #[tokio::test]
    async fn an_attempt_reclaimed_while_its_runtime_was_paused_cannot_run_the_turn() {
        for reclaimed_runs_first in [false, true] {
            let repo = repo().await;
            let created = repo
                .accept_authoritative_turn(&input("conv-a", "paused", 7))
                .await
                .established()
                .expect("acceptance durability is established")
                .unwrap();
            let TurnOutcome::Created { turn_id, .. } = created.outcome else {
                panic!("expected created turn")
            };
            let workflow_id = repo.workflow_id_for_turn(turn_id).await.unwrap().unwrap();
            let paused = repo
                .claim_authoritative_turn(&claim_input(workflow_id, turn_id, 20))
                .await
                .unwrap()
                .authority
                .unwrap();
            let current = repo
                .claim_authoritative_turn(&claim_input(workflow_id, turn_id, 40))
                .await
                .unwrap()
                .authority
                .unwrap();
            let before_pause =
                materialize_input(turn_id, paused.clone(), 1, 1, "message-conv-a-paused", 21);
            let after = materialize_input(turn_id, current, 1, 1, "message-conv-a-paused", 41);
            if reclaimed_runs_first {
                let won = repo.materialize_authoritative_turn(&after).await;
                assert!(matches!(
                    won.established(),
                    Some(MaterializeAuthoritativeTurnOutcome::Materialized(_))
                ));
            }
            let lost = repo.materialize_authoritative_turn(&before_pause).await;
            assert!(!matches!(
                lost.established(),
                None | Some(
                    MaterializeAuthoritativeTurnOutcome::Materialized(_)
                        | MaterializeAuthoritativeTurnOutcome::ClassifiedCommitted(_)
                )
            ));
            let eligibility = repo
                .preflight_direct_turn_materialization(&preflight_input(
                    turn_id,
                    paused,
                    "message-conv-a-paused",
                    21,
                ))
                .await
                .unwrap();
            assert_ne!(eligibility, DirectTurnMaterializationEligibility::Fresh);
            if !reclaimed_runs_first {
                let won = repo.materialize_authoritative_turn(&after).await;
                assert!(matches!(
                    won.established(),
                    Some(MaterializeAuthoritativeTurnOutcome::Materialized(_))
                ));
            }
        }
    }

    #[tokio::test]
    async fn release_dispatch_failure_exactly_releases_and_reclaims() {
        let repo = repo().await;
        let created = repo
            .accept_authoritative_turn(&input("conv-a", "release", 8))
            .await
            .established()
            .expect("acceptance durability is established")
            .unwrap();
        let TurnOutcome::Created { turn_id, .. } = created.outcome else {
            panic!("expected created turn")
        };
        let workflow_id = repo.workflow_id_for_turn(turn_id).await.unwrap().unwrap();
        let claim = repo
            .claim_authoritative_turn(&claim_input(workflow_id, turn_id, 30))
            .await
            .unwrap();
        let authority = claim.authority.unwrap();
        assert_eq!(
            repo.release_authoritative_turn_dispatch_failure(&ReleaseAuthoritativeTurnInput {
                authority: authority.clone(),
                now: Timestamp(31),
            })
            .await
            .unwrap(),
            AuthorityOutcome::Authorized
        );
        assert_eq!(
            repo.release_authoritative_turn_dispatch_failure(&ReleaseAuthoritativeTurnInput {
                authority,
                now: Timestamp(31),
            })
            .await
            .unwrap(),
            AuthorityOutcome::StaleAuthority
        );
        let reclaimed = repo
            .claim_authoritative_turn(&claim_input(workflow_id, turn_id, 32))
            .await
            .unwrap();
        assert_eq!(reclaimed.outcome, ClaimOutcome::Started);
    }

    #[tokio::test]
    async fn materialization_preflight_fresh_replay_stale_and_wrong_payload() {
        let repo = repo().await;
        let created = repo
            .accept_authoritative_turn(&input("conv-a", "preflight", 31))
            .await
            .established()
            .expect("acceptance durability is established")
            .unwrap();
        let TurnOutcome::Created { turn_id, .. } = created.outcome else {
            panic!("expected created turn")
        };
        let workflow_id = repo.workflow_id_for_turn(turn_id).await.unwrap().unwrap();
        let claim = repo
            .claim_authoritative_turn(&claim_input(workflow_id, turn_id, 70))
            .await
            .unwrap();
        let authority = claim.authority.unwrap();

        assert!(matches!(
            repo.preflight_direct_turn_materialization(&preflight_input(
                turn_id,
                authority.clone(),
                "message-conv-a-preflight",
                70,
            ))
            .await
            .unwrap(),
            DirectTurnMaterializationEligibility::Fresh
        ));
        assert!(repo
            .preflight_direct_turn_materialization(&preflight_input(
                turn_id,
                authority.clone(),
                "message-other",
                70,
            ))
            .await
            .is_err());

        let stale_authority = LocalAttemptAuthority {
            attempt_id: AttemptId(authority.attempt_id.0 + 100),
            ..authority.clone()
        };
        assert!(matches!(
            repo.preflight_direct_turn_materialization(&preflight_input(
                turn_id,
                stale_authority.clone(),
                "message-conv-a-preflight",
                70,
            ))
            .await
            .unwrap(),
            DirectTurnMaterializationEligibility::StaleAuthority
        ));
        assert!(matches!(
            repo.preflight_direct_turn_materialization(&preflight_input(
                TurnAuthorityId(turn_id.0 + 100),
                authority.clone(),
                "message-conv-a-preflight",
                70,
            ))
            .await
            .unwrap(),
            DirectTurnMaterializationEligibility::StaleAuthority
        ));
        assert!(matches!(
            repo.preflight_direct_turn_materialization(&preflight_input(
                turn_id,
                authority.clone(),
                "message-conv-a-preflight",
                80,
            ))
            .await
            .unwrap(),
            DirectTurnMaterializationEligibility::StaleAuthority
        ));

        assert!(matches!(
            repo.materialize_authoritative_turn(&materialize_input(
                turn_id,
                authority.clone(),
                1,
                1,
                "message-conv-a-preflight",
                70,
            ))
            .await,
            crate::workflow::LocalAuthorityResult::DurableFactEstablished(
                MaterializeAuthoritativeTurnOutcome::Materialized(_)
            )
        ));
        let replay = repo
            .preflight_direct_turn_materialization(&preflight_input(
                turn_id,
                authority.clone(),
                "message-conv-a-preflight",
                70,
            ))
            .await
            .unwrap();
        assert_eq!(replay, DirectTurnMaterializationEligibility::ExactReplay);

        let replay_with_stale_attempt = repo
            .preflight_direct_turn_materialization(&preflight_input(
                turn_id,
                stale_authority,
                "message-conv-a-preflight",
                70,
            ))
            .await
            .unwrap();
        assert!(matches!(
            replay_with_stale_attempt,
            DirectTurnMaterializationEligibility::ExactReplay
        ));
    }

    #[tokio::test]
    async fn materialization_exact_replay_conflict_and_terminal_fencing() {
        let repo = repo().await;
        let created = repo
            .accept_authoritative_turn(&input("conv-a", "materialize-phase3", 9))
            .await
            .established()
            .expect("acceptance durability is established")
            .unwrap();
        let TurnOutcome::Created { turn_id, .. } = created.outcome else {
            panic!("expected created turn")
        };
        let workflow_id = repo.workflow_id_for_turn(turn_id).await.unwrap().unwrap();
        let claim = repo
            .claim_authoritative_turn(&claim_input(workflow_id, turn_id, 50))
            .await
            .unwrap();
        let authority = claim.authority.unwrap();
        assert!(matches!(
            repo.materialize_authoritative_turn(&materialize_input(
                turn_id,
                authority.clone(),
                10,
                10,
                "message-conv-a-materialize-phase3",
                50,
            ))
            .await,
            crate::workflow::LocalAuthorityResult::DurableFactEstablished(
                MaterializeAuthoritativeTurnOutcome::Materialized(_)
            )
        ));
        let replay = repo
            .materialize_authoritative_turn(&materialize_input(
                turn_id,
                authority.clone(),
                11,
                11,
                "message-conv-a-materialize-phase3",
                50,
            ))
            .await;
        assert!(
            matches!(
                replay,
                crate::workflow::LocalAuthorityResult::DurableFactEstablished(
                    MaterializeAuthoritativeTurnOutcome::ExactReplay(_)
                )
            ),
            "unexpected replay outcome: {replay:?}"
        );
        let conflict = repo
            .materialize_authoritative_turn(&materialize_input(
                turn_id,
                authority.clone(),
                12,
                12,
                "message-other",
                50,
            ))
            .await;
        assert!(matches!(
            conflict,
            crate::workflow::LocalAuthorityResult::DurableFactEstablished(
                MaterializeAuthoritativeTurnOutcome::CommandRejected(
                    TurnConflict::PreparedSemanticsChanged { .. }
                )
            )
        ));

        let terminal_created = repo
            .accept_authoritative_turn(&input("conv-d", "steering-terminal", 12))
            .await
            .established()
            .expect("acceptance durability is established")
            .unwrap();
        let TurnOutcome::Created { turn_id, .. } = terminal_created.outcome else {
            panic!("expected created turn")
        };
        let terminal_workflow_id = repo.workflow_id_for_turn(turn_id).await.unwrap().unwrap();
        let claim = repo
            .claim_authoritative_turn(&claim_input(terminal_workflow_id, turn_id, 60))
            .await
            .unwrap();
        let authority = claim.authority.unwrap();
        repo.terminate_authoritative_turn(TurnCommand::Cancel {
            turn_id,
            expected_generation: 0,
        })
        .await
        .unwrap();
        let terminal = repo
            .materialize_authoritative_turn(&materialize_input(
                turn_id, authority, 20, 20, "late", 60,
            ))
            .await;
        assert!(
            matches!(
                terminal,
                crate::workflow::LocalAuthorityResult::DurableFactEstablished(
                    MaterializeAuthoritativeTurnOutcome::CommandRejected(
                        TurnConflict::PreparedSemanticsChanged { .. }
                    )
                )
            ),
            "unexpected terminal outcome: {terminal:?}"
        );
    }
    #[tokio::test]
    async fn materialization_scopes_canonical_internal_message_id_by_conversation() {
        let repo = repo().await;
        let input_a = input("conv-a-scope", "same-key", 33);
        let input_b = input("conv-b-scope", "same-key", 34);
        let step_a = repo
            .accept_authoritative_turn(&input_a)
            .await
            .established()
            .expect("acceptance durability is established")
            .unwrap();
        let step_b = repo
            .accept_authoritative_turn(&input_b)
            .await
            .established()
            .expect("acceptance durability is established")
            .unwrap();
        let TurnOutcome::Created {
            turn_id: turn_a, ..
        } = step_a.outcome
        else {
            panic!("expected created turn a")
        };
        let TurnOutcome::Created {
            turn_id: turn_b, ..
        } = step_b.outcome
        else {
            panic!("expected created turn b")
        };
        let workflow_a = repo.workflow_id_for_turn(turn_a).await.unwrap().unwrap();
        let workflow_b = repo.workflow_id_for_turn(turn_b).await.unwrap().unwrap();
        let authority_a = repo
            .claim_authoritative_turn(&claim_input(workflow_a, turn_a, 70))
            .await
            .unwrap()
            .authority
            .unwrap();
        let authority_b = repo
            .claim_authoritative_turn(&claim_input(workflow_b, turn_b, 71))
            .await
            .unwrap()
            .authority
            .unwrap();

        let crate::workflow::LocalAuthorityResult::DurableFactEstablished(
            MaterializeAuthoritativeTurnOutcome::Materialized(materialization_a),
        ) = repo
            .materialize_authoritative_turn(&materialize_input(
                turn_a,
                authority_a,
                70,
                70,
                "message-conv-a-scope-same-key",
                70,
            ))
            .await
        else {
            panic!("expected materialized turn a")
        };
        let message_a = materialization_a.message;
        let crate::workflow::LocalAuthorityResult::DurableFactEstablished(
            MaterializeAuthoritativeTurnOutcome::Materialized(materialization_b),
        ) = repo
            .materialize_authoritative_turn(&materialize_input(
                turn_b,
                authority_b,
                71,
                71,
                "message-conv-b-scope-same-key",
                71,
            ))
            .await
        else {
            panic!("expected materialized turn b")
        };
        let message_b = materialization_b.message;

        assert_eq!(
            message_a.message_id,
            canonical_message_id("conv-a-scope", "message-conv-a-scope-same-key")
        );
        assert_eq!(
            message_b.message_id,
            canonical_message_id("conv-b-scope", "message-conv-b-scope-same-key")
        );
        assert_ne!(message_a.message_id, message_b.message_id);
    }

    #[tokio::test]
    async fn pre_source_locator_turn_survives_normalized_startup_load_without_rewriting() {
        use phoenix_core::domain::db_schema::InputOrigin;
        let repo = repo().await;
        let conversation = ConversationAuthority("conv-a".into());
        let mut payload = prepared_payload_with_attachments("historical-message");
        payload.submitted.origin = InputOrigin::InternalConversation {
            product_conversation_id:
                phoenix_core::domain::product_conversation::ProductConversationId::parse(
                    "sender-product",
                )
                .unwrap(),
            transcript_id: "sender-transcript".into(),
            source_call: None,
        };
        let current = payload.to_exact_bytes().unwrap();
        let historical = String::from_utf8(current.clone())
            .unwrap()
            .replace(",\"source_call\":null", "")
            .into_bytes();
        assert_ne!(current, historical);
        let prepared = PreparedTurn::from_exact_payload(&conversation, historical.clone());
        let original_fingerprint = prepared.fingerprint().to_string();
        assert!(
            PreparedTurn::rehydrate(&conversation, original_fingerprint.clone(), current).is_err()
        );
        let input = AcceptAuthoritativeTurn {
            prepared,
            disposition: AcceptedDisposition::Runtime,
            client_key: ClientTurnKey::new("historical-source").unwrap(),
            accepted_at: Timestamp(77),
        };
        let created = repo
            .accept_authoritative_turn(&input)
            .await
            .established()
            .expect("acceptance durability is established")
            .unwrap();
        let TurnOutcome::Created { turn_id, .. } = created.outcome else {
            panic!("expected accepted")
        };
        let before: (String, Vec<u8>) = sqlx::query_as(
            "SELECT prepared_fingerprint, prepared_payload FROM durable_turns WHERE turn_id = ?1",
        )
        .bind(to_i64(turn_id.0, "turn_id").unwrap())
        .fetch_one(&repo.pool)
        .await
        .unwrap();
        assert!(!repo
            .list_discoverable_accepted_runtime_direct_turns(None, 10)
            .await
            .unwrap()
            .candidates
            .is_empty());
        let loaded = repo
            .load_authoritative_turn(turn_id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(loaded.prepared.payload(), historical);
        assert_eq!(loaded.prepared.fingerprint(), original_fingerprint);
        let mut retry = payload.submitted.clone();
        if let InputOrigin::InternalConversation { source_call, .. } = &mut retry.origin {
            *source_call = Some(Box::new(phoenix_core::domain::db_schema::SourceToolCall {
                message_id: "new-message".into(),
                tool_use_id: "new-call".into(),
            }));
        }
        let replay = repo
            .lookup_scoped_direct_turn_replay(&conversation, &input.client_key, &retry)
            .await
            .unwrap();
        let ScopedDirectTurnReplayLookup::Exact {
            prepared: replayed, ..
        } = replay
        else {
            panic!("expected replay")
        };
        assert_eq!(replayed.submitted.origin, payload.submitted.origin);
        let after: (String, Vec<u8>) = sqlx::query_as(
            "SELECT prepared_fingerprint, prepared_payload FROM durable_turns WHERE turn_id = ?1",
        )
        .bind(to_i64(turn_id.0, "turn_id").unwrap())
        .fetch_one(&repo.pool)
        .await
        .unwrap();
        assert_eq!(before, after);
        sqlx::query("UPDATE durable_turns SET prepared_fingerprint = 'corrupt' WHERE turn_id = ?1")
            .bind(to_i64(turn_id.0, "turn_id").unwrap())
            .execute(&repo.pool)
            .await
            .unwrap();
        assert!(repo.load_authoritative_turn(turn_id).await.is_err());
    }

    #[tokio::test]
    async fn federated_message_identity_can_bind_only_one_product_conversation() {
        use phoenix_core::domain::instance_identity::{FederationCredentialVerifier, InstanceId};

        let repo = repo().await;
        let caller = InstanceId::new();
        let verifier = FederationCredentialVerifier::from_bearer(b"owner-verifier");
        sqlx::query("INSERT INTO federation_enrollments (id, caller_instance_id, caller_display_name, credential_verifier, created_at_us) VALUES (?1, ?2, 'peer', ?3, 1)")
            .bind(uuid::Uuid::new_v4().to_string())
            .bind(caller.to_string())
            .bind(verifier.to_string())
            .execute(&repo.pool)
            .await
            .unwrap();
        let authority = crate::FederationSendAuthority::new(caller, verifier);

        let input_a = input("conv-a", "federated-global-key", 1);
        let input_b = input("conv-b", "federated-global-key", 2);

        let (result_a, result_b) = tokio::join!(
            repo.accept_federated_authoritative_turn(&input_a, &authority),
            repo.accept_federated_authoritative_turn(&input_b, &authority),
        );

        let results = [
            result_a
                .established()
                .expect("transaction result should be classified"),
            result_b
                .established()
                .expect("transaction result should be classified"),
        ];
        assert_eq!(results.iter().filter(|result| result.is_ok()).count(), 1);
        assert_eq!(
            results
                .iter()
                .filter(|result| matches!(result, Err(DbError::FederationSendIdentityConflict)))
                .count(),
            1
        );

        let durable_owners: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM durable_turns WHERE client_turn_key = 'federated-global-key'",
        )
        .fetch_one(repo.pool())
        .await
        .unwrap();
        assert_eq!(durable_owners, 1);
    }

    #[tokio::test]
    async fn federated_message_identity_cannot_cross_direct_and_steering_journals() {
        use phoenix_core::domain::db_schema::InputOrigin;
        use phoenix_core::domain::instance_identity::{FederationCredentialVerifier, InstanceId};
        use phoenix_core::domain::sm_event::SteerEntry;

        fn steering_entry(conversation: &str, message_id: &str) -> SteerEntry {
            SteerEntry {
                origin: InputOrigin::UnknownHistorical,
                text: conversation.to_string(),
                llm_text: None,
                images: Vec::new(),
                files: Vec::new(),
                message_id: message_id.to_string(),
                user_agent: None,
                skill_invocation: None,
            }
        }

        let repo = repo().await;
        let db = Database::from_pool_for_tests(repo.pool().clone(), ":memory:".to_string());
        let caller = InstanceId::new();
        let verifier = FederationCredentialVerifier::from_bearer(b"journal-verifier");
        sqlx::query("INSERT INTO federation_enrollments (id, caller_instance_id, caller_display_name, credential_verifier, created_at_us) VALUES (?1, ?2, 'peer', ?3, 1)")
            .bind(uuid::Uuid::new_v4().to_string())
            .bind(caller.to_string())
            .bind(verifier.to_string())
            .execute(&repo.pool)
            .await
            .unwrap();
        let authority = crate::FederationSendAuthority::new(caller, verifier);

        let direct_first_id = "federated-direct-first";
        repo.accept_federated_authoritative_turn(&input("conv-a", direct_first_id, 1), &authority)
            .await
            .established()
            .expect("transaction result should be classified")
            .unwrap();
        assert!(matches!(
            db.append_federated_steering_entry(
                "conv-a",
                &steering_entry("conv-a", direct_first_id),
                "direct-first-fingerprint",
                &authority,
            )
            .await,
            Err(DbError::FederationSendIdentityConflict)
        ));

        let steering_first_id = "federated-steering-first";
        db.append_federated_steering_entry(
            "conv-b",
            &steering_entry("conv-b", steering_first_id),
            "steering-first-fingerprint",
            &authority,
        )
        .await
        .unwrap();
        assert!(matches!(
            repo.accept_federated_authoritative_turn(
                &input("conv-b", steering_first_id, 2),
                &authority,
            )
            .await
            .established(),
            Some(Err(DbError::FederationSendIdentityConflict))
        ));

        let direct_count: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM durable_turns WHERE client_turn_key IN (?1, ?2)",
        )
        .bind(direct_first_id)
        .bind(steering_first_id)
        .fetch_one(&repo.pool)
        .await
        .unwrap();
        let steering_count: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM steering_acceptance_receipts WHERE message_id IN (?1, ?2)",
        )
        .bind(direct_first_id)
        .bind(steering_first_id)
        .fetch_one(&repo.pool)
        .await
        .unwrap();
        assert_eq!(direct_count, 1);
        assert_eq!(steering_count, 1);
    }

    #[tokio::test]
    #[allow(clippy::too_many_lines)]
    async fn remote_turns_restart_replay_and_materialize_after_peer_deletion() {
        use phoenix_core::domain::{
            db_schema::{InputOrigin, SourceToolCall},
            instance_identity::InstanceId,
            product_conversation::ProductConversationId,
        };
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("remote-turns.db");
        let db = Database::open_migrated_for_test(path.to_str().unwrap())
            .await
            .unwrap();
        let instance_id = InstanceId::new();
        sqlx::query(
            "INSERT INTO federation_peer_connections (peer_instance_id, peer_display_name, domain_or_ipv4_host, port, bearer_credential, created_at_us)
             VALUES (?1, 'sender', 'peer.example', 443, ?2, 1)",
        )
        .bind(instance_id.to_string())
        .bind(format!("phx_peer_{}", "a".repeat(43)))
        .execute(db.pool()).await.unwrap();
        let mut accepted = Vec::new();
        for index in 0..3 {
            let conversation = ConversationAuthority(format!("remote-{index}"));
            db.create_conversation(&conversation.0, &conversation.0, "/tmp", true, None, None)
                .await
                .unwrap();
            let mut payload = prepared_payload_with_attachments(&format!("remote-message-{index}"));
            payload.submitted.expansion_policy =
                phoenix_core::domain::sm_event::SubmittedDirectTurnExpansionPolicy::RemoteLiteralText {
                    target_fingerprint: [u8::try_from(index).unwrap(); 32],
                };
            let product_conversation_id = ProductConversationId::parse("remote-product").unwrap();
            let transcript_id = "remote-transcript".to_string();
            let source_call = Some(Box::new(SourceToolCall {
                message_id: "remote-assistant".into(),
                tool_use_id: "remote-call".into(),
            }));
            payload.submitted.origin = match index {
                0 => InputOrigin::RemoteApi { instance_id },
                1 => InputOrigin::RemoteConversation {
                    instance_id,
                    product_conversation_id,
                    transcript_id,
                    source_call,
                },
                _ => InputOrigin::RemoteCoordinator {
                    instance_id,
                    product_conversation_id,
                    transcript_id,
                    source_call,
                },
            };
            let input = AcceptAuthoritativeTurn {
                prepared: PreparedTurn::from_exact_payload(
                    &conversation,
                    payload.to_exact_bytes().unwrap(),
                ),
                client_key: ClientTurnKey::new("remote-key").unwrap(),
                disposition: AcceptedDisposition::Runtime,
                accepted_at: Timestamp(77),
            };
            let created = db
                .workflow_repository()
                .accept_authoritative_turn(&input)
                .await
                .established()
                .expect("transaction result should be classified")
                .unwrap();
            let TurnOutcome::Created { turn_id, .. } = created.outcome else {
                panic!("expected accepted turn")
            };
            accepted.push((input, turn_id, payload));
        }
        sqlx::query("DELETE FROM federation_peer_connections WHERE peer_instance_id = ?1")
            .bind(instance_id.to_string())
            .execute(db.pool())
            .await
            .unwrap();
        db.pool().close().await;
        drop(db);

        let restarted = Database::open(path.to_str().unwrap()).await.unwrap();
        let repo = restarted.workflow_repository();
        let candidates = repo
            .list_discoverable_accepted_runtime_direct_turns(None, 10)
            .await
            .unwrap()
            .candidates;
        for (input, turn_id, payload) in accepted {
            assert!(candidates
                .iter()
                .any(|candidate| candidate.turn_id == turn_id));
            let loaded = repo
                .load_authoritative_turn(turn_id)
                .await
                .unwrap()
                .unwrap();
            assert_eq!(loaded.prepared, input.prepared);
            let mut retry = payload.submitted.clone();
            let replay = repo
                .lookup_scoped_direct_turn_replay(input.conversation(), &input.client_key, &retry)
                .await
                .unwrap();
            let ScopedDirectTurnReplayLookup::Exact { prepared, .. } = replay else {
                panic!("expected original remote admission")
            };
            assert_eq!(prepared.submitted.origin, payload.submitted.origin);
            match &mut retry.origin {
                InputOrigin::RemoteConversation { source_call, .. }
                | InputOrigin::RemoteCoordinator { source_call, .. } => {
                    *source_call = Some(Box::new(SourceToolCall {
                        message_id: "retry-message".into(),
                        tool_use_id: "retry-call".into(),
                    }));
                }
                InputOrigin::UnknownHistorical
                | InputOrigin::UserApi
                | InputOrigin::RemoteApi { .. }
                | InputOrigin::InternalConversation { .. }
                | InputOrigin::SystemGenerated
                | InputOrigin::SlackGateway { .. }
                | InputOrigin::ScheduledReminder { .. }
                | InputOrigin::CoordinatorQuestionReply
                | InputOrigin::SubAgentTask
                | InputOrigin::SubscriptionEvent { .. } => {}
            }
            if retry.origin != payload.submitted.origin {
                let replay = repo
                    .lookup_scoped_direct_turn_replay(
                        input.conversation(),
                        &input.client_key,
                        &retry,
                    )
                    .await
                    .unwrap();
                let ScopedDirectTurnReplayLookup::Exact { prepared, .. } = replay else {
                    panic!("expected retry provenance to replay the original admission")
                };
                assert_eq!(prepared.submitted.origin, payload.submitted.origin);
            }
            match &mut retry.origin {
                InputOrigin::RemoteApi { instance_id }
                | InputOrigin::RemoteConversation { instance_id, .. }
                | InputOrigin::RemoteCoordinator { instance_id, .. } => {
                    *instance_id = InstanceId::new();
                }
                InputOrigin::UnknownHistorical
                | InputOrigin::UserApi
                | InputOrigin::InternalConversation { .. }
                | InputOrigin::SystemGenerated
                | InputOrigin::SlackGateway { .. }
                | InputOrigin::ScheduledReminder { .. }
                | InputOrigin::CoordinatorQuestionReply
                | InputOrigin::SubAgentTask
                | InputOrigin::SubscriptionEvent { .. } => unreachable!(),
            }
            assert!(matches!(
                repo.lookup_scoped_direct_turn_replay(
                    input.conversation(),
                    &input.client_key,
                    &retry
                )
                .await,
                Err(ScopedDirectTurnReplayError::SubmittedIdentityChanged { .. })
            ));
            let workflow = repo.workflow_id_for_turn(turn_id).await.unwrap().unwrap();
            let authority = repo
                .claim_authoritative_turn(&claim_input(workflow, turn_id, 90))
                .await
                .unwrap()
                .authority
                .unwrap();
            let mut materialize = materialize_input(
                turn_id,
                authority,
                90,
                90,
                &payload.submitted.message_id,
                90,
            );
            materialize.prepared = payload.clone();
            let crate::workflow::LocalAuthorityResult::DurableFactEstablished(
                MaterializeAuthoritativeTurnOutcome::Materialized(materialized),
            ) = repo.materialize_authoritative_turn(&materialize).await
            else {
                panic!("expected remote materialization")
            };
            assert_eq!(materialized.message.origin, payload.submitted.origin);
            assert_eq!(
                restarted
                    .get_messages(&input.conversation().0)
                    .await
                    .unwrap()[0]
                    .origin,
                payload.submitted.origin
            );
        }
    }

    #[tokio::test]
    async fn prepared_turn_attachments_round_trip_via_normalized_tables() {
        let repo = repo().await;
        let conversation = ConversationAuthority("conv-a".to_string());
        let mut payload = prepared_payload_with_attachments("message-conv-a-attachments");
        payload.submitted.origin =
            phoenix_core::domain::db_schema::InputOrigin::InternalConversation {
                product_conversation_id:
                    phoenix_core::domain::product_conversation::ProductConversationId::parse(
                        "sender-product",
                    )
                    .unwrap(),
                transcript_id: "sender-transcript".to_string(),
                source_call: Some(Box::new(phoenix_core::domain::db_schema::SourceToolCall {
                    message_id: "source-assistant".into(),
                    tool_use_id: "source-send-call".into(),
                })),
            };
        let prepared =
            PreparedTurn::from_exact_payload(&conversation, payload.to_exact_bytes().unwrap());
        let input = AcceptAuthoritativeTurn {
            client_key: ClientTurnKey::new("attachments").unwrap(),
            prepared: prepared.clone(),
            disposition: AcceptedDisposition::Runtime,
            accepted_at: Timestamp(77),
        };
        let created = repo
            .accept_authoritative_turn(&input)
            .await
            .established()
            .expect("acceptance durability is established")
            .unwrap();
        let TurnOutcome::Created { turn_id, .. } = created.outcome else {
            panic!("expected created turn")
        };

        let mut retry = payload.submitted.clone();
        if let phoenix_core::domain::db_schema::InputOrigin::InternalConversation {
            source_call,
            ..
        } = &mut retry.origin
        {
            *source_call = Some(Box::new(phoenix_core::domain::db_schema::SourceToolCall {
                message_id: "retry-message".into(),
                tool_use_id: "retry-call".into(),
            }));
        }
        let replay = repo
            .lookup_scoped_direct_turn_replay(&conversation, &input.client_key, &retry)
            .await
            .unwrap();
        let ScopedDirectTurnReplayLookup::Exact {
            prepared: replayed, ..
        } = replay
        else {
            panic!("expected original admission")
        };
        assert_eq!(replayed.submitted.origin, payload.submitted.origin);

        let stored_payload: Vec<u8> =
            sqlx::query_scalar("SELECT prepared_payload FROM durable_turns WHERE turn_id = ?1")
                .bind(i64::try_from(turn_id.0).unwrap())
                .fetch_one(&repo.pool)
                .await
                .unwrap();
        let stored_json: serde_json::Value = serde_json::from_slice(&stored_payload).unwrap();
        assert!(stored_json["submitted"].get("images").is_none());
        assert!(stored_json["submitted"].get("files").is_none());
        assert!(stored_json["submitted"].get("origin").is_none());
        assert!(stored_json["delivery"].get("images").is_none());
        assert!(stored_json["delivery"].get("files").is_none());
        let stored_origin: (String, String, String) = sqlx::query_as(
            "SELECT origin_kind, origin_product_conversation_id, origin_transcript_id FROM durable_turns WHERE turn_id = ?1"
        ).bind(i64::try_from(turn_id.0).unwrap()).fetch_one(&repo.pool).await.unwrap();
        assert_eq!(
            stored_origin,
            (
                "internal_conversation".into(),
                "sender-product".into(),
                "sender-transcript".into()
            )
        );
        assert!(sqlx::query(
            "UPDATE durable_turns SET origin_kind = 'user_api' WHERE turn_id = ?1"
        )
        .bind(i64::try_from(turn_id.0).unwrap())
        .execute(&repo.pool)
        .await
        .is_err());

        let loaded = repo
            .load_authoritative_turn(turn_id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(loaded.prepared, prepared);

        let submitted_images: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM durable_turn_submitted_images WHERE turn_id = ?1",
        )
        .bind(i64::try_from(turn_id.0).unwrap())
        .fetch_one(&repo.pool)
        .await
        .unwrap();
        let submitted_files: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM durable_turn_submitted_files WHERE turn_id = ?1",
        )
        .bind(i64::try_from(turn_id.0).unwrap())
        .fetch_one(&repo.pool)
        .await
        .unwrap();
        let delivery_images: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM durable_turn_delivery_images WHERE turn_id = ?1",
        )
        .bind(i64::try_from(turn_id.0).unwrap())
        .fetch_one(&repo.pool)
        .await
        .unwrap();
        let delivery_files: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM durable_turn_delivery_files WHERE turn_id = ?1",
        )
        .bind(i64::try_from(turn_id.0).unwrap())
        .fetch_one(&repo.pool)
        .await
        .unwrap();
        assert_eq!(
            (
                submitted_images,
                submitted_files,
                delivery_images,
                delivery_files
            ),
            (1, 1, 1, 1)
        );
    }

    #[tokio::test]
    async fn legacy_embedded_attachments_survive_normalized_schema_upgrade() {
        let repo = repo().await;
        let conversation = ConversationAuthority("conv-a".to_string());
        let payload = prepared_payload_with_attachments("message-conv-a-legacy-attachments");
        let prepared =
            PreparedTurn::from_exact_payload(&conversation, payload.to_exact_bytes().unwrap());
        let created = repo
            .accept_authoritative_turn(&AcceptAuthoritativeTurn {
                client_key: ClientTurnKey::new("legacy-attachments").unwrap(),
                prepared: prepared.clone(),
                disposition: AcceptedDisposition::Runtime,
                accepted_at: Timestamp(78),
            })
            .await
            .established()
            .expect("acceptance durability is established")
            .unwrap();
        let TurnOutcome::Created { turn_id, .. } = created.outcome else {
            panic!("expected created turn")
        };

        let turn_id = i64::try_from(turn_id.0).unwrap();
        sqlx::query("DELETE FROM durable_turn_submitted_images WHERE turn_id = ?1")
            .bind(turn_id)
            .execute(&repo.pool)
            .await
            .unwrap();
        sqlx::query("DELETE FROM durable_turn_submitted_files WHERE turn_id = ?1")
            .bind(turn_id)
            .execute(&repo.pool)
            .await
            .unwrap();
        sqlx::query("DELETE FROM durable_turn_delivery_images WHERE turn_id = ?1")
            .bind(turn_id)
            .execute(&repo.pool)
            .await
            .unwrap();
        sqlx::query("DELETE FROM durable_turn_delivery_files WHERE turn_id = ?1")
            .bind(turn_id)
            .execute(&repo.pool)
            .await
            .unwrap();
        sqlx::query("UPDATE durable_turns SET prepared_payload = ?1 WHERE turn_id = ?2")
            .bind(payload.to_exact_bytes().unwrap())
            .bind(turn_id)
            .execute(&repo.pool)
            .await
            .unwrap();

        let loaded = repo
            .load_authoritative_turn(TurnAuthorityId(u64::try_from(turn_id).unwrap()))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(loaded.prepared, prepared);
    }

    #[tokio::test]
    async fn materialize_rehydrates_normalized_delivery_attachments_into_message() {
        let repo = repo().await;
        let conversation = ConversationAuthority("conv-a".to_string());
        let payload = prepared_payload_with_attachments("message-conv-a-materialized-attachments");
        let prepared =
            PreparedTurn::from_exact_payload(&conversation, payload.to_exact_bytes().unwrap());
        let created = repo
            .accept_authoritative_turn(&AcceptAuthoritativeTurn {
                client_key: ClientTurnKey::new("materialized-attachments").unwrap(),
                prepared,
                disposition: AcceptedDisposition::Runtime,
                accepted_at: Timestamp(80),
            })
            .await
            .established()
            .expect("acceptance durability is established")
            .unwrap();
        let TurnOutcome::Created { turn_id, .. } = created.outcome else {
            panic!("expected created turn")
        };
        let workflow_id = repo.workflow_id_for_turn(turn_id).await.unwrap().unwrap();
        let claim = repo
            .claim_authoritative_turn(&claim_input(workflow_id, turn_id, 81))
            .await
            .unwrap();
        let crate::workflow::LocalAuthorityResult::DurableFactEstablished(
            MaterializeAuthoritativeTurnOutcome::Materialized(materialization),
        ) = repo
            .materialize_authoritative_turn(&MaterializeAuthoritativeTurnInput {
                turn_id,
                authority: claim.authority.unwrap(),
                prepared: payload.clone(),
                sequence_id: 81,
                created_at: Timestamp(81),
                accepted_state: ConvState::LlmRequesting { attempt: 1 },
                state_updated_at: timestamp_to_datetime(Timestamp(81)),
                now: Timestamp(81),
            })
            .await
        else {
            panic!("expected materialized attachment turn")
        };
        let message = materialization.message;
        let (images, files) = message.content.attachments();
        assert_eq!(images, payload.delivery.images);
        assert_eq!(files, payload.delivery.files);
    }

    #[tokio::test]
    async fn scoped_replay_rehydrates_normalized_submitted_attachments() {
        let repo = repo().await;
        let conversation = ConversationAuthority("conv-replay".to_string());
        let payload = prepared_payload_with_attachments("message-conv-replay-attachments");
        let prepared =
            PreparedTurn::from_exact_payload(&conversation, payload.to_exact_bytes().unwrap());
        let input = AcceptAuthoritativeTurn {
            client_key: ClientTurnKey::new("replay-attachments").unwrap(),
            prepared,
            disposition: AcceptedDisposition::Runtime,
            accepted_at: Timestamp(90),
        };
        repo.accept_authoritative_turn(&input)
            .await
            .established()
            .expect("acceptance durability is established")
            .unwrap();
        let replay = repo
            .lookup_scoped_direct_turn_replay(&conversation, &input.client_key, &payload.submitted)
            .await
            .unwrap();
        let ScopedDirectTurnReplayLookup::Exact { prepared, .. } = replay else {
            panic!("expected exact replay")
        };
        assert_eq!(*prepared, payload);
    }

    #[tokio::test]
    async fn steering_accept_rehydrates_active_owner_before_commit() {
        let repo = repo().await;
        let runtime = input("conv-a", "runtime-owner", 80);
        repo.accept_authoritative_turn(&runtime)
            .await
            .established()
            .expect("acceptance durability is established")
            .unwrap();
        sqlx::query(
            "UPDATE durable_turns SET prepared_fingerprint = 'corrupt-owner' WHERE conversation_id = ?1 AND client_turn_key = ?2",
        )
        .bind("conv-a")
        .bind("runtime-owner")
        .execute(&repo.pool)
        .await
        .unwrap();

        let steering = input_with_disposition(
            "conv-a",
            "steering-corrupt-owner",
            81,
            AcceptedDisposition::Steering,
        );
        let err = repo
            .accept_authoritative_turn(&steering)
            .await
            .established()
            .expect("acceptance durability is established")
            .unwrap_err();
        assert!(matches!(
            err,
            DbError::DirectTurnConflict(TurnConflict::CorruptAggregate(_))
        ));
        assert_eq!(
            sqlx::query_scalar::<_, i64>(
                "SELECT COUNT(*) FROM durable_turns WHERE client_turn_key = 'steering-corrupt-owner'"
            )
            .fetch_one(&repo.pool)
            .await
            .unwrap(),
            0
        );
    }

    #[tokio::test]
    async fn scoped_replay_returns_exact_before_expansion_changes() {
        let repo = repo().await;
        let input = input("conv-replay", "client", 31);
        repo.accept_authoritative_turn(&input)
            .await
            .established()
            .expect("acceptance durability is established")
            .unwrap();
        let mut changed_delivery =
            PreparedDirectTurnPayload::from_exact_bytes(input.prepared.payload()).unwrap();
        changed_delivery.delivery.llm_text = Some("changed expansion".to_string());
        assert!(matches!(
            repo.lookup_scoped_direct_turn_replay(
                input.conversation(),
                &input.client_key,
                &changed_delivery.submitted,
            )
            .await
            .unwrap(),
            ScopedDirectTurnReplayLookup::Exact { .. }
        ));
    }

    #[tokio::test]
    async fn scoped_replay_historical_api_retry_retains_accepted_origin() {
        use phoenix_core::domain::db_schema::InputOrigin;
        let repo = repo().await;
        let input = input("conv-replay", "legacy-client", 31);
        repo.accept_authoritative_turn(&input)
            .await
            .established()
            .expect("acceptance durability is established")
            .unwrap();
        let mut submitted = PreparedDirectTurnPayload::from_exact_bytes(input.prepared.payload())
            .unwrap()
            .submitted;
        assert_eq!(submitted.origin, InputOrigin::UnknownHistorical);
        submitted.origin = InputOrigin::UserApi;
        let replay = repo
            .lookup_scoped_direct_turn_replay(input.conversation(), &input.client_key, &submitted)
            .await
            .unwrap();
        let ScopedDirectTurnReplayLookup::Exact { prepared, .. } = replay else {
            panic!("expected replay")
        };
        assert_eq!(prepared.submitted.origin, InputOrigin::UnknownHistorical);
        submitted.text.push_str(" changed");
        assert!(repo
            .lookup_scoped_direct_turn_replay(input.conversation(), &input.client_key, &submitted)
            .await
            .is_err());
    }

    #[tokio::test]
    async fn scoped_replay_reports_submitted_identity_changed() {
        let repo = repo().await;
        let input = input("conv-replay", "conflict", 32);
        repo.accept_authoritative_turn(&input)
            .await
            .established()
            .expect("acceptance durability is established")
            .unwrap();
        let mut submitted = PreparedDirectTurnPayload::from_exact_bytes(input.prepared.payload())
            .unwrap()
            .submitted;
        submitted.text.push_str(" changed");
        let err = repo
            .lookup_scoped_direct_turn_replay(input.conversation(), &input.client_key, &submitted)
            .await
            .unwrap_err();
        assert!(matches!(
            err,
            ScopedDirectTurnReplayError::SubmittedIdentityChanged { .. }
        ));
    }

    #[tokio::test]
    async fn scoped_replay_client_key_is_conversation_scoped() {
        let repo = repo().await;
        let input_a = input("conv-a-scope", "same-key", 33);
        let input_b = input("conv-b-scope", "same-key", 34);
        repo.accept_authoritative_turn(&input_a)
            .await
            .established()
            .expect("acceptance durability is established")
            .unwrap();
        repo.accept_authoritative_turn(&input_b)
            .await
            .established()
            .expect("acceptance durability is established")
            .unwrap();
        let submitted_a = PreparedDirectTurnPayload::from_exact_bytes(input_a.prepared.payload())
            .unwrap()
            .submitted;
        let submitted_b = PreparedDirectTurnPayload::from_exact_bytes(input_b.prepared.payload())
            .unwrap()
            .submitted;
        assert!(matches!(
            repo.lookup_scoped_direct_turn_replay(
                input_a.conversation(),
                &input_a.client_key,
                &submitted_a
            )
            .await
            .unwrap(),
            ScopedDirectTurnReplayLookup::Exact { .. }
        ));
        assert!(matches!(
            repo.lookup_scoped_direct_turn_replay(
                input_b.conversation(),
                &input_b.client_key,
                &submitted_b
            )
            .await
            .unwrap(),
            ScopedDirectTurnReplayLookup::Exact { .. }
        ));
        assert!(matches!(
            repo.lookup_scoped_direct_turn_replay(
                input_a.conversation(),
                &input_a.client_key,
                &submitted_b
            )
            .await
            .unwrap_err(),
            ScopedDirectTurnReplayError::SubmittedIdentityChanged { .. }
        ));
    }

    #[tokio::test]
    async fn scoped_replay_rejects_corrupt_persisted_fingerprint() {
        let repo = repo().await;
        let input = input("conv-replay", "corrupt", 35);
        repo.accept_authoritative_turn(&input)
            .await
            .established()
            .expect("acceptance durability is established")
            .unwrap();
        sqlx::query("UPDATE durable_turns SET prepared_fingerprint = 'not-the-exact-fingerprint' WHERE conversation_id = ?1 AND client_turn_key = ?2")
            .bind(&input.conversation().0)
            .bind(input.client_key.as_str())
            .execute(&repo.pool)
            .await
            .unwrap();
        let submitted = PreparedDirectTurnPayload::from_exact_bytes(input.prepared.payload())
            .unwrap()
            .submitted;
        let err = repo
            .lookup_scoped_direct_turn_replay(input.conversation(), &input.client_key, &submitted)
            .await
            .unwrap_err();
        assert!(matches!(
            err,
            ScopedDirectTurnReplayError::Db(DbError::DirectTurnConflict(
                TurnConflict::CorruptAggregate(_)
            ))
        ));
    }
}
