use super::*;

async fn open_conversation(db: &Database, id: &str) -> ProductConversationId {
    db.create_conversation(id, id, "/tmp", true, None, None)
        .await
        .unwrap()
        .product_conversation_id
}

async fn add_mapping_only_active_scope(
    db: &Database,
    product: &ProductConversationId,
    scope_id: &str,
) {
    let scope = phoenix_core::work_scope::WorkScopeId::parse(scope_id).unwrap();
    let mut tx = db.pool.begin_with("BEGIN IMMEDIATE").await.unwrap();
    Database::insert_work_scope_tx(
        &mut tx,
        &scope,
        phoenix_core::work_scope::AuthorityKind::RestrictedExplore,
        phoenix_core::work_scope::EnvironmentContext::UnownedCwd {
            cwd: "/tmp/mapping-only".into(),
        },
        &phoenix_time::utc_now().to_rfc3339(),
    )
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO product_conversation_work_scopes (product_conversation_id, work_scope_id) VALUES (?1, ?2)",
    )
    .bind(product.as_str())
    .bind(scope.as_str())
    .execute(&mut *tx)
    .await
    .unwrap();
    tx.commit().await.unwrap();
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
async fn mapping_only_scope_fails_before_retirement_proof_or_effects() {
    let db = Database::open_in_memory().await.unwrap();
    let product = open_conversation(&db, "close-mapping-only").await;
    let attached_scope_id: String = sqlx::query_scalar(
        "SELECT work_scope_id FROM conversations WHERE id = 'close-mapping-only'",
    )
    .fetch_one(db.pool())
    .await
    .unwrap();
    add_mapping_only_active_scope(&db, &product, "close-mapping-only-scope").await;

    let error = db.rerunnable_close_target(&product).await.unwrap_err();
    assert!(error
        .to_string()
        .contains("scope mapping has no attached runtime participant"));
    let state: (i64, String) = sqlx::query_as(
        "SELECT archived, lifecycle FROM conversations, work_scopes WHERE conversations.id = 'close-mapping-only' AND work_scopes.id = 'close-mapping-only-scope'",
    )
    .fetch_one(db.pool())
    .await
    .unwrap();
    assert_eq!(state, (0, "active".into()));
    let still_attached: String = sqlx::query_scalar(
        "SELECT work_scope_id FROM conversations WHERE id = 'close-mapping-only'",
    )
    .fetch_one(db.pool())
    .await
    .unwrap();
    assert_eq!(still_attached, attached_scope_id);
    let outcome_count: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM messages WHERE conversation_id = 'close-mapping-only' AND message_id LIKE 'close-outcome:%'",
    )
    .fetch_one(db.pool())
    .await
    .unwrap();
    assert_eq!(outcome_count, 0);
}

#[tokio::test]
async fn direct_retirement_finish_rejects_mapping_only_scope_before_effects() {
    let db = Database::open_in_memory().await.unwrap();
    let product = open_conversation(&db, "close-retire-mapping-only").await;
    let RerunnableCloseLookup::Open(target) = db.rerunnable_close_target(&product).await.unwrap()
    else {
        panic!("expected an Open aggregate");
    };
    add_mapping_only_active_scope(&db, &product, "close-retire-mapping-only-scope").await;

    let error = db
        .finish_rerunnable_close_with_retirement(
            &product,
            &target,
            retirement_proofs(&target),
            "Closed.",
        )
        .await
        .unwrap_err();
    assert!(error
        .to_string()
        .contains("scope mapping has no attached runtime participant"));
    let (archived, outcomes, lifecycle): (i64, i64, String) = sqlx::query_as(
        "SELECT (SELECT COUNT(*) FROM conversations WHERE product_conversation_id = ?1 AND archived = 1), (SELECT COUNT(*) FROM messages WHERE conversation_id = ?2 AND message_id LIKE 'close-outcome:%'), (SELECT lifecycle FROM work_scopes WHERE id = ?3)",
    )
    .bind(product.as_str())
    .bind(&target.latest_transcript_id)
    .bind("close-retire-mapping-only-scope")
    .fetch_one(db.pool())
    .await
    .unwrap();
    assert_eq!((archived, outcomes, lifecycle.as_str()), (0, 0, "active"));
}

