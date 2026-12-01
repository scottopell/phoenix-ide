use std::collections::HashMap;

use phoenix_core::domain::product_conversation::{ProductConversationId, ProductConversationKind};
use sqlx::Row;

use crate::{Database, DbError, DbResult, ProductConversationListScope};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProductConversationUnreadReason {
    /// The user explicitly marked the conversation unread to revisit it.
    Marked,
    /// Non-user output landed after the user's read cursor.
    NewActivity,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProductConversationReadState {
    Read,
    Unread(ProductConversationUnreadReason),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProductConversationReadAdvance {
    /// The user opened the conversation or chose "mark read".
    Acknowledge,
    /// Output arrived while the conversation was on screen.
    Observe,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProductConversationReadStateEntry {
    pub product_conversation_id: ProductConversationId,
    pub kind: ProductConversationKind,
    pub read_state: ProductConversationReadState,
}

/// The latest message of a product conversation's live head transcript row,
/// selected for the product bound to `?1`.
macro_rules! latest_head_message_id {
    () => {
        "SELECT message.message_id
     FROM conversations head
     JOIN messages message ON message.conversation_id = head.id
     WHERE head.product_conversation_id = ?1
       AND head.parent_conversation_id IS NULL
       AND head.runtime_role IN ('user', 'coordinator')
       AND head.continued_in_conv_id IS NULL
     ORDER BY message.sequence_id DESC
     LIMIT 1"
    };
}

fn derive_read_state(
    closed: bool,
    marked_unread: bool,
    read_through_message_id: Option<&str>,
    latest_message_id: Option<&str>,
    latest_message_type: Option<&str>,
) -> ProductConversationReadState {
    if closed {
        return ProductConversationReadState::Read;
    }
    if marked_unread {
        return ProductConversationReadState::Unread(ProductConversationUnreadReason::Marked);
    }
    match (latest_message_id, latest_message_type) {
        (Some(latest), Some(message_type))
            if message_type != "user" && read_through_message_id != Some(latest) =>
        {
            ProductConversationReadState::Unread(ProductConversationUnreadReason::NewActivity)
        }
        _ => ProductConversationReadState::Read,
    }
}

impl Database {
    /// Read state for the product conversations in `scope` and the Coordinator.
    ///
    /// # Errors
    ///
    /// Returns a [`DbError`] if the query fails or a row is malformed.
    pub async fn list_product_conversation_read_states(
        &self,
        scope: ProductConversationListScope,
    ) -> DbResult<Vec<ProductConversationReadStateEntry>> {
        self.product_conversation_read_state_entries(None, scope)
            .await
    }

    /// Read state of one product conversation, or `None` if it does not exist.
    ///
    /// # Errors
    ///
    /// Returns a [`DbError`] if the query fails or the row is malformed.
    pub async fn product_conversation_read_state(
        &self,
        product_conversation_id: &ProductConversationId,
    ) -> DbResult<Option<ProductConversationReadState>> {
        Ok(self
            .product_conversation_read_state_entries(
                Some(product_conversation_id.as_str()),
                ProductConversationListScope::All,
            )
            .await?
            .into_iter()
            .next()
            .map(|entry| entry.read_state))
    }

    async fn product_conversation_read_state_entries(
        &self,
        only_product: Option<&str>,
        scope: ProductConversationListScope,
    ) -> DbResult<Vec<ProductConversationReadStateEntry>> {
        let rows = sqlx::query(
            "WITH head AS (
                 SELECT id, product_conversation_id
                 FROM conversations
                 WHERE product_conversation_id IS NOT NULL
                   AND (?1 IS NULL OR product_conversation_id = ?1)
                   AND parent_conversation_id IS NULL
                   AND runtime_role IN ('user', 'coordinator')
                   AND continued_in_conv_id IS NULL
             ), latest AS MATERIALIZED (
                 SELECT head.product_conversation_id, (
                     SELECT message.message_id FROM messages message
                     WHERE message.conversation_id = head.id
                     ORDER BY message.sequence_id DESC
                     LIMIT 1
                 ) AS message_id
                 FROM head
             )
             SELECT product.id AS product_conversation_id, product.kind, product.ordinary_lifecycle,
                    state.read_through_message_id,
                    COALESCE(state.marked_unread, 0) AS marked_unread,
                    latest.message_id AS latest_message_id,
                    message.message_type AS latest_message_type
             FROM product_conversations product
             LEFT JOIN latest ON latest.product_conversation_id = product.id
             LEFT JOIN messages message ON message.message_id = latest.message_id
             LEFT JOIN product_conversation_read_state state
               ON state.product_conversation_id = product.id
             WHERE (?1 IS NULL OR product.id = ?1)
               AND (?2 IS NULL OR product.ordinary_lifecycle = ?2 OR product.kind = 'coordinator')
             ORDER BY product.id, latest.message_id IS NULL",
        )
        .bind(only_product)
        .bind(scope.lifecycle())
        .fetch_all(&self.pool)
        .await?;

        let mut entries: Vec<ProductConversationReadStateEntry> = Vec::with_capacity(rows.len());
        let mut index: HashMap<String, usize> = HashMap::new();
        for row in rows {
            let id: String = row.try_get("product_conversation_id")?;
            let kind_text: String = row.try_get("kind")?;
            let kind = ProductConversationKind::from_db_str(&kind_text).ok_or_else(|| {
                DbError::Serialization(format!("unknown product conversation kind {kind_text}"))
            })?;
            let read_through: Option<String> = row.try_get("read_through_message_id")?;
            let lifecycle: Option<String> = row.try_get("ordinary_lifecycle")?;
            let marked_unread: i64 = row.try_get("marked_unread")?;
            let latest_id: Option<String> = row.try_get("latest_message_id")?;
            let latest_type: Option<String> = row.try_get("latest_message_type")?;
            let read_state = derive_read_state(
                lifecycle.as_deref() == Some("history"),
                marked_unread != 0,
                read_through.as_deref(),
                latest_id.as_deref(),
                latest_type.as_deref(),
            );
            // A product has one live head; should several rows appear, any
            // unread head makes the product unread.
            if let Some(&existing) = index.get(&id) {
                if entries[existing].read_state == ProductConversationReadState::Read {
                    entries[existing].read_state = read_state;
                }
                continue;
            }
            let product_conversation_id = ProductConversationId::parse(id.clone())
                .map_err(|error| DbError::Serialization(error.to_string()))?;
            index.insert(id, entries.len());
            entries.push(ProductConversationReadStateEntry {
                product_conversation_id,
                kind,
                read_state,
            });
        }
        Ok(entries)
    }

    /// Advance the read cursor to the product's current latest message.
    /// Only [`ProductConversationReadAdvance::Acknowledge`] clears an explicit
    /// unread mark.
    ///
    /// # Errors
    ///
    /// Returns [`DbError::ConversationNotFound`] for an unknown product, or a
    /// [`DbError`] if the write fails.
    pub async fn mark_product_conversation_read(
        &self,
        product_conversation_id: &ProductConversationId,
        advance: ProductConversationReadAdvance,
    ) -> DbResult<()> {
        let clears_mark = i64::from(advance == ProductConversationReadAdvance::Acknowledge);
        let result = sqlx::query(concat!(
            "INSERT INTO product_conversation_read_state(
                 product_conversation_id, read_through_message_id, marked_unread
             )
             SELECT product.id, (",
            latest_head_message_id!(),
            "), 0
             FROM product_conversations product WHERE product.id = ?1
             ON CONFLICT(product_conversation_id) DO UPDATE SET
                 read_through_message_id = excluded.read_through_message_id,
                 marked_unread = CASE WHEN ?2 = 1 THEN 0 ELSE marked_unread END"
        ))
        .bind(product_conversation_id.as_str())
        .bind(clears_mark)
        .execute(&self.pool)
        .await?;
        if result.rows_affected() == 0 {
            return Err(DbError::ConversationNotFound(
                product_conversation_id.as_str().to_owned(),
            ));
        }
        Ok(())
    }

    /// Explicitly mark the product unread, keeping its read cursor.
    ///
    /// # Errors
    ///
    /// Returns [`DbError::ConversationNotFound`] for an unknown product, or a
    /// [`DbError`] if the write fails.
    pub async fn mark_product_conversation_unread(
        &self,
        product_conversation_id: &ProductConversationId,
    ) -> DbResult<()> {
        let result = sqlx::query(
            "INSERT INTO product_conversation_read_state(
                 product_conversation_id, read_through_message_id, marked_unread
             )
             SELECT product.id, NULL, 1
             FROM product_conversations product WHERE product.id = ?1
             ON CONFLICT(product_conversation_id) DO UPDATE SET marked_unread = 1",
        )
        .bind(product_conversation_id.as_str())
        .execute(&self.pool)
        .await?;
        if result.rows_affected() == 0 {
            return Err(DbError::ConversationNotFound(
                product_conversation_id.as_str().to_owned(),
            ));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::MessageContent;
    use phoenix_core::domain::llm_types::ContentBlock;

    async fn state_of(db: &Database, id: &ProductConversationId) -> ProductConversationReadState {
        db.list_product_conversation_read_states(ProductConversationListScope::All)
            .await
            .unwrap()
            .into_iter()
            .find(|entry| &entry.product_conversation_id == id)
            .unwrap()
            .read_state
    }

    async fn list_vm_steps(db: &Database) -> u64 {
        use std::sync::atomic::{AtomicU64, Ordering};
        let steps = std::sync::Arc::new(AtomicU64::new(0));
        let observed = std::sync::Arc::clone(&steps);
        {
            let mut connection = db.pool().acquire().await.unwrap();
            let mut handle = connection.lock_handle().await.unwrap();
            handle.set_progress_handler(1, move || {
                observed.fetch_add(1, Ordering::Relaxed);
                true
            });
        }
        db.list_product_conversation_read_states(ProductConversationListScope::All)
            .await
            .unwrap();
        let mut connection = db.pool().acquire().await.unwrap();
        connection
            .lock_handle()
            .await
            .unwrap()
            .remove_progress_handler();
        steps.load(Ordering::Relaxed)
    }

    #[tokio::test]
    async fn a_continued_member_is_not_visited_once_per_product() {
        const MEMBERS: u64 = 40;
        let db = Database::open_in_memory().await.unwrap();
        assert_eq!(db.pool().options().get_max_connections(), 1);
        for product in 0..60 {
            let name = format!("product-{product}");
            db.create_conversation(&name, &name, "/tmp", true, None, None)
                .await
                .unwrap();
        }
        let before = list_vm_steps(&db).await;
        let mut member = "product-0".to_string();
        for _ in 0..MEMBERS {
            db.update_conversation_state(
                &member,
                &crate::ConvState::ContextExhausted {
                    summary: "continued".into(),
                },
            )
            .await
            .unwrap();
            member = match db.continue_conversation(&member).await.unwrap() {
                crate::ContinueOutcome::Created(successor) => successor.id,
                other @ (crate::ContinueOutcome::AlreadyContinued(_)
                | crate::ContinueOutcome::ParentNotContextExhausted { .. }) => {
                    panic!("expected a continuation, got {other:?}")
                }
            };
        }
        let per_member = (list_vm_steps(&db).await - before) / MEMBERS;
        assert!(
            before > 0 && per_member <= 60,
            "{per_member} steps per continued member"
        );
    }

    #[tokio::test]
    async fn read_cursor_and_explicit_mark_round_trip() {
        let db = Database::open_in_memory().await.unwrap();
        let conversation = db
            .create_conversation("read-state", "read-state", "/tmp", true, None, None)
            .await
            .unwrap();
        let product = conversation.product_conversation_id.clone();
        assert_eq!(
            state_of(&db, &product).await,
            ProductConversationReadState::Read
        );

        db.add_message(
            "u1",
            &conversation.id,
            &MessageContent::user("hi"),
            None,
            None,
        )
        .await
        .unwrap();
        assert_eq!(
            state_of(&db, &product).await,
            ProductConversationReadState::Read
        );

        db.add_message(
            "a1",
            &conversation.id,
            &MessageContent::agent(vec![ContentBlock::text("hello")]),
            None,
            None,
        )
        .await
        .unwrap();
        assert_eq!(
            state_of(&db, &product).await,
            ProductConversationReadState::Unread(ProductConversationUnreadReason::NewActivity)
        );

        db.mark_product_conversation_read(&product, ProductConversationReadAdvance::Acknowledge)
            .await
            .unwrap();
        assert_eq!(
            state_of(&db, &product).await,
            ProductConversationReadState::Read
        );

        db.mark_product_conversation_unread(&product).await.unwrap();
        assert_eq!(
            state_of(&db, &product).await,
            ProductConversationReadState::Unread(ProductConversationUnreadReason::Marked)
        );
        assert_eq!(
            db.product_conversation_read_state(&product).await.unwrap(),
            Some(ProductConversationReadState::Unread(
                ProductConversationUnreadReason::Marked
            ))
        );

        db.mark_product_conversation_read(&product, ProductConversationReadAdvance::Acknowledge)
            .await
            .unwrap();
        db.add_message(
            "a2",
            &conversation.id,
            &MessageContent::agent(vec![ContentBlock::text("more")]),
            None,
            None,
        )
        .await
        .unwrap();
        assert_eq!(
            state_of(&db, &product).await,
            ProductConversationReadState::Unread(ProductConversationUnreadReason::NewActivity)
        );
    }

    #[tokio::test]
    async fn passive_observation_keeps_another_clients_unread_mark() {
        let db = Database::open_in_memory().await.unwrap();
        let conversation = db
            .create_conversation("observe", "observe", "/tmp", true, None, None)
            .await
            .unwrap();
        let product = conversation.product_conversation_id.clone();
        db.add_message(
            "a1",
            &conversation.id,
            &MessageContent::agent(vec![ContentBlock::text("hello")]),
            None,
            None,
        )
        .await
        .unwrap();
        db.mark_product_conversation_unread(&product).await.unwrap();
        db.mark_product_conversation_read(&product, ProductConversationReadAdvance::Observe)
            .await
            .unwrap();
        assert_eq!(
            state_of(&db, &product).await,
            ProductConversationReadState::Unread(ProductConversationUnreadReason::Marked)
        );
        db.mark_product_conversation_read(&product, ProductConversationReadAdvance::Acknowledge)
            .await
            .unwrap();
        assert_eq!(
            state_of(&db, &product).await,
            ProductConversationReadState::Read
        );
    }

    #[tokio::test]
    async fn observation_advances_cursor_without_a_mark() {
        let db = Database::open_in_memory().await.unwrap();
        let conversation = db
            .create_conversation("observe-cursor", "observe-cursor", "/tmp", true, None, None)
            .await
            .unwrap();
        let product = conversation.product_conversation_id.clone();
        db.add_message(
            "a1",
            &conversation.id,
            &MessageContent::agent(vec![ContentBlock::text("hello")]),
            None,
            None,
        )
        .await
        .unwrap();
        db.mark_product_conversation_read(&product, ProductConversationReadAdvance::Observe)
            .await
            .unwrap();
        assert_eq!(
            state_of(&db, &product).await,
            ProductConversationReadState::Read
        );
    }

    #[tokio::test]
    async fn closed_products_are_read_and_outside_the_open_scope() {
        let db = Database::open_in_memory().await.unwrap();
        db.get_or_create_coordinator(None, phoenix_core::llm_language::LlmLanguage::default())
            .await
            .unwrap();
        let mut products = Vec::new();
        for name in ["open", "closed", "closed-marked"] {
            let conversation = db
                .create_conversation(name, name, "/tmp", true, None, None)
                .await
                .unwrap();
            db.add_message(
                &format!("output-{name}"),
                &conversation.id,
                &MessageContent::agent(vec![ContentBlock::text("output")]),
                None,
                None,
            )
            .await
            .unwrap();
            products.push(conversation.product_conversation_id);
        }
        db.mark_product_conversation_unread(&products[2])
            .await
            .unwrap();
        for product in &products {
            assert_ne!(
                state_of(&db, product).await,
                ProductConversationReadState::Read
            );
        }
        for product in &products[1..] {
            sqlx::query(
                "UPDATE product_conversations SET ordinary_lifecycle = 'history' WHERE id = ?1",
            )
            .bind(product.as_str())
            .execute(db.pool())
            .await
            .unwrap();
            assert_eq!(
                state_of(&db, product).await,
                ProductConversationReadState::Read
            );
            assert_eq!(
                db.product_conversation_read_state(product).await.unwrap(),
                Some(ProductConversationReadState::Read)
            );
        }
        let open = db
            .list_product_conversation_read_states(ProductConversationListScope::Open)
            .await
            .unwrap();
        assert_eq!(open.len(), 2);
        assert!(open
            .iter()
            .any(|entry| entry.kind == ProductConversationKind::Coordinator));
        assert!(open
            .iter()
            .any(|entry| entry.product_conversation_id == products[0]
                && entry.read_state
                    == ProductConversationReadState::Unread(
                        ProductConversationUnreadReason::NewActivity
                    )));
        let listed = db
            .list_ordinary_product_conversation_projections(ProductConversationListScope::Open)
            .await
            .unwrap();
        assert_eq!(
            listed
                .iter()
                .map(|row| &row.product_conversation_id)
                .collect::<Vec<_>>(),
            vec![&products[0]]
        );
        assert_eq!(db.count_history_product_conversations().await.unwrap(), 2);
        let all =
            || db.list_ordinary_product_conversation_projections(ProductConversationListScope::All);
        assert_eq!(all().await.unwrap().len(), 3);
        sqlx::query(
            "UPDATE conversations SET user_initiated = 0 WHERE product_conversation_id = ?1",
        )
        .bind(products[1].as_str())
        .execute(db.pool())
        .await
        .unwrap();
        assert_eq!(all().await.unwrap().len(), 2);
        assert_eq!(db.count_history_product_conversations().await.unwrap(), 1);
    }

    #[tokio::test]
    async fn marking_unknown_product_is_not_found() {
        let db = Database::open_in_memory().await.unwrap();
        let missing = ProductConversationId::parse("missing-product").unwrap();
        assert!(matches!(
            db.mark_product_conversation_read(
                &missing,
                ProductConversationReadAdvance::Acknowledge
            )
            .await,
            Err(DbError::ConversationNotFound(_))
        ));
        assert!(matches!(
            db.mark_product_conversation_unread(&missing).await,
            Err(DbError::ConversationNotFound(_))
        ));
        assert_eq!(
            db.product_conversation_read_state(&missing).await.unwrap(),
            None
        );
    }

    #[test]
    fn explicit_mark_wins_over_cursor() {
        assert_eq!(
            derive_read_state(false, true, Some("m1"), Some("m1"), Some("agent")),
            ProductConversationReadState::Unread(ProductConversationUnreadReason::Marked)
        );
    }

    #[test]
    fn non_user_message_after_cursor_is_new_activity() {
        assert_eq!(
            derive_read_state(false, false, Some("m1"), Some("m2"), Some("agent")),
            ProductConversationReadState::Unread(ProductConversationUnreadReason::NewActivity)
        );
        assert_eq!(
            derive_read_state(false, false, None, Some("m2"), Some("error")),
            ProductConversationReadState::Unread(ProductConversationUnreadReason::NewActivity)
        );
    }

    #[test]
    fn caught_up_user_authored_or_empty_is_read() {
        assert_eq!(
            derive_read_state(false, false, Some("m2"), Some("m2"), Some("agent")),
            ProductConversationReadState::Read
        );
        assert_eq!(
            derive_read_state(false, false, Some("m1"), Some("m2"), Some("user")),
            ProductConversationReadState::Read
        );
        assert_eq!(
            derive_read_state(false, false, None, None, None),
            ProductConversationReadState::Read
        );
    }
}
