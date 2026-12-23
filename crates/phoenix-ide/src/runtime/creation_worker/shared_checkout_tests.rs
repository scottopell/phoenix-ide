//! "Use this checkout" creation: the selected directory is used as it is and
//! Phoenix owns nothing in it. Every fixture is a throwaway temporary
//! repository.

use super::*;
use crate::db::{
    Database, ProductCreationAcceptOutcome, ProductCreationIntent, ProductCreationOrigin,
    ProductCreationWorkspace,
};
use crate::platform::PlatformCapability;
use crate::runtime::close_simple::CloseResult;
use crate::runtime::RuntimeManager;
use crate::tools::mcp::McpClientManager;
use phoenix_core::llm_language::LlmLanguage;
use phoenix_llm::ModelRegistry;
use std::collections::BTreeMap;

fn manager(db: Database, home: &Path) -> Arc<RuntimeManager> {
    let environment = phoenix_core::runtime_env::PhoenixRuntimeEnvironment::with_root(home);
    let retriever = Arc::new(db.fts_retriever());
    Arc::new(RuntimeManager::new_with_message_retriever_and_runtime_env(
        db,
        Arc::new(ModelRegistry::new_empty()),
        retriever,
        PlatformCapability::None {
            details: "test".to_string(),
        },
        Arc::new(McpClientManager::new()),
        None,
        &environment,
    ))
}

fn git(repo: &Path, args: &[&str]) -> String {
    crate::git_ops::run_git(repo, args).unwrap_or_else(|error| panic!("git {args:?}: {error}"))
}

struct Fixture {
    _directory: tempfile::TempDir,
    repo: PathBuf,
    /// A subdirectory of the checkout: the conversation must keep exactly this path.
    cwd: PathBuf,
}

/// A repository on a non-default branch with a staged change, an unstaged
/// change, an untracked file and an ignored file.
fn dirty_checkout() -> Fixture {
    let directory = tempfile::tempdir().unwrap();
    let repo = directory.path().canonicalize().unwrap();
    for args in [
        vec!["init", "--initial-branch=main"],
        vec!["config", "user.name", "Shared Checkout Test"],
        vec!["config", "user.email", "shared-checkout@example.invalid"],
    ] {
        git(&repo, &args);
    }
    std::fs::create_dir_all(repo.join("pkg/sub")).unwrap();
    std::fs::write(repo.join(".gitignore"), "*.log\n").unwrap();
    std::fs::write(repo.join("tracked.txt"), "original\n").unwrap();
    std::fs::write(repo.join("staged.txt"), "original\n").unwrap();
    std::fs::write(repo.join("pkg/sub/lib.rs"), "fn lib() {}\n").unwrap();
    git(&repo, &["add", "."]);
    git(
        &repo,
        &["-c", "commit.gpgSign=false", "commit", "-m", "base"],
    );
    git(&repo, &["tag", "protected-tag"]);
    git(&repo, &["checkout", "-b", "feature-x"]);
    std::fs::write(repo.join("tracked.txt"), "edited by another agent\n").unwrap();
    std::fs::write(repo.join("staged.txt"), "staged edit\n").unwrap();
    git(&repo, &["add", "staged.txt"]);
    std::fs::write(repo.join("pkg/sub/untracked.md"), "in progress\n").unwrap();
    std::fs::write(repo.join("debug.log"), "ignored\n").unwrap();
    let cwd = repo.join("pkg/sub");
    Fixture {
        _directory: directory,
        repo,
        cwd,
    }
}

#[derive(Debug, PartialEq, Eq)]
struct CheckoutSnapshot {
    files: BTreeMap<String, Vec<u8>>,
    git_state: Vec<String>,
}

fn walk(root: &Path, dir: &Path, files: &mut BTreeMap<String, Vec<u8>>) {
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.file_name().is_some_and(|name| name == ".git") {
            continue;
        }
        if path.is_dir() {
            walk(root, &path, files);
        } else {
            files.insert(
                path.strip_prefix(root)
                    .unwrap()
                    .to_string_lossy()
                    .into_owned(),
                std::fs::read(&path).unwrap(),
            );
        }
    }
}

