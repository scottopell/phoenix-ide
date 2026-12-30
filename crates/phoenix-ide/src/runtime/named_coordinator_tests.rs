use super::*;
use crate::coordinator_extensions::ExtensionRuntime;
use crate::named_coordinators::NamedCoordinators;
use crate::tools::ToolContext;
use phoenix_core::domain::product_conversation::ProductConversationId;

impl RuntimeManager {
    pub(crate) fn named_executor_for_test(
        &self,
        product: ProductConversationId,
        transcript: &str,
        name: &str,
    ) -> ToolRegistryExecutor {
        ToolRegistryExecutor::named_coordinator(
            self.db().clone(),
            Arc::clone(&self.coordinator_extensions),
            product,
            transcript.into(),
            name.into(),
            None,
        )
    }
}

pub(super) async fn provision(db: &Database, name: &str) -> (ProductConversationId, String) {
    provision_route(db, name, "claude-sonnet-5-5", "mock").await
}

async fn provision_route(
    db: &Database,
    name: &str,
    model: &str,
    plan: &str,
) -> (ProductConversationId, String) {
    let product = db
        .provision_named_coordinator(
            name,
            model,
            crate::llm_language::LlmLanguage::default(),
            plan,
        )
        .await
        .unwrap();
    let head = db
        .read_coordinator_product_snapshot_by_id(&product, None, 1)
        .await
        .unwrap()
        .aggregate
        .latest_transcript_row_id;
    (product, head)
}

fn activated() -> Arc<ExtensionRuntime> {
    let named = NamedCoordinators::parse(
        r#"
        version = 1
        [coordinators.helper]
        enabled = true
        instructions = "Only save a synthetic proposal."
        [coordinators.solo]
        enabled = true
        instructions = "Return a synthetic availability summary."
        "#,
    )
    .unwrap();
    ExtensionRuntime::with_named_instructions_for_test(named)
}

#[tokio::test]
#[allow(clippy::too_many_lines)] // One runtime before and after continuation.
async fn named_prompt_and_tool_dispatch_follow_the_exact_head_without_a_work_scope() {
    let mut manager = super::scope_liveness_tests::test_manager().await;
    let db = manager.db().clone();
    manager.coordinator_extensions = activated();
    let (helper, predecessor) = provision(&db, "helper").await;
    let (solo, other) = provision(&db, "solo").await;
    let original = db.get_conversation(&predecessor).await.unwrap();
    let prompt = manager
        .named_coordinator_system_prompt(&original)
        .await
        .unwrap()
        .unwrap();
    assert!(prompt.contains("Only save a synthetic proposal."));
    assert!(!prompt.contains("Return a synthetic availability summary."));
    assert_eq!(
        conversation_resource_scope(&db, &original).await.unwrap(),
        None
    );
    assert!(
        crate::resource_authority::resolve_resource_authority(&db, &original)
            .await
            .is_err()
    );
    assert!(db.coordinator_conversation_id().await.unwrap().is_none());
    assert!(manager
        .conversation_broadcaster(&predecessor)
        .await
        .scanner_kick
        .is_none());

    let executor = ToolRegistryExecutor::named_coordinator(
        db.clone(),
        Arc::clone(&manager.coordinator_extensions),
        helper.clone(),
        predecessor.clone(),
        "helper".into(),
        None,
    );
    executor.require_current_named_coordinator().await.unwrap();
    assert!(executor.definitions().await.is_empty());
    executor.upgrade_to_work_mode();
    assert!(
        executor.definitions().await.is_empty(),
        "named executor must never gain a Work registry"
    );
    let ctx = ToolContext::new_without_filesystem(
        tokio_util::sync::CancellationToken::new(),
        predecessor.clone(),
        manager.browser_sessions.clone(),
        manager.bash_handles.clone(),
        manager.llm_registry.clone(),
        manager.terminals.clone(),
        manager.tmux_registry.clone(),
        ResourceScopeKey::Unattached(predecessor.clone()),
        crate::work_scope::ResourceAuthority::Restricted,
    );
    for name in [
        "bash",
        "create_goal",
        "spawn_agents",
        "read_authority",
        "other__save_proposal",
    ] {
        let call = deny_gate::CheckedToolCall::cleared_for_test(name, serde_json::json!({}));
        let result = executor.execute(call, ctx.clone()).await.unwrap();
        assert!(
            !result.is_success(),
            "named executor resolved {name} without an extension grant"
        );
    }

    db.update_conversation_state(
        &predecessor,
        &ConvState::ContextExhausted {
            summary: "Keep the same instructions".into(),
        },
    )
    .await
    .unwrap();
    let (crate::db::ContinueOutcome::Created(successor), _) = db
        .continue_conversation_with_intent(
            &predecessor,
            crate::db::NewContinuationDispatchIntent::generated_predecessor_context(
                phoenix_workflow::ClientTurnKey::new(uuid::Uuid::new_v4().to_string()).unwrap(),
                "Keep the same instructions".into(),
            ),
        )
        .await
        .unwrap()
    else {
        panic!("expected a named successor");
    };
    assert_eq!(successor.product_conversation_id, helper);
    assert!(executor
        .require_current_named_coordinator()
        .await
        .unwrap_err()
        .contains("no longer current"));
    assert!(executor.definitions().await.is_empty());
    assert!(manager
        .named_coordinator_system_prompt(&original)
        .await
        .is_err());
    assert_eq!(
        manager
            .named_coordinator_system_prompt(&successor)
            .await
            .unwrap()
            .as_deref(),
        Some(prompt.as_str())
    );
    assert!(db
        .is_current_named_coordinator_transcript(&solo, &other)
        .await
        .unwrap());
}

