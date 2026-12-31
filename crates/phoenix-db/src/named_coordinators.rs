//! Durable Coordinator identities. Only Ember owns the singleton marker and home.

use std::collections::HashMap;

use phoenix_core::domain::product_conversation::ProductConversationId;
use phoenix_core::llm_language::LlmLanguage;
use sqlx::{Executor, Row, Sqlite, SqliteConnection, Transaction};

use crate::{conv_state_kind, ConvState, Conversation, Database, DbError, DbResult};

pub const EMBER_COORDINATOR_NAME: &str = "ember";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CoordinatorIdentity {
    Ember,
    Named { name: String },
}

/// Identifiers are exact lowercase ASCII names, starting with a letter.
#[must_use]
pub fn is_valid_coordinator_name(name: &str) -> bool {
    let mut bytes = name.bytes();
    name.len() <= 64
        && bytes.next().is_some_and(|first| first.is_ascii_lowercase())
        && bytes.all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NamedCoordinatorSteeringReplay {
    Pending { request_fingerprint: String },
    Persisted { request_fingerprint: String },
    NoLongerPending { request_fingerprint: String },
    AcceptedOnDifferentTranscript,
}

impl Database {
    /// Resolve a Coordinator product's immutable identity, including inactive names.
    ///
    /// # Errors
    /// Returns an error for missing bindings or database failure. Never infers Ember.
    pub async fn coordinator_identity(
        &self,
        product_conversation_id: &ProductConversationId,
    ) -> DbResult<CoordinatorIdentity> {
        Self::coordinator_identity_on(&self.pool, product_conversation_id).await
    }

    pub(crate) async fn coordinator_identity_on<'e>(
        executor: impl Executor<'e, Database = Sqlite>,
        product_conversation_id: &ProductConversationId,
    ) -> DbResult<CoordinatorIdentity> {
        let name: String = sqlx::query_scalar(
            "SELECT name FROM coordinator_identities WHERE product_conversation_id = ?1",
        )
        .bind(product_conversation_id.as_str())
        .fetch_optional(executor)
        .await?
        .ok_or_else(|| {
            DbError::Serialization("Coordinator product has no identity binding".into())
        })?;
        Ok(if name == EMBER_COORDINATOR_NAME {
            CoordinatorIdentity::Ember
        } else {
            CoordinatorIdentity::Named { name }
        })
    }

    /// Read a name's binding without creating or enabling anything.
    ///
    /// # Errors
    /// Returns an error on database failure or malformed persisted identity.
    pub async fn coordinator_product_id_by_name(
        &self,
        name: &str,
    ) -> DbResult<Option<ProductConversationId>> {
        Self::coordinator_product_id_by_name_on(&self.pool, name).await
    }

    async fn coordinator_product_id_by_name_on<'e>(
        executor: impl Executor<'e, Database = Sqlite>,
        name: &str,
    ) -> DbResult<Option<ProductConversationId>> {
        let product_id: Option<String> = sqlx::query_scalar(
            "SELECT product_conversation_id FROM coordinator_identities WHERE name = ?1",
        )
        .bind(name)
        .fetch_optional(executor)
        .await?;
        product_id
            .map(|id| {
                ProductConversationId::parse(id).map_err(|e| DbError::Serialization(e.to_string()))
            })
            .transpose()
    }

    pub(crate) async fn insert_coordinator_identity_tx(
        tx: &mut Transaction<'_, Sqlite>,
        name: &str,
        product_conversation_id: &ProductConversationId,
    ) -> DbResult<()> {
        sqlx::query(
            "INSERT INTO coordinator_identities (name, product_conversation_id) VALUES (?1, ?2)",
        )
        .bind(name)
        .bind(product_conversation_id.as_str())
        .execute(&mut **tx)
        .await?;
        Ok(())
    }

    /// Create one named Coordinator, or return the exact existing binding without
    /// modifying its transcript or pinned access plan.
    ///
    /// # Errors
    /// Refuses invalid or reserved names, missing model/plan, or database failure.
    pub async fn provision_named_coordinator(
        &self,
        name: &str,
        model: &str,
        language: LlmLanguage,
        access_plan: &str,
    ) -> DbResult<ProductConversationId> {
        if !is_valid_coordinator_name(name) || name == EMBER_COORDINATOR_NAME {
            return Err(DbError::Serialization(
                "invalid or reserved named Coordinator name".into(),
            ));
        }
        if model.trim().is_empty() || access_plan.trim().is_empty() {
            return Err(DbError::Serialization(
                "named Coordinator needs a model and access plan".into(),
            ));
        }
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        if let Some(product_id) = Self::coordinator_product_id_by_name_on(&mut *tx, name).await? {
            tx.commit().await?;
            return Ok(product_id);
        }
        let product_id = ProductConversationId::new();
        crate::list_write::query(
            "INSERT INTO product_conversations (id, kind, ordinary_lifecycle, auto_continue_on_context_exhaustion)
             VALUES (?1, 'coordinator', NULL, 1)",
        )
        .bind(product_id.as_str())
        .execute(&mut *tx)
        .await?;
        Self::insert_coordinator_identity_tx(&mut tx, name, &product_id).await?;
        let id = uuid::Uuid::new_v4().to_string();
        let slug = format!("coordinator-{name}-{id}");
        let now = phoenix_time::utc_now().to_rfc3339();
        let idle = serde_json::to_string(&ConvState::Idle)
            .map_err(|error| DbError::Serialization(error.to_string()))?;
        crate::list_write::query(
            "INSERT INTO conversations (id, product_conversation_id, slug, title, user_initiated,
                 state, state_kind, state_updated_at, created_at, updated_at, archived,
                 transcript_generation, model, llm_language, cm_kind, runtime_role, access_plan)
             VALUES (?1, ?2, ?3, ?4, 0, ?5, ?6, ?7, ?7, ?7, 0, 1, ?8, ?9, 'explore', 'coordinator', ?10)",
        )
        .bind(id)
        .bind(product_id.as_str())
        .bind(slug)
        .bind(name)
        .bind(idle)
        .bind(conv_state_kind(&ConvState::Idle))
        .bind(now)
        .bind(model)
        .bind(language.as_str())
        .bind(access_plan)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(product_id)
    }

    /// Check exact named transcript identity and leaf, independent of opening readiness.
    ///
    /// # Errors
    /// Returns an error if the database cannot check the transcript.
    pub async fn is_current_named_coordinator_transcript(
        &self,
        product_conversation_id: &ProductConversationId,
        transcript_id: &str,
    ) -> DbResult<bool> {
        Ok(named_coordinator_admission_on(&self.pool, transcript_id)
            .await?
            .is_some_and(|(id, name, current)| {
                id == product_conversation_id.as_str() && name.is_some() && current
            }))
    }

    /// Read a named head's saved predecessors in root-to-leaf order. Head admission
    /// and lineage share a snapshot; this does not read the head's messages,
    /// opening or pending steering. Returns `None` for an invalid head or chain.
    ///
    /// # Errors
    /// Returns an error if the database cannot read the lineage.
    pub async fn named_coordinator_predecessors(
        &self,
        product_id: &ProductConversationId,
        head: &str,
    ) -> DbResult<Option<Vec<Conversation>>> {
        let mut tx = self.pool.begin().await?;
        if !named_coordinator_admission_on(&mut *tx, head)
            .await?
            .is_some_and(|(id, name, current)| {
                id == product_id.as_str() && name.is_some() && current
            })
        {
            return Ok(None);
        }
        let members: Vec<(String, Option<String>)> = sqlx::query_as(
            "SELECT id, continued_in_conv_id FROM conversations
             WHERE product_conversation_id = ?1 AND runtime_role = 'coordinator'
                AND parent_conversation_id IS NULL AND id <> ?2",
        )
        .bind(product_id.as_str())
        .bind(head)
        .fetch_all(&mut *tx)
        .await?;
        let mut by_successor = HashMap::with_capacity(members.len());
        for (id, successor) in members {
            let Some(successor) = successor else {
                return Ok(None);
            };
            if by_successor.insert(successor, id).is_some() {
                return Ok(None);
            }
        }
        let mut ids = vec![head.to_owned()];
        while let Some(id) = ids
            .last()
            .and_then(|successor| by_successor.remove(successor))
        {
            ids.push(id);
        }
        if !by_successor.is_empty() {
            return Ok(None);
        }
        let mut predecessors = Vec::with_capacity(ids.len() - 1);
        for id in ids.into_iter().skip(1).rev() {
            predecessors.push(Self::get_conversation_on(&mut *tx, &id).await?);
        }
        tx.commit().await?;
        Ok(Some(predecessors))
    }

    /// Look up a named steering send at its original address, even when the
    /// queue entry and its materialization moved to a successor.
    ///
    /// # Errors
    /// Returns an error if the database cannot read the receipt.
    pub async fn named_coordinator_steering_replay(
        &self,
        transcript_id: &str,
        message_id: &str,
    ) -> DbResult<Option<NamedCoordinatorSteeringReplay>> {
        let row = sqlx::query(
            "SELECT r.named_accepted_transcript_id, r.request_fingerprint,
                    EXISTS(SELECT 1 FROM steering_messages q WHERE q.message_id = r.message_id
                           AND q.conversation_id = r.conversation_id) AS pending,
                    EXISTS(SELECT 1 FROM messages m WHERE m.message_id = r.message_id
                           AND m.conversation_id = r.conversation_id) AS persisted
             FROM steering_acceptance_receipts r
             WHERE r.message_id = ?1 AND r.named_accepted_transcript_id IS NOT NULL",
        )
        .bind(message_id)
        .fetch_optional(&self.pool)
        .await?;
        row.map(|row| {
            if row.try_get::<&str, _>("named_accepted_transcript_id")? != transcript_id {
                return Ok(NamedCoordinatorSteeringReplay::AcceptedOnDifferentTranscript);
            }
            let request_fingerprint = row.try_get("request_fingerprint")?;
            if row.try_get("pending")? {
                Ok(NamedCoordinatorSteeringReplay::Pending {
                    request_fingerprint,
                })
            } else if row.try_get("persisted")? {
                Ok(NamedCoordinatorSteeringReplay::Persisted {
                    request_fingerprint,
                })
            } else {
                Ok(NamedCoordinatorSteeringReplay::NoLongerPending {
                    request_fingerprint,
                })
            }
        })
        .transpose()
    }

    /// Resolve a submitted ID through the exact named transcript's materialized receipt.
    ///
    /// # Errors
    /// Returns storage errors without treating them as an absent receipt.
    pub async fn named_direct_canonical_message_id(
        &self,
        transcript: &str,
        message_id: &str,
    ) -> DbResult<Option<String>> {
        Ok(sqlx::query_scalar(
            "SELECT turn.canonical_message_id FROM durable_turns turn
             JOIN conversations c ON c.id = turn.conversation_id
             JOIN coordinator_identities identity ON identity.product_conversation_id = c.product_conversation_id
             WHERE c.id = ?1 AND turn.client_turn_key = ?2 AND identity.name <> 'ember'
               AND turn.canonical_message_id IS NOT NULL",
        ).bind(transcript).bind(message_id).fetch_optional(&self.pool).await?)
    }

    /// Check whether a durable named direct receipt belongs to another transcript.
    ///
    /// # Errors
    /// Returns storage errors without treating them as an absent receipt.
    pub async fn named_direct_message_admitted_elsewhere(
        &self,
        transcript: &str,
        message_id: &str,
    ) -> DbResult<bool> {
        named_direct_message_used_on(&self.pool, message_id, Some(transcript)).await
    }
}

