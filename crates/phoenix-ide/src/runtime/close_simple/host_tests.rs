use std::path::{Path, PathBuf};
use std::sync::Arc;

use super::*;
use crate::state_machine::ConvState;

fn run(dir: &Path, args: &[&str]) {
    let output = phoenix_core::git::test_command(&[
        ("user.name", "Phoenix Test"),
        ("user.email", "test@example.invalid"),
        ("commit.gpgsign", "false"),
    ])
    .args(args)
    .current_dir(dir)
    .output()
    .expect("spawn git");
    assert!(
        output.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

struct Harness {
    _tmp: tempfile::TempDir,
    manager: Arc<RuntimeManager>,
    product: ProductConversationId,
    repo: PathBuf,
    worktree: PathBuf,
}

/// An Open conversation whose `WorkScope` owns a detached linked worktree at
/// `<repo>/.phoenix/worktrees/wt`, the layout Phoenix allocates.
async fn harness(id: &str) -> Harness {
    harness_at(id, false).await
}

/// `symlinked`: the conversation records its worktree through a symlink to the
/// repository, so the stored path differs from the realpath Git registers.
async fn harness_at(id: &str, symlinked: bool) -> Harness {
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path().canonicalize().expect("canonical tempdir");
    let repo = root.join("repo");
    std::fs::create_dir(&repo).unwrap();
    run(&repo, &["init", "-q", "-b", "main"]);
    std::fs::write(repo.join(".gitignore"), "target/\n").unwrap();
    run(&repo, &["add", "."]);
    run(&repo, &["commit", "-q", "-m", "init"]);
    let worktree = repo.join(".phoenix/worktrees/wt");
    run(
        &repo,
        &[
            "worktree",
            "add",
            "-q",
            "--detach",
            worktree.to_str().unwrap(),
        ],
    );
    let worktree = if symlinked {
        std::os::unix::fs::symlink(&repo, root.join("repo-link")).unwrap();
        root.join("repo-link/.phoenix/worktrees/wt")
    } else {
        worktree
    };

    let manager = Arc::new(crate::runtime::scope_liveness_tests::test_manager().await);
    let conversation = manager
        .db()
        .create_conversation(id, id, "/tmp", true, None, None)
        .await
        .unwrap();
    let scope = conversation
        .attached_work_scope_id
        .clone()
        .expect("conversation has a WorkScope");
    sqlx::query(
        "UPDATE work_scopes SET environment_kind = 'allocated_worktree', cwd = ?2, worktree_path = ?2
         WHERE id = ?1",
    )
    .bind(scope.as_str())
    .bind(worktree.to_str().unwrap())
    .execute(manager.db().pool())
    .await
    .unwrap();
    Harness {
        _tmp: tmp,
        manager,
        product: conversation.product_conversation_id,
        repo,
        worktree,
    }
}

#[tokio::test]
async fn blocked_close_changes_nothing_then_close_again_succeeds() {
    let h = harness("host-close").await;
    std::fs::create_dir_all(h.worktree.join("target/debug")).unwrap();
    std::fs::write(h.worktree.join("target/debug/out"), "bin").unwrap();

    let result = h
        .manager
        .close_product_conversation("coordinator", &h.product)
        .await
        .unwrap();
    let CloseResult::Blocked { blockers, .. } = result else {
        panic!("expected blocked, got {result:?}");
    };
    assert_eq!(blockers.len(), 1);
    assert_eq!(blockers[0].kind, BlockerKind::Ignored);
    assert_eq!(blockers[0].item, "target/");
    assert!(h.worktree.exists());
    assert!(
        !h.manager
            .db()
            .get_conversation("host-close")
            .await
            .unwrap()
            .archived
    );

    std::fs::remove_dir_all(h.worktree.join("target")).unwrap();
    assert_eq!(
        h.manager
            .close_product_conversation("coordinator", &h.product)
            .await
            .unwrap(),
        CloseResult::Closed {
            deleted_worktrees: 1
        }
    );
    assert!(!h.worktree.exists());
    assert!(!h.repo.join(".git/worktrees/wt").exists());
    assert!(
        h.manager
            .db()
            .get_conversation("host-close")
            .await
            .unwrap()
            .archived
    );
    assert_eq!(
        h.manager
            .close_product_conversation("coordinator", &h.product)
            .await
            .unwrap(),
        CloseResult::AlreadyClosed
    );
}

#[tokio::test]
async fn working_participant_blocks_but_the_caller_does_not() {
    let h = harness("host-busy").await;
    h.manager
        .db()
        .update_conversation_state("host-busy", &ConvState::LlmRequesting { attempt: 1 })
        .await
        .unwrap();
    let result = h
        .manager
        .close_product_conversation("coordinator", &h.product)
        .await
        .unwrap();
    let CloseResult::Blocked { blockers, .. } = result else {
        panic!("expected blocked, got {result:?}");
    };
    assert_eq!(blockers.len(), 1);
    assert_eq!(blockers[0].kind, BlockerKind::ConversationWorking);
    assert!(h.worktree.exists());

    assert_eq!(
        h.manager
            .close_product_conversation("host-busy", &h.product)
            .await
            .unwrap(),
        CloseResult::Closed {
            deleted_worktrees: 1
        }
    );
}

#[tokio::test]
async fn repository_checkout_is_never_a_close_target() {
    let tmp = tempfile::tempdir().unwrap();
    let checkout = tmp.path().join("checkout");
    std::fs::create_dir_all(checkout.join(".git")).unwrap();
    let blocker = worktree_target("scope", &checkout).unwrap_err();
    assert_eq!(blocker.kind, BlockerKind::InspectionIncomplete);
    assert!(blocker.detail.unwrap().contains("not a linked worktree"));
}

#[test]
fn missing_worktree_registration_is_found_in_the_repository() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    let repo = root.join("repo");
    std::fs::create_dir(&repo).unwrap();
    run(&repo, &["init", "-q", "-b", "main"]);
    run(&repo, &["commit", "-q", "--allow-empty", "-m", "init"]);
    let worktree = repo.join(".phoenix/worktrees/gone");
    run(
        &repo,
        &[
            "worktree",
            "add",
            "-q",
            "--detach",
            worktree.to_str().unwrap(),
        ],
    );
    std::fs::remove_dir_all(&worktree).unwrap();
    let target = worktree_target("scope", &worktree).unwrap();
    assert_eq!(target.admin_dir, repo.join(".git/worktrees/gone"));
}

#[tokio::test]
async fn worktree_recorded_through_a_symlink_closes_and_drops_its_registration() {
    let h = harness_at("host-symlink", true).await;
    assert_eq!(
        h.manager
            .close_product_conversation("coordinator", &h.product)
            .await
            .unwrap(),
        CloseResult::Closed {
            deleted_worktrees: 1
        }
    );
    assert!(!h.repo.join(".phoenix/worktrees/wt").exists());
    assert!(!h.repo.join(".git/worktrees/wt").exists());
}

#[tokio::test]
async fn close_waits_for_a_participant_accepting_a_message() {
    let h = harness("host-accepting").await;
    let accepting = h.manager.lock_message_acceptance("host-accepting").await;
    let manager = Arc::clone(&h.manager);
    let product = h.product.clone();
    let close = tokio::spawn(async move {
        manager
            .close_product_conversation("coordinator", &product)
            .await
    });
    // Close takes product admission before participant acceptance, so holding
    // product admission proves it is now waiting on the held acceptance lock.
    while h
        .manager
        .try_lock_product_message_admission(h.product.as_str())
        .await
        .is_some()
    {
        tokio::task::yield_now().await;
    }
    assert!(
        !close.is_finished(),
        "Close must not run while a message is being accepted"
    );
    assert!(h.worktree.exists());
    drop(accepting);
    assert_eq!(
        close.await.unwrap().unwrap(),
        CloseResult::Closed {
            deleted_worktrees: 1
        }
    );
}

#[test]
fn missing_worktree_in_an_unresolvable_repository_is_a_blocker() {
    let tmp = tempfile::tempdir().unwrap();
    let worktree = tmp.path().join("gone/.phoenix/worktrees/wt");
    let blocker = worktree_target("scope", &worktree).unwrap_err();
    assert_eq!(blocker.kind, BlockerKind::InspectionIncomplete);
}

#[tokio::test]
async fn own_agent_closes_its_conversation_through_the_self_close_tool() {
    let h = harness("host-self").await;
    let tool = crate::coordinator_tools::close_conversation::self_close_tool(
        &h.manager,
        h.product.clone(),
    );
    let context = crate::tools::ToolContext::new(
        tokio_util::sync::CancellationToken::new(),
        "host-self".to_string(),
        h.worktree.clone(),
        Arc::new(crate::tools::BrowserSessionManager::default()),
        Arc::new(crate::tools::BashHandleRegistry::new()),
        Arc::new(phoenix_llm::ModelRegistry::new_empty()),
        phoenix_terminal::ActiveTerminals::new(),
        Arc::new(crate::tools::TmuxRegistry::new()),
        None,
        phoenix_core::work_scope::WorkScopeId::parse("self-close-test").unwrap(),
    );
    assert!(tool
        .run(
            serde_json::json!({"product_conversation_id": "other"}),
            context.clone()
        )
        .await
        .output()
        .contains("invalid_input"));
    let output = tool.run(serde_json::json!({}), context).await;
    let value: serde_json::Value = serde_json::from_str(output.output()).unwrap();
    assert_eq!(value["status"], "closed");
    assert!(!h.worktree.exists());
    assert!(
        h.manager
            .db()
            .get_conversation("host-self")
            .await
            .unwrap()
            .archived
    );
}

#[tokio::test]
async fn conversation_still_being_created_blocks_close() {
    let h = harness("host-creating").await;
    sqlx::query(
        "INSERT INTO conversation_creation_jobs (
             id, conversation_id, message_id, status, stage, attempt, generation,
             intent_json, error, accepted_at, provisioning_started_at, completed_at,
             failed_at, cancelled_at, deletion_requested_at, created_at, updated_at
         ) VALUES (
             'host-creating-job', 'host-creating', NULL, 'accepted', 'validate_intent', 0, 0,
             '{}', NULL, '2025-01-01T00:00:00Z', NULL, NULL, NULL, NULL, NULL,
             '2025-01-01T00:00:00Z', '2025-01-01T00:00:00Z'
         )",
    )
    .execute(h.manager.db().pool())
    .await
    .unwrap();
    let result = h
        .manager
        .close_product_conversation("coordinator", &h.product)
        .await
        .unwrap();
    let CloseResult::Blocked { blockers, .. } = result else {
        panic!("expected blocked, got {result:?}");
    };
    assert_eq!(blockers.len(), 1);
    assert_eq!(blockers[0].kind, BlockerKind::ConversationWorking);
    assert!(h.worktree.exists());
    assert!(
        !h.manager
            .db()
            .get_conversation("host-creating")
            .await
            .unwrap()
            .archived
    );
}

