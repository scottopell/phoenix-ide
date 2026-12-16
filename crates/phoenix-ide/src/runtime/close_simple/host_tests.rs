#[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
#[test]
fn fixture_refuses_without_scope_exclusion() {
    assert!(matches!(
        super::require_fixture_scope_exclusion(),
        Err(super::CloseError::Storage(_))
    ));
}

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

fn fixture_registration(admin: &Path) -> crate::db::ProjectManagedRegistrationWitness {
    crate::db::ProjectManagedRegistrationWitness::new(
        admin.file_name().unwrap().to_str().unwrap().into(),
        crate::db::project_root_capture::DirectoryIdentity::observe(admin).unwrap(),
    )
    .unwrap()
}

#[test]
fn managed_plan_retains_shared_repository_lock_through_refusal() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let repo = root.join("repo");
    std::fs::create_dir(&repo).unwrap();
    run(&repo, &["init", "-q"]);
    run(&repo, &["commit", "--allow-empty", "-qm", "base"]);
    let oid = crate::git_ops::run_git_for_test(&repo, &["rev-parse", "HEAD"]).unwrap();
    let scope = WorkScopeId::new();
    let mut targets = Vec::new();
    for ordinal in [7, 2] {
        let destination = root.join(format!("checkout-{ordinal}"));
        run(
            &repo,
            &["worktree", "add", "--detach", destination.to_str().unwrap()],
        );
        let admin =
            crate::git_ops::run_git_for_test(&destination, &["rev-parse", "--absolute-git-dir"])
                .unwrap();
        let token = format!("owner-{ordinal}");
        std::fs::write(
            Path::new(admin.trim()).join("phoenix-product-creation-owner"),
            &token,
        )
        .unwrap();
        targets.push(ManagedCloseTarget {
            scope: scope.clone(),
            ordinal,
            witness: ProjectManagedRetirementTarget {
                repository: repo.to_str().unwrap().into(),
                destination: destination.to_str().unwrap().into(),
                oid: oid.trim().into(),
                token,
                registration: Some(fixture_registration(Path::new(admin.trim()))),
                identity: crate::db::project_root_capture::DirectoryIdentity::observe(&destination)
                    .unwrap(),
            },
        });
    }

    let plan = ValidatedManagedPlan::acquire(targets).unwrap();
    let witnesses = plan.fresh_retirement_witnesses().unwrap();
    assert_eq!(witnesses.len(), 2);
    for witness in &witnesses {
        assert_eq!(witness.scope, scope);
        assert_eq!(
            witness.backlink,
            format!("{}/.git", witness.root.destination)
        );
        assert_eq!(
            witness.admin_identity,
            crate::db::project_root_capture::DirectoryIdentity::observe(&witness.admin).unwrap()
        );
        assert!(!witness.guard.exists());
    }
    std::fs::create_dir(&witnesses[0].guard).unwrap();
    assert!(plan.fresh_retirement_witnesses().is_err());
    std::fs::remove_dir(&witnesses[0].guard).unwrap();
    let blockers = plan.retirement_blockers();
    assert_eq!(blockers.len(), 2);
    for (blocker, ordinal) in blockers.iter().zip([7, 2]) {
        assert_eq!(blocker.scope, scope.as_str());
        assert_eq!(
            Path::new(&blocker.item),
            root.join(format!("checkout-{ordinal}"))
        );
        assert!(blocker
            .detail
            .as_ref()
            .unwrap()
            .contains(&format!("ordinal {ordinal} cannot be retired safely")));
    }
    let contender = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(repo.join(".git/phoenix-creation.lock"))
        .unwrap();
    assert_eq!(
        fs2::FileExt::try_lock_exclusive(&contender)
            .unwrap_err()
            .kind(),
        std::io::ErrorKind::WouldBlock
    );
    drop(plan);
    fs2::FileExt::try_lock_exclusive(&contender).unwrap();
}

#[allow(dead_code)]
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

/// Inputs from the real Project creation/publication path. This test entry accepts
/// the published identity rather than manufacturing product/job rows.
#[allow(dead_code)]
pub(crate) struct PublishedMixedProjectCloseFixture {
    pub manager: Arc<RuntimeManager>,
    pub request_id: String,
    pub product: ProductConversationId,
    pub managed_checkout: PathBuf,
    pub shared_content: Vec<(PathBuf, Vec<u8>)>,
}

