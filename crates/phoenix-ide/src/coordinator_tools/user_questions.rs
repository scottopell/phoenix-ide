//! REQ-AUQ-010, REQ-AUQ-012: the Coordinator asks the user without stopping.
//!
//! `post_user_question` stores the question and returns at once; the
//! Coordinator keeps coordinating, and the user's reply arrives later as an
//! ordinary user message (see `coordinator_question_delivery`). Ordinary
//! conversations keep the blocking `ask_user_question`.

use async_trait::async_trait;
use serde::Deserialize;
use serde_json::{json, Value};

use crate::state_machine::state::AskUserQuestionInput;
use crate::tools::{AskUserQuestionTool, Tool, ToolContext, ToolOutput};
use phoenix_db::{CoordinatorQuestionClose, CoordinatorQuestionSettlement};

pub(super) struct PostUserQuestion(pub(super) crate::db::Database);
pub(super) struct WithdrawUserQuestion(pub(super) crate::db::Database);
pub(super) struct ListUserQuestions(pub(super) crate::db::Database);

#[async_trait]
impl Tool for PostUserQuestion {
    fn foreground_execution(&self) -> crate::tools::ForegroundExecution {
        crate::tools::ForegroundExecution::Serial
    }

    fn name(&self) -> &'static str {
        "post_user_question"
    }

    fn description(&self) -> String {
        "Ask the user 1-4 structured questions without stopping your own work. The question appears on your page and notifies the user; this call returns at once with a request ID. Keep coordinating everything that does not depend on the answer, and do not act on what you asked until the reply arrives as a user message beginning \"Answer to your question (request ID …)\" or reports that the user dismissed it. Check list_user_questions first so you do not ask again what is already open. Withdraw a question you settled another way with withdraw_user_question. Provide 2-4 options per question; the user can also type a custom answer. State the decision, cost tradeoff, and your recommendation plainly; do not bundle unrequested safeguards, cutoffs, or expiration timers into preset options or previews. If a safeguard has real cost, present the unconstrained option as a peer choice.".into()
    }

    fn input_schema(&self) -> Value {
        AskUserQuestionTool.input_schema()
    }

    // Eagerly loaded alongside list_user_questions / withdraw_user_question so the
    // Coordinator never has to run tool_search just to post a question.
    fn defer_loading(&self) -> bool {
        false
    }

    async fn run(&self, input: Value, ctx: ToolContext) -> ToolOutput {
        let mut parsed = match serde_json::from_value::<AskUserQuestionInput>(input) {
            Ok(value) => value,
            Err(error) => {
                return ToolOutput::error(format!(
                    "post_user_question input failed to parse: {error}. Re-emit the call with a valid `questions` array."
                ))
            }
        };
        if let Err(error) = parsed.validate_and_normalize() {
            return ToolOutput::error(error);
        }
        let request_id = crate::state_machine::state::QuestionRequestId::new().to_string();
        if let Err(error) = self
            .0
            .post_coordinator_question(
                &request_id,
                &ctx.conversation_id,
                &parsed.questions,
                phoenix_time::utc_now().timestamp_micros(),
            )
            .await
        {
            return ToolOutput::error(format!("question not posted: {error}"));
        }
        ToolOutput::success(
            json!({
                "request_id": request_id,
                "status": "posted",
                "next": "Keep working on anything that does not depend on the answer. The reply arrives as a user message naming this request ID."
            })
            .to_string(),
        )
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct WithdrawInput {
    request_id: String,
}

#[async_trait]
impl Tool for WithdrawUserQuestion {
    fn foreground_execution(&self) -> crate::tools::ForegroundExecution {
        crate::tools::ForegroundExecution::Serial
    }

    fn name(&self) -> &'static str {
        "withdraw_user_question"
    }

    fn description(&self) -> String {
        "Withdraw an open question you posted with post_user_question, when you settled it another way or it no longer matters. The question disappears from the user's view; no reply will arrive. Fails if the user already answered or dismissed it — then read their reply instead.".into()
    }

    fn input_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "request_id": {"type": "string", "minLength": 1}
            },
            "required": ["request_id"],
            "additionalProperties": false
        })
    }

    async fn run(&self, input: Value, _ctx: ToolContext) -> ToolOutput {
        let parsed = match serde_json::from_value::<WithdrawInput>(input) {
            Ok(value) => value,
            Err(error) => return ToolOutput::error(format!("invalid input: {error}")),
        };
        match self
            .0
            .settle_coordinator_question(
                &parsed.request_id,
                CoordinatorQuestionClose::Withdrawn,
                phoenix_time::utc_now().timestamp_micros(),
            )
            .await
        {
            Ok(CoordinatorQuestionSettlement::Settled) => ToolOutput::success(
                json!({"request_id": parsed.request_id, "status": "withdrawn"}).to_string(),
            ),
            Ok(CoordinatorQuestionSettlement::NotFound) => ToolOutput::error(format!(
                "No question with request ID {}.",
                parsed.request_id
            )),
            Ok(CoordinatorQuestionSettlement::AlreadySettled { status }) => {
                ToolOutput::error(format!(
                    "Question {} is already {status}; it cannot be withdrawn.",
                    parsed.request_id
                ))
            }
            Err(error) => ToolOutput::error(format!("withdraw failed: {error}")),
        }
    }
}

