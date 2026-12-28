//! Contract tests at Phoenix's provider boundary, not tests of a vendor's
//! schema acceptance, schema normalization, or generated tool arguments.

use std::{collections::BTreeMap, sync::Arc};

use axum::{response::IntoResponse, routing::post, Json, Router};
use phoenix_core::domain::{
    tool_availability::ToolAvailability,
    tool_discovery::{tool_search_definition, ToolDiscoveryMode},
};
use phoenix_llm::{
    all_models, render_anthropic_request_for_test, render_responses_request_for_test, AuthStyle,
    ContentBlock, CredentialSource, EffectiveEffort, EffectiveServiceTier, LlmAuth, LlmMessage,
    LlmRequest, LlmResponse, LlmService, LlmServiceImpl, MessageRole, ModelBackend, ModelSpec,
    PromptCacheKey, RejectionRecovery, RejectionTerminal, ToolDefinition, CODEX_BACKEND_URL,
};
use phoenix_tools::ToolRegistry;
use serde_json::{json, Value};

const DECIDE: &str = "decide_task_proposal";
const INSPECT: &str = "inspect_task_proposal";
const ANSWER: &str = "answer_conversation_question";
const SEARCH: &str = "search_conversations";
const RESPONSES_MODEL: &str = "gpt-6.2-sol";
const MESSAGES_MODEL: &str = "claude-sonnet-5-5";

async fn registry() -> (String, ToolRegistry) {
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
    (coordinator.id, registry)
}

fn definitions(registry: &ToolRegistry) -> Vec<ToolDefinition> {
    let definitions: Vec<_> = registry
        .definitions()
        .into_iter()
        .filter(|tool| [DECIDE, INSPECT, ANSWER].contains(&tool.name.as_str()))
        .collect();
    assert_eq!(definitions.len(), 3);
    assert!(
        !definitions
            .iter()
            .find(|tool| tool.name == DECIDE)
            .unwrap()
            .defer_loading
    );
    definitions
}

fn request(definitions: &[ToolDefinition], mode: ToolDiscoveryMode) -> LlmRequest {
    let mut tools = definitions.to_vec();
    if matches!(
        mode,
        ToolDiscoveryMode::Anthropic
            | ToolDiscoveryMode::OpenAiHosted
            | ToolDiscoveryMode::OpenAiClient
    ) {
        // Exercise the discovery declaration alongside the decision tool;
        // don't change the decision tool's actual eager registration.
        tools.push(ToolDefinition {
            name: "mcp__fixture__lookup".into(),
            description: "Deferred fixture".into(),
            input_schema: json!({"type":"object","properties":{},"additionalProperties":false}),
            defer_loading: true,
        });
    }
    if mode == ToolDiscoveryMode::OpenAiClient {
        tools.push(tool_search_definition());
    }
    LlmRequest {
        messages: vec![LlmMessage {
            role: MessageRole::User,
            source_message_id: None,
            content: vec![ContentBlock::text("Synthetic provider contract fixture")],
        }],
        system: vec![],
        tool_availability: ToolAvailability::all(tools)
            .with_discovery(mode, vec![])
            .unwrap(),
        provider_replay: None,
        output_replay: vec![],
        max_tokens: 1024,
        effective_effort: EffectiveEffort::native_unknown(),
        service_tier: EffectiveServiceTier::Standard,
        telemetry: None,
        cache_key: PromptCacheKey::ephemeral(),
    }
}

fn model(id: &str) -> ModelSpec {
    all_models().into_iter().find(|spec| spec.id == id).unwrap()
}

#[derive(Debug)]
struct FakeCredential;

#[async_trait::async_trait]
impl CredentialSource for FakeCredential {
    async fn get(&self) -> Option<String> {
        Some("loopback-fixture-only".into())
    }

    async fn invalidate(&self) -> bool {
        false
    }

    async fn on_rejected(&self, _: &str) -> RejectionRecovery {
        RejectionRecovery::Terminal(RejectionTerminal::NotRefreshable)
    }
}