/// Close a Project produced by the real creation/publication flow and assert that
/// only its registered managed checkout is removed. Shared content and durable
/// Project composition/retirement inventory remain intact.
#[allow(dead_code)]
#[allow(clippy::too_many_lines)]
pub(crate) async fn close_published_mixed_project(
    fixture: PublishedMixedProjectCloseFixture,
) -> CloseResult {
    let db = fixture.manager.db();
    let publication_count: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM product_creation_jobs job
         JOIN product_creation_projects project USING (request_id)
         WHERE job.request_id = ?1 AND job.status = 'published'
           AND job.published_product_id = ?2
           AND job.published_conversation_id IS NOT NULL",
    )
    .bind(&fixture.request_id)
    .bind(fixture.product.as_str())
    .fetch_one(db.pool())
    .await
    .expect("read actual Project publication receipt");
    assert_eq!(
        publication_count, 1,
        "fixture must come from real publication"
    );

    let managed_count: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM project_workspace_plan_roots
         WHERE request_id = ?1 AND managed_checkout_path = ?2",
    )
    .bind(&fixture.request_id)
    .bind(fixture.managed_checkout.to_string_lossy().as_ref())
    .fetch_one(db.pool())
    .await
    .expect("read Project managed-checkout plan");
    assert_eq!(
        managed_count, 1,
        "Close target must be the exact planned checkout"
    );
    let managed_ordinal: i64 = sqlx::query_scalar(
        "SELECT ordinal FROM project_workspace_plan_roots
         WHERE request_id = ?1 AND managed_checkout_path = ?2",
    )
    .bind(&fixture.request_id)
    .bind(fixture.managed_checkout.to_string_lossy().as_ref())
    .fetch_one(db.pool())
    .await
    .expect("read exact managed-root ordinal");
    let managed_retirement = db
        .project_managed_retirement_target(&fixture.request_id, managed_ordinal)
        .await
        .expect("read typed managed-retirement witness")
        .expect("published managed root has a durable retirement witness");
    let close_snapshot = db
        .rerunnable_close_target(&fixture.product)
        .await
        .expect("read exact rerunnable Close snapshot");
    let crate::db::RerunnableCloseLookup::Open(close_snapshot) = close_snapshot else {
        panic!("published Project must be open before Close");
    };
    assert!(
        close_snapshot.scopes.iter().any(|scope| {
            scope.managed_roots.iter().any(|(ordinal, witness)| {
                *ordinal == managed_ordinal && witness == &managed_retirement
            })
        }),
        "Close snapshot must bind the exact ordinal and retirement witness to its scope"
    );
    let target = worktree_target("published-project", &fixture.managed_checkout)
        .expect("planned managed checkout must be a registered linked worktree");
    assert!(
        target.admin_dir.is_some(),
        "managed checkout must be Git-registered"
    );

    let links_before: Vec<(i64, String, String, String, String, String)> = sqlx::query_as(
        "SELECT ordinal, entry_path, target_path, link_device, link_file, link_birth
         FROM project_workspace_composition_link_receipts
         WHERE request_id = ?1 ORDER BY ordinal",
    )
    .bind(&fixture.request_id)
    .fetch_all(db.pool())
    .await
    .expect("read Project composition link receipts");
    assert!(
        links_before.len() >= 2,
        "fixture must contain mixed-root composition links"
    );

    let retirement_inventory_before: Vec<(String, i64, String)> = sqlx::query_as(
        "SELECT roots.work_scope_id, roots.ordinal, roots.request_id
         FROM project_managed_scope_roots roots
         JOIN project_managed_scope_bindings binding USING (work_scope_id, request_id)
         WHERE binding.product_conversation_id = ?1
         ORDER BY roots.work_scope_id, roots.ordinal",
    )
    .bind(fixture.product.as_str())
    .fetch_all(db.pool())
    .await
    .expect("read current Project retirement inventory");
    assert!(
        !retirement_inventory_before.is_empty(),
        "fixture needs managed retirement inventory"
    );
    assert!(
        !fixture.shared_content.is_empty(),
        "fixture must identify shared content or unrelated occupants to preserve"
    );
    let managed_checkout = fixture
        .managed_checkout
        .canonicalize()
        .expect("managed checkout exists before Close");
    for (path, expected) in &fixture.shared_content {
        let preserved_path = path
            .canonicalize()
            .expect("shared content or unrelated occupant exists before Close");
        assert!(
            !preserved_path.starts_with(&managed_checkout),
            "preservation sentinel must not be inside the managed checkout"
        );
        assert_eq!(
            std::fs::read(path).expect("read shared fixture content"),
            *expected
        );
    }
    let result = fixture
        .manager
        .close_product_conversation("host-project-close-test", &fixture.product)
        .await
        .expect("close actual published Project");
    assert!(
        matches!(result, CloseResult::Blocked { .. }),
        "published mixed Project retirement must refuse without durable admin identity"
    );
    assert!(
        fixture.managed_checkout.is_dir(),
        "refusal must preserve the managed checkout"
    );
    assert!(
        target
            .admin_dir
            .as_ref()
            .is_some_and(|admin| admin.is_dir()),
        "refusal must preserve the exact checkout's Git registration"
    );
    assert!(
        matches!(
            db.rerunnable_close_target(&fixture.product)
                .await
                .expect("reload published Project after refusal"),
            crate::db::RerunnableCloseLookup::Open(_)
        ),
        "refusal must not move the Project to History"
    );
    for (path, expected) in &fixture.shared_content {
        assert_eq!(
            std::fs::read(path).expect("shared content must survive Close"),
            *expected
        );
    }

    let links_after: Vec<(i64, String, String, String, String, String)> = sqlx::query_as(
        "SELECT ordinal, entry_path, target_path, link_device, link_file, link_birth
         FROM project_workspace_composition_link_receipts
         WHERE request_id = ?1 ORDER BY ordinal",
    )
    .bind(&fixture.request_id)
    .fetch_all(db.pool())
    .await
    .expect("composition receipts survive Close");
    assert_eq!(links_after, links_before);
    let retirement_inventory_after: Vec<(String, i64, String)> = sqlx::query_as(
        "SELECT roots.work_scope_id, roots.ordinal, roots.request_id
         FROM project_managed_scope_roots roots
         JOIN project_managed_scope_bindings binding USING (work_scope_id, request_id)
         WHERE binding.product_conversation_id = ?1
         ORDER BY roots.work_scope_id, roots.ordinal",
    )
    .bind(fixture.product.as_str())
    .fetch_all(db.pool())
    .await
    .expect("Project retirement inventory survives Close");
    assert_eq!(retirement_inventory_after, retirement_inventory_before);
    result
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
    assert_eq!(target.admin_dir, Some(repo.join(".git/worktrees/gone")));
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

#[tokio::test]
async fn close_succeeds_when_worktree_and_owning_repository_were_deleted() {
    let h = harness("host-deleted-repo").await;
    h.manager
        .db()
        .update_conversation_state("host-deleted-repo", &ConvState::Terminal)
        .await
        .unwrap();
    std::fs::remove_dir_all(&h.repo).unwrap();
    assert!(!h.repo.exists());
    assert!(!h.worktree.exists());

    assert_eq!(
        h.manager
            .close_product_conversation("coordinator", &h.product)
            .await
            .unwrap(),
        CloseResult::Closed {
            deleted_worktrees: 0
        }
    );
    assert!(
        h.manager
            .db()
            .get_conversation("host-deleted-repo")
            .await
            .unwrap()
            .archived
    );
    let lifecycle: String = sqlx::query_scalar(
        "SELECT lifecycle FROM work_scopes WHERE id = (
            SELECT work_scope_id FROM conversations WHERE id = 'host-deleted-repo'
        )",
    )
    .fetch_one(h.manager.db().pool())
    .await
    .unwrap();
    assert_eq!(lifecycle, "retired");
    assert_eq!(
        h.manager
            .close_product_conversation("coordinator", &h.product)
            .await
            .unwrap(),
        CloseResult::AlreadyClosed
    );
}

#[tokio::test]
async fn missing_worktree_with_pruned_registration_in_existing_repo_closes() {
    let h = harness("host-pruned-missing").await;
    std::fs::remove_dir_all(&h.worktree).unwrap();
    run(&h.repo, &["worktree", "prune"]);
    assert!(!h.repo.join(".git/worktrees/wt").exists());

    assert_eq!(
        h.manager
            .close_product_conversation("coordinator", &h.product)
            .await
            .unwrap(),
        CloseResult::Closed {
            deleted_worktrees: 0
        }
    );
}