#[tokio::test]
async fn retired_mapping_only_scope_does_not_block_close() {
    let db = Database::open_in_memory().await.unwrap();
    let product = open_conversation(&db, "close-retired-mapping").await;
    let attached_scope_id: String = sqlx::query_scalar(
        "SELECT work_scope_id FROM conversations WHERE id = 'close-retired-mapping'",
    )
    .fetch_one(db.pool())
    .await
    .unwrap();
    add_mapping_only_active_scope(&db, &product, "close-retired-mapping-scope").await;
    sqlx::query(
        "UPDATE work_scopes SET lifecycle = 'retired', retired_at = '2026-01-01T00:00:00Z' WHERE id = 'close-retired-mapping-scope'",
    )
    .execute(db.pool())
    .await
    .unwrap();

    let RerunnableCloseLookup::Open(target) = db.rerunnable_close_target(&product).await.unwrap()
    else {
        panic!("expected an Open aggregate");
    };
    assert_eq!(target.scopes.len(), 1);
    assert_eq!(target.scopes[0].scope.as_str(), attached_scope_id);
    assert!(matches!(
        db.finish_rerunnable_close(&product, "close-retired-mapping", "Closed.")
            .await
            .unwrap(),
        RerunnableCloseFinish::Closed { .. }
    ));
}

#[tokio::test]
async fn direct_finish_rejects_active_mapping_only_scope_before_history() {
    let db = Database::open_in_memory().await.unwrap();
    let product = open_conversation(&db, "close-direct-mapping-only").await;
    add_mapping_only_active_scope(&db, &product, "close-direct-mapping-only-scope").await;

    let error = db
        .finish_rerunnable_close(&product, "close-direct-mapping-only", "Closed.")
        .await
        .unwrap_err();
    assert!(error
        .to_string()
        .contains("scope mapping has no attached runtime participant"));
    assert!(db
        .rerunnable_close_target(&product)
        .await
        .unwrap_err()
        .to_string()
        .contains("scope mapping has no attached runtime participant"));
    let outcomes: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM messages WHERE conversation_id = 'close-direct-mapping-only' AND message_id LIKE 'close-outcome:%'",
    )
    .fetch_one(db.pool())
    .await
    .unwrap();
    assert_eq!(outcomes, 0);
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
async fn finish_rejects_transcript_owned_by_another_aggregate() {
    let db = Database::open_in_memory().await.unwrap();
    let product = open_conversation(&db, "close-owner").await;
    let foreign_product = open_conversation(&db, "close-foreign-owner").await;

    let error = db
        .finish_rerunnable_close(&product, "close-foreign-owner", "Closed.")
        .await
        .unwrap_err();
    assert!(error.to_string().contains("latest transcript changed"));
    assert!(matches!(
        db.rerunnable_close_target(&product).await.unwrap(),
        RerunnableCloseLookup::Open(RerunnableCloseTarget {
            latest_transcript_id,
            participant_ids,
            ..
        }) if latest_transcript_id == "close-owner"
                && participant_ids.len() == 1
                && participant_ids[0] == "close-owner"
    ));
    assert!(matches!(
        db.rerunnable_close_target(&foreign_product).await.unwrap(),
        RerunnableCloseLookup::Open(RerunnableCloseTarget {
            latest_transcript_id,
            participant_ids,
            ..
        }) if latest_transcript_id == "close-foreign-owner"
            && participant_ids.len() == 1
            && participant_ids[0] == "close-foreign-owner"
    ));
}