#[derive(Clone)]
enum FixtureReply {
    Json(Value),
    ResponsesStream(Value),
}

async fn capture(
    spec: ModelSpec,
    request: &LlmRequest,
    reply: FixtureReply,
) -> (Value, LlmResponse) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let (path, discovery) = match spec.backend {
        ModelBackend::Anthropic => (
            "/v1/messages",
            if spec.supports_tool_search {
                ToolDiscoveryMode::Anthropic
            } else {
                ToolDiscoveryMode::Eager
            },
        ),
        ModelBackend::OpenAIResponses => ("/v1/responses", ToolDiscoveryMode::Eager),
        ModelBackend::OpenAIChatCompletions => ("/v1/chat/completions", ToolDiscoveryMode::Local),
        ModelBackend::Mock => unreachable!(),
    };
    let stream = matches!(reply, FixtureReply::ResponsesStream(_));
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let app = Router::new().route(
        path,
        post(move |Json(body): Json<Value>| {
            let tx = tx.clone();
            let reply = reply.clone();
            async move {
                tx.send(body).unwrap();
                match reply {
                    FixtureReply::Json(reply) => Json(reply).into_response(),
                    FixtureReply::ResponsesStream(reply) => {
                        let terminal = json!({"type":"response.completed", "response":reply});
                        (
                            [("content-type", "text/event-stream")],
                            format!("event: response.completed\ndata: {terminal}\n\n"),
                        )
                            .into_response()
                    }
                }
            }
        }),
    );
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let service = LlmServiceImpl::new(
        spec,
        LlmAuth::new(Arc::new(FakeCredential), AuthStyle::ApiKey),
        Some(format!("{origin}/v1/messages")),
        Some(format!("{origin}/v1/responses")),
        Some(format!("{origin}/v1/chat/completions")),
        vec![],
        BTreeMap::new(),
    );
    assert_eq!(service.tool_discovery_mode(), discovery);
    let (chunks, _received) = tokio::sync::mpsc::channel(16);
    let response = phoenix_time::timer::timeout(phoenix_time::Duration::from_secs(15), async {
        if stream {
            service.complete_streaming(request, &chunks).await
        } else {
            service.complete(request).await
        }
    })
    .await;
    server.abort();
    (
        rx.try_recv().expect("provider HTTP request"),
        response.unwrap().unwrap(),
    )
}

fn assert_decision_schema(schema: &Value) {
    assert_eq!(schema["type"], "object");
    assert_eq!(schema["additionalProperties"], false);
    for keyword in ["anyOf", "oneOf", "allOf"] {
        assert!(schema.get(keyword).is_none(), "unexpected root {keyword}");
    }
    let properties = schema["properties"].as_object().unwrap();
    assert_eq!(properties.len(), 5);
    let required = schema["required"].as_array().unwrap();
    assert_eq!(required.len(), 4);
    for name in [
        "product_conversation_id",
        "transcript_id",
        "guard",
        "decision",
    ] {
        assert!(properties.contains_key(name));
        assert!(required.contains(&json!(name)));
    }
    let branches = properties["decision"]["anyOf"].as_array().unwrap();
    assert_eq!(branches.len(), 3);
    for action in ["approve", "reject", "request_changes"] {
        let action_schema = json!({"type":"string","enum":[action]});
        let branch = branches
            .iter()
            .find(|candidate| candidate["properties"]["action"] == action_schema)
            .unwrap_or_else(|| panic!("no branch for {action}"));
        let properties = branch["properties"].as_object().unwrap();
        assert_eq!(branch["type"], "object");
        assert_eq!(branch["additionalProperties"], false);
        let required = branch["required"].as_array().unwrap();
        assert!(required.contains(&json!("action")));
        if action == "request_changes" {
            assert_eq!(properties.len(), 2);
            assert_eq!(required.len(), 2);
            assert!(required.contains(&json!("feedback")));
            assert_eq!(properties["feedback"]["type"], "string");
            assert_eq!(properties["feedback"]["pattern"], "[^ \\t-\\r]");
            assert!(properties["feedback"].get("maxLength").is_none());
            assert!(properties["feedback"]["description"]
                .as_str()
                .unwrap()
                .contains("32768 UTF-8 bytes"));
        } else {
            assert_eq!(properties.len(), 1);
            assert_eq!(required.len(), 1);
        }
    }
}