#[tokio::test]
async fn missing_worktree_in_existing_repo_with_unreachable_head_still_blocks() {
    let h = harness("host-unreachable-missing").await;
    std::fs::write(h.worktree.join("notes.txt"), "unpushed work\n").unwrap();
    run(&h.worktree, &["add", "notes.txt"]);
    run(&h.worktree, &["commit", "-q", "-m", "detached commit"]);
    let head_output = phoenix_core::git::test_command(&[])
        .args(["rev-parse", "HEAD"])
        .current_dir(&h.worktree)
        .output()
        .unwrap();
    assert!(head_output.status.success());
    let head = String::from_utf8_lossy(&head_output.stdout)
        .trim()
        .to_string();

    std::fs::remove_dir_all(&h.worktree).unwrap();
    assert!(h.repo.exists());
    assert!(!h.worktree.exists());

    let result = h
        .manager
        .close_product_conversation("coordinator", &h.product)
        .await
        .unwrap();
    let CloseResult::Blocked { blockers, .. } = result else {
        panic!("expected blocked, got {result:?}");
    };
    assert_eq!(blockers.len(), 1);
    assert_eq!(blockers[0].kind, BlockerKind::UnreachableCommit);
    assert_eq!(blockers[0].item, head);
    assert!(h.repo.join(".git/worktrees/wt").exists());
    assert!(
        !h.manager
            .db()
            .get_conversation("host-unreachable-missing")
            .await
            .unwrap()
            .archived
    );
}

#[test]
fn missing_worktree_in_existing_non_git_directory_fails_closed() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("not-a-repo");
    std::fs::create_dir(&repo).unwrap();
    let worktree = repo.join(".phoenix/worktrees/wt");
    let blocker = worktree_target("scope", &worktree).unwrap_err();
    assert_eq!(blocker.kind, BlockerKind::InspectionIncomplete);
}

#[test]
fn missing_worktree_in_non_git_subdir_of_ancestor_repo_fails_closed() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    let outer = root.join("outer");
    std::fs::create_dir(&outer).unwrap();
    run(&outer, &["init", "-q", "-b", "main"]);
    let sub = outer.join("sub");
    std::fs::create_dir(&sub).unwrap();
    let worktree = sub.join(".phoenix/worktrees/wt");
    let blocker = worktree_target("scope", &worktree).unwrap_err();
    assert_eq!(blocker.kind, BlockerKind::InspectionIncomplete);
    assert!(blocker
        .detail
        .as_deref()
        .unwrap_or_default()
        .contains("not a Git repository root"));
}

#[test]
fn missing_worktree_in_regular_file_repository_fails_closed() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("file-repo");
    std::fs::write(&repo, "not a directory").unwrap();
    let worktree = repo.join(".phoenix/worktrees/wt");
    let blocker = worktree_target("scope", &worktree).unwrap_err();
    assert_eq!(blocker.kind, BlockerKind::InspectionIncomplete);
}

#[cfg(unix)]
#[test]
fn missing_worktree_in_dangling_symlink_repository_fails_closed() {
    let tmp = tempfile::tempdir().unwrap();
    let repo_link = tmp.path().join("repo-link");
    std::os::unix::fs::symlink(tmp.path().join("deleted-target"), &repo_link).unwrap();
    let worktree = repo_link.join(".phoenix/worktrees/wt");
    let blocker = worktree_target("scope", &worktree).unwrap_err();
    assert_eq!(blocker.kind, BlockerKind::InspectionIncomplete);
}

#[test]
fn missing_worktree_outside_phoenix_layout_fails_closed() {
    let tmp = tempfile::tempdir().unwrap();
    let worktree = tmp.path().join("gone/custom/path/wt");
    let blocker = worktree_target("scope", &worktree).unwrap_err();
    assert_eq!(blocker.kind, BlockerKind::InspectionIncomplete);
    assert!(blocker
        .detail
        .as_deref()
        .unwrap_or_default()
        .contains("not under a Phoenix worktree layout"));
}

#[cfg(unix)]
#[test]
fn missing_worktree_in_unreadable_repository_fails_closed() {
    use std::os::unix::fs::PermissionsExt as _;

    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("locked-repo");
    std::fs::create_dir(&repo).unwrap();
    std::fs::set_permissions(&repo, std::fs::Permissions::from_mode(0o000)).unwrap();

    let dac_override = std::fs::read_dir(&repo).is_ok();
    if !dac_override {
        let worktree = repo.join(".phoenix/worktrees/wt");
        let blocker = worktree_target("scope", &worktree).unwrap_err();
        assert_eq!(blocker.kind, BlockerKind::InspectionIncomplete);
    }

    std::fs::set_permissions(&repo, std::fs::Permissions::from_mode(0o700)).unwrap();
}

#[cfg(unix)]
#[test]
fn missing_worktree_under_unreadable_repository_parent_fails_closed() {
    use std::os::unix::fs::PermissionsExt as _;

    let tmp = tempfile::tempdir().unwrap();
    let parent = tmp.path().join("locked-parent");
    let repo = parent.join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    std::fs::set_permissions(&parent, std::fs::Permissions::from_mode(0o000)).unwrap();

    let dac_override = repo.symlink_metadata().is_ok();
    if !dac_override {
        let worktree = repo.join(".phoenix/worktrees/wt");
        let blocker = worktree_target("scope", &worktree).unwrap_err();
        assert_eq!(blocker.kind, BlockerKind::InspectionIncomplete);
    }

    std::fs::set_permissions(&parent, std::fs::Permissions::from_mode(0o700)).unwrap();
}

#[cfg(unix)]
#[test]
fn missing_worktree_with_unreadable_registration_gitdir_fails_closed() {
    use std::os::unix::fs::PermissionsExt as _;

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
    let gitdir_file = repo.join(".git/worktrees/gone/gitdir");
    std::fs::set_permissions(&gitdir_file, std::fs::Permissions::from_mode(0o000)).unwrap();

    let dac_override = std::fs::read(&gitdir_file).is_ok();
    if !dac_override {
        let blocker = worktree_target("scope", &worktree).unwrap_err();
        assert_eq!(blocker.kind, BlockerKind::InspectionIncomplete);
    }

    std::fs::set_permissions(&gitdir_file, std::fs::Permissions::from_mode(0o600)).unwrap();
}

