use super::*;
use phoenix_workflow::{AttemptId, EffectId, Generation, ProcessIncarnation, Version, WorkflowId};
use sqlx::SqlitePool;

async fn fixture() -> (WorkflowRepository, SqlitePool, LocalAttemptAuthority) {
    fixture_with_pool(SqlitePool::connect("sqlite::memory:").await.unwrap()).await
}

async fn fixture_with_pool(
    pool: SqlitePool,
) -> (WorkflowRepository, SqlitePool, LocalAttemptAuthority) {
    sqlx::raw_sql(r"
        CREATE TABLE durable_turns (turn_id INTEGER, workflow_id INTEGER, conversation_id TEXT, generation INTEGER, owns_conversation INTEGER, terminal_kind TEXT, canonical_message_id TEXT);
        CREATE TABLE conversations (id TEXT, product_conversation_id TEXT);
        CREATE TABLE product_conversations (id TEXT, kind TEXT, ordinary_lifecycle TEXT);
        CREATE TABLE private_project_followup_turns (turn_id INTEGER);
        CREATE TABLE product_creation_jobs (request_id TEXT, published_conversation_id TEXT, status TEXT);
        CREATE TABLE managed_project_members (request_id TEXT);
        CREATE TABLE product_creation_projects (request_id TEXT, git_policy TEXT);
        CREATE TABLE project_supplied_preparations (request_id TEXT, destination TEXT, directory_identity TEXT, custody_destination TEXT, custody_identity TEXT);
        CREATE TABLE valid_project_workspace_bindings (request_id TEXT);
        CREATE TABLE project_parent_first_preparations (request_id TEXT, destination TEXT, directory_identity TEXT, checkout_is_root INTEGER NOT NULL DEFAULT 0, custody_identity TEXT);
        CREATE TABLE product_creation_project_root_starts (request_id TEXT, ordinal INTEGER, reservation_id TEXT);
        CREATE TABLE product_creation_project_roots (request_id TEXT, ordinal INTEGER, kind TEXT, resolved_path TEXT, checkout_identity TEXT);
        CREATE TABLE product_creation_resource_reservations (id TEXT, request_id TEXT, status TEXT, resource_identity TEXT);
        CREATE TABLE product_creation_project_physical_evidence (reservation_id TEXT, checkout_identity TEXT);
        CREATE TABLE workflow_receipts (workflow_id INTEGER, effect_id INTEGER, attempt_id INTEGER, generation INTEGER, declared_workflow_version INTEGER, process_incarnation INTEGER);
        CREATE TABLE workflow_deliveries (workflow_id INTEGER, effect_id INTEGER, accepted_by_transition_id INTEGER, status TEXT, runtime_acceptance_status TEXT);
        CREATE TABLE workflow_transitions (workflow_id INTEGER, transition_id INTEGER);
        CREATE TABLE messages (conversation_id TEXT, message_id TEXT, message_type TEXT, sequence_id INTEGER);
        CREATE TABLE steering_messages (conversation_id TEXT);
        INSERT INTO durable_turns VALUES (1, 2, 'conv', 3, 1, NULL, 'msg');
        INSERT INTO conversations VALUES ('conv', 'product');
        INSERT INTO product_conversations VALUES ('product', 'ordinary', 'open');
        INSERT INTO private_project_followup_turns VALUES (1);
        INSERT INTO product_creation_jobs VALUES ('request', 'conv', 'published');
        INSERT INTO managed_project_members VALUES ('request');
        INSERT INTO product_creation_projects VALUES ('request', 'managed');
        INSERT INTO project_parent_first_preparations (request_id, destination, directory_identity) VALUES ('request', '/workspace', 'workspace-identity');
        INSERT INTO product_creation_project_root_starts VALUES ('request', 1, 'root');
        INSERT INTO product_creation_project_roots (request_id, ordinal, kind) VALUES ('request', 1, 'git_checkout');
        INSERT INTO product_creation_resource_reservations VALUES ('root', 'request', 'present', '/checkout');
        INSERT INTO product_creation_project_physical_evidence VALUES ('root', 'identity');
        INSERT INTO workflow_receipts VALUES (2, 4, 5, 3, 6, 7);
        INSERT INTO workflow_deliveries VALUES (2, 4, 2, 'Accepted', 'Accepted');
        INSERT INTO workflow_transitions VALUES (2, 2);
        INSERT INTO messages VALUES ('conv', 'msg', 'user', 1);
    ").execute(&pool).await.unwrap();
    sqlx::raw_sql(include_str!(
        "../../migrations/managed_direct_turn_file_effects.sql"
    ))
    .execute(&pool)
    .await
    .unwrap();
    sqlx::raw_sql(include_str!(
        "../../migrations/managed_direct_turn_edits.sql"
    ))
    .execute(&pool)
    .await
    .unwrap();
    let authority = LocalAttemptAuthority {
        workflow_id: WorkflowId(2),
        declared_workflow_version: Version(6),
        generation: Generation(3),
        effect_id: EffectId(4),
        attempt_id: AttemptId(5),
        process_incarnation: ProcessIncarnation(7),
    };
    (WorkflowRepository::new(pool.clone()), pool, authority)
}

fn admission(authority: &LocalAttemptAuthority) -> ManagedFileEffectAdmission<'_> {
    ManagedFileEffectAdmission {
        token: "effect",
        request_id: "request",
        conversation_id: "conv",
        turn_id: TurnAuthorityId(1),
        authority,
        tool_use_id: "call",
        checkout_ordinal: 1,
        checkout_path: "/checkout",
        checkout_identity: "identity",
        leaf_name: "new",
        content_sha256: "0000000000000000000000000000000000000000000000000000000000000000",
        content_length: 0,
    }
}