fn declaration<'a>(tools: &'a Value, name: &str, chat: bool) -> &'a Value {
    let mut entries = tools
        .as_array()
        .unwrap()
        .iter()
        .filter(|tool| (if chat { &tool["function"] } else { tool })["name"] == name);
    let entry = entries
        .next()
        .unwrap_or_else(|| panic!("missing declaration for {name}"));
    assert!(entries.next().is_none(), "duplicate declaration for {name}");
    assert!(entry.get("strict").is_none());
    if chat {
        &entry["function"]
    } else {
        entry
    }
}

fn assert_wire(tools: &Value, definitions: &[ToolDefinition], schema_key: &str, chat: bool) {
    for definition in definitions {
        let tool = declaration(tools, &definition.name, chat);
        let schema = &tool[schema_key];
        assert_eq!(
            schema, &definition.input_schema,
            "{} wire schema",
            definition.name
        );
        assert!(tool.get("strict").is_none());
        assert!(tool.get("defer_loading").is_none());
        assert_eq!(schema["properties"]["instance"]["type"], "string");
        assert!(schema["properties"]["instance"]["description"]
            .as_str()
            .unwrap()
            .contains("\"local\""));
        assert!(!schema["required"]
            .as_array()
            .unwrap()
            .contains(&json!("instance")));
        if definition.name == DECIDE {
            assert_decision_schema(schema);
        } else if definition.name == ANSWER {
            assert_eq!(schema["properties"]["notes"]["type"], "object");
            assert!(!schema["required"]
                .as_array()
                .unwrap()
                .contains(&json!("notes")));
        }
    }
}

#[tokio::test]
async fn decide_task_proposal_registered_wire_contract() {
    use ToolDiscoveryMode::{Anthropic, Eager, OpenAiClient, OpenAiHosted};

    let (_, registry) = registry().await;
    let definitions = definitions(&registry);
    let messages = model(MESSAGES_MODEL);
    assert!(messages.supports_tool_search);
    let mut messages_eager = messages.clone();
    messages_eager.supports_tool_search = false;
    let responses = model(RESPONSES_MODEL);
    let mut chat = responses.clone();
    chat.backend = ModelBackend::OpenAIChatCompletions;
    let approve = input(json!({"action":"approve"}));
    for (spec, mode, schema_key) in [
        (messages_eager, Eager, "input_schema"),
        (messages.clone(), Anthropic, "input_schema"),
        (responses.clone(), Eager, "parameters"),
        (chat, Eager, "parameters"),
    ] {
        let is_chat = spec.backend == ModelBackend::OpenAIChatCompletions;
        let reply = reply(&spec, std::slice::from_ref(&approve));
        let (wire, parsed) = capture(
            spec,
            &request(&definitions, mode),
            FixtureReply::Json(reply),
        )
        .await;
        assert_wire(&wire["tools"], &definitions, schema_key, is_chat);
        assert_eq!(parsed.tool_uses(), vec![("call-0", DECIDE, &approve)]);
        if mode == Anthropic {
            assert!(wire["tools"]
                .as_array()
                .unwrap()
                .iter()
                .any(|tool| tool["type"] == "tool_search_tool_regex_20251119"));
        }
    }

    // Official Messages route has route-gated tool changes; the loopback
    // proxy above doesn't. Check the official initial declaration as well.
    let discovery = request(&definitions, Anthropic);
    let wire = render_anthropic_request_for_test(&messages, &discovery).unwrap();
    assert_wire(&wire["tools"], &definitions, "input_schema", false);

    // Hosted discovery is allowlisted and Codex Lite uses its native route.
    // Render both with production serializers without contacting either host.
    let hosted = request(&definitions, OpenAiHosted);
    let wire = render_responses_request_for_test(&responses, &hosted, false, None).unwrap();
    assert_wire(&wire["tools"], &definitions, "parameters", false);
    assert!(wire["tools"]
        .as_array()
        .unwrap()
        .contains(&json!({"type":"tool_search","execution":"server"})));
    let codex = request(&definitions, OpenAiClient);
    let wire = render_responses_request_for_test(&responses, &codex, true, Some(CODEX_BACKEND_URL))
        .unwrap();
    assert!(wire.get("tools").is_none());
    assert_eq!(wire["input"][0]["type"], "additional_tools");
    let tools = &wire["input"][0]["tools"];
    assert_wire(tools, &definitions, "parameters", false);
    assert!(tools
        .as_array()
        .unwrap()
        .iter()
        .any(|tool| tool["type"] == "tool_search" && tool["execution"] == "client"));
}