fn snapshot(repo: &Path) -> CheckoutSnapshot {
    let mut files = BTreeMap::new();
    walk(repo, repo, &mut files);
    let git_state = [
        vec!["symbolic-ref", "HEAD"],
        vec!["rev-parse", "HEAD"],
        vec![
            "for-each-ref",
            "--format=%(refname) %(objectname)",
            "refs/heads",
            "refs/tags",
        ],
        vec![
            "status",
            "--porcelain=v2",
            "--branch",
            "--untracked-files=all",
            "--ignored",
        ],
        vec!["ls-files", "-s"],
        vec!["diff"],
        vec!["diff", "--cached"],
        vec!["stash", "list"],
        vec!["worktree", "list", "--porcelain"],
    ]
    .iter()
    .map(|args| format!("{args:?}\n{}", git(repo, args)))
    .chain([std::fs::read_to_string(repo.join(".git/info/exclude")).unwrap_or_default()])
    .collect();
    CheckoutSnapshot { files, git_state }
}

fn intent(cwd: &Path, workspace: ProductCreationWorkspace) -> ProductCreationIntent {
    ProductCreationIntent {
        access_plan: None,
        origin: ProductCreationOrigin::UserApi,
        cwd: cwd.to_string_lossy().into_owned(),
        objective: "work alongside the other agents".to_string(),
        model: None,
        effort: None,
        llm_language: LlmLanguage::Caveman,
        images: Vec::new(),
        workspace,
    }
}

async fn accept(db: &Database, request_id: &str, intent: &ProductCreationIntent) {
    assert!(matches!(
        db.accept_product_creation(request_id, intent)
            .await
            .unwrap(),
        ProductCreationAcceptOutcome::Accepted(_)
    ));
}

async fn job(db: &Database, request_id: &str) -> crate::db::ProductCreationJobRecord {
    db.get_product_creation_job(request_id)
        .await
        .unwrap()
        .unwrap()
}

async fn environment_kind(db: &Database, conversation_id: &str) -> String {
    sqlx::query_scalar(
        "SELECT e.environment_kind FROM work_scope_environments e
         JOIN conversations c ON c.work_scope_id = e.work_scope_id WHERE c.id = ?1",
    )
    .bind(conversation_id)
    .fetch_one(db.pool())
    .await
    .unwrap()
}

async fn assert_no_git_ownership(db: &Database, request_id: &str) {
    let job = job(db, request_id).await;
    assert!(job.pin_exact_checkout_oid.is_none());
    assert!(job.staging_repo_root.is_none());
    assert!(job.staging_exact_oid.is_none());
    assert!(db
        .get_product_creation_resource_reservations(request_id)
        .await
        .unwrap()
        .is_empty());
}

#[tokio::test]
async fn shared_checkout_publishes_in_the_exact_directory_and_survives_close() {
    let fixture = dirty_checkout();
    let before = snapshot(&fixture.repo);
    let db = Database::open_in_memory().await.unwrap();
    let home = tempfile::tempdir().unwrap();
    let manager = manager(db.clone(), home.path());

    accept(
        &db,
        "shared-1",
        &intent(&fixture.cwd, ProductCreationWorkspace::UseThisCheckout),
    )
    .await;
    // Recovery path: nothing claims the job until the scheduler drains it.
    drain_pending_jobs(&manager).await.unwrap();

    let published = job(&db, "shared-1").await;
    let conversation_id = published.published_conversation_id.clone().unwrap();
    let conversation = db.get_conversation(&conversation_id).await.unwrap();
    assert_eq!(conversation.cwd, fixture.cwd.to_string_lossy());
    assert_eq!(conversation.conv_mode, ConvMode::Direct);
    assert_eq!(environment_kind(&db, &conversation_id).await, "unowned_cwd");
    assert_no_git_ownership(&db, "shared-1").await;
    assert_eq!(
        snapshot(&fixture.repo),
        before,
        "creation changed the checkout"
    );
    assert!(!fixture.repo.join(".phoenix").exists());

    let closed = manager
        .close_product_conversation(&conversation_id, &published.product_conversation_id)
        .await
        .unwrap();
    assert!(
        matches!(
            closed,
            CloseResult::Closed {
                deleted_worktrees: 0
            }
        ),
        "{closed:?}"
    );
    assert!(
        db.get_conversation(&conversation_id)
            .await
            .unwrap()
            .archived
    );
    assert_eq!(
        snapshot(&fixture.repo),
        before,
        "close changed the checkout"
    );
}

