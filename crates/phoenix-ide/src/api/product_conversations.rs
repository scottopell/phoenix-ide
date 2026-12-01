#[cfg(test)]
use crate::db::CloseProjection;
use axum::{
    extract::{Path, Query, State},
    routing::get,
    Json, Router,
};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
#[cfg(test)]
use phoenix_core::domain::close::TranscriptConversationId;
use phoenix_core::domain::product_conversation::{
    AutoContinueOnContextExhaustion, OrdinaryProductConversationLifecycle, ProductConversationId,
};
use serde::{Deserialize, Serialize};
use tracing::Instrument;

use super::handlers::AppError;
use super::types::{
    AutomaticContinuationView, ConversationHistoryBoundaryView, ConversationHistorySegmentView,
    CoordinatorConversationSnapshotView, CoordinatorListEntryView,
    OrdinaryProductConversationLifecycleView, ProductConversationChainQaCompatibilityView,
    ProductConversationCloseActionView, ProductConversationCloseInspectionView,
    ProductConversationCloseLossView, ProductConversationCloseOutcomeView,
    ProductConversationClosePhaseView, ProductConversationCloseResidualView,
    ProductConversationCloseRunStatusView, ProductConversationCloseUnavailableReasonView,
    ProductConversationCloseView, ProductConversationCreationAllowedActionView,
    ProductConversationCreationRecoveryResponse, ProductConversationCreationRecoveryRow,
    ProductConversationHandoffView, ProductConversationHistorySnapshotView,
    ProductConversationLifecycleView, ProductConversationListResponse, ProductConversationListRow,
    ProductConversationPrView, ProductConversationPresentationView,
    ProductConversationReadStateView, ProductConversationSegmentView,
    ProductConversationSnapshotMetadataView, ProductConversationSnapshotView,
    ProductConversationSourceRelationView, ProductConversationSourceView,
    ProductConversationTranscriptRowView, ProductConversationWorkIdentityView,
    UpdateAutomaticContinuationRequest,
};
use super::AppState;
use super::ConflictErrorResponse;
use crate::db::{
    DbError, ProductConversationAggregate, ProductConversationCloseAvailability,
    ProductConversationCloseUnavailableReason, ProductConversationHandoff,
    ProductConversationListLifecycle, ProductConversationListProjection,
    ProductConversationSegment, ProductConversationSource, ProductConversationSourceKind,
};
use crate::send_chat_service::accepts_user_message_direct_or_steering;

const DEFAULT_MESSAGE_LIMIT: usize = 50;
const MAX_MESSAGE_LIMIT: usize = 200;
const PRODUCT_CONVERSATION_ROUTE_PREFIX: &str = "/c/";

#[derive(Debug, Deserialize)]
pub struct SnapshotQuery {
    pub before: Option<String>,
    pub message_limit: Option<usize>,
    pub open_id: Option<uuid::Uuid>,
    pub request_id: Option<uuid::Uuid>,
    #[serde(default)]
    pub boundary_representation: BoundaryRepresentation,
}

#[derive(Debug, Clone, Copy, Default, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum BoundaryRepresentation {
    #[default]
    HandoffMetadata,
    OriginalMessages,
}

#[derive(Debug, Deserialize)]
pub struct CoordinatorHistoryQuery {
    pub before: Option<String>,
    pub message_limit: Option<usize>,
    pub open_id: Option<uuid::Uuid>,
    pub request_id: Option<uuid::Uuid>,
}

#[derive(Debug, Serialize)]
#[serde(untagged)]
pub enum OrdinarySnapshotResponse {
    HandoffMetadata(ProductConversationSnapshotView),
    OriginalMessages(ProductConversationHistorySnapshotView),
}

#[derive(Debug, Deserialize)]
pub struct RenameProductConversationRequest {
    pub title: String,
}

/// User Close (REQ-WL-002f): stop the latest transcript's running turn, then run
/// one re-runnable Close. A blocked Close answers 409 `close_blocked` with the
/// inventory; an aggregate still fenced by a retained-operation attempt
/// finishes through that attempt.
pub async fn close_product_conversation(
    State(state): State<AppState>,
    Path(reference): Path<String>,
) -> Result<Json<super::types::SuccessResponse>, AppError> {
    close_for_user(&state, &reference).await
}

pub(crate) async fn close_for_user(
    state: &AppState,
    reference: &str,
) -> Result<Json<super::types::SuccessResponse>, AppError> {
    use crate::runtime::close_simple::{CloseError, CloseResult};

    let product_conversation = state
        .db
        .read_ordinary_product_conversation_snapshot(reference, None, 1)
        .await
        .map_err(db_to_app)?
        .aggregate;
    super::handlers::cancel_active_direct_turn(
        state,
        &product_conversation.latest_transcript_row_id,
    )
    .await?;
    match state
        .runtime
        .close_product_conversation("", product_conversation.product_conversation.id())
        .await
    {
        Ok(CloseResult::Closed { .. }) => Ok(Json(super::types::SuccessResponse { success: true })),
        Ok(CloseResult::AlreadyClosed) => {
            Err(AppError::Conflict(Box::new(ConflictErrorResponse::new(
                "ProductConversation is already in History",
                "close_already_history",
            ))))
        }
        Ok(CloseResult::Blocked {
            blockers,
            running_owned_processes,
        }) => Err(AppError::Conflict(Box::new(ConflictErrorResponse::new(
            blocked_summary(&blockers, &running_owned_processes),
            "close_blocked",
        )))),
        Err(CloseError::NotFound(id)) => Err(AppError::NotFound(id)),
        Err(CloseError::Storage(detail)) => Err(AppError::Internal(detail)),
    }
}

use std::fmt::Write as _;

const BLOCKED_SUMMARY_ITEMS: usize = 12;

fn blocked_summary(
    blockers: &[crate::runtime::close_simple::Blocker],
    running: &[crate::runtime::close_simple::RunningOwnedProcess],
) -> String {
    let kind = |blocker: &crate::runtime::close_simple::Blocker| {
        serde_json::to_value(blocker.kind)
            .ok()
            .and_then(|value| value.as_str().map(|kind| kind.replace('_', " ")))
            .unwrap_or_default()
    };
    let mut items: Vec<String> = blockers
        .iter()
        .take(BLOCKED_SUMMARY_ITEMS)
        .map(|blocker| match &blocker.detail {
            Some(detail) => format!("{} {} ({detail})", kind(blocker), blocker.item),
            None => format!("{} {}", kind(blocker), blocker.item),
        })
        .collect();
    if blockers.len() > BLOCKED_SUMMARY_ITEMS {
        items.push(format!(
            "and {} more",
            blockers.len() - BLOCKED_SUMMARY_ITEMS
        ));
    }
    let mut summary = format!(
        "Close is blocked; nothing was stopped, moved, or deleted. Resolve these, then Close again: {}.",
        items.join("; ")
    );
    if !running.is_empty() {
        let processes: Vec<String> = running
            .iter()
            .map(|process| format!("{} {}", process.kind, process.identity))
            .collect();
        let _ = write!(
            summary,
            " Running processes Close will stop once nothing blocks: {}.",
            processes.join("; ")
        );
    }
    summary
}

pub async fn rename_product_conversation(
    State(state): State<AppState>,
    Path(reference): Path<String>,
    Json(req): Json<RenameProductConversationRequest>,
) -> Result<Json<ProductConversationListRow>, AppError> {
    let product_conversation_id =
        conversation_actions::rename_from_user_api(&state.runtime, &reference, &req.title).await?;
    let projection = state
        .db
        .list_ordinary_product_conversation_projections()
        .await
        .map_err(db_to_app)?
        .into_iter()
        .find(|projection| projection.product_conversation_id == product_conversation_id)
        .ok_or_else(|| AppError::NotFound(product_conversation_id.to_string()))?;
    Ok(Json(single_list_row(&state, &projection).await?))
}
pub async fn regenerate_product_conversation_name(
    State(state): State<AppState>,
    Path(reference): Path<String>,
) -> Result<Json<ProductConversationListRow>, AppError> {
    let resolved = state
        .db
        .resolve_ordinary_product_conversation(&reference)
        .await
        .map_err(db_to_app)?;
    let root = state
        .db
        .get_ordinary_product_conversation(&resolved.product_conversation_id)
        .await
        .map_err(db_to_app)?
        .root
        .conversation;
    let root_id = root.id.clone();
    let owner_id = resolved.product_conversation_id.clone();
    let name_baseline = state
        .db
        .capture_conversation_name_baseline(&root_id)
        .await
        .map_err(db_to_app)?;
    let opening = state
        .runtime
        .db()
        .first_opening_message_text(&root_id)
        .await
        .map_err(|e| AppError::Internal(e.to_string()))?
        .filter(|text| !text.trim().is_empty())
        .ok_or_else(|| {
            tracing::debug!(
                conv_id = %root_id,
                "product conversation regenerate-name: no opening message; leaving title unchanged"
            );
            AppError::Internal(
                "cannot regenerate product conversation name: no opening message to summarize"
                    .to_string(),
            )
        })?;

    let (cheap_model_id, cheap_model) =
        state
            .llm_registry
            .get_cheap_model_with_id()
            .ok_or_else(|| {
                AppError::Internal(
                    "no cheap LLM model is available for name regeneration".to_string(),
                )
            })?;
    let effective_effort = state.llm_registry.effective_effort(&cheap_model_id, None);

    let generated = crate::title_generator::generate_title(
        &opening,
        cheap_model,
        effective_effort,
        state.llm_registry.output_token_limit(&cheap_model_id),
    )
    .await
    .filter(|slug| !slug.is_empty())
    .ok_or_else(|| {
        AppError::Internal(
            "product conversation name regeneration failed — the existing name is unchanged"
                .to_string(),
        )
    })?;

    let generated = normalize_product_conversation_title(&generated)?;
    let committed = state
        .runtime
        .db()
        .set_ordinary_product_conversation_title_if_unchanged(
            owner_id.as_str(),
            &generated,
            &name_baseline,
        )
        .await
        .map_err(db_to_app)?;
    if committed.is_none() {
        return Err(AppError::Internal(
            "conversation name changed while regeneration was running".to_string(),
        ));
    }
    let projection = state
        .db
        .list_ordinary_product_conversation_projections()
        .await
        .map_err(db_to_app)?
        .into_iter()
        .find(|projection| projection.product_conversation_id == owner_id)
        .ok_or_else(|| AppError::NotFound(owner_id.to_string()))?;
    Ok(Json(single_list_row(&state, &projection).await?))
}

use crate::conversation_actions::{self, normalize_product_conversation_title};

/// One position in an aggregate's history. Its size does not follow the aggregate's.
#[derive(Debug, Serialize, Deserialize)]
struct AggregateCursor {
    product_conversation_id: String,
    transcript_row_id: String,
    transcript_generation: i64,
    before_segment_ordinal: i64,
    before_sequence_id: i64,
    before_message_id: String,
}

pub fn automatic_continuation_routes() -> Router<AppState> {
    Router::new()
        .route(
            "/api/global/coordinator/history/{reference}",
            get(get_coordinator_history),
        )
        .route(
            "/api/product-conversations/{reference}/automatic-continuation",
            get(get_product_conversation_automatic_continuation)
                .put(put_product_conversation_automatic_continuation),
        )
        .route(
            "/api/global/coordinator/automatic-continuation",
            get(get_coordinator_automatic_continuation).put(put_coordinator_automatic_continuation),
        )
}

pub async fn get_product_conversation_automatic_continuation(
    State(state): State<AppState>,
    Path(reference): Path<String>,
) -> Result<Json<AutomaticContinuationView>, AppError> {
    let product_conversation_id = reference
        .parse::<ProductConversationId>()
        .map_err(|_| AppError::NotFound("ProductConversation not found".to_string()))?;
    crate::automatic_continuation_settings::read(
        &state.db,
        crate::automatic_continuation_settings::Target::Ordinary(product_conversation_id),
    )
    .await
    .map(Json)
}

pub async fn put_product_conversation_automatic_continuation(
    State(state): State<AppState>,
    Path(reference): Path<String>,
    Json(request): Json<UpdateAutomaticContinuationRequest>,
) -> Result<Json<AutomaticContinuationView>, AppError> {
    let product_conversation_id = reference
        .parse::<ProductConversationId>()
        .map_err(|_| AppError::NotFound("ProductConversation not found".to_string()))?;
    crate::automatic_continuation_settings::set(
        &state.db,
        crate::automatic_continuation_settings::Target::Ordinary(product_conversation_id),
        AutoContinueOnContextExhaustion::from(request.auto_continue_on_context_exhaustion),
    )
    .await
    .map(Json)
}

pub async fn get_coordinator_automatic_continuation(
    State(state): State<AppState>,
) -> Result<Json<AutomaticContinuationView>, AppError> {
    crate::automatic_continuation_settings::read(
        &state.db,
        crate::automatic_continuation_settings::Target::Coordinator,
    )
    .await
    .map(Json)
}

pub async fn put_coordinator_automatic_continuation(
    State(state): State<AppState>,
    Json(request): Json<UpdateAutomaticContinuationRequest>,
) -> Result<Json<AutomaticContinuationView>, AppError> {
    crate::automatic_continuation_settings::set(
        &state.db,
        crate::automatic_continuation_settings::Target::Coordinator,
        AutoContinueOnContextExhaustion::from(request.auto_continue_on_context_exhaustion),
    )
    .await
    .map(Json)
}

pub async fn list_product_conversations(
    State(state): State<AppState>,
) -> Result<Json<ProductConversationListResponse>, AppError> {
    let projections = state
        .db
        .list_ordinary_product_conversation_projections()
        .await
        .map_err(db_to_app)?;
    let read_states = state
        .db
        .list_product_conversation_read_states()
        .await
        .map_err(db_to_app)?;
    let coordinator = read_states
        .iter()
        .find(|entry| {
            entry.kind
                == phoenix_core::domain::product_conversation::ProductConversationKind::Coordinator
        })
        .map(|entry| CoordinatorListEntryView {
            product_conversation_id: entry.product_conversation_id.to_string(),
            read_state: entry.read_state.into(),
        });
    let by_product: std::collections::HashMap<&str, phoenix_db::ProductConversationReadState> =
        read_states
            .iter()
            .map(|entry| (entry.product_conversation_id.as_str(), entry.read_state))
            .collect();
    let cached_prs = cached_prs_for_projections(&state, &projections).await?;
    let monitored = state
        .db
        .monitored_product_conversations()
        .await
        .map_err(db_to_app)?;
    let rows = projections
        .iter()
        .map(|projection| {
            let read_state = by_product
                .get(projection.product_conversation_id.as_str())
                .copied()
                .unwrap_or(phoenix_db::ProductConversationReadState::Read);
            let cached_pr = projection
                .latest_work_scope_id
                .as_ref()
                .and_then(|scope| cached_prs.get(&work_scope_key(scope)));
            list_row(
                projection,
                read_state,
                cached_pr,
                monitored.get(projection.product_conversation_id.as_str()),
            )
        })
        .collect();
    Ok(Json(ProductConversationListResponse {
        product_conversations: rows,
        coordinator,
    }))
}

fn work_scope_key(scope: &phoenix_core::work_scope::WorkScopeId) -> String {
    phoenix_core::work_scope::ResourceScopeKey::Work(scope.clone()).stable_key()
}

async fn cached_prs_for_projections(
    state: &AppState,
    projections: &[ProductConversationListProjection],
) -> Result<std::collections::HashMap<String, ProductConversationPrView>, AppError> {
    let scopes: Vec<_> = projections
        .iter()
        .filter_map(|projection| projection.latest_work_scope_id.clone())
        .collect();
    Ok(state
        .db
        .primary_work_scope_pr_associations(&scopes)
        .await
        .map_err(db_to_app)?
        .into_iter()
        .filter_map(|(key, pr)| {
            let summary = super::handlers::sidebar_cached_pr_summary(&pr);
            ProductConversationPrView::from_summary(&summary).map(|view| (key, view))
        })
        .collect())
}

async fn single_list_row(
    state: &AppState,
    projection: &ProductConversationListProjection,
) -> Result<ProductConversationListRow, AppError> {
    let read_state = product_read_state(state, &projection.product_conversation_id).await?;
    let cached_prs = cached_prs_for_projections(state, std::slice::from_ref(projection)).await?;
    let cached_pr = projection
        .latest_work_scope_id
        .as_ref()
        .and_then(|scope| cached_prs.get(&work_scope_key(scope)));
    let monitored = state
        .db
        .monitored_product_conversations()
        .await
        .map_err(db_to_app)?;
    Ok(list_row(
        projection,
        read_state,
        cached_pr,
        monitored.get(projection.product_conversation_id.as_str()),
    ))
}

async fn product_read_state(
    state: &AppState,
    product_conversation_id: &ProductConversationId,
) -> Result<phoenix_db::ProductConversationReadState, AppError> {
    state
        .db
        .product_conversation_read_state(product_conversation_id)
        .await
        .map_err(db_to_app)?
        .ok_or_else(|| AppError::NotFound(product_conversation_id.to_string()))
}

fn parse_product_conversation_id(reference: &str) -> Result<ProductConversationId, AppError> {
    ProductConversationId::parse(reference.to_owned())
        .map_err(|_| AppError::NotFound(reference.to_owned()))
}

pub async fn mark_product_conversation_read(
    State(state): State<AppState>,
    Path(reference): Path<String>,
    Json(request): Json<super::types::MarkProductConversationReadRequest>,
) -> Result<Json<ProductConversationReadStateView>, AppError> {
    let id = parse_product_conversation_id(&reference)?;
    state
        .db
        .mark_product_conversation_read(&id, request.kind.into())
        .await
        .map_err(db_to_app)?;
    Ok(Json(product_read_state(&state, &id).await?.into()))
}

