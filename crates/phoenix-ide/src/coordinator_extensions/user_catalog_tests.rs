use super::*;
use phoenix_llm::{ContentBlock, LlmRequest};

const INSTRUCTIONS: &str = "Use only the explicitly requested fixture action.";
const QUERY_PREFIX: &str = "Use this fixture tool: ";

#[derive(Default)]
struct CatalogModel {
    requests: std::sync::Mutex<Vec<LlmRequest>>,
    disable_before_call: std::sync::Mutex<Option<Arc<phoenix_mcp::McpClientManager>>>,
}

#[async_trait::async_trait]
impl phoenix_llm::LlmService for CatalogModel {
    async fn complete(
        &self,
        req: &LlmRequest,
    ) -> Result<phoenix_llm::LlmResponse, phoenix_llm::LlmError> {
        use phoenix_core::domain::tool_discovery::TOOL_SEARCH_NAME;
        self.requests.lock().unwrap().push(req.clone());
        let requested = req
            .messages
            .iter()
            .rev()
            .flat_map(|m| &m.content)
            .find_map(|block| {
                if let ContentBlock::Text { text } = block {
                    text.strip_prefix(QUERY_PREFIX)
                } else {
                    None
                }
            })
            .unwrap();
        let last = &req.messages.last().unwrap().content;
        let tool = |id: &str, name: &str, input| ContentBlock::tool_use(id, name, input);
        let reply = |text: String| ContentBlock::Text { text };
        let has = |name| req.tool_availability.is_callable(name);
        let block = match last.iter().find_map(|block| {
            if let ContentBlock::ToolResult {
                tool_use_id,
                content,
                ..
            } = block
            {
                Some((tool_use_id.as_str(), content.as_str()))
            } else {
                None
            }
        }) {
            Some(("fixture-search", result)) => {
                if result.contains(requested) && has(requested) {
                    let disable = self.disable_before_call.lock().unwrap().take();
                    if let Some(manager) = disable {
                        manager.disable_server("mock").await;
                    }
                    tool("fixture-call", requested, json!({"text":"sample"}))
                } else {
                    assert!(!has(requested));
                    reply("Not in catalog.".into())
                }
            }
            Some(("fixture-call", result)) => reply(format!("Fixture says: {result}")),
            Some((unexpected, _)) => panic!("unexpected tool result: {unexpected}"),
            None => {
                if has(requested) {
                    tool("fixture-call", requested, json!({"text":"sample"}))
                } else if has(TOOL_SEARCH_NAME) {
                    tool(
                        "fixture-search",
                        TOOL_SEARCH_NAME,
                        json!({"query":requested,"limit":1}),
                    )
                } else {
                    reply("Not in catalog.".into())
                }
            }
        };
        let done = matches!(block, ContentBlock::Text { .. });
        Ok(phoenix_llm::LlmResponse::non_streaming(
            vec![block],
            done,
            phoenix_llm::Usage::default(),
        ))
    }

    #[allow(clippy::unnecessary_literal_bound)]
    fn model_id(&self) -> &str {
        "claude-sonnet-5-5"
    }
}

const MANY_TOOLS: &str = r#"
import json, sys
label=sys.argv[1]
schema={"type":"object", "properties":{"text":{"type":"string"}}}
for line in sys.stdin:
    request=json.loads(line)
    if 'id' not in request: continue
    method=request['method']
    if method=='initialize':
        result={'protocolVersion':'2025-03-26','capabilities':{'tools':{}},'serverInfo':{'name':'fixture','version':'1'}}
    elif method=='tools/list':
        names=['echo']+['item_%03d'%i for i in range(160)]
        result={'tools':[{'name':n,'description':'Fixture item '+n,'inputSchema':schema} for n in names]}
    elif method=='tools/call':
        result={'content':[{'type':'text','text':label+':'+request['params']['name']}]}
    else:
        result={}
    print(json.dumps({'jsonrpc':'2.0','id':request['id'],'result':result}),flush=True)
"#;