#[tokio::test]
async fn foreign_product_cannot_attach_another_aggregates_work_scope() {
    let db = Database::open_in_memory().await.unwrap();
    let owner = open_conversation(&db, "scope-owner").await;
    let foreign = open_conversation(&db, "scope-foreign").await;
    let owned_scope: String =
        sqlx::query_scalar("SELECT work_scope_id FROM conversations WHERE id = 'scope-owner'")
            .fetch_one(db.pool())
            .await
            .unwrap();

    let error =
        sqlx::query("UPDATE conversations SET work_scope_id = ?1 WHERE id = 'scope-foreign'")
            .bind(&owned_scope)
            .execute(db.pool())
            .await
            .unwrap_err();
    assert!(error
        .to_string()
        .contains("work scope belongs to a different ordinary product conversation"));
    assert_eq!(
        db.rerunnable_close_target(&owner).await.unwrap(),
        RerunnableCloseLookup::Open(RerunnableCloseTarget {
            latest_transcript_id: "scope-owner".to_string(),
            participant_ids: vec!["scope-owner".to_string()],
            creating_ids: vec![],
            scopes: vec![RerunnableCloseScope {
                scope: WorkScopeId::parse(owned_scope).unwrap(),
                worktree_path: None,
                managed_roots: vec![],
            }],
        })
    );
    assert!(matches!(
        db.rerunnable_close_target(&foreign).await.unwrap(),
        RerunnableCloseLookup::Open(RerunnableCloseTarget {
            latest_transcript_id,
            participant_ids,
            ..
        }) if latest_transcript_id == "scope-foreign"
                && participant_ids.len() == 1
                && participant_ids[0] == "scope-foreign"
    ));
}

#[tokio::test]
async fn foreign_participant_cannot_attach_owned_scope() {
    let db = Database::open_in_memory().await.unwrap();
    let owner = open_conversation(&db, "close-admission-owner").await;
    let foreign = open_conversation(&db, "close-admission-foreign").await;
    let scope: String = sqlx::query_scalar(
        "SELECT work_scope_id FROM conversations WHERE id = 'close-admission-owner'",
    )
    .fetch_one(db.pool())
    .await
    .unwrap();
    let parent = db
        .get_conversation("close-admission-foreign")
        .await
        .unwrap();
    let child = db
        .create_subagent_conversation(
            "close-admission-child",
            "close-admission-child",
            "/tmp",
            &parent.id,
            "offline-model",
            &parent.conv_mode,
            phoenix_core::llm_language::LlmLanguage::default(),
            parent.attached_work_scope_id.as_ref(),
            crate::SubAgentExecution {
                connection: "mock",
                effort: None,
                persona: None,
            },
        )
        .await
        .unwrap();
    let original_scope = child
        .attached_work_scope_id
        .as_ref()
        .unwrap()
        .as_str()
        .to_owned();
    let same_owner = sqlx::query("UPDATE conversations SET work_scope_id = ?1 WHERE id = ?2")
        .bind(&original_scope)
        .bind(&child.id)
        .execute(db.pool())
        .await
        .unwrap();
    assert_eq!(same_owner.rows_affected(), 1);
    let before: (String, String, String) = sqlx::query_as("SELECT product_conversation_id, parent_conversation_id, work_scope_id FROM conversations WHERE id = ?1")
        .bind(&child.id).fetch_one(db.pool()).await.unwrap();
    let error = sqlx::query("UPDATE conversations SET work_scope_id = ?1 WHERE id = ?2")
        .bind(&scope)
        .bind(&child.id)
        .execute(db.pool())
        .await
        .unwrap_err();
    eprintln!("foreign sub-agent scope admission error: {error}");
    assert!(
        error
            .to_string()
            .contains("work scope participant belongs to a different product conversation"),
        "actual error: {error}"
    );
    let after: (String, String, String) = sqlx::query_as("SELECT product_conversation_id, parent_conversation_id, work_scope_id FROM conversations WHERE id = ?1")
        .bind(&child.id).fetch_one(db.pool()).await.unwrap();
    assert_eq!(before, after);
    assert_eq!(after.1, parent.id);
    assert_eq!(after.2, original_scope);
    let mapped: String = sqlx::query_scalar("SELECT product_conversation_id FROM product_conversation_work_scopes WHERE work_scope_id = ?1")
        .bind(&scope).fetch_one(db.pool()).await.unwrap();
    assert_eq!(mapped, owner.as_str());
    assert!(matches!(
        db.rerunnable_close_target(&foreign).await.unwrap(),
        RerunnableCloseLookup::Open(_)
    ));
}