fn search_definition(registry: &ToolRegistry) -> ToolDefinition {
    registry
        .definitions()
        .into_iter()
        .find(|tool| tool.name == SEARCH)
        .unwrap()
}

fn assert_search_wire(tools: &Value, definition: &ToolDefinition, schema_key: &str) {
    let tool = declaration(tools, SEARCH, false);
    let schema = &tool[schema_key];
    assert_eq!(schema, &definition.input_schema);
    assert_eq!(schema["type"], "object");
    assert_eq!(schema["additionalProperties"], false);
    assert_eq!(schema["required"], json!(["query"]));
    assert_eq!(schema["properties"].as_object().unwrap().len(), 2);
    assert_eq!(schema["properties"]["query"]["type"], "string");
    assert_eq!(
        schema["properties"]["exclude_current_transcript"]["type"],
        "boolean"
    );
    assert!(
        schema["properties"]["exclude_current_transcript"]["description"]
            .as_str()
            .unwrap()
            .contains("defaults to false")
    );
}

#[tokio::test]
async fn search_conversations_registered_provider_wire_contract() {
    use ToolDiscoveryMode::{Anthropic, Eager, OpenAiClient, OpenAiHosted};

    let (_, registry) = registry().await;
    let definition = search_definition(&registry);
    let definitions = [definition.clone()];
    let messages = model(MESSAGES_MODEL);
    let responses = model(RESPONSES_MODEL);
    let input = json!({"query":"providerfixture", "exclude_current_transcript":true});
    for (spec, mode, key) in [
        (messages.clone(), Anthropic, "input_schema"),
        (responses.clone(), Eager, "parameters"),
    ] {
        let response = reply_named(&spec, SEARCH, std::slice::from_ref(&input));
        let (wire, parsed) = capture(
            spec,
            &request(&definitions, mode),
            FixtureReply::Json(response),
        )
        .await;
        assert_search_wire(&wire["tools"], &definition, key);
        assert_eq!(parsed.tool_uses(), vec![("call-0", SEARCH, &input)]);
    }
    let wire =
        render_anthropic_request_for_test(&messages, &request(&definitions, Anthropic)).unwrap();
    assert_search_wire(&wire["tools"], &definition, "input_schema");
    let wire = render_responses_request_for_test(
        &responses,
        &request(&definitions, OpenAiHosted),
        false,
        None,
    )
    .unwrap();
    assert_search_wire(&wire["tools"], &definition, "parameters");
    let wire = render_responses_request_for_test(
        &responses,
        &request(&definitions, OpenAiClient),
        true,
        Some(CODEX_BACKEND_URL),
    )
    .unwrap();
    assert!(wire.get("tools").is_none());
    assert_eq!(wire["input"][0]["type"], "additional_tools");
    assert_search_wire(&wire["input"][0]["tools"], &definition, "parameters");
}

