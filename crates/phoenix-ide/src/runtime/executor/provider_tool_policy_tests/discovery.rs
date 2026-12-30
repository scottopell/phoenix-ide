use super::*;
use phoenix_core::domain::tool_discovery::{
    tool_search_definition, ToolDiscoveryMode, ToolDiscoveryProtocol, TOOL_SEARCH_NAME,
};

struct DiscoveryClient {
    inner: MockLlmClient,
    mode: ToolDiscoveryMode,
}

#[async_trait]
impl LlmClient for DiscoveryClient {
    fn tool_discovery_mode(&self) -> Result<ToolDiscoveryMode, LlmError> {
        Ok(self.mode)
    }
    fn freeze_for_request(self: Arc<Self>) -> Result<Arc<dyn LlmClient>, LlmError> {
        Ok(self)
    }
    async fn complete(&self, request: &LlmRequest) -> Result<LlmResponse, LlmError> {
        self.inner.complete(request).await
    }
    fn model_id(&self) -> &str {
        self.inner.model_id()
    }
}

struct SearchCatalog(DeferredMcpCatalog);

#[async_trait]
impl ToolExecutor for SearchCatalog {
    async fn execute(
        &self,
        call: crate::runtime::deny_gate::CheckedToolCall,
        ctx: ToolContext,
    ) -> Option<ToolOutput> {
        if call.name() == TOOL_SEARCH_NAME {
            let (_, input, _) = call.into_bound_parts();
            Some(phoenix_tools::Tool::run(&phoenix_tools::ToolSearch, input, ctx).await)
        } else {
            self.0.execute(call, ctx).await
        }
    }
    async fn definitions(&self) -> Vec<phoenix_llm::ToolDefinition> {
        let mut definitions = self.0.definitions().await;
        definitions.push(tool_search_definition());
        definitions
    }
}

fn queued_search(mode: ToolDiscoveryMode) -> LlmResponse {
    let public = vec![ContentBlock::tool_use(
        "search-call",
        TOOL_SEARCH_NAME,
        serde_json::json!({"query":"slack thread"}),
    )];
    let mut response =
        LlmResponse::non_streaming(public.clone(), false, phoenix_llm::Usage::default());
    if mode == ToolDiscoveryMode::OpenAiClient {
        response.provider_replay = Some(ProviderReplayUpdate::Responses(
            phoenix_core::domain::responses_replay::ResponsesResponseSet {
                response_id: "native-search-response".into(),
                model: "gpt-6.2-sol".into(),
                owner_message_id: String::new(),
                public_content: public,
                output_items: vec![
                    serde_json::json!({"type":"tool_search_call","id":"search-item","call_id":"search-call","execution":"client","status":"completed","arguments":{"query":"slack thread"}}),
                ],
            },
        ));
    }
    response
}

async fn accept_next_tool(runtime: &mut TestRuntime<DiscoveryClient, SearchCatalog>) {
    let (_, outcome) = runtime.llm_outcome_rx.try_recv().unwrap();
    Box::pin(runtime.process_outcome(EffectOutcome::Llm(outcome)))
        .await
        .unwrap();
    assert!(runtime
        .observe_tool_preparation_for_test()
        .await
        .unwrap()
        .is_none());
    let (_, outcome) =
        phoenix_time::timer::timeout(Duration::from_secs(30), runtime.tool_outcome_rx.recv())
            .await
            .unwrap()
            .unwrap();
    Box::pin(runtime.process_outcome(EffectOutcome::Tool(outcome)))
        .await
        .unwrap();
    runtime
        .llm_task_handle
        .take()
        .expect("follow-up provider request")
        .await
        .unwrap();
}

