use std::{
    sync::{Arc, Mutex},
    time::Duration,
};

use phoenix_core::domain::{
    db_schema::InputOrigin,
    reminder::{ReminderText, ReminderTimestampUs, ReminderTimezone},
    sm_state::ConvState,
};
use phoenix_db::ember_liveness::{
    LivenessBlocker, LivenessObservation, LivenessSuppression, INPUT_PREFIX,
};
use phoenix_llm::{ContentBlock, LlmError, LlmRequest, LlmResponse, LlmService, Usage};
use serde_json::json;

use super::{Decision, Discovery, RECONCILIATION_INPUT};
use crate::{
    api::handlers::hard_delete_cascade_tests::make_test_state_with_llm,
    runtime::RuntimeManager,
    send_chat_service::{
        MessageExpansionPolicy, SendChatApplicationService, SendChatOutcome, SendChatRequest,
    },
};

const MODEL: &str = "claude-sonnet-5-5";
const QUIESCENCE_TOOL: &str = "set_ember_quiescence";
const QUIESCENCE_CALL: &str = "declare-waiting";

#[derive(Default)]
struct ScriptedLlm {
    requests: Mutex<Vec<LlmRequest>>,
    declare_waiting: bool,
}

#[async_trait::async_trait]
impl LlmService for ScriptedLlm {
    async fn complete(&self, request: &LlmRequest) -> Result<LlmResponse, LlmError> {
        let mut requests = self.requests.lock().unwrap();
        let declare_waiting = self.declare_waiting && requests.is_empty();
        requests.push(request.clone());
        let content = if declare_waiting {
            ContentBlock::tool_use(
                QUIESCENCE_CALL,
                QUIESCENCE_TOOL,
                json!({"disposition": "wait"}),
            )
        } else {
            ContentBlock::text("Checked the current work.")
        };
        Ok(LlmResponse::non_streaming(
            vec![content],
            !declare_waiting,
            Usage::default(),
        ))
    }

    fn model_id(&self) -> &'static str {
        MODEL
    }
}

struct Fixture {
    runtime: Arc<RuntimeManager>,
    llm: Arc<ScriptedLlm>,
    transcript: String,
    discovery: Discovery,
}

impl Fixture {
    async fn new(declare_waiting: bool) -> Self {
        let llm = Arc::new(ScriptedLlm {
            declare_waiting,
            ..ScriptedLlm::default()
        });
        let state = make_test_state_with_llm(llm.clone()).await;
        let ember = state
            .db
            .get_or_create_coordinator(
                Some(MODEL),
                phoenix_core::llm_language::LlmLanguage::default(),
            )
            .await
            .unwrap();
        Self {
            runtime: state.runtime,
            llm,
            transcript: ember.id,
            discovery: Discovery::default(),
        }
    }

    async fn send(&self, client_key: &str) {
        let service =
            SendChatApplicationService::new(self.runtime.db().clone(), self.runtime.clone());
        let outcome = service
            .send(SendChatRequest {
                conversation_id: self.transcript.clone(),
                origin: InputOrigin::UserApi,
                text: "Check the next milestone.".into(),
                message_id: client_key.into(),
                images: Vec::new(),
                files: Vec::new(),
                user_agent: None,
                expansion_policy: MessageExpansionPolicy::LiteralText,
            })
            .await
            .unwrap();
        assert_eq!(outcome, SendChatOutcome::Delivered);
    }

    async fn dispatch(&self) {
        self.runtime
            .dispatch_standalone_turn(&self.transcript)
            .await
            .unwrap();
    }

    async fn finish(&self, client_key: &str) -> String {
        let mut states = self
            .runtime
            .get_or_create(&self.transcript)
            .await
            .unwrap()
            .state_rx;
        self.dispatch().await;
        // The standalone dispatcher sends into the real worker/executor path. Wait for both
        // the live Idle projection and the exact durable turn's settlement, not initial Idle.
        phoenix_time::timer::timeout(Duration::from_secs(30), async {
            loop {
                let idle = states.borrow_and_update().phase == ConvState::Idle;
                let (canonical_id, terminal): (Option<String>, Option<String>) = sqlx::query_as(
                    "SELECT canonical_message_id, terminal_kind FROM durable_turns
                     WHERE conversation_id = ?1 AND client_turn_key = ?2",
                )
                .bind(&self.transcript)
                .bind(client_key)
                .fetch_one(self.runtime.db().pool())
                .await
                .expect("direct turn was durably admitted");
                if let Some(terminal) = terminal {
                    assert_eq!(terminal, "Completed", "settlement for {client_key}");
                    if idle {
                        return canonical_id.expect("completed turn has a canonical message");
                    }
                }
                states
                    .changed()
                    .await
                    .expect("runtime is live through settlement");
            }
        })
        .await
        .unwrap_or_else(|_| panic!("direct turn {client_key} did not settle"))
    }

    async fn discover(&self) {
        self.discovery.discover_at(&self.runtime, due_at()).await;
    }

    async fn reconciliation_turns(&self) -> Vec<(String, String, Option<String>)> {
        sqlx::query_as(
            "SELECT client_turn_key, origin_kind, terminal_kind FROM durable_turns
             WHERE conversation_id = ?1 AND client_turn_key LIKE ?2",
        )
        .bind(&self.transcript)
        .bind(format!("{INPUT_PREFIX}%"))
        .fetch_all(self.runtime.db().pool())
        .await
        .unwrap()
    }
}