const SONNET: &str = "claude-sonnet-5-5";
const HAIKU: &str = "claude-haiku-5-5";
const RETIRED: &str = "claude-haiku-4-5";

async fn manager_with_named_pin(model: &str, plan: &str) -> Arc<RuntimeManager> {
    let mut manager = super::scope_liveness_tests::test_manager().await;
    let named = NamedCoordinators::parse(&format!(
        r#"
        version = 1
        [coordinators.helper]
        enabled = true
        instructions = "Synthetic"
        model_route = {{ model = "{model}", access_plan = "{plan}" }}
        "#,
    ))
    .unwrap();
    manager.coordinator_extensions = ExtensionRuntime::with_named_instructions_for_test(named);
    manager.llm_registry = Arc::new(ModelRegistry::for_test_declared(
        r#"
        [access.primary]
        auth = { kind = "env", var = "PRIMARY_KEY" }
        endpoints = { anthropic = "http://127.0.0.1:9/v1/messages" }
        include = ["claude-sonnet-5-5"]
        [access.secondary]
        auth = { kind = "env", var = "SECONDARY_KEY" }
        endpoints = { anthropic = "http://127.0.0.1:9/v1/messages" }
        include = ["claude-sonnet-5-5", "claude-haiku-5-5"]
        [routing]
        default = ["primary", "secondary"]
        "#,
        &[("PRIMARY_KEY", "synthetic"), ("SECONDARY_KEY", "synthetic")],
    ));
    Arc::new(manager)
}

type ModelPinDriftCase = (
    &'static str,
    &'static str,
    Option<&'static str>,
    Option<&'static str>,
    &'static str,
);

const PIN_DRIFT_CASES: &[ModelPinDriftCase] = &[
    (
        SONNET,
        "secondary",
        None,
        Some("secondary"),
        "persisted model",
    ),
    (
        SONNET,
        "secondary",
        Some(HAIKU),
        Some("secondary"),
        "persisted model",
    ),
    (
        SONNET,
        "secondary",
        Some(SONNET),
        None,
        "persisted access plan",
    ),
    (
        SONNET,
        "secondary",
        Some(SONNET),
        Some("primary"),
        "persisted access plan",
    ),
    (
        SONNET,
        "missing",
        Some(SONNET),
        Some("missing"),
        "unavailable",
    ),
    (
        RETIRED,
        "secondary",
        Some(RETIRED),
        Some("secondary"),
        "unavailable",
    ),
];