async fn continuation_close_fixture(
    db: &Database,
    id: &str,
) -> (ProductConversationId, RerunnableCloseTarget) {
    let product = open_conversation(db, id).await;
    db.update_conversation_state(
        id,
        &crate::ConvState::ContextExhausted {
            summary: "continue".into(),
        },
    )
    .await
    .unwrap();
    assert!(matches!(
        db.continue_conversation(id).await.unwrap(),
        crate::ContinueOutcome::Created(_)
    ));
    let RerunnableCloseLookup::Open(target) = db.rerunnable_close_target(&product).await.unwrap()
    else {
        panic!("expected open aggregate")
    };
    assert_eq!(target.participant_ids.len(), 2);
    assert_eq!(target.scopes.len(), 1);
    (product, target)
}

fn retirement_proofs(
    target: &RerunnableCloseTarget,
) -> Vec<phoenix_core::work_scope::WorkScopeRetirementPrecondition> {
    target
        .scopes
        .iter()
        .map(|scope| {
            phoenix_core::work_scope::WorkScopeRetirementPrecondition::after_runtime_inventory_found_no_live_resource(
                scope.scope.clone(),
            )
        })
        .collect()
}

fn fixture_managed_witness() -> ProjectManagedRetirementTarget {
    ProjectManagedRetirementTarget {
        repository: "/repo".into(),
        destination: "/root".into(),
        oid: "0123456789abcdef".into(),
        token: "token".into(),
        registration: Some(
            crate::ProjectManagedRegistrationWitness::new(
                "root".into(),
                crate::project_root_capture::DirectoryIdentity {
                    device: "device".into(),
                    file: "admin-file".into(),
                    birth: "birth".into(),
                },
            )
            .unwrap(),
        ),
        identity: crate::project_root_capture::DirectoryIdentity {
            device: "device".into(),
            file: "file".into(),
            birth: "birth".into(),
        },
    }
}

#[test]
fn managed_receipts_match_scope_ordinal_and_full_witness_once() {
    // Synthetic DB metadata only: two scopes may each have a root at ordinal 2.
    let first = ManagedRootRetirementReceipt {
        scope: WorkScopeId::new(),
        ordinal: 2,
        witness: fixture_managed_witness(),
    };
    let mut other = first.clone();
    other.scope = WorkScopeId::new();
    other.witness.destination = "/other".into();
    let receipts = [first.clone(), other.clone()];
    let scopes = receipts.each_ref().map(|receipt| RerunnableCloseScope {
        scope: receipt.scope.clone(),
        worktree_path: None,
        managed_roots: vec![(receipt.ordinal, receipt.witness.clone())],
    });
    let check = |receipts: &[ManagedRootRetirementReceipt]| {
        validate_managed_retirement_receipts(&scopes, receipts)
    };
    check(&[other.clone(), first.clone()]).unwrap();
    assert!(check(&[]).is_err());
    assert!(check(&receipts[..1]).is_err());
    assert!(check(&[first.clone(), first.clone()]).is_err());
    let mut wrong_scope = first.clone();
    wrong_scope.scope = WorkScopeId::new();
    assert!(check(&[first.clone(), other.clone(), wrong_scope.clone()]).is_err());
    assert!(check(&[wrong_scope, other.clone()]).is_err());
    let mut wrong_ordinal = first.clone();
    wrong_ordinal.ordinal += 1;
    assert!(check(&[wrong_ordinal, other.clone()]).is_err());
    let mut legacy = first.clone();
    legacy.witness.registration = None;
    let legacy_scopes = [RerunnableCloseScope {
        scope: legacy.scope.clone(),
        worktree_path: None,
        managed_roots: vec![(legacy.ordinal, legacy.witness.clone())],
    }];
    assert!(validate_managed_retirement_receipts(&legacy_scopes, &[legacy]).is_err());
    let mut stale = first;
    stale.witness.identity.birth = "replacement".into();
    assert!(check(&[stale, other]).is_err());
}

