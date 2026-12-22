//! REQ-AUQ-010, REQ-AUQ-011, REQ-AUQ-012: questions the Coordinator posts to the
//! user without stopping its own work.
//!
//! A question is open until the user answers or dismisses it, or the
//! Coordinator withdraws it. Answers and dismissals carry a reply that is
//! delivered back to the Coordinator once; withdrawals deliver nothing.

use std::collections::{HashMap, HashSet};

use phoenix_core::domain::db_schema::{InputOriginKind, MessageContent, MessageType};
use phoenix_core::domain::llm_types::ContentBlock;
use phoenix_core::domain::sm_state::UserQuestion;
use serde::Deserialize;
use sqlx::Row;

use crate::{Database, DbError, DbResult};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct OpenQuestionsSnapshot {
    open_questions: Vec<OpenQuestionId>,
}

#[derive(Deserialize)]
struct OpenQuestionId {
    request_id: String,
}

/// An open question as the user sees it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CoordinatorQuestion {
    pub request_id: String,
    /// The Coordinator's stable `ProductConversation`.
    pub coordinator_product_conversation_id: String,
    pub questions: Vec<UserQuestion>,
    pub asked_at_us: i64,
}

/// How an open question closes. Answers and dismissals carry the reply the
/// Coordinator receives; a withdrawal delivers nothing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CoordinatorQuestionClose<'a> {
    Answered { reply: &'a str },
    Dismissed { reply: &'a str },
    Withdrawn,
}

impl<'a> CoordinatorQuestionClose<'a> {
    fn status_and_reply(self) -> (&'static str, Option<&'a str>) {
        match self {
            Self::Answered { reply } => ("answered", Some(reply)),
            Self::Dismissed { reply } => ("dismissed", Some(reply)),
            Self::Withdrawn => ("withdrawn", None),
        }
    }
}

/// Result of trying to settle or withdraw a question.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CoordinatorQuestionSettlement {
    Settled,
    NotFound,
    /// Already answered, dismissed or withdrawn; carries the stored status.
    AlreadySettled {
        status: String,
    },
}

/// A reply the Coordinator has not received yet.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UndeliveredCoordinatorQuestionReply {
    pub request_id: String,
    pub reply: String,
}

fn decode_question(row: &sqlx::sqlite::SqliteRow) -> DbResult<CoordinatorQuestion> {
    let questions: String = row.try_get("questions")?;
    Ok(CoordinatorQuestion {
        request_id: row.try_get("request_id")?,
        coordinator_product_conversation_id: row.try_get("coordinator_product_conversation_id")?,
        questions: serde_json::from_str(&questions)
            .map_err(|error| DbError::Serialization(error.to_string()))?,
        asked_at_us: row.try_get("asked_at_us")?,
    })
}

impl Database {
    /// Record a question the Coordinator posted from `asking_transcript_id`,
    /// keyed on that transcript's `ProductConversation`.
    ///
    /// # Errors
    /// Returns an error if the questions cannot be encoded, the transcript is
    /// not a Coordinator transcript, or the insert fails.
    pub async fn post_coordinator_question(
        &self,
        request_id: &str,
        asking_transcript_id: &str,
        questions: &[UserQuestion],
        asked_at_us: i64,
    ) -> DbResult<()> {
        let encoded = serde_json::to_string(questions)
            .map_err(|error| DbError::Serialization(error.to_string()))?;
        let inserted = sqlx::query(
            "INSERT INTO coordinator_user_questions
                (request_id, coordinator_product_conversation_id, questions, asked_at_us)
             SELECT ?1, p.id, ?3, ?4
             FROM conversations c JOIN product_conversations p ON p.id = c.product_conversation_id
             WHERE c.id = ?2 AND p.kind = 'coordinator'",
        )
        .bind(request_id)
        .bind(asking_transcript_id)
        .bind(encoded)
        .bind(asked_at_us)
        .execute(&self.pool)
        .await?
        .rows_affected();
        if inserted == 0 {
            return Err(DbError::ConversationNotFound(
                asking_transcript_id.to_string(),
            ));
        }
        Ok(())
    }

    /// Open questions, oldest first.
    ///
    /// # Errors
    /// Returns an error if the read fails or a stored question cannot be decoded.
    pub async fn open_coordinator_questions(&self) -> DbResult<Vec<CoordinatorQuestion>> {
        let rows = sqlx::query(
            "SELECT request_id, coordinator_product_conversation_id, questions, asked_at_us
             FROM coordinator_user_questions WHERE status = 'open'
             ORDER BY asked_at_us, request_id",
        )
        .fetch_all(&self.pool)
        .await?;
        rows.iter().map(decode_question).collect()
    }