#[tokio::test]
async fn selected_checkout_admission_rejects_mismatches_and_cross_selector_replay() {
    let (repo, pool, authority) = fixture().await;
    sqlx::raw_sql("INSERT INTO product_creation_project_roots (request_id, ordinal, kind) VALUES ('request', 0, 'git_checkout'), ('request', 2, 'directory'); INSERT INTO product_creation_project_root_starts VALUES ('request', 0, 'first'), ('request', 2, 'shared'); INSERT INTO product_creation_resource_reservations VALUES ('first', 'request', 'present', '/first'), ('shared', 'request', 'present', '/shared'); INSERT INTO product_creation_project_physical_evidence VALUES ('first', 'first-id'), ('shared', 'shared-id');").execute(&pool).await.unwrap();
    let mut selected = admission(&authority);
    selected.checkout_ordinal = 0;
    assert!(!repo.admit_managed_file_effect(&selected).await.unwrap());
    selected.checkout_path = "/first";
    selected.checkout_identity = "first-id";
    assert!(repo.admit_managed_file_effect(&selected).await.unwrap());
    repo.settle_managed_file_effect("effect", ManagedFileEffectOutcome::Created)
        .await
        .unwrap();
    let mut replay = admission(&authority);
    replay.token = "other-effect";
    assert!(!repo.admit_managed_file_effect(&replay).await.unwrap());
    replay.checkout_ordinal = 2;
    replay.checkout_path = "/shared";
    replay.checkout_identity = "shared-id";
    replay.tool_use_id = "another-call";
    assert!(!repo.admit_managed_file_effect(&replay).await.unwrap());
}

#[tokio::test]
async fn selected_checkout_edit_rejects_mismatch_shared_and_cross_selector_replay() {
    let (repo, pool, authority) = fixture().await;
    sqlx::raw_sql("INSERT INTO product_creation_project_roots (request_id, ordinal, kind) VALUES ('request', 0, 'git_checkout'), ('request', 2, 'directory'); INSERT INTO product_creation_project_root_starts VALUES ('request', 0, 'first'), ('request', 2, 'shared'); INSERT INTO product_creation_resource_reservations VALUES ('first', 'request', 'present', '/first'), ('shared', 'request', 'present', '/shared'); INSERT INTO product_creation_project_physical_evidence VALUES ('first', 'first-id'), ('shared', 'shared-id');").execute(&pool).await.unwrap();
    let mut effect = admission(&authority);
    effect.checkout_ordinal = 0;
    let mut edit = ManagedEditAdmission {
        effect,
        custody_workspace: "/workspace",
        custody_workspace_identity: "workspace-identity",
        expected_sha256: "expected",
        expected_length: 3,
    };
    assert!(!repo.admit_managed_edit(&edit).await.unwrap());
    edit.effect.checkout_path = "/first";
    edit.effect.checkout_identity = "first-id";
    assert!(repo.admit_managed_edit(&edit).await.unwrap());
    assert_eq!(
        repo.settle_managed_edit_authoritative("effect", ManagedEditOutcome::Exchanged)
            .await,
        crate::workflow::LocalAuthorityResult::DurableFactEstablished(())
    );
    edit.effect.token = "other-effect";
    edit.effect.checkout_ordinal = 1;
    edit.effect.checkout_path = "/checkout";
    edit.effect.checkout_identity = "identity";
    assert!(!repo.admit_managed_edit(&edit).await.unwrap());
    edit.effect.checkout_ordinal = 2;
    edit.effect.checkout_path = "/shared";
    edit.effect.checkout_identity = "shared-id";
    edit.effect.tool_use_id = "another-call";
    assert!(!repo.admit_managed_edit(&edit).await.unwrap());
}