pub async fn mark_product_conversation_unread(
    State(state): State<AppState>,
    Path(reference): Path<String>,
) -> Result<Json<ProductConversationReadStateView>, AppError> {
    let id = parse_product_conversation_id(&reference)?;
    state
        .db
        .mark_product_conversation_unread(&id)
        .await
        .map_err(db_to_app)?;
    Ok(Json(product_read_state(&state, &id).await?.into()))
}

#[derive(Deserialize)]
pub struct ProductCreationRecoveryQuery {
    #[serde(default)]
    cursor: Option<String>,
}

pub async fn list_product_conversation_creations(
    State(state): State<AppState>,
    Query(query): Query<ProductCreationRecoveryQuery>,
) -> Result<Json<ProductConversationCreationRecoveryResponse>, AppError> {
    let cursor = query
        .cursor
        .as_deref()
        .map(decode_recovery_cursor)
        .transpose()?;
    let mut jobs = state
        .db
        .list_product_creation_recovery_jobs(cursor)
        .await
        .map_err(db_to_app)?;
    let has_more = jobs.len() > 50;
    jobs.truncate(50);
    let next_cursor = has_more
        .then(|| jobs.last())
        .flatten()
        .map(|job| encode_recovery_cursor(job.updated_at.timestamp_micros(), &job.request_id));
    let rows = jobs
        .into_iter()
        .map(|job| ProductConversationCreationRecoveryRow {
            request_id: job.request_id,
            published_product_conversation_id: job.published_product_conversation_id,
            status: job.status.clone(),
            cwd: job.intent.cwd,
            objective: job.intent.objective,
            model: job.intent.model,
            effort: job.intent.effort,
            llm_language: Some(job.intent.llm_language),
            images: job.intent.images,
            updated_at: job.updated_at.to_rfc3339(),
            last_error: job.last_error,
            allowed_actions: creation_allowed_actions(&job.status, job.delivery_retryable),
        })
        .collect();
    Ok(Json(ProductConversationCreationRecoveryResponse {
        product_creations: rows,
        next_cursor,
    }))
}

pub async fn get_coordinator_history(
    State(state): State<AppState>,
    Path(reference): Path<String>,
    Query(query): Query<CoordinatorHistoryQuery>,
) -> Result<Json<CoordinatorConversationSnapshotView>, AppError> {
    let span = if query.before.is_none() && query.open_id.is_some() {
        tracing::info_span!(target: "phoenix_ide::otel", "coordinator.history_open",
            "open.id" = query.open_id.as_ref().map(uuid::Uuid::to_string),
            "product_conversation.id" = tracing::field::Empty)
    } else if query.open_id.is_some() || query.request_id.is_some() {
        tracing::info_span!(target: "phoenix_ide::otel", "coordinator.history_request",
            "open.id" = query.open_id.as_ref().map(uuid::Uuid::to_string),
            "request.id" = query.request_id.as_ref().map(uuid::Uuid::to_string))
    } else {
        tracing::Span::none()
    };
    get_coordinator_history_snapshot(state, reference, query)
        .instrument(span)
        .await
}

async fn get_coordinator_history_snapshot(
    state: AppState,
    reference: String,
    query: CoordinatorHistoryQuery,
) -> Result<Json<CoordinatorConversationSnapshotView>, AppError> {
    let limit = message_limit(query.message_limit)?;
    let cursor = query.before.as_deref().map(decode_cursor).transpose()?;
    let snapshot = state
        .db
        .read_coordinator_product_conversation_snapshot(
            &reference,
            cursor.as_ref().map(|cursor| {
                (
                    cursor.before_segment_ordinal,
                    cursor.before_sequence_id,
                    cursor.before_message_id.clone(),
                )
            }),
            limit + 1,
        )
        .await
        .map_err(db_to_app)?;
    let aggregate = snapshot.aggregate;
    tracing::Span::current().record(
        "product_conversation.id",
        aggregate.product_conversation.id().as_str(),
    );
    if let Some(cursor) = &cursor {
        validate_cursor(&aggregate, cursor)?;
    }
    let (messages, has_older, page, _) = aggregate_messages(
        &state.db,
        &aggregate,
        snapshot.messages,
        limit,
        BoundaryRepresentation::OriginalMessages,
    )
    .await;
    let latest = &aggregate
        .segments
        .last()
        .expect("aggregate has segment")
        .transcript_row
        .conversation;
    let writable = (accepts_user_message_direct_or_steering(&latest.state)
        && latest.continued_in_conv_id.is_none()
        && !snapshot.latest_opening.is_pending())
    .then(|| latest.id.clone());
    Ok(Json(CoordinatorConversationSnapshotView {
        product_conversation_id: aggregate.product_conversation.id().to_string(),
        canonical_route: format!("/global/{}", aggregate.latest_transcript_row_id),
        requested_transcript_row_id: snapshot.requested_transcript_row_id,
        canonical_root: ProductConversationTranscriptRowView {
            transcript_row_id: aggregate.root.conversation.id.clone(),
            slug: aggregate.root.conversation.slug.clone(),
            title: aggregate.root.conversation.title.clone(),
        },
        latest_transcript_row_id: aggregate.latest_transcript_row_id.clone(),
        writable_transcript_row_id: writable,
        latest_opening: snapshot.latest_opening.into(),
        updated_at: aggregate.updated_at.to_rfc3339(),
        segments: page_segments(&aggregate, cursor.as_ref())
            .map(|segment| history_segment_view(segment, &messages))
            .collect(),
        boundaries: history_boundaries(&aggregate),
        before: has_older.then(|| encode_cursor(&next_cursor(&aggregate, &page))),
        has_older,
    }))
}

fn history_boundaries(
    aggregate: &ProductConversationAggregate,
) -> Vec<ConversationHistoryBoundaryView> {
    aggregate
        .segments
        .iter()
        .filter_map(|segment| {
            let handoff = segment.handoff.as_ref()?;
            Some(ConversationHistoryBoundaryView {
                message_id: handoff.continuation_message_id().to_owned(),
                represented_successor_opening_message_id: handoff
                    .accepted_is_duplicate_summary()
                    .then(|| handoff.accepted_successor_message_id().map(str::to_owned))
                    .flatten(),
                predecessor_transcript_row_id: segment.transcript_row.conversation.id.clone(),
                successor_transcript_row_id: segment
                    .transcript_row
                    .conversation
                    .continued_in_conv_id
                    .clone()?,
                segment_ordinal: segment.transcript_row.segment_ordinal,
            })
        })
        .collect()
}

pub async fn get_product_conversation(
    State(state): State<AppState>,
    Path(reference): Path<String>,
    Query(query): Query<SnapshotQuery>,
) -> Result<Json<OrdinarySnapshotResponse>, AppError> {
    let open_id = query.open_id;
    let request_id = query.request_id;
    async move {
        let message_limit = message_limit(query.message_limit)?;
        let cursor = query.before.as_deref().map(decode_cursor).transpose()?;
        let snapshot = state
            .db
            .read_ordinary_product_conversation_snapshot(
                &reference,
                cursor.as_ref().map(|cursor| {
                    (
                        cursor.before_segment_ordinal,
                        cursor.before_sequence_id,
                        cursor.before_message_id.clone(),
                    )
                }),
                message_limit + 1,
            )
            .await
            .map_err(db_to_app)?;
        if let Some(cursor) = &cursor {
            validate_cursor(&snapshot.aggregate, cursor)?;
        }
        Ok(Json(
            snapshot_view(
                &state,
                snapshot,
                cursor,
                message_limit,
                query.boundary_representation,
            )
            .instrument(tracing::info_span!(
                target: "phoenix_ide::otel",
                "product_conversation.post_snapshot_projection"
            ))
            .await?,
        ))
    }
    .instrument(tracing::info_span!(
        target: "phoenix_ide::otel",
        "product_conversation.detail_get",
        "open.id" = open_id.map(|id| id.to_string()).as_deref(),
        "request.id" = request_id.map(|id| id.to_string()).as_deref(),
    ))
    .await
}

pub(super) fn percent_encode_route_segment(value: &str) -> String {
    use std::fmt::Write;

    let mut encoded = String::with_capacity(value.len());
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            encoded.push(char::from(byte));
        } else {
            let _ = write!(encoded, "%{byte:02X}");
        }
    }
    encoded
}

pub(crate) fn product_route(slug: Option<&str>, product_id: &str) -> String {
    format!(
        "{PRODUCT_CONVERSATION_ROUTE_PREFIX}{}",
        percent_encode_route_segment(slug.unwrap_or(product_id))
    )
}

pub(crate) fn exact_transcript_route(
    id: &phoenix_core::domain::close::TranscriptConversationId,
) -> String {
    let encoded = percent_encode_route_segment(id.as_str());
    format!("{PRODUCT_CONVERSATION_ROUTE_PREFIX}{encoded}?source_transcript={encoded}")
}

pub(crate) fn canonical_product_route_shape(route: &str) -> bool {
    let Some(segment) = route.strip_prefix(PRODUCT_CONVERSATION_ROUTE_PREFIX) else {
        return false;
    };
    if segment.is_empty() || segment.contains('/') || segment.contains('?') || segment.contains('#')
    {
        return false;
    }
    let Ok(decoded) = percent_encoding::percent_decode_str(segment).decode_utf8() else {
        return false;
    };
    let Ok(id) = ProductConversationId::parse(decoded.as_ref()) else {
        return false;
    };
    product_route(None, id.as_str()) == route
}

#[cfg(test)]
#[test]
fn canonical_product_route_shape_requires_one_canonical_stable_id_segment() {
    assert!(canonical_product_route_shape("/c/product%20id"));
    assert!(!canonical_product_route_shape("/c/"));
    assert!(!canonical_product_route_shape("/c/product/id"));
    assert!(!canonical_product_route_shape("/c/product%2fid"));
    assert!(!canonical_product_route_shape("/c/product?id=other"));
    assert!(!canonical_product_route_shape(
        "https://peer.invalid/c/product"
    ));
}

#[cfg(test)]
#[test]
fn exact_transcript_route_preserves_exact_source_identity() {
    let transcript = TranscriptConversationId::parse("transcript / one").unwrap();
    assert_eq!(
        exact_transcript_route(&transcript),
        "/c/transcript%20%2F%20one?source_transcript=transcript%20%2F%20one"
    );
}

pub(crate) fn canonical_route(aggregate: &ProductConversationAggregate) -> String {
    product_route(
        aggregate.root.conversation.slug.as_deref(),
        aggregate.product_conversation.id().as_str(),
    )
}

fn encode_recovery_cursor(updated_at_micros: i64, request_id: &str) -> String {
    format!("{updated_at_micros}:{request_id}")
}

fn decode_recovery_cursor(cursor: &str) -> Result<(i64, String), AppError> {
    let (updated_at, request_id) = cursor
        .split_once(':')
        .ok_or_else(|| AppError::BadRequest("invalid recovery cursor".to_string()))?;
    let updated_at = updated_at
        .parse()
        .map_err(|_| AppError::BadRequest("invalid recovery cursor".to_string()))?;
    if request_id.is_empty() {
        return Err(AppError::BadRequest("invalid recovery cursor".to_string()));
    }
    Ok((updated_at, request_id.to_string()))
}

pub(super) fn creation_allowed_actions(
    status: &str,
    delivery_retryable: bool,
) -> Vec<ProductConversationCreationAllowedActionView> {
    let mut actions = Vec::with_capacity(2);
    match status {
        "accepted" | "claimed" | "retry_scheduled" => {
            actions.push(ProductConversationCreationAllowedActionView::Cancel);
            actions.push(ProductConversationCreationAllowedActionView::Delete);
        }
        "delivery_pending" => {
            actions.push(ProductConversationCreationAllowedActionView::Cancel);
        }
        "delivery_failed" => {
            if delivery_retryable {
                actions.push(ProductConversationCreationAllowedActionView::RetryDelivery);
            }
        }
        "failed" | "cancelled" => {
            actions.push(ProductConversationCreationAllowedActionView::Delete);
            actions.push(ProductConversationCreationAllowedActionView::StartOver);
        }
        "cancelling" | "cleanup_ambiguous" => {
            actions.push(ProductConversationCreationAllowedActionView::Delete);
        }
        _ => {}
    }
    actions
}

#[cfg(test)]
mod creation_allowed_actions_tests {
    use super::{creation_allowed_actions, ProductConversationCreationAllowedActionView};

    #[test]
    fn permanent_delivery_failure_has_no_backend_recovery_actions() {
        assert!(creation_allowed_actions("delivery_failed", false).is_empty());
    }

    #[test]
    fn pending_delivery_offers_cancel_only() {
        for delivery_retryable in [false, true] {
            assert_eq!(
                creation_allowed_actions("delivery_pending", delivery_retryable),
                vec![ProductConversationCreationAllowedActionView::Cancel]
            );
        }
    }

    #[test]
    fn transient_delivery_failure_offers_retry_only() {
        assert_eq!(
            creation_allowed_actions("delivery_failed", true),
            vec![ProductConversationCreationAllowedActionView::RetryDelivery]
        );
    }

    #[test]
    fn published_creation_has_no_recovery_actions() {
        for delivery_retryable in [false, true] {
            assert!(creation_allowed_actions("published", delivery_retryable).is_empty());
        }
    }
}

pub(crate) fn list_row(
    projection: &ProductConversationListProjection,
    read_state: phoenix_db::ProductConversationReadState,
    cached_pr: Option<&ProductConversationPrView>,
    monitored: Option<&phoenix_db::MonitoredProductConversation>,
) -> ProductConversationListRow {
    ProductConversationListRow {
        product_conversation_id: projection.product_conversation_id.to_string(),
        canonical_route: product_route(
            projection.root_slug.as_deref(),
            projection.product_conversation_id.as_str(),
        ),
        canonical_root: ProductConversationTranscriptRowView {
            transcript_row_id: projection.root_transcript_row_id.clone(),
            slug: projection.root_slug.clone(),
            title: projection.root_title.clone(),
        },
        lifecycle: match projection.lifecycle {
            ProductConversationListLifecycle::Open { close_availability } => {
                ProductConversationLifecycleView::Open {
                    close_action: close_action_view(close_availability),
                }
            }
            ProductConversationListLifecycle::History => ProductConversationLifecycleView::History,
        },
        latest_transcript_row_id: projection.latest_transcript_row_id.clone(),
        updated_at: projection.updated_at.to_rfc3339(),
        presentation: presentation(
            projection.root_title.as_deref(),
            projection.root_slug.as_deref(),
            &projection.latest_state,
            projection.latest_continued_in_conv_id.is_some(),
            &projection.latest_transcript_row_id,
        ),
        read_state: read_state.into(),
        cached_pr: cached_pr.cloned(),
        monitored: monitored.is_some(),
        question_with_coordinator_since: monitored.and_then(|monitored| {
            question_with_coordinator_since(monitored, &projection.latest_state)
        }),
    }
}

/// When the Coordinator was handed the conversation's current question.
///
/// `None` unless the latest transcript waits on a question whose request the
/// watch reported; a question asked before the watch began stays the user's.
fn question_with_coordinator_since(
    monitored: &phoenix_db::MonitoredProductConversation,
    latest_state: &crate::state_machine::ConvState,
) -> Option<String> {
    let crate::state_machine::ConvState::AwaitingUserResponse {
        request_authority, ..
    } = latest_state
    else {
        return None;
    };
    let current = request_authority.request_id()?;
    let reported = monitored.latest_question.as_ref()?;
    if reported.request_id != current.to_string() {
        return None;
    }
    chrono::DateTime::<chrono::Utc>::from_timestamp_micros(reported.reported_at_us)
        .map(|at| at.to_rfc3339())
}

fn close_action_view(
    availability: ProductConversationCloseAvailability,
) -> ProductConversationCloseActionView {
    match availability {
        ProductConversationCloseAvailability::Available => {
            ProductConversationCloseActionView::Available
        }
        ProductConversationCloseAvailability::Unavailable(reason) => {
            let reason = match reason {
                ProductConversationCloseUnavailableReason::ActiveCloseAttempt => {
                    ProductConversationCloseUnavailableReasonView::ActiveCloseAttempt
                }
                ProductConversationCloseUnavailableReason::AwaitingTaskApproval => {
                    ProductConversationCloseUnavailableReasonView::AwaitingTaskApproval
                }
                ProductConversationCloseUnavailableReason::AwaitingContinuation => {
                    ProductConversationCloseUnavailableReasonView::AwaitingContinuation
                }
                ProductConversationCloseUnavailableReason::HandedOffWithoutContinuation => {
                    ProductConversationCloseUnavailableReasonView::HandedOffWithoutContinuation
                }
            };
            ProductConversationCloseActionView::Unavailable { reason }
        }
    }
}