#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn search_conversations_provider_arguments_reach_registered_decoder() {
    use crate::db::MessageContent;

    let mut state = crate::api::handlers::hard_delete_cascade_tests::make_test_state().await;
    let coordinator = state
        .db
        .get_or_create_coordinator(None, phoenix_core::llm_language::LlmLanguage::default())
        .await
        .unwrap();
    for (id, message) in [
        ("wire-self", "wire-self-hit"),
        ("wire-independent", "wire-independent-hit"),
    ] {
        state
            .db
            .create_conversation(id, id, "/tmp", true, None, None)
            .await
            .unwrap();
        state
            .db
            .add_message(
                message,
                id,
                &MessageContent::user("providerfixture"),
                None,
                None,
            )
            .await
            .unwrap();
    }
    let retriever = Arc::new(state.db.fts_retriever());
    retriever.reconcile().await.unwrap();
    assert!(retriever.index_reconciled());
    state.runtime = Arc::new(
        crate::runtime::RuntimeManager::new_with_message_retriever_and_runtime_env(
            state.db.clone(),
            state.llm_registry.clone(),
            retriever,
            state.platform.clone(),
            state.mcp_manager.clone(),
            None,
            &state.runtime_env,
        ),
    );
    let registry = state
        .runtime
        .coordinator_tool_registry(&coordinator.id, None)
        .await
        .unwrap();
    let definition = search_definition(&registry);
    let tool = registry.find_tool(SEARCH).unwrap();
    let cases = [
        ("omitted", json!({"query":"providerfixture"}), Some(false)),
        (
            "false",
            json!({"query":"providerfixture", "exclude_current_transcript":false}),
            Some(false),
        ),
        (
            "true",
            json!({"query":"providerfixture", "exclude_current_transcript":true}),
            Some(true),
        ),
        (
            "null",
            json!({"query":"providerfixture", "exclude_current_transcript":null}),
            None,
        ),
        (
            "string",
            json!({"query":"providerfixture", "exclude_current_transcript":"true"}),
            None,
        ),
        (
            "number",
            json!({"query":"providerfixture", "exclude_current_transcript":1}),
            None,
        ),
        (
            "unknown field",
            json!({"query":"providerfixture", "conversation_id":"wire-independent"}),
            None,
        ),
        (
            "missing query",
            json!({"exclude_current_transcript":true}),
            None,
        ),
    ];
    let inputs: Vec<_> = cases.iter().map(|(_, input, _)| input.clone()).collect();
    for (spec, mode, schema_key) in [
        (
            model(MESSAGES_MODEL),
            ToolDiscoveryMode::Anthropic,
            "input_schema",
        ),
        (
            model(RESPONSES_MODEL),
            ToolDiscoveryMode::Eager,
            "parameters",
        ),
    ] {
        let response = reply_named(&spec, SEARCH, &inputs);
        let (wire, parsed) = capture(
            spec,
            &request(std::slice::from_ref(&definition), mode),
            FixtureReply::Json(response),
        )
        .await;
        assert_search_wire(&wire["tools"], &definition, schema_key);
        let calls = parsed.tool_uses();
        assert_eq!(calls.len(), cases.len());
        for ((label, expected, excluded), (_, name, input)) in cases.iter().zip(calls) {
            assert_eq!(name, SEARCH);
            assert_eq!(input, expected, "{label}");
            let output = tool
                .run(input.clone(), super::tests::context("wire-self"))
                .await;
            match excluded {
                Some(excluded) => {
                    assert!(output.is_success(), "{label}: {}", output.output());
                    assert!(
                        output.output().contains("wire-independent-hit"),
                        "{label}: {}",
                        output.output()
                    );
                    assert_eq!(
                        output.output().contains("wire-self-hit"),
                        !excluded,
                        "{label}: {}",
                        output.output()
                    );
                }
                None => assert!(
                    !output.is_success() && output.output().starts_with("invalid input:"),
                    "{label}: {}",
                    output.output()
                ),
            }
        }
    }
}