#[tokio::test]
async fn checkout_root_edit_requires_the_distinct_settled_custody() {
    let (repo, pool, authority) = fixture().await;
    sqlx::query("UPDATE project_parent_first_preparations SET destination='/checkout', directory_identity='identity', checkout_is_root=1, custody_identity='private'")
        .execute(&pool).await.unwrap();
    let mut edit = ManagedEditAdmission {
        effect: admission(&authority),
        custody_workspace: "/checkout",
        custody_workspace_identity: "identity",
        expected_sha256: "expected",
        expected_length: 3,
    };
    assert!(!repo.admit_managed_edit(&edit).await.unwrap());
    edit.custody_workspace = "/checkout-custody";
    edit.custody_workspace_identity = "replacement";
    assert!(!repo.admit_managed_edit(&edit).await.unwrap());
    edit.custody_workspace_identity = "private";
    assert!(repo.admit_managed_edit(&edit).await.unwrap());
    let persisted: (String, String) = sqlx::query_as("SELECT custody_workspace,custody_workspace_identity FROM managed_direct_turn_edits WHERE effect_token='effect'")
        .fetch_one(&pool).await.unwrap();
    assert_eq!(persisted, ("/checkout-custody".into(), "private".into()));
}

#[tokio::test]
async fn admission_requires_exact_current_turn_attempt_and_checkout() {
    let (repo, pool, authority) = fixture().await;
    let mut stale = authority.clone();
    stale.attempt_id = AttemptId(99);
    assert!(!repo
        .admit_managed_file_effect(&admission(&stale))
        .await
        .unwrap());
    let mut wrong = admission(&authority);
    wrong.checkout_identity = "other";
    assert!(!repo.admit_managed_file_effect(&wrong).await.unwrap());
    sqlx::query("UPDATE product_conversations SET ordinary_lifecycle = 'closed'")
        .execute(&pool)
        .await
        .unwrap();
    assert!(!repo
        .admit_managed_file_effect(&admission(&authority))
        .await
        .unwrap());
    sqlx::query("UPDATE product_conversations SET ordinary_lifecycle = 'open'")
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO steering_messages VALUES ('conv')")
        .execute(&pool)
        .await
        .unwrap();
    assert!(!repo
        .admit_managed_file_effect(&admission(&authority))
        .await
        .unwrap());
    sqlx::query("DELETE FROM steering_messages")
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("UPDATE durable_turns SET owns_conversation = 0")
        .execute(&pool)
        .await
        .unwrap();
    assert!(!repo
        .admit_managed_file_effect(&admission(&authority))
        .await
        .unwrap());
    sqlx::query("UPDATE durable_turns SET owns_conversation = 1, terminal_kind = 'cancelled'")
        .execute(&pool)
        .await
        .unwrap();
    assert!(!repo
        .admit_managed_file_effect(&admission(&authority))
        .await
        .unwrap());
    sqlx::query("UPDATE durable_turns SET terminal_kind = NULL")
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO messages VALUES ('conv', 'later', 'user', 2)")
        .execute(&pool)
        .await
        .unwrap();
    assert!(!repo
        .admit_managed_file_effect(&admission(&authority))
        .await
        .unwrap());
    sqlx::query("DELETE FROM messages WHERE message_id = 'later'")
        .execute(&pool)
        .await
        .unwrap();
    assert!(repo
        .admit_managed_file_effect(&admission(&authority))
        .await
        .unwrap());
    assert!(!repo
        .admit_managed_file_effect(&admission(&authority))
        .await
        .unwrap());
}