#[tokio::test]
async fn startup_and_materialization_reject_missing_mismatched_or_retired_named_routes() {
    for (pinned_model, pinned_plan, stored_model, stored_plan, explanation) in
        PIN_DRIFT_CASES.iter().copied()
    {
        let manager = manager_with_named_pin(pinned_model, pinned_plan).await;
        let (_, id) = provision_route(manager.db(), "helper", pinned_model, pinned_plan).await;
        sqlx::query("UPDATE conversations SET model = ?1, access_plan = ?2 WHERE id = ?3")
            .bind(stored_model)
            .bind(stored_plan)
            .bind(&id)
            .execute(manager.db().pool())
            .await
            .unwrap();
        let conversation = manager.db().get_conversation(&id).await.unwrap();
        if pinned_model == RETIRED {
            assert_eq!(
                manager.resolve_runtime_model_id(&conversation).unwrap(),
                HAIKU
            );
            assert!(manager.has_runtime_model_metadata(&conversation));
        }
        assert!(manager.named_model_is_pinned("helper"));
        manager
            .check_named_model_pin("unpinned", &conversation)
            .await
            .unwrap();
        let error = manager
            .check_named_model_pin("helper", &conversation)
            .await
            .unwrap_err();
        assert!(error.contains(explanation), "{error}");

        manager
            .db()
            .update_conversation_state(
                &id,
                &ConvState::SeededLlmRequesting {
                    seed_message_id: "synthetic-opening".into(),
                    attempt: 1,
                },
            )
            .await
            .unwrap();
        manager.settle_persisted_llm_requests().await.unwrap();
        assert!(manager.try_get_handle(&id).await.is_none());
        let settled = manager.db().get_conversation(&id).await.unwrap();
        assert!(
            matches!(settled.state, ConvState::Error { message, .. } if message.contains(explanation))
        );
        assert_eq!(settled.model.as_deref(), stored_model);
        assert_eq!(
            manager
                .db()
                .get_conversation_access_plan(&id)
                .await
                .unwrap()
                .as_deref(),
            stored_plan
        );
        assert!(
            matches!(manager.get_or_create(&id).await, Err(error) if error.contains(explanation))
        );
    }
}

#[tokio::test]
async fn named_continuation_preserves_a_nondefault_exact_route() {
    let manager = manager_with_named_pin(SONNET, "secondary").await;
    let db = manager.db();
    let (product, predecessor) = provision_route(db, "helper", SONNET, "secondary").await;
    assert_eq!(
        manager
            .model_registry()
            .default_plan_for(SONNET)
            .unwrap()
            .as_str(),
        "primary"
    );
    let original = db.get_conversation(&predecessor).await.unwrap();
    manager
        .check_named_model_pin("helper", &original)
        .await
        .unwrap();
    db.update_conversation_state(
        &predecessor,
        &ConvState::ContextExhausted {
            summary: "Synthetic summary".into(),
        },
    )
    .await
    .unwrap();
    let (crate::db::ContinueOutcome::Created(successor), _) = db
        .continue_conversation_with_intent(
            &predecessor,
            crate::db::NewContinuationDispatchIntent::generated_predecessor_context(
                phoenix_workflow::ClientTurnKey::new(uuid::Uuid::new_v4().to_string()).unwrap(),
                "Synthetic summary".into(),
            ),
        )
        .await
        .unwrap()
    else {
        panic!("expected a named successor");
    };
    assert_eq!(successor.product_conversation_id, product);
    assert_eq!(successor.model.as_deref(), Some(SONNET));
    assert_eq!(
        db.get_conversation_access_plan(&successor.id)
            .await
            .unwrap()
            .as_deref(),
        Some("secondary")
    );
    manager
        .check_named_model_pin("helper", &successor)
        .await
        .unwrap();
    assert!(
        matches!(manager.get_or_create(&predecessor).await, Err(error) if error.contains("no longer current"))
    );
    assert!(manager.get_or_create(&successor.id).await.is_ok());
}