async fn named_coordinator_admission_on<'e>(
    executor: impl Executor<'e, Database = Sqlite>,
    transcript_id: &str,
) -> DbResult<Option<(String, Option<String>, bool)>> {
    Ok(sqlx::query_as(
        "SELECT c.product_conversation_id, identity.name,
                c.runtime_role = 'coordinator' AND c.parent_conversation_id IS NULL
                AND c.continued_in_conv_id IS NULL AND c.coordinator_head = 0
                AND c.work_scope_id IS NULL AND c.archived = 0
         FROM conversations c
         JOIN product_conversations product ON product.id = c.product_conversation_id
         LEFT JOIN coordinator_identities identity ON identity.product_conversation_id = product.id
         WHERE c.id = ?1 AND product.kind = 'coordinator' AND identity.name IS NOT 'ember'",
    )
    .bind(transcript_id)
    .fetch_optional(executor)
    .await?)
}

async fn named_direct_message_used_on<'e>(
    executor: impl Executor<'e, Database = Sqlite>,
    message_id: &str,
    except_transcript: Option<&str>,
) -> DbResult<bool> {
    Ok(sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM coordinator_identities identity
           JOIN conversations member ON member.product_conversation_id = identity.product_conversation_id
           JOIN durable_turns turn ON turn.conversation_id = member.id AND turn.client_turn_key = ?1
           WHERE identity.name <> 'ember' AND member.id IS NOT ?2)",
    ).bind(message_id).bind(except_transcript).fetch_one(executor).await?)
}

