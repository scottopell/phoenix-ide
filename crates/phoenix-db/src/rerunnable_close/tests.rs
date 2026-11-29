use super::*;

async fn open_conversation(db: &Database, id: &str) -> ProductConversationId {
    db.create_conversation(id, id, "/tmp", true, None, None)
        .await
        .unwrap()
        .product_conversation_id
}

#[tokio::test]
async fn open_aggregate_reports_latest_transcript_and_participants() {
    let db = Database::open_in_memory().await.unwrap();
    let product = open_conversation(&db, "close-open").await;
    let RerunnableCloseLookup::Open(target) = db.rerunnable_close_target(&product).await.unwrap()
    else {
        panic!("expected an Open aggregate");
    };
    assert_eq!(target.latest_transcript_id, "close-open");
    assert_eq!(target.participant_ids, vec!["close-open".to_string()]);
    assert!(target
        .scopes
        .iter()
        .all(|scope| scope.worktree_path.is_none()));
}

#[tokio::test]
async fn finish_moves_to_history_with_outcome_once() {
    let db = Database::open_in_memory().await.unwrap();
    let product = open_conversation(&db, "close-finish").await;
    let finish = db
        .finish_rerunnable_close(&product, "close-finish", "Closed.")
        .await
        .unwrap();
    assert_eq!(
        finish,
        RerunnableCloseFinish::Closed {
            archived_conversation_ids: vec!["close-finish".to_string()]
        }
    );
    assert!(db.get_conversation("close-finish").await.unwrap().archived);
    let outcomes: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM messages
         WHERE conversation_id = 'close-finish' AND message_id LIKE 'close-outcome:%'",
    )
    .fetch_one(db.pool())
    .await
    .unwrap();
    assert_eq!(outcomes, 1);
    assert_eq!(
        db.rerunnable_close_target(&product).await.unwrap(),
        RerunnableCloseLookup::History
    );
    assert_eq!(
        db.finish_rerunnable_close(&product, "close-finish", "Closed.")
            .await
            .unwrap(),
        RerunnableCloseFinish::AlreadyHistory
    );
}

#[tokio::test]
async fn retained_operation_attempt_is_superseded() {
    let db = Database::open_in_memory().await.unwrap();
    let product = open_conversation(&db, "close-legacy").await;
    let now = Utc::now().to_rfc3339();
    sqlx::query(
        "INSERT INTO close_obligations (attempt_id, product_conversation_id, phase, created_at, updated_at)
         VALUES ('legacy-attempt', ?1, 'awaiting_blocker_resolution', ?2, ?2)",
    )
    .bind(product.as_str())
    .bind(&now)
    .execute(db.pool())
    .await
    .unwrap();
    assert!(matches!(
        db.rerunnable_close_target(&product).await.unwrap(),
        RerunnableCloseLookup::Open(_)
    ));
    assert!(matches!(
        db.finish_rerunnable_close(&product, "close-legacy", "Closed.")
            .await
            .unwrap(),
        RerunnableCloseFinish::Closed { .. }
    ));
    assert!(db.get_conversation("close-legacy").await.unwrap().archived);
    assert!(matches!(
        db.product_conversation_admission("close-legacy")
            .await
            .unwrap(),
        crate::ProductConversationAdmission::History(_)
    ));
}