async fn catalog_drift_fixture() -> (
    Arc<ModelRegistry>,
    Arc<std::sync::atomic::AtomicUsize>,
    tokio::task::JoinHandle<()>,
) {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let unexpected_requests = Arc::new(AtomicUsize::new(0));
    let app = axum::Router::new()
        .route(
            "/v1/models",
            axum::routing::get(|| async {
                axum::Json(serde_json::json!({ "data": [{ "id": HAIKU }] }))
            }),
        )
        .fallback({
            let unexpected_requests = Arc::clone(&unexpected_requests);
            move || async move {
                unexpected_requests.fetch_add(1, Ordering::Relaxed);
                axum::http::StatusCode::NOT_FOUND
            }
        });
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

    let registry = Arc::new(ModelRegistry::for_test_declared(
        &format!(
            r#"
            [access.primary]
            auth = {{ kind = "env", var = "PRIMARY_KEY" }}
            endpoints = {{ anthropic = "{base}/v1/messages" }}
            include = ["{SONNET}"]
            [access.secondary]
            auth = {{ kind = "env", var = "SECONDARY_KEY" }}
            endpoints = {{ anthropic = "{base}/v1/messages" }}
            models_url = "{base}/v1/models"
            include = ["{SONNET}", "{HAIKU}"]
            [routing]
            default = ["primary", "secondary"]
            "#,
        ),
        &[("PRIMARY_KEY", "synthetic"), ("SECONDARY_KEY", "synthetic")],
    ));
    (registry, unexpected_requests, server)
}

#[tokio::test]
async fn frozen_named_client_refuses_dispatch_after_listing_hides_exact_route() {
    use phoenix_llm::{AccessPlanName, LlmErrorKind, LlmRequest, PromptCacheKey, RouteId};
    use std::sync::atomic::Ordering;

    let (registry, unexpected_requests, server) = catalog_drift_fixture().await;
    let pinned = RouteId::new(SONNET, AccessPlanName::parse("secondary").unwrap());
    let alternate = RouteId::new(SONNET, AccessPlanName::parse("primary").unwrap());
    assert!(registry.route_is_advertised(&pinned));
    assert!(registry
        .get_exact_named_execution_service(&pinned)
        .is_none());
    registry.set_listed_models_for_test(&pinned.plan, &[SONNET, HAIKU]);
    let service = registry.get_execution_service(SONNET, "secondary").unwrap();
    let frozen = Arc::new(RegistryLlmClient::for_exact_named_route(
        Arc::clone(&registry),
        pinned.clone(),
    ))
    .freeze_for_request()
    .unwrap();

    registry.set_listed_models_for_test(&pinned.plan, &[HAIKU]);
    assert!(!registry.route_is_advertised(&pinned));
    assert!(registry.route_is_advertised(&alternate));
    assert!(Arc::ptr_eq(
        &service,
        &registry.get_execution_service(SONNET, "secondary").unwrap(),
    ));

    registry.set_listed_models_for_test(&pinned.plan, &["unrecognized-model"]);
    assert!(registry.route_is_advertised(&pinned));
    assert!(registry
        .get_exact_named_execution_service(&pinned)
        .is_none());
    let request = LlmRequest {
        system: vec![],
        messages: vec![phoenix_llm::LlmMessage {
            role: phoenix_llm::MessageRole::User,
            source_message_id: None,
            content: vec![phoenix_llm::ContentBlock::Text {
                text: "Synthetic owner message".into(),
            }],
        }],
        provider_replay: None,
        output_replay: vec![],
        tool_availability: phoenix_core::domain::tool_availability::ToolAvailability::all(vec![]),
        max_tokens: 1,
        effective_effort: phoenix_llm::EffectiveEffort::native_unknown(),
        service_tier: phoenix_llm::EffectiveServiceTier::Standard,
        telemetry: None,
        cache_key: PromptCacheKey::stable("named-listing-drift"),
    };
    let (chunk_tx, _chunk_rx) = tokio::sync::mpsc::channel(1);
    let errors = [
        ("count_input", frozen.count_input(&request).await.err()),
        ("complete", frozen.complete(&request).await.err()),
        (
            "complete_streaming",
            frozen.complete_streaming(&request, &chunk_tx).await.err(),
        ),
    ];
    server.abort();
    assert_eq!(unexpected_requests.load(Ordering::Relaxed), 0);
    for (operation, error) in errors {
        let Some(error) = error else {
            panic!("{operation} did not refuse the unadvertised route");
        };
        assert_eq!(
            error.kind,
            LlmErrorKind::InvalidRequest,
            "{operation}: {error}"
        );
        assert!(
            error.message.contains(SONNET) && error.message.contains("secondary"),
            "{operation}: {error}"
        );
    }
}