#[test]
fn existing_worktree_without_dot_git_fails_closed() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    let repo = root.join("repo");
    std::fs::create_dir(&repo).unwrap();
    run(&repo, &["init", "-q", "-b", "main"]);
    run(&repo, &["commit", "-q", "--allow-empty", "-m", "init"]);
    let worktree = repo.join(".phoenix/worktrees/broken");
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
    std::fs::remove_file(worktree.join(".git")).unwrap();
    let blocker = worktree_target("scope", &worktree).unwrap_err();
    assert_eq!(blocker.kind, BlockerKind::InspectionIncomplete);
    assert!(blocker
        .detail
        .as_deref()
        .unwrap_or_default()
        .contains("not a linked worktree"));
}

#[test]
fn missing_worktree_registration_is_found_under_bare_repo_common_dir() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    let seed = root.join("seed");
    std::fs::create_dir(&seed).unwrap();
    run(&seed, &["init", "-q", "-b", "main"]);
    run(&seed, &["commit", "-q", "--allow-empty", "-m", "init"]);

    let bare = root.join("repo.git");
    run(
        &root,
        &[
            "clone",
            "-q",
            "--bare",
            seed.to_str().unwrap(),
            bare.to_str().unwrap(),
        ],
    );
    let worktree = bare.join(".phoenix/worktrees/gone");
    run(
        &bare,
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
    assert_eq!(target.admin_dir, Some(bare.join("worktrees/gone")));
}

#[tokio::test]
async fn occupied_original_with_non_worktree_dir_reports_retirement_path_occupied() {
    let h = harness("host-occupied-ret").await;
    let retirement = h.worktree.parent().unwrap().join(".wt.closing");
    std::fs::rename(&h.worktree, &retirement).unwrap();
    std::fs::create_dir(&h.worktree).unwrap();

    let result = h
        .manager
        .close_product_conversation("coordinator", &h.product)
        .await
        .unwrap();
    let CloseResult::Blocked { blockers, .. } = result else {
        panic!("expected blocked, got {result:?}");
    };
    assert!(
        blockers.iter().any(|b| {
            b.kind == BlockerKind::RetirementPathOccupied
                && b.item == retirement.display().to_string()
        }),
        "expected RetirementPathOccupied naming retirement path; got {blockers:?}"
    );
    assert!(
        blockers.iter().any(|b| {
            b.kind == BlockerKind::InspectionIncomplete
                && b.item == h.worktree.display().to_string()
        }),
        "expected InspectionIncomplete for non-worktree occupant; got {blockers:?}"
    );
    assert!(retirement.join(".git").exists(), "retirement untouched");
    assert!(h.worktree.exists(), "occupant untouched");
}

#[tokio::test]
async fn relative_worktree_gitdir_drops_registration_on_close() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    let repo = root.join("repo");
    std::fs::create_dir(&repo).unwrap();
    run(&repo, &["init", "-q", "-b", "main"]);
    run(&repo, &["commit", "-q", "--allow-empty", "-m", "init"]);
    let worktree = repo.join(".phoenix/worktrees/relwt");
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
    // Write Git 2.48+ relative worktree pointers directly so the test exercises
    // relative gitdir handling even on hosts running older Git versions.
    std::fs::write(
        worktree.join(".git"),
        "gitdir: ../../../.git/worktrees/relwt\n",
    )
    .unwrap();
    std::fs::write(
        repo.join(".git/worktrees/relwt/gitdir"),
        "../../../.phoenix/worktrees/relwt/.git\n",
    )
    .unwrap();

    let manager = Arc::new(crate::runtime::scope_liveness_tests::test_manager().await);
    let conversation = manager
        .db()
        .create_conversation("host-rel", "host-rel", "/tmp", true, None, None)
        .await
        .unwrap();
    let scope = conversation.attached_work_scope_id.clone().unwrap();
    sqlx::query(
        "UPDATE work_scopes SET environment_kind = 'allocated_worktree', cwd = ?2, worktree_path = ?2
         WHERE id = ?1",
    )
    .bind(scope.as_str())
    .bind(worktree.to_str().unwrap())
    .execute(manager.db().pool())
    .await
    .unwrap();

    assert_eq!(
        manager
            .close_product_conversation("coordinator", &conversation.product_conversation_id)
            .await
            .unwrap(),
        CloseResult::Closed {
            deleted_worktrees: 1
        }
    );
    assert!(!worktree.exists());
    assert!(
        !repo.join(".git/worktrees/relwt").exists(),
        "relative gitdir registration must be removed on Close"
    );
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

