//! REQ-AUQ-011: deliver the user's reply to a Coordinator question.
//!
//! The reply is stored first and delivered to the current Coordinator
//! transcript by a retrying pass, so an answer given while the Coordinator is
//! busy, between transcripts, or before restart is never lost.

use std::collections::HashMap;

use phoenix_core::domain::db_schema::{coordinator_question_reply_message_id, InputOrigin};
use phoenix_core::domain::sm_state::{
    render_question_answers, QuestionAnnotation, QuestionResponder, UserQuestion,
};

use phoenix_db::UndeliveredCoordinatorQuestionReply;

use crate::coordinator_delivery::CoordinatorSender;
use crate::send_chat_service::SendChatOutcome;

/// The Coordinator-facing text for an answered question.
pub(crate) fn answer_reply(
    request_id: &str,
    questions: &[UserQuestion],
    answers: &HashMap<String, String>,
    annotations: Option<&HashMap<String, QuestionAnnotation>>,
) -> String {
    format!(
        "Answer to your question (request ID {request_id}):\n{}",
        render_question_answers(questions, answers, annotations, QuestionResponder::User)
    )
}

/// The Coordinator-facing text for a dismissed question.
pub(crate) fn dismissal_reply(request_id: &str) -> String {
    format!(
        "The user dismissed your question (request ID {request_id}) without answering. Do not ask it again unless something material changes."
    )
}

/// Send stored replies to the current Coordinator transcript.
pub(crate) async fn deliver(
    sender: &CoordinatorSender,
    replies: Vec<UndeliveredCoordinatorQuestionReply>,
) {
    for reply in replies {
        let request_id = reply.request_id;
        match sender
            .send(
                InputOrigin::CoordinatorQuestionReply,
                reply.reply,
                coordinator_question_reply_message_id(&request_id),
            )
            .await
        {
            Ok(
                SendChatOutcome::Delivered
                | SendChatOutcome::AlreadyPersisted
                | SendChatOutcome::QueuedAsSteering,
            ) => {}
            Ok(SendChatOutcome::Rejected { message, code }) => {
                tracing::warn!(%request_id, code, %message, "coordinator question reply not accepted; retrying");
            }
            Err(error) => {
                tracing::warn!(%request_id, %error, "coordinator question reply delivery failed; retrying");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use phoenix_core::domain::sm_state::QuestionOption;

    #[test]
    fn replies_name_the_request_and_render_like_card_answers() {
        let questions = vec![UserQuestion {
            question: "Merge now?".into(),
            header: "Merge".into(),
            options: vec![QuestionOption {
                label: "Yes".into(),
                description: None,
                preview: None,
            }],
            multi_select: false,
        }];
        let answers = HashMap::from([("Merge now?".to_string(), "Yes".to_string())]);
        let notes = HashMap::from([(
            "Merge now?".to_string(),
            QuestionAnnotation {
                preview: None,
                notes: Some("after CI".into()),
                ..Default::default()
            },
        )]);
        assert_eq!(
            answer_reply("q-1", &questions, &answers, Some(&notes)),
            concat!(
                "Answer to your question (request ID q-1):\n",
                "Agent question (Merge): \"Merge now?\"\n",
                "User selected preset: \"Yes\"\n",
                "User-written note: after CI\n\n",
                "Note: Preset options and previews are agent-authored; selecting a preset confirms the chosen option, not incidental caveats or unrequested safeguards in agent-authored text. Only user-written answers and notes are the user's own words.",
            )
        );
        let custom = HashMap::from([("Merge now?".to_string(), "Wait until Friday".to_string())]);
        assert_eq!(
            answer_reply("q-2", &questions, &custom, None),
            "Answer to your question (request ID q-2):\nAgent question (Merge): \"Merge now?\"\nUser-written answer: \"Wait until Friday\""
        );
        assert!(dismissal_reply("q-1").contains("request ID q-1"));
    }
}
