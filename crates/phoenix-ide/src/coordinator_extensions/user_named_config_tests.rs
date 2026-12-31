use super::{Fixture, PROPOSAL_OWNER};
use crate::api::handlers::{create_router, hard_delete_cascade_tests::make_test_state_with_db};
use crate::coordinator_extensions::ExtensionRuntime;
use crate::db::{Database, MessageContent};
use crate::named_coordinators::NamedCoordinators;
use crate::runtime::RuntimeManager;
use axum::body::{to_bytes, Body};
use axum::http::{header::AUTHORIZATION, Request, StatusCode};
use axum::Router;
use phoenix_core::domain::instance_identity::OwnerPassword;
use serde_json::Value;
use std::sync::Arc;
use tower::ServiceExt;

const CONFIG: &str = "coordinators.toml";
const MODEL: &str = "claude-sonnet-5-5";
const PLAN: &str = "anthropic";
const HELPER: &str = "/api/coordinators/helper";
const OTHER: &str = "/api/coordinators/other";
const SYSTEM_PROMPT: &str = "Read synthetic proposals; never write or book anything.";
const USER_PROMPT: &str = "Save a synthetic proposal when asked.";
const OTHER_PROMPT: &str = "Summarize synthetic availability.";
const MESSAGE_ID: &str = "fixture-proposal-history";
const MESSAGE_TEXT: &str = "Read the previous synthetic proposal.";

struct Startup {
    db: Database,
    extensions: Arc<ExtensionRuntime>,
    router: Router,
}

impl Startup {
    async fn start(fixture: &Fixture, db: Database) -> Self {
        let mut state = make_test_state_with_db(db.clone());
        state.password = Some(OwnerPassword::parse(PROPOSAL_OWNER.into()).unwrap());
        let named =
            NamedCoordinators::load_sources(&fixture.system, &fixture.user, &fixture.trust());
        named.provision(&db, &state.llm_registry).await.unwrap();
        let extensions =
            ExtensionRuntime::for_provisioned_coordinators(&db, fixture.snapshot(), named)
                .await
                .unwrap()
                .with_native_manager(Arc::clone(&state.mcp_manager));
        assert!(extensions.prepare_named_recovery().await);
        state.runtime = Arc::new(RuntimeManager::new_with_coordinator_extensions(
            state.db.clone(),
            state.llm_registry.clone(),
            state.message_retriever.clone(),
            state.platform.clone(),
            state.mcp_manager.clone(),
            None,
            &state.runtime_env,
            Arc::clone(&extensions),
        ));
        Self {
            db,
            extensions,
            router: create_router(state),
        }
    }

    async fn get(&self, path: &str, owner: bool, expected: StatusCode) -> Value {
        let mut request = Request::builder().uri(path);
        if owner {
            request = request.header(AUTHORIZATION, format!("Bearer {PROPOSAL_OWNER}"));
        }
        let response = self
            .router
            .clone()
            .oneshot(request.body(Body::empty()).unwrap())
            .await
            .unwrap();
        let status = response.status();
        let bytes = to_bytes(response.into_body(), 1024 * 1024).await.unwrap();
        assert_eq!(
            status,
            expected,
            "{path}: {}",
            String::from_utf8_lossy(&bytes)
        );
        if expected == StatusCode::OK {
            serde_json::from_slice(&bytes).unwrap()
        } else {
            Value::Null
        }
    }

    async fn read(&self, path: &str) -> Value {
        self.get(path, true, StatusCode::OK).await
    }

    async fn prompt(&self, path: &str) -> String {
        self.read(path).await["system_prompt"]
            .as_str()
            .unwrap()
            .into()
    }

    async fn assert_model_plan(&self, head: &str) {
        let conversation = self.db.get_conversation(head).await.unwrap();
        assert_eq!(conversation.model.as_deref(), Some(MODEL));
        let plan = self.db.get_conversation_access_plan(head).await.unwrap();
        assert_eq!(plan.as_deref(), Some(PLAN));
    }

    fn assert_policy(&self, name: &str, pin: Option<(&str, &str)>, follow: bool) {
        assert_eq!(
            self.extensions
                .named_model_pin(name)
                .map(|route| (route.model(), route.access_plan())),
            pin
        );
        assert_eq!(self.extensions.follows_user_mcp_catalog(name), follow);
    }
}

fn prompt_path(lookup: &Value) -> String {
    let head = lookup["latest_transcript_row_id"].as_str().unwrap();
    format!("/api/conversations/{head}/system-prompt")
}