#[tokio::test]
async fn fixture_receipts_do_not_authorize_extra_or_unbound_roots() {
    let db = Database::open_in_memory().await.unwrap();
    let (product, target) = continuation_close_fixture(&db, "close-unbound-root").await;
    let receipt = ManagedRootRetirementReceipt {
        scope: target.scopes[0].scope.clone(),
        ordinal: 0,
        witness: fixture_managed_witness(),
    };
    let mut stale = target.clone();
    stale.scopes[0]
        .managed_roots
        .push((receipt.ordinal, receipt.witness.clone()));
    for (snapshot, expected_error) in [
        (&target, "unexpected managed retirement receipt"),
        (&stale, "retirement inventory changed"),
    ] {
        let error = db
            .finish_rerunnable_close_with_managed_receipts_for_fixture(
                &product,
                snapshot,
                retirement_proofs(snapshot),
                std::slice::from_ref(&receipt),
                "Closed.",
            )
            .await
            .unwrap_err();
        assert!(error.to_string().contains(expected_error), "{error}");
    }
    assert!(
        !db.get_conversation(&target.latest_transcript_id)
            .await
            .unwrap()
            .archived
    );
    assert_eq!(
        db.rerunnable_close_target(&product).await.unwrap(),
        RerunnableCloseLookup::Open(target)
    );
}

#[tokio::test]
async fn retirement_finalizer_rejects_managed_inventory_not_in_snapshot() {
    let db = Database::open_in_memory().await.unwrap();
    let (product, mut target) = continuation_close_fixture(&db, "close-managed-snapshot").await;
    target.scopes[0]
        .managed_roots
        .push((0, fixture_managed_witness()));

    let error = db
        .finish_rerunnable_close_with_retirement(
            &product,
            &target,
            retirement_proofs(&target),
            "Closed.",
        )
        .await
        .unwrap_err();
    assert!(error
        .to_string()
        .contains("Project-managed retirement inventory changed"));
    assert!(
        !db.get_conversation(&target.latest_transcript_id)
            .await
            .unwrap()
            .archived
    );
}

#[tokio::test]
async fn aggregate_retirement_archives_same_product_members_atomically() {
    let db = Database::open_in_memory().await.unwrap();
    let (product, target) = continuation_close_fixture(&db, "aggregate-retire").await;
    let outcome = db
        .finish_rerunnable_close_with_retirement(
            &product,
            &target,
            retirement_proofs(&target),
            "Closed.",
        )
        .await
        .unwrap();
    assert!(
        matches!(outcome, RerunnableCloseFinish::Closed { archived_conversation_ids } if archived_conversation_ids.len() == 2)
    );
    assert!(matches!(
        db.rerunnable_close_target(&product).await.unwrap(),
        RerunnableCloseLookup::History
    ));
    let lifecycle: String = sqlx::query_scalar("SELECT lifecycle FROM work_scopes WHERE id = ?1")
        .bind(target.scopes[0].scope.as_str())
        .fetch_one(db.pool())
        .await
        .unwrap();
    assert_eq!(lifecycle, "retired");
}

#[tokio::test]
async fn aggregate_retirement_rolls_back_after_scope_write() {
    let db = Database::open_in_memory().await.unwrap();
    let (product, target) = continuation_close_fixture(&db, "aggregate-retire-rollback").await;
    sqlx::query("CREATE TRIGGER reject_retirement_outcome BEFORE INSERT ON messages WHEN NEW.message_id LIKE 'close-outcome:%' BEGIN SELECT RAISE(ABORT, 'after retirement'); END")
        .execute(db.pool()).await.unwrap();
    let error = db
        .finish_rerunnable_close_with_retirement(
            &product,
            &target,
            retirement_proofs(&target),
            "Closed.",
        )
        .await
        .unwrap_err();
    assert!(error.to_string().contains("after retirement"));
    let (lifecycle, reason, retired): (String, Option<String>, Option<String>) = sqlx::query_as(
        "SELECT lifecycle, retired_reason, retired_at FROM work_scopes WHERE id = ?1",
    )
    .bind(target.scopes[0].scope.as_str())
    .fetch_one(db.pool())
    .await
    .unwrap();
    assert_eq!(lifecycle, "active");
    assert!(reason.is_none() && retired.is_none());
    assert!(matches!(
        db.rerunnable_close_target(&product).await.unwrap(),
        RerunnableCloseLookup::Open(_)
    ));
    let archived: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM conversations WHERE product_conversation_id = ?1 AND archived = 1",
    )
    .bind(product.as_str())
    .fetch_one(db.pool())
    .await
    .unwrap();
    let outcomes: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM messages WHERE conversation_id = ?1 AND message_id LIKE 'close-outcome:%'").bind(&target.latest_transcript_id).fetch_one(db.pool()).await.unwrap();
    assert_eq!((archived, outcomes), (0, 0));
}