fn due_at() -> ReminderTimestampUs {
    ReminderTimestampUs::parse(20).unwrap()
}

#[tokio::test]
async fn due_reminder_precedes_the_single_system_reconciliation_provider_entry() {
    let fixture = Fixture::new(false).await;
    fixture.send("genuine-input").await;
    fixture.finish("genuine-input").await;
    assert_eq!(fixture.llm.requests.lock().unwrap().len(), 1);

    let db = fixture.runtime.db();
    let reminder = db
        .create_reminder(&phoenix_db::CreateReminderInput {
            source_transcript_id: fixture.transcript.clone(),
            source_message_id: "reminder-fixture-message".into(),
            source_tool_use_id: "reminder-fixture-call".into(),
            request_fingerprint: "a".repeat(64),
            text: ReminderText::parse("Check the build.").unwrap(),
            due_at_us: due_at(),
            timezone: ReminderTimezone::parse("America/New_York").unwrap(),
            now_us: ReminderTimestampUs::parse(10).unwrap(),
        })
        .await
        .unwrap();
    fixture.discover().await;
    assert_eq!(
        *fixture.discovery.last_decision.lock().unwrap(),
        Some(Decision::Deferred(LivenessBlocker::DueReminder))
    );
    assert!(fixture.reconciliation_turns().await.is_empty());

    crate::reminder_delivery::deliver_pass(&fixture.runtime, due_at()).await;
    let reminder_input = fixture.finish(&reminder.input_message_id()).await;
    let LivenessObservation::Eligible(candidate) = fixture
        .runtime
        .db()
        .observe_ember_liveness(due_at(), false)
        .await
        .unwrap()
    else {
        panic!("settled reminder should have earned one allowance")
    };
    let safety_key = candidate.input_id();
    assert_ne!(safety_key, reminder.input_message_id());
    fixture.discover().await;
    fixture.discover().await;
    let safety_message = fixture.finish(&safety_key).await;

    fixture.discover().await;
    fixture.dispatch().await;
    assert_eq!(
        fixture.reconciliation_turns().await,
        [(
            safety_key,
            "system_generated".to_owned(),
            Some("Completed".to_owned())
        )],
        "duplicate discovery or system settlement must not accept another check"
    );
    assert_eq!(
        db.get_message_by_id(&safety_message).await.unwrap().origin,
        InputOrigin::SystemGenerated
    );

    let requests = fixture.llm.requests.lock().unwrap();
    assert_eq!(
        requests.len(),
        3,
        "ordinary input, reminder, one system check"
    );
    assert!(requests[1]
        .messages
        .iter()
        .any(|message| { message.source_message_id.as_deref() == Some(reminder_input.as_str()) }));
    let safety_entries: Vec<_> = requests
        .iter()
        .enumerate()
        .flat_map(|(entry, request)| request.messages.iter().map(move |message| (entry, message)))
        .filter(|(_, message)| {
            message.source_message_id.as_deref() == Some(safety_message.as_str())
        })
        .collect();
    let [(2, message)] = safety_entries.as_slice() else {
        panic!("expected the system message only on provider entry 3: {safety_entries:?}");
    };
    assert_eq!(
        message.content,
        [ContentBlock::text(format!(
            "[System-generated input]\n{RECONCILIATION_INPUT}"
        ))]
    );
}

#[tokio::test]
async fn actual_quiescence_tool_suppresses_reconciliation_but_not_new_user_input() {
    let fixture = Fixture::new(true).await;
    fixture.send("wait-input").await;
    fixture.finish("wait-input").await;
    {
        let requests = fixture.llm.requests.lock().unwrap();
        assert_eq!(requests.len(), 2, "tool call and completed follow-up");
        assert!(requests[0].tool_availability.is_callable(QUIESCENCE_TOOL));
        let tool_results: Vec<_> = requests[1]
            .messages
            .iter()
            .flat_map(|message| &message.content)
            .filter(|block| matches!(block, ContentBlock::ToolResult { .. }))
            .collect();
        assert!(
            tool_results.iter().any(|block| {
                matches!(block, ContentBlock::ToolResult { tool_use_id, content, is_error: false, .. }
                if tool_use_id == QUIESCENCE_CALL && content.contains("Intentional quiescence recorded"))
            }),
            "provider tool results: {tool_results:?}"
        );
    }

    fixture.discover().await;
    fixture.dispatch().await;
    assert!(fixture.reconciliation_turns().await.is_empty());
    assert_eq!(fixture.llm.requests.lock().unwrap().len(), 2);
    assert_eq!(
        *fixture.discovery.last_decision.lock().unwrap(),
        Some(Decision::Suppressed(LivenessSuppression::Waiting))
    );

    fixture.send("new-input").await;
    fixture.finish("new-input").await;
    assert_eq!(fixture.llm.requests.lock().unwrap().len(), 3);
    let LivenessObservation::Eligible(candidate) = fixture
        .runtime
        .db()
        .observe_ember_liveness(due_at(), false)
        .await
        .expect("read allowance")
    else {
        panic!("new user input earns a new allowance")
    };
    assert!(candidate.input_id().starts_with(INPUT_PREFIX));
}