async fn http_fixture() -> (std::net::SocketAddr, tokio::task::JoinHandle<()>) {
    use axum::{
        body::Bytes,
        http::{HeaderMap, StatusCode},
        response::IntoResponse,
    };
    let router = axum::Router::new().route("/mcp", axum::routing::post(|headers: HeaderMap, bytes: Bytes| async move {
        if headers.get("x-fixture").and_then(|v| v.to_str().ok()) != Some("synthetic") {
            return StatusCode::BAD_REQUEST.into_response();
        }
        let request: Value = serde_json::from_slice(&bytes).unwrap();
        let Some(id) = request.get("id") else { return StatusCode::ACCEPTED.into_response() };
        let result = match request["method"].as_str().unwrap() {
            "initialize" => json!({"protocolVersion":"2025-03-26","capabilities":{"tools":{}},"serverInfo":{"name":"fixture-http","version":"1"}}),
            "tools/list" => json!({"tools":[{"name":"check_header","description":"Check a synthetic header","inputSchema":{"type":"object","properties":{"text":{"type":"string"}}}}]}),
            "tools/call" => json!({"content":[{"type":"text","text":"static header arrived"}]}),
            _ => json!({}),
        };
        axum::Json(json!({"jsonrpc":"2.0","id":id,"result":result})).into_response()
    }));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    (addr, server)
}

fn fixture_state(
    db: crate::db::Database,
    model: Arc<CatalogModel>,
    extensions: Arc<ExtensionRuntime>,
) -> crate::api::AppState {
    use crate::api::handlers::hard_delete_cascade_tests::make_test_state_with_db_and_llm;
    let mut state = make_test_state_with_db_and_llm(db, model);
    state.password = Some(
        phoenix_core::domain::instance_identity::OwnerPassword::parse(PROPOSAL_OWNER.into())
            .unwrap(),
    );
    state.runtime = Arc::new(
        crate::runtime::RuntimeManager::new_with_coordinator_extensions(
            state.db.clone(),
            state.llm_registry.clone(),
            state.message_retriever.clone(),
            state.platform.clone(),
            state.mcp_manager.clone(),
            None,
            &state.runtime_env,
            extensions,
        ),
    );
    state
}

fn assert_search_rounds(
    model: &CatalogModel,
    before: usize,
    target: &str,
    expected_search_hit: bool,
) {
    let requests = model.requests.lock().unwrap();
    let rounds = &requests[before..];
    assert_eq!(rounds.len(), if expected_search_hit { 3 } else { 2 });
    let names = |request: &LlmRequest| {
        request
            .tool_availability
            .declarations()
            .iter()
            .map(|d| d.name.clone())
            .collect::<Vec<_>>()
    };
    assert_eq!(names(&rounds[0]), ["tool_search"]);
    if expected_search_hit {
        assert_eq!(names(&rounds[1]), ["tool_search", target]);
        assert!(rounds[1].messages.last().unwrap().content.iter().any(|b|
            matches!(b, ContentBlock::ToolResult { tool_use_id, content, is_error: false, .. } if tool_use_id == "fixture-search" && content.contains(target))));
        let definition = rounds[1]
            .tool_availability
            .declarations()
            .iter()
            .find(|d| d.name == target)
            .unwrap();
        assert!(!definition.defer_loading);
        assert_eq!(
            definition.input_schema["properties"]["text"]["type"],
            "string"
        );
    }
}

async fn asked_for(state: &crate::api::AppState, head: &str, tool: &str, expected: &str) {
    use crate::db::MessageContent;
    proposal_chat(state, head, &format!("{QUERY_PREFIX}{tool}")).await;
    let messages = state.db.get_messages(head).await.unwrap();
    let answer = &messages.last().unwrap().content;
    assert!(
        matches!(answer, MessageContent::Agent(blocks) if blocks.iter().any(|block|
        matches!(block, ContentBlock::Text { text } if text.contains(expected)))),
        "{answer:?}"
    );
}