#[tokio::test]
async fn retrying_a_shared_request_replays_without_a_second_effect() {
    let fixture = dirty_checkout();
    let before = snapshot(&fixture.repo);
    let db = Database::open_in_memory().await.unwrap();
    let home = tempfile::tempdir().unwrap();
    let manager = manager(db.clone(), home.path());
    let shared = intent(&fixture.cwd, ProductCreationWorkspace::UseThisCheckout);
    accept(&db, "shared-retry", &shared).await;
    drain_pending_jobs(&manager).await.unwrap();
    let first = job(&db, "shared-retry").await;

    assert!(matches!(
        db.accept_product_creation("shared-retry", &shared)
            .await
            .unwrap(),
        ProductCreationAcceptOutcome::Replayed(_)
    ));
    drain_pending_jobs(&manager).await.unwrap();
    assert_eq!(
        job(&db, "shared-retry").await.published_conversation_id,
        first.published_conversation_id
    );
    let published: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM conversations WHERE product_conversation_id = ?1")
            .bind(first.product_conversation_id.as_str())
            .fetch_one(db.pool())
            .await
            .unwrap();
    assert_eq!(published, 1);

    for changed in [
        ProductCreationWorkspace::ManagedWorktree,
        ProductCreationWorkspace::default(),
    ] {
        assert!(matches!(
            db.accept_product_creation("shared-retry", &intent(&fixture.cwd, changed))
                .await
                .unwrap(),
            ProductCreationAcceptOutcome::Conflict
        ));
    }
    assert_eq!(snapshot(&fixture.repo), before);
}

#[tokio::test]
async fn cancelling_a_shared_request_leaves_the_checkout_alone() {
    let fixture = dirty_checkout();
    let before = snapshot(&fixture.repo);
    let db = Database::open_in_memory().await.unwrap();
    let home = tempfile::tempdir().unwrap();
    let manager = manager(db.clone(), home.path());

    // Cancelled before any worker touched it.
    accept(
        &db,
        "shared-cancel-early",
        &intent(&fixture.cwd, ProductCreationWorkspace::UseThisCheckout),
    )
    .await;
    assert!(db
        .cancel_product_creation("shared-cancel-early", phoenix_time::utc_now())
        .await
        .unwrap());
    drain_pending_jobs(&manager).await.unwrap();
    assert!(job(&db, "shared-cancel-early")
        .await
        .published_conversation_id
        .is_none());

    // Cancelled after the aggregate was staged but before objective acceptance.
    accept(
        &db,
        "shared-cancel-late",
        &intent(&fixture.cwd, ProductCreationWorkspace::UseThisCheckout),
    )
    .await;
    let claimed = db
        .claim_product_creation(
            "shared-cancel-late",
            "worker",
            "token",
            phoenix_time::utc_now(),
            chrono::Duration::seconds(30),
        )
        .await
        .unwrap()
        .unwrap();
    let _ = process_claimed_product_creation(&manager, &claimed).await;
    let staged = job(&db, "shared-cancel-late").await;
    if staged.published_conversation_id.is_some() {
        let _ = db
            .cancel_product_creation("shared-cancel-late", phoenix_time::utc_now())
            .await
            .unwrap();
    }
    drain_pending_jobs(&manager).await.unwrap();
    assert_eq!(
        snapshot(&fixture.repo),
        before,
        "cancellation changed the checkout"
    );
    assert!(fixture.cwd.is_dir());
}