#[tokio::test]
async fn named_materialization_rejects_a_persisted_overload_model_override() {
    use phoenix_core::domain::sm_state::{
        ServerOverloadPhase, ServerOverloadRetry, ServerOverloadTarget,
    };

    let manager = manager_with_named_pin(SONNET, "secondary").await;
    let (_, id) = provision_route(manager.db(), "helper", SONNET, "secondary").await;
    let now = phoenix_time::utc_now();
    manager
        .db()
        .update_conversation_state(
            &id,
            &ConvState::ServerOverloadRetrying {
                retry: ServerOverloadRetry {
                    target: ServerOverloadTarget::Ordinary,
                    phase: ServerOverloadPhase::Waiting {
                        retry_at: now + chrono::Duration::minutes(1),
                    },
                    attempt: 2,
                    started_at: now,
                    deadline_at: now + chrono::Duration::minutes(2),
                    logical_request_id: "synthetic-retry".into(),
                    model_id: HAIKU.into(),
                },
            },
        )
        .await
        .unwrap();
    let conversation = manager.db().get_conversation(&id).await.unwrap();
    assert_eq!(
        manager.resolve_runtime_model_id(&conversation).unwrap(),
        HAIKU
    );
    assert!(
        matches!(manager.get_or_create(&id).await, Err(error) if error.contains("overload retry"))
    );
}

async fn accept_undispatched_named_input(
    manager: &RuntimeManager,
    transcript: &str,
    message_id: &str,
    text: &str,
    opening: bool,
) {
    use phoenix_core::domain::sm_event::{
        PreparedDirectTurnDelivery, PreparedDirectTurnPayload, SubmittedDirectTurnExpansionPolicy,
        SubmittedDirectTurnIdentity,
    };
    use phoenix_workflow::{
        AcceptedDisposition, ClientTurnKey, ConversationAuthority, PreparedTurn, Timestamp,
        TurnOutcome,
    };
    let (origin, expansion_policy, llm_text) = if opening {
        (
            crate::db::InputOrigin::SystemGenerated,
            SubmittedDirectTurnExpansionPolicy::GeneratedPredecessorContext,
            Some(crate::send_chat_service::generated_predecessor_context_projection(text)),
        )
    } else {
        (
            crate::db::InputOrigin::UserApi,
            SubmittedDirectTurnExpansionPolicy::LiteralText,
            None,
        )
    };
    let payload = PreparedDirectTurnPayload::from_parts(
        SubmittedDirectTurnIdentity {
            origin,
            expansion_policy,
            message_id: message_id.into(),
            text: text.into(),
            images: vec![],
            files: vec![],
            user_agent: None,
            skill_invocation: None,
        },
        PreparedDirectTurnDelivery {
            text: text.into(),
            llm_text,
            images: vec![],
            files: vec![],
            user_agent: None,
            skill_invocation: None,
        },
    );
    let acceptance = manager
        .db()
        .workflow_repository()
        .accept_authoritative_turn(&phoenix_db::workflow::AcceptAuthoritativeTurn {
            client_key: ClientTurnKey::new(message_id).unwrap(),
            prepared: PreparedTurn::from_exact_payload(
                &ConversationAuthority(transcript.into()),
                payload.to_exact_bytes().unwrap(),
            ),
            accepted_at: Timestamp(1),
            disposition: AcceptedDisposition::Runtime,
        })
        .await
        .established()
        .unwrap()
        .unwrap();
    assert!(matches!(acceptance.outcome, TurnOutcome::Created { .. }));
}

fn synthetic_catalog_answer() -> impl axum::response::IntoResponse {
    (
        [("content-type", "text/event-stream")],
        concat!(
            "event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"id\":\"fixture\",\"type\":\"message\",\"role\":\"assistant\",\"content\":[],\"model\":\"claude-sonnet-5-5\",\"stop_reason\":null,\"stop_sequence\":null,\"usage\":{\"input_tokens\":1,\"output_tokens\":0}}}\n\n",
            "event: content_block_start\ndata: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"text\",\"text\":\"Recovered exactly\"}}\n\n",
            "event: content_block_stop\ndata: {\"type\":\"content_block_stop\",\"index\":0}\n\n",
            "event: message_delta\ndata: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\",\"stop_sequence\":null},\"usage\":{\"output_tokens\":1}}\n\n",
            "event: message_stop\ndata: {\"type\":\"message_stop\"}\n\n",
        ),
    )
}