#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn local_and_native_client_search_load_then_execute_and_survive_reopen() {
    for mode in [ToolDiscoveryMode::Local, ToolDiscoveryMode::OpenAiClient] {
        let directory = tempfile::TempDir::new().unwrap();
        let path = directory.path().join("discovery.db");
        let db = Database::open_migrated_for_test(path.to_str().unwrap())
            .await
            .unwrap();
        let client = Arc::new(DiscoveryClient {
            inner: MockLlmClient::new("gpt-6.2-sol"),
            mode,
        });
        db.create_conversation(
            CONVERSATION,
            CONVERSATION,
            directory.path().to_str().unwrap(),
            true,
            None,
            Some(client.model_id()),
        )
        .await
        .unwrap();
        db.add_message(
            "discovery-user",
            CONVERSATION,
            &MessageContent::user("Find the Slack tool and read the thread"),
            None,
            None,
        )
        .await
        .unwrap();
        client.inner.queue_response(queued_search(mode));
        client.inner.queue_response(LlmResponse::non_streaming(
            vec![ContentBlock::tool_use(
                "mcp-call",
                MCP_TOOL,
                serde_json::json!({"thread":"fixture"}),
            )],
            false,
            phoenix_llm::Usage::default(),
        ));
        let tools = Arc::new(SearchCatalog(DeferredMcpCatalog::new(true)));
        let mut first = runtime(db.clone(), directory.path(), client.clone(), tools.clone());
        dispatch(&mut first).await;
        let initial = client.inner.recorded_requests().remove(0);
        assert_eq!(initial.tool_availability.discovery_mode(), mode);
        assert!(initial.tool_availability.is_callable(TOOL_SEARCH_NAME));
        assert!(!initial
            .tool_availability
            .declarations()
            .iter()
            .any(|tool| tool.name == MCP_TOOL));
        assert!(!db
            .load_tool_admission_policy(CONVERSATION)
            .await
            .unwrap()
            .is_callable(MCP_TOOL));
        assert!(db
            .load_tool_search_catalog(CONVERSATION)
            .await
            .unwrap()
            .iter()
            .any(|tool| tool.name == MCP_TOOL));
        accept_next_tool(&mut first).await;
        let next = client.inner.recorded_requests().remove(1);
        assert!(next.tool_availability.is_callable(MCP_TOOL));
        assert!(next
            .tool_availability
            .declarations()
            .iter()
            .any(|tool| tool.name == MCP_TOOL));
        let [selection] = next.tool_availability.discovery_results() else {
            panic!("one committed discovery result")
        };
        assert_eq!(selection.tool_call_id, "search-call");
        assert_eq!(selection.tools.len(), 1);
        assert_eq!(
            selection.protocol,
            if mode == ToolDiscoveryMode::Local {
                ToolDiscoveryProtocol::Function
            } else {
                ToolDiscoveryProtocol::OpenAiClient
            }
        );
        assert!(tools.0.recorded_executions().is_empty());
        accept_next_tool(&mut first).await;
        assert_eq!(tools.0.recorded_executions().len(), 1);
        let result_id = selection.result_message_id.clone();
        drop(first);
        drop(tools);
        db.pool().close().await;
        drop(db);
        let reopened = Database::open(path.to_str().unwrap()).await.unwrap();
        let mut resumed = runtime(
            reopened.clone(),
            directory.path(),
            client.clone(),
            Arc::new(SearchCatalog(DeferredMcpCatalog::new(true))),
        );
        dispatch(&mut resumed).await;
        resumed.state = ConvState::LlmRequesting { attempt: 3 };
        dispatch(&mut resumed).await;
        for request in &client.inner.recorded_requests()[3..] {
            assert!(request.tool_availability.is_callable(MCP_TOOL));
            assert!(request
                .tool_availability
                .discovery_result(&result_id, "search-call")
                .is_some());
        }
        drop(resumed);
        reopened.pool().close().await;
    }
}

#[test]
fn discovery_schema_accounting_tracks_wire_placement_and_hidden_catalog_savings() {
    let mut deferred = tool_search_definition();
    deferred.name = "mcp__large__read".into();
    deferred.defer_loading = true;
    deferred.input_schema = serde_json::json!({"description":"long schema ".repeat(5000)});
    let eager = phoenix_core::domain::tool_availability::ToolAvailability::all(vec![
        tool_search_definition(),
        deferred.clone(),
    ]);
    let local = fresh_discovery_availability(
        vec![tool_search_definition(), deferred.clone()],
        ToolDiscoveryMode::Local,
    );
    let hosted = eager
        .clone()
        .with_discovery(ToolDiscoveryMode::OpenAiHosted, vec![])
        .unwrap();
    let selected = phoenix_core::domain::tool_discovery::ToolDiscoveryResult {
        owner_message_id: "o".into(),
        tool_call_id: "c".into(),
        result_message_id: "r".into(),
        protocol: ToolDiscoveryProtocol::OpenAiClient,
        tools: vec![deferred],
    };
    let client = local
        .clone()
        .with_discovery(ToolDiscoveryMode::OpenAiClient, vec![selected])
        .unwrap();
    let baseline = estimate_fixed_request_tokens("system", &eager);
    assert!(estimate_fixed_request_tokens("system", &local) * 10 < baseline);
    assert!(estimate_fixed_request_tokens("system", &hosted) * 10 < baseline);
    assert!(estimate_fixed_request_tokens("system", &client) > baseline / 2);
}