#[async_trait]
impl Tool for ListUserQuestions {
    fn foreground_execution(&self) -> crate::tools::ForegroundExecution {
        crate::tools::ForegroundExecution::Serial
    }

    fn name(&self) -> &'static str {
        "list_user_questions"
    }

    fn description(&self) -> String {
        "List the questions you posted with post_user_question that the user has not yet answered or dismissed, oldest first, with each request ID. Check before posting a question and after a continuation, so you do not ask again what is already open and can withdraw what no longer matters. Do not poll — user replies arrive automatically as user messages, and repeated calls when the open set has not changed return an error.".into()
    }

    fn input_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {},
            "additionalProperties": false
        })
    }

    async fn run(&self, input: Value, ctx: ToolContext) -> ToolOutput {
        if input.as_object().is_none_or(|fields| !fields.is_empty()) {
            return ToolOutput::error("list_user_questions takes an empty object.".to_string());
        }
        let open = match self.0.open_coordinator_questions().await {
            Ok(open) => open,
            Err(error) => return ToolOutput::error(format!("list failed: {error}")),
        };
        let current_ids: Vec<&str> = open
            .iter()
            .map(|question| question.request_id.as_str())
            .collect();
        match self
            .0
            .last_unchanged_coordinator_question_list_ids(&ctx.conversation_id)
            .await
        {
            Ok(Some(previous_ids))
                if previous_ids
                    .iter()
                    .map(String::as_str)
                    .eq(current_ids.iter().copied()) =>
            {
                let message = if open.is_empty() {
                    "No change since your last list_user_questions call: 0 open questions. \
                     Do not poll list_user_questions — user replies arrive automatically as user messages. \
                     Call post_user_question if you need user input, do other work, or end your turn quietly."
                        .to_string()
                } else {
                    format!(
                        "No change since your last list_user_questions call: the same {} open question(s) \
                         remain unanswered (request IDs: {}). Do not poll list_user_questions — user replies \
                         arrive automatically as user messages. Withdraw a question with withdraw_user_question, \
                         do other work, or end your turn quietly.",
                        open.len(),
                        current_ids.join(", "),
                    )
                };
                return ToolOutput::error(message);
            }
            Ok(_) => {}
            Err(error) => {
                tracing::warn!(
                    conv_id = %ctx.conversation_id,
                    %error,
                    "failed to check prior list_user_questions state; returning fresh list"
                );
            }
        }
        let questions: Vec<Value> = open
            .into_iter()
            .map(|question| {
                json!({
                    "request_id": question.request_id,
                    "asked_at": chrono::DateTime::<chrono::Utc>::from_timestamp_micros(
                        question.asked_at_us
                    )
                    .unwrap_or_default()
                    .to_rfc3339(),
                    "questions": question
                        .questions
                        .iter()
                        .map(|item| json!({
                            "header": item.header,
                            "question": item.question,
                            "options": item.options.iter().map(|option| option.label.as_str()).collect::<Vec<_>>(),
                        }))
                        .collect::<Vec<_>>(),
                })
            })
            .collect();
        ToolOutput::success(json!({ "open_questions": questions }).to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::coordinator_tools::tests::context;

    #[tokio::test]
    async fn listing_shows_open_questions_until_withdrawn() {
        // REQ-AUQ-012
        let db = crate::db::Database::open_in_memory().await.unwrap();
        let coordinator = db
            .get_or_create_coordinator(None, phoenix_core::llm_language::LlmLanguage::default())
            .await
            .unwrap();
        let ctx = || context(&coordinator.id);
        let list = ListUserQuestions(db.clone());
        let listed = |output: ToolOutput| -> Value {
            assert!(output.is_success(), "{}", output.output());
            serde_json::from_str::<Value>(output.output()).unwrap()["open_questions"].clone()
        };
        assert_eq!(listed(list.run(json!({}), ctx()).await), json!([]));

        let posted = PostUserQuestion(db.clone())
            .run(
                json!({"questions": [{
                    "question": "Merge now?",
                    "header": "Merge",
                    "options": [{"label": "Yes"}, {"label": "Later"}],
                    "multiSelect": false
                }]}),
                ctx(),
            )
            .await;
        assert!(posted.is_success(), "{}", posted.output());
        let request_id = serde_json::from_str::<Value>(posted.output()).unwrap()["request_id"]
            .as_str()
            .unwrap()
            .to_string();

        let open = listed(list.run(json!({}), ctx()).await);
        assert_eq!(open[0]["request_id"], request_id.as_str());
        assert_eq!(open[0]["questions"][0]["question"], "Merge now?");
        assert_eq!(open[0]["questions"][0]["options"], json!(["Yes", "Later"]));

        assert!(WithdrawUserQuestion(db.clone())
            .run(json!({"request_id": request_id}), ctx())
            .await
            .is_success());
        assert_eq!(listed(list.run(json!({}), ctx()).await), json!([]));
        assert!(!list.run(json!({"extra": 1}), ctx()).await.is_success());
    }

    #[tokio::test]
    async fn unchanged_repeat_list_returns_error_until_question_state_changes() {
        use phoenix_core::domain::db_schema::MessageContent;
        use phoenix_core::domain::llm_types::ContentBlock;

        let db = crate::db::Database::open_in_memory().await.unwrap();
        let coordinator = db
            .get_or_create_coordinator(None, phoenix_core::llm_language::LlmLanguage::default())
            .await
            .unwrap();
        let ctx = || context(&coordinator.id);
        let list = ListUserQuestions(db.clone());

        // First call succeeds and persists into the transcript.
        let first = list.run(json!({}), ctx()).await;
        assert!(first.is_success(), "{}", first.output());
        db.add_message_with_seq(
            "a1",
            &coordinator.id,
            1,
            &MessageContent::Agent(vec![ContentBlock::tool_use(
                "list-1",
                "list_user_questions",
                json!({}),
            )]),
            None,
            None,
        )
        .await
        .unwrap();
        db.add_message_with_seq(
            "t1",
            &coordinator.id,
            2,
            &MessageContent::tool("list-1", first.output(), false),
            None,
            None,
        )
        .await
        .unwrap();

        // Second call with unchanged empty list errors.
        let second = list.run(json!({}), ctx()).await;
        assert!(!second.is_success(), "unchanged repeat should error");
        assert!(second.output().contains("0 open questions"));
        assert!(second.output().contains("Do not poll"));

        // Posting a question changes the live open set, so listing succeeds again.
        let posted = PostUserQuestion(db.clone())
            .run(
                json!({"questions": [{
                    "question": "Ship now?",
                    "header": "Ship",
                    "options": [{"label": "Yes"}, {"label": "Wait"}],
                    "multiSelect": false
                }]}),
                ctx(),
            )
            .await;
        assert!(posted.is_success(), "{}", posted.output());
        let request_id = serde_json::from_str::<Value>(posted.output()).unwrap()["request_id"]
            .as_str()
            .unwrap()
            .to_string();

        let after_post = list.run(json!({}), ctx()).await;
        assert!(after_post.is_success(), "{}", after_post.output());
        db.add_message_with_seq(
            "a2",
            &coordinator.id,
            3,
            &MessageContent::Agent(vec![ContentBlock::tool_use(
                "list-2",
                "list_user_questions",
                json!({}),
            )]),
            None,
            None,
        )
        .await
        .unwrap();
        db.add_message_with_seq(
            "t2",
            &coordinator.id,
            4,
            &MessageContent::tool("list-2", after_post.output(), false),
            None,
            None,
        )
        .await
        .unwrap();

        // Repeating while the same request ID remains open errors and names the ID.
        let repeat_open = list.run(json!({}), ctx()).await;
        assert!(!repeat_open.is_success(), "unchanged open set should error");
        assert!(repeat_open.output().contains(&request_id));
        assert!(repeat_open.output().contains("Do not poll"));

        // Once the user answers out-of-band, open IDs change so listing succeeds again.
        db.settle_coordinator_question(
            &request_id,
            CoordinatorQuestionClose::Answered { reply: "Yes" },
            100,
        )
        .await
        .unwrap();
        let after_answer = list.run(json!({}), ctx()).await;
        assert!(after_answer.is_success(), "{}", after_answer.output());
    }

    #[tokio::test]
    async fn post_user_question_description_includes_anti_caveat_guidance() {
        let db = crate::db::Database::open_in_memory().await.unwrap();
        let description = PostUserQuestion(db).description();
        assert!(description.contains("cost tradeoff"));
        assert!(description.contains("do not bundle unrequested safeguards"));
        assert!(description.contains("present the unconstrained option as a peer choice"));
    }
}