#[allow(clippy::too_many_lines)]
async fn snapshot_view(
    state: &AppState,
    snapshot: crate::db::ProductConversationSnapshotRead,
    cursor: Option<AggregateCursor>,
    message_limit: usize,
    representation: BoundaryRepresentation,
) -> Result<OrdinarySnapshotResponse, AppError> {
    let crate::db::ProductConversationSnapshotRead {
        mut aggregate,
        latest_opening,
        close,
        requested_transcript_row_id,
        messages: page,
    } = snapshot;
    let lifecycle = aggregate
        .product_conversation
        .ordinary_lifecycle()
        .expect("ordinary aggregate read returned Coordinator");
    let writable = close.is_none() && !latest_opening.is_pending();
    let close = match close {
        Some(projection) => {
            use phoenix_core::domain::close::CloseCompletionOutcome;
            let failures = if matches!(
                projection.obligation.close_outcome(),
                Some(
                    CloseCompletionOutcome::ArchivedCleanupAttention
                        | CloseCompletionOutcome::CloseIncomplete
                )
            ) {
                state
                    .db
                    .list_close_cleanup_failures(projection.obligation.attempt_id().as_str())
                    .await
                    .map_err(db_to_app)?
            } else {
                Vec::new()
            };
            Some(close_view(projection, failures))
        }
        None => None,
    };
    let (messages, has_older, page_messages, boundary_message_ids) =
        aggregate_messages(&state.db, &aggregate, page, message_limit, representation).await;
    let source = match aggregate.source.as_mut() {
        Some(source) => {
            source.deleted = state
                .db
                .source_conversation_is_deleted(source)
                .await
                .map_err(db_to_app)?;
            Some(source_view(source))
        }
        None => None,
    };
    let root_id = aggregate.root.conversation.id.clone();
    let root_title = aggregate.root.conversation.title.as_deref();
    let latest_id = aggregate.latest_transcript_row_id.clone();
    let metadata = ProductConversationSnapshotMetadataView {
        product_conversation_id: aggregate.product_conversation.id().to_string(),
        canonical_route: canonical_route(&aggregate),
        close,
        requested_transcript_row_id,
        canonical_root: ProductConversationTranscriptRowView {
            transcript_row_id: aggregate.root.conversation.id.clone(),
            slug: aggregate.root.conversation.slug.clone(),
            title: root_title.map(str::to_owned),
        },
        ordinary_lifecycle: lifecycle_view(lifecycle),
        latest_transcript_row_id: latest_id.clone(),
        writable_transcript_row_id: if writable {
            writable_transcript_row_id(lifecycle, &aggregate)
        } else {
            None
        },
        latest_opening: latest_opening.into(),
        updated_at: aggregate.updated_at.to_rfc3339(),
        presentation: presentation(
            root_title,
            aggregate.root.conversation.slug.as_deref(),
            &aggregate
                .segments
                .last()
                .expect("aggregate has segment")
                .transcript_row
                .conversation
                .state,
            aggregate
                .segments
                .last()
                .expect("aggregate has segment")
                .transcript_row
                .conversation
                .continued_in_conv_id
                .is_some(),
            &latest_id,
        ),
        work_identity: work_identity(&aggregate),
        source,
        chain_qa_compatibility: (aggregate.segments.len() > 1).then(|| {
            ProductConversationChainQaCompatibilityView {
                url: format!("/api/chains/{root_id}"),
                root_transcript_row_id: root_id,
            }
        }),
    };
    let before = has_older.then(|| encode_cursor(&next_cursor(&aggregate, &page_messages)));
    Ok(match representation {
        BoundaryRepresentation::HandoffMetadata => {
            OrdinarySnapshotResponse::HandoffMetadata(ProductConversationSnapshotView {
                metadata,
                segments: page_segments(&aggregate, cursor.as_ref())
                    .map(|segment| segment_view(segment, &messages, &boundary_message_ids))
                    .collect(),
                before,
                has_older,
            })
        }
        BoundaryRepresentation::OriginalMessages => {
            OrdinarySnapshotResponse::OriginalMessages(ProductConversationHistorySnapshotView {
                metadata,
                segments: page_segments(&aggregate, cursor.as_ref())
                    .map(|segment| history_segment_view(segment, &messages))
                    .collect(),
                boundaries: history_boundaries(&aggregate),
                before,
                has_older,
            })
        }
    })
}

type AggregatePageMessages =
    std::collections::HashMap<String, Vec<crate::api::wire::EnrichedMessage>>;
type AggregatePage = (
    AggregatePageMessages,
    bool,
    Vec<(i64, crate::db::Message)>,
    std::collections::HashSet<String>,
);

async fn aggregate_messages(
    db: &crate::db::Database,
    aggregate: &ProductConversationAggregate,
    mut messages: Vec<(i64, crate::db::Message)>,
    limit: usize,
    representation: BoundaryRepresentation,
) -> AggregatePage {
    let has_older = messages.len() > limit;
    messages.truncate(limit);
    let presentations = super::event_presentation::EventPresentations::load(
        db,
        messages.iter().map(|(_, message)| message),
    )
    .await;
    let boundary_message_ids = aggregate
        .segments
        .iter()
        .filter_map(|segment| segment.handoff.as_ref())
        .flat_map(|handoff| {
            std::iter::once(handoff.continuation_message_id()).chain(
                handoff
                    .accepted_is_duplicate_summary()
                    .then(|| handoff.accepted_successor_message_id())
                    .flatten(),
            )
        })
        .collect::<std::collections::HashSet<_>>();
    let mut by_segment = std::collections::HashMap::<String, Vec<_>>::new();
    for (ordinal, message) in &messages {
        let _ = ordinal;
        let duplicate_opening = aggregate
            .segments
            .iter()
            .filter_map(|segment| segment.handoff.as_ref())
            .any(|handoff| {
                handoff.accepted_is_duplicate_summary()
                    && handoff.accepted_successor_message_id() == Some(message.message_id.as_str())
            });
        if !duplicate_opening
            && (representation == BoundaryRepresentation::OriginalMessages
                || !boundary_message_ids.contains(message.message_id.as_str()))
        {
            by_segment
                .entry(message.conversation_id.clone())
                .or_default()
                .push(presentations.enrich(message));
        }
    }
    for segment_messages in by_segment.values_mut() {
        segment_messages.sort_by(|left, right| {
            left.sequence_id
                .cmp(&right.sequence_id)
                .then_with(|| left.message_id.cmp(&right.message_id))
        });
    }
    let page_boundary_message_ids = messages
        .iter()
        .map(|(_, message)| message.message_id.clone())
        .filter(|message_id| boundary_message_ids.contains(message_id.as_str()))
        .collect();
    (by_segment, has_older, messages, page_boundary_message_ids)
}

fn next_cursor(
    aggregate: &ProductConversationAggregate,
    page_messages: &[(i64, crate::db::Message)],
) -> AggregateCursor {
    let (segment_ordinal, message) = page_messages
        .last()
        .expect("cursor emitted only for a non-empty page");
    let member = segment_at(aggregate, *segment_ordinal)
        .expect("page messages belong to the aggregate read in the same snapshot");
    AggregateCursor {
        product_conversation_id: aggregate.product_conversation.id().to_string(),
        transcript_row_id: member.id.clone(),
        transcript_generation: member.transcript_generation,
        before_segment_ordinal: *segment_ordinal,
        before_sequence_id: message.sequence_id,
        before_message_id: message.message_id.clone(),
    }
}

/// Members newer than the cursor's are left to a read without one, which also carries the new head.
fn page_segments<'a>(
    aggregate: &'a ProductConversationAggregate,
    cursor: Option<&AggregateCursor>,
) -> impl Iterator<Item = &'a ProductConversationSegment> {
    let newest = cursor.map_or(i64::MAX, |cursor| cursor.before_segment_ordinal);
    aggregate
        .segments
        .iter()
        .filter(move |segment| segment.transcript_row.segment_ordinal <= newest)
}

fn segment_at(
    aggregate: &ProductConversationAggregate,
    ordinal: i64,
) -> Option<&crate::db::Conversation> {
    aggregate
        .segments
        .iter()
        .map(|segment| &segment.transcript_row)
        .find(|row| row.segment_ordinal == ordinal)
        .map(|row| &row.conversation)
}

fn history_segment_view(
    segment: &ProductConversationSegment,
    messages: &AggregatePageMessages,
) -> ConversationHistorySegmentView {
    ConversationHistorySegmentView {
        segment_ordinal: segment.transcript_row.segment_ordinal,
        transcript_row_id: segment.transcript_row.conversation.id.clone(),
        slug: segment.transcript_row.conversation.slug.clone(),
        title: segment.transcript_row.conversation.title.clone(),
        messages: messages
            .get(&segment.transcript_row.conversation.id)
            .cloned()
            .unwrap_or_default(),
    }
}

fn segment_view(
    segment: &ProductConversationSegment,
    messages: &std::collections::HashMap<String, Vec<crate::api::wire::EnrichedMessage>>,
    page_boundary_message_ids: &std::collections::HashSet<String>,
) -> ProductConversationSegmentView {
    ProductConversationSegmentView {
        segment_ordinal: segment.transcript_row.segment_ordinal,
        transcript_row_id: segment.transcript_row.conversation.id.clone(),
        slug: segment.transcript_row.conversation.slug.clone(),
        title: segment.transcript_row.conversation.title.clone(),
        messages: messages
            .get(&segment.transcript_row.conversation.id)
            .cloned()
            .unwrap_or_default(),
        handoff: segment
            .handoff
            .as_ref()
            .filter(|handoff| page_boundary_message_ids.contains(handoff.continuation_message_id()))
            .map(handoff_view),
    }
}

fn handoff_view(handoff: &ProductConversationHandoff) -> ProductConversationHandoffView {
    match handoff {
        ProductConversationHandoff::Completed {
            predecessor_transcript_row_id,
            successor_transcript_row_id,
            continuation_message_id,
            accepted_successor_message_id,
            opening_authority,
            summary,
            ..
        } => ProductConversationHandoffView::Completed {
            predecessor_transcript_row_id: predecessor_transcript_row_id.clone(),
            successor_transcript_row_id: successor_transcript_row_id.clone(),
            continuation_message_id: continuation_message_id.clone(),
            accepted_successor_message_id: accepted_successor_message_id.clone(),
            opening_authority: *opening_authority,
            summary: summary.clone(),
        },
        ProductConversationHandoff::Historical {
            predecessor_transcript_row_id,
            successor_transcript_row_id,
            continuation_message_id,
            summary,
        } => ProductConversationHandoffView::Historical {
            predecessor_transcript_row_id: predecessor_transcript_row_id.clone(),
            successor_transcript_row_id: successor_transcript_row_id.clone(),
            continuation_message_id: continuation_message_id.clone(),
            summary: summary.clone(),
        },
    }
}

fn presentation(
    root_title: Option<&str>,
    root_slug: Option<&str>,
    latest_state: &crate::state_machine::ConvState,
    latest_has_successor: bool,
    fallback_id: &str,
) -> ProductConversationPresentationView {
    let display_name = root_title.or(root_slug).unwrap_or(fallback_id).to_string();
    if matches!(
        latest_state,
        crate::state_machine::ConvState::ContextExhausted { .. }
    ) && !latest_has_successor
    {
        ProductConversationPresentationView::NeedsAction { display_name }
    } else {
        let presentation_mode = if matches!(
            latest_state,
            crate::state_machine::ConvState::ContextExhausted { .. }
        ) {
            "done"
        } else {
            latest_state.presentation_mode()
        };
        ProductConversationPresentationView::State {
            display_name,
            presentation_mode: presentation_mode.to_string(),
        }
    }
}

fn work_identity(
    aggregate: &ProductConversationAggregate,
) -> Option<ProductConversationWorkIdentityView> {
    let row = aggregate
        .segments
        .iter()
        .rev()
        .find(|segment| segment.transcript_row.work_identity.is_some())?;
    let identity = row.transcript_row.work_identity.as_ref()?;
    Some(ProductConversationWorkIdentityView {
        work_transcript_row_id: row.transcript_row.conversation.id.clone(),
        worktree_path: identity.worktree_path.clone(),
        branch_name: identity.branch_name.clone(),
        base_branch: identity.base_branch.clone(),
        task_id: identity.task_id.clone(),
        task_title: identity.task_title.clone(),
    })
}

fn source_view(source: &ProductConversationSource) -> ProductConversationSourceView {
    let relation = match source.relation_kind {
        ProductConversationSourceKind::ApprovedTask => {
            ProductConversationSourceRelationView::ApprovedTask
        }
    };
    if source.deleted {
        ProductConversationSourceView::Deleted {
            source_product_conversation_id: source.source_product_conversation_id.to_string(),
            source_conversation_id: source.source_conversation_id.clone(),
            relation,
            relation_key: source.relation_key.clone(),
        }
    } else {
        ProductConversationSourceView::Present {
            source_product_conversation_id: source.source_product_conversation_id.to_string(),
            source_conversation_id: source.source_conversation_id.clone(),
            relation,
            relation_key: source.relation_key.clone(),
        }
    }
}

fn writable_transcript_row_id(
    lifecycle: OrdinaryProductConversationLifecycle,
    aggregate: &ProductConversationAggregate,
) -> Option<String> {
    if lifecycle != OrdinaryProductConversationLifecycle::Open {
        return None;
    }
    let latest = &aggregate.segments.last()?.transcript_row.conversation;
    accepts_user_message_direct_or_steering(&latest.state).then(|| latest.id.clone())
}

fn validate_cursor(
    aggregate: &ProductConversationAggregate,
    cursor: &AggregateCursor,
) -> Result<(), AppError> {
    let member = segment_at(aggregate, cursor.before_segment_ordinal);
    if cursor.product_conversation_id != aggregate.product_conversation.id().as_str()
        || !member.is_some_and(|member| {
            member.id == cursor.transcript_row_id
                && member.transcript_generation == cursor.transcript_generation
        })
    {
        return Err(AppError::BadRequest(
            "stale or mismatched product conversation cursor".to_string(),
        ));
    }
    Ok(())
}

fn close_failure_view(
    failure: crate::db::CloseCleanupFailure,
) -> super::types::ProductConversationCloseFailureView {
    use super::types::{
        ProductConversationCloseFailureReasonView as Reason, ProductConversationCloseFailureView,
        ProductConversationCloseRemainingResourceView,
        ProductConversationCloseResourceDispositionView as Disposition,
        ProductConversationCloseResourceKindView as Kind,
        ProductConversationCloseStopCertaintyView as Stop,
    };
    use crate::db::CloseCleanupResourceDisposition;
    use phoenix_core::domain::close::{
        CloseStopCertainty, RetiredResourceKind, RetirementFailureReason,
    };

    let occurrence = failure.occurrence;
    ProductConversationCloseFailureView {
        occurrence_id: occurrence.failure_occurrence_id,
        reason: match occurrence.reason {
            RetirementFailureReason::RemovalFailed => Reason::RemovalFailed,
            RetirementFailureReason::StillSharedByLiveOwner => Reason::StillSharedByLiveOwner,
            RetirementFailureReason::ResidualProcessAlive => Reason::ResidualProcessAlive,
            RetirementFailureReason::IdentityNotProven => Reason::IdentityNotProven,
            RetirementFailureReason::Interrupted => Reason::Interrupted,
            RetirementFailureReason::ManualRepairRequired => Reason::ManualRepairRequired,
        },
        detail: occurrence.detail,
        stop_certainty: match occurrence.stop_certainty {
            CloseStopCertainty::ConversationAndProcessesStopped { confirmed_at_us } => {
                Stop::ConversationAndProcessesStopped {
                    confirmed_at_us: confirmed_at_us.to_string(),
                }
            }
            CloseStopCertainty::ShutdownUncertain => Stop::ShutdownUncertain,
        },
        remaining_resources: occurrence
            .remaining_resources
            .into_iter()
            .map(|resource| ProductConversationCloseRemainingResourceView {
                scope: resource.scope.as_str().to_owned(),
                resource_kind: match resource.resource.kind() {
                    RetiredResourceKind::Worktree => Kind::Worktree,
                    RetiredResourceKind::WorkScope => Kind::WorkScope,
                    RetiredResourceKind::BashProcessGroup => Kind::BashProcessGroup,
                    RetiredResourceKind::TmuxServer => Kind::TmuxServer,
                    RetiredResourceKind::PtySession => Kind::PtySession,
                    RetiredResourceKind::BrowserSession => Kind::BrowserSession,
                    RetiredResourceKind::EquivalentLiveResource => Kind::EquivalentLiveResource,
                },
                identity: resource.resource.identity().value(),
                disposition: match resource.disposition {
                    CloseCleanupResourceDisposition::Failed => Disposition::Failed,
                    CloseCleanupResourceDisposition::Residual => Disposition::Residual,
                    CloseCleanupResourceDisposition::Unattempted => Disposition::Unattempted,
                    CloseCleanupResourceDisposition::Unknown => Disposition::Unknown,
                },
            })
            .collect(),
    }
}