pub(crate) async fn require_named_owner_chat_id_tx(
    connection: &mut SqliteConnection,
    message_id: &str,
) -> DbResult<()> {
    require_unused_named_chat_id_tx(connection, message_id, None).await?;
    if message_id.contains(':') {
        return Err(DbError::NamedCoordinatorInputRejected);
    }
    Ok(())
}

/// Run under the same write transaction as admission, after checking exact replay.
pub(crate) async fn require_unused_named_chat_id_tx(
    connection: &mut SqliteConnection,
    message_id: &str,
    own_reserved_opening: Option<&str>,
) -> DbResult<()> {
    require_unreserved_named_opening_id_tx(connection, message_id, own_reserved_opening).await?;
    if named_direct_message_used_on(&mut *connection, message_id, None).await? {
        return Err(DbError::MessageConflict(message_id.into()));
    }
    let used: bool = sqlx::query_scalar(
        "SELECT EXISTS (
           SELECT 1 FROM steering_acceptance_receipts WHERE message_id = ?1
           UNION ALL
           SELECT 1 FROM messages WHERE message_id = ?1
           UNION ALL
           SELECT 1 FROM steering_messages WHERE message_id = ?1
         )",
    )
    .bind(message_id)
    .fetch_one(connection)
    .await?;
    if used {
        return Err(DbError::MessageConflict(message_id.into()));
    }
    Ok(())
}