#[test]
fn hosted_discovery_token_estimate_does_not_double_count_active_replay() {
    use phoenix_core::domain::responses_replay::{ProviderResponseSet, ResponsesResponseSet};
    use phoenix_core::domain::tool_discovery::hosted_search_call_id;

    let mut deferred = tool_search_definition();
    deferred.name = "mcp__large__read".into();
    deferred.defer_loading = true;
    deferred.input_schema = serde_json::json!({"description":"long schema ".repeat(5000)});

    let record = phoenix_core::domain::tool_discovery::ToolDiscoveryResult {
        owner_message_id: "hosted-owner".into(),
        tool_call_id: hosted_search_call_id("hosted-owner"),
        result_message_id: "hosted-owner".into(),
        protocol: ToolDiscoveryProtocol::OpenAiHosted,
        tools: vec![deferred.clone()],
    };
    let availability =
        phoenix_core::domain::tool_availability::ToolAvailability::all(vec![deferred.clone()])
            .with_discovery(ToolDiscoveryMode::OpenAiHosted, vec![record])
            .unwrap();
    let public = vec![ContentBlock::tool_use(
        "call-1",
        "mcp__large__read",
        serde_json::json!({}),
    )];
    let messages = vec![phoenix_core::domain::llm_types::LlmMessage {
        source_message_id: Some("hosted-owner".into()),
        role: phoenix_core::domain::llm_types::MessageRole::Assistant,
        content: public.clone(),
    }];
    let active_replay = vec![ProviderResponseSet::Responses(ResponsesResponseSet {
        response_id: "resp-1".into(),
        model: "gpt-6.2-sol".into(),
        owner_message_id: "hosted-owner".into(),
        public_content: public,
        output_items: vec![serde_json::json!({
            "type": "tool_search_output",
            "execution": "server",
            "call_id": null,
            "status": "completed",
            "tools": [{"type": "function", "name": deferred.name, "parameters": deferred.input_schema}]
        })],
    })];

    let settled_tokens =
        estimate_fixed_request_tokens_with_replay("system", &availability, &messages, &[]);
    let active_fixed = estimate_fixed_request_tokens_with_replay(
        "system",
        &availability,
        &messages,
        &active_replay,
    );
    let schema_tokens =
        estimate_text_tokens(&serde_json::to_string(&deferred).expect("schema serializes"));
    assert!(
        settled_tokens >= active_fixed + schema_tokens,
        "active replay owner must be excluded from fixed hosted discovery estimate"
    );
}