#[allow(clippy::too_many_lines)]
fn close_view(
    projection: crate::db::CloseProjection,
    failures: Vec<crate::db::CloseCleanupFailure>,
) -> ProductConversationCloseView {
    use phoenix_core::domain::close::{CloseCompletionOutcome, ClosePhase, CloseRunStatus};

    let obligation = projection.obligation;

    let phase = match obligation.phase() {
        ClosePhase::AwaitingBlockerResolution => {
            ProductConversationClosePhaseView::AwaitingBlockerResolution
        }
        ClosePhase::AwaitingStopWorkConfirmation => {
            ProductConversationClosePhaseView::AwaitingStopWorkConfirmation
        }
        ClosePhase::SettlingActiveWork => ProductConversationClosePhaseView::SettlingActiveWork,
        ClosePhase::CancelRequestedDuringSettlement => {
            ProductConversationClosePhaseView::CancelRequestedDuringSettlement
        }
        ClosePhase::AwaitingRetirementInspection => {
            ProductConversationClosePhaseView::AwaitingRetirementInspection
        }
        ClosePhase::AwaitingLossConfirmation => {
            ProductConversationClosePhaseView::AwaitingLossConfirmation
        }
        ClosePhase::RetirementRequested => ProductConversationClosePhaseView::RetirementRequested,
        ClosePhase::NeedsRepair => ProductConversationClosePhaseView::NeedsRepair,
        ClosePhase::Completed => ProductConversationClosePhaseView::Completed,
    };
    ProductConversationCloseView {
        failure: failures
            .into_iter()
            .rev()
            .find(|failure| {
                failure.run_ordinal == projection.latest_run.run.ordinal
                    && failure.occurrence.attempt_id == projection.latest_run.run.attempt_id
            })
            .map(close_failure_view),
        attempt_id: obligation.attempt_id().to_string(),
        phase,
        outcome: obligation.close_outcome().map(|outcome| match outcome {
            CloseCompletionOutcome::Archived => ProductConversationCloseOutcomeView::Archived,
            CloseCompletionOutcome::Cancelled => ProductConversationCloseOutcomeView::Cancelled,
            CloseCompletionOutcome::ArchivedCleanupAttention => {
                ProductConversationCloseOutcomeView::ArchivedCleanupAttention
            }
            CloseCompletionOutcome::CloseIncomplete => {
                ProductConversationCloseOutcomeView::CloseIncomplete
            }
        }),
        run_ordinal: i64::from(projection.latest_run.run.ordinal).to_string(),
        run_status: match projection.latest_run.status {
            CloseRunStatus::Running => ProductConversationCloseRunStatusView::Running,
            CloseRunStatus::Stopped => ProductConversationCloseRunStatusView::Stopped,
            CloseRunStatus::Completed => ProductConversationCloseRunStatusView::Completed,
        },
        confirmation_snapshot: obligation.snapshot().map(|snapshot| {
            ProductConversationCloseInspectionView {
                scope: "aggregate".to_string(),
                generation: snapshot.generation().to_string(),
                fingerprint: snapshot.fingerprint().to_string(),
            }
        }),
        inspections: projection
            .inspections
            .into_iter()
            .map(|inspection| ProductConversationCloseInspectionView {
                scope: inspection.target.scope.as_str().to_string(),
                generation: inspection.snapshot.generation().to_string(),
                fingerprint: inspection.snapshot.fingerprint().to_string(),
            })
            .collect(),
        losses: projection
            .losses
            .into_iter()
            .map(|loss| ProductConversationCloseLossView {
                scope: loss.scope.as_str().to_string(),
                generation: loss.snapshot.generation().to_string(),
                category: loss.item.category().as_str().to_string(),
                identity: match loss.item.identity() {
                    phoenix_core::domain::close::LossItemIdentity::GitPath(path) => path.encode(),
                    phoenix_core::domain::close::LossItemIdentity::GitOid(oid) => {
                        oid.as_str().to_string()
                    }
                    phoenix_core::domain::close::LossItemIdentity::Opaque(identity) => {
                        identity.as_str().to_string()
                    }
                    phoenix_core::domain::close::LossItemIdentity::Worktree(identity) => {
                        format!("{identity:?}")
                    }
                },
            })
            .collect(),
        residuals: projection
            .residuals
            .into_iter()
            .filter_map(|residual| {
                let phoenix_core::domain::close::RetirementOutcome::Residual { residual_reason } =
                    residual.outcome
                else {
                    return None;
                };
                Some(ProductConversationCloseResidualView {
                    scope: residual.scope.as_str().to_string(),
                    resource_kind: residual.resource.kind().as_str().to_string(),
                    identity: residual.resource.identity().value(),
                    reason: residual_reason.as_str().to_string(),
                    detail: residual.detail,
                })
            })
            .collect(),
    }
}

fn lifecycle_view(
    lifecycle: OrdinaryProductConversationLifecycle,
) -> OrdinaryProductConversationLifecycleView {
    match lifecycle {
        OrdinaryProductConversationLifecycle::Open => {
            OrdinaryProductConversationLifecycleView::Open
        }
        OrdinaryProductConversationLifecycle::History => {
            OrdinaryProductConversationLifecycleView::History
        }
    }
}

fn message_limit(value: Option<usize>) -> Result<usize, AppError> {
    let value = value.unwrap_or(DEFAULT_MESSAGE_LIMIT);
    if value == 0 || value > MAX_MESSAGE_LIMIT {
        return Err(AppError::BadRequest(format!(
            "message_limit must be between 1 and {MAX_MESSAGE_LIMIT}"
        )));
    }
    Ok(value)
}

fn encode_cursor(cursor: &AggregateCursor) -> String {
    URL_SAFE_NO_PAD.encode(serde_json::to_vec(cursor).expect("cursor schema serializes"))
}

fn decode_cursor(cursor: &str) -> Result<AggregateCursor, AppError> {
    let bytes = URL_SAFE_NO_PAD
        .decode(cursor)
        .map_err(|_| AppError::BadRequest("invalid product conversation cursor".to_string()))?;
    serde_json::from_slice(&bytes)
        .map_err(|_| AppError::BadRequest("invalid product conversation cursor".to_string()))
}