    /// One open question by request id, or why it is not open.
    ///
    /// # Errors
    /// Returns an error if the read fails or the stored question cannot be decoded.
    pub async fn open_coordinator_question(
        &self,
        request_id: &str,
    ) -> DbResult<Result<CoordinatorQuestion, CoordinatorQuestionSettlement>> {
        let row = sqlx::query(
            "SELECT request_id, coordinator_product_conversation_id, questions, asked_at_us, status
             FROM coordinator_user_questions WHERE request_id = ?1",
        )
        .bind(request_id)
        .fetch_optional(&self.pool)
        .await?;
        let Some(row) = row else {
            return Ok(Err(CoordinatorQuestionSettlement::NotFound));
        };
        let status: String = row.try_get("status")?;
        if status != "open" {
            return Ok(Err(CoordinatorQuestionSettlement::AlreadySettled {
                status,
            }));
        }
        decode_question(&row).map(Ok)
    }

    /// Close an open question. Only the first close wins.
    ///
    /// # Errors
    /// Returns an error if a database operation fails.
    pub async fn settle_coordinator_question(
        &self,
        request_id: &str,
        close: CoordinatorQuestionClose<'_>,
        now_us: i64,
    ) -> DbResult<CoordinatorQuestionSettlement> {
        let (status, reply) = close.status_and_reply();
        let updated = sqlx::query(
            "UPDATE coordinator_user_questions
             SET status = ?2, reply = ?3, settled_at_us = ?4
             WHERE request_id = ?1 AND status = 'open'",
        )
        .bind(request_id)
        .bind(status)
        .bind(reply)
        .bind(now_us)
        .execute(&self.pool)
        .await?
        .rows_affected();
        if updated > 0 {
            return Ok(CoordinatorQuestionSettlement::Settled);
        }
        Ok(self
            .open_coordinator_question(request_id)
            .await?
            .err()
            // An open question would have been updated, so the lookup says
            // why this one is not open.
            .unwrap_or(CoordinatorQuestionSettlement::NotFound))
    }

    /// Replies not yet delivered to the Coordinator, oldest first.
    ///
    /// # Errors
    /// Returns an error if the read fails.
    pub async fn undelivered_coordinator_question_replies(
        &self,
        limit: i64,
    ) -> DbResult<Vec<UndeliveredCoordinatorQuestionReply>> {
        let rows = sqlx::query(
            "SELECT request_id, reply FROM coordinator_user_questions
             WHERE status IN ('answered', 'dismissed') AND delivered_at_us IS NULL
             ORDER BY settled_at_us, request_id LIMIT ?1",
        )
        .bind(limit)
        .fetch_all(&self.pool)
        .await?;
        rows.iter()
            .map(|row| {
                Ok(UndeliveredCoordinatorQuestionReply {
                    request_id: row.try_get("request_id")?,
                    reply: row.try_get("reply")?,
                })
            })
            .collect()
    }