#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn hosted_discovery_survives_idle_clear_and_reopen() {
    let directory = tempfile::TempDir::new().unwrap();
    let path = directory.path().join("hosted_discovery.db");
    let db = Database::open_migrated_for_test(path.to_str().unwrap())
        .await
        .unwrap();
    let client = Arc::new(DiscoveryClient {
        inner: MockLlmClient::new("gpt-6.2-sol"),
        mode: ToolDiscoveryMode::OpenAiHosted,
    });
    db.create_conversation(
        CONVERSATION,
        CONVERSATION,
        directory.path().to_str().unwrap(),
        true,
        None,
        Some(client.model_id()),
    )
    .await
    .unwrap();
    db.add_message(
        "hosted-user-1",
        CONVERSATION,
        &MessageContent::user("Read the Slack thread"),
        None,
        None,
    )
    .await
    .unwrap();

    // Turn 1 Step 1: hosted server search loads MCP_TOOL and calls it.
    let public_call = vec![ContentBlock::tool_use(
        "mcp-call-1",
        MCP_TOOL,
        serde_json::json!({"thread": "fixture"}),
    )];
    let mut first_response =
        LlmResponse::non_streaming(public_call.clone(), false, phoenix_llm::Usage::default());
    first_response.provider_replay = Some(ProviderReplayUpdate::Responses(
        phoenix_core::domain::responses_replay::ResponsesResponseSet {
            response_id: "resp-hosted-turn1".into(),
            model: "gpt-6.2-sol".into(),
            owner_message_id: String::new(),
            public_content: public_call,
            output_items: vec![
                serde_json::json!({"type":"reasoning","id":"rs_1","encrypted_content":"opaque"}),
                serde_json::json!({
                    "type":"tool_search_call",
                    "execution":"server",
                    "call_id":null,
                    "arguments":{"paths":[MCP_TOOL]}
                }),
                serde_json::json!({
                    "type":"tool_search_output",
                    "execution":"server",
                    "call_id":null,
                    "status":"completed",
                    "tools":[{"type":"function","name":MCP_TOOL}]
                }),
                serde_json::json!({
                    "type":"function_call",
                    "call_id":"mcp-call-1",
                    "name":MCP_TOOL,
                    "namespace":MCP_TOOL,
                    "arguments":"{\"thread\":\"fixture\"}"
                }),
            ],
        },
    ));
    client.inner.queue_response(first_response);
    // Turn 1 Step 2: terminal text reply triggers ProviderReplayUpdate::Clear -> Idle.
    let mut final_response = LlmResponse::non_streaming(
        vec![ContentBlock::text("Read the thread.")],
        true,
        phoenix_llm::Usage::default(),
    );
    final_response.provider_replay = Some(ProviderReplayUpdate::Clear);
    client.inner.queue_response(final_response);

    let tools = Arc::new(SearchCatalog(DeferredMcpCatalog::new(true)));
    let mut first = runtime(db.clone(), directory.path(), client.clone(), tools.clone());
    dispatch(&mut first).await;
    accept_next_tool(&mut first).await;
    // Process terminal text response so Idle clears active_responses_replay_sets.
    let (_, outcome) = first.llm_outcome_rx.try_recv().unwrap();
    Box::pin(first.process_outcome(EffectOutcome::Llm(outcome)))
        .await
        .unwrap();
    assert!(db
        .load_output_replay_state(CONVERSATION)
        .await
        .unwrap()
        .is_empty());

    drop(first);
    drop(tools);
    db.pool().close().await;
    drop(db);

    // Reopen DB on Turn 2: output_replay is empty, but hosted discovery persists!
    let reopened = Database::open(path.to_str().unwrap()).await.unwrap();
    reopened
        .add_message(
            "hosted-user-2",
            CONVERSATION,
            &MessageContent::user("Read it again"),
            None,
            None,
        )
        .await
        .unwrap();
    let mut resumed = runtime(
        reopened.clone(),
        directory.path(),
        client.clone(),
        Arc::new(SearchCatalog(DeferredMcpCatalog::new(true))),
    );
    dispatch(&mut resumed).await;
    let turn2_request = client.inner.recorded_requests().pop().unwrap();
    assert!(turn2_request.output_replay.is_empty());
    let [hosted_record] = turn2_request.tool_availability.discovery_results() else {
        panic!("expected one durable OpenAiHosted discovery record after Idle and reopen")
    };
    assert_eq!(hosted_record.protocol, ToolDiscoveryProtocol::OpenAiHosted);
    assert_eq!(hosted_record.tools.len(), 1);
    assert_eq!(hosted_record.tools[0].name, MCP_TOOL);
    drop(resumed);
    reopened.pool().close().await;
}

