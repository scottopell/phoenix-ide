use sqlx::SqlitePool;

async fn admit(pool: &SqlitePool, token: &str, call: &str, leaf: &str) -> bool {
    sqlx::query(
        "INSERT OR IGNORE INTO managed_direct_turn_file_effects \
         (effect_token, request_id, conversation_id, turn_id, workflow_id, workflow_version, \
          generation, effect_id, attempt_id, process_incarnation, tool_use_id, checkout_path, \
          checkout_identity, leaf_name, content_sha256, content_length, outcome) \
         VALUES (?1, 'request', 'conversation', 1, 1, 1, 1, 1, 1, 1, ?2, '/checkout', \
                 'identity', ?3, ?4, 0, 'admitted')",
    )
    .bind(token)
    .bind(call)
    .bind(leaf)
    .bind("0".repeat(64))
    .execute(pool)
    .await
    .unwrap()
    .rows_affected()
        == 1
}

#[tokio::test]
async fn refused_releases_target_but_uncertain_keeps_custody_and_call_identity() {
    let pool = SqlitePool::connect("sqlite::memory:").await.unwrap();
    sqlx::raw_sql(include_str!("managed_direct_turn_file_effects.sql"))
        .execute(&pool)
        .await
        .unwrap();

    assert!(admit(&pool, "first", "call-one", "file").await);
    assert!(!admit(&pool, "other", "call-two", "FILE").await);
    sqlx::query("UPDATE managed_direct_turn_file_effects SET outcome='refused', detail='no effect' WHERE effect_token='first'")
        .execute(&pool).await.unwrap();
    assert!(!admit(&pool, "same-call", "call-one", "file").await);
    assert!(admit(&pool, "second", "call-two", "file").await);
    sqlx::query("UPDATE managed_direct_turn_file_effects SET outcome='uncertain', detail='inspect' WHERE effect_token='second'")
        .execute(&pool).await.unwrap();
    assert!(!admit(&pool, "third", "call-three", "FILE").await);
    assert!(sqlx::query("UPDATE managed_direct_turn_file_effects SET outcome='refused', detail='no effect' WHERE effect_token='second'")
        .execute(&pool).await.is_err());
    assert!(sqlx::query(
        "DELETE FROM managed_direct_turn_file_effects WHERE effect_token='second'"
    )
    .execute(&pool)
    .await
    .is_err());
}

#[tokio::test]
async fn created_target_stays_reserved_but_other_names_can_proceed() {
    let pool = SqlitePool::connect("sqlite::memory:").await.unwrap();
    sqlx::raw_sql(include_str!("managed_direct_turn_file_effects.sql"))
        .execute(&pool)
        .await
        .unwrap();
    assert!(admit(&pool, "first", "call-one", "file").await);
    sqlx::query(
        "UPDATE managed_direct_turn_file_effects SET outcome='created' WHERE effect_token='first'",
    )
    .execute(&pool)
    .await
    .unwrap();
    assert!(!admit(&pool, "duplicate", "call-two", "file").await);
    assert!(admit(&pool, "next", "call-three", "different-file").await);
}