#[tokio::test]
async fn shared_checkout_rejects_plain_directory_at_acceptance() {
    let directory = tempfile::tempdir().unwrap();
    let plain = directory.path().canonicalize().unwrap();
    std::fs::write(plain.join("keep.txt"), "mine\n").unwrap();
    let db = Database::open_in_memory().await.unwrap();
    let shared = intent(&plain, ProductCreationWorkspace::UseThisCheckout);

    assert!(db
        .accept_product_creation("shared-plain", &shared)
        .await
        .is_err());
    assert!(db
        .get_product_creation_job("shared-plain")
        .await
        .unwrap()
        .is_none());
    assert_eq!(std::fs::read_dir(&plain).unwrap().count(), 1);
}

#[tokio::test]
async fn shared_checkout_fails_if_checkout_disappears_after_acceptance() {
    let fixture = dirty_checkout();
    let db = Database::open_in_memory().await.unwrap();
    let home = tempfile::tempdir().unwrap();
    let manager = manager(db.clone(), home.path());
    accept(
        &db,
        "shared-disappeared",
        &intent(&fixture.cwd, ProductCreationWorkspace::UseThisCheckout),
    )
    .await;
    let claimed = db
        .claim_product_creation(
            "shared-disappeared",
            "worker",
            "token",
            phoenix_time::utc_now(),
            chrono::Duration::seconds(30),
        )
        .await
        .unwrap()
        .unwrap();
    let git_dir = fixture.repo.join(".git");
    let moved_git_dir = fixture._directory.path().join("saved-git-dir");
    std::fs::rename(&git_dir, &moved_git_dir).unwrap();

    let error = process_claimed_product_creation(&manager, &claimed)
        .await
        .unwrap_err();
    assert!(error.contains("requires a Git checkout"), "{error}");
    assert!(job(&db, "shared-disappeared")
        .await
        .published_conversation_id
        .is_none());
    assert_no_git_ownership(&db, "shared-disappeared").await;
    std::fs::rename(&moved_git_dir, git_dir).unwrap();
}

#[tokio::test]
async fn shared_checkout_keeps_ordinary_path_validation_and_never_creates_directories() {
    let fixture = dirty_checkout();
    let before = snapshot(&fixture.repo);
    let db = Database::open_in_memory().await.unwrap();
    let link = fixture.repo.with_extension("link");
    std::os::unix::fs::symlink(&fixture.repo, &link).unwrap();
    let missing = fixture.repo.join("not-created-yet");
    let home = tempfile::tempdir().unwrap();
    let manager = manager(db.clone(), home.path());
    accept(
        &db,
        "shared-symlink",
        &intent(&link, ProductCreationWorkspace::UseThisCheckout),
    )
    .await;
    let claimed = db
        .claim_product_creation(
            "shared-symlink",
            "worker",
            "token",
            phoenix_time::utc_now(),
            chrono::Duration::seconds(30),
        )
        .await
        .unwrap()
        .unwrap();
    assert!(process_claimed_product_creation(&manager, &claimed)
        .await
        .is_err());
    assert!(job(&db, "shared-symlink")
        .await
        .published_conversation_id
        .is_none());
    assert_no_git_ownership(&db, "shared-symlink").await;
    assert!(db
        .accept_product_creation(
            "shared-missing",
            &intent(&missing, ProductCreationWorkspace::UseThisCheckout)
        )
        .await
        .is_err());
    assert!(db
        .get_product_creation_job("shared-missing")
        .await
        .unwrap()
        .is_none());
    assert!(!missing.exists());
    std::fs::remove_file(&link).unwrap();
    assert_eq!(snapshot(&fixture.repo), before);
}