async fn pending_catalog_manager(base: &str) -> Arc<RuntimeManager> {
    use std::fmt::Write as _;
    let mut config = "version = 1\n".to_owned();
    for name in ["helper", "opening", "stopped", "withdrawn"] {
        writeln!(config, "[coordinators.{name}]\nenabled = true\ninstructions = 'Synthetic'\nmodel_route = {{ model = '{SONNET}', access_plan = 'secondary' }}").unwrap();
    }
    let named = NamedCoordinators::parse(&config).unwrap();
    let mut manager = super::scope_liveness_tests::test_manager().await;
    manager.coordinator_extensions = ExtensionRuntime::with_named_instructions_for_test(named);
    manager.llm_registry = Arc::new(ModelRegistry::for_test_declared(
        &format!(
            r#"
        [access.primary]
        auth = {{ kind = "env", var = "PRIMARY_KEY" }}
        endpoints = {{ anthropic = "{base}/fallback" }}
        include = ["{SONNET}"]
        [access.secondary]
        auth = {{ kind = "env", var = "SECONDARY_KEY" }}
        endpoints = {{ anthropic = "{base}/exact" }}
        models_url = "{base}/listing"
        include = ["{SONNET}", "{HAIKU}"]
        [routing]
        default = ["primary", "secondary"]
    "#
        ),
        &[("PRIMARY_KEY", "synthetic"), ("SECONDARY_KEY", "synthetic")],
    ));
    Arc::new(manager)
}

#[tokio::test]
#[allow(clippy::too_many_lines)] // One restart lifecycle with independent owner, opening, and Stop controls.
async fn accepted_named_requests_wait_for_first_listing_without_blocking_startup_or_stop() {
    let (sent, mut calls) = tokio::sync::mpsc::unbounded_channel();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let manager =
        pending_catalog_manager(&format!("http://{}", listener.local_addr().unwrap())).await;
    let app = axum::Router::new().fallback(
        move |uri: axum::http::Uri, axum::Json(body): axum::Json<serde_json::Value>| {
            let sent = sent.clone();
            async move {
                sent.send((uri.path().to_owned(), body.to_string()))
                    .unwrap();
                synthetic_catalog_answer()
            }
        },
    );
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let (_, head) = provision_route(manager.db(), "helper", SONNET, "secondary").await;
    let (_, stopped) = provision_route(manager.db(), "stopped", SONNET, "secondary").await;
    let (_, predecessor) = provision_route(manager.db(), "opening", SONNET, "secondary").await;
    let handoff = "Synthetic reserved opening";
    manager
        .db()
        .update_conversation_state(
            &predecessor,
            &ConvState::ContextExhausted {
                summary: handoff.into(),
            },
        )
        .await
        .unwrap();
    let (crate::db::ContinueOutcome::Created(successor), _) = manager
        .db()
        .continue_conversation_with_intent(
            &predecessor,
            crate::db::NewContinuationDispatchIntent::generated_predecessor_context(
                phoenix_workflow::ClientTurnKey::new("cold-opening").unwrap(),
                handoff.into(),
            ),
        )
        .await
        .unwrap()
    else {
        panic!("expected a successor")
    };
    accept_undispatched_named_input(
        &manager,
        &head,
        "cold-owner",
        "Synthetic accepted owner input",
        false,
    )
    .await;
    accept_undispatched_named_input(
        &manager,
        &stopped,
        "cold-stopped",
        "Synthetic cancelled owner input",
        false,
    )
    .await;
    accept_undispatched_named_input(&manager, &successor.id, "cold-opening", handoff, true).await;
    let saved = manager.db().get_conversation(&head).await.unwrap();
    assert!(manager
        .check_named_model_pin("helper", &saved)
        .await
        .is_err());
    let storage = DatabaseStorage::new(manager.db().clone());
    phoenix_time::timer::timeout(std::time::Duration::from_secs(5), async {
        manager.resume_pending_continuations().await.unwrap();
        manager.settle_persisted_llm_requests().await.unwrap();
        for transcript in [&head, &stopped, &successor.id] {
            super::direct_turn_worker::dispatch_standalone(Arc::clone(&manager), transcript)
                .await
                .unwrap();
        }
        let mut stopped_states = manager
            .try_get_handle(&stopped)
            .await
            .unwrap()
            .state_rx
            .clone();
        stopped_states
            .wait_for(|state| state.phase.allows_user_cancel())
            .await
            .unwrap();
        let stopped_turn = MessageStore::load_active_direct_turn(&storage, &stopped)
            .await
            .unwrap()
            .unwrap()
            .into_active();
        assert!(manager
            .stop_observed_direct_turn(&stopped, stopped_turn, true)
            .await
            .unwrap());
    })
    .await
    .expect("startup and Stop must not wait on the initial model listing");
    assert!(calls.try_recv().is_err());
    let secondary = phoenix_llm::AccessPlanName::parse("secondary").unwrap();
    manager
        .llm_registry
        .set_listed_models_for_test(&secondary, &[SONNET]);
    let mut payloads = Vec::new();
    for _ in 0..2 {
        let (path, body) =
            phoenix_time::timer::timeout(std::time::Duration::from_secs(5), calls.recv())
                .await
                .unwrap()
                .unwrap();
        assert_eq!(path, "/exact");
        payloads.push(body);
    }
    assert_eq!(
        payloads
            .iter()
            .filter(|body| body.contains("Synthetic accepted owner input"))
            .count(),
        1
    );
    assert_eq!(
        payloads
            .iter()
            .filter(|body| body.contains(handoff))
            .count(),
        1
    );
    assert!(!payloads
        .iter()
        .any(|body| body.contains("Synthetic cancelled owner input")));
    for transcript in [&head, &successor.id] {
        let handle = manager.try_get_handle(transcript).await.unwrap();
        let mut states = handle.state_rx.clone();
        phoenix_time::timer::timeout(
            std::time::Duration::from_secs(5),
            states.wait_for(|state| state.phase == ConvState::Idle),
        )
        .await
        .unwrap()
        .unwrap();
    }
    assert!(calls.try_recv().is_err());
    manager.begin_process_shutdown();
    manager.drain_process_shutdown().await;
    server.abort();
}

