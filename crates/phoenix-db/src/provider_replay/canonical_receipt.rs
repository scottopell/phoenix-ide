use chrono::{DateTime, Utc};
use phoenix_core::domain::{provider_replay::ProviderReplayUpdate, sm_state::ConvState};
use serde::Serialize;
use sha2::{Digest, Sha256};
use sqlx::{Row, Sqlite, Transaction};

use crate::{DbError, DbResult};

#[derive(Debug, PartialEq)]
pub(crate) struct CanonicalReceipt {
    checkpoint_hash: Vec<u8>,
    state_updated_at_us: i64,
    replay_kind: &'static str,
    replay_hash: Option<Vec<u8>>,
}

fn command_hash(domain: &[u8], value: &impl Serialize) -> DbResult<Vec<u8>> {
    let mut value =
        serde_json::to_value(value).map_err(|error| DbError::Serialization(error.to_string()))?;
    value.sort_all_objects();
    let bytes =
        serde_json::to_vec(&value).map_err(|error| DbError::Serialization(error.to_string()))?;
    let mut hash = Sha256::new();
    hash.update(domain);
    hash.update(bytes);
    Ok(hash.finalize().to_vec())
}

impl CanonicalReceipt {
    pub(crate) fn new(
        state: &ConvState,
        timestamp: DateTime<Utc>,
        replay: Option<&ProviderReplayUpdate>,
    ) -> DbResult<Self> {
        let state_updated_at_us = timestamp
            .timestamp()
            .checked_mul(1_000_000)
            .and_then(|seconds| seconds.checked_add(i64::from(timestamp.timestamp_subsec_micros())))
            .filter(|micros| *micros >= 0)
            .ok_or_else(|| {
                DbError::Serialization(
                    "selected checkpoint timestamp outside microsecond range".into(),
                )
            })?;
        let (replay_kind, replay_hash) = match replay {
            None => ("none", None),
            Some(ProviderReplayUpdate::Clear) => ("clear", None),
            Some(ProviderReplayUpdate::ClearWithHostedDiscovery { .. }) => {
                return Err(DbError::Serialization(
                    "terminal hosted-discovery clear is not valid for a tool round".into(),
                ));
            }
            Some(ProviderReplayUpdate::Anthropic(set)) => (
                "anthropic",
                Some(command_hash(b"canonical-tool-round/anthropic/v1\0", set)?),
            ),
            Some(ProviderReplayUpdate::Responses(set)) => (
                "responses",
                Some(command_hash(b"canonical-tool-round/responses/v1\0", set)?),
            ),
            Some(ProviderReplayUpdate::ChatCompletions(set)) => (
                "chat_completions",
                Some(command_hash(
                    b"canonical-tool-round/chat-completions/v1\0",
                    set,
                )?),
            ),
        };
        Ok(Self {
            checkpoint_hash: command_hash(
                b"canonical-tool-round/selected-checkpoint/v1\0",
                &(state, timestamp.to_rfc3339()),
            )?,
            state_updated_at_us,
            replay_kind,
            replay_hash,
        })
    }

    pub(crate) fn bind_self_goal_evidence(
        &mut self,
        input: crate::conversation_goals::round::ToolRoundWrite<'_>,
        results: &[phoenix_core::domain::db_schema::Message],
    ) -> DbResult<()> {
        if let crate::conversation_goals::round::ToolRoundWrite::Pending {
            execution,
            results: intents,
        } = input
        {
            if intents.iter().any(|result| {
                matches!(
                    result,
                    phoenix_core::domain::conversation_goal::ToolRoundResult::PendingSelfGoal { .. }
                )
            }) {
                self.bind_evidence(&(execution, intents, results))?;
            }
        }
        Ok(())
    }

    fn bind_evidence(&mut self, evidence: &impl Serialize) -> DbResult<()> {
        self.checkpoint_hash = command_hash(
            b"canonical-tool-round/selected-evidence/v1\0",
            &(&self.checkpoint_hash, evidence),
        )?;
        Ok(())
    }

    pub(crate) async fn verify(
        &self,
        tx: &mut Transaction<'_, Sqlite>,
        conversation_id: &str,
        assistant_id: &str,
    ) -> DbResult<()> {
        let row = sqlx::query(
            "SELECT selected_checkpoint_sha256,selected_state_updated_at_us,replay_kind,replay_payload_sha256
             FROM canonical_tool_round_receipts WHERE conversation_id=? AND assistant_message_id=?",
        )
        .bind(conversation_id).bind(assistant_id).fetch_optional(&mut **tx).await?;
        let Some(row) = row else {
            return Err(DbError::Serialization(
                "retained round has no canonical checkpoint receipt".into(),
            ));
        };
        if row.try_get::<Vec<u8>, _>("selected_checkpoint_sha256")? != self.checkpoint_hash
            || row.try_get::<i64, _>("selected_state_updated_at_us")? != self.state_updated_at_us
            || row.try_get::<String, _>("replay_kind")? != self.replay_kind
            || row.try_get::<Option<Vec<u8>>, _>("replay_payload_sha256")? != self.replay_hash
        {
            return Err(DbError::Serialization(
                "canonical checkpoint command differs".into(),
            ));
        }
        Ok(())
    }