#[tokio::test]
async fn terminal_clear_with_hosted_discovery_persists_across_idle_and_reopen() {
    let directory = tempfile::TempDir::new().unwrap();
    let path = directory.path().join("hosted_terminal_discovery.db");
    let db = Database::open_migrated_for_test(path.to_str().unwrap())
        .await
        .unwrap();
    let client = Arc::new(DiscoveryClient {
        inner: MockLlmClient::new("gpt-6.2-sol"),
        mode: ToolDiscoveryMode::OpenAiHosted,
    });
    db.create_conversation(
        CONVERSATION,
        CONVERSATION,
        directory.path().to_str().unwrap(),
        true,
        None,
        Some(client.model_id()),
    )
    .await
    .unwrap();
    db.add_message(
        "hosted-terminal-user-1",
        CONVERSATION,
        &MessageContent::user("What parameters does the Slack tool take?"),
        None,
        None,
    )
    .await
    .unwrap();

    // Terminal text-only turn that loaded MCP_TOOL via server tool_search without calling it.
    let mut terminal_response = LlmResponse::non_streaming(
        vec![ContentBlock::text("It takes a thread parameter.")],
        true,
        phoenix_llm::Usage::default(),
    );
    terminal_response.provider_replay = Some(ProviderReplayUpdate::ClearWithHostedDiscovery {
        owner_message_id: String::new(),
        tool_names: vec![MCP_TOOL.into()],
    });
    client.inner.queue_response(terminal_response);

    let tools = Arc::new(SearchCatalog(DeferredMcpCatalog::new(true)));
    let mut first = runtime(db.clone(), directory.path(), client.clone(), tools.clone());
    dispatch(&mut first).await;
    let (_, outcome) = first.llm_outcome_rx.try_recv().unwrap();
    Box::pin(first.process_outcome(EffectOutcome::Llm(outcome)))
        .await
        .unwrap();
    assert!(db
        .load_output_replay_state(CONVERSATION)
        .await
        .unwrap()
        .is_empty());

    drop(first);
    drop(tools);
    db.pool().close().await;
    drop(db);

    let reopened = Database::open(path.to_str().unwrap()).await.unwrap();
    reopened
        .add_message(
            "hosted-terminal-user-2",
            CONVERSATION,
            &MessageContent::user("Now call it."),
            None,
            None,
        )
        .await
        .unwrap();
    let mut resumed = runtime(
        reopened.clone(),
        directory.path(),
        client.clone(),
        Arc::new(SearchCatalog(DeferredMcpCatalog::new(true))),
    );
    dispatch(&mut resumed).await;
    let turn2_request = client.inner.recorded_requests().pop().unwrap();
    assert!(turn2_request.output_replay.is_empty());
    let [hosted_record] = turn2_request.tool_availability.discovery_results() else {
        panic!("expected one durable OpenAiHosted discovery record after terminal ClearWithHostedDiscovery")
    };
    assert_eq!(hosted_record.protocol, ToolDiscoveryProtocol::OpenAiHosted);
    assert_eq!(hosted_record.tools.len(), 1);
    assert_eq!(hosted_record.tools[0].name, MCP_TOOL);
    drop(resumed);
    reopened.pool().close().await;
}