fn write_user_override(fixture: &Fixture) {
    fixture.write(
        &fixture.user,
        CONFIG,
        &format!(
            r#"version = 1
[coordinators.helper]
enabled = true
instructions = {USER_PROMPT:?}
model_route = {{ model = {MODEL:?}, access_plan = {PLAN:?} }}
mcp_catalog = "follow_user"
"#
        ),
    );
}

#[tokio::test]
async fn user_named_config_overrides_and_restores_system_on_restart() {
    let fixture = Fixture::new();
    let db_path = fixture.anchor.join("named-config.db");
    let db_path = db_path.to_str().unwrap();
    fixture.write(
        &fixture.system,
        CONFIG,
        &format!(
            "version = 1\n[coordinators.helper]\nenabled = true\ninstructions = {SYSTEM_PROMPT:?}\n\
             [coordinators.other]\nenabled = true\ninstructions = {OTHER_PROMPT:?}\n"
        ),
    );

    let db = Database::open_migrated_for_test(db_path).await.unwrap();
    let system = Startup::start(&fixture, db).await;
    system.get(HELPER, false, StatusCode::UNAUTHORIZED).await;
    let helper = system.read(HELPER).await;
    let other = system.read(OTHER).await;
    assert_ne!(
        helper["product_conversation_id"],
        other["product_conversation_id"]
    );
    let head = helper["latest_transcript_row_id"].as_str().unwrap();
    let history_path = helper["history_url"].as_str().unwrap();
    let helper_prompt = prompt_path(&helper);
    let other_prompt = prompt_path(&other);
    let original_prompt = system.prompt(&helper_prompt).await;
    assert!(original_prompt.contains(SYSTEM_PROMPT));
    assert!(system.prompt(&other_prompt).await.contains(OTHER_PROMPT));
    assert_eq!(helper["writable_transcript_row_id"], head);
    system.assert_policy("helper", None, false);
    system.assert_model_plan(head).await;
    system
        .db
        .add_message(
            MESSAGE_ID,
            head,
            &MessageContent::user(MESSAGE_TEXT),
            None,
            None,
        )
        .await
        .unwrap();
    let history = system.read(history_path).await;
    let message = &history["segments"][0]["messages"][0];
    assert_eq!(message["message_id"], MESSAGE_ID);
    assert_eq!(message["content"]["text"], MESSAGE_TEXT);
    drop(system);

    write_user_override(&fixture);
    let user = Startup::start(&fixture, Database::open(db_path).await.unwrap()).await;
    assert_eq!(user.read(HELPER).await, helper);
    assert_eq!(user.read(history_path).await, history);
    let user_prompt = user.prompt(&helper_prompt).await;
    assert!(user_prompt.contains(USER_PROMPT));
    assert!(!user_prompt.contains(SYSTEM_PROMPT));
    user.assert_policy("helper", Some((MODEL, PLAN)), true);
    user.assert_model_plan(head).await;

    fixture.write(
        &fixture.user,
        CONFIG,
        "version = 1\n[coordinators.helper]\nenabled = false\n",
    );
    assert_eq!(user.prompt(&helper_prompt).await, user_prompt);
    drop(user);

    let disabled = Startup::start(&fixture, Database::open(db_path).await.unwrap()).await;
    disabled.get(HELPER, true, StatusCode::NOT_FOUND).await;
    disabled
        .get(&helper_prompt, true, StatusCode::FORBIDDEN)
        .await;
    let mut read_only = history.clone();
    read_only["writable_transcript_row_id"] = Value::Null;
    assert_eq!(disabled.read(history_path).await, read_only);
    disabled.assert_policy("helper", None, false);
    disabled.assert_model_plan(head).await;
    assert_eq!(disabled.read(OTHER).await, other);
    assert!(disabled.prompt(&other_prompt).await.contains(OTHER_PROMPT));
    disabled.assert_policy("other", None, false);
    drop(disabled);

    fixture.write(&fixture.user, CONFIG, "version = 1\n");
    let restored = Startup::start(&fixture, Database::open(db_path).await.unwrap()).await;
    assert_eq!(restored.read(HELPER).await, helper);
    assert_eq!(restored.read(history_path).await, history);
    assert_eq!(restored.prompt(&helper_prompt).await, original_prompt);
    restored.assert_policy("helper", None, false);
    restored.assert_model_plan(head).await;
    assert_eq!(restored.read(OTHER).await, other);
    assert!(restored.prompt(&other_prompt).await.contains(OTHER_PROMPT));
}