pub(crate) async fn require_unreserved_named_opening_id_tx(
    connection: &mut SqliteConnection,
    message_id: &str,
    own_reserved_opening: Option<&str>,
) -> DbResult<()> {
    let canonical = message_id.split_once(':');
    let reserved: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM continuation_dispatch_intents intent
           JOIN conversations member ON member.id = intent.successor_conversation_id
           JOIN coordinator_identities identity ON member.product_conversation_id = identity.product_conversation_id
           WHERE (intent.message_id = ?1 OR (intent.successor_conversation_id = ?2 AND intent.message_id = ?3))
             AND identity.name <> 'ember' AND intent.successor_conversation_id IS NOT ?4)",
    )
    .bind(message_id)
    .bind(canonical.map(|(transcript, _)| transcript))
    .bind(canonical.map(|(_, submitted)| submitted))
    .bind(own_reserved_opening)
    .fetch_one(connection)
    .await?;
    if reserved {
        return Err(DbError::MessageConflict(message_id.into()));
    }
    Ok(())
}

pub(crate) async fn require_unqualified_steering_id_tx(
    connection: &mut SqliteConnection,
    message_id: &str,
) -> DbResult<()> {
    if let Some((transcript, _)) = message_id.split_once(':') {
        if named_coordinator_admission_on(connection, transcript)
            .await?
            .is_some()
        {
            return Err(DbError::MessageConflict(message_id.into()));
        }
    }
    Ok(())
}