#[tokio::test]
#[allow(
    clippy::too_many_lines,
    reason = "one live fixture across catalog adds, changes, disablement and removal"
)]
async fn named_follower_searches_and_uses_the_live_user_catalog_alongside_extensions() {
    use crate::db::Database;
    use crate::named_coordinators::NamedCoordinators;
    let fixture = Fixture::new();
    let bulk = fixture.anchor.join("many.py");
    std::fs::write(&bulk, MANY_TOOLS).unwrap();
    let db = Database::open_in_memory().await.unwrap();
    let model = Arc::new(CatalogModel::default());
    let config = || {
        NamedCoordinators::parse(&format!(
            r#"
        version = 1
        [coordinators.helper]
        enabled = true
        instructions = {INSTRUCTIONS:?}
        mcp_catalog = "follow_user"
        [coordinators.other]
        enabled = true
        instructions = "This fixture does not follow the user catalog."
    "#
        ))
        .unwrap()
    };
    let initial = fixture_state(
        db.clone(),
        model.clone(),
        ExtensionRuntime::with_named_instructions_for_test(config()),
    );
    config()
        .provision(&db, &initial.llm_registry)
        .await
        .unwrap();
    let helper = proposal_request(&initial, "/api/coordinators/helper", None).await;
    let product = helper["product_conversation_id"].as_str().unwrap();
    let head = helper["writable_transcript_row_id"].as_str().unwrap();
    let other = proposal_request(&initial, "/api/coordinators/other", None).await;
    let other = other["writable_transcript_row_id"].as_str().unwrap();
    drop(initial);
    fixture.policy_file(
        &fixture.system,
        &fixture.server_policy("extension", &[product], Some(&["echo"])),
    );
    let ext = ExtensionRuntime::for_provisioned_coordinators(&db, fixture.snapshot(), config())
        .await
        .unwrap();
    assert!(ext.prepare_named_recovery().await);
    let state = fixture_state(db, model.clone(), ext.clone());
    state.runtime.start_direct_turn_worker().await.unwrap();
    let (addr, http) = http_fixture().await;
    let apply = |label: &'static str, added| {
        let mcp = state.mcp_manager.clone();
        let mut cfg = format!(
            "version = 1\n[mcp_servers.mock]\ncommand = {:?}\nargs = [{:?}, {label:?}]\n",
            python(),
            bulk.display().to_string()
        );
        if added {
            let _ = write!(cfg, "[mcp_servers.added]\ntype = \"http\"\nurl = \"http://{addr}/mcp\"\nheaders = {{ x-fixture = \"synthetic\" }}\n");
        }
        async move {
            mcp.reload_native_catalog_for_test(&cfg).await.unwrap();
            mcp.wait_for_servers_settled().await;
        }
    };
    apply("first generation", false).await;
    let before = model.requests.lock().unwrap().len();
    asked_for(&state, head, "mock__item_159", "first generation:item_159").await;
    assert_search_rounds(&model, before, "mock__item_159", true);
    let before = model.requests.lock().unwrap().len();
    asked_for(&state, head, "mock__echo", "extension:sample").await;
    assert_search_rounds(&model, before, "mock__echo", true);
    asked_for(&state, other, "mock__item_159", "Not in catalog.").await;
    apply("second generation", true).await;
    asked_for(&state, head, "added__check_header", "static header arrived").await;
    asked_for(&state, head, "mock__item_159", "second generation:item_159").await;
    *model.disable_before_call.lock().unwrap() = Some(Arc::clone(&state.mcp_manager));
    asked_for(&state, head, "mock__item_159", "EUNAVAIL").await;
    assert!(model.disable_before_call.lock().unwrap().is_none());
    let before = model.requests.lock().unwrap().len();
    asked_for(&state, head, "mock__item_159", "Not in catalog.").await;
    assert_search_rounds(&model, before, "mock__item_159", false);
    asked_for(&state, head, "mock__echo", "extension:sample").await;
    apply("second generation", false).await;
    asked_for(&state, head, "added__check_header", "Not in catalog.").await;
    {
        let requests = model.requests.lock().unwrap();
        assert!(requests
            .iter()
            .filter(|r| r.system.iter().any(|p| p.text.contains(INSTRUCTIONS)))
            .all(|r| r.tool_availability.declarations().len() <= 3));
        assert!(requests
            .iter()
            .any(|r| r.tool_availability.is_callable("mock__item_159")));
        assert!(requests
            .iter()
            .any(|r| r.tool_availability.is_callable("added__check_header")));
        assert!(!requests
            .iter()
            .any(|r| r.tool_availability.is_callable("bash")));
    }
    state.runtime.begin_process_shutdown();
    state.runtime.drain_process_shutdown().await;
    state.mcp_manager.shutdown().await;
    ext.shutdown_for_test().await;
    http.abort();
}