#[tokio::test]
async fn shared_and_managed_conversations_coexist_and_close_independently() {
    let fixture = dirty_checkout();
    let db = Database::open_in_memory().await.unwrap();
    let home = tempfile::tempdir().unwrap();
    let manager = manager(db.clone(), home.path());
    let shared = intent(&fixture.cwd, ProductCreationWorkspace::UseThisCheckout);
    accept(&db, "shared-a", &shared).await;
    accept(&db, "shared-b", &shared).await;
    accept(
        &db,
        "managed",
        &intent(&fixture.repo, ProductCreationWorkspace::ManagedWorktree),
    )
    .await;
    let before_close = snapshot(&fixture.repo);
    drain_pending_jobs(&manager).await.unwrap();

    let mut published = Vec::new();
    for request in ["shared-a", "shared-b", "managed"] {
        let job = job(&db, request).await;
        let conversation = db
            .get_conversation(job.published_conversation_id.as_ref().unwrap())
            .await
            .unwrap();
        published.push((job, conversation));
    }
    let scopes: std::collections::BTreeSet<_> = published
        .iter()
        .map(|(_, conversation)| conversation.attached_work_scope_id.clone().unwrap())
        .collect();
    assert_eq!(scopes.len(), 3, "each conversation has its own work scope");
    let (managed_job, managed_conversation) = &published[2];
    assert_eq!(managed_conversation.conv_mode.label(), "Product");
    let managed_worktree = PathBuf::from(&managed_conversation.cwd);
    assert_eq!(
        managed_worktree,
        manager
            .runtime_home()
            .canonicalize()
            .unwrap()
            .join("Developer/Phoenix")
            .join(managed_job.product_conversation_id.as_str())
            .join("checkout")
    );
    assert!(managed_worktree.is_dir());
    assert_eq!(published[0].1.cwd, published[1].1.cwd);
    assert_eq!(published[0].1.cwd, fixture.cwd.to_string_lossy());

    let closed = manager
        .close_product_conversation(&published[0].1.id, &published[0].0.product_conversation_id)
        .await
        .unwrap();
    assert!(
        matches!(
            closed,
            CloseResult::Closed {
                deleted_worktrees: 0
            }
        ),
        "{closed:?}"
    );
    assert!(
        !db.get_conversation(&published[1].1.id)
            .await
            .unwrap()
            .archived
    );
    assert!(
        managed_worktree.is_dir(),
        "closing a shared conversation kept the worktree"
    );

    let closed = manager
        .close_product_conversation(
            &managed_conversation.id,
            &managed_job.product_conversation_id,
        )
        .await
        .unwrap();
    assert!(
        matches!(
            closed,
            CloseResult::Closed {
                deleted_worktrees: 1
            }
        ),
        "{closed:?}"
    );
    assert!(!managed_worktree.exists());
    assert!(fixture.cwd.is_dir());
    let after = snapshot(&fixture.repo);
    assert_eq!(after.files, before_close.files);
    assert_eq!(
        git(
            &fixture.repo,
            &[
                "status",
                "--porcelain=v2",
                "--branch",
                "--untracked-files=all"
            ]
        ),
        git_status_of(&before_close),
    );
}

fn git_status_of(snapshot: &CheckoutSnapshot) -> String {
    let marker = "[\"status\", \"--porcelain=v2\", \"--branch\", \"--untracked-files=all\", \"--ignored\"]\n";
    let entry = snapshot
        .git_state
        .iter()
        .find(|entry| entry.starts_with(marker))
        .unwrap();
    entry
        .strip_prefix(marker)
        .unwrap()
        .lines()
        .filter(|line| !line.starts_with("! "))
        .collect::<Vec<_>>()
        .join("\n")
}