/// Leave `id` owning a live accepted Runtime turn.
pub(crate) async fn accept_live_turn(db: &crate::db::Database, id: &str) {
    let payload = phoenix_core::domain::sm_event::PreparedDirectTurnPayload::from_parts(
        phoenix_core::domain::sm_event::SubmittedDirectTurnIdentity {
            origin: phoenix_core::domain::db_schema::InputOrigin::UnknownHistorical,
            text: "go".to_string(),
            images: Vec::new(),
            files: Vec::new(),
            message_id: "stranded".to_string(),
            user_agent: None,
            skill_invocation: None,
            expansion_policy:
                phoenix_core::domain::sm_event::SubmittedDirectTurnExpansionPolicy::LiteralText,
        },
        phoenix_core::domain::sm_event::PreparedDirectTurnDelivery {
            text: "go".to_string(),
            llm_text: None,
            images: Vec::new(),
            files: Vec::new(),
            user_agent: None,
            skill_invocation: None,
        },
    );
    let conversation = phoenix_workflow::ConversationAuthority(id.to_string());
    db.workflow_repository()
        .accept_authoritative_turn(&phoenix_db::workflow::AcceptAuthoritativeTurn {
            client_key: phoenix_workflow::ClientTurnKey::new("stranded").unwrap(),
            prepared: phoenix_workflow::PreparedTurn::from_exact_payload(
                &conversation,
                payload.to_exact_bytes().unwrap(),
            ),
            disposition: phoenix_workflow::AcceptedDisposition::Runtime,
            accepted_at: phoenix_workflow::Timestamp(1),
        })
        .await
        .established()
        .unwrap()
        .unwrap();
}

#[tokio::test]
async fn live_turn_blocks_close_until_its_conversation_is_terminal() {
    let h = harness("host-stranded").await;
    accept_live_turn(h.manager.db(), "host-stranded").await;
    let result = h
        .manager
        .close_product_conversation("coordinator", &h.product)
        .await
        .unwrap();
    let CloseResult::Blocked { blockers, .. } = result else {
        panic!("expected blocked, got {result:?}");
    };
    assert_eq!(blockers[0].kind, BlockerKind::ConversationWorking);

    h.manager
        .db()
        .update_conversation_state("host-stranded", &ConvState::Terminal)
        .await
        .unwrap();
    assert_eq!(
        h.manager
            .close_product_conversation("coordinator", &h.product)
            .await
            .unwrap(),
        CloseResult::Closed {
            deleted_worktrees: 1
        }
    );
}