#[allow(clippy::wildcard_enum_match_arm)]
pub(crate) fn db_to_app(error: DbError) -> AppError {
    match error {
        DbError::ProductCreationIntentInvalid(message) => AppError::BadRequest(message),
        DbError::ConversationTitleInvalid => AppError::BadRequest(
            "title must contain between 1 and 200 Unicode scalar values after trimming".to_owned(),
        ),
        DbError::ConversationNotFound(id) => AppError::NotFound(id),
        DbError::ProductConversationUnavailable(id) => {
            AppError::Conflict(Box::new(super::types::ConflictErrorResponse::new(
                format!("ProductConversation {id} is read-only in History"),
                "product_conversation_not_open",
            )))
        }
        DbError::CloseAdmissionFenced(fence) => {
            AppError::Conflict(Box::new(super::types::ConflictErrorResponse::new(
                format!(
                    "ProductConversation {} has an active Close attempt {} in phase {:?}",
                    fence.product_conversation_id, fence.attempt_id, fence.phase
                ),
                "close_admission_fenced",
            )))
        }
        error => AppError::Internal(error.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use axum::{
        body::{to_bytes, Body},
        http::{Request, StatusCode},
    };
    use tower::ServiceExt;

    use super::*;

    #[tokio::test]
    async fn user_close_reports_blockers_then_closes_when_cleared() {
        let state = crate::api::handlers::hard_delete_cascade_tests::make_test_state().await;
        let conversation = state
            .db
            .create_conversation("user-close", "user-close", "/tmp", true, None, None)
            .await
            .unwrap();
        state
            .db
            .update_conversation_state(
                "user-close",
                &crate::state_machine::ConvState::LlmRequesting { attempt: 1 },
            )
            .await
            .unwrap();
        let Err(AppError::Conflict(conflict)) =
            close_product_conversation(State(state.clone()), Path("user-close".to_string())).await
        else {
            panic!("a running turn blocks Close");
        };
        assert_eq!(conflict.error_type, "close_blocked");
        assert!(conflict.error.contains("conversation working user-close"));
        assert!(conflict
            .error
            .contains("nothing was stopped, moved, or deleted"));
        assert!(
            !state
                .db
                .get_conversation("user-close")
                .await
                .unwrap()
                .archived
        );

        state
            .db
            .update_conversation_state("user-close", &crate::state_machine::ConvState::Idle)
            .await
            .unwrap();
        assert!(
            close_product_conversation(State(state.clone()), Path("user-close".to_string()))
                .await
                .unwrap()
                .success
        );
        assert!(
            state
                .db
                .get_conversation("user-close")
                .await
                .unwrap()
                .archived
        );
        let Err(AppError::Conflict(conflict)) =
            close_product_conversation(State(state), Path(conversation.id)).await
        else {
            panic!("a second Close reports History");
        };
        assert_eq!(conflict.error_type, "close_already_history");
    }
    use crate::api::handlers::{create_router, hard_delete_cascade_tests::make_test_state};
    use crate::db::{ContinuationContent, ContinueOutcome, ConvState, MessageContent};
    use phoenix_workflow::ClientTurnKey;

    #[test]
    fn routed_history_reads_export_initial_cursor_and_recovery_identity() {
        const CHILD: &str = "PHOENIX_TEST_ROUTED_HISTORY_GLOBAL_SUBSCRIBER";
        const COMPLETE: &str = "routed-history-global-subscriber-complete";
        let test = concat!(
            module_path!(),
            "::routed_history_reads_export_initial_cursor_and_recovery_identity"
        );
        let test = test.strip_prefix("phoenix_ide::").unwrap_or(test);
        if std::env::var_os(CHILD).is_none() {
            let output = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", test, "--nocapture", "--test-threads=1"])
                .env(CHILD, "1")
                .output()
                .unwrap();
            let stdout = String::from_utf8_lossy(&output.stdout);
            assert!(
                output.status.success(),
                "isolated routed-history test failed: {stdout}\n{}",
                String::from_utf8_lossy(&output.stderr)
            );
            assert!(
                stdout.lines().any(|line| line == COMPLETE),
                "child did not complete scenario: {stdout}"
            );
            assert!(
                stdout.contains("1 passed; 0 failed; 0 ignored"),
                "child did not run exactly one test: {stdout}"
            );
            return;
        }
        assert!(std::env::args().any(|arg| arg == "--exact"));
        assert!(std::env::args().any(|arg| arg == test));
        run_routed_history_with_global_subscriber();
        println!("\n{COMPLETE}");
    }

    fn run_routed_history_with_global_subscriber() {
        use opentelemetry::trace::TracerProvider as _;
        use opentelemetry_sdk::trace::{InMemorySpanExporter, SdkTracerProvider};
        use tracing_subscriber::prelude::*;

        let exporter = InMemorySpanExporter::default();
        let provider = SdkTracerProvider::builder()
            .with_simple_exporter(exporter.clone())
            .build();
        let subscriber = tracing_subscriber::registry().with(
            tracing_opentelemetry::layer()
                .with_tracer(provider.tracer("routed-history-correlation"))
                .with_filter(tracing_subscriber::filter::filter_fn(
                    crate::logging::otel_metadata_enabled,
                )),
        );
        tracing::subscriber::set_global_default(subscriber).unwrap();
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let expected = runtime.block_on(routed_history_correlation_scenario());
        drop(runtime);
        provider.force_flush().unwrap();
        let spans = exporter.get_finished_spans().unwrap();
        for (ids, expected_open, expected_request) in expected {
            let route_spans: Vec<_> = spans
                .iter()
                .filter(|span| span.name == expected_open || span.name == expected_request)
                .cloned()
                .collect();
            assert_history_request_spans(
                &route_spans,
                [&ids[0], &ids[1], &ids[2]],
                expected_open,
                expected_request,
            );
        }
    }

    async fn routed_history_correlation_scenario() -> Vec<([String; 3], &'static str, &'static str)>
    {
        let state = make_test_state().await;
        let mut expected = Vec::new();
        let ordinary = state
            .db
            .create_conversation("correlation", "correlation", "/tmp", true, None, None)
            .await
            .unwrap();
        let global = state
            .db
            .get_or_create_coordinator(None, phoenix_core::llm_language::LlmLanguage::default())
            .await
            .unwrap();
        add_history_correlation_messages(&state, &ordinary.id).await;
        add_history_correlation_messages(&state, &global.id).await;
        for (route, expected_open, expected_request) in [
            (
                format!(
                    "/api/product-conversations/{}",
                    ordinary.product_conversation_id
                ),
                "product_conversation.detail_get",
                "product_conversation.detail_get",
            ),
            (
                format!("/api/global/coordinator/history/{}", global.id),
                "coordinator.history_open",
                "coordinator.history_request",
            ),
        ] {
            let initial_id = uuid::Uuid::new_v4().to_string();
            let cursor_id = uuid::Uuid::new_v4().to_string();
            let recovery_id = uuid::Uuid::new_v4().to_string();
            let mut cursor = None;
            for (ordinal, suffix) in [
                format!("open_id={initial_id}"),
                String::new(),
                format!("request_id={recovery_id}"),
                String::new(),
            ]
            .into_iter()
            .enumerate()
            {
                let query = if ordinal == 1 {
                    format!("open_id={cursor_id}&before={}", cursor.as_ref().unwrap())
                } else {
                    suffix
                };
                let response = create_router(state.clone())
                    .oneshot(
                        Request::builder()
                            .uri(format!("{route}?message_limit=1&{query}"))
                            .body(Body::empty())
                            .unwrap(),
                    )
                    .await
                    .unwrap();
                assert_eq!(response.status(), StatusCode::OK);
                let page: serde_json::Value = serde_json::from_slice(
                    &to_bytes(response.into_body(), 1024 * 1024).await.unwrap(),
                )
                .unwrap();
                if ordinal == 0 {
                    assert_bounded_correlation_page(&page);
                    cursor = Some(
                        page["before"]
                            .as_str()
                            .expect("bounded page cursor")
                            .to_owned(),
                    );
                }
            }
            expected.push((
                [initial_id, cursor_id, recovery_id],
                expected_open,
                expected_request,
            ));
        }
        state.db.pool().close().await;
        drop(state);
        expected
    }

    fn assert_bounded_correlation_page(page: &serde_json::Value) {
        assert_eq!(page["has_older"], true);
        assert_eq!(
            page["segments"]
                .as_array()
                .unwrap()
                .iter()
                .map(|segment| segment["messages"].as_array().unwrap().len())
                .sum::<usize>(),
            1
        );
    }

    async fn add_history_correlation_messages(state: &AppState, conversation_id: &str) {
        for index in 0..3 {
            state
                .db
                .add_message(
                    &format!("{conversation_id}-message-{index}"),
                    conversation_id,
                    &MessageContent::user("message"),
                    None,
                    None,
                )
                .await
                .unwrap();
        }
    }

    fn assert_history_request_spans(
        spans: &[opentelemetry_sdk::trace::SpanData],
        [initial_id, cursor_id, recovery_id]: [&str; 3],
        expected_open: &str,
        expected_request: &str,
    ) {
        let with_attribute = |key: &str, value: &str| {
            spans
                .iter()
                .filter(|span| {
                    span.attributes.iter().any(|attribute| {
                        attribute.key.as_str() == key
                            && attribute.value
                                == opentelemetry::Value::String(value.to_owned().into())
                    })
                })
                .collect::<Vec<_>>()
        };
        let initial = with_attribute("open.id", initial_id);
        assert_eq!(initial.len(), 1);
        assert_eq!(initial[0].name, expected_open);
        let older = with_attribute("open.id", cursor_id);
        assert_eq!(older.len(), 1);
        assert_eq!(older[0].name, expected_request);
        let recovered = with_attribute("request.id", recovery_id);
        assert_eq!(recovered.len(), 1);
        assert_eq!(
            spans
                .iter()
                .filter(|span| span.name == expected_request)
                .count(),
            if expected_open == expected_request {
                4
            } else {
                2
            }
        );
        assert_eq!(
            spans
                .iter()
                .filter(|span| span
                    .attributes
                    .iter()
                    .any(|attribute| attribute.key.as_str() == "open.id"))
                .count(),
            2
        );
        assert_eq!(
            spans
                .iter()
                .filter(|span| span
                    .attributes
                    .iter()
                    .any(|attribute| attribute.key.as_str() == "request.id"))
                .count(),
            1
        );
        assert_eq!(recovered[0].name, expected_request);
        assert!(!recovered[0]
            .attributes
            .iter()
            .any(|attribute| attribute.key.as_str() == "open.id"));
        if expected_open != expected_request {
            assert_eq!(
                spans
                    .iter()
                    .filter(|span| span.name == expected_open)
                    .count(),
                1
            );
        }
    }

    fn close_failure_fixture() -> crate::db::CloseCleanupFailure {
        use crate::db::{
            CloseCleanupFailure, CloseCleanupFailureAuthority, CloseCleanupFailureResource,
            CloseCleanupResourceDisposition as Disposition,
            TerminalizeInitialCloseCleanupFailureRequest,
        };
        use phoenix_core::domain::close::*;
        use phoenix_core::work_scope::WorkScopeId;
        let resources = [
            (
                "scope-1",
                RetiredResourceKind::BashProcessGroup,
                "epoch:failed",
                Disposition::Failed,
            ),
            (
                "scope-2",
                RetiredResourceKind::WorkScope,
                "scope-2",
                Disposition::Unattempted,
            ),
            (
                "scope-1",
                RetiredResourceKind::PtySession,
                "epoch:unknown",
                Disposition::Unknown,
            ),
            (
                "scope-3",
                RetiredResourceKind::BrowserSession,
                "browser:residual",
                Disposition::Residual,
            ),
        ]
        .into_iter()
        .map(
            |(scope, kind, identity, disposition)| CloseCleanupFailureResource {
                scope: WorkScopeId::parse(scope).unwrap(),
                resource: RetiredResourceIdentity::parse(
                    kind,
                    LossItemIdentity::Opaque(OpaqueIdentity::parse(identity).unwrap()),
                )
                .unwrap(),
                disposition,
            },
        )
        .collect::<Vec<_>>();
        CloseCleanupFailure {
            run_ordinal: CloseRunOrdinal::parse(2).unwrap(),
            occurrence: TerminalizeInitialCloseCleanupFailureRequest {
                failure_occurrence_id: "close-failure:2:durable-close".into(),
                attempt_id: CloseAttemptId::parse("durable-close").unwrap(),
                source_product_conversation_id: ProductConversationId::parse("product").unwrap(),
                authority: CloseCleanupFailureAuthority::ObservedProcessResource {
                    scope: resources[0].scope.clone(),
                    resource: resources[0].resource.clone(),
                },
                remaining_resources: resources,
                reason: RetirementFailureReason::ResidualProcessAlive,
                detail: "Exact process shutdown failure".into(),
                stop_certainty: CloseStopCertainty::ShutdownUncertain,
                occurred_at_us: 1,
            },
        }
    }

    #[test]
    fn close_failure_view_preserves_ordered_multi_scope_evidence_and_stop_certainty() {
        use phoenix_core::domain::close::CloseStopCertainty;
        for certainty in [
            CloseStopCertainty::ShutdownUncertain,
            CloseStopCertainty::ConversationAndProcessesStopped {
                confirmed_at_us: i64::MAX,
            },
        ] {
            let mut failure = close_failure_fixture();
            failure.occurrence.stop_certainty = certainty;
            let wire = serde_json::to_value(close_failure_view(failure)).unwrap();
            assert_eq!(wire["occurrence_id"], "close-failure:2:durable-close");
            assert_eq!(wire["reason"], "residual_process_alive");
            assert_eq!(wire["detail"], "Exact process shutdown failure");
            assert_eq!(wire["stop_certainty"]["kind"], certainty.as_str());
            assert_eq!(
                wire["stop_certainty"]["confirmed_at_us"],
                serde_json::json!(certainty.confirmed_at_us().map(|value| value.to_string()))
            );
            assert_eq!(
                wire["remaining_resources"],
                serde_json::json!([
                    {"scope": "scope-1", "resource_kind": "bash_process_group", "identity": "epoch:failed", "disposition": "failed"},
                    {"scope": "scope-2", "resource_kind": "work_scope", "identity": "scope-2", "disposition": "unattempted"},
                    {"scope": "scope-1", "resource_kind": "pty_session", "identity": "epoch:unknown", "disposition": "unknown"},
                    {"scope": "scope-3", "resource_kind": "browser_session", "identity": "browser:residual", "disposition": "residual"}
                ])
            );
        }
    }

    #[test]
    fn close_failure_view_projects_attempt_interruption_without_remaining_resources() {
        use crate::db::CloseCleanupFailureAuthority;
        use phoenix_core::domain::close::RetirementFailureReason;
        let mut failure = close_failure_fixture();
        failure.occurrence.authority = CloseCleanupFailureAuthority::AttemptInterrupted;
        failure.occurrence.remaining_resources.clear();
        failure.occurrence.reason = RetirementFailureReason::Interrupted;
        failure.occurrence.detail = "Close was interrupted before resource capture".into();
        let wire = serde_json::to_value(close_failure_view(failure)).unwrap();
        assert_eq!(wire["reason"], "interrupted");
        assert_eq!(wire["remaining_resources"], serde_json::json!([]));
    }

    #[allow(clippy::too_many_lines)]
    #[tokio::test]
    async fn snapshot_projects_preinventory_process_and_captured_failures_read_only() {
        use crate::db::{
            CloseCleanupFailureAuthority, CloseCleanupFailureResource,
            CloseCleanupResourceDisposition,
        };
        use phoenix_core::domain::close::*;
        for captured in [false, true] {
            let state = make_test_state().await;
            let root = state
                .db
                .create_conversation("root", "root", "/tmp", true, None, None)
                .await
                .unwrap();
            let scope = root.attached_work_scope_id.clone().unwrap();
            state
                .db
                .begin_close_foundation(
                    &root.product_conversation_id,
                    &TranscriptConversationId::parse("root").unwrap(),
                    "durable-close",
                )
                .await
                .unwrap();
            sqlx::query("UPDATE close_obligations SET phase = 'settling_active_work' WHERE attempt_id = 'durable-close'")
                .execute(state.db.pool()).await.unwrap();
            let mut failure = close_failure_fixture().occurrence;
            failure.failure_occurrence_id = "close-failure:1:durable-close".into();
            failure.source_product_conversation_id = root.product_conversation_id.clone();
            let resource = RetiredResourceIdentity::parse(
                if captured {
                    RetiredResourceKind::WorkScope
                } else {
                    RetiredResourceKind::BashProcessGroup
                },
                LossItemIdentity::Opaque(
                    OpaqueIdentity::parse(if captured {
                        scope.as_str()
                    } else {
                        "epoch:failed"
                    })
                    .unwrap(),
                ),
            )
            .unwrap();
            failure.authority = if captured {
                CloseCleanupFailureAuthority::CapturedScope {
                    scope: scope.clone(),
                    resource: resource.clone(),
                }
            } else {
                CloseCleanupFailureAuthority::ObservedProcessResource {
                    scope: scope.clone(),
                    resource: resource.clone(),
                }
            };
            failure.remaining_resources = vec![CloseCleanupFailureResource {
                scope: scope.clone(),
                resource,
                disposition: CloseCleanupResourceDisposition::Failed,
            }];
            state
                .db
                .terminalize_initial_close_cleanup_failure(&failure)
                .await
                .unwrap();
            for _ in 0..2 {
                let response = create_router(state.clone())
                    .oneshot(
                        Request::builder()
                            .uri(format!(
                                "/api/product-conversations/{}",
                                root.product_conversation_id
                            ))
                            .body(Body::empty())
                            .unwrap(),
                    )
                    .await
                    .unwrap();
                assert_eq!(response.status(), StatusCode::OK);
                let snapshot: serde_json::Value = serde_json::from_slice(
                    &to_bytes(response.into_body(), usize::MAX).await.unwrap(),
                )
                .unwrap();
                assert_eq!(snapshot["ordinary_lifecycle"], "open");
                assert!(snapshot["writable_transcript_row_id"].is_null());
                assert_eq!(snapshot["close"]["outcome"], "close_incomplete");
                assert!(snapshot["close"]["confirmation_snapshot"].is_null());
                assert_eq!(snapshot["close"]["residuals"], serde_json::json!([]));
                let evidence = &snapshot["close"]["failure"];
                assert_eq!(evidence["occurrence_id"], failure.failure_occurrence_id);
                assert_eq!(evidence["reason"], "residual_process_alive");
                assert_eq!(evidence["detail"], failure.detail);
                assert_eq!(evidence["stop_certainty"]["kind"], "shutdown_uncertain");
                assert_eq!(
                    evidence["remaining_resources"],
                    serde_json::json!([{
                        "scope": scope.as_str(), "resource_kind": if captured { "work_scope" } else { "bash_process_group" },
                        "identity": if captured { scope.as_str() } else { "epoch:failed" }, "disposition": "failed"
                    }])
                );
            }
        }
    }

    #[test]
    fn close_view_preserves_durable_outcome_and_latest_run() {
        use phoenix_core::domain::close::{
            CloseAttemptId, CloseCompletionOutcome, CloseObligation, ClosePhase,
            CloseRetirementSnapshot, CloseRun, CloseRunOrdinal, CloseRunRef, CloseRunStatus,
            ProductConversationId,
        };

        for (outcome, status, expected_outcome, expected_status) in [
            (None, CloseRunStatus::Running, None, "running"),
            (
                Some(CloseCompletionOutcome::Archived),
                CloseRunStatus::Completed,
                Some("archived"),
                "completed",
            ),
            (
                Some(CloseCompletionOutcome::Cancelled),
                CloseRunStatus::Completed,
                Some("cancelled"),
                "completed",
            ),
            (
                Some(CloseCompletionOutcome::ArchivedCleanupAttention),
                CloseRunStatus::Stopped,
                Some("archived_cleanup_attention"),
                "stopped",
            ),
            (
                Some(CloseCompletionOutcome::CloseIncomplete),
                CloseRunStatus::Stopped,
                Some("close_incomplete"),
                "stopped",
            ),
        ] {
            let now = chrono::Utc::now();
            let attempt_id = CloseAttemptId::parse("durable-close").unwrap();
            let phase = if outcome.is_some() {
                ClosePhase::Completed
            } else {
                ClosePhase::SettlingActiveWork
            };
            let snapshot = matches!(
                outcome,
                Some(
                    CloseCompletionOutcome::Archived
                        | CloseCompletionOutcome::ArchivedCleanupAttention
                )
            )
            .then(|| CloseRetirementSnapshot::parse("generation", "fingerprint").unwrap());
            let obligation = CloseObligation::parse(
                attempt_id.clone(),
                ProductConversationId::parse("product").unwrap(),
                phase,
                snapshot,
                now,
                now,
                outcome.map(|_| now),
                outcome,
            )
            .unwrap();
            let projection = CloseProjection {
                obligation,
                latest_run: CloseRun {
                    run: CloseRunRef {
                        attempt_id,
                        ordinal: CloseRunOrdinal::parse(2).unwrap(),
                    },
                    status,
                },
                inspections: vec![],
                losses: vec![],
                residuals: vec![],
            };
            let mut previous = close_failure_fixture();
            previous.run_ordinal = CloseRunOrdinal::parse(1).unwrap();
            let mut later = close_failure_fixture();
            later.run_ordinal = CloseRunOrdinal::parse(3).unwrap();
            let absent = close_view(projection.clone(), vec![previous.clone(), later.clone()]);
            assert!(
                absent.failure.is_none(),
                "must not project a failure from another run"
            );
            let view = close_view(projection, vec![previous, close_failure_fixture(), later]);
            let wire = serde_json::to_value(view).unwrap();
            assert_eq!(
                wire["failure"]["occurrence_id"],
                "close-failure:2:durable-close"
            );
            assert_eq!(wire["attempt_id"], "durable-close");
            assert_eq!(wire["outcome"], serde_json::json!(expected_outcome));
            assert_eq!(wire["run_ordinal"], "2");
            assert_eq!(wire["run_status"], expected_status);
            assert_eq!(
                wire["phase"],
                if outcome.is_some() {
                    "completed"
                } else {
                    "settling_active_work"
                }
            );
        }
    }

    async fn create_completed_continuation(
        state: &AppState,
        root: &crate::db::Conversation,
        boundary_message_id: &str,
        opening_message_id: &str,
    ) -> crate::db::Conversation {
        state
            .db
            .update_conversation_state(
                &root.id,
                &ConvState::ContextExhausted {
                    summary: "exhausted".to_string(),
                },
            )
            .await
            .unwrap();
        let (outcome, _) = state
            .db
            .continue_conversation_with_intent(
                &root.id,
                crate::db::NewContinuationDispatchIntent::user_authorized(
                    ClientTurnKey::try_from(opening_message_id.to_string()).unwrap(),
                    "accepted opening handoff".to_string(),
                    None,
                ),
            )
            .await
            .unwrap();
        let successor = match outcome {
            ContinueOutcome::Created(conversation) => conversation,
            other @ (ContinueOutcome::AlreadyContinued(_)
            | ContinueOutcome::ParentNotContextExhausted { .. }) => {
                panic!("expected continuation, got {other:?}")
            }
        };
        state
            .db
            .add_message(
                boundary_message_id,
                &root.id,
                &MessageContent::Continuation(ContinuationContent {
                    summary: "exact persisted handoff".to_string(),
                }),
                None,
                None,
            )
            .await
            .unwrap();
        state
            .db
            .add_message(
                opening_message_id,
                &successor.id,
                &MessageContent::user("exact persisted handoff"),
                None,
                None,
            )
            .await
            .unwrap();
        successor
    }

    async fn assert_list_and_snapshot_lifecycle(state: &AppState, reference: &str, expected: &str) {
        let list = create_router(state.clone())
            .oneshot(
                Request::builder()
                    .uri("/api/product-conversations")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(list.status(), StatusCode::OK);
        let list: serde_json::Value =
            serde_json::from_slice(&to_bytes(list.into_body(), usize::MAX).await.unwrap()).unwrap();
        let listed = list["product_conversations"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["latest_transcript_row_id"] == reference)
            .unwrap();
        assert_eq!(listed["lifecycle"]["state"], expected);
        if expected == "open" {
            assert_eq!(
                listed["lifecycle"]["close_action"]["availability"],
                "available"
            );
        } else {
            assert!(listed["lifecycle"].get("close_action").is_none());
        }

        let snapshot = create_router(state.clone())
            .oneshot(
                Request::builder()
                    .uri(format!("/api/product-conversations/{reference}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(snapshot.status(), StatusCode::OK);
        let snapshot: serde_json::Value =
            serde_json::from_slice(&to_bytes(snapshot.into_body(), usize::MAX).await.unwrap())
                .unwrap();
        assert_eq!(snapshot["ordinary_lifecycle"], expected);
    }

    #[test]
    fn rejects_stale_or_cross_aggregate_cursor() {
        let cursor = AggregateCursor {
            product_conversation_id: "one".to_string(),
            transcript_row_id: "root".to_string(),
            transcript_generation: 1,
            before_segment_ordinal: 0,
            before_sequence_id: 1,
            before_message_id: "message-1".to_string(),
        };
        let encoded = encode_cursor(&cursor);
        assert_eq!(
            decode_cursor(&encoded).unwrap().product_conversation_id,
            "one"
        );
        assert!(decode_cursor("not a cursor").is_err());
    }

    #[tokio::test]
    async fn router_lists_pre_creation_current_management_root() {
        let state = make_test_state().await;
        let directory = tempfile::tempdir().unwrap();
        let project = state
            .db
            .find_or_create_project(directory.path().to_str().unwrap())
            .await
            .unwrap();
        state
            .db
            .create_conversation_with_project(
                "pre-creation-api-recents",
                "pre-creation-api-recents",
                directory.path().to_str().unwrap(),
                true,
                None,
                None,
                Some(&project.id),
                &crate::db::ConvMode::Explore {
                    worktree_path: None,
                    next_taskmd_id_hint: None,
                },
                None,
                None,
                None,
                phoenix_core::llm_language::LlmLanguage::default(),
            )
            .await
            .unwrap();

        let response = create_router(state)
            .oneshot(
                Request::builder()
                    .uri("/api/recent-management-root-suggestions")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let body: serde_json::Value =
            serde_json::from_slice(&to_bytes(response.into_body(), usize::MAX).await.unwrap())
                .unwrap();
        assert_eq!(
            body["suggestions"][0]["path"],
            directory.path().to_str().unwrap()
        );
    }

    #[tokio::test]
    async fn router_lists_product_creation_recovery_rows() {
        let state = make_test_state().await;
        let now = chrono::Utc::now();

        state
            .db
            .accept_product_creation(
                "req-accepted",
                &crate::db::ProductCreationIntent {
                    origin: phoenix_db::ProductCreationOrigin::UserApi,
                    cwd: "/repo/accepted".to_string(),
                    objective: "accepted objective".to_string(),
                    model: Some("claude".to_string()),
                    effort: Some(phoenix_core::domain::llm_types::ModelEffort::High),
                    llm_language: phoenix_core::llm_language::LlmLanguage::default(),
                    images: Vec::new(),
                },
            )
            .await
            .unwrap();
        state
            .db
            .accept_product_creation(
                "req-failed",
                &crate::db::ProductCreationIntent {
                    origin: phoenix_db::ProductCreationOrigin::UserApi,
                    cwd: "/repo/failed".to_string(),
                    objective: "failed objective".to_string(),
                    model: Some("claude".to_string()),
                    effort: None,
                    llm_language: phoenix_core::llm_language::LlmLanguage::default(),
                    images: Vec::new(),
                },
            )
            .await
            .unwrap();
        let failed_claim = state
            .db
            .claim_product_creation(
                "req-failed",
                "worker",
                "token",
                now,
                chrono::Duration::seconds(30),
            )
            .await
            .unwrap()
            .unwrap();
        sqlx::query("UPDATE product_creation_jobs SET attempt_count = ?2 WHERE request_id = ?1")
            .bind("req-failed")
            .bind(4_i64)
            .execute(state.db.pool())
            .await
            .unwrap();
        assert!(
            state
                .db
                .schedule_product_creation_retry(
                    "req-failed",
                    &failed_claim.claim,
                    "failed badly",
                    now,
                )
                .await
                .unwrap()
        );

        let response = create_router(state)
            .oneshot(
                Request::builder()
                    .uri("/api/product-conversations/creation")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let body: serde_json::Value =
            serde_json::from_slice(&to_bytes(response.into_body(), usize::MAX).await.unwrap())
                .unwrap();
        let rows = body["product_creations"].as_array().unwrap();
        assert_eq!(rows.len(), 2);
        let failed = rows
            .iter()
            .find(|row| row["request_id"] == "req-failed")
            .unwrap();
        assert_eq!(failed["status"], "failed");
        assert_eq!(failed["cwd"], "/repo/failed");
        assert_eq!(failed["objective"], "failed objective");
        assert_eq!(failed["last_error"], "failed badly");
        assert_eq!(
            failed["allowed_actions"],
            serde_json::json!(["delete", "start_over"])
        );
        let accepted = rows
            .iter()
            .find(|row| row["request_id"] == "req-accepted")
            .unwrap();
        assert_eq!(
            accepted["allowed_actions"],
            serde_json::json!(["cancel", "delete"])
        );
    }

    #[tokio::test]
    async fn automatic_continuation_settings_reject_transcript_row_references() {
        let state = make_test_state().await;
        state
            .db
            .create_conversation("auto-route-row", "auto-route", "/tmp", true, None, None)
            .await
            .unwrap();
        let uri = "/api/product-conversations/auto-route-row/automatic-continuation";

        let get = create_router(state.clone())
            .oneshot(Request::builder().uri(uri).body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(get.status(), StatusCode::NOT_FOUND);
        let put = create_router(state)
            .oneshot(
                Request::builder()
                    .method("PUT")
                    .uri(uri)
                    .header("content-type", "application/json")
                    .body(Body::from(
                        r#"{"auto_continue_on_context_exhaustion":true}"#,
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(put.status(), StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    #[allow(clippy::too_many_lines)]
    async fn automatic_continuation_api_is_prospective_and_projects_predecessor_admission() {
        let state = make_test_state().await;
        let root = state
            .db
            .create_conversation("auto-api", "auto-api", "/tmp", true, None, None)
            .await
            .unwrap();
        let reference = root.product_conversation_id.to_string();
        let uri = format!("/api/product-conversations/{reference}/automatic-continuation");

        let initial = create_router(state.clone())
            .oneshot(Request::builder().uri(&uri).body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(initial.status(), StatusCode::OK);
        let initial: serde_json::Value =
            serde_json::from_slice(&to_bytes(initial.into_body(), usize::MAX).await.unwrap())
                .unwrap();
        assert_eq!(initial["aggregate"]["kind"], "ordinary");
        assert_eq!(initial["auto_continue_on_context_exhaustion"], true);
        assert!(initial["admission"].is_null());

        let disabled = create_router(state.clone())
            .oneshot(
                Request::builder()
                    .method("PUT")
                    .uri(&uri)
                    .header("content-type", "application/json")
                    .body(Body::from(
                        r#"{"auto_continue_on_context_exhaustion":false}"#,
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(disabled.status(), StatusCode::OK);
        let disabled: serde_json::Value =
            serde_json::from_slice(&to_bytes(disabled.into_body(), usize::MAX).await.unwrap())
                .unwrap();
        assert_eq!(disabled["auto_continue_on_context_exhaustion"], false);
        assert!(state
            .db
            .automatic_continuation_admission(&root.id)
            .await
            .unwrap()
            .is_none());

        let enabled = create_router(state.clone())
            .oneshot(
                Request::builder()
                    .method("PUT")
                    .uri(&uri)
                    .header("content-type", "application/json")
                    .body(Body::from(
                        r#"{"auto_continue_on_context_exhaustion":true}"#,
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(enabled.status(), StatusCode::OK);
        assert!(state
            .db
            .automatic_continuation_admission(&root.id)
            .await
            .unwrap()
            .is_none());

        state
            .db
            .update_conversation_state(
                &root.id,
                &ConvState::AwaitingContinuation {
                    request: phoenix_core::domain::sm_state::ContinuationSummaryRequest {
                        operation_id: "auto-api-operation".to_string(),
                        rejected_tool_calls: Vec::new(),
                        attempt: 1,
                    },
                },
            )
            .await
            .unwrap();
        let content = MessageContent::continuation("persisted API handoff");
        let message = crate::db::Message {
            origin: phoenix_core::domain::db_schema::InputOrigin::UnknownHistorical,
            message_id: "auto-api-summary".to_string(),
            conversation_id: root.id.clone(),
            sequence_id: 1,
            message_type: content.message_type(),
            content,
            display_data: None,
            usage_data: None,
            created_at: chrono::Utc::now(),
        };
        state
            .db
            .commit_continuation(
                &root.id,
                "auto-api-operation",
                &message,
                &ConvState::ContextExhausted {
                    summary: "persisted API handoff".to_string(),
                },
                chrono::Utc::now(),
            )
            .await
            .unwrap();
        state
            .db
            .continue_conversation_with_intent(
                &root.id,
                crate::db::NewContinuationDispatchIntent::generated_predecessor_context(
                    ClientTurnKey::try_from("auto-api-opening").unwrap(),
                    "persisted API handoff".to_string(),
                ),
            )
            .await
            .unwrap();

        let projected = create_router(state.clone())
            .oneshot(Request::builder().uri(&uri).body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(projected.status(), StatusCode::OK);
        let projected: serde_json::Value =
            serde_json::from_slice(&to_bytes(projected.into_body(), usize::MAX).await.unwrap())
                .unwrap();
        assert_eq!(
            projected["admission"]["predecessor_transcript_row_id"],
            root.id
        );
        assert_eq!(projected["admission"]["phase"], "admitted");

        for _ in 0..crate::db::AutomaticContinuationAdmission::MAX_NO_PROGRESS_ATTEMPTS {
            state
                .db
                .record_automatic_continuation_no_progress(&root.id, "dispatch unavailable")
                .await
                .unwrap();
        }
        let failed = create_router(state)
            .oneshot(Request::builder().uri(&uri).body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(failed.status(), StatusCode::OK);
        let failed: serde_json::Value =
            serde_json::from_slice(&to_bytes(failed.into_body(), usize::MAX).await.unwrap())
                .unwrap();
        assert_eq!(failed["admission"]["phase"], "failed");
        assert_eq!(
            failed["admission"]["actionable_failure"]["accepted_handoff"],
            "persisted API handoff"
        );
        assert_eq!(
            failed["admission"]["actionable_failure"]["first_message_id"],
            "auto-api-opening"
        );
    }

    #[tokio::test]
    async fn router_renames_product_conversation_name_and_projection() {
        let state = make_test_state().await;
        let root = state
            .db
            .create_conversation("pc-rename-root", "original-slug", "/tmp", true, None, None)
            .await
            .unwrap();
        let _successor =
            create_completed_continuation(&state, &root, "rename-handoff", "rename-opening").await;
        sqlx::query("UPDATE conversations SET title = 'Legacy Chain Name' WHERE id = ?1")
            .bind(&root.id)
            .execute(state.db.pool())
            .await
            .unwrap();

        let response = create_router(state.clone())
            .oneshot(
                Request::builder()
                    .method("PATCH")
                    .uri("/api/product-conversations/pc-rename-root/title")
                    .header("content-type", "application/json")
                    .body(Body::from(r#"{"title":"Renamed Product Conversation"}"#))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let body: serde_json::Value =
            serde_json::from_slice(&to_bytes(response.into_body(), usize::MAX).await.unwrap())
                .unwrap();
        assert_eq!(
            body["canonical_root"]["title"],
            "Renamed Product Conversation"
        );
        assert_eq!(
            body["canonical_root"]["slug"],
            "renamed-product-conversation"
        );
        assert_eq!(
            body["presentation"]["display_name"],
            "Renamed Product Conversation"
        );

        let root_after = state.db.get_conversation(&root.id).await.unwrap();
        assert_eq!(
            root_after.title.as_deref(),
            Some("Renamed Product Conversation")
        );
        assert_eq!(
            root_after.slug.as_deref(),
            Some("renamed-product-conversation")
        );
        assert_eq!(
            root_after.product_conversation_id,
            root.product_conversation_id
        );

        let legacy_chain = create_router(state)
            .oneshot(
                Request::builder()
                    .uri("/api/chains/pc-rename-root")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(legacy_chain.status(), StatusCode::OK);
        let legacy_body: serde_json::Value = serde_json::from_slice(
            &to_bytes(legacy_chain.into_body(), usize::MAX)
                .await
                .unwrap(),
        )
        .unwrap();
        assert_eq!(legacy_body["chain_name"], serde_json::Value::Null);
        assert_eq!(legacy_body["display_name"], "Renamed Product Conversation");
    }

    #[tokio::test]
    async fn router_rejects_overlong_product_conversation_title() {
        let state = make_test_state().await;
        let root = state
            .db
            .create_conversation("pc-long-title", "pc-long-title", "/tmp", true, None, None)
            .await
            .unwrap();
        let title = "x".repeat(200 + 1);

        let response = create_router(state)
            .oneshot(
                Request::builder()
                    .method("PATCH")
                    .uri(format!(
                        "/api/product-conversations/{}/title",
                        root.product_conversation_id
                    ))
                    .header("content-type", "application/json")
                    .body(Body::from(
                        serde_json::json!({ "title": title }).to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    }

    #[tokio::test]
    async fn original_boundary_messages_are_opt_in_and_have_no_parallel_handoff_summary() {
        let state = make_test_state().await;
        let root = state
            .db
            .create_conversation("representation", "representation", "/tmp", true, None, None)
            .await
            .unwrap();
        state
            .db
            .add_message(
                "original-user",
                &root.id,
                &MessageContent::user("original"),
                None,
                None,
            )
            .await
            .unwrap();
        let successor =
            create_completed_continuation(&state, &root, "original-boundary", "original-opening")
                .await;
        let uri = format!("/api/product-conversations/{}", successor.id);
        let response = create_router(state.clone())
            .oneshot(Request::builder().uri(&uri).body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let metadata: serde_json::Value =
            serde_json::from_slice(&to_bytes(response.into_body(), 1024 * 1024).await.unwrap())
                .unwrap();
        assert_eq!(
            metadata["segments"][0]["handoff"]["continuation_message_id"],
            "original-boundary"
        );
        assert!(metadata["segments"]
            .as_array()
            .unwrap()
            .iter()
            .flat_map(|segment| segment["messages"].as_array().unwrap())
            .all(|message| message["message_id"] != "original-boundary"));
        assert!(metadata.get("boundaries").is_none());
        let response = create_router(state.clone())
            .oneshot(
                Request::builder()
                    .uri(format!("{uri}?boundary_representation=original_messages"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let original: serde_json::Value =
            serde_json::from_slice(&to_bytes(response.into_body(), 1024 * 1024).await.unwrap())
                .unwrap();
        assert!(original["segments"]
            .as_array()
            .unwrap()
            .iter()
            .all(|segment| segment.get("handoff").is_none()));
        let boundaries = original["segments"]
            .as_array()
            .unwrap()
            .iter()
            .flat_map(|segment| segment["messages"].as_array().unwrap())
            .filter(|message| message["message_id"] == "original-boundary")
            .collect::<Vec<_>>();
        assert_eq!(boundaries.len(), 1);
        assert_eq!(boundaries[0]["conversation_id"], root.id);
        assert_eq!(boundaries[0]["sequence_id"], 2);
        assert_eq!(original["boundaries"][0]["message_id"], "original-boundary");
        assert!(original["boundaries"][0]["represented_successor_opening_message_id"].is_null());
        assert!(original["boundaries"][0].get("summary").is_none());
        let response = create_router(state)
            .oneshot(
                Request::builder()
                    .uri(format!("{uri}?boundary_representation=unknown"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    }

    #[tokio::test]
    #[allow(clippy::too_many_lines)]
    async fn history_does_not_advertise_reserved_opening_as_writable() {
        for coordinator in [false, true] {
            let state = make_test_state().await;
            let root = if coordinator {
                state
                    .db
                    .get_or_create_coordinator(
                        None,
                        phoenix_core::llm_language::LlmLanguage::default(),
                    )
                    .await
                    .unwrap()
            } else {
                state
                    .db
                    .create_conversation("ordinary", "ordinary", "/tmp", true, None, None)
                    .await
                    .unwrap()
            };
            state
                .db
                .add_message(
                    "reserved-boundary",
                    &root.id,
                    &MessageContent::Continuation(
                        phoenix_core::domain::db_schema::ContinuationContent {
                            summary: "reserved summary".to_owned(),
                        },
                    ),
                    None,
                    None,
                )
                .await
                .unwrap();
            state
                .db
                .update_conversation_state(
                    &root.id,
                    &ConvState::ContextExhausted {
                        summary: "reserved summary".to_owned(),
                    },
                )
                .await
                .unwrap();
            let (outcome, intent) = state
                .db
                .continue_conversation_with_intent(
                    &root.id,
                    crate::db::NewContinuationDispatchIntent::generated_predecessor_context(
                        ClientTurnKey::try_from("reserved-opening").unwrap(),
                        "reserved summary".to_owned(),
                    ),
                )
                .await
                .unwrap();
            assert_eq!(intent.unwrap().opening_authority, phoenix_core::domain::product_conversation::ContinuationOpeningAuthority::GeneratedPredecessorContext);
            let successor = match outcome {
                crate::db::ContinueOutcome::Created(successor) => successor,
                crate::db::ContinueOutcome::AlreadyContinued(_) => {
                    panic!("unexpected existing successor")
                }
                crate::db::ContinueOutcome::ParentNotContextExhausted { state_variant } => {
                    panic!("unexpected parent state {state_variant}")
                }
            };
            assert!(state
                .db
                .has_pending_continuation_opening(&successor.id)
                .await
                .unwrap());
            let prefix = if coordinator {
                "/api/global/coordinator/history"
            } else {
                "/api/product-conversations"
            };
            let uri = format!(
                "{prefix}/{}{}",
                root.id,
                if coordinator {
                    ""
                } else {
                    "?boundary_representation=original_messages"
                }
            );
            let response = create_router(state.clone())
                .oneshot(Request::builder().uri(&uri).body(Body::empty()).unwrap())
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::OK);
            let pending: serde_json::Value =
                serde_json::from_slice(&to_bytes(response.into_body(), 1024 * 1024).await.unwrap())
                    .unwrap();
            assert_eq!(pending["latest_transcript_row_id"], successor.id);
            assert_eq!(pending["latest_opening"]["status"], "pending");
            assert!(pending["writable_transcript_row_id"].is_null());
            state
                .db
                .add_message(
                    "reserved-opening",
                    &successor.id,
                    &MessageContent::continuation("reserved summary"),
                    None,
                    None,
                )
                .await
                .unwrap();
            assert!(state
                .db
                .has_completed_continuation_handoff(&root.id)
                .await
                .unwrap());
            assert!(!state
                .db
                .has_pending_continuation_opening(&successor.id)
                .await
                .unwrap());
            let response = create_router(state)
                .oneshot(Request::builder().uri(uri).body(Body::empty()).unwrap())
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::OK);
            let ready: serde_json::Value =
                serde_json::from_slice(&to_bytes(response.into_body(), 1024 * 1024).await.unwrap())
                    .unwrap();
            assert_eq!(ready["latest_opening"]["status"], "accepted");
            assert_eq!(ready["writable_transcript_row_id"], successor.id);
            assert_eq!(
                ready["boundaries"][0]["represented_successor_opening_message_id"],
                "reserved-opening"
            );
            assert!(ready["segments"]
                .as_array()
                .unwrap()
                .iter()
                .flat_map(|segment| segment["messages"].as_array().unwrap())
                .all(|message| message["message_id"] != "reserved-opening"));
        }
    }

    #[tokio::test]
    #[allow(clippy::too_many_lines)]
    async fn global_history_uses_exact_boundaries_and_pages_without_ordinary_authority() {
        let state = make_test_state().await;
        let root = state
            .db
            .get_or_create_coordinator(None, phoenix_core::llm_language::LlmLanguage::default())
            .await
            .unwrap();
        state
            .db
            .add_message(
                "global-root",
                &root.id,
                &MessageContent::user("root"),
                None,
                None,
            )
            .await
            .unwrap();
        let middle =
            create_completed_continuation(&state, &root, "global-boundary-0", "global-opening-1")
                .await;
        state
            .db
            .add_message(
                "global-middle",
                &middle.id,
                &MessageContent::user("middle"),
                None,
                None,
            )
            .await
            .unwrap();
        let latest =
            create_completed_continuation(&state, &middle, "global-boundary-1", "global-opening-2")
                .await;
        state
            .db
            .add_message(
                "global-latest",
                &latest.id,
                &MessageContent::user("latest"),
                None,
                None,
            )
            .await
            .unwrap();
        let mut before = None;
        let mut pages = Vec::new();
        for _ in 0..10 {
            let suffix = before
                .as_ref()
                .map_or_else(String::new, |cursor| format!("&before={cursor}"));
            let response = create_router(state.clone())
                .oneshot(
                    Request::builder()
                        .uri(format!(
                            "/api/global/coordinator/history/{}?message_limit=2{suffix}",
                            root.id
                        ))
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::OK);
            let page: serde_json::Value =
                serde_json::from_slice(&to_bytes(response.into_body(), 1024 * 1024).await.unwrap())
                    .unwrap();
            assert!(page.get("ordinary_lifecycle").is_none());
            assert!(page.get("close").is_none());
            assert!(page.get("work_identity").is_none());
            assert_eq!(page["latest_transcript_row_id"], latest.id);
            assert_eq!(page["boundaries"].as_array().unwrap().len(), 2);
            assert_eq!(page["boundaries"][0]["message_id"], "global-boundary-0");
            assert_eq!(page["boundaries"][1]["message_id"], "global-boundary-1");
            let messages = page["segments"]
                .as_array()
                .unwrap()
                .iter()
                .flat_map(|segment| segment["messages"].as_array().unwrap())
                .map(|message| message["message_id"].as_str().unwrap().to_owned())
                .collect::<Vec<_>>();
            assert!(messages.len() <= 2);
            pages.push(messages);
            before = page["before"].as_str().map(str::to_owned);
            if before.is_none() {
                break;
            }
        }
        assert!(before.is_none(), "bounded fixture pagination exhausted");
        let ids = pages.into_iter().rev().flatten().collect::<Vec<_>>();
        assert_eq!(
            ids,
            vec![
                "global-root",
                "global-boundary-0",
                "global-opening-1",
                "global-middle",
                "global-boundary-1",
                "global-opening-2",
                "global-latest"
            ]
        );
        let ordinary = state
            .db
            .create_conversation("ordinary", "ordinary", "/tmp", true, None, None)
            .await
            .unwrap();
        let rejected = create_router(state)
            .oneshot(
                Request::builder()
                    .uri(format!("/api/global/coordinator/history/{}", ordinary.id))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(rejected.status(), StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn router_lists_one_ordinary_row_and_resolves_member_snapshot() {
        let state = make_test_state().await;
        let root = state
            .db
            .create_conversation("root", "root-slug", "/tmp", true, None, None)
            .await
            .unwrap();
        let successor = create_completed_continuation(&state, &root, "handoff", "opening").await;

        state
            .db
            .begin_close_foundation(
                &root.product_conversation_id,
                &TranscriptConversationId::parse(successor.id.clone()).unwrap(),
                "snapshot-close",
            )
            .await
            .unwrap();

        let list = create_router(state.clone())
            .oneshot(
                Request::builder()
                    .uri("/api/product-conversations")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(list.status(), StatusCode::OK);
        let listed: serde_json::Value =
            serde_json::from_slice(&to_bytes(list.into_body(), usize::MAX).await.unwrap()).unwrap();
        let rows = listed["product_conversations"].as_array().unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0]["canonical_root"]["slug"], "root-slug");
        assert_eq!(rows[0]["canonical_route"], "/c/root-slug");
        assert_eq!(rows[0]["presentation"]["display_name"], "Root Slug");
        assert_eq!(rows[0]["latest_transcript_row_id"], successor.id);

        let snapshot = create_router(state.clone())
            .oneshot(
                Request::builder()
                    .uri(format!(
                        "/api/product-conversations/{}?message_limit=2",
                        successor.id
                    ))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(snapshot.status(), StatusCode::OK);
        let snapshot: serde_json::Value =
            serde_json::from_slice(&to_bytes(snapshot.into_body(), usize::MAX).await.unwrap())
                .unwrap();
        assert_eq!(snapshot["requested_transcript_row_id"], successor.id);
        assert_eq!(snapshot["canonical_route"], "/c/root-slug");
        assert_eq!(snapshot["segments"][0]["segment_ordinal"], 0);
        assert_eq!(snapshot["segments"][0]["handoff"]["kind"], "historical");
        assert_eq!(
            snapshot["segments"][0]["handoff"]["continuation_message_id"],
            "handoff"
        );
        assert!(snapshot["segments"]
            .as_array()
            .unwrap()
            .iter()
            .flat_map(|segment| segment["messages"].as_array().unwrap())
            .all(|message| message["message_id"] != "handoff"));
        assert!(snapshot["segments"]
            .as_array()
            .unwrap()
            .iter()
            .flat_map(|segment| segment["messages"].as_array().unwrap())
            .any(|message| message["message_id"] == "opening"));
        assert!(snapshot["writable_transcript_row_id"].is_null());
        assert_eq!(snapshot["close"]["attempt_id"], "snapshot-close");
        assert_eq!(snapshot["close"]["phase"], "awaiting_blocker_resolution");
    }

    #[tokio::test]
    async fn coordinator_route_membership_identity_survives_leaf_continuation() {
        let state = make_test_state().await;
        let root = state
            .db
            .get_or_create_coordinator(None, phoenix_core::llm_language::LlmLanguage::default())
            .await
            .unwrap();
        let first =
            create_completed_continuation(&state, &root, "route-boundary-1", "route-opening-1")
                .await;
        let before = create_router(state.clone())
            .oneshot(
                Request::builder()
                    .uri(format!("/api/global/coordinator/route/{}", root.id))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(before.status(), StatusCode::OK);
        let before: serde_json::Value =
            serde_json::from_slice(&to_bytes(before.into_body(), 1024 * 1024).await.unwrap())
                .unwrap();
        let second =
            create_completed_continuation(&state, &first, "route-boundary-2", "route-opening-2")
                .await;
        for reference in [&root.id, &first.id, &second.id] {
            let after = create_router(state.clone())
                .oneshot(
                    Request::builder()
                        .uri(format!("/api/global/coordinator/route/{reference}"))
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(after.status(), StatusCode::OK);
            let after: serde_json::Value =
                serde_json::from_slice(&to_bytes(after.into_body(), 1024 * 1024).await.unwrap())
                    .unwrap();
            assert_eq!(after["coordinator_id"], before["coordinator_id"]);
            assert_eq!(after["coordinator_id"], root.id);
        }
    }

    #[tokio::test]
    async fn edited_completed_opening_remains_an_ordinary_message() {
        let state = make_test_state().await;
        let root = state
            .db
            .create_conversation("root", "root", "/tmp", true, None, None)
            .await
            .unwrap();
        create_completed_continuation(&state, &root, "handoff", "opening").await;
        sqlx::query("UPDATE messages SET content = ? WHERE message_id = 'opening'")
            .bind(
                serde_json::to_string(&MessageContent::user("edited opening").to_stored_json())
                    .unwrap(),
            )
            .execute(state.db.pool())
            .await
            .unwrap();

        let response = create_router(state)
            .oneshot(
                Request::builder()
                    .uri(format!("/api/product-conversations/{}", root.id))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let snapshot: serde_json::Value =
            serde_json::from_slice(&to_bytes(response.into_body(), usize::MAX).await.unwrap())
                .unwrap();
        assert_eq!(snapshot["segments"][0]["handoff"]["kind"], "historical");
        assert!(snapshot["segments"]
            .as_array()
            .unwrap()
            .iter()
            .flat_map(|segment| segment["messages"].as_array().unwrap())
            .any(|message| message["message_id"] == "opening"));
        assert!(snapshot["segments"]
            .as_array()
            .unwrap()
            .iter()
            .flat_map(|segment| segment["messages"].as_array().unwrap())
            .all(|message| message["message_id"] != "handoff"));
    }

    #[tokio::test]
    async fn historical_edge_renders_boundary_without_successor_message_id() {
        let state = make_test_state().await;
        let root = state
            .db
            .create_conversation("root", "root", "/tmp", true, None, None)
            .await
            .unwrap();
        state
            .db
            .update_conversation_state(
                &root.id,
                &ConvState::ContextExhausted {
                    summary: "exhausted".to_string(),
                },
            )
            .await
            .unwrap();
        let successor = match state.db.continue_conversation(&root.id).await.unwrap() {
            ContinueOutcome::Created(conversation) => conversation,
            other @ (ContinueOutcome::AlreadyContinued(_)
            | ContinueOutcome::ParentNotContextExhausted { .. }) => {
                panic!("expected continuation, got {other:?}")
            }
        };
        state
            .db
            .add_message(
                "legacy-handoff",
                &root.id,
                &MessageContent::Continuation(ContinuationContent {
                    summary: "legacy persisted handoff".to_string(),
                }),
                None,
                None,
            )
            .await
            .unwrap();
        state
            .db
            .add_message(
                "legacy-opening",
                &successor.id,
                &MessageContent::user("legacy opening"),
                None,
                None,
            )
            .await
            .unwrap();

        let response = create_router(state)
            .oneshot(
                Request::builder()
                    .uri(format!("/api/product-conversations/{}", root.id))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let snapshot: serde_json::Value =
            serde_json::from_slice(&to_bytes(response.into_body(), usize::MAX).await.unwrap())
                .unwrap();
        let handoff = &snapshot["segments"][0]["handoff"];
        assert_eq!(handoff["kind"], "historical");
        assert_eq!(handoff["continuation_message_id"], "legacy-handoff");
        assert!(handoff.get("accepted_successor_message_id").is_none());
        assert!(snapshot["segments"]
            .as_array()
            .unwrap()
            .iter()
            .flat_map(|segment| segment["messages"].as_array().unwrap())
            .all(|message| message["message_id"] != "legacy-handoff"));
        assert!(snapshot["segments"]
            .as_array()
            .unwrap()
            .iter()
            .flat_map(|segment| segment["messages"].as_array().unwrap())
            .any(|message| message["message_id"] == "legacy-opening"));
    }

    #[tokio::test]
    async fn aggregate_identity_uses_root_title_while_presentation_uses_latest_state() {
        let state = make_test_state().await;
        let root = state
            .db
            .create_conversation("root", "root-slug", "/tmp", true, None, None)
            .await
            .unwrap();
        let successor = create_completed_continuation(&state, &root, "handoff", "opening").await;
        let response = create_router(state)
            .oneshot(
                Request::builder()
                    .uri("/api/product-conversations")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        let body: serde_json::Value =
            serde_json::from_slice(&to_bytes(response.into_body(), usize::MAX).await.unwrap())
                .unwrap();
        let row = &body["product_conversations"][0];
        assert_eq!(row["canonical_root"]["title"], "Root Slug");
        assert_eq!(row["presentation"]["kind"], "state");
        assert_eq!(row["presentation"]["display_name"], "Root Slug");
        assert_eq!(row["presentation"]["presentation_mode"], "idle");
        assert_eq!(row["latest_transcript_row_id"], successor.id);
    }

    #[test]
    fn presentation_is_a_structurally_exclusive_action_or_state_value() {
        let action = presentation(
            Some("Root"),
            None,
            &ConvState::ContextExhausted {
                summary: "full".to_string(),
            },
            false,
            "fallback",
        );
        let continued = presentation(
            Some("Root"),
            None,
            &ConvState::ContextExhausted {
                summary: "full".to_string(),
            },
            true,
            "fallback",
        );
        assert!(matches!(
            action,
            ProductConversationPresentationView::NeedsAction { .. }
        ));
        assert!(matches!(
            continued,
            ProductConversationPresentationView::State { presentation_mode, .. }
                if presentation_mode == "done"
        ));
    }

    #[test]
    fn readable_route_encodes_unicode_as_one_component() {
        assert_eq!(
            product_route(Some("über-東京-café"), "stable-id"),
            "/c/%C3%BCber-%E6%9D%B1%E4%BA%AC-caf%C3%A9"
        );
        assert_eq!(product_route(None, "stable-id"), "/c/stable-id");
    }

    #[tokio::test]
    async fn canonical_route_is_readable_and_stable_id_aliases_survive_root_rename() {
        let state = make_test_state().await;
        let root = state
            .db
            .create_conversation("root", "root-slug", "/tmp", true, None, None)
            .await
            .unwrap();
        let expected_route = "/c/renamed-root";
        state
            .db
            .set_ordinary_product_conversation_title(&root.id, "renamed-root")
            .await
            .unwrap();

        for reference in [
            root.product_conversation_id.to_string(),
            root.id.clone(),
            "renamed-root".to_string(),
        ] {
            let response = create_router(state.clone())
                .oneshot(
                    Request::builder()
                        .uri(format!("/api/product-conversations/{reference}"))
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::OK);
            let snapshot: serde_json::Value =
                serde_json::from_slice(&to_bytes(response.into_body(), usize::MAX).await.unwrap())
                    .unwrap();
            assert_eq!(snapshot["canonical_route"], expected_route);
        }
    }

    #[tokio::test]
    async fn http_rename_returns_browser_projection_without_native_authority_or_receipt() {
        let state = make_test_state().await;
        let root = state
            .db
            .create_conversation(
                "http-rename-root",
                "http-rename-root",
                "/tmp",
                true,
                None,
                None,
            )
            .await
            .unwrap();
        sqlx::query(
            "UPDATE conversations SET coordinator_head = 0 WHERE runtime_role = 'coordinator'",
        )
        .execute(state.db.pool())
        .await
        .unwrap();
        let operation_id = uuid::Uuid::new_v4().to_string();
        let response = create_router(state.clone()).oneshot(
            Request::builder().method("PATCH")
                .uri(format!("/api/product-conversations/{}/title", root.id))
                .header("content-type", "application/json")
                .body(Body::from(serde_json::json!({
                    "title": "  HTTP Shared  ",
                    "operation_id": operation_id,
                    "source": {"source_instance_id": uuid::Uuid::new_v4().to_string(),
                        "transcript_id": "not-a-coordinator", "message_id": "forged", "tool_use_id": "forged"},
                    "expected_name_revision": 999
                }).to_string())).unwrap(),
        ).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let body: serde_json::Value =
            serde_json::from_slice(&to_bytes(response.into_body(), usize::MAX).await.unwrap())
                .unwrap();
        assert_eq!(
            body["product_conversation_id"],
            root.product_conversation_id.as_str()
        );
        assert_eq!(body["canonical_root"]["transcript_row_id"], root.id);
        assert_eq!(body["canonical_root"]["title"], "HTTP Shared");
        assert_eq!(body["canonical_root"]["slug"], "http-shared");
        assert_eq!(body["canonical_route"], "/c/http-shared");
        assert!(body.get("receipt").is_none());
        assert!(body.get("status").is_none());
        let projection = state
            .db
            .list_ordinary_product_conversation_projections()
            .await
            .unwrap()
            .into_iter()
            .find(|projection| projection.product_conversation_id == root.product_conversation_id)
            .unwrap();
        assert_eq!(
            body,
            serde_json::to_value(list_row(
                &projection,
                phoenix_db::ProductConversationReadState::Read,
                None,
                None
            ))
            .unwrap()
        );
        let revision: i64 =
            sqlx::query_scalar("SELECT name_revision FROM conversations WHERE id = ?1")
                .bind(&root.id)
                .fetch_one(state.db.pool())
                .await
                .unwrap();
        assert_eq!(revision, 1);
        let receipts: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM product_conversation_rename_receipts")
                .fetch_one(state.db.pool())
                .await
                .unwrap();
        assert_eq!(receipts, 0);
    }

    #[tokio::test]
    async fn rename_history_returns_typed_conflict() {
        let state = make_test_state().await;
        let root = state
            .db
            .create_conversation("history-title", "history-title", "/tmp", true, None, None)
            .await
            .unwrap();
        sqlx::query(
            "UPDATE product_conversations SET ordinary_lifecycle = 'history' WHERE id = ?1",
        )
        .bind(root.product_conversation_id.as_str())
        .execute(state.db.pool())
        .await
        .unwrap();

        let response = create_router(state)
            .oneshot(
                Request::builder()
                    .method("PATCH")
                    .uri(format!(
                        "/api/product-conversations/{}/title",
                        root.product_conversation_id
                    ))
                    .header("content-type", "application/json")
                    .body(Body::from(r#"{"title":"Changed"}"#))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::CONFLICT);
        let body: serde_json::Value =
            serde_json::from_slice(&to_bytes(response.into_body(), usize::MAX).await.unwrap())
                .unwrap();
        assert_eq!(body["error_type"], "product_conversation_not_open");
    }

    #[tokio::test]
    async fn one_row_aggregate_has_no_chain_qa_compatibility_or_writable_exhausted_leaf() {
        let state = make_test_state().await;
        let root = state
            .db
            .create_conversation("root", "root", "/tmp", true, None, None)
            .await
            .unwrap();
        state
            .db
            .update_conversation_state(
                &root.id,
                &ConvState::ContextExhausted {
                    summary: "exhausted".to_string(),
                },
            )
            .await
            .unwrap();
        let response = create_router(state)
            .oneshot(
                Request::builder()
                    .uri(format!("/api/product-conversations/{}", root.id))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let snapshot: serde_json::Value =
            serde_json::from_slice(&to_bytes(response.into_body(), usize::MAX).await.unwrap())
                .unwrap();
        assert!(snapshot["chain_qa_compatibility"].is_null());
        assert!(snapshot["writable_transcript_row_id"].is_null());
    }

    #[tokio::test]
    async fn list_and_snapshot_use_aggregate_lifecycle_despite_legacy_archived_bit() {
        let state = make_test_state().await;
        let conversation = state
            .db
            .create_conversation("lifecycle", "lifecycle", "/tmp", true, None, None)
            .await
            .unwrap();

        sqlx::query("UPDATE conversations SET archived = 1 WHERE id = ?")
            .bind(&conversation.id)
            .execute(state.db.pool())
            .await
            .unwrap();
        assert_list_and_snapshot_lifecycle(&state, &conversation.id, "open").await;

        sqlx::query("UPDATE product_conversations SET ordinary_lifecycle = 'history' WHERE id = ?")
            .bind(conversation.product_conversation_id.as_str())
            .execute(state.db.pool())
            .await
            .unwrap();
        sqlx::query("UPDATE conversations SET archived = 0 WHERE id = ?")
            .bind(&conversation.id)
            .execute(state.db.pool())
            .await
            .unwrap();
        assert_list_and_snapshot_lifecycle(&state, &conversation.id, "history").await;
    }

    #[tokio::test]
    async fn work_identity_uses_attached_environment_and_preserves_typed_task_summary() {
        let state = make_test_state().await;
        let conversation = state
            .db
            .create_conversation("work", "work", "/tmp", true, None, None)
            .await
            .unwrap();
        let scope_id = conversation.attached_work_scope_id.as_ref().unwrap();
        sqlx::query(
            "UPDATE work_scopes
             SET environment_kind = 'allocated_worktree', cwd = '/tmp/worktree',
                 worktree_path = '/tmp/worktree', branch_name = 'feature/work', base_branch = 'main'
             WHERE id = ?",
        )
        .bind(scope_id.as_str())
        .execute(state.db.pool())
        .await
        .unwrap();
        sqlx::query(
            "UPDATE conversations
             SET cm_kind = 'direct', cm_task_id = '17002', cm_task_title = 'Persist product conversation'
             WHERE id = ?",
        )
        .bind(&conversation.id)
        .execute(state.db.pool())
        .await
        .unwrap();

        let response = create_router(state)
            .oneshot(
                Request::builder()
                    .uri(format!("/api/product-conversations/{}", conversation.id))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        let snapshot: serde_json::Value =
            serde_json::from_slice(&to_bytes(response.into_body(), usize::MAX).await.unwrap())
                .unwrap();
        assert_eq!(snapshot["work_identity"]["worktree_path"], "/tmp/worktree");
        assert_eq!(snapshot["work_identity"]["branch_name"], "feature/work");
        assert_eq!(snapshot["work_identity"]["base_branch"], "main");
        assert_eq!(snapshot["work_identity"]["task_id"], "17002");
        assert_eq!(
            snapshot["work_identity"]["task_title"],
            "Persist product conversation"
        );
    }

    #[tokio::test]
    async fn writable_target_accepts_latest_segment_busy_or_cancelling_steering_states() {
        let state = make_test_state().await;
        for (slug, state_value) in [
            ("busy", ConvState::LlmRequesting { attempt: 1 }),
            (
                "cancelling",
                ConvState::CancellingSubAgents {
                    pending: vec![],
                    completed_results: vec![],
                    cause: phoenix_core::domain::sm_event::CancelCause::UserRequested,
                    spawn_tool_id: None,

                    forced_tool_retirement:
                        phoenix_core::domain::sm_state::ForcedToolRetirement::NotObserved,
                },
            ),
        ] {
            let conversation = state
                .db
                .create_conversation(slug, slug, "/tmp", true, None, None)
                .await
                .unwrap();
            state
                .db
                .update_conversation_state(&conversation.id, &state_value)
                .await
                .unwrap();
            let response = create_router(state.clone())
                .oneshot(
                    Request::builder()
                        .uri(format!("/api/product-conversations/{}", conversation.id))
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap();
            let snapshot: serde_json::Value =
                serde_json::from_slice(&to_bytes(response.into_body(), usize::MAX).await.unwrap())
                    .unwrap();
            assert_eq!(snapshot["writable_transcript_row_id"], conversation.id);
        }
    }

    #[allow(clippy::too_many_lines)]
    #[tokio::test]
    async fn aggregate_cursor_pages_without_gaps_or_duplicates_and_allows_tail_append() {
        let state = make_test_state().await;
        let root = state
            .db
            .create_conversation("root", "root", "/tmp", true, None, None)
            .await
            .unwrap();
        state
            .db
            .add_message(
                "root-1",
                &root.id,
                &MessageContent::user("root 1"),
                None,
                None,
            )
            .await
            .unwrap();
        let successor =
            create_completed_continuation(&state, &root, "root-handoff", "opening").await;
        state
            .db
            .add_message(
                "successor-1",
                &successor.id,
                &MessageContent::user("successor 1"),
                None,
                None,
            )
            .await
            .unwrap();
        state
            .db
            .add_message(
                "successor-2",
                &successor.id,
                &MessageContent::user("successor 2"),
                None,
                None,
            )
            .await
            .unwrap();

        let mut before = None;
        let mut emitted_cursor = None;
        let mut seen = Vec::new();
        let mut seen_handoffs = Vec::new();
        loop {
            let suffix = before
                .as_ref()
                .map_or_else(String::new, |cursor| format!("&before={cursor}"));
            let response = create_router(state.clone())
                .oneshot(
                    Request::builder()
                        .uri(format!(
                            "/api/product-conversations/{}?message_limit=2{suffix}",
                            root.id
                        ))
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::OK);
            let page: serde_json::Value =
                serde_json::from_slice(&to_bytes(response.into_body(), usize::MAX).await.unwrap())
                    .unwrap();
            for segment in page["segments"].as_array().unwrap() {
                for message in segment["messages"].as_array().unwrap() {
                    seen.push(message["message_id"].as_str().unwrap().to_string());
                }
                if let Some(handoff) = segment["handoff"].as_object() {
                    seen_handoffs.push(
                        handoff["continuation_message_id"]
                            .as_str()
                            .unwrap()
                            .to_string(),
                    );
                }
            }
            before = page["before"].as_str().map(str::to_string);
            emitted_cursor.get_or_insert_with(|| before.clone().unwrap());
            if !page["has_older"].as_bool().unwrap() {
                break;
            }
        }
        seen.sort();
        assert_eq!(
            seen,
            vec!["opening", "root-1", "successor-1", "successor-2"]
        );
        assert_eq!(seen_handoffs, vec!["root-handoff"]);

        state
            .db
            .add_message(
                "later",
                &successor.id,
                &MessageContent::user("later"),
                None,
                None,
            )
            .await
            .unwrap();
        let cursor_after_append = emitted_cursor.expect("first page emits a cursor");
        let appended_response = create_router(state)
            .oneshot(
                Request::builder()
                    .uri(format!(
                        "/api/product-conversations/{}?before={cursor_after_append}",
                        root.id
                    ))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(appended_response.status(), StatusCode::OK);
        let appended: serde_json::Value = serde_json::from_slice(
            &to_bytes(appended_response.into_body(), usize::MAX)
                .await
                .unwrap(),
        )
        .unwrap();
        let appended_ids = appended["segments"]
            .as_array()
            .unwrap()
            .iter()
            .flat_map(|segment| segment["messages"].as_array().unwrap())
            .map(|message| message["message_id"].as_str().unwrap())
            .collect::<Vec<_>>();
        assert_eq!(appended_ids, vec!["root-1", "opening"]);
    }

    async fn history_page(
        state: &AppState,
        reference: &str,
        before: Option<&str>,
    ) -> (StatusCode, serde_json::Value) {
        let suffix = before.map_or_else(String::new, |cursor| format!("&before={cursor}"));
        let response = create_router(state.clone())
            .oneshot(
                Request::builder()
                    .uri(format!(
                        "/api/product-conversations/{reference}?message_limit=2&boundary_representation=original_messages{suffix}"
                    ))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        let status = response.status();
        let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
        (status, serde_json::from_slice(&body).unwrap())
    }

    fn page_message_ids(page: &serde_json::Value) -> Vec<String> {
        page["segments"]
            .as_array()
            .unwrap()
            .iter()
            .flat_map(|segment| segment["messages"].as_array().unwrap())
            .map(|message| message["message_id"].as_str().unwrap().to_owned())
            .collect()
    }

    /// A chain of `members`, each holding three messages and, but for the last, its boundary.
    async fn history_chain(state: &AppState, members: usize) -> Vec<crate::db::Conversation> {
        let mut chain = vec![state
            .db
            .create_conversation("root", "root", "/tmp", true, None, None)
            .await
            .unwrap()];
        for member in 0..members {
            for index in 0..3 {
                let id = format!("m{member}-{index}");
                state
                    .db
                    .add_message(
                        &id,
                        &chain[member].id,
                        &MessageContent::user(id.as_str()),
                        None,
                        None,
                    )
                    .await
                    .unwrap();
            }
            if member + 1 < members {
                let next = create_completed_continuation(
                    state,
                    &chain[member],
                    &format!("boundary-{member}"),
                    &format!("opening-{member}"),
                )
                .await;
                chain.push(next);
            }
        }
        chain
    }

    #[tokio::test]
    async fn aggregate_cursor_survives_appends_and_continuation_at_every_page() {
        // For each page boundary in turn, append everywhere and continue the head there.
        for interrupted_page in 0..8 {
            let state = make_test_state().await;
            let chain = history_chain(&state, 3).await;
            let mut expected = Vec::new();
            for member in &chain {
                for message in state.db.get_messages(&member.id).await.unwrap() {
                    expected.push(message.message_id);
                }
            }
            let mut seen = Vec::new();
            let mut before: Option<String> = None;
            for page in 0..20 {
                let (status, body) = history_page(&state, &chain[0].id, before.as_deref()).await;
                assert_eq!(
                    status,
                    StatusCode::OK,
                    "interrupted={interrupted_page} page={page}"
                );
                seen.extend(page_message_ids(&body));
                assert!(
                    body["segments"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .all(|segment| { segment["segment_ordinal"].as_i64().unwrap() < 3 }),
                    "a page listed the member continued after the walk began"
                );
                before = body["before"].as_str().map(str::to_owned);
                if page == interrupted_page {
                    for (index, member) in chain.iter().enumerate() {
                        let id = format!("late-{index}");
                        state
                            .db
                            .add_message(
                                &id,
                                &member.id,
                                &MessageContent::user(id.as_str()),
                                None,
                                None,
                            )
                            .await
                            .unwrap();
                    }
                    create_completed_continuation(
                        &state,
                        chain.last().unwrap(),
                        "late-boundary",
                        "late-opening",
                    )
                    .await;
                }
                if before.is_none() {
                    break;
                }
            }
            assert!(before.is_none(), "walk ended");
            let mut unique = seen.clone();
            unique.sort();
            unique.dedup();
            assert_eq!(unique.len(), seen.len(), "repeated: {seen:?}");
            for id in &expected {
                assert!(
                    seen.contains(id),
                    "interrupted={interrupted_page} omitted {id}: {seen:?}"
                );
            }
        }
    }

    #[tokio::test]
    async fn aggregate_cursor_is_stale_only_for_its_own_member() {
        let state = make_test_state().await;
        let chain = history_chain(&state, 3).await;
        let (_, first) = history_page(&state, &chain[0].id, None).await;
        let cursor = first["before"].as_str().unwrap();
        for (index, expected) in [
            (0, StatusCode::OK),
            (1, StatusCode::OK),
            (2, StatusCode::BAD_REQUEST),
        ] {
            sqlx::query("UPDATE conversations SET transcript_generation = transcript_generation + 1 WHERE id = ?1")
                .bind(&chain[index].id)
                .execute(state.db.pool())
                .await
                .unwrap();
            let (status, _) = history_page(&state, &chain[0].id, Some(cursor)).await;
            assert_eq!(status, expected, "generation change in member {index}");
        }
    }

    fn cursor_json(cursor: &str) -> serde_json::Value {
        serde_json::from_slice(&URL_SAFE_NO_PAD.decode(cursor).unwrap()).unwrap()
    }

    #[tokio::test]
    async fn aggregate_cursor_must_name_the_member_at_its_ordinal() {
        let state = make_test_state().await;
        let chain = history_chain(&state, 3).await;
        let (_, first) = history_page(&state, &chain[0].id, None).await;
        let mut cursor = cursor_json(first["before"].as_str().unwrap());
        assert_eq!(cursor["transcript_row_id"], chain[2].id.as_str());
        assert!(chain
            .iter()
            .all(|member| member.transcript_generation == chain[0].transcript_generation));
        cursor["transcript_row_id"] = chain[1].id.as_str().into();
        let encoded = URL_SAFE_NO_PAD.encode(serde_json::to_vec(&cursor).unwrap());
        let (status, _) = history_page(&state, &chain[0].id, Some(&encoded)).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
    }

    #[tokio::test]
    async fn aggregate_cursor_with_per_member_vectors_is_rejected() {
        let state = make_test_state().await;
        let chain = history_chain(&state, 2).await;
        let (_, first) = history_page(&state, &chain[0].id, None).await;
        let mut cursor = cursor_json(first["before"].as_str().unwrap());
        let fields = cursor.as_object_mut().unwrap();
        fields.remove("transcript_row_id");
        fields.remove("transcript_generation");
        fields.insert(
            "generation".into(),
            serde_json::json!([{"transcript_row_id": chain[0].id, "transcript_generation": 1}]),
        );
        fields.insert("segment_ceilings".into(), serde_json::json!([]));
        let encoded = URL_SAFE_NO_PAD.encode(serde_json::to_vec(&cursor).unwrap());
        let (status, _) = history_page(&state, &chain[0].id, Some(&encoded)).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
    }

    #[tokio::test]
    async fn aggregate_cursor_size_is_independent_of_member_count() {
        let mut sizes = Vec::new();
        for members in [2, 8] {
            let state = make_test_state().await;
            let chain = history_chain(&state, members).await;
            let (_, first) = history_page(&state, &chain[0].id, None).await;
            sizes.push(first["before"].as_str().unwrap().len());
        }
        assert!(
            sizes[1] <= sizes[0] + 8,
            "cursor grew with members: {sizes:?}"
        );
    }

    #[tokio::test]
    async fn aggregate_cursor_rejects_topology_generation_change() {
        let state = make_test_state().await;
        let root = state
            .db
            .create_conversation("root", "root", "/tmp", true, None, None)
            .await
            .unwrap();
        for message_id in ["one", "two"] {
            state
                .db
                .add_message(
                    message_id,
                    &root.id,
                    &MessageContent::user(message_id),
                    None,
                    None,
                )
                .await
                .unwrap();
        }
        let first = create_router(state.clone())
            .oneshot(
                Request::builder()
                    .uri(format!(
                        "/api/product-conversations/{}?message_limit=1",
                        root.id
                    ))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        let first: serde_json::Value =
            serde_json::from_slice(&to_bytes(first.into_body(), usize::MAX).await.unwrap())
                .unwrap();
        let cursor = first["before"].as_str().unwrap();
        sqlx::query("UPDATE conversations SET transcript_generation = transcript_generation + 1 WHERE id = ?1")
            .bind(&root.id)
            .execute(state.db.pool())
            .await
            .unwrap();
        let response = create_router(state)
            .oneshot(
                Request::builder()
                    .uri(format!(
                        "/api/product-conversations/{}?before={cursor}",
                        root.id
                    ))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    }

    #[allow(clippy::too_many_lines)]
    #[tokio::test]
    async fn aggregate_cursor_resumes_unique_monotonic_sequence_ids() {
        let state = make_test_state().await;
        let root = state
            .db
            .create_conversation("root", "root", "/tmp", true, None, None)
            .await
            .unwrap();
        for message_id in ["duplicate-a", "duplicate-b"] {
            state
                .db
                .add_message(
                    message_id,
                    &root.id,
                    &MessageContent::user(message_id),
                    None,
                    None,
                )
                .await
                .unwrap();
        }
        let first = create_router(state.clone())
            .oneshot(
                Request::builder()
                    .uri(format!(
                        "/api/product-conversations/{}?message_limit=1",
                        root.id
                    ))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        let first: serde_json::Value =
            serde_json::from_slice(&to_bytes(first.into_body(), usize::MAX).await.unwrap())
                .unwrap();
        let cursor = first["before"].as_str().unwrap().to_string();
        let second = create_router(state.clone())
            .oneshot(
                Request::builder()
                    .uri(format!(
                        "/api/product-conversations/{}?before={cursor}",
                        root.id
                    ))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(second.status(), StatusCode::OK);
        let second: serde_json::Value =
            serde_json::from_slice(&to_bytes(second.into_body(), usize::MAX).await.unwrap())
                .unwrap();
        let first_id = first["segments"][0]["messages"][0]["message_id"]
            .as_str()
            .unwrap();
        let second_id = second["segments"][0]["messages"][0]["message_id"]
            .as_str()
            .unwrap();
        assert_ne!(first_id, second_id);

        let ordered = create_router(state.clone())
            .oneshot(
                Request::builder()
                    .uri(format!(
                        "/api/product-conversations/{}?message_limit=2",
                        root.id
                    ))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        let ordered: serde_json::Value =
            serde_json::from_slice(&to_bytes(ordered.into_body(), usize::MAX).await.unwrap())
                .unwrap();
        let ordered_ids = ordered["segments"][0]["messages"]
            .as_array()
            .unwrap()
            .iter()
            .map(|message| message["message_id"].as_str().unwrap())
            .collect::<Vec<_>>();
        assert_eq!(ordered_ids, vec!["duplicate-a", "duplicate-b"]);

        state
            .db
            .add_message(
                "duplicate-z",
                &root.id,
                &MessageContent::user("duplicate-z"),
                None,
                None,
            )
            .await
            .unwrap();
        let appended_response = create_router(state)
            .oneshot(
                Request::builder()
                    .uri(format!(
                        "/api/product-conversations/{}?before={cursor}",
                        root.id
                    ))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(appended_response.status(), StatusCode::OK);
    }

    #[tokio::test]
    async fn router_refuses_product_title_rename_for_excluded_references() {
        let state = make_test_state().await;
        let root = state
            .db
            .create_conversation("ordinary-root", "ordinary-root", "/tmp", true, None, None)
            .await
            .unwrap();
        let subagent = state
            .db
            .create_subagent_conversation(
                "sub-title-denied",
                "sub-title-denied",
                "/tmp",
                &root.id,
                "model",
                &root.conv_mode,
                phoenix_core::llm_language::LlmLanguage::default(),
                root.attached_work_scope_id.as_ref(),
                phoenix_db::SubAgentExecution {
                    connection: "mock",
                    effort: None,
                    persona: None,
                },
            )
            .await
            .unwrap();
        let coordinator = state
            .db
            .get_or_create_coordinator(None, phoenix_core::llm_language::LlmLanguage::default())
            .await
            .unwrap();
        let absent = "absent-title-denied".to_string();
        for reference in [&subagent.id, &coordinator.id, &absent] {
            let response = create_router(state.clone())
                .oneshot(
                    Request::builder()
                        .method("PATCH")
                        .uri(format!("/api/product-conversations/{reference}/title"))
                        .header("content-type", "application/json")
                        .body(Body::from(r#"{"title":"Denied"}"#))
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::NOT_FOUND);
        }
    }

    #[tokio::test]
    async fn router_returns_404_only_for_excluded_references() {
        let state = make_test_state().await;
        let root = state
            .db
            .create_conversation("root", "root", "/tmp", true, None, None)
            .await
            .unwrap();
        let subagent = state
            .db
            .create_subagent_conversation(
                "sub",
                "sub",
                "/tmp",
                &root.id,
                "model",
                &root.conv_mode,
                phoenix_core::llm_language::LlmLanguage::default(),
                root.attached_work_scope_id.as_ref(),
                phoenix_db::SubAgentExecution {
                    connection: "mock",
                    effort: None,
                    persona: None,
                },
            )
            .await
            .unwrap();
        let coordinator = state
            .db
            .get_or_create_coordinator(None, phoenix_core::llm_language::LlmLanguage::default())
            .await
            .unwrap();
        let absent = "absent".to_string();
        for reference in [&subagent.id, &coordinator.id, &absent] {
            let response = create_router(state.clone())
                .oneshot(
                    Request::builder()
                        .uri(format!("/api/product-conversations/{reference}"))
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::NOT_FOUND);
        }
    }
}