#[cfg(any(target_os = "linux", target_os = "macos"))]
pub(crate) struct FixtureBashSeal {
    registry: Arc<phoenix_tools::bash::BashHandleRegistry>,
    fences: Vec<(
        ResourceScopeKey,
        phoenix_tools::bash::registry::BashTeardownFence,
    )>,
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[derive(Clone)]
pub(crate) struct FixtureBashCheckpoints {
    pub before_effect: Arc<tokio::sync::Semaphore>,
    pub release_effect: Arc<tokio::sync::Semaphore>,
    pub before_finalizer: Arc<tokio::sync::Semaphore>,
    pub release_finalizer: Arc<tokio::sync::Semaphore>,
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
async fn fixture_acquire_bash_scopes(
    registry: Arc<phoenix_tools::bash::BashHandleRegistry>,
    scopes: impl IntoIterator<Item = ResourceScopeKey>,
) -> Result<FixtureBashSeal, String> {
    let mut fences: Vec<(
        ResourceScopeKey,
        phoenix_tools::bash::registry::BashTeardownFence,
    )> = Vec::new();
    for key in scopes {
        if let Some(fence) = registry.try_begin_teardown(&key).await {
            fences.push((key, fence));
        } else {
            let mut superseded = false;
            for (held_key, held_fence) in &fences {
                if !registry
                    .reopen_spawn_admission(held_key, held_fence.generation())
                    .await
                {
                    superseded = true;
                }
            }
            return Err(if superseded {
                "fixture Bash admission already sealed; an acquired generation was superseded"
                    .into()
            } else {
                "fixture Bash admission already sealed; earlier seals rolled back".into()
            });
        }
    }
    Ok(FixtureBashSeal { registry, fences })
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[tokio::test]
async fn fixture_rolls_back_partial_bash_seal_acquisition() {
    let registry = Arc::new(phoenix_tools::bash::BashHandleRegistry::new());
    let first = ResourceScopeKey::Work(WorkScopeId::new());
    let second = ResourceScopeKey::Work(WorkScopeId::new());
    let other_fence = registry.try_begin_teardown(&second).await.unwrap();
    let result =
        fixture_acquire_bash_scopes(registry.clone(), [first.clone(), second.clone()]).await;
    assert!(matches!(result, Err(error) if error.contains("earlier seals rolled back")));
    assert!(registry
        .reserve_spawn_for_controller(&first, &first)
        .await
        .is_ok());
    assert!(matches!(
        registry
            .reserve_spawn_for_controller(&second, &second)
            .await,
        Err(phoenix_tools::bash::BashHandleError::SpawnFenced)
    ));
    assert!(other_fence.is_current().await);
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
impl RuntimeManager {
    pub(crate) async fn fixture_acquire_bash_seal(
        &self,
        db: &crate::db::Database,
        product: &ProductConversationId,
    ) -> Result<FixtureBashSeal, String> {
        let target = match db
            .rerunnable_close_target(product)
            .await
            .map_err(|e| e.to_string())?
        {
            RerunnableCloseLookup::Open(target) => target,
            RerunnableCloseLookup::History => {
                return Err("fixture product is already in History".into())
            }
        };
        fixture_acquire_bash_scopes(
            self.bash_handles().clone(),
            target
                .scopes
                .into_iter()
                .map(|scope| ResourceScopeKey::Work(scope.scope)),
        )
        .await
    }

    pub(crate) async fn fixture_interrupt_managed_close(
        self: &Arc<Self>,
        db: &crate::db::Database,
        product: &ProductConversationId,
        temp: &tempfile::TempDir,
        seal: &FixtureBashSeal,
    ) -> Result<(), String> {
        self.fixture_drive_managed_close(db, product, temp, false, seal, None)
            .await
    }

    pub(crate) async fn fixture_continue_managed_close(
        self: &Arc<Self>,
        db: &crate::db::Database,
        product: &ProductConversationId,
        temp: &tempfile::TempDir,
        seal: &FixtureBashSeal,
    ) -> Result<(), String> {
        self.fixture_drive_managed_close(db, product, temp, true, seal, None)
            .await
    }

    pub(crate) async fn fixture_qualify_bash_managed_close(
        self: &Arc<Self>,
        db: &crate::db::Database,
        product: &ProductConversationId,
        temp: &tempfile::TempDir,
        moved: bool,
        seal: &FixtureBashSeal,
        checkpoints: &FixtureBashCheckpoints,
    ) -> Result<(), String> {
        self.fixture_drive_managed_close(db, product, temp, moved, seal, Some(checkpoints))
            .await
    }

    #[allow(clippy::too_many_lines, clippy::too_many_arguments)]
    async fn fixture_drive_managed_close(
        self: &Arc<Self>,
        db: &crate::db::Database,
        product: &ProductConversationId,
        temp: &tempfile::TempDir,
        moved: bool,
        seal: &FixtureBashSeal,
        checkpoints: Option<&FixtureBashCheckpoints>,
    ) -> Result<(), String> {
        let gate = self.conversation_admission(product.as_str()).await;
        let _serialized = gate.lock().await;
        let _messages = self.lock_product_message_admission(product.as_str()).await;
        let target = match db
            .rerunnable_close_target(product)
            .await
            .map_err(|e| e.to_string())?
        {
            RerunnableCloseLookup::Open(target) => target,
            RerunnableCloseLookup::History => {
                return Err("fixture product is already in History".into())
            }
        };
        if !target.creating_ids.is_empty() {
            return Err("fixture has creating participants".into());
        }
        let mut ids = target.participant_ids.clone();
        ids.sort();
        let mut acceptance = Vec::with_capacity(ids.len());
        for id in &ids {
            acceptance.push(self.lock_message_acceptance(id).await);
        }
        let participants = self
            .close_participants(&target)
            .await
            .map_err(|e| e.to_string())?;
        if !self
            .working_participants(&participants, "")
            .await
            .map_err(|e| e.to_string())?
            .is_empty()
        {
            return Err("fixture has working participants".into());
        }
        let targets: Vec<_> = target
            .scopes
            .iter()
            .flat_map(|scope| {
                scope
                    .managed_roots
                    .iter()
                    .map(|(ordinal, witness)| ManagedCloseTarget {
                        scope: scope.scope.clone(),
                        ordinal: *ordinal,
                        witness: witness.clone(),
                    })
            })
            .collect();
        if targets.len() != 1
            || target
                .scopes
                .iter()
                .any(|scope| scope.managed_roots.is_empty() && scope.worktree_path.is_some())
        {
            return Err("fixture requires exactly one managed root and no other worktree".into());
        }
        if target.scopes.len() != seal.fences.len()
            || !Arc::ptr_eq(self.bash_handles(), &seal.registry)
            || target.scopes.iter().any(|scope| {
                !seal
                    .fences
                    .iter()
                    .any(|(key, _)| *key == ResourceScopeKey::Work(scope.scope.clone()))
            })
        {
            return Err("fixture Bash seal does not own these WorkScopes".into());
        }
        for (_, fence) in &seal.fences {
            if !fence.is_current().await {
                return Err("fixture Bash seal was superseded".into());
            }
        }
        let result = async {
            if let Some(checkpoints) = checkpoints {
                checkpoints.before_effect.add_permits(1);
                checkpoints.release_effect.acquire().await.unwrap().forget();
            }
            for (_, fence) in &seal.fences {
                if !fence.is_current().await {
                    return Err("fixture Bash seal was superseded before effect".into());
                }
            }
            self.fixture_runtime_proofs(&target).await?;
            let temp = temp.path().to_path_buf();
            let (plan, receipt) = tokio::task::spawn_blocking(move || -> Result<_, String> {
                let processes = fresh_effect::IdleFixture::default();
                if moved {
                    let plan = ValidatedManagedPlan::acquire_moved_state(targets)
                        .map_err(|e| format!("{e:?}"))?;
                    let receipt = fixture_retirement::continue_moved(&plan, &temp, &processes)
                        .map_err(|e| e.error.to_string())?;
                    Ok((plan, Some(receipt)))
                } else {
                    let plan =
                        ValidatedManagedPlan::acquire(targets).map_err(|e| format!("{e:?}"))?;
                    match fixture_retirement::interrupt_after_checked_rename(
                        &plan, &temp, &processes,
                    ) {
                        Err(failure)
                            if failure.effect_possible
                                && failure.error.to_string()
                                    == "injected interruption after checked rename" =>
                        {
                            Ok((plan, None))
                        }
                        Err(failure) => Err(failure.error.to_string()),
                        Ok(_) => Err("fixture interruption unexpectedly returned a receipt".into()),
                    }
                }
            })
            .await
            .map_err(|e| e.to_string())??;
            if let Some(receipt) = receipt {
                if let Some(checkpoints) = checkpoints {
                    checkpoints.before_finalizer.add_permits(1);
                    checkpoints
                        .release_finalizer
                        .acquire()
                        .await
                        .unwrap()
                        .forget();
                }
                for (_, fence) in &seal.fences {
                    if !fence.is_current().await {
                        return Err("fixture Bash seal was superseded before finalizer".into());
                    }
                }
                let proofs = self.fixture_runtime_proofs(&target).await?;
                let finish = db
                    .finish_rerunnable_close_with_managed_receipts_for_fixture(
                        product,
                        &target,
                        proofs,
                        &[receipt],
                        &closed_message(1),
                    )
                    .await
                    .map_err(|e| e.to_string())?;
                if !matches!(finish, RerunnableCloseFinish::Closed { .. }) {
                    return Err("fixture product entered History before finalization".into());
                }
            }
            drop(plan);
            Ok(())
        }
        .await;
        drop(acceptance);
        result
    }

    async fn fixture_runtime_proofs(
        &self,
        target: &RerunnableCloseTarget,
    ) -> Result<Vec<WorkScopeRetirementPrecondition>, String> {
        let mut proofs = Vec::with_capacity(target.scopes.len());
        for scope in &target.scopes {
            let key = ResourceScopeKey::Work(scope.scope.clone());
            let inventory = phoenix_tools::work_scope_inventory::assemble_inventory(
                &key,
                None,
                true,
                self.bash_handles(),
                self.tmux_registry(),
                self.browser_sessions(),
            )
            .await;
            if self.terminals.get(&key).is_some()
                || inventory.bash.iter().any(|handle| handle.state.is_live())
                || inventory
                    .tmux
                    .is_some_and(|tmux| tmux.status != TmuxServerStatus::Gone)
                || inventory
                    .browser
                    .is_some_and(|browser| browser.state != BrowserSessionLiveness::TornDown)
            {
                return Err(format!(
                    "fixture runtime resource remains live in WorkScope {}",
                    scope.scope
                ));
            }
            proofs.push(
                WorkScopeRetirementPrecondition::after_runtime_inventory_found_no_live_resource(
                    scope.scope.clone(),
                ),
            );
        }
        Ok(proofs)
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
mod fresh_effect {
    use super::*;
    use std::cell::Cell;

    // The private fixture assumes no competing teardown or non-Bash admission; inventory is not a fence.
    #[derive(Default)]
    pub(super) struct IdleFixture(Cell<bool>);
    impl OwnedProcesses for IdleFixture {
        fn running(&self) -> Vec<RunningOwnedProcess> {
            Vec::new()
        }
        fn stop_all(&self) -> Result<(), String> {
            self.0.set(true);
            Ok(())
        }
    }

    struct Case {
        temp: tempfile::TempDir,
        checkout: PathBuf,
        admin: PathBuf,
        guard: PathBuf,
        shared: PathBuf,
        scope: WorkScopeId,
        witness: ProjectManagedRetirementTarget,
    }
    impl Case {
        fn new(depth: usize) -> Self {
            let temp = tempfile::tempdir().unwrap();
            let home = temp.path().canonicalize().unwrap();
            let repo = home.join("repo");
            std::fs::create_dir(&repo).unwrap();
            run(&repo, &["init", "-q", "-b", "main"]);
            let shared = home.join("shared");
            std::fs::create_dir(&shared).unwrap();
            std::fs::write(shared.join("keep"), b"shared").unwrap();
            let mut nested = repo.clone();
            for _ in 0..depth {
                nested.push("d");
            }
            std::fs::create_dir_all(&nested).unwrap();
            std::os::unix::fs::symlink(&shared, nested.join("shared-link")).unwrap();
            std::fs::write(nested.join("tracked"), b"nested").unwrap();
            run(&repo, &["add", "."]);
            run(&repo, &["commit", "-qm", "base"]);
            let checkout = home.join("managed");
            run(
                &repo,
                &["worktree", "add", "--detach", checkout.to_str().unwrap()],
            );
            let other = home.join("other");
            run(
                &repo,
                &["worktree", "add", "--detach", other.to_str().unwrap()],
            );
            let admin = repo.join(".git/worktrees/managed");
            let token = "fixture-owner";
            std::fs::write(admin.join("phoenix-product-creation-owner"), token).unwrap();
            let witness = ProjectManagedRetirementTarget {
                repository: repo.to_str().unwrap().into(),
                destination: checkout.to_str().unwrap().into(),
                oid: crate::git_ops::run_git_for_test(&repo, &["rev-parse", "HEAD"])
                    .unwrap()
                    .trim()
                    .into(),
                token: token.into(),
                registration: Some(fixture_registration(&admin)),
                identity: crate::db::project_root_capture::DirectoryIdentity::observe(&checkout)
                    .unwrap(),
            };
            Self {
                temp,
                checkout,
                admin,
                guard: home.join(".managed.closing"),
                shared,
                scope: WorkScopeId::new(),
                witness,
            }
        }
        fn targets(&self) -> Vec<ManagedCloseTarget> {
            vec![ManagedCloseTarget {
                scope: self.scope.clone(),
                ordinal: 7,
                witness: self.witness.clone(),
            }]
        }
        fn plan(&self) -> Result<ValidatedManagedPlan, Blocker> {
            ValidatedManagedPlan::acquire(self.targets())
        }
        fn moved_plan(&self) -> Result<ValidatedManagedPlan, Blocker> {
            ValidatedManagedPlan::acquire_moved_state(self.targets())
        }
    }

    #[test]
    fn interrupted_managed_registration_identity_is_unverifiable() {
        let case = Case::new(0);
        let failure = {
            let plan = case.plan().unwrap();
            fixture_retirement::interrupt_after_checked_rename(
                &plan,
                case.temp.path(),
                &IdleFixture::default(),
            )
            .err()
            .expect("injected interruption must fail")
        };
        assert!(failure.effect_possible);
        assert_eq!(
            failure.error.to_string(),
            "injected interruption after checked rename"
        );
        assert!(!case.checkout.exists());
        assert!(case.guard.is_dir() && case.admin.is_dir());
        assert!(
            case.plan().is_err(),
            "fresh inspection must refuse the interrupted path"
        );
        assert!(case.guard.is_dir() && case.admin.is_dir());
        assert_eq!(std::fs::read(case.shared.join("keep")).unwrap(), b"shared");
    }

    #[test]
    fn moved_state_reacquires_locks_and_requires_original_admin_identity() {
        fn copy_tree(source: &Path, destination: &Path) {
            let metadata = std::fs::symlink_metadata(source).unwrap();
            assert!(!metadata.file_type().is_symlink());
            if metadata.is_dir() {
                std::fs::create_dir(destination).unwrap();
                for entry in std::fs::read_dir(source).unwrap() {
                    let entry = entry.unwrap();
                    copy_tree(&entry.path(), &destination.join(entry.file_name()));
                }
            } else {
                assert!(metadata.is_file());
                std::fs::copy(source, destination).unwrap();
            }
            std::fs::set_permissions(destination, metadata.permissions()).unwrap();
            let copy_metadata = std::fs::metadata(destination).unwrap();
            assert_eq!(metadata.permissions(), copy_metadata.permissions());
            assert_eq!(metadata.is_dir(), copy_metadata.is_dir());
            if metadata.is_file() {
                assert_eq!(metadata.len(), copy_metadata.len());
                assert_eq!(
                    std::fs::read(source).unwrap(),
                    std::fs::read(destination).unwrap()
                );
            }
        }

        let case = Case::new(0);
        {
            let first_attempt = case.plan().unwrap();
            let failure = fixture_retirement::interrupt_after_checked_rename(
                &first_attempt,
                case.temp.path(),
                &IdleFixture::default(),
            )
            .err()
            .expect("injected interruption must fail");
            assert!(failure.effect_possible);
        }
        assert!(!case.checkout.exists());
        assert!(case.guard.is_dir());
        let moved_attempt = case
            .moved_plan()
            .expect("exact moved checkout/admin pair is reobserved");
        drop(moved_attempt);

        let displaced = case.admin.with_file_name("admin-displaced");
        std::fs::rename(&case.admin, &displaced).unwrap();
        copy_tree(&displaced, &case.admin);
        let replacement_attempt = case.moved_plan();
        assert!(
            replacement_attempt.is_err(),
            "replacement admin identity must refuse before effects"
        );
        assert!(case.guard.is_dir());
        assert!(case.admin.is_dir());
        assert!(displaced.is_dir());
        assert_eq!(std::fs::read(case.shared.join("keep")).unwrap(), b"shared");
    }

    #[test]
    fn moved_continuation_reuses_checked_removal_and_receipt() {
        let case = Case::new(3);
        {
            let plan = case.plan().unwrap();
            assert!(
                fixture_retirement::interrupt_after_checked_rename(
                    &plan,
                    case.temp.path(),
                    &IdleFixture::default(),
                )
                .err()
                .expect("interruption after checked rename must fail")
                .effect_possible
            );
        }
        let plan = case.moved_plan().unwrap();
        let receipt =
            fixture_retirement::continue_moved(&plan, case.temp.path(), &IdleFixture::default())
                .unwrap();
        assert_eq!(receipt.scope, case.scope);
        assert_eq!(receipt.ordinal, 7);
        assert_eq!(receipt.witness, case.witness);
        assert!(!case.checkout.exists());
        assert!(!case.guard.exists());
        assert!(!case.admin.exists());
        assert_eq!(std::fs::read(case.shared.join("keep")).unwrap(), b"shared");
    }

    #[test]
    fn moved_continuation_revalidates_after_plan_acquisition() {
        let case = Case::new(0);
        {
            let plan = case.plan().unwrap();
            fixture_retirement::interrupt_after_checked_rename(
                &plan,
                case.temp.path(),
                &IdleFixture::default(),
            )
            .err()
            .expect("interruption after checked rename must fail");
        }
        let plan = case.moved_plan().unwrap();
        let displaced = case.admin.with_file_name("displaced");
        std::fs::rename(&case.admin, &displaced).unwrap();
        let failure =
            fixture_retirement::continue_moved(&plan, case.temp.path(), &IdleFixture::default())
                .err()
                .expect("relocated admin must refuse continuation");
        assert!(!failure.effect_possible);
        assert!(case.guard.is_dir());
        assert!(displaced.is_dir());
    }

    #[test]
    fn moved_continuation_refuses_stale_or_aliased_sibling_registration_before_deletion() {
        for alias in [false, true] {
            let case = Case::new(0);
            {
                let plan = case.plan().unwrap();
                fixture_retirement::interrupt_after_checked_rename(
                    &plan,
                    case.temp.path(),
                    &IdleFixture::default(),
                )
                .err()
                .expect("interruption after checked rename must fail");
            }
            let plan = case.moved_plan().unwrap();
            let home = case.checkout.parent().unwrap();
            let other = home.join("other");
            let registration = home.join("repo/.git/worktrees/other/gitdir");
            let bad_root = if alias {
                let path = home.join("other-alias");
                std::os::unix::fs::symlink(&other, &path).unwrap();
                path
            } else {
                home.join("missing-sibling")
            };
            std::fs::write(
                &registration,
                format!("{}\n", bad_root.join(".git").display()),
            )
            .unwrap();
            let failure = fixture_retirement::continue_moved(
                &plan,
                case.temp.path(),
                &IdleFixture::default(),
            )
            .err()
            .expect("invalid sibling registration must refuse continuation");
            assert!(!failure.effect_possible);
            assert!(!case.checkout.exists());
            assert!(case.guard.is_dir() && case.admin.is_dir() && other.is_dir());
            assert_eq!(std::fs::read(case.shared.join("keep")).unwrap(), b"shared");
        }
    }

    #[test]
    fn moved_state_rejects_relocated_admin_and_symlink_aliases() {
        let case = Case::new(0);
        {
            let plan = case.plan().unwrap();
            fixture_retirement::interrupt_after_checked_rename(
                &plan,
                case.temp.path(),
                &IdleFixture::default(),
            )
            .err()
            .expect("injected interruption must fail");
        }
        let displaced = case.admin.with_file_name("relocated");
        std::fs::rename(&case.admin, &displaced).unwrap();
        std::fs::write(
            case.guard.join(".git"),
            format!("gitdir: {}\n", displaced.display()),
        )
        .unwrap();
        assert!(
            case.moved_plan().is_err(),
            "same inode at a different name must be rejected"
        );
        std::os::unix::fs::symlink(&displaced, &case.admin).unwrap();
        std::fs::write(
            case.guard.join(".git"),
            format!("gitdir: {}\n", case.admin.display()),
        )
        .unwrap();
        assert!(case.moved_plan().is_err(), "admin symlink must be rejected");
        std::fs::remove_file(&case.admin).unwrap();
        std::fs::rename(&displaced, &case.admin).unwrap();
        drop(
            case.moved_plan()
                .expect("restored original slot must validate"),
        );
        let worktrees = case.admin.parent().unwrap();
        let alias = worktrees.join("..").join("worktrees").join("managed");
        std::fs::write(
            case.guard.join(".git"),
            format!("gitdir: {}\n", alias.display()),
        )
        .unwrap();
        assert!(case.moved_plan().is_err(), "lexical alias must be rejected");
        std::fs::write(
            case.guard.join(".git"),
            format!("gitdir: {}\n", case.admin.display()),
        )
        .unwrap();
        let moved_worktrees = worktrees.with_file_name("worktrees-relocated");
        std::fs::rename(worktrees, &moved_worktrees).unwrap();
        std::os::unix::fs::symlink(&moved_worktrees, worktrees).unwrap();
        assert!(
            case.moved_plan().is_err(),
            "worktrees symlink must be rejected"
        );
        assert!(case.guard.is_dir());
        assert!(moved_worktrees.join("managed").is_dir());
        assert_eq!(std::fs::read(case.shared.join("keep")).unwrap(), b"shared");
    }

    #[test]
    fn fresh_effect_removes_only_checked_trees_then_yields_exact_receipt() {
        let case = Case::new(3);
        let plan = case.plan().unwrap();
        assert_eq!(plan.retirement_blockers().len(), 1); // normal managed Close still refuses
        let idle = IdleFixture::default();
        let receipt = fixture_retirement::retire_fresh(&plan, case.temp.path(), &idle).unwrap();
        assert!(idle.0.get());
        assert_eq!(
            (receipt.scope, receipt.ordinal, receipt.witness),
            (case.scope.clone(), 7, case.witness.clone())
        );
        for gone in [&case.checkout, &case.guard, &case.admin] {
            assert_eq!(
                gone.symlink_metadata().unwrap_err().kind(),
                std::io::ErrorKind::NotFound
            );
        }
        assert_eq!(std::fs::read(case.shared.join("keep")).unwrap(), b"shared");
        assert!(!case.temp.path().join(".managed-close-intent").exists());
        assert!(case.admin.with_file_name("other").join("HEAD").is_file());
        assert!(case.plan().is_err(), "absence cannot yield another receipt");
    }

    #[test]
    fn checkout_removal_failure_keeps_exact_registration() {
        // The real recursive remover refuses a tree past its depth limit.
        let case = Case::new(50);
        let before = std::fs::read(case.admin.join("gitdir")).unwrap();
        let registration =
            crate::db::project_root_capture::DirectoryIdentity::observe(&case.admin).unwrap();
        let result = fixture_retirement::retire_fresh(
            &case.plan().unwrap(),
            case.temp.path(),
            &IdleFixture::default(),
        );
        let failure = result.err().unwrap();
        assert!(failure.effect_possible);
        assert!(failure.error.to_string().contains("fixture tree too deep"));
        assert!(case.guard.is_dir());
        assert!(!case.checkout.exists());
        assert!(!case.temp.path().join(".managed-close-intent").exists());
        assert_eq!(
            crate::db::project_root_capture::DirectoryIdentity::observe(&case.admin).unwrap(),
            registration
        );
        assert_eq!(std::fs::read(case.admin.join("gitdir")).unwrap(), before);
        assert!(case.admin.join("phoenix-product-creation-owner").is_file());
        assert!(
            case.plan().is_err(),
            "no adoption of a partially removed guard"
        );
    }

    #[test]
    fn arbitrary_preexisting_close_intent_is_ignored_and_preserved() {
        let case = Case::new(1);
        let intent = case.temp.path().join(".managed-close-intent");
        let contents = b"arbitrary stale data; not a retirement authority";
        std::fs::write(&intent, contents).unwrap();

        let receipt = fixture_retirement::retire_fresh(
            &case.plan().unwrap(),
            case.temp.path(),
            &IdleFixture::default(),
        )
        .unwrap();

        assert_eq!(
            (receipt.scope, receipt.ordinal, receipt.witness),
            (case.scope.clone(), 7, case.witness.clone())
        );
        assert_eq!(std::fs::read(&intent).unwrap(), contents);
        assert!(
            case.plan().is_err(),
            "the marker cannot authorize another receipt"
        );
    }

    #[test]
    fn occupied_guard_or_dirty_checkout_never_reaches_removal() {
        let case = Case::new(1);
        let plan = case.plan().unwrap();
        std::os::unix::fs::symlink("missing", &case.guard).unwrap();
        let Err(failure) =
            fixture_retirement::retire_fresh(&plan, case.temp.path(), &IdleFixture::default())
        else {
            panic!("occupied guard must refuse before the effect");
        };
        assert!(!failure.effect_possible);
        assert_eq!(case.guard.read_link().unwrap(), Path::new("missing"));
        std::fs::remove_file(&case.guard).unwrap();
        drop(plan);
        std::fs::write(case.checkout.join("private-note"), b"work").unwrap();
        let idle = IdleFixture::default();
        assert!(
            fixture_retirement::retire_fresh(&case.plan().unwrap(), case.temp.path(), &idle)
                .is_err()
        );
        assert!(!idle.0.get(), "dirty check precedes stop");
        assert!(case.checkout.join("private-note").is_file());
        assert!(case.admin.join("gitdir").is_file());
    }
}

#[test]
fn fixture_teardown_rejects_stale_fence_outcome() {
    use phoenix_tools::bash::registry::{BashRetirementOutcome, CascadeBashReport};

    let stale = BashRetirementOutcome::StaleGeneration(CascadeBashReport::default());
    assert!(super::fixture_teardown_report(stale).is_err());

    let retired = BashRetirementOutcome::Retired(CascadeBashReport::default());
    assert!(super::fixture_teardown_report(retired).is_ok());
}