/// Check the current named head inside the admission transaction.
/// Returns whether the transcript is a named Coordinator.
pub(crate) async fn fence_named_coordinator_admission_tx(
    connection: &mut SqliteConnection,
    transcript_id: &str,
) -> DbResult<bool> {
    match named_coordinator_admission_on(connection, transcript_id).await? {
        None => Ok(false),
        Some((_, None, _)) => Err(DbError::Serialization(
            "Coordinator product has no identity binding".into(),
        )),
        Some((_, Some(_), true)) => Ok(true),
        Some((_, Some(_), false)) => Err(DbError::NamedCoordinatorStaleHead),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ContinueOutcome, InputOrigin, NewContinuationDispatchIntent};
    use phoenix_core::domain::sm_event::SteerEntry;
    use phoenix_workflow::ClientTurnKey;

    async fn head(db: &Database, product_id: &ProductConversationId) -> String {
        sqlx::query_scalar(
            "SELECT id FROM conversations WHERE product_conversation_id = ?1
             AND runtime_role = 'coordinator' AND parent_conversation_id IS NULL AND continued_in_conv_id IS NULL",
        )
        .bind(product_id.as_str())
        .fetch_one(db.pool())
        .await
        .unwrap()
    }

    async fn exhaust(db: &Database, transcript_id: &str) {
        db.update_conversation_state(
            transcript_id,
            &ConvState::ContextExhausted {
                summary: "synthetic handoff".into(),
            },
        )
        .await
        .unwrap();
    }

    fn steer(message_id: &str) -> SteerEntry {
        SteerEntry {
            text: "synthetic proposal".into(),
            origin: InputOrigin::UserApi,
            llm_text: None,
            images: vec![],
            files: vec![],
            message_id: message_id.into(),
            user_agent: None,
            skill_invocation: None,
        }
    }

    #[tokio::test]
    async fn named_steering_refuses_a_uuid_already_persisted_by_ember() {
        let db = Database::open_in_memory().await.unwrap();
        let ember = db
            .get_or_create_coordinator(None, LlmLanguage::default())
            .await
            .unwrap();
        let product = db
            .provision_named_coordinator("helper", "mock", LlmLanguage::default(), "mock")
            .await
            .unwrap();
        let head = head(&db, &product).await;
        db.add_message(
            "existing-message",
            &ember.id,
            &crate::MessageContent::user("Synthetic input"),
            None,
            None,
        )
        .await
        .unwrap();
        assert!(matches!(
            db.append_steering_entry(&head, &steer("existing-message"), "fixture")
                .await,
            Err(DbError::MessageConflict(_))
        ));
        let qualified = crate::workflow::qualify_direct_message_id(&ember.id, "another-input");
        assert!(matches!(
            db.append_steering_entry(&head, &steer(&qualified), "fixture")
                .await,
            Err(DbError::NamedCoordinatorInputRejected)
        ));
        assert!(db.get_steering_queue(&head).await.unwrap().is_empty());
    }

    #[tokio::test]
    #[allow(clippy::too_many_lines)]
    async fn named_coordinator_provisioning_and_continuation_are_isolated_across_handles_and_restart(
    ) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("named.db");
        let path = path.to_str().unwrap();
        let db = Database::open_migrated_for_test(path).await.unwrap();
        let second = Database::open(path).await.unwrap();
        let lang = LlmLanguage::default();
        let (left, right) = tokio::join!(
            db.provision_named_coordinator("helper", "mock-model", lang, "mock"),
            second.provision_named_coordinator("helper", "mock-model", lang, "mock"),
        );
        let helper = left.unwrap();
        assert_eq!(helper, right.unwrap());
        let solo = second
            .provision_named_coordinator("solo", "mock-model", lang, "mock")
            .await
            .unwrap();
        assert_ne!(helper, solo);
        assert_eq!(db.coordinator_conversation_id().await.unwrap(), None);
        assert_eq!(
            db.coordinator_product_id_by_name("ember").await.unwrap(),
            None
        );
        assert_eq!(
            db.coordinator_product_id_by_name("Helper").await.unwrap(),
            None
        );
        assert!(db
            .provision_named_coordinator("ember", "mock-model", lang, "mock")
            .await
            .is_err());
        let member_count: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM conversations WHERE product_conversation_id = ?1",
        )
        .bind(helper.as_str())
        .fetch_one(db.pool())
        .await
        .unwrap();
        assert_eq!(member_count, 1);
        let helper_root = head(&db, &helper).await;
        let solo_root = head(&db, &solo).await;
        let ember = db.get_or_create_coordinator(None, lang).await.unwrap();
        let home = db
            .initialize_coordinator_work_scope("/owned/coordinator")
            .await
            .unwrap();
        let helper_row = db.get_conversation(&helper_root).await.unwrap();
        assert_eq!(helper_row.model.as_deref(), Some("mock-model"));
        assert_eq!(helper_row.llm_language, lang);
        assert_eq!(helper_row.attached_work_scope_id, None);
        assert_eq!(
            db.get_conversation_access_plan(&helper_root)
                .await
                .unwrap()
                .as_deref(),
            Some("mock")
        );
        assert_eq!(
            db.get_conversation(&ember.id)
                .await
                .unwrap()
                .attached_work_scope_id,
            Some(home.work_scope_id)
        );
        for query in [
            "UPDATE coordinator_identities SET name='other' WHERE name='helper'",
            "DELETE FROM coordinator_identities WHERE name='helper'",
            "INSERT OR REPLACE INTO coordinator_identities SELECT 'renamed', product_conversation_id FROM coordinator_identities WHERE name='helper'",
            "UPDATE conversations SET work_scope_id=(SELECT work_scope_id FROM coordinator_work_scope) WHERE product_conversation_id=(SELECT product_conversation_id FROM coordinator_identities WHERE name='helper')",
        ] {
            assert!(sqlx::query(query).execute(db.pool()).await.is_err(), "{query}");
        }
        assert!(
            sqlx::query("UPDATE conversations SET coordinator_head = 1 WHERE id = ?1")
                .bind(&helper_root)
                .execute(db.pool())
                .await
                .is_err()
        );

        db.append_steering_entry(&helper_root, &steer("initial-steer"), "literal-fingerprint")
            .await
            .unwrap();
        exhaust(&db, &helper_root).await;
        exhaust(&db, &solo_root).await;
        let opening = NewContinuationDispatchIntent::generated_predecessor_context(
            ClientTurnKey::new(uuid::Uuid::new_v4().to_string()).unwrap(),
            "synthetic handoff".into(),
        );
        let racing_steer = steer("racing-steer");
        let (left, right, other, raced_steer) = tokio::join!(
            db.continue_conversation_with_intent(&helper_root, opening.clone()),
            second.continue_conversation_with_intent(&helper_root, opening),
            db.continue_conversation_with_intent(
                &solo_root,
                NewContinuationDispatchIntent::generated_predecessor_context(
                    ClientTurnKey::new(uuid::Uuid::new_v4().to_string()).unwrap(),
                    "solo handoff".into()
                )
            ),
            second.append_steering_entry(&helper_root, &racing_steer, "race-fingerprint"),
        );
        let (left, opening) = left.unwrap();
        let (right, replay) = right.unwrap();
        let helper_next = match (left, right) {
            (ContinueOutcome::Created(created), ContinueOutcome::AlreadyContinued(replayed))
            | (ContinueOutcome::AlreadyContinued(replayed), ContinueOutcome::Created(created)) => {
                assert_eq!(created.id, replayed.id);
                created
            }
            other => panic!("expected one creation and one replay: {other:?}"),
        };
        let (ContinueOutcome::Created(solo_next), _) = other.unwrap() else {
            panic!("no independent successor");
        };
        assert_eq!(opening, replay);
        assert!(db
            .has_pending_continuation_opening(&helper_next.id)
            .await
            .unwrap());
        assert!(matches!(
            db.append_steering_entry(&helper_next.id, &steer("before-opening"), "fingerprint")
                .await,
            Err(DbError::NamedCoordinatorOpeningPending)
        ));
        assert_ne!(helper_next.id, solo_next.id);
        assert_eq!(db.steering_queue_depth(&helper_root).await.unwrap(), 0);
        assert_eq!(db.steering_queue_depth(&solo_next.id).await.unwrap(), 0);
        match raced_steer {
            Ok(1) => assert_eq!(db.steering_queue_depth(&helper_next.id).await.unwrap(), 2),
            Err(DbError::NamedCoordinatorStaleHead) => {
                assert_eq!(db.steering_queue_depth(&helper_next.id).await.unwrap(), 1);
            }
            other => panic!("unexpected steering race: {other:?}"),
        }
        assert_eq!(
            db.named_coordinator_steering_replay(&helper_root, "initial-steer")
                .await
                .unwrap(),
            Some(NamedCoordinatorSteeringReplay::Pending {
                request_fingerprint: "literal-fingerprint".into()
            })
        );
        assert_eq!(
            db.named_coordinator_steering_replay(&helper_next.id, "initial-steer")
                .await
                .unwrap(),
            Some(NamedCoordinatorSteeringReplay::AcceptedOnDifferentTranscript)
        );
        assert_eq!(
            db.get_conversation_access_plan(&helper_next.id)
                .await
                .unwrap()
                .as_deref(),
            Some("mock")
        );
        assert_eq!(helper_next.attached_work_scope_id, None);
        assert_eq!(solo_next.attached_work_scope_id, None);

        db.pool().close().await;
        second.pool().close().await;
        let reopened = Database::open(path).await.unwrap();
        assert_eq!(
            reopened
                .coordinator_product_id_by_name("helper")
                .await
                .unwrap(),
            Some(helper.clone())
        );
        assert_eq!(
            reopened
                .provision_named_coordinator("helper", "replacement", lang, "replacement")
                .await
                .unwrap(),
            helper
        );
        assert!(reopened
            .is_current_named_coordinator_transcript(&helper, &helper_next.id)
            .await
            .unwrap());
        assert!(!reopened
            .is_current_named_coordinator_transcript(&helper, &helper_root)
            .await
            .unwrap());
        assert!(!reopened
            .is_current_named_coordinator_transcript(&helper, &solo_next.id)
            .await
            .unwrap());
        assert_eq!(
            reopened
                .get_conversation(&helper_next.id)
                .await
                .unwrap()
                .model
                .as_deref(),
            Some("mock-model")
        );
        assert_eq!(
            reopened.coordinator_conversation_id().await.unwrap(),
            Some(ember.id)
        );
    }

    #[tokio::test]
    async fn named_coordinator_opening_reserves_both_submitted_and_persisted_ids() {
        let db = Database::open_in_memory().await.unwrap();
        let product_id = db
            .provision_named_coordinator("helper", "mock", LlmLanguage::default(), "mock")
            .await
            .unwrap();
        let root = head(&db, &product_id).await;
        exhaust(&db, &root).await;
        assert!(matches!(
            db.continue_conversation(&root).await,
            Err(DbError::ContinuationPrecondition(_))
        ));
        for invalid_id in [
            phoenix_core::domain::db_schema::coordinator_question_reply_message_id("fixture"),
            crate::workflow::qualify_direct_message_id("fixture-work", "proposal-request"),
        ] {
            let invalid_opening = NewContinuationDispatchIntent::generated_predecessor_context(
                ClientTurnKey::new(invalid_id).unwrap(),
                "synthetic handoff".into(),
            );
            assert!(matches!(
                db.continue_conversation_with_intent(&root, invalid_opening)
                    .await,
                Err(DbError::ContinuationPrecondition(_))
            ));
        }
        assert!(db
            .is_current_named_coordinator_transcript(&product_id, &root)
            .await
            .unwrap());
        let opening = NewContinuationDispatchIntent::generated_predecessor_context(
            ClientTurnKey::new(uuid::Uuid::new_v4().to_string()).unwrap(),
            "synthetic handoff".into(),
        );
        let opening_id = opening.message_id.as_str().to_owned();
        let (ContinueOutcome::Created(next), _) = db
            .continue_conversation_with_intent(&root, opening)
            .await
            .unwrap()
        else {
            panic!("expected named successor");
        };
        let ordinary = db
            .create_conversation("fixture-work", "fixture-work", "/tmp", true, None, None)
            .await
            .unwrap();
        for spelling in [
            &opening_id,
            &crate::workflow::qualify_direct_message_id(&next.id, &opening_id),
        ] {
            assert!(matches!(
                db.append_steering_entry(&ordinary.id, &steer(spelling), "fixture")
                    .await,
                Err(DbError::MessageConflict(_))
            ));
        }
        let qualified_chat =
            crate::workflow::qualify_direct_message_id(&next.id, "future-owner-input");
        assert!(matches!(
            db.append_steering_entry(&ordinary.id, &steer(&qualified_chat), "fixture")
                .await,
            Err(DbError::MessageConflict(_))
        ));
        assert!(db
            .get_steering_queue(&ordinary.id)
            .await
            .unwrap()
            .is_empty());
    }

    #[tokio::test]
    async fn named_coordinator_automatic_admission_persists_an_unqualified_opening_id() {
        let db = Database::open_in_memory().await.unwrap();
        let product = db
            .provision_named_coordinator("helper", "mock", LlmLanguage::default(), "mock")
            .await
            .unwrap();
        let root = head(&db, &product).await;
        let summary = "Synthetic summary";
        exhaust(&db, &root).await;
        db.add_message(
            "fixture-summary",
            &root,
            &crate::MessageContent::continuation(summary),
            None,
            None,
        )
        .await
        .unwrap();
        let mut tx = db.pool().begin_with("BEGIN IMMEDIATE").await.unwrap();
        for _ in 0..2 {
            crate::admit_automatic_continuation_tx(
                &mut tx,
                &root,
                "request:fixture",
                "fixture-summary",
                1,
            )
            .await
            .unwrap();
        }
        tx.commit().await.unwrap();
        let admission = db
            .automatic_continuation_admission(&root)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(admission.operation_id, "request:fixture");
        assert!(uuid::Uuid::parse_str(admission.first_message_id.as_str()).is_ok());
        let opening = NewContinuationDispatchIntent::generated_predecessor_context(
            admission.first_message_id,
            summary.into(),
        );
        assert!(matches!(
            db.continue_conversation_with_intent(&root, opening)
                .await
                .unwrap()
                .0,
            ContinueOutcome::Created(_)
        ));
    }

    #[tokio::test]
    async fn named_coordinator_steering_replay_keeps_original_address_through_materialization() {
        let db = Database::open_in_memory().await.unwrap();
        let product_id = db
            .provision_named_coordinator("helper", "mock", LlmLanguage::default(), "mock")
            .await
            .unwrap();
        let root = head(&db, &product_id).await;
        db.append_steering_entry(&root, &steer("first"), "fingerprint-a")
            .await
            .unwrap();
        db.append_steering_entry(&root, &steer("second"), "fingerprint-b")
            .await
            .unwrap();
        exhaust(&db, &root).await;
        let handoff = crate::MessageContent::continuation("synthetic handoff");
        db.add_message("fixture-handoff", &root, &handoff, None, None)
            .await
            .unwrap();
        let opening = NewContinuationDispatchIntent::generated_predecessor_context(
            ClientTurnKey::new(uuid::Uuid::new_v4().to_string()).unwrap(),
            "synthetic handoff".into(),
        );
        let opening_id = opening.message_id.as_str().to_owned();
        let (ContinueOutcome::Created(next), _) = db
            .continue_conversation_with_intent(&root, opening)
            .await
            .unwrap()
        else {
            panic!("expected named successor");
        };
        let content = crate::MessageContent::user("synthetic proposal");
        let message = crate::Message {
            message_id: "first".into(),
            conversation_id: next.id.clone(),
            sequence_id: 2,
            origin: InputOrigin::UserApi,
            message_type: content.message_type(),
            content,
            display_data: None,
            usage_data: None,
            created_at: phoenix_time::utc_now(),
        };
        assert!(matches!(
            db.commit_steering_drain(
                &next.id,
                std::slice::from_ref(&message),
                &ConvState::Idle,
                phoenix_time::utc_now()
            )
            .await,
            Err(DbError::NamedCoordinatorOpeningPending)
        ));
        assert!(matches!(
            db.remove_steering_entry(&next.id, "first").await,
            Err(DbError::NamedCoordinatorOpeningPending)
        ));
        db.add_message(&opening_id, &next.id, &handoff, None, None)
            .await
            .unwrap();
        db.commit_steering_drain(
            &next.id,
            &[message],
            &ConvState::Idle,
            phoenix_time::utc_now(),
        )
        .await
        .unwrap();
        assert_eq!(
            db.named_coordinator_steering_replay(&root, "first")
                .await
                .unwrap(),
            Some(NamedCoordinatorSteeringReplay::Persisted {
                request_fingerprint: "fingerprint-a".into()
            })
        );
        assert!(matches!(
            db.remove_steering_entry(&root, "second").await,
            Err(DbError::NamedCoordinatorStaleHead)
        ));
        assert!(db.remove_steering_entry(&next.id, "second").await.unwrap());
        assert_eq!(
            db.named_coordinator_steering_replay(&root, "second")
                .await
                .unwrap(),
            Some(NamedCoordinatorSteeringReplay::NoLongerPending {
                request_fingerprint: "fingerprint-b".into()
            })
        );
        assert!(matches!(
            db.append_steering_entry(&root, &steer("new"), "fingerprint")
                .await,
            Err(DbError::NamedCoordinatorStaleHead)
        ));
        assert_eq!(
            db.named_coordinator_steering_replay(&root, "new")
                .await
                .unwrap(),
            None
        );
    }
}