#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn active_direct_turn_terminal_clear_with_hosted_discovery_persists_across_idle_and_reopen() {
    use phoenix_core::domain::sm_event::{
        DirectTurnAttemptAuthority, PreparedDirectTurnDelivery, PreparedDirectTurnPayload,
        SubmittedDirectTurnExpansionPolicy, SubmittedDirectTurnIdentity,
    };
    use phoenix_db::workflow::{AcceptAuthoritativeTurn, ClaimAuthoritativeTurnInput};
    use phoenix_workflow::{
        AcceptedDisposition, ClientTurnKey, ConversationAuthority, LeaseExpiry, PreparedTurn,
        ProcessIncarnation, Timestamp, TurnOutcome,
    };

    let directory = tempfile::TempDir::new().unwrap();
    let path = directory.path().join("hosted_direct_turn_terminal.db");
    let db = Database::open_migrated_for_test(path.to_str().unwrap())
        .await
        .unwrap();
    let client = Arc::new(DiscoveryClient {
        inner: MockLlmClient::new("gpt-6.2-sol"),
        mode: ToolDiscoveryMode::OpenAiHosted,
    });
    db.create_conversation(
        CONVERSATION,
        CONVERSATION,
        directory.path().to_str().unwrap(),
        true,
        None,
        Some(client.model_id()),
    )
    .await
    .unwrap();

    // Accept and claim an authentic direct turn for Turn 1.
    let prompt = "What parameters does the Slack tool take?";
    let payload = PreparedDirectTurnPayload::from_parts(
        SubmittedDirectTurnIdentity {
            origin: phoenix_core::domain::db_schema::InputOrigin::UserApi,
            text: prompt.into(),
            images: vec![],
            files: vec![],
            message_id: "direct-turn-user-1".into(),
            user_agent: None,
            skill_invocation: None,
            expansion_policy: SubmittedDirectTurnExpansionPolicy::ExpandReferences,
        },
        PreparedDirectTurnDelivery {
            text: prompt.into(),
            llm_text: None,
            images: vec![],
            files: vec![],
            user_agent: None,
            skill_invocation: None,
        },
    );
    let repo = db.workflow_repository();
    let now = u64::try_from(phoenix_time::utc_now().timestamp()).unwrap();
    let created = repo
        .accept_authoritative_turn(&AcceptAuthoritativeTurn {
            client_key: ClientTurnKey::new("direct-turn-hosted-key").unwrap(),
            prepared: PreparedTurn::from_exact_payload(
                &ConversationAuthority(CONVERSATION.into()),
                payload.to_exact_bytes().unwrap(),
            ),
            disposition: AcceptedDisposition::Runtime,
            accepted_at: Timestamp(now),
        })
        .await
        .established()
        .expect("acceptance durability is established")
        .unwrap();
    let TurnOutcome::Created { turn_id, .. } = created.outcome else {
        panic!("expected created turn");
    };
    let workflow_id = repo.workflow_id_for_turn(turn_id).await.unwrap().unwrap();
    let claimed = repo
        .claim_authoritative_turn(&ClaimAuthoritativeTurnInput {
            turn_id,
            workflow_id,
            process_incarnation: ProcessIncarnation(1),
            now: Timestamp(now),
            lease_until: LeaseExpiry(now + 60),
        })
        .await
        .unwrap()
        .authority
        .unwrap();

    // Terminal text-only response emitting ClearWithHostedDiscovery during the active direct turn.
    let mut terminal_response = LlmResponse::non_streaming(
        vec![ContentBlock::text("It takes a thread parameter.")],
        true,
        phoenix_llm::Usage::default(),
    );
    terminal_response.provider_replay = Some(ProviderReplayUpdate::ClearWithHostedDiscovery {
        owner_message_id: String::new(),
        tool_names: vec![MCP_TOOL.into()],
    });
    client.inner.queue_response(terminal_response);

    let tools = Arc::new(SearchCatalog(DeferredMcpCatalog::new(true)));
    let mut first = runtime(db.clone(), directory.path(), client.clone(), tools.clone());
    first.state = ConvState::Idle;
    Box::pin(first.process_event(Event::AuthoritativeUserMessage {
        payload,
        authority: DirectTurnAttemptAuthority::new(
            claimed.workflow_id.0,
            turn_id.0,
            claimed.effect_id.0,
            claimed.attempt_id.0,
            claimed.declared_workflow_version.0,
            claimed.generation.0,
            claimed.process_incarnation.0,
        ),
    }))
    .await
    .unwrap();
    assert!(first.active_direct_turn.is_some());
    first
        .llm_task_handle
        .take()
        .expect("direct turn provider request")
        .await
        .unwrap();
    let (_, outcome) = first.llm_outcome_rx.try_recv().unwrap();
    Box::pin(first.process_outcome(EffectOutcome::Llm(outcome)))
        .await
        .unwrap();
    assert!(first.active_direct_turn.is_none());
    assert!(matches!(first.state, ConvState::Idle));
    assert!(db
        .load_output_replay_state(CONVERSATION)
        .await
        .unwrap()
        .is_empty());

    drop(first);
    drop(tools);
    db.pool().close().await;
    drop(db);

    let reopened = Database::open(path.to_str().unwrap()).await.unwrap();
    reopened
        .add_message(
            "direct-turn-user-2",
            CONVERSATION,
            &MessageContent::user("Now call it."),
            None,
            None,
        )
        .await
        .unwrap();
    let mut resumed = runtime(
        reopened.clone(),
        directory.path(),
        client.clone(),
        Arc::new(SearchCatalog(DeferredMcpCatalog::new(true))),
    );
    dispatch(&mut resumed).await;
    let turn2_request = client.inner.recorded_requests().pop().unwrap();
    assert!(turn2_request.output_replay.is_empty());
    let [hosted_record] = turn2_request.tool_availability.discovery_results() else {
        panic!("expected durable OpenAiHosted discovery record after active direct-turn settlement")
    };
    assert_eq!(hosted_record.protocol, ToolDiscoveryProtocol::OpenAiHosted);
    assert_eq!(hosted_record.tools.len(), 1);
    assert_eq!(hosted_record.tools[0].name, MCP_TOOL);
    drop(resumed);
    reopened.pool().close().await;
}