#[tokio::test]
async fn finalization_failure_rolls_back_outcome_archive_and_history() {
    let db = Database::open_in_memory().await.unwrap();
    let product = open_conversation(&db, "close-rollback").await;
    sqlx::query(
        "CREATE TRIGGER reject_close_outcome BEFORE INSERT ON messages
         WHEN NEW.message_id LIKE 'close-outcome:%'
         BEGIN SELECT RAISE(ABORT, 'injected Close outcome failure'); END",
    )
    .execute(db.pool())
    .await
    .unwrap();

    let error = db
        .finish_rerunnable_close(&product, "close-rollback", "Closed.")
        .await
        .unwrap_err();
    assert!(error.to_string().contains("injected Close outcome failure"));
    assert!(
        !db.get_conversation("close-rollback")
            .await
            .unwrap()
            .archived
    );
    assert!(matches!(
        db.rerunnable_close_target(&product).await.unwrap(),
        RerunnableCloseLookup::Open(_)
    ));
    let outcomes: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM messages
         WHERE conversation_id = 'close-rollback' AND message_id LIKE 'close-outcome:%'",
    )
    .fetch_one(db.pool())
    .await
    .unwrap();
    assert_eq!(outcomes, 0);
}

#[tokio::test]
async fn finish_rejects_a_transcript_that_is_no_longer_latest() {
    let db = Database::open_in_memory().await.unwrap();
    let product = open_conversation(&db, "close-stale-latest").await;
    db.update_conversation_state(
        "close-stale-latest",
        &crate::ConvState::ContextExhausted {
            summary: "continue".into(),
        },
    )
    .await
    .unwrap();
    let latest = match db
        .continue_conversation("close-stale-latest")
        .await
        .unwrap()
    {
        crate::ContinueOutcome::Created(conversation) => conversation,
        other @ (crate::ContinueOutcome::AlreadyContinued(_)
        | crate::ContinueOutcome::ParentNotContextExhausted { .. }) => {
            panic!("expected continuation, got {other:?}");
        }
    };

    let error = db
        .finish_rerunnable_close(&product, "close-stale-latest", "Closed.")
        .await
        .unwrap_err();
    assert!(error.to_string().contains("latest transcript changed"));
    assert!(
        !db.get_conversation("close-stale-latest")
            .await
            .unwrap()
            .archived
    );
    assert!(!db.get_conversation(&latest.id).await.unwrap().archived);
    assert!(matches!(
        db.rerunnable_close_target(&product).await.unwrap(),
        RerunnableCloseLookup::Open(_)
    ));
}

#[tokio::test]
async fn finish_archives_every_exact_aggregate_participant() {
    let db = Database::open_in_memory().await.unwrap();
    let product = open_conversation(&db, "close-aggregate").await;
    db.create_conversation(
        "close-same-aggregate",
        "close-same-aggregate",
        "/tmp",
        false,
        Some("close-aggregate"),
        None,
    )
    .await
    .unwrap();

    let result = db
        .finish_rerunnable_close(&product, "close-aggregate", "Closed.")
        .await
        .unwrap();
    assert_eq!(
        result,
        RerunnableCloseFinish::Closed {
            archived_conversation_ids: vec![
                "close-aggregate".to_string(),
                "close-same-aggregate".to_string(),
            ]
        }
    );
    assert!(
        db.get_conversation("close-aggregate")
            .await
            .unwrap()
            .archived
    );
    assert!(
        db.get_conversation("close-same-aggregate")
            .await
            .unwrap()
            .archived
    );
}