#[tokio::test]
async fn managed_siblings_have_distinct_external_checkouts() {
    let fixture = dirty_checkout();
    let db = Database::open_in_memory().await.unwrap();
    let home = tempfile::tempdir().unwrap();
    let manager = manager(db.clone(), home.path());
    let creation_intent = intent(&fixture.repo, ProductCreationWorkspace::ManagedWorktree);
    accept(&db, "sibling-one", &creation_intent).await;
    accept(&db, "sibling-two", &creation_intent).await;
    drain_pending_jobs(&manager).await.unwrap();
    let first = job(&db, "sibling-one").await;
    let second = job(&db, "sibling-two").await;
    let first_conversation = db
        .get_conversation(first.published_conversation_id.as_ref().unwrap())
        .await
        .unwrap();
    let second_conversation = db
        .get_conversation(second.published_conversation_id.as_ref().unwrap())
        .await
        .unwrap();
    let root = home
        .path()
        .canonicalize()
        .unwrap()
        .join("Developer/Phoenix");
    let first_path = root
        .join(first.product_conversation_id.as_str())
        .join("checkout");
    let second_path = root
        .join(second.product_conversation_id.as_str())
        .join("checkout");
    assert_ne!(first_path, second_path);
    assert_eq!(Path::new(&first_conversation.cwd), first_path);
    assert_eq!(Path::new(&second_conversation.cwd), second_path);
    std::fs::write(first_path.join("sibling-only"), b"one").unwrap();
    assert!(!second_path.join("sibling-only").exists());
    assert!(!fixture.repo.join("sibling-only").exists());
}

#[tokio::test]
async fn default_workspace_still_allocates_a_managed_worktree() {
    let fixture = dirty_checkout();
    std::fs::write(
        fixture.repo.join(".git/info/exclude"),
        b"existing-rule\n\xff\xfe",
    )
    .unwrap();
    let before = snapshot(&fixture.repo);
    let index_before = std::fs::read(fixture.repo.join(".git/index")).unwrap();
    let exclude_before = std::fs::read(fixture.repo.join(".git/info/exclude")).unwrap();
    let db = Database::open_in_memory().await.unwrap();
    let home = tempfile::tempdir().unwrap();
    let manager = manager(db.clone(), home.path());
    accept(
        &db,
        "managed-default",
        &intent(&fixture.repo, ProductCreationWorkspace::default()),
    )
    .await;
    drain_pending_jobs(&manager).await.unwrap();
    let published = job(&db, "managed-default").await;
    assert_eq!(
        published.intent.workspace,
        ProductCreationWorkspace::ManagedWorktree
    );
    let conversation = db
        .get_conversation(published.published_conversation_id.as_ref().unwrap())
        .await
        .unwrap();
    let after = snapshot(&fixture.repo);
    assert_eq!(before.files, after.files);
    let without_worktree_registration = |snapshot: &CheckoutSnapshot| {
        snapshot
            .git_state
            .iter()
            .filter(|entry| !entry.starts_with("[\"worktree\", \"list\", \"--porcelain\"]\n"))
            .cloned()
            .collect::<Vec<_>>()
    };
    assert_eq!(
        without_worktree_registration(&before),
        without_worktree_registration(&after)
    );
    assert_eq!(
        index_before,
        std::fs::read(fixture.repo.join(".git/index")).unwrap()
    );
    assert_eq!(
        exclude_before,
        std::fs::read(fixture.repo.join(".git/info/exclude")).unwrap()
    );
    assert_eq!(conversation.conv_mode.label(), "Product");
    assert_eq!(
        PathBuf::from(&conversation.cwd),
        manager
            .runtime_home()
            .canonicalize()
            .unwrap()
            .join("Developer/Phoenix")
            .join(published.product_conversation_id.as_str())
            .join("checkout")
    );
    assert_eq!(
        environment_kind(&db, &conversation.id).await,
        "allocated_worktree"
    );
}

async fn reserve_fixture_checkout(
    db: &Database,
    fixture: &Fixture,
) -> crate::db::ClaimedProductCreationJob {
    let owner = intent(&fixture.repo, ProductCreationWorkspace::ManagedWorktree);
    accept(db, "custody-owner", &owner).await;
    let now = phoenix_time::utc_now();
    let claim = db
        .claim_product_creation(
            "custody-owner",
            "custody-worker",
            "custody-token",
            now,
            chrono::Duration::minutes(10),
        )
        .await
        .unwrap()
        .unwrap();
    assert!(db
        .reserve_product_creation_resource(
            "custody-reservation",
            "custody-owner",
            &claim.claim,
            fixture.repo.to_str().unwrap(),
            fixture.repo.to_str().unwrap(),
            now,
        )
        .await
        .unwrap());
    claim
}