#[tokio::test]
async fn admitted_effect_fences_replay_until_definite_refusal() {
    let (repo, _pool, authority) = fixture().await;
    assert!(repo
        .admit_managed_file_effect(&admission(&authority))
        .await
        .unwrap());
    let mut retry = admission(&authority);
    retry.token = "retry";
    retry.tool_use_id = "retry-call";
    assert!(!repo.admit_managed_file_effect(&retry).await.unwrap());
    assert!(repo
        .settle_managed_file_effect(
            "effect",
            ManagedFileEffectOutcome::Refused("cancelled before dispatch")
        )
        .await
        .unwrap());
    assert!(!repo
        .admit_managed_file_effect(&admission(&authority))
        .await
        .unwrap());
    assert!(repo.admit_managed_file_effect(&retry).await.unwrap());
    assert!(repo
        .settle_managed_file_effect("retry", ManagedFileEffectOutcome::Uncertain("inspect"))
        .await
        .unwrap());
    let mut other = admission(&authority);
    other.token = "other";
    other.tool_use_id = "other-call";
    other.leaf_name = "other-name";
    assert!(!repo.admit_managed_file_effect(&other).await.unwrap());
}

#[tokio::test]
async fn durable_admission_survives_turn_cancellation_and_attempt_reclaim() {
    let (repo, pool, authority) = fixture().await;
    assert!(repo
        .admit_managed_file_effect(&admission(&authority))
        .await
        .unwrap());
    let mut competing = admission(&authority);
    competing.token = "competing";
    competing.tool_use_id = "competing-call";
    assert!(!repo.admit_managed_file_effect(&competing).await.unwrap());
    sqlx::query("UPDATE durable_turns SET terminal_kind='cancelled', owns_conversation=0")
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("UPDATE workflow_receipts SET attempt_id=99")
        .execute(&pool)
        .await
        .unwrap();
    assert!(!repo.admit_managed_file_effect(&competing).await.unwrap());
    assert!(repo
        .settle_managed_file_effect("effect", ManagedFileEffectOutcome::Created)
        .await
        .unwrap());
    let row: (String,) = sqlx::query_as(
        "SELECT outcome FROM managed_direct_turn_file_effects WHERE effect_token='effect'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(row.0, "created");
}

#[tokio::test]
async fn lost_write_acknowledgements_are_unclassified_and_do_not_enable_replay() {
    use crate::workflow::LocalAuthorityResult::{DurableFactEstablished, DurableFactUnclassified};
    let (repo, _pool, authority) = fixture().await;
    let first = admission(&authority);
    assert!(repo.admit_managed_file_effect(&first).await.unwrap());
    assert_eq!(
        super::classify_managed_admission(Err(crate::DbError::Sqlx(sqlx::Error::PoolClosed))),
        DurableFactUnclassified
    );
    assert_eq!(
        repo.admit_managed_file_effect_authoritative(&first).await,
        DurableFactEstablished(false)
    );
    assert!(repo
        .settle_managed_file_effect("effect", ManagedFileEffectOutcome::Uncertain("partial"))
        .await
        .unwrap());
    assert_eq!(
        super::classify_managed_settlement(Err(crate::DbError::Sqlx(sqlx::Error::PoolClosed))),
        DurableFactUnclassified
    );
    assert_eq!(
        repo.settle_managed_file_effect_authoritative("effect", ManagedFileEffectOutcome::Created)
            .await,
        DurableFactUnclassified
    );
    let mut next = admission(&authority);
    next.token = "next";
    next.tool_use_id = "next-call";
    assert_eq!(
        repo.admit_managed_file_effect_authoritative(&next).await,
        DurableFactEstablished(false)
    );
}

#[tokio::test]
async fn edit_and_create_exclude_each_other_until_definite_settlement() {
    let (repo, _pool, authority) = fixture().await;
    let mut effect = admission(&authority);
    effect.token = "edit";
    effect.tool_use_id = "edit-call";
    let edit = super::ManagedEditAdmission {
        effect,
        custody_workspace: "/workspace",
        custody_workspace_identity: "workspace-identity",
        expected_sha256: "expected",
        expected_length: 3,
    };
    assert!(repo.admit_managed_edit(&edit).await.unwrap());
    assert!(!repo
        .admit_managed_file_effect(&admission(&authority))
        .await
        .unwrap());
    assert_eq!(
        repo.settle_managed_edit_authoritative(
            "edit",
            super::ManagedEditOutcome::Uncertain("unknown")
        )
        .await,
        crate::workflow::LocalAuthorityResult::DurableFactEstablished(())
    );
    assert!(!repo
        .admit_managed_file_effect(&admission(&authority))
        .await
        .unwrap());
}

#[tokio::test]
async fn uncertain_edit_custody_fences_and_remains_discoverable_after_reopen() {
    let file = tempfile::NamedTempFile::new().unwrap();
    let url = format!("sqlite://{}", file.path().display());
    let (repo, pool, authority) = fixture_with_pool(SqlitePool::connect(&url).await.unwrap()).await;
    let mut effect = admission(&authority);
    effect.token = "edit";
    effect.tool_use_id = "edit-call";
    let edit = super::ManagedEditAdmission {
        effect,
        custody_workspace: "/workspace",
        custody_workspace_identity: "workspace-identity",
        expected_sha256: "expected",
        expected_length: 3,
    };
    assert!(repo.admit_managed_edit(&edit).await.unwrap());
    assert_eq!(
        repo.settle_managed_edit_authoritative(
            "edit",
            super::ManagedEditOutcome::Uncertain("staging may remain")
        )
        .await,
        crate::workflow::LocalAuthorityResult::DurableFactEstablished(())
    );
    drop(repo);
    pool.close().await;
    let reopened = SqlitePool::connect(&url).await.unwrap();
    let repo = WorkflowRepository::new(reopened);
    assert_eq!(
        repo.managed_edit_blocker("identity").await.unwrap(),
        Some((
            "edit".to_owned(),
            "/workspace".to_owned(),
            "workspace-identity".to_owned(),
            "uncertain".to_owned(),
        ))
    );
    assert!(!repo
        .admit_managed_file_effect(&admission(&authority))
        .await
        .unwrap());
    let mut next = admission(&authority);
    next.token = "next-edit";
    next.tool_use_id = "next-call";
    assert!(!repo
        .admit_managed_edit(&super::ManagedEditAdmission {
            effect: next,
            custody_workspace: "/workspace",
            custody_workspace_identity: "workspace-identity",
            expected_sha256: "expected",
            expected_length: 3,
        })
        .await
        .unwrap());
}

#[tokio::test]
async fn definitive_edit_refusal_allows_new_effect_and_checks_workspace() {
    let (repo, _pool, authority) = fixture().await;
    let mut effect = admission(&authority);
    effect.token = "edit";
    effect.tool_use_id = "edit-call";
    let mut edit = super::ManagedEditAdmission {
        effect,
        custody_workspace: "/workspace",
        custody_workspace_identity: "wrong",
        expected_sha256: "expected",
        expected_length: 3,
    };
    assert!(!repo.admit_managed_edit(&edit).await.unwrap());
    edit.custody_workspace_identity = "workspace-identity";
    assert!(repo.admit_managed_edit(&edit).await.unwrap());
    assert_eq!(
        repo.settle_managed_edit_authoritative("edit", super::ManagedEditOutcome::Refused("stale"))
            .await,
        crate::workflow::LocalAuthorityResult::DurableFactEstablished(())
    );
    assert!(repo
        .admit_managed_file_effect(&admission(&authority))
        .await
        .unwrap());
}

#[tokio::test]
async fn settled_effect_cannot_replay_as_other_tool_kind() {
    let (repo, _, authority) = fixture().await;
    assert!(repo
        .admit_managed_file_effect(&admission(&authority))
        .await
        .unwrap());
    assert!(repo
        .settle_managed_file_effect("effect", ManagedFileEffectOutcome::Refused("cancelled"))
        .await
        .unwrap());
    let mut effect = admission(&authority);
    effect.token = "edit";
    let edit = ManagedEditAdmission {
        effect,
        custody_workspace: "/workspace",
        custody_workspace_identity: "workspace-identity",
        expected_sha256: "expected",
        expected_length: 3,
    };
    assert!(!repo.admit_managed_edit(&edit).await.unwrap());

    let (repo, _, authority) = fixture().await;
    let mut effect = admission(&authority);
    effect.token = "edit";
    let edit = ManagedEditAdmission {
        effect,
        custody_workspace: "/workspace",
        custody_workspace_identity: "workspace-identity",
        expected_sha256: "expected",
        expected_length: 3,
    };
    assert!(repo.admit_managed_edit(&edit).await.unwrap());
    assert_eq!(
        repo.settle_managed_edit_authoritative("edit", ManagedEditOutcome::Refused("stale"))
            .await,
        crate::workflow::LocalAuthorityResult::DurableFactEstablished(())
    );
    assert!(!repo
        .admit_managed_file_effect(&admission(&authority))
        .await
        .unwrap());
}