    /// Return the open-question request IDs from the most recent successful
    /// `list_user_questions` call in `conversation_id` if no question-mutating
    /// event (`post_user_question`, `withdraw_user_question`, or a delivered
    /// `coordinator_question_reply` message) occurred after it.
    ///
    /// Returns `Ok(None)` when no prior successful `list_user_questions` call
    /// exists in this transcript or when a subsequent event could have changed
    /// the open-question set.
    ///
    /// # Errors
    /// Returns an error if the database query fails.
    pub async fn last_unchanged_coordinator_question_list_ids(
        &self,
        conversation_id: &str,
    ) -> DbResult<Option<Vec<String>>> {
        const PAGE_SIZE: i64 = 64;
        let reply_origin = InputOriginKind::CoordinatorQuestionReply.as_str();
        let mut before_sequence: Option<i64> = None;
        let mut list_results: HashMap<String, Vec<String>> = HashMap::new();
        let mut successful_tool_ids: HashSet<String> = HashSet::new();

        loop {
            let rows = sqlx::query(
                "SELECT sequence_id, message_type, origin_kind, content
                 FROM messages
                 WHERE conversation_id = ?1
                   AND (?2 IS NULL OR sequence_id < ?2)
                   AND (message_type IN ('agent', 'tool') OR origin_kind = ?3)
                 ORDER BY sequence_id DESC
                 LIMIT ?4",
            )
            .bind(conversation_id)
            .bind(before_sequence)
            .bind(reply_origin)
            .bind(PAGE_SIZE)
            .fetch_all(&self.pool)
            .await?;

            if rows.is_empty() {
                return Ok(None);
            }

            let fetched_len = i64::try_from(rows.len()).unwrap_or(PAGE_SIZE);
            for row in rows {
                let seq: i64 = row.try_get("sequence_id")?;
                before_sequence = Some(seq);

                let origin_kind: String = row.try_get("origin_kind")?;
                if origin_kind == reply_origin {
                    return Ok(None);
                }

                let msg_type: String = row.try_get("message_type")?;
                let content_str: String = row.try_get("content")?;
                match msg_type.as_str() {
                    "tool" => {
                        let Ok(value) = serde_json::from_str::<serde_json::Value>(&content_str)
                        else {
                            continue;
                        };
                        if let Ok(MessageContent::Tool(tool_content)) =
                            MessageContent::from_stored_json(MessageType::Tool, value)
                        {
                            if !tool_content.is_error {
                                if let Ok(snapshot) = serde_json::from_str::<OpenQuestionsSnapshot>(
                                    tool_content.content(),
                                ) {
                                    let ids = snapshot
                                        .open_questions
                                        .into_iter()
                                        .map(|item| item.request_id)
                                        .collect();
                                    list_results.insert(tool_content.tool_use_id.clone(), ids);
                                }
                                successful_tool_ids.insert(tool_content.tool_use_id);
                            }
                        }
                    }
                    "agent" => {
                        let Ok(value) = serde_json::from_str::<serde_json::Value>(&content_str)
                        else {
                            continue;
                        };
                        if let Ok(MessageContent::Agent(blocks)) =
                            MessageContent::from_stored_json(MessageType::Agent, value)
                        {
                            for block in blocks.iter().rev() {
                                if let ContentBlock::ToolUse { id, name, .. } = block {
                                    match name.as_str() {
                                        "post_user_question" | "withdraw_user_question"
                                            if successful_tool_ids.contains(id) =>
                                        {
                                            return Ok(None);
                                        }
                                        "list_user_questions" => {
                                            if let Some(ids) = list_results.get(id) {
                                                return Ok(Some(ids.clone()));
                                            }
                                        }
                                        _ => {}
                                    }
                                }
                            }
                        }
                    }
                    _ => {}
                }
            }

            if fetched_len < PAGE_SIZE {
                return Ok(None);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use phoenix_core::domain::sm_state::QuestionOption;

    fn questions() -> Vec<UserQuestion> {
        vec![UserQuestion {
            question: "Merge the cleanup PR?".into(),
            header: "Merge".into(),
            options: vec![
                QuestionOption {
                    label: "Yes".into(),
                    description: None,
                    preview: None,
                },
                QuestionOption {
                    label: "Not yet".into(),
                    description: None,
                    preview: None,
                },
            ],
            multi_select: false,
        }]
    }

    async fn coordinator(db: &Database) -> String {
        db.get_or_create_coordinator(None, phoenix_core::llm_language::LlmLanguage::default())
            .await
            .unwrap()
            .id
    }

    #[tokio::test]
    async fn a_question_belongs_to_the_coordinator_product_conversation() {
        let db = Database::open_in_memory().await.unwrap();
        let ember = db
            .get_or_create_coordinator(None, phoenix_core::llm_language::LlmLanguage::default())
            .await
            .unwrap();
        let product = ember.product_conversation_id.as_str().to_string();
        let ember = ember.id;
        db.post_coordinator_question("q-1", &ember, &questions(), 10)
            .await
            .unwrap();
        assert_eq!(
            db.open_coordinator_questions().await.unwrap()[0].coordinator_product_conversation_id,
            product
        );

        let ordinary = db
            .create_conversation("ordinary", "ordinary", "/tmp", true, None, None)
            .await
            .unwrap();
        assert!(db
            .post_coordinator_question("q-2", &ordinary.id, &questions(), 20)
            .await
            .is_err());
    }

    #[tokio::test]
    async fn a_question_stays_open_until_the_first_reply_and_is_delivered_once() {
        let db = Database::open_in_memory().await.unwrap();
        let ember = coordinator(&db).await;
        db.post_coordinator_question("q-1", &ember, &questions(), 10)
            .await
            .unwrap();
        db.post_coordinator_question("q-2", &ember, &questions(), 20)
            .await
            .unwrap();
        let open = db.open_coordinator_questions().await.unwrap();
        assert_eq!(
            open.iter()
                .map(|q| q.request_id.as_str())
                .collect::<Vec<_>>(),
            ["q-1", "q-2"]
        );
        assert_eq!(open[0].questions, questions());

        assert_eq!(
            db.settle_coordinator_question(
                "q-1",
                CoordinatorQuestionClose::Answered { reply: "Yes" },
                30
            )
            .await
            .unwrap(),
            CoordinatorQuestionSettlement::Settled
        );
        assert_eq!(
            db.settle_coordinator_question(
                "q-1",
                CoordinatorQuestionClose::Dismissed { reply: "late" },
                31
            )
            .await
            .unwrap(),
            CoordinatorQuestionSettlement::AlreadySettled {
                status: "answered".into()
            }
        );
        assert_eq!(
            db.settle_coordinator_question(
                "missing",
                CoordinatorQuestionClose::Answered { reply: "Yes" },
                31
            )
            .await
            .unwrap(),
            CoordinatorQuestionSettlement::NotFound
        );
        assert!(db.open_coordinator_question("q-1").await.unwrap().is_err());
        assert!(db.open_coordinator_question("q-2").await.unwrap().is_ok());

        let undelivered = db
            .undelivered_coordinator_question_replies(16)
            .await
            .unwrap();
        assert_eq!(
            undelivered,
            [UndeliveredCoordinatorQuestionReply {
                request_id: "q-1".into(),
                reply: "Yes".into()
            }]
        );
    }

    #[tokio::test]
    async fn a_withdrawn_question_closes_without_a_reply() {
        let db = Database::open_in_memory().await.unwrap();
        let ember = coordinator(&db).await;
        db.post_coordinator_question("q-1", &ember, &questions(), 10)
            .await
            .unwrap();
        assert_eq!(
            db.settle_coordinator_question("q-1", CoordinatorQuestionClose::Withdrawn, 20)
                .await
                .unwrap(),
            CoordinatorQuestionSettlement::Settled
        );
        assert!(db.open_coordinator_questions().await.unwrap().is_empty());
        assert!(db
            .undelivered_coordinator_question_replies(16)
            .await
            .unwrap()
            .is_empty());
        assert_eq!(
            db.settle_coordinator_question(
                "q-1",
                CoordinatorQuestionClose::Answered { reply: "Yes" },
                30
            )
            .await
            .unwrap(),
            CoordinatorQuestionSettlement::AlreadySettled {
                status: "withdrawn".into()
            }
        );
    }

    fn reply(request_id: &str) -> phoenix_core::domain::sm_event::SteerEntry {
        phoenix_core::domain::sm_event::SteerEntry {
            origin: phoenix_core::domain::db_schema::InputOrigin::CoordinatorQuestionReply,
            text: "Answer".into(),
            llm_text: None,
            images: Vec::new(),
            files: Vec::new(),
            message_id: phoenix_core::domain::db_schema::coordinator_question_reply_message_id(
                request_id,
            ),
            user_agent: None,
            skill_invocation: None,
        }
    }

    #[tokio::test]
    async fn only_a_deliverable_reply_is_accepted_and_acceptance_marks_it_delivered() {
        let db = Database::open_in_memory().await.unwrap();
        let ember = coordinator(&db).await;
        let ordinary = db
            .create_conversation("ordinary", "ordinary", "/tmp", true, None, None)
            .await
            .unwrap();
        db.post_coordinator_question("q-1", &ember, &questions(), 10)
            .await
            .unwrap();
        let fingerprint = "0".repeat(64);

        assert!(
            db.append_steering_entry(&ember, &reply("q-1"), &fingerprint)
                .await
                .is_err(),
            "an open question has no reply to accept"
        );
        db.settle_coordinator_question(
            "q-1",
            CoordinatorQuestionClose::Answered { reply: "Yes" },
            20,
        )
        .await
        .unwrap();
        assert!(
            db.append_steering_entry(&ordinary.id, &reply("q-1"), &fingerprint)
                .await
                .is_err(),
            "only the question's Coordinator accepts its reply"
        );
        assert_eq!(
            db.undelivered_coordinator_question_replies(16)
                .await
                .unwrap()
                .len(),
            1
        );

        db.append_steering_entry(&ember, &reply("q-1"), &fingerprint)
            .await
            .unwrap();
        assert!(db
            .undelivered_coordinator_question_replies(16)
            .await
            .unwrap()
            .is_empty());
    }

    #[tokio::test]
    async fn a_reply_message_round_trips_its_origin() {
        let db = Database::open_in_memory().await.unwrap();
        let ember = coordinator(&db).await;
        let origin = phoenix_core::domain::db_schema::InputOrigin::CoordinatorQuestionReply;
        db.add_message_with_seq_and_origin(
            "reply-message",
            &ember,
            1,
            &crate::MessageContent::user("Answer"),
            None,
            None,
            &origin,
        )
        .await
        .unwrap();
        assert_eq!(db.get_messages(&ember).await.unwrap()[0].origin, origin);
    }

    async fn record_tool_round(
        db: &Database,
        conv_id: &str,
        seq: i64,
        call_id: &str,
        tool_name: &str,
        output: &str,
        is_error: bool,
    ) {
        db.add_message_with_seq(
            &format!("a-{seq}"),
            conv_id,
            seq,
            &MessageContent::Agent(vec![ContentBlock::tool_use(
                call_id,
                tool_name,
                serde_json::json!({}),
            )]),
            None,
            None,
        )
        .await
        .unwrap();
        db.add_message_with_seq(
            &format!("t-{seq}"),
            conv_id,
            seq + 1,
            &MessageContent::tool(call_id, output, is_error),
            None,
            None,
        )
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn last_unchanged_list_skips_errored_repeats_and_failed_posts() {
        let db = Database::open_in_memory().await.unwrap();
        let ember = coordinator(&db).await;

        assert_eq!(
            db.last_unchanged_coordinator_question_list_ids(&ember)
                .await
                .unwrap(),
            None
        );

        let list_one = serde_json::json!({"open_questions": [{"request_id": "q-1"}]}).to_string();
        record_tool_round(
            &db,
            &ember,
            1,
            "call-list-1",
            "list_user_questions",
            &list_one,
            false,
        )
        .await;
        assert_eq!(
            db.last_unchanged_coordinator_question_list_ids(&ember)
                .await
                .unwrap(),
            Some(vec!["q-1".to_string()])
        );

        // Errored repeat list and failed post do not hide or reset the prior successful snapshot.
        record_tool_round(
            &db,
            &ember,
            3,
            "call-list-2",
            "list_user_questions",
            "No change since your last list_user_questions call",
            true,
        )
        .await;
        record_tool_round(
            &db,
            &ember,
            5,
            "call-post-err",
            "post_user_question",
            "invalid input",
            true,
        )
        .await;
        assert_eq!(
            db.last_unchanged_coordinator_question_list_ids(&ember)
                .await
                .unwrap(),
            Some(vec!["q-1".to_string()])
        );
    }

    #[tokio::test]
    async fn last_unchanged_list_resets_after_mutation_or_reply() {
        let db = Database::open_in_memory().await.unwrap();
        let ember = coordinator(&db).await;

        let list_one = serde_json::json!({"open_questions": [{"request_id": "q-1"}]}).to_string();
        record_tool_round(
            &db,
            &ember,
            1,
            "call-list-1",
            "list_user_questions",
            &list_one,
            false,
        )
        .await;

        let post_ok = serde_json::json!({"request_id": "q-2", "status": "posted"}).to_string();
        record_tool_round(
            &db,
            &ember,
            3,
            "call-post-ok",
            "post_user_question",
            &post_ok,
            false,
        )
        .await;
        assert_eq!(
            db.last_unchanged_coordinator_question_list_ids(&ember)
                .await
                .unwrap(),
            None
        );

        let list_two =
            serde_json::json!({"open_questions": [{"request_id": "q-1"}, {"request_id": "q-2"}]})
                .to_string();
        record_tool_round(
            &db,
            &ember,
            5,
            "call-list-2",
            "list_user_questions",
            &list_two,
            false,
        )
        .await;
        assert_eq!(
            db.last_unchanged_coordinator_question_list_ids(&ember)
                .await
                .unwrap(),
            Some(vec!["q-1".to_string(), "q-2".to_string()])
        );

        db.add_message_with_seq_and_origin(
            "reply-q1",
            &ember,
            7,
            &MessageContent::user("Answer"),
            None,
            None,
            &phoenix_core::domain::db_schema::InputOrigin::CoordinatorQuestionReply,
        )
        .await
        .unwrap();
        assert_eq!(
            db.last_unchanged_coordinator_question_list_ids(&ember)
                .await
                .unwrap(),
            None
        );
    }
}