#[tokio::test]
async fn unpublished_reservation_fences_real_shared_checkout_and_preserves_replay() {
    let fixture = dirty_checkout();
    let db = Database::open_in_memory().await.unwrap();
    let original = intent(&fixture.cwd, ProductCreationWorkspace::UseThisCheckout);
    accept(&db, "already-accepted", &original).await;
    reserve_fixture_checkout(&db, &fixture).await;
    assert!(matches!(
        db.accept_product_creation("already-accepted", &original)
            .await
            .unwrap(),
        ProductCreationAcceptOutcome::Replayed(_)
    ));
    assert!(db
        .accept_product_creation("new-supplied", &original)
        .await
        .is_err());
    #[cfg(unix)]
    {
        let alias = fixture._directory.path().join("alias");
        std::os::unix::fs::symlink(&fixture.repo, &alias).unwrap();
        let aliased = intent(
            &alias.join("pkg/sub"),
            ProductCreationWorkspace::UseThisCheckout,
        );
        assert!(db
            .accept_product_creation("aliased-supplied", &aliased)
            .await
            .is_err());
    }
    assert!(db
        .get_product_creation_job("new-supplied")
        .await
        .unwrap()
        .is_none());
}

#[tokio::test]
async fn shared_checkout_publication_fence_uses_the_durable_reservation() {
    let fixture = dirty_checkout();
    let db = Database::open_in_memory().await.unwrap();
    let home = tempfile::tempdir().unwrap();
    let manager = manager(db.clone(), home.path());
    let shared = intent(&fixture.cwd, ProductCreationWorkspace::UseThisCheckout);
    accept(&db, "shared-before-reservation", &shared).await;
    let claimed = db
        .claim_product_creation(
            "shared-before-reservation",
            "shared-worker",
            "shared-token",
            phoenix_time::utc_now(),
            chrono::Duration::minutes(10),
        )
        .await
        .unwrap()
        .unwrap();
    reserve_fixture_checkout(&db, &fixture).await;

    assert!(process_claimed_product_creation(&manager, &claimed)
        .await
        .is_err());
    assert!(job(&db, "shared-before-reservation")
        .await
        .published_conversation_id
        .is_none());
    let effect_admissions: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM product_creation_project_effect_admissions WHERE request_id = ?1",
    )
    .bind("shared-before-reservation")
    .fetch_one(db.pool())
    .await
    .unwrap();
    assert_eq!(effect_admissions, 0, "shared checkout admits no Git effect");
    assert!(fixture.cwd.is_dir());
}

#[tokio::test]
async fn shared_checkout_is_rejected_after_real_cleanup_admission() {
    let fixture = dirty_checkout();
    let db = Database::open_in_memory().await.unwrap();
    let owner_intent = intent(&fixture.repo, ProductCreationWorkspace::ManagedWorktree);
    accept(&db, "cleanup-first-owner", &owner_intent).await;
    let owner = db
        .claim_product_creation(
            "cleanup-first-owner",
            "owner-worker",
            "owner-token",
            phoenix_time::utc_now(),
            chrono::Duration::minutes(10),
        )
        .await
        .unwrap()
        .unwrap();
    let resource = fixture.cwd.to_string_lossy().into_owned();
    assert!(db
        .reserve_product_creation_resource(
            "cleanup-first-owner:resource",
            "cleanup-first-owner",
            &owner.claim,
            &resource,
            &resource,
            phoenix_time::utc_now(),
        )
        .await
        .unwrap());
    assert!(db
        .record_product_creation_resource_ownership(
            "cleanup-first-owner",
            &owner.claim,
            &resource,
            "cleanup-first-owner-token",
            phoenix_time::utc_now(),
        )
        .await
        .unwrap());
    assert!(db
        .cancel_product_creation("cleanup-first-owner", phoenix_time::utc_now())
        .await
        .unwrap());
    let cleanup = db
        .claim_next_product_creation_cleanup(
            "cleanup-worker",
            "cleanup-token",
            phoenix_time::utc_now(),
            chrono::Duration::minutes(5),
        )
        .await
        .unwrap()
        .unwrap();
    assert!(db
        .admit_product_creation_cleanup_effect(
            &cleanup,
            &cleanup.reservations[0],
            "cleanup-first-effect"
        )
        .await
        .unwrap());
    let shared = intent(&fixture.cwd, ProductCreationWorkspace::UseThisCheckout);
    assert!(db
        .accept_product_creation("shared-after-cleanup", &shared)
        .await
        .is_err());
    assert!(db
        .get_product_creation_job("shared-after-cleanup")
        .await
        .unwrap()
        .is_none());
    assert!(fixture.cwd.is_dir());
}