#[tokio::test(start_paused = true)]
async fn pending_named_route_has_a_bounded_local_wait() {
    let (registry, calls, server) = catalog_drift_fixture().await;
    let route = phoenix_llm::RouteId::new(
        SONNET,
        phoenix_llm::AccessPlanName::parse("secondary").unwrap(),
    );
    let request = phoenix_llm::LlmRequest {
        system: vec![],
        messages: vec![],
        provider_replay: None,
        output_replay: vec![],
        tool_availability: phoenix_core::domain::tool_availability::ToolAvailability::all(vec![]),
        max_tokens: 1,
        effective_effort: phoenix_llm::EffectiveEffort::native_unknown(),
        service_tier: phoenix_llm::EffectiveServiceTier::Standard,
        telemetry: None,
        cache_key: phoenix_llm::PromptCacheKey::stable("cold-catalog-timeout"),
    };
    let raw = Arc::new(RegistryLlmClient::for_exact_named_route(registry, route));
    let (tx, _rx) = tokio::sync::mpsc::channel(1);
    assert!(raw.complete(&request).await.is_err());
    assert!(raw.complete_streaming(&request, &tx).await.is_err());
    let frozen = raw.freeze_for_request().unwrap();
    assert!(frozen.count_input(&request).await.unwrap().is_none());
    let start = phoenix_time::timer::Instant::now();
    let error = frozen.await_initial_named_listing().await.unwrap_err();
    assert_eq!(start.elapsed(), std::time::Duration::from_secs(15));
    assert_eq!(error.kind, phoenix_llm::LlmErrorKind::InvalidRequest);
    assert!(error.message.contains("Initial listing did not confirm"));
    assert_eq!(calls.load(std::sync::atomic::Ordering::Relaxed), 0);
    server.abort();
}