    pub(crate) async fn insert(
        &self,
        tx: &mut Transaction<'_, Sqlite>,
        conversation_id: &str,
        assistant_id: &str,
    ) -> DbResult<()> {
        sqlx::query(
            "INSERT INTO canonical_tool_round_receipts
             (conversation_id,assistant_message_id,selected_checkpoint_sha256,selected_state_updated_at_us,
              replay_kind,replay_payload_sha256) VALUES (?,?,?,?,?,?)",
        )
        .bind(conversation_id)
        .bind(assistant_id)
        .bind(&self.checkpoint_hash)
        .bind(self.state_updated_at_us)
        .bind(self.replay_kind)
        .bind(&self.replay_hash)
        .execute(&mut **tx)
        .await?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn checkpoint_identity_preserves_nanoseconds_with_integer_microseconds() {
        let state = ConvState::LlmRequesting { attempt: 1 };
        let timestamp = DateTime::from_timestamp(1_700_000_000, 123_456_001).unwrap();
        let other = timestamp + chrono::Duration::nanoseconds(1);
        let first = CanonicalReceipt::new(&state, timestamp, None).unwrap();
        let second = CanonicalReceipt::new(&state, other, None).unwrap();
        assert_eq!(first.state_updated_at_us, 1_700_000_000_123_456);
        assert_eq!(first.state_updated_at_us, second.state_updated_at_us);
        assert_ne!(first.checkpoint_hash, second.checkpoint_hash);
        assert_eq!(
            first,
            CanonicalReceipt::new(&state, timestamp, None).unwrap()
        );
        assert_ne!(
            first.checkpoint_hash,
            command_hash(b"canonical-tool-round/state/v1\0", &state).unwrap()
        );
        assert_ne!(
            first,
            CanonicalReceipt::new(&ConvState::LlmRequesting { attempt: 2 }, timestamp, None)
                .unwrap()
        );
        assert!(CanonicalReceipt::new(
            &state,
            DateTime::from_timestamp(-1, 999_999_999).unwrap(),
            None
        )
        .is_err());
        assert!(CanonicalReceipt::new(&state, DateTime::<Utc>::MAX_UTC, None).is_ok());
    }

    #[test]
    fn responses_receipt_hashes_whole_payload_and_canonicalizes_nested_objects() {
        use phoenix_core::domain::responses_replay::ResponsesResponseSet;
        let state = ConvState::LlmRequesting { attempt: 1 };
        let timestamp = phoenix_time::utc_now();
        let mut left = ResponsesResponseSet {
            response_id: "response".into(),
            model: "model".into(),
            owner_message_id: "assistant".into(),
            public_content: vec![],
            output_items: vec![serde_json::from_str(
                r#"{"type":"reasoning","opaque":{"b":2,"a":[1,null]}}"#,
            )
            .unwrap()],
        };
        let mut right = left.clone();
        right.output_items =
            vec![
                serde_json::from_str(r#"{"opaque":{"a":[1,null],"b":2},"type":"reasoning"}"#)
                    .unwrap(),
            ];
        let first = CanonicalReceipt::new(
            &state,
            timestamp,
            Some(&ProviderReplayUpdate::Responses(left.clone())),
        )
        .unwrap();
        assert_eq!(
            first,
            CanonicalReceipt::new(
                &state,
                timestamp,
                Some(&ProviderReplayUpdate::Responses(right.clone()))
            )
            .unwrap()
        );
        right.output_items[0]["opaque"]["a"] = serde_json::json!([null, 1]);
        assert_ne!(
            first,
            CanonicalReceipt::new(
                &state,
                timestamp,
                Some(&ProviderReplayUpdate::Responses(right))
            )
            .unwrap()
        );
        left.owner_message_id = "other-assistant".into();
        assert_ne!(
            first,
            CanonicalReceipt::new(
                &state,
                timestamp,
                Some(&ProviderReplayUpdate::Responses(left))
            )
            .unwrap()
        );
    }

    #[test]
    fn command_hash_sorts_nested_object_keys_but_preserves_array_order() {
        let left: serde_json::Value =
            serde_json::from_str(r#"{"b":{"d":1,"c":2},"a":[1,2]}"#).unwrap();
        let right: serde_json::Value =
            serde_json::from_str(r#"{"a":[1,2],"b":{"c":2,"d":1}}"#).unwrap();
        assert_eq!(
            command_hash(b"test", &left).unwrap(),
            command_hash(b"test", &right).unwrap()
        );
        assert_ne!(
            command_hash(b"test", &left).unwrap(),
            command_hash(b"other", &right).unwrap()
        );
        assert_ne!(
            command_hash(b"test", &vec![1, 2]).unwrap(),
            command_hash(b"test", &vec![2, 1]).unwrap()
        );
    }

    #[test]
    fn chat_receipt_binds_exact_signature_and_public_witness() {
        use phoenix_core::domain::{
            llm_types::ContentBlock,
            responses_replay::{ChatResponseSet, ChatToolSignature},
        };
        let state = ConvState::LlmRequesting { attempt: 1 };
        let timestamp = phoenix_time::utc_now();
        let mut set = ChatResponseSet {
            response_id: "response".into(),
            model: "google/gemini-4-neon".into(),
            owner_message_id: "assistant".into(),
            public_content: vec![ContentBlock::ToolUse {
                id: "call".into(),
                name: "report_number".into(),
                input: serde_json::json!({"number":7}),
            }],
            tool_signatures: vec![ChatToolSignature {
                tool_call_id: "call".into(),
                signature: "opaque".into(),
            }],
        };
        let first = CanonicalReceipt::new(
            &state,
            timestamp,
            Some(&ProviderReplayUpdate::ChatCompletions(set.clone())),
        )
        .unwrap();
        assert_eq!(first.replay_kind, "chat_completions");
        set.tool_signatures[0].signature = "changed".into();
        let changed = CanonicalReceipt::new(
            &state,
            timestamp,
            Some(&ProviderReplayUpdate::ChatCompletions(set)),
        )
        .unwrap();
        assert_ne!(first, changed);
    }
}