fn input(decision: Value) -> Value {
    let mut input = json!({
        "product_conversation_id":"fixture-product",
        "transcript_id":"fixture-transcript",
        "guard":{
            "occurrence":{"assistant_message_id":"fixture-message","tool_use_id":"fixture-call"},
            "body_sha256":"a".repeat(64),
        },
    });
    input["decision"] = decision;
    input
}

fn request_changes(feedback: Value) -> Value {
    let mut decision = json!({"action":"request_changes"});
    decision["feedback"] = feedback;
    input(decision)
}

fn reply(spec: &ModelSpec, inputs: &[Value]) -> Value {
    reply_named(spec, DECIDE, inputs)
}

fn reply_named(spec: &ModelSpec, name: &str, inputs: &[Value]) -> Value {
    let calls: Vec<_> = inputs.iter().enumerate().map(|(i, input)| {
        let id = format!("call-{i}");
        match spec.backend {
            ModelBackend::Anthropic => json!({"type":"tool_use","id":id,"name":name,"input":input}),
            ModelBackend::OpenAIResponses => json!({"type":"function_call","id":format!("item-{i}"),"call_id":id,"name":name,"arguments":input.to_string(),"status":"completed"}),
            ModelBackend::OpenAIChatCompletions => json!({"type":"function","id":id,"function":{"name":name,"arguments":input.to_string()}}),
            ModelBackend::Mock => unreachable!(),
        }
    }).collect();
    match spec.backend {
        ModelBackend::Anthropic => {
            json!({"id":"msg_fixture","model":spec.id,"stop_reason":"tool_use","content":calls,"usage":{"input_tokens":10,"output_tokens":10}})
        }
        ModelBackend::OpenAIResponses => {
            json!({"id":"resp_fixture","model":spec.id,"status":"completed","output":calls,"usage":{"input_tokens":10,"output_tokens":10}})
        }
        ModelBackend::OpenAIChatCompletions => {
            json!({"choices":[{"message":{"tool_calls":calls},"finish_reason":"tool_calls"}]})
        }
        ModelBackend::Mock => unreachable!(),
    }
}

#[tokio::test]
async fn decide_task_proposal_rc42_flat_schema_wire_comparison() {
    let (_, registry) = registry().await;
    let mut definitions = definitions(&registry);
    let decide = definitions
        .iter_mut()
        .find(|tool| tool.name == DECIDE)
        .unwrap();
    // Minimal before fixture from v0.13.2-rc.42. Keep the unchanged envelope
    // and route fields from the registry; don't load an old binary or infer
    // what a gateway did with the declaration after Phoenix sent it.
    decide.input_schema["properties"]["decision"] =
        json!({"type":"string","enum":["approve","reject","request_changes"]});
    decide.input_schema["properties"]["feedback"] = json!({"type":"string","minLength":1,"description":"Required with request_changes, forbidden otherwise"});
    let expected = decide.input_schema.clone();
    let spec = model(RESPONSES_MODEL);
    let reply = reply(&spec, &[input(json!("approve"))]);
    let (wire, _) = capture(
        spec,
        &request(&definitions, ToolDiscoveryMode::Eager),
        FixtureReply::Json(reply),
    )
    .await;
    let declaration = declaration(&wire["tools"], DECIDE, false);
    assert_eq!(declaration["parameters"], expected);
    let schema = &declaration["parameters"];
    assert!(!schema["required"]
        .as_array()
        .unwrap()
        .contains(&json!("feedback")));
    assert_eq!(schema["properties"]["feedback"]["type"], "string");
}

const PRIVATE: &str = "private-feedback-fixture";