#[tokio::test]
async fn real_cleanup_admission_refuses_checkout_accepted_as_shared_first() {
    let fixture = dirty_checkout();
    let db = Database::open_in_memory().await.unwrap();
    let home = tempfile::tempdir().unwrap();
    let manager = manager(db.clone(), home.path());
    let shared = intent(&fixture.cwd, ProductCreationWorkspace::UseThisCheckout);
    accept(&db, "shared-before-cleanup", &shared).await;
    let shared_claim = db
        .claim_product_creation(
            "shared-before-cleanup",
            "shared-worker",
            "shared-token",
            phoenix_time::utc_now(),
            chrono::Duration::minutes(10),
        )
        .await
        .unwrap()
        .unwrap();

    let owner_intent = intent(&fixture.repo, ProductCreationWorkspace::ManagedWorktree);
    accept(&db, "cleanup-owner", &owner_intent).await;
    let owner = db
        .claim_product_creation(
            "cleanup-owner",
            "owner-worker",
            "owner-token",
            phoenix_time::utc_now(),
            chrono::Duration::minutes(10),
        )
        .await
        .unwrap()
        .unwrap();
    let resource = fixture.repo.to_string_lossy().into_owned();
    assert!(db
        .reserve_product_creation_resource(
            "cleanup-owner:resource",
            "cleanup-owner",
            &owner.claim,
            &resource,
            &resource,
            phoenix_time::utc_now(),
        )
        .await
        .unwrap());
    assert!(db
        .record_product_creation_resource_ownership(
            "cleanup-owner",
            &owner.claim,
            &resource,
            "cleanup-owner-token",
            phoenix_time::utc_now(),
        )
        .await
        .unwrap());
    assert!(db
        .cancel_product_creation("cleanup-owner", phoenix_time::utc_now())
        .await
        .unwrap());
    let cleanup = db
        .claim_next_product_creation_cleanup(
            "cleanup-worker",
            "cleanup-token",
            phoenix_time::utc_now(),
            chrono::Duration::minutes(5),
        )
        .await
        .unwrap()
        .unwrap();
    let reservation = &cleanup.reservations[0];
    assert!(!db
        .admit_product_creation_cleanup_effect(&cleanup, reservation, "real-cleanup-effect")
        .await
        .unwrap());

    assert!(process_claimed_product_creation(&manager, &shared_claim)
        .await
        .is_err());
    assert!(job(&db, "shared-before-cleanup")
        .await
        .published_conversation_id
        .is_none());
    let shared_effect_admissions: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM product_creation_project_effect_admissions WHERE request_id = ?1",
    )
    .bind("shared-before-cleanup")
    .fetch_one(db.pool())
    .await
    .unwrap();
    assert_eq!(shared_effect_admissions, 0);
    let cleanup_effect_admissions: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM product_creation_project_effect_admissions WHERE request_id = ?1",
    )
    .bind("cleanup-owner")
    .fetch_one(db.pool())
    .await
    .unwrap();
    assert_eq!(cleanup_effect_admissions, 0);
}