#[tokio::test]
async fn already_rejected_catalog_settles_accepted_turn_without_egress() {
    let manager = pending_catalog_manager("http://127.0.0.1:9").await;
    let (_, head) = provision_route(manager.db(), "withdrawn", SONNET, "secondary").await;
    accept_undispatched_named_input(
        &manager,
        &head,
        "rejected-catalog",
        "No provider may receive this",
        false,
    )
    .await;
    let secondary = phoenix_llm::AccessPlanName::parse("secondary").unwrap();
    manager
        .llm_registry
        .set_listed_models_for_test(&secondary, &[HAIKU]);
    phoenix_time::timer::timeout(std::time::Duration::from_secs(5), async {
        super::direct_turn_worker::dispatch_standalone(Arc::clone(&manager), &head)
            .await
            .unwrap();
        let handle = manager.try_get_handle(&head).await.unwrap();
        handle
            .state_rx
            .clone()
            .wait_for(|state| matches!(state.phase, ConvState::Error { .. }))
            .await
            .unwrap();
    })
    .await
    .expect("the accepted receipt should settle rather than remain in the worker queue");
    let terminal: String = sqlx::query_scalar("SELECT terminal_kind FROM durable_turns WHERE conversation_id = ?1 AND client_turn_key = 'rejected-catalog'")
        .bind(&head).fetch_one(manager.db().pool()).await.unwrap();
    assert_eq!(terminal, "Failed");
    let saved = manager.db().get_conversation(&head).await.unwrap();
    assert_eq!(saved.model.as_deref(), Some(SONNET));
    assert!(manager
        .check_named_model_pin("withdrawn", &saved)
        .await
        .is_err());
    manager.begin_process_shutdown();
    manager.drain_process_shutdown().await;
}

#[tokio::test]
async fn pinned_restart_of_materialized_request_is_visible_and_not_redispatched() {
    use phoenix_core::domain::provider_replay::{
        AnthropicPrivateBlock, AnthropicResponseIdentity, AnthropicResponseSet, ContentIndex,
        ProviderReplayUpdate,
    };

    let (registry, requests, server) = catalog_drift_fixture().await;
    let mut manager = Arc::into_inner(pending_catalog_manager("http://127.0.0.1:9").await).unwrap();
    manager.llm_registry = registry;
    let manager = Arc::new(manager);
    let (_, head) = provision_route(manager.db(), "helper", SONNET, "secondary").await;
    super::scope_liveness_tests::materialize_restart_direct_turn_on_existing_conversation(
        &manager, &head,
    )
    .await;
    let replay = AnthropicResponseSet::new(
        AnthropicResponseIdentity {
            response_id: "synthetic-response".into(),
            model: SONNET.into(),
        },
        vec![AnthropicPrivateBlock::Thinking {
            index: ContentIndex(0),
            thinking: "synthetic".into(),
            signature: "synthetic-signature".into(),
        }],
    )
    .unwrap();
    manager
        .db()
        .update_state_and_replay(
            &head,
            &ConvState::LlmRequesting { attempt: 1 },
            phoenix_time::utc_now(),
            &ProviderReplayUpdate::Anthropic(replay),
        )
        .await
        .unwrap();
    assert!(manager
        .db()
        .load_provider_replay_state(&head)
        .await
        .unwrap()
        .is_some());
    manager.settle_persisted_llm_requests().await.unwrap();
    let saved = manager.db().get_conversation(&head).await.unwrap();
    assert!(
        matches!(saved.state, ConvState::Error { error_kind: crate::db::ErrorKind::InvalidRequest, message, .. }
        if message.contains("It was not replayed"))
    );
    let (terminal, materialized): (String, bool) = sqlx::query_as(
        "SELECT terminal_kind, materialized FROM durable_turns WHERE conversation_id = ?1",
    )
    .bind(&head)
    .fetch_one(manager.db().pool())
    .await
    .unwrap();
    assert_eq!(terminal, "Failed");
    assert!(materialized);
    assert!(manager
        .db()
        .load_provider_replay_state(&head)
        .await
        .unwrap()
        .is_none());
    let secondary = phoenix_llm::AccessPlanName::parse("secondary").unwrap();
    manager
        .llm_registry
        .set_listed_models_for_test(&secondary, &[SONNET]);
    super::direct_turn_worker::dispatch_standalone(Arc::clone(&manager), &head)
        .await
        .unwrap();
    assert_eq!(requests.load(std::sync::atomic::Ordering::Relaxed), 0);
    manager.begin_process_shutdown();
    manager.drain_process_shutdown().await;
    server.abort();
}