fn argument_cases(at_limit: &str) -> Vec<(&'static str, Value, bool)> {
    let mut legacy_null = input(json!("reject"));
    legacy_null["feedback"] = Value::Null;
    let mut legacy_changes = input(json!("request_changes"));
    legacy_changes["feedback"] = json!("  keep surrounding spaces \n");
    let mut legacy_bad_approval = input(json!("approve"));
    legacy_bad_approval["feedback"] = json!(PRIVATE);
    let mut mixed = input(json!({"action":"approve"}));
    mixed["feedback"] = Value::Null;
    let mut unknown_root = input(json!({"action":"approve"}));
    unknown_root["unexpected"] = json!(true);
    let mut explicit_local = input(json!({"action":"reject"}));
    explicit_local["instance"] = json!("local");
    let mut missing_decision = input(Value::Null);
    missing_decision.as_object_mut().unwrap().remove("decision");
    vec![
        ("approve", input(json!({"action":"approve"})), true),
        ("reject on explicit local", explicit_local, true),
        (
            "feedback at 32 KiB UTF-8",
            request_changes(json!(at_limit)),
            true,
        ),
        ("legacy omitted feedback", input(json!("approve")), true),
        ("legacy null feedback", legacy_null, true),
        ("legacy request changes", legacy_changes, true),
        ("missing decision", missing_decision, false),
        (
            "missing feedback",
            input(json!({"action":"request_changes"})),
            false,
        ),
        ("null feedback", request_changes(Value::Null), false),
        ("blank feedback", request_changes(json!(" \t\n")), false),
        (
            "feedback at 32 KiB + 1 UTF-8 byte",
            request_changes(json!(format!("{at_limit}x"))),
            false,
        ),
        ("legacy approval with feedback", legacy_bad_approval, false),
        (
            "approve with feedback",
            input(json!({"action":"approve","feedback":PRIVATE})),
            false,
        ),
        (
            "reject with null feedback",
            input(json!({"action":"reject","feedback":null})),
            false,
        ),
        ("unknown action", input(json!({"action":"maybe"})), false),
        (
            "unknown decision field",
            input(json!({"action":"approve","unexpected":true})),
            false,
        ),
        ("unknown root field", unknown_root, false),
        ("mixed legacy and nested", mixed, false),
    ]
}

#[tokio::test]
async fn decide_task_proposal_provider_arguments_reach_registered_decoder() {
    let (coordinator, registry) = registry().await;
    let definitions = definitions(&registry);
    let tool = registry.find_tool(DECIDE).unwrap();
    let at_limit = "é".repeat(16_384);
    let cases = argument_cases(&at_limit);
    let inputs: Vec<_> = cases.iter().map(|(_, input, _)| input.clone()).collect();
    let spec = model(RESPONSES_MODEL);
    let reply = reply(&spec, &inputs);
    let (wire, parsed) = capture(
        spec,
        &request(&definitions, ToolDiscoveryMode::Eager),
        FixtureReply::ResponsesStream(reply),
    )
    .await;
    assert_eq!(wire["stream"], true);
    assert_wire(&wire["tools"], &definitions, "parameters", false);
    let calls = parsed.tool_uses();
    assert_eq!(calls.len(), cases.len());
    for ((label, expected, valid), (_, name, input)) in cases.iter().zip(calls) {
        assert_eq!(name, DECIDE);
        assert_eq!(
            input, expected,
            "{label}: provider argument parsing changed the input"
        );
        // Deliberately omit the trusted source-call identity: a decoded call
        // reaches that guard, but no proposal or receipt can be touched.
        let output = tool
            .run(input.clone(), super::tests::context(&coordinator))
            .await;
        assert!(!output.is_success());
        if *valid {
            assert_eq!(
                output.output(),
                "Trusted source tool-call identity unavailable",
                "{label}"
            );
        } else {
            assert!(
                output.output().starts_with("invalid input:"),
                "{label}: {}",
                output.output()
            );
            assert!(
                !output.output().contains(PRIVATE) && !output.output().contains(at_limit.as_str()),
                "{label}: feedback was echoed"
            );
        }
    }
}
