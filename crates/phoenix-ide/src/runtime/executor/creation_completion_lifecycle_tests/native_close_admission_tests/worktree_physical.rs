#![cfg(target_os = "linux")]

//! Public native Close qualification; all Git and `SQLite` state is disposable.
//! REQ-WL-002/002f: original Worktree and independent `WorkScope` retirement.
//! The positive lifecycle journey controls writer observations, not host /proc availability.
//! The production-detector journey is a separate required public acceptance gate.

use super::*;
use phoenix_core::domain::close::{
    CapturedWorktreeIdentity, CloseAttemptId, CloseCompletionOutcome, ClosePhase,
    CloseRetirementSnapshot, CloseRunRef, CloseRunStatus, GitPathIdentity, LossItemIdentity,
    OpaqueIdentity, RetiredResourceKind, RetirementOutcome, WorktreeFingerprint, WorktreeId,
    WorktreeIdentity,
};
use phoenix_core::domain::db_schema::NonEmptyString;
use phoenix_core::domain::product_conversation::OrdinaryProductConversationLifecycle;
use phoenix_core::work_scope::{WorkScopeId, WorkScopeLifecycle};
use serde_json::Value;
use std::os::unix::ffi::OsStrExt as _;
use std::os::unix::fs::MetadataExt as _;
use std::path::{Path, PathBuf};
use std::time::Duration;

mod captured_loss_public_retry;

#[tokio::test]
async fn registered_native_close_captured_loss_public_retry_with_production_detector_reclaims_and_replays(
) {
    run_public_worktree_close(WorktreeJourney::CapturedLossPublicRetryWithProductionDetector).await;
}

#[tokio::test]
async fn registered_native_close_captured_loss_retry_final_writer_gap_preserves_checkout() {
    run_public_worktree_close(WorktreeJourney::CapturedLossPublicRetryFinalWriterGap).await;
}

#[tokio::test]
async fn registered_native_close_captured_loss_retry_stop_during_assessment_preserves_worktree_and_history(
) {
    run_public_worktree_close(WorktreeJourney::CapturedLossPublicRetryStoppedDuringAssessment)
        .await;
}

#[tokio::test]
async fn registered_native_close_captured_loss_retry_stop_while_prepared_preserves_worktree() {
    run_public_worktree_close(WorktreeJourney::CapturedLossPublicRetryStoppedDuringPreparation)
        .await;
}

#[tokio::test]
async fn registered_native_close_captured_loss_retry_stop_before_physical_observation_retains_stopped_result(
) {
    run_public_worktree_close(
        WorktreeJourney::CapturedLossPublicRetryStoppedBeforePhysicalObservation,
    )
    .await;
}

#[tokio::test]
async fn registered_native_close_captured_loss_retry_stop_during_physical_mutation_does_not_revalidate_pending_ticks(
) {
    run_public_worktree_close(
        WorktreeJourney::CapturedLossPublicRetryStoppedDuringPhysicalMutation,
    )
    .await;
}

#[tokio::test]
async fn registered_native_close_captured_loss_retry_resumes_physical_mutation_after_pending_ticks()
{
    run_public_worktree_close(
        WorktreeJourney::CapturedLossPublicRetryResumedDuringPhysicalMutation,
    )
    .await;
}

#[tokio::test]
async fn registered_native_close_captured_loss_retry_stop_before_writer_refuses_dispatch() {
    run_public_worktree_close(
        WorktreeJourney::CapturedLossPublicRetryStoppedBeforeWorktreeDispatch,
    )
    .await;
}

#[tokio::test]
async fn registered_native_close_captured_loss_public_retry_actor_abort_after_admission_commit() {
    run_public_worktree_close(WorktreeJourney::CapturedLossPublicRetryActorAbortAfterAdmission)
        .await;
}

#[tokio::test]
async fn registered_native_close_captured_loss_public_retry_actor_abort_before_writer_preserves_custody(
) {
    run_public_worktree_close(
        WorktreeJourney::CapturedLossPublicRetryActorAbortBeforeWorktreeDispatch,
    )
    .await;
}

#[tokio::test]
async fn registered_native_close_physically_retires_worktree_only_and_replays_without_effects() {
    run_public_worktree_close(WorktreeJourney::Retire).await;
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn registered_native_close_refuses_a_live_writable_descriptor() {
    install_physical_close_diagnostics();
    run_public_worktree_close(WorktreeJourney::RefuseDescriptorWriter).await;
}

#[tokio::test]
async fn registered_native_close_with_loss_content_stops_incomplete_without_retirement() {
    run_public_worktree_close(WorktreeJourney::RetainContentBlockers).await;
}

#[tokio::test]
async fn registered_native_close_origin_only_fetched_pin_public_retry_preserves_owner_ref() {
    run_public_worktree_close(WorktreeJourney::FetchedPinPublicRetry).await;
}

#[tokio::test]
async fn registered_native_close_with_reflog_only_commit_stops_incomplete_without_retirement() {
    run_public_worktree_close(WorktreeJourney::ReflogOnlyBlocker).await;
}

#[tokio::test]
async fn registered_native_close_captured_loss_can_be_reinspected_after_separate_cleanup() {
    run_public_worktree_close(WorktreeJourney::ReinspectCapturedLossAfterCleanup).await;
}

#[tokio::test]
async fn registered_native_close_loss_classification_rollback_retries_without_recollection() {
    run_public_worktree_close(WorktreeJourney::RetryLossClassification).await;
}

// A global subscriber reaches native/spawn_blocking workers. Buffer a bounded tail
// so intentional dirty-retry warnings cannot split the hosted `test ... ok` receipt.
static PHYSICAL_CLOSE_DIAGNOSTICS: std::sync::Mutex<Vec<u8>> = std::sync::Mutex::new(Vec::new());

struct PhysicalCloseDiagnosticWriter;

impl std::io::Write for PhysicalCloseDiagnosticWriter {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        const LIMIT: usize = 65_536;
        let mut buffer = PHYSICAL_CLOSE_DIAGNOSTICS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if bytes.len() >= LIMIT {
            buffer.clear();
            buffer.extend_from_slice(&bytes[bytes.len() - LIMIT..]);
        } else {
            let excess = buffer
                .len()
                .saturating_add(bytes.len())
                .saturating_sub(LIMIT);
            buffer.drain(..excess);
            buffer.extend_from_slice(bytes);
        }
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

fn install_physical_close_diagnostics() {
    static INSTALL: std::sync::Once = std::sync::Once::new();
    INSTALL.call_once(|| {
        tracing_subscriber::fmt()
            .with_env_filter("phoenix_ide::runtime::close_retirement=debug,phoenix_ide::runtime::executor::native_close_retry=warn")
            .with_writer(|| PhysicalCloseDiagnosticWriter)
            .with_ansi(false)
            .try_init()
            .expect("physical Close journeys require scanner and retry diagnostics");
    });
}

fn physical_close_diagnostics() -> String {
    let buffer = PHYSICAL_CLOSE_DIAGNOSTICS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    String::from_utf8_lossy(&buffer).into_owned()
}

#[tokio::test]
async fn registered_native_close_with_production_detector_retires_worktree_and_replays() {
    install_physical_close_diagnostics();
    run_public_worktree_close(WorktreeJourney::RetireWithProductionDetector).await;
}

#[tokio::test]
async fn registered_native_close_after_acknowledged_source_stop_preserves_real_worktree() {
    run_public_worktree_close(WorktreeJourney::StopBeforeAdmission).await;
}

#[tokio::test]
async fn registered_native_close_after_source_stop_preserves_reused_path_and_original_checkout() {
    run_public_worktree_close(WorktreeJourney::StopBeforeAdmissionWithReusedPath).await;
}

#[derive(Clone, Copy)]
enum WorktreeJourney {
    Retire,
    RetireWithProductionDetector,
    RefuseDescriptorWriter,
    CapturedLossPublicRetryWithProductionDetector,
    CapturedLossPublicRetryFinalWriterGap,
    CapturedLossPublicRetryStoppedDuringAssessment,
    CapturedLossPublicRetryStoppedDuringPreparation,
    CapturedLossPublicRetryStoppedBeforeWorktreeDispatch,
    CapturedLossPublicRetryActorAbortBeforeWorktreeDispatch,
    CapturedLossPublicRetryActorAbortAfterAdmission,
    CapturedLossPublicRetryStoppedBeforePhysicalObservation,
    CapturedLossPublicRetryStoppedDuringPhysicalMutation,
    CapturedLossPublicRetryResumedDuringPhysicalMutation,
    RetainContentBlockers,
    ReflogOnlyBlocker,
    FetchedPinPublicRetry,
    ReinspectCapturedLossAfterCleanup,
    RetryLossClassification,
    StopBeforeAdmission,
    StopBeforeAdmissionWithReusedPath,
}

struct ReusedWorktreePath {
    retained_original: PathBuf,
    replacement_admin: PathBuf,
    replacement_fingerprint: String,
}

fn directory_identity(path: &Path) -> (u64, u64) {
    let metadata = std::fs::symlink_metadata(path).unwrap();
    assert!(
        metadata.is_dir(),
        "{} must be an actual directory",
        path.display()
    );
    (metadata.dev(), metadata.ino())
}

#[derive(Debug, PartialEq, Eq)]
struct PhysicalEntry {
    path: PathBuf,
    device: u64,
    inode: u64,
    mode: u32,
    content: Vec<u8>,
}

// No timestamps: ordinary reads may change atime without changing an object.
fn physical_snapshot(root: &Path) -> Vec<PhysicalEntry> {
    fn capture(root: &Path, path: &Path, entries: &mut Vec<PhysicalEntry>) {
        let metadata = std::fs::symlink_metadata(path).unwrap();
        let content = if metadata.is_file() {
            std::fs::read(path).unwrap()
        } else if metadata.file_type().is_symlink() {
            std::fs::read_link(path)
                .unwrap()
                .as_os_str()
                .as_bytes()
                .to_vec()
        } else {
            assert!(
                metadata.is_dir(),
                "fixture contains only directories, files and links"
            );
            Vec::new()
        };
        entries.push(PhysicalEntry {
            path: path.strip_prefix(root).unwrap().to_owned(),
            device: metadata.dev(),
            inode: metadata.ino(),
            mode: metadata.mode(),
            content,
        });
        if metadata.is_dir() {
            let mut children: Vec<_> = std::fs::read_dir(path)
                .unwrap()
                .map(|entry| entry.unwrap().path())
                .collect();
            children.sort();
            for child in children {
                capture(root, &child, entries);
            }
        }
    }
    let mut entries = Vec::new();
    capture(root, root, &mut entries);
    entries
}

struct DisposableGit {
    _temp: tempfile::TempDir,
    root: PathBuf,
    repo: PathBuf,
    worktree: PathBuf,
    admin: PathBuf,
    sibling: PathBuf,
    sibling_admin: PathBuf,
    fingerprint: String,
    checkout_identity: (u64, u64),
    admin_identity: (u64, u64),
    original_refs: Vec<u8>,
    original_registrations: Vec<u8>,
}

const FIXTURE_CREATION_REPOSITORY_IDENTITY: &str = "physical-close-fixture-incarnation";

impl DisposableGit {
    #[allow(clippy::too_many_lines)]
    fn new() -> Self {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        std::fs::create_dir(root.join("home")).unwrap();
        std::fs::create_dir(root.join("empty-template")).unwrap();
        let repo = root.join("main repository");
        std::fs::create_dir(&repo).unwrap();
        let worktree = root.join("original linked Worktree");
        let sibling = root.join("unrelated linked Worktree");
        let mut git = Self {
            _temp: temp,
            root,
            repo,
            worktree,
            admin: PathBuf::new(),
            sibling,
            sibling_admin: PathBuf::new(),
            fingerprint: String::new(),
            checkout_identity: (0, 0),
            admin_identity: (0, 0),
            original_refs: Vec::new(),
            original_registrations: Vec::new(),
        };
        git.run(
            &git.repo,
            &[
                "init",
                "--initial-branch=main",
                "--template=../empty-template",
            ],
        );
        for (key, value) in [
            ("user.name", "Disposable Close Fixture"),
            ("user.email", "close-fixture@example.invalid"),
            ("commit.gpgSign", "false"),
            ("core.fsmonitor", "false"),
            ("core.hooksPath", "/dev/null"),
        ] {
            git.run(&git.repo, &["config", "--local", key, value]);
        }
        std::fs::write(git.repo.join("tracked.txt"), b"durable content\n").unwrap();
        git.run(&git.repo, &["add", "--", "tracked.txt"]);
        git.run(&git.repo, &["commit", "-m", "Disposable baseline"]);
        git.run(
            &git.repo,
            &[
                "worktree",
                "add",
                "--detach",
                git.worktree.to_str().unwrap(),
                "main",
            ],
        );
        git.run(
            &git.repo,
            &[
                "worktree",
                "add",
                "-b",
                "untargeted-sibling",
                git.sibling.to_str().unwrap(),
                "main",
            ],
        );
        git.worktree = git.worktree.canonicalize().unwrap();
        git.sibling = git.sibling.canonicalize().unwrap();
        assert_eq!(
            git.run(&git.worktree, &["rev-parse", "HEAD"]),
            git.run(&git.repo, &["rev-parse", "refs/heads/main"]),
            "supported detached target starts at the preserved default-branch commit"
        );
        git.admin = git.administrative_directory(&git.worktree);
        git.sibling_admin = git.administrative_directory(&git.sibling);
        assert_ne!(git.admin, git.sibling_admin);
        assert!(git.admin.starts_with(git.repo.join(".git/worktrees")));
        assert!(git
            .sibling_admin
            .starts_with(git.repo.join(".git/worktrees")));
        git.checkout_identity = directory_identity(&git.worktree);
        git.admin_identity = directory_identity(&git.admin);
        assert_ne!(git.checkout_identity, directory_identity(&git.sibling));
        assert_ne!(git.admin_identity, directory_identity(&git.sibling_admin));
        assert_eq!(
            std::fs::read(git.admin.join("gitdir")).unwrap(),
            format!("{}\n", git.worktree.join(".git").display()).into_bytes()
        );
        git.fingerprint = phoenix_core::git::observe_linked_worktree_fingerprint(&git.worktree)
            .expect("real linked Worktree has its original administrative fingerprint");
        assert!(git
            .run(
                &git.worktree,
                &[
                    "--no-optional-locks",
                    "status",
                    "--porcelain=v1",
                    "--ignored"
                ]
            )
            .is_empty());
        git.original_refs = git.run(
            &git.repo,
            &["for-each-ref", "--format=%(refname) %(objectname)"],
        );
        git.original_registrations = git.run(&git.repo, &["worktree", "list", "--porcelain", "-z"]);
        git
    }

    fn prepare_origin_only_fetched_pin(&mut self) -> phoenix_core::domain::close::GitOidIdentity {
        let origin = self.root.join("origin.git");
        let origin_checkout = self.root.join("origin checkout");
        self.run(
            &self.root,
            &[
                "clone",
                "--bare",
                self.repo.to_str().unwrap(),
                origin.to_str().unwrap(),
            ],
        );
        self.run(
            &self.root,
            &[
                "clone",
                origin.to_str().unwrap(),
                origin_checkout.to_str().unwrap(),
            ],
        );
        self.run(
            &origin_checkout,
            &["config", "user.name", "Disposable Origin Fixture"],
        );
        self.run(
            &origin_checkout,
            &["config", "user.email", "origin-fixture@example.invalid"],
        );
        std::fs::write(origin_checkout.join("origin-only.txt"), b"origin pin\n").unwrap();
        self.run(&origin_checkout, &["add", "--", "origin-only.txt"]);
        self.run(&origin_checkout, &["commit", "-m", "Origin-only pin"]);
        let oid = self.run(&origin_checkout, &["rev-parse", "HEAD"]);
        let oid = std::str::from_utf8(&oid).unwrap().trim().to_owned();
        self.run(&origin_checkout, &["push", "origin", "HEAD:refs/heads/pin"]);
        assert_eq!(
            self.run(&origin, &["rev-parse", "refs/heads/pin"]),
            format!("{oid}\n").as_bytes(),
            "the fetched pin is an actual origin commit"
        );
        let refs_before = self.run(
            &self.repo,
            &["for-each-ref", "--format=%(refname) %(objectname)"],
        );
        let origin_path = origin.to_str().unwrap();
        self.run(&self.repo, &["remote", "add", "origin", origin_path]);
        self.run(
            &self.repo,
            &[
                "fetch",
                "--no-write-fetch-head",
                "--no-tags",
                "--refmap=",
                "origin",
                &oid,
            ],
        );
        assert_eq!(
            self.run(
                &self.repo,
                &["for-each-ref", "--format=%(refname) %(objectname)"],
            ),
            refs_before,
            "fetching the exact advertised OID must not update local refs"
        );
        assert_eq!(
            self.run(&self.repo, &["cat-file", "-t", &oid]),
            b"commit\n",
            "fetch makes the origin commit available by OID"
        );
        let target = self.worktree.to_str().unwrap();
        self.run(&self.repo, &["worktree", "remove", target]);
        self.run(&self.repo, &["worktree", "add", "--detach", target, &oid]);
        self.worktree = self.worktree.canonicalize().unwrap();
        self.admin = self.administrative_directory(&self.worktree);
        self.checkout_identity = directory_identity(&self.worktree);
        self.admin_identity = directory_identity(&self.admin);
        self.fingerprint = phoenix_core::git::observe_linked_worktree_fingerprint(&self.worktree)
            .expect("fetched-pin fixture has a linked worktree fingerprint");
        assert_eq!(
            self.run(&self.worktree, &["rev-parse", "HEAD"]),
            format!("{oid}\n").as_bytes()
        );
        assert!(self.worktree_status().is_empty());
        self.original_registrations =
            self.run(&self.repo, &["worktree", "list", "--porcelain", "-z"]);
        phoenix_core::domain::close::GitOidIdentity::parse_hex(&oid).unwrap()
    }

    fn worktree_status(&self) -> Vec<u8> {
        self.run(
            &self.worktree,
            &[
                "--no-optional-locks",
                "status",
                "--porcelain=v1",
                "--ignored",
            ],
        )
    }

    fn run(&self, cwd: &Path, args: &[&str]) -> Vec<u8> {
        assert!(
            cwd.starts_with(&self.root),
            "Git never targets a user's repository"
        );
        let output = phoenix_core::git::command()
            .env_clear()
            .env(
                "PATH",
                std::env::var_os("PATH").expect("Git is available on PATH"),
            )
            .env("HOME", self.root.join("home"))
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("LC_ALL", "C")
            .current_dir(cwd)
            .args(["-c", "core.hooksPath=/dev/null"])
            .args(args)
            .output()
            .expect("disposable Git fixture command starts");
        assert!(
            output.status.success(),
            "disposable Git {args:?} failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        output.stdout
    }

    fn administrative_directory(&self, worktree: &Path) -> PathBuf {
        let bytes = self.run(worktree, &["rev-parse", "--absolute-git-dir"]);
        let text = std::str::from_utf8(&bytes).unwrap();
        PathBuf::from(text.strip_suffix('\n').unwrap())
            .canonicalize()
            .unwrap()
    }

    async fn register(&self, fixture: &mut CloseFixture) -> (WorkScopeId, WorktreeIdentity) {
        use phoenix_core::llm_language::LlmLanguage;
        use phoenix_db::ProductCreationIntent;

        let request_id = uuid::Uuid::new_v4().to_string();
        let cwd = self.repo.to_string_lossy().into_owned();
        let intent = ProductCreationIntent {
            cwd: cwd.clone(),
            objective: "physical close fixture objective".into(),
            origin: phoenix_db::ProductCreationOrigin::UserApi,
            model: Some("test-model".into()),
            effort: None,
            llm_language: LlmLanguage::default(),
            images: Vec::new(),
        };
        let (claimed, oid) = self
            .accept_claim_and_stage(fixture, &request_id, &intent, &cwd)
            .await;
        crate::runtime::creation_worker::write_test_owner_marker(&self.worktree, "fixture-owner");
        let scope = WorkScopeId::new();
        let product_id = claimed.job.product_conversation_id.clone();
        let conversation = self.conversation(product_id.clone(), scope.clone());
        self.publish_and_deliver(
            fixture,
            &request_id,
            &intent,
            &claimed,
            conversation,
            phoenix_db::ProductCreationGitPublicationFacts {
                exact_checkout_oid: oid,
                repository_root: cwd,
                repository_identity: FIXTURE_CREATION_REPOSITORY_IDENTITY.to_string(),
                ownership_token: "fixture-owner".to_string(),
                checkout_fingerprint: phoenix_core::git::observe_linked_worktree_fingerprint(
                    &self.worktree,
                )
                .unwrap(),
            },
        )
        .await;
        fixture.target = product_id;
        fixture.state = executing_state(
            &fixture.source,
            &NativeCloseIntent::Initial {
                target: fixture.target.clone(),
            },
        );
        fixture.command = NativeCloseCommand::new(
            fixture.source_transcript_id.clone(),
            fixture.source.clone(),
            NativeCloseIntent::Initial {
                target: fixture.target.clone(),
            },
        )
        .unwrap();
        fixture
            .db
            .update_conversation_state(&fixture.source_transcript_id, &fixture.state)
            .await
            .unwrap();
        let identity = self.bind_and_assert(fixture, &scope).await;
        (scope, identity)
    }

    async fn accept_claim_and_stage(
        &self,
        fixture: &CloseFixture,
        request_id: &str,
        intent: &phoenix_db::ProductCreationIntent,
        cwd: &str,
    ) -> (phoenix_db::ClaimedProductCreationJob, String) {
        use phoenix_db::ProductCreationProvisioningStage as Stage;

        fixture.db.delete_conversation(TARGET_ID).await.unwrap();
        fixture
            .db
            .accept_product_creation(request_id, intent)
            .await
            .unwrap();
        let claimed = fixture
            .db
            .claim_product_creation(
                request_id,
                "physical-close-fixture",
                "physical-close-token",
                chrono::Utc::now(),
                chrono::Duration::minutes(5),
            )
            .await
            .unwrap()
            .expect("accepted physical fixture is claimable");
        for stage in [
            Stage::ResolveRepository,
            Stage::ResolveStartingPin,
            Stage::MaterializeWorktree,
            Stage::FinalizeAttachments,
        ] {
            assert!(fixture
                .db
                .advance_product_creation_provisioning_stage(request_id, &claimed.claim, stage)
                .await
                .unwrap());
        }
        let oid = String::from_utf8(self.run(&self.worktree, &["rev-parse", "HEAD"]))
            .unwrap()
            .trim()
            .to_owned();
        assert!(matches!(
            fixture
                .db
                .pin_product_creation_once(
                    request_id,
                    &claimed.claim,
                    &oid,
                    "main",
                    "fresh",
                    FIXTURE_CREATION_REPOSITORY_IDENTITY,
                )
                .await
                .unwrap(),
            phoenix_db::ProductCreationPinOutcome::Pinned(_)
        ));
        self.reserve_physical_worktree(fixture, request_id, cwd, &claimed, &oid)
            .await;
        assert!(fixture
            .db
            .advance_product_creation_provisioning_stage(
                request_id,
                &claimed.claim,
                Stage::CommitMetadata,
            )
            .await
            .unwrap());
        (claimed, oid)
    }

    async fn reserve_physical_worktree(
        &self,
        fixture: &CloseFixture,
        request_id: &str,
        cwd: &str,
        claimed: &phoenix_db::ClaimedProductCreationJob,
        oid: &str,
    ) {
        let path = self.worktree.to_string_lossy();
        let now = chrono::Utc::now();
        assert!(fixture
            .db
            .reserve_product_creation_resource(
                request_id,
                request_id,
                &claimed.claim,
                FIXTURE_CREATION_REPOSITORY_IDENTITY,
                &path,
                now,
            )
            .await
            .unwrap());
        assert!(fixture
            .db
            .record_product_creation_resource_ownership(
                request_id,
                &claimed.claim,
                &path,
                "fixture-owner",
                now,
            )
            .await
            .unwrap());
        assert!(fixture
            .db
            .mark_product_creation_resource_present(
                request_id,
                &claimed.claim,
                &path,
                "fixture-owner",
                now,
            )
            .await
            .unwrap());
        assert!(fixture
            .db
            .record_product_creation_staging(
                request_id,
                &claimed.claim,
                &self.worktree.to_string_lossy(),
                cwd,
                oid,
            )
            .await
            .unwrap());
    }

    fn conversation(
        &self,
        product_id: ProductConversationId,
        scope: WorkScopeId,
    ) -> phoenix_core::domain::db_schema::Conversation {
        use phoenix_core::domain::db_schema::{ConvMode, Conversation};
        use phoenix_core::domain::llm_types::ServiceTier;
        use phoenix_core::domain::sm_state::ConvState;
        use phoenix_core::llm_language::LlmLanguage;
        use phoenix_core::work_scope::RuntimeRole;

        Conversation {
            id: TARGET_ID.into(),
            product_conversation_id: product_id,
            slug: Some(TARGET_ID.into()),
            title: Some("physical Close fixture".into()),
            cwd: self.worktree.to_string_lossy().into_owned(),
            parent_conversation_id: None,
            user_initiated: true,
            state: ConvState::Idle,
            state_updated_at: chrono::Utc::now(),
            created_at: chrono::Utc::now(),
            updated_at: chrono::Utc::now(),
            archived: false,
            model: Some("test-model".into()),
            effort: None,
            service_tier: ServiceTier::Standard,
            project_id: None,
            conv_mode: ConvMode::DetachedProductCreation {
                worktree_path: NonEmptyString::new(self.worktree.to_string_lossy()).unwrap(),
                base_branch: NonEmptyString::new("main").unwrap(),
            },
            runtime_role: RuntimeRole::User,
            attached_work_scope_id: Some(scope),
            desired_base_branch: Some("main".into()),
            message_count: 0,
            transcript_generation: 1,
            seed_parent_id: None,
            seed_label: None,
            continued_in_conv_id: None,
            llm_language: LlmLanguage::default(),
            spawned_from_conversation_id: None,
        }
    }

    async fn publish_and_deliver(
        &self,
        fixture: &CloseFixture,
        request_id: &str,
        intent: &phoenix_db::ProductCreationIntent,
        claimed: &phoenix_db::ClaimedProductCreationJob,
        conversation: phoenix_core::domain::db_schema::Conversation,
        git_publication: phoenix_db::ProductCreationGitPublicationFacts,
    ) {
        use phoenix_core::work_scope::{AuthorityKind, EnvironmentContext};

        assert!(fixture
            .db
            .publish_product_creation_atomically(&phoenix_db::ProductCreationPublishInput {
                request_id: request_id.to_owned(),
                claim: claimed.claim.clone(),
                conversation,
                authority_kind: AuthorityKind::RestrictedExplore,
                environment: EnvironmentContext::AllocatedWorktree {
                    cwd: self.worktree.to_string_lossy().into_owned(),
                    worktree_path: self.worktree.to_string_lossy().into_owned(),
                    branch_name: None,
                    base_branch: Some("main".into()),
                },
                git_publication: Some(git_publication),
            })
            .await
            .unwrap());
        let delivery = phoenix_db::ClaimedProductCreationJob {
            claim: claimed.claim.clone(),
            job: fixture
                .db
                .get_product_creation_job(request_id)
                .await
                .unwrap()
                .unwrap(),
        };
        let entry = phoenix_core::domain::sm_event::SteerEntry {
            text: intent.objective.clone(),
            origin: intent.origin.input_origin(),
            message_id: request_id.to_owned(),
            llm_text: None,
            images: Vec::new(),
            files: Vec::new(),
            user_agent: None,
            skill_invocation: None,
        };
        let fingerprint = format!("product-create:{request_id}");
        fixture
            .db
            .append_product_creation_steering_entry(&delivery, &entry, &fingerprint)
            .await
            .unwrap();
        assert!(fixture
            .db
            .complete_product_creation_delivery(
                request_id,
                &claimed.claim,
                &phoenix_db::SteeringAcceptanceFingerprint::Exact(fingerprint),
                intent,
            )
            .await
            .unwrap());
    }

    async fn bind_and_assert(
        &self,
        fixture: &CloseFixture,
        scope: &WorkScopeId,
    ) -> WorktreeIdentity {
        let (kind, id, fingerprint): (String, String, String) = sqlx::query_as(
            "SELECT environment_kind, worktree_id, worktree_fingerprint \
             FROM work_scopes WHERE id = ?1",
        )
        .bind(scope.as_str())
        .fetch_one(fixture.db.pool())
        .await
        .unwrap();
        assert_eq!(kind, "allocated_worktree");
        assert_eq!(fingerprint, self.fingerprint);
        let target = fixture.db.get_conversation(TARGET_ID).await.unwrap();
        assert_eq!(target.attached_work_scope_id.as_ref(), Some(scope));
        assert_eq!(target.product_conversation_id, fixture.target);
        assert_eq!(
            fixture
                .db
                .get_conversation_work_scope_context(TARGET_ID)
                .await
                .unwrap()
                .1,
            WorkScopeLifecycle::Active
        );
        WorktreeIdentity::from_parts(
            WorktreeId::parse(id).unwrap(),
            WorktreeFingerprint::parse(fingerprint).unwrap(),
            GitPathIdentity::from_bytes(self.worktree.as_os_str().as_bytes().to_vec()),
        )
    }

    fn reuse_original_path_after_stop(&mut self) -> ReusedWorktreePath {
        let retained_original = self.root.join("original checkout retained after Stop");
        self.run(
            &self.repo,
            &[
                "worktree",
                "move",
                self.worktree.to_str().unwrap(),
                retained_original.to_str().unwrap(),
            ],
        );
        self.run(
            &self.repo,
            &[
                "worktree",
                "add",
                "-b",
                "replacement-after-stop",
                self.worktree.to_str().unwrap(),
                "main",
            ],
        );
        let replacement_admin = self.administrative_directory(&self.worktree);
        let replacement_fingerprint =
            phoenix_core::git::observe_linked_worktree_fingerprint(&self.worktree).unwrap();
        assert_ne!(replacement_admin, self.admin);
        assert_ne!(replacement_fingerprint, self.fingerprint);
        assert_ne!(directory_identity(&self.worktree), self.checkout_identity);
        assert_eq!(
            directory_identity(&retained_original),
            self.checkout_identity
        );
        assert_eq!(directory_identity(&self.admin), self.admin_identity);
        assert_eq!(
            self.administrative_directory(&retained_original),
            self.admin
        );
        self.original_refs = self.run(
            &self.repo,
            &["for-each-ref", "--format=%(refname) %(objectname)"],
        );
        ReusedWorktreePath {
            retained_original,
            replacement_admin,
            replacement_fingerprint,
        }
    }

    fn assert_untargeted_state_preserved(&self) {
        assert_eq!(
            self.run(
                &self.repo,
                &["for-each-ref", "--format=%(refname) %(objectname)"]
            ),
            self.original_refs
        );
        assert_eq!(
            std::fs::read(self.repo.join("tracked.txt")).unwrap(),
            b"durable content\n"
        );
        assert_eq!(
            std::fs::read(self.sibling.join("tracked.txt")).unwrap(),
            b"durable content\n"
        );
        assert_eq!(
            self.administrative_directory(&self.sibling),
            self.sibling_admin
        );
        assert!(self.sibling_admin.join("gitdir").is_file());
    }
}

fn run_public_worktree_close(
    journey: WorktreeJourney,
) -> std::pin::Pin<Box<impl std::future::Future<Output = ()>>> {
    // All public journeys share one allocation boundary for the large scenario future.
    Box::pin(run_public_worktree_close_inner(journey))
}

// Keep admission, Stop, physical effects, and provenance assertions in causal order.
#[allow(clippy::too_many_lines)]
async fn run_public_worktree_close_inner(journey: WorktreeJourney) {
    use crate::coordinator_tools;
    use crate::send_chat_service::SendChatApplicationService;
    use tokio_util::sync::CancellationToken;

    let mut git = DisposableGit::new();
    let origin_only_fetched_pin = matches!(journey, WorktreeJourney::FetchedPinPublicRetry)
        .then(|| git.prepare_origin_only_fetched_pin());
    // Keep a real writable handle on tracked content without changing its bytes.
    let _writer = matches!(journey, WorktreeJourney::RefuseDescriptorWriter).then(|| {
        std::fs::OpenOptions::new()
            .write(true)
            .open(git.worktree.join("tracked.txt"))
            .unwrap()
    });
    // Start at ancestor A, create C, then leave HEAD at A. C has no ref and is
    // reachable only through this linked checkout's HEAD reflog.
    let reflog_only_commit = if matches!(journey, WorktreeJourney::ReflogOnlyBlocker) {
        let ancestor = git.run(&git.worktree, &["rev-parse", "HEAD"]);
        std::fs::write(git.worktree.join("tracked.txt"), b"reflog-only commit\n").unwrap();
        git.run(&git.worktree, &["add", "--", "tracked.txt"]);
        git.run(
            &git.worktree,
            &["commit", "-m", "Detached reflog-only fixture"],
        );
        let commit = git.run(&git.worktree, &["rev-parse", "HEAD"]);
        git.run(
            &git.worktree,
            &[
                "checkout",
                "--detach",
                std::str::from_utf8(&ancestor).unwrap().trim(),
            ],
        );
        assert_eq!(
            git.run(&git.worktree, &["rev-parse", "HEAD"]),
            ancestor,
            "the fixture returns to A after creating reflog-only C"
        );
        let commit = std::str::from_utf8(&commit).unwrap().trim().to_owned();
        let reflog = git.run(&git.worktree, &["reflog", "--format=%H"]);
        assert!(String::from_utf8_lossy(&reflog)
            .lines()
            .any(|line| line == commit));
        Some(phoenix_core::domain::close::GitOidIdentity::parse_hex(&commit).unwrap())
    } else {
        None
    };
    let stop_before_admission = matches!(
        journey,
        WorktreeJourney::StopBeforeAdmission | WorktreeJourney::StopBeforeAdmissionWithReusedPath
    );
    let mut fixture = CloseFixture::new().await;
    let (scope, original_worktree) = git.register(&mut fixture).await;
    let retry_loss_classification = matches!(journey, WorktreeJourney::RetryLossClassification);
    let public_captured_retry = matches!(
        journey,
        WorktreeJourney::CapturedLossPublicRetryWithProductionDetector
            | WorktreeJourney::CapturedLossPublicRetryFinalWriterGap
            | WorktreeJourney::CapturedLossPublicRetryStoppedDuringAssessment
            | WorktreeJourney::CapturedLossPublicRetryStoppedDuringPreparation
            | WorktreeJourney::CapturedLossPublicRetryStoppedBeforeWorktreeDispatch
            | WorktreeJourney::CapturedLossPublicRetryActorAbortBeforeWorktreeDispatch
            | WorktreeJourney::CapturedLossPublicRetryActorAbortAfterAdmission
            | WorktreeJourney::CapturedLossPublicRetryStoppedBeforePhysicalObservation
            | WorktreeJourney::CapturedLossPublicRetryStoppedDuringPhysicalMutation
            | WorktreeJourney::CapturedLossPublicRetryResumedDuringPhysicalMutation
            | WorktreeJourney::FetchedPinPublicRetry
    );
    let mut captured_retry_run = None;
    let content_blocked = matches!(
        journey,
        WorktreeJourney::RetainContentBlockers
            | WorktreeJourney::FetchedPinPublicRetry
            | WorktreeJourney::ReflogOnlyBlocker
            | WorktreeJourney::RetryLossClassification
            | WorktreeJourney::ReinspectCapturedLossAfterCleanup
            | WorktreeJourney::CapturedLossPublicRetryWithProductionDetector
            | WorktreeJourney::CapturedLossPublicRetryFinalWriterGap
            | WorktreeJourney::CapturedLossPublicRetryStoppedDuringAssessment
            | WorktreeJourney::CapturedLossPublicRetryStoppedDuringPreparation
            | WorktreeJourney::CapturedLossPublicRetryStoppedBeforeWorktreeDispatch
            | WorktreeJourney::CapturedLossPublicRetryActorAbortBeforeWorktreeDispatch
            | WorktreeJourney::CapturedLossPublicRetryActorAbortAfterAdmission
            | WorktreeJourney::CapturedLossPublicRetryStoppedBeforePhysicalObservation
            | WorktreeJourney::CapturedLossPublicRetryStoppedDuringPhysicalMutation
            | WorktreeJourney::CapturedLossPublicRetryResumedDuringPhysicalMutation
    );
    if content_blocked {
        if !matches!(
            journey,
            WorktreeJourney::ReflogOnlyBlocker | WorktreeJourney::FetchedPinPublicRetry
        ) {
            std::fs::create_dir_all(git.repo.join(".git/info")).unwrap();
            std::fs::write(git.repo.join(".git/info/exclude"), b"build/\n").unwrap();
            std::fs::create_dir(git.worktree.join("build")).unwrap();
            std::fs::write(git.worktree.join("build/a.bin"), b"retained build a").unwrap();
            std::fs::write(git.worktree.join("build/b.bin"), b"retained build b").unwrap();
            std::fs::write(git.worktree.join("tracked.txt"), b"unpreserved edits\n").unwrap();
        }
        if public_captured_retry && origin_only_fetched_pin.is_none() {
            std::fs::write(
                git.worktree.join("untracked.txt"),
                b"unpreserved new file\n",
            )
            .unwrap();
        }
    }
    let mut backend = CloseFixture::backend(fixture.db.clone());
    if matches!(
        journey,
        WorktreeJourney::Retire
            | WorktreeJourney::RetainContentBlockers
            | WorktreeJourney::ReflogOnlyBlocker
            | WorktreeJourney::FetchedPinPublicRetry
            | WorktreeJourney::RetryLossClassification
            | WorktreeJourney::ReinspectCapturedLossAfterCleanup
            | WorktreeJourney::CapturedLossPublicRetryFinalWriterGap
            | WorktreeJourney::CapturedLossPublicRetryStoppedDuringPhysicalMutation
            | WorktreeJourney::CapturedLossPublicRetryResumedDuringPhysicalMutation
    ) {
        // Qualify public admission and real Git/filesystem retirement independently
        // of ambient runner processes. Separate production-probe journeys qualify
        // how the admitted physical gate handles gaps and proven writers.
        Arc::get_mut(&mut backend)
            .expect("fresh Worktree journey manager must be uniquely owned")
            .clean_close_writer_fixture = true;
    }
    let retriever = Arc::new(fixture.db.fts_retriever());
    let read_service =
        crate::api::global_read::GlobalReadService::new(fixture.db.clone(), retriever);
    let send_chat = Arc::new(SendChatApplicationService::new(
        fixture.db.clone(),
        Arc::clone(&backend),
    ));
    let registered_tools = coordinator_tools::tools(
        read_service,
        send_chat,
        crate::api::work_scope_load::WorkScopeLoadService::new(
            backend.bash_handles(),
            crate::api::resource_monitor::ResourceMonitor::new(),
            backend.terminals.clone(),
        ),
        &fixture.db,
    );
    let tool = registered_tools
        .into_iter()
        .find(|tool| tool.name() == "close_conversation")
        .expect("the coordinator registration must include close_conversation");
    let (event_tx, event_rx) = mpsc::channel(32);
    let mut actor = ConversationRuntime::new(
        ConvContext::coordinator(&fixture.source_transcript_id, "test-model", 200_000, 16_384),
        fixture.state.clone(),
        Arc::new(crate::runtime::traits::DatabaseStorage::new(
            fixture.db.clone(),
        )),
        Arc::new(MockLlmClient::new("test-model")),
        Arc::new(MockToolExecutor::new()),
        backend.browser_sessions().clone(),
        backend.bash_handles().clone(),
        backend.tmux_registry().clone(),
        Arc::new(ModelRegistry::new_empty()),
        backend.terminals.clone(),
        event_rx,
        event_tx.clone(),
        crate::runtime::SseBroadcaster::new(128, 0),
    )
    .with_fatal_local_authority_fence(Arc::clone(&backend.fatal_local_authority_fence))
    .with_actor_database(fixture.db.clone());

    let (phase_tx, mut phases) = mpsc::unbounded_channel();
    if retry_loss_classification {
        actor.native_close_phase_observer = Some(phase_tx);
    }

    let (sender, receiver) = mpsc::channel(4);
    let (watch_tx, state_rx) = tokio::sync::watch::channel(fixture.state.clone());
    let (startup, started) = oneshot::channel();
    actor = actor
        .with_state_watcher(watch_tx)
        .with_acknowledged_event_receiver(receiver)
        .with_startup_llm_recovery_ack(startup);
    backend.runtimes.write().await.insert(
        fixture.source_transcript_id.clone(),
        crate::runtime::ConversationHandle {
            event_tx: crate::runtime::ConversationEventSender::for_test_receiver(event_tx.clone()),
            acknowledged_event_tx:
                crate::runtime::cancellation_inbox::AcknowledgedEventSender::for_test_receiver(
                    sender.clone(),
                ),
            handoff_review_tx: None,
            turn_trigger: crate::runtime::TurnTriggerSlot::default(),
            broadcast_tx: crate::runtime::SseBroadcaster::new(128, 0),
            identity: Arc::new(()),
            state_rx,
            startup_llm_recovery_ack: Arc::new(Mutex::new(None)),
        },
    );
    #[cfg(target_os = "linux")]
    let physical_witness = if matches!(journey, WorktreeJourney::RetireWithProductionDetector)
        && std::env::var_os("PHOENIX_TEST_OPAQUE_CLOSE_PID").is_some()
    {
        use crate::runtime::executor::native_close_retry::test_hooks::{Hooks, Point};

        let hooks = Hooks::default();
        let pause = hooks.arm(Point::PhysicalBeforeCheckoutRemoval);
        Some((hooks, pause))
    } else {
        None
    };
    #[cfg(target_os = "linux")]
    let running = if let Some((hooks, _)) = physical_witness.as_ref() {
        let hooks = hooks.clone();
        tokio::spawn(async move { hooks.scope(actor.run()).await })
    } else {
        tokio::spawn(actor.run())
    };
    #[cfg(not(target_os = "linux"))]
    let running = tokio::spawn(actor.run());
    tokio::time::timeout(std::time::Duration::from_secs(10), started)
        .await
        .expect("source actor must finish startup")
        .unwrap()
        .unwrap();
    if stop_before_admission {
        stop_actor(&sender).await;
    }
    let reused_path = if matches!(journey, WorktreeJourney::StopBeforeAdmissionWithReusedPath) {
        // The Stop ACK above is the causal fence. All mutation finishes before
        // public ingress; no race against inventory capture or worker dispatch.
        Some(git.reuse_original_path_after_stop())
    } else {
        None
    };
    // Intentional move/add setup changes registrations. Rejection must preserve
    // this post-setup listing, not the original pre-setup Worktree paths.
    let registrations_before_admission =
        git.run(&git.repo, &["worktree", "list", "--porcelain", "-z"]);
    let before_admission = durable_target_rows(&fixture).await;
    let physical_before_admission = physical_snapshot(&git.root);
    let sibling_before_admission = physical_snapshot(&git.sibling);
    let sibling_admin_before_admission = physical_snapshot(&git.sibling_admin);
    assert_eq!(close_row_counts(&fixture).await, vec![0; 9]);
    let context = crate::tools::ToolContext::new(
        CancellationToken::new(),
        fixture.source_transcript_id.clone(),
        git.root.clone(),
        backend.browser_sessions().clone(),
        backend.bash_handles().clone(),
        Arc::new(ModelRegistry::new_empty()),
        backend.terminals.clone(),
        backend.tmux_registry().clone(),
        None,
        WorkScopeId::parse("close-source-test").unwrap(),
    )
    .with_tool_use_id(fixture.source.tool_use_id.clone())
    .with_svg_assistant_message_id(fixture.source.message_id.clone());
    let input = serde_json::json!({
        "action": "initial",
        "product_conversation_id": fixture.target.as_str()
    });
    // This call crosses registered coordinator ingress, application service,
    // RuntimeManager source admission, and the real actor's run_inner loop.
    // No worker, private Git adapter, alternate delete, or process is supplied.
    if retry_loss_classification {
        sqlx::query(
            "CREATE TRIGGER reject_loss_classification_outbox BEFORE INSERT ON coordinator_watch_events
             WHEN NEW.route_kind = 'mandatory_close_failure'
             BEGIN SELECT RAISE(ABORT, 'injected loss classification outbox failure'); END",
        )
        .execute(fixture.db.pool())
        .await
        .unwrap();
    }
    let mut close = Box::pin(tool.run(input.clone(), context.clone()));
    if retry_loss_classification {
        use native_close::NativeCloseInitialContinuationPhase as Phase;

        tokio::select! {
            _ = close.as_mut() => panic!("loss classification cannot reply while its outbox fails"),
            () = async {
                await_native_close_phase(&mut phases, Phase::ClassifyingLosses).await;
                // The first signal stores the collected intent. The next completed
                // step reports ClassifyingLosses only after definite rollback.
                let phase = tokio::time::timeout(Duration::from_secs(10), phases.recv())
                    .await
                    .expect("periodic loss classification must run")
                    .expect("owning actor must retain its phase observer");
                assert_eq!(phase, Phase::ClassifyingLosses);
            } => {}
        }
        let attempt: String = sqlx::query_scalar(
            "SELECT attempt_id FROM native_close_initial_receipts WHERE request_id = ?1",
        )
        .bind(fixture.command.request_id().to_string())
        .fetch_one(fixture.db.pool())
        .await
        .unwrap();
        let run = CloseRunRef::initial(CloseAttemptId::parse(&attempt).unwrap());
        assert_eq!(
            fixture
                .db
                .get_close_obligation(&attempt)
                .await
                .unwrap()
                .phase(),
            ClosePhase::AwaitingRetirementInspection
        );
        assert_eq!(
            fixture.db.get_close_run(&run).await.unwrap().status,
            CloseRunStatus::Running
        );
        assert!(fixture
            .db
            .list_close_retirement_losses(&attempt)
            .await
            .unwrap()
            .is_empty());
        assert!(fixture
            .db
            .list_close_cleanup_failures(&attempt)
            .await
            .unwrap()
            .is_empty());
        let outbox_count: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM coordinator_watch_events WHERE route_kind = 'mandatory_close_failure'",
        )
        .fetch_one(fixture.db.pool())
        .await
        .unwrap();
        assert_eq!(outbox_count, 0);
        assert_no_initial_inspection_writes(&fixture.db, &attempt).await;
        assert_eq!(backend.fatal_local_authority_fence.owner_count(), 1);
        assert!(!backend
            .fatal_local_authority_fence
            .fatal_authority_loss_is_latched());
        let admission = backend
            .conversation_admission(fixture.target.as_str())
            .await;
        assert!(Arc::clone(&admission).try_lock_owned().is_err());
        assert_eq!(physical_snapshot(&git.root), physical_before_admission);

        // A recollection would add a fourth loss. Retry must use the already
        // collected three-item intent, not this changed filesystem observation.
        std::fs::write(
            git.worktree.join("build/after-inspection.bin"),
            b"not in collected intent",
        )
        .unwrap();
        sqlx::query("DROP TRIGGER reject_loss_classification_outbox")
            .execute(fixture.db.pool())
            .await
            .unwrap();
    }
    #[cfg(target_os = "linux")]
    let gap_before_removal = if let Some((_, mut pause)) = physical_witness {
        tokio::select! {
            output = close.as_mut() => panic!(
                "ordinary physical witness completed before its deletion checkpoint: {}\n{}",
                output.output(),
                physical_close_diagnostics(),
            ),
            reached = pause.reached() => reached.expect("physical deletion must reach the persistence-before-deletion witness"),
        }
        let witness =
            assert_ordinary_linux_gap_before_checkout_removal(&fixture, &git, &scope).await;
        pause.release();
        Some(witness)
    } else {
        None
    };
    let output = tokio::time::timeout(Duration::from_secs(10), close.as_mut())
        .await
        .expect("public native Close must return a bounded admission result");
    drop(close);
    if retry_loss_classification {
        use native_close::NativeCloseInitialContinuationPhase as Phase;

        while let Ok(phase) = phases.try_recv() {
            assert!(
                matches!(
                    phase,
                    Phase::ClassifyingLosses | Phase::ObservingTerminal | Phase::Finished
                ),
                "classification retry must not recollect or dispatch: {phase:?}"
            );
        }
        std::fs::remove_file(git.worktree.join("build/after-inspection.bin")).unwrap();
    }
    if stop_before_admission {
        assert!(
            !output.is_success(),
            "an acknowledged Stop cannot admit Close"
        );
        let rejection: Value = serde_json::from_str(output.output()).unwrap();
        assert_eq!(rejection["code"], "source_refused");
        assert_eq!(close_row_counts(&fixture).await, vec![0; 9]);
        assert_eq!(durable_target_rows(&fixture).await, before_admission);
        assert_eq!(
            fixture
                .db
                .get_conversation_work_scope_context(TARGET_ID)
                .await
                .unwrap()
                .1,
            WorkScopeLifecycle::Active
        );
        assert!(
            !fixture
                .db
                .get_conversation(TARGET_ID)
                .await
                .unwrap()
                .archived
        );
        assert_eq!(physical_snapshot(&git.root), physical_before_admission);
        assert_eq!(directory_identity(&git.admin), git.admin_identity);
        if let Some(reused) = &reused_path {
            assert_eq!(
                directory_identity(&reused.retained_original),
                git.checkout_identity
            );
            assert_eq!(
                git.administrative_directory(&reused.retained_original),
                git.admin
            );
            assert_eq!(
                git.administrative_directory(&git.worktree),
                reused.replacement_admin
            );
            assert_eq!(
                phoenix_core::git::observe_linked_worktree_fingerprint(&git.worktree).as_deref(),
                Some(reused.replacement_fingerprint.as_str())
            );
        } else {
            assert_eq!(directory_identity(&git.worktree), git.checkout_identity);
            assert_eq!(
                phoenix_core::git::observe_linked_worktree_fingerprint(&git.worktree).as_deref(),
                Some(git.fingerprint.as_str())
            );
            assert_eq!(git.administrative_directory(&git.worktree), git.admin);
        }
        assert_eq!(
            std::fs::read(git.worktree.join("tracked.txt")).unwrap(),
            b"durable content\n"
        );
        assert_eq!(
            git.run(&git.repo, &["worktree", "list", "--porcelain", "-z"]),
            registrations_before_admission
        );
        git.assert_untargeted_state_preserved();
    } else if content_blocked {
        use phoenix_core::domain::close::{CloseLossItem, GitPathIdentity};

        assert!(output.is_success(), "{}", output.output());
        let admitted: Value = serde_json::from_str(output.output()).unwrap();
        assert_eq!(admitted["status"], "newly_admitted");
        let attempt =
            CloseAttemptId::parse(admitted["admitted"]["attempt_id"].as_str().unwrap()).unwrap();
        let run = CloseRunRef::initial(attempt.clone());
        // Public ingress releases the response only after exact terminal observation.
        let obligation = fixture
            .db
            .get_close_obligation(attempt.as_str())
            .await
            .unwrap();
        assert_eq!(obligation.phase(), ClosePhase::Completed);
        assert_eq!(
            obligation.close_outcome(),
            Some(CloseCompletionOutcome::CloseIncomplete)
        );
        assert_eq!(
            fixture.db.get_close_run(&run).await.unwrap().status,
            CloseRunStatus::Stopped
        );
        let losses = fixture
            .db
            .list_close_retirement_losses(attempt.as_str())
            .await
            .unwrap();
        assert_eq!(
            losses.len(),
            if reflog_only_commit.is_some() || origin_only_fetched_pin.is_some() {
                1
            } else {
                3 + usize::from(public_captured_retry)
            }
        );
        if let Some(commit) = reflog_only_commit
            .as_ref()
            .or(origin_only_fetched_pin.as_ref())
        {
            assert!(losses.iter().any(|loss| {
                loss.scope == scope
                    && loss.item == CloseLossItem::DetachedUnreachableCommit(commit.clone())
            }));
        }
        if public_captured_retry && origin_only_fetched_pin.is_none() {
            assert!(losses.iter().any(|loss| {
                loss.scope == scope
                    && loss.item
                        == CloseLossItem::UntrackedNonIgnoredPath(GitPathIdentity::from_bytes(
                            b"untracked.txt".to_vec(),
                        ))
            }));
        }
        if public_captured_retry {
            captured_retry_run = Some(run.clone());
        }
        if reflog_only_commit.is_none() && origin_only_fetched_pin.is_none() {
            for item in [
                CloseLossItem::UnstagedTrackedPath(GitPathIdentity::from_bytes(
                    b"tracked.txt".to_vec(),
                )),
                CloseLossItem::IgnoredPath(GitPathIdentity::from_bytes(b"build/a.bin".to_vec())),
                CloseLossItem::IgnoredPath(GitPathIdentity::from_bytes(b"build/b.bin".to_vec())),
            ] {
                assert!(losses
                    .iter()
                    .any(|loss| loss.scope == scope && loss.item == item));
            }
        }
        let certainty: String = sqlx::query_scalar(
            "SELECT stop_certainty FROM close_cleanup_failures WHERE attempt_id = ?1",
        )
        .bind(attempt.as_str())
        .fetch_one(fixture.db.pool())
        .await
        .unwrap();
        assert_eq!(certainty, "shutdown_uncertain");
        let failures = fixture
            .db
            .list_close_cleanup_failures(attempt.as_str())
            .await
            .unwrap();
        assert_eq!(failures.len(), 1);
        let events: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM coordinator_watch_events WHERE mandatory_failure_occurrence_id = ?1",
        ).bind(&failures[0].occurrence.failure_occurrence_id).fetch_one(fixture.db.pool()).await.unwrap();
        assert_eq!(events, 1);
        assert_eq!(
            close_row_counts(&fixture).await,
            vec![1, 1, 0, 1, 0, 0, 0, 0, 1]
        );
        assert!(
            !fixture
                .db
                .get_conversation(TARGET_ID)
                .await
                .unwrap()
                .archived
        );
        assert_eq!(
            fixture
                .db
                .get_conversation_work_scope_context(TARGET_ID)
                .await
                .unwrap()
                .1,
            WorkScopeLifecycle::Active
        );
        assert_eq!(physical_snapshot(&git.root), physical_before_admission);
        assert_eq!(directory_identity(&git.worktree), git.checkout_identity);
        assert_eq!(directory_identity(&git.admin), git.admin_identity);
        if let Some(pin) = origin_only_fetched_pin.as_ref() {
            let pin = pin.as_str();
            assert_eq!(
                git.run(&git.worktree, &["rev-parse", "HEAD"]),
                format!("{pin}\n").as_bytes(),
                "the untouched target remains checked out directly at the fetched OID"
            );
            assert!(
                git.worktree.is_dir(),
                "the exact target checkout remains present"
            );
            assert!(
                git.admin.is_dir(),
                "the exact target registration remains present"
            );
            assert!(git.worktree_status().is_empty());
        }
        if matches!(journey, WorktreeJourney::ReflogOnlyBlocker) {
            assert_eq!(
                git.run(&git.worktree, &["rev-parse", "HEAD"]),
                git.run(&git.repo, &["rev-parse", "refs/heads/main"]),
                "blocked reflog-only loss leaves detached HEAD at ancestor A"
            );
            assert!(
                git.admin.is_dir(),
                "the exact target admin remains registered"
            );
            assert!(
                git.worktree.is_dir(),
                "the exact target checkout remains present"
            );
        }
        let before_replay = durable_native_close_rows(&fixture, &run).await;
        let replay = tokio::time::timeout(Duration::from_secs(10), tool.run(input, context))
            .await
            .expect("blocked exact-source replay must be bounded");
        assert!(replay.is_success(), "{}", replay.output());
        let replay: Value = serde_json::from_str(replay.output()).unwrap();
        assert_eq!(replay["status"], "replay");
        assert_eq!(replay["admitted"], admitted["admitted"]);
        assert_eq!(
            durable_native_close_rows(&fixture, &run).await,
            before_replay
        );
        assert_eq!(physical_snapshot(&git.root), physical_before_admission);
        git.assert_untargeted_state_preserved();
        if matches!(journey, WorktreeJourney::ReinspectCapturedLossAfterCleanup) {
            use crate::runtime::close_retirement::captured_loss_retry::collect_captured_loss_retry_inspection;

            let retained = fixture
                .db
                .read_native_close_captured_loss_retry_context(&fixture.target, &run)
                .await
                .unwrap();
            assert_eq!(retained.initial_command(), &fixture.command);
            assert_eq!(retained.failed_run(), &run);
            assert_eq!(retained.losses(), losses.as_slice());
            assert_eq!(retained.failure(), &failures[0].occurrence);
            assert_eq!(retained.scopes().len(), 1);
            assert_eq!(retained.scopes()[0].scope, scope);
            assert_eq!(
                retained.scopes()[0].captured_worktree,
                Some(CapturedWorktreeIdentity::Resolved(
                    original_worktree.clone()
                ))
            );
            assert_eq!(retained.inspections().len(), 1);
            assert_eq!(retained.inspections()[0].target.scope, scope);

            let dirty = collect_captured_loss_retry_inspection(&retained)
                .await
                .unwrap();
            assert_eq!(dirty.initial_command, fixture.command);
            assert_eq!(dirty.failed_run, run);
            assert_eq!(dirty.request.attempt_id, attempt);
            assert_eq!(dirty.request.scopes.len(), 1);
            assert_eq!(dirty.request.scopes[0].scope, scope);
            assert_eq!(dirty.request.scopes[0].losses.len(), losses.len());
            for loss in &losses {
                assert!(dirty.request.scopes[0].losses.contains(&loss.item));
            }
            assert_ne!(
                &dirty.request.scopes[0].snapshot,
                &retained.inspections()[0].snapshot
            );
            assert_eq!(physical_snapshot(&git.root), physical_before_admission);
            assert_eq!(
                durable_native_close_rows(&fixture, &run).await,
                before_replay
            );

            // Separate fixture cleanup, not a native Close retirement effect.
            std::fs::write(git.worktree.join("tracked.txt"), b"durable content\n").unwrap();
            std::fs::remove_file(git.worktree.join("build/a.bin")).unwrap();
            std::fs::remove_file(git.worktree.join("build/b.bin")).unwrap();
            std::fs::remove_dir(git.worktree.join("build")).unwrap();
            let physical_after_cleanup = physical_snapshot(&git.root);

            let clean = collect_captured_loss_retry_inspection(&retained)
                .await
                .unwrap();
            assert_eq!(clean.initial_command, fixture.command);
            assert_eq!(clean.failed_run, run);
            assert_eq!(clean.request.attempt_id, attempt);
            assert_eq!(clean.request.scopes.len(), dirty.request.scopes.len());
            assert_eq!(clean.request.scopes[0].scope, dirty.request.scopes[0].scope);
            assert!(clean.request.scopes[0].losses.is_empty());
            assert_ne!(
                clean.request.scopes[0].snapshot.generation(),
                dirty.request.scopes[0].snapshot.generation()
            );
            assert_ne!(
                clean.request.scopes[0].snapshot.fingerprint(),
                dirty.request.scopes[0].snapshot.fingerprint()
            );
            assert_ne!(
                &clean.request.scopes[0].snapshot,
                &retained.inspections()[0].snapshot
            );
            assert_eq!(
                fixture
                    .db
                    .read_native_close_captured_loss_retry_context(&fixture.target, &run)
                    .await
                    .unwrap(),
                retained
            );
            assert_eq!(
                fixture
                    .db
                    .list_close_retirement_losses(attempt.as_str())
                    .await
                    .unwrap(),
                losses
            );
            assert_eq!(
                fixture
                    .db
                    .list_close_cleanup_failures(attempt.as_str())
                    .await
                    .unwrap(),
                failures
            );
            assert_eq!(
                durable_native_close_rows(&fixture, &run).await,
                before_replay
            );
            assert_eq!(
                close_row_counts(&fixture).await,
                vec![1, 1, 0, 1, 0, 0, 0, 0, 1],
                "reinspection alone grants no new run, anchor, inventory, dispatch or retirement"
            );
            assert_eq!(physical_snapshot(&git.root), physical_after_cleanup);
            assert_eq!(directory_identity(&git.worktree), git.checkout_identity);
            assert_eq!(directory_identity(&git.admin), git.admin_identity);
            assert_eq!(
                git.run(&git.repo, &["worktree", "list", "--porcelain", "-z"]),
                registrations_before_admission
            );
            git.assert_untargeted_state_preserved();
        }
    } else if matches!(journey, WorktreeJourney::RefuseDescriptorWriter) {
        assert!(output.is_success(), "{}", output.output());
        let admitted: Value = serde_json::from_str(output.output()).unwrap();
        assert_eq!(admitted["status"], "newly_admitted");
        assert_eq!(admitted["admitted"]["run_ordinal"], 1);
        let attempt =
            CloseAttemptId::parse(admitted["admitted"]["attempt_id"].as_str().unwrap()).unwrap();
        assert_public_descriptor_veto(
            &fixture,
            &git,
            &scope,
            attempt,
            &registrations_before_admission,
        )
        .await;
    } else {
        assert!(output.is_success(), "{}", output.output());
        let admitted: Value = serde_json::from_str(output.output()).unwrap();
        assert_eq!(admitted["status"], "newly_admitted");
        assert_eq!(
            admitted["admitted"]["product_conversation_id"],
            fixture.target.as_str()
        );
        assert_eq!(admitted["admitted"]["run_ordinal"], 1);
        assert!(
            admitted.get("closed").is_none(),
            "admission must not claim completion"
        );
        let attempt =
            CloseAttemptId::parse(admitted["admitted"]["attempt_id"].as_str().unwrap()).unwrap();
        let run = CloseRunRef::initial(attempt.clone());
        // The registered tool serializes only an admission receipt, but the
        // newly admitted actor continuation retains its response sender until
        // release_if_exactly_terminal observes this exact run and obligation.
        // Thus the awaited response is the terminal fence; the actor's terminal
        // observation path may release it without a Finished phase notification.
        // Public observe reads retained state; it is not a completion barrier.
        let obligation = fixture
            .db
            .get_close_obligation(attempt.as_str())
            .await
            .unwrap();
        assert_eq!(obligation.phase(), ClosePhase::Completed);
        assert_eq!(obligation.attempt_id(), &attempt);
        assert_eq!(obligation.product_conversation_id(), &fixture.target);
        let receipt: (String, String, String, String, String, String, String, i64, String) =
            sqlx::query_as(
                "SELECT request_id, source_transcript_id, source_message_id, source_tool_use_id,
                        request_fingerprint, product_conversation_id, attempt_id, run_ordinal, intent
                 FROM native_close_initial_receipts",
            )
            .fetch_one(fixture.db.pool())
            .await
            .unwrap();
        assert_eq!(receipt.0, fixture.command.request_id().to_string());
        assert_eq!(receipt.0, admitted["request_id"].as_str().unwrap());
        assert_eq!(receipt.1, fixture.source_transcript_id);
        assert_eq!(receipt.2, fixture.source.message_id);
        assert_eq!(receipt.3, fixture.source.tool_use_id);
        assert_eq!(receipt.4, fixture.command.fingerprint());
        assert_eq!(receipt.5, fixture.target.as_str());
        assert_eq!(receipt.6, attempt.as_str());
        assert_eq!(receipt.7, 1);
        assert_eq!(receipt.8, "initial");
        assert_eq!(
            obligation.close_outcome(),
            Some(CloseCompletionOutcome::Archived),
            "public Worktree Close retained cleanup attention; durable evidence: {}\n{}",
            worktree_close_failure_evidence(&fixture, &run).await,
            physical_close_diagnostics(),
        );
        assert_eq!(
            fixture.db.get_close_run(&run).await.unwrap().status,
            CloseRunStatus::Completed
        );
        let snapshot = obligation
            .snapshot()
            .cloned()
            .expect("physical completion retains its authorized retirement snapshot");
        // The original anchor is available after inventory capture, not at
        // admission. Completion and both independent resources must use it.
        let (generation, fingerprint): (String, String) = sqlx::query_as(
            "SELECT inspection_generation, inspection_fingerprint
             FROM close_original_retirement_anchors WHERE attempt_id = ?1",
        )
        .bind(attempt.as_str())
        .fetch_one(fixture.db.pool())
        .await
        .unwrap();
        assert_eq!(
            snapshot,
            CloseRetirementSnapshot::parse(generation, fingerprint).unwrap()
        );
        let captured = fixture
            .db
            .list_close_attempt_scopes(attempt.as_str())
            .await
            .unwrap();
        assert_eq!(captured.len(), 1);
        assert_eq!(captured[0].scope, scope);
        assert_eq!(
            captured[0].captured_worktree,
            Some(CapturedWorktreeIdentity::Resolved(
                original_worktree.clone()
            ))
        );
        let expected = fixture
            .db
            .list_close_expected_retirement_resources(attempt.as_str())
            .await
            .unwrap();
        assert_eq!(
            expected.len(),
            2,
            "Worktree-only must not depend on process workers or coverage"
        );
        let worktrees: Vec<_> = expected
            .iter()
            .filter(|item| item.resource.kind() == RetiredResourceKind::Worktree)
            .collect();
        let scopes: Vec<_> = expected
            .iter()
            .filter(|item| item.resource.kind() == RetiredResourceKind::WorkScope)
            .collect();
        assert_eq!(worktrees.len(), 1);
        assert_eq!(
            scopes.len(),
            1,
            "independent WorkScope is a distinct retirement resource"
        );
        assert_eq!(
            worktrees[0].resource.identity(),
            &LossItemIdentity::Worktree(original_worktree)
        );
        assert_eq!(
            scopes[0].resource.identity(),
            &LossItemIdentity::Opaque(OpaqueIdentity::parse(scope.as_str()).unwrap())
        );
        let cleanup_plan = fixture
            .db
            .close_worktree_cleanup_plan(&attempt, &scope, &snapshot, &worktrees[0].resource)
            .await
            .unwrap()
            .expect("physical Worktree removal retains its exact original admin plan");
        assert_eq!(cleanup_plan.administrative_dir, git.admin);
        assert_eq!(
            cleanup_plan.administrative_dir_incarnation,
            format!(
                "git_admin_dir_v1:{}:{}",
                git.admin_identity.0, git.admin_identity.1
            )
        );
        let tombstone = cleanup_plan
            .final_tombstone
            .as_ref()
            .expect("physical removal retains its descriptor-bound final object");
        assert_eq!(tombstone.object_device, Some(git.checkout_identity.0));
        assert_eq!(tombstone.object_inode, Some(git.checkout_identity.1));
        let outcomes = fixture
            .db
            .list_close_retirement_evidence(attempt.as_str())
            .await
            .unwrap();
        assert_eq!(outcomes.len(), 2);
        assert!(
            fixture
                .db
                .list_close_retirement_losses(attempt.as_str())
                .await
                .unwrap()
                .is_empty(),
            "the detached checkout at preserved main has no at-risk loss rows"
        );
        for item in &expected {
            assert_eq!(item.attempt_id, attempt);
            assert_eq!(item.scope, scope);
            assert_eq!(item.snapshot, snapshot);
            assert!(fixture
                .db
                .close_retirement_resource_was_dispatched(
                    &attempt,
                    &scope,
                    &snapshot,
                    &item.resource,
                )
                .await
                .unwrap());
            let matching: Vec<_> = outcomes
                .iter()
                .filter(|outcome| outcome.resource == item.resource)
                .collect();
            assert_eq!(matching.len(), 1);
            assert_eq!(matching[0].scope, scope);
            assert_eq!(matching[0].attempt_id, attempt);
            assert_eq!(matching[0].snapshot, snapshot);
            assert_eq!(
                matching[0].outcome,
                RetirementOutcome::Retired,
                "physical success is not adopted absence"
            );
        }
        assert_eq!(
            fixture
                .db
                .get_conversation_work_scope_context(TARGET_ID)
                .await
                .unwrap()
                .1,
            WorkScopeLifecycle::Retired
        );
        #[cfg(target_os = "linux")]
        if let Some((observation, moved_checkout)) = gap_before_removal {
            assert_eq!(
                fixture
                    .db
                    .list_close_writer_observations(&run, &scope)
                    .await
                    .unwrap(),
                [observation],
                "the exact pre-removal gap must survive terminal completion",
            );
            assert_eq!(
                moved_checkout.symlink_metadata().unwrap_err().kind(),
                std::io::ErrorKind::NotFound,
                "the exact checkout witnessed in quarantine must no longer exist",
            );
        }
        // Do not let a dangling symlink masquerade as physical removal.
        assert_eq!(
            std::fs::symlink_metadata(&git.worktree).unwrap_err().kind(),
            std::io::ErrorKind::NotFound,
            "the actual original checkout must be removed"
        );
        assert_eq!(
            std::fs::symlink_metadata(&git.admin).unwrap_err().kind(),
            std::io::ErrorKind::NotFound,
            "the exact captured Git admin registration must be removed"
        );
        let registrations = git.run(&git.repo, &["worktree", "list", "--porcelain", "-z"]);
        let expected_registration = [
            b"worktree ".as_slice(),
            git.worktree.as_os_str().as_bytes(),
            b"\0",
        ]
        .concat();
        assert!(!registrations
            .windows(expected_registration.len())
            .any(|entry| entry == expected_registration));
        let original_listing = String::from_utf8(git.original_registrations.clone()).unwrap();
        let original_record_prefix = String::from_utf8(expected_registration).unwrap();
        let expected_remaining: Vec<_> = original_listing
            .split("\0\0")
            .filter(|record| !record.starts_with(&original_record_prefix))
            .collect();
        let actual_listing = String::from_utf8(registrations.clone()).unwrap();
        assert_eq!(
            actual_listing.split("\0\0").collect::<Vec<_>>(),
            expected_remaining,
            "only the exact original linked registration may disappear"
        );
        git.assert_untargeted_state_preserved();
        let target = fixture.db.get_conversation(TARGET_ID).await.unwrap();
        assert!(
            target.archived,
            "successful Close publishes Closed rather than only deleting resources"
        );
        assert_eq!(target.attached_work_scope_id.as_ref(), Some(&scope));
        assert_eq!(
            fixture
                .db
                .read_ordinary_product_conversation_metadata(TARGET_ID)
                .await
                .unwrap()
                .lifecycle,
            OrdinaryProductConversationLifecycle::History
        );
        let outcome_message_id = format!("close-outcome:{}", attempt.as_str());
        let messages = fixture.db.get_messages(TARGET_ID).await.unwrap();
        let close_messages: Vec<_> = messages
            .iter()
            .filter(|message| message.message_id == outcome_message_id)
            .collect();
        assert_eq!(close_messages.len(), 1);
        assert_eq!(
            messages.len(),
            1,
            "History contains exactly the Close outcome"
        );
        assert_eq!(
            close_messages[0].content.to_json(),
            phoenix_core::domain::db_schema::MessageContent::system(format!(
                "Close attempt {attempt} completed; this conversation is now archived in History."
            ))
            .to_json()
        );
        assert_eq!(
            close_row_counts(&fixture).await,
            vec![1, 1, 1, 1, 1, 2, 2, 2, 1],
            "one original run dispatches and physically retires exactly two resources"
        );
        let before_replay = durable_native_close_rows(&fixture, &run).await;
        let physical_before_replay = physical_snapshot(&git.root);
        // Simulate losing the first response: redeliver the original exact source
        // invocation, not a fresh tool id, retry run, fake delete or direct worker.
        let replay = tokio::time::timeout(Duration::from_secs(10), tool.run(input, context))
            .await
            .expect("exact-source admission replay must be bounded");
        assert!(replay.is_success(), "{}", replay.output());
        let replay: Value = serde_json::from_str(replay.output()).unwrap();
        assert_eq!(replay["status"], "replay");
        assert_eq!(replay["request_id"], admitted["request_id"]);
        assert_eq!(replay["admitted"], admitted["admitted"]);
        assert_eq!(
            durable_native_close_rows(&fixture, &run).await,
            before_replay,
            "lost-response replay must not create another run, dispatch, outcome, or retirement effect"
        );
        assert_eq!(physical_snapshot(&git.root), physical_before_replay);
        assert_eq!(
            fixture
                .db
                .close_worktree_cleanup_plan(&attempt, &scope, &snapshot, &worktrees[0].resource)
                .await
                .unwrap(),
            Some(cleanup_plan)
        );
        assert_eq!(
            fixture
                .db
                .list_close_retirement_evidence(attempt.as_str())
                .await
                .unwrap(),
            outcomes
        );
        assert_eq!(
            git.run(&git.repo, &["worktree", "list", "--porcelain", "-z"]),
            registrations
        );
        assert_eq!(
            std::fs::symlink_metadata(&git.worktree).unwrap_err().kind(),
            std::io::ErrorKind::NotFound
        );
        assert_eq!(
            std::fs::symlink_metadata(&git.admin).unwrap_err().kind(),
            std::io::ErrorKind::NotFound
        );
        git.assert_untargeted_state_preserved();
    }
    assert_eq!(physical_snapshot(&git.sibling), sibling_before_admission);
    assert_eq!(
        physical_snapshot(&git.sibling_admin),
        sibling_admin_before_admission
    );
    if let Some(run) = &captured_retry_run {
        assert!(output.is_success(), "{}", output.output());
        captured_loss_public_retry::acknowledge_public_initial_result(
            &fixture,
            run,
            output.output(),
        )
        .await;
    }
    event_tx.send(Event::Shutdown).await.unwrap();
    tokio::time::timeout(Duration::from_secs(10), running)
        .await
        .expect("source actor must shut down after qualification")
        .unwrap();
    if let Some(run) = captured_retry_run {
        use crate::runtime::executor::native_close_retry::test_hooks::Point;
        use captured_loss_public_retry::RetryJourney;

        fixture
            .db
            .update_conversation_state(&fixture.source_transcript_id, &ConvState::Idle)
            .await
            .unwrap();
        fixture
            .db
            .read_native_close_captured_loss_retry_context(&fixture.target, &run)
            .await
            .expect("acknowledged initial result must remain eligible after source shutdown");

        let retry_journey = match journey {
            WorktreeJourney::FetchedPinPublicRetry => {
                RetryJourney::PreserveOriginPin(origin_only_fetched_pin.as_ref().unwrap())
            }
            WorktreeJourney::CapturedLossPublicRetryStoppedDuringAssessment => {
                RetryJourney::StopAt(Point::CapturedLossAssessmentReady)
            }
            WorktreeJourney::CapturedLossPublicRetryActorAbortAfterAdmission => {
                RetryJourney::ActorAbortAt(Point::RetryAdmissionCommittedBeforeTransfer)
            }
            WorktreeJourney::CapturedLossPublicRetryActorAbortBeforeWorktreeDispatch => {
                RetryJourney::ActorAbortAt(Point::WorktreeDispatchBeforeWriter)
            }
            WorktreeJourney::CapturedLossPublicRetryStoppedBeforeWorktreeDispatch => {
                RetryJourney::StopAt(Point::WorktreeDispatchBeforeWriter)
            }
            WorktreeJourney::CapturedLossPublicRetryStoppedDuringPreparation => {
                RetryJourney::StopAt(Point::WorktreePreparationReady)
            }
            WorktreeJourney::CapturedLossPublicRetryStoppedBeforePhysicalObservation => {
                RetryJourney::StopAt(Point::PhysicalBeforeObservation)
            }
            WorktreeJourney::CapturedLossPublicRetryStoppedDuringPhysicalMutation => {
                RetryJourney::StopAt(Point::PhysicalBeforeMutation)
            }
            WorktreeJourney::CapturedLossPublicRetryResumedDuringPhysicalMutation => {
                RetryJourney::ResumeAt(Point::PhysicalBeforeMutation)
            }
            WorktreeJourney::CapturedLossPublicRetryFinalWriterGap => RetryJourney::FinalWriterGap,
            _ => RetryJourney::Uninterrupted,
        };
        captured_loss_public_retry::retry_after_public_capture(
            &fixture,
            &mut git,
            backend,
            &scope,
            &run,
            retry_journey,
        )
        .await;
    }
}

// Fixed schema queries: no dynamic column discovery or JSON encoding of blobs.
// Counts catch duplicate runs/effects; typed reads below compare their contents.
async fn close_row_counts(fixture: &CloseFixture) -> Vec<i64> {
    let mut counts = Vec::new();
    for query in [
        "SELECT COUNT(*) FROM close_obligations",
        "SELECT COUNT(*) FROM close_runs",
        "SELECT COUNT(*) FROM close_original_retirement_anchors",
        "SELECT COUNT(*) FROM close_attempt_scopes",
        "SELECT COUNT(*) FROM close_retirement_inventories",
        "SELECT COUNT(*) FROM close_expected_retirement_resources",
        "SELECT COUNT(*) FROM close_retirement_resource_dispatches",
        "SELECT COUNT(*) FROM close_retirement_resources",
        "SELECT COUNT(*) FROM native_close_initial_receipts",
    ] {
        counts.push(
            sqlx::query_scalar::<_, i64>(query)
                .fetch_one(fixture.db.pool())
                .await
                .unwrap(),
        );
    }
    counts
}

async fn durable_target_rows(fixture: &CloseFixture) -> Value {
    let target = fixture.db.get_conversation(TARGET_ID).await.unwrap();
    let scope: String = sqlx::query_scalar(
        "SELECT json_array(id, authority_kind, lifecycle, environment_kind, cwd,
                           worktree_path, branch_name, base_branch, worktree_id,
                           worktree_fingerprint, created_at, updated_at, retired_at,
                           retired_reason)
         FROM work_scopes
         WHERE id = (SELECT work_scope_id FROM conversations WHERE id = ?1)",
    )
    .bind(TARGET_ID)
    .fetch_one(fixture.db.pool())
    .await
    .unwrap();
    let metadata = fixture
        .db
        .read_ordinary_product_conversation_metadata(TARGET_ID)
        .await
        .unwrap();
    let messages = fixture.db.get_messages(TARGET_ID).await.unwrap();
    serde_json::json!({
        "target": target,
        "scope": scope,
        "lifecycle": metadata.lifecycle,
        "messages": messages,
    })
}

async fn assert_public_descriptor_veto(
    fixture: &CloseFixture,
    git: &DisposableGit,
    scope: &WorkScopeId,
    attempt: CloseAttemptId,
    registrations: &[u8],
) {
    use crate::db::{
        CloseFileWriteAccess, CloseWriterAuthority, CloseWriterDetector, CloseWriterObservation,
    };

    let run = CloseRunRef::initial(attempt.clone());
    let obligation = fixture
        .db
        .get_close_obligation(attempt.as_str())
        .await
        .unwrap();
    assert_eq!(
        obligation.close_outcome(),
        Some(CloseCompletionOutcome::ArchivedCleanupAttention),
        "positive writer veto should archive with actionable cleanup attention: {}\n{}",
        worktree_close_failure_evidence(fixture, &run).await,
        physical_close_diagnostics(),
    );
    assert_eq!(
        fixture.db.get_close_run(&run).await.unwrap().status,
        CloseRunStatus::Stopped,
        "positive writer veto must stop the exact run: {}\n{}",
        worktree_close_failure_evidence(fixture, &run).await,
        physical_close_diagnostics(),
    );
    let observations = fixture
        .db
        .list_close_writer_observations(&run, scope)
        .await
        .unwrap();
    let [entry] = observations.as_slice() else {
        panic!("expected one positive observation: {observations:?}");
    };
    assert_eq!(entry.run, run);
    let CloseWriterObservation::Authority {
        detector: CloseWriterDetector::LinuxDescriptor,
        authority: CloseWriterAuthority::WritableFile(CloseFileWriteAccess::WriteOnly),
        process,
        matched_path,
    } = &entry.observation
    else {
        panic!("expected current writable descriptor: {entry:?}");
    };
    assert_eq!(process.pid, std::process::id());
    assert_eq!(matched_path.file_name().unwrap(), "tracked.txt");
    let retained = matched_path.parent().unwrap();
    assert_eq!(directory_identity(retained), git.checkout_identity);
    assert_eq!(std::fs::read(matched_path).unwrap(), b"durable content\n");
    assert_eq!(directory_identity(&git.admin), git.admin_identity);
    assert_eq!(
        std::fs::read(git.admin.join("gitdir")).unwrap(),
        format!("{}\n", git.worktree.join(".git").display()).into_bytes(),
    );
    assert_retained_registration(git, registrations);
    assert_eq!(
        fixture
            .db
            .read_ordinary_product_conversation_metadata(TARGET_ID)
            .await
            .unwrap()
            .lifecycle,
        OrdinaryProductConversationLifecycle::History,
    );
}

fn assert_retained_registration(git: &DisposableGit, registrations: &[u8]) {
    let listing = git.run(&git.repo, &["worktree", "list", "--porcelain", "-z"]);
    let checkout_entry = [b"worktree ", git.worktree.as_os_str().as_bytes()].concat();
    let mut in_checkout_entry = false;
    let actual: Vec<_> = listing
        .split(|byte| *byte == 0)
        .filter(|field| {
            if field.starts_with(b"worktree ") {
                in_checkout_entry = *field == checkout_entry;
            }
            // With the original path absent, Git may mark the retained entry prunable.
            !(in_checkout_entry && field.starts_with(b"prunable "))
        })
        .collect();
    assert_eq!(
        actual,
        registrations.split(|byte| *byte == 0).collect::<Vec<_>>()
    );
}

#[cfg(target_os = "linux")]
async fn assert_ordinary_linux_gap_before_checkout_removal(
    fixture: &CloseFixture,
    git: &DisposableGit,
    scope: &WorkScopeId,
) -> (phoenix_db::RecordCloseWriterObservationRequest, PathBuf) {
    use crate::db::{CloseWriterDetector, CloseWriterObservation};

    let attempt: String = sqlx::query_scalar(
        "SELECT attempt_id FROM native_close_initial_receipts WHERE request_id = ?1",
    )
    .bind(fixture.command.request_id().to_string())
    .fetch_one(fixture.db.pool())
    .await
    .unwrap();
    let attempt = CloseAttemptId::parse(attempt).unwrap();
    let run = CloseRunRef::initial(attempt.clone());
    assert_eq!(
        fixture.db.get_close_run(&run).await.unwrap().status,
        CloseRunStatus::Running,
    );
    let expected = fixture
        .db
        .list_close_expected_retirement_resources(attempt.as_str())
        .await
        .unwrap();
    let worktree = expected
        .iter()
        .find(|item| &item.scope == scope && item.resource.kind() == RetiredResourceKind::Worktree)
        .expect("sealed capture must contain the exact Worktree");
    let cleanup = fixture
        .db
        .close_worktree_cleanup_plan(&attempt, scope, &worktree.snapshot, &worktree.resource)
        .await
        .unwrap()
        .unwrap();
    let object = cleanup.final_tombstone.unwrap().root.join("object");
    assert_eq!(directory_identity(&object), git.checkout_identity);
    assert_eq!(
        std::fs::read(object.join("tracked.txt")).unwrap(),
        b"durable content\n",
    );
    assert_eq!(cleanup.administrative_dir, git.admin);
    assert_eq!(directory_identity(&git.admin), git.admin_identity);
    // The original path is absent while quarantined, so Git can label the entry
    // prunable. The exact registration itself must still exist.
    let expected_registration = [b"worktree ", git.worktree.as_os_str().as_bytes()].concat();
    assert!(git
        .run(&git.repo, &["worktree", "list", "--porcelain", "-z"])
        .split(|byte| *byte == 0)
        .any(|field| field == expected_registration));

    let value = std::env::var("PHOENIX_TEST_OPAQUE_CLOSE_PID").unwrap();
    let pid: u32 = value.parse().expect("ordinary-runner opaque fixture PID");
    let path = format!("/proc/{pid}/exe");
    assert_eq!(
        std::fs::read_link(&path).unwrap_err().kind(),
        std::io::ErrorKind::PermissionDenied
    );
    let observations = fixture
        .db
        .list_close_writer_observations(&run, scope)
        .await
        .unwrap();
    let diagnostics = physical_close_diagnostics();
    assert!(
        diagnostics.lines().any(|line| {
            line.contains("operation=\"process_exe_read_link\"")
                && line.contains(&path)
                && line.contains("error_kind=PermissionDenied")
        }),
        "the production scanner must encounter the opaque fixture: {path}\n{observations:?}\n{diagnostics}",
    );
    assert_eq!(
        observations.len(),
        1,
        "one representative immutable observation"
    );
    let entry = &observations[0];
    assert_eq!(entry.run, run);
    assert_eq!(&entry.scope, scope);
    assert_eq!(entry.snapshot, worktree.snapshot);
    assert_eq!(entry.resource, worktree.resource);
    assert!(matches!(
        entry.observation,
        CloseWriterObservation::InspectionGap {
            detector: CloseWriterDetector::LinuxDescriptor,
            ..
        }
    ));
    eprintln!(
        "ordinary Linux: opaque process witnessed; durable gap precedes removal of the exact checkout and registration"
    );
    (entry.clone(), object)
}

// Failure diagnostics must not replace the original outcome with a query panic.
// Replay snapshots remain strict: a query failure there is itself a test failure.
async fn worktree_close_failure_evidence(fixture: &CloseFixture, run: &CloseRunRef) -> String {
    let evidence = fixture
        .db
        .list_close_retirement_evidence(run.attempt_id.as_str())
        .await;
    let history = sqlx::query_as::<_, (String, Option<String>, Option<String>)>(
        "SELECT proof_kind, residual_reason, detail
         FROM close_retirement_resource_history WHERE attempt_id = ?1 ORDER BY history_id",
    )
    .bind(run.attempt_id.as_str())
    .fetch_all(fixture.db.pool())
    .await;
    let scopes = fixture
        .db
        .list_close_attempt_scopes(run.attempt_id.as_str())
        .await;
    let mut writers = Vec::new();
    if let Ok(captured) = &scopes {
        for scope in captured {
            let observations = fixture
                .db
                .list_close_writer_observations(run, &scope.scope)
                .await;
            writers.push(format!("scope {:?}: {observations:?}", scope.scope));
        }
    }
    let scanner_pid = std::process::id();
    format!(
        "retirement evidence: {evidence:?}; retirement history: {history:?}; scanner_pid: {scanner_pid}; captured scopes: {scopes:?}; writer observations: {writers:?}"
    )
}

async fn durable_native_close_writer_rows(
    fixture: &CloseFixture,
    run: &CloseRunRef,
) -> Vec<String> {
    let attempt = run.attempt_id.as_str();
    sqlx::query_scalar(
        "SELECT json_array(product_conversation_id, attempt_id, run_ordinal, scope,
                           inspection_generation, inspection_fingerprint, resource_kind,
                           identity_kind, identity_codec, quote(identity_value), detector, pid,
                           incarnation, quote(executable), quote(matched_path), matched_kind,
                           access, authority, gap)
         FROM close_writer_observations WHERE attempt_id = ?1 AND run_ordinal = ?2
         ORDER BY scope, detector",
    )
    .bind(attempt)
    .bind(run.ordinal.get())
    .fetch_all(fixture.db.pool())
    .await
    .unwrap()
}

async fn durable_native_close_rows(fixture: &CloseFixture, run: &CloseRunRef) -> Value {
    let attempt = run.attempt_id.as_str();
    let obligation = fixture.db.get_close_obligation(attempt).await.unwrap();
    let persisted_run = fixture.db.get_close_run(run).await.unwrap();
    let scopes = fixture.db.list_close_attempt_scopes(attempt).await.unwrap();
    // A content-blocked initial run has no sealed inventory. The authority
    // reader correctly refuses that state; snapshot the actual rows instead of
    // inventing an empty authoritative inventory or ignoring a reader error.
    let expected: Vec<String> = sqlx::query_scalar(
        "SELECT json_array(attempt_id, scope, inspection_generation,
                           inspection_fingerprint, resource_kind, identity_kind,
                           identity_codec, quote(identity_value))
         FROM close_expected_retirement_resources WHERE attempt_id = ?1
         ORDER BY scope, inspection_generation, inspection_fingerprint,
                  resource_kind, identity_kind, identity_value",
    )
    .bind(attempt)
    .fetch_all(fixture.db.pool())
    .await
    .unwrap();
    let evidence = fixture
        .db
        .list_close_retirement_evidence(attempt)
        .await
        .unwrap();
    let anchor: Option<(String, String)> = sqlx::query_as(
        "SELECT inspection_generation, inspection_fingerprint
         FROM close_original_retirement_anchors WHERE attempt_id = ?1",
    )
    .bind(attempt)
    .fetch_optional(fixture.db.pool())
    .await
    .unwrap();
    // `quote` preserves identity values even if their storage class is BLOB.
    let dispatches: Vec<String> = sqlx::query_scalar(
        "SELECT json_array(attempt_id, scope, inspection_generation,
                           inspection_fingerprint, resource_kind, identity_kind,
                           identity_codec, quote(identity_value), dispatched_at_us)
         FROM close_retirement_resource_dispatches WHERE attempt_id = ?1
         ORDER BY scope, resource_kind, identity_kind, identity_value",
    )
    .bind(attempt)
    .fetch_all(fixture.db.pool())
    .await
    .unwrap();
    let receipt: String = sqlx::query_scalar(
        "SELECT json_array(request_id, source_transcript_id, source_message_id,
                           source_tool_use_id, request_fingerprint, product_conversation_id,
                           attempt_id, run_ordinal, intent)
         FROM native_close_initial_receipts WHERE attempt_id = ?1 AND intent = 'initial'",
    )
    .bind(attempt)
    .fetch_one(fixture.db.pool())
    .await
    .unwrap();
    let run_times: (i64, Option<i64>) = sqlx::query_as(
        "SELECT created_at_us, ended_at_us
         FROM close_runs WHERE attempt_id = ?1 AND run_ordinal = ?2",
    )
    .bind(attempt)
    .bind(run.ordinal.get())
    .fetch_one(fixture.db.pool())
    .await
    .unwrap();
    let writer_observations = durable_native_close_writer_rows(fixture, run).await;
    let process_successes: Vec<(String, String, String, String, i64)> = sqlx::query_as(
        "SELECT scope, resource_kind, identity_value, outcome, observed_at_us
         FROM close_process_step_successes WHERE attempt_id = ?1 AND run_ordinal = ?2
         ORDER BY scope, resource_kind, identity_value",
    )
    .bind(attempt)
    .bind(run.ordinal.get())
    .fetch_all(fixture.db.pool())
    .await
    .unwrap();
    let history: Vec<String> = sqlx::query_scalar(
        "SELECT json_array(history_id, attempt_id, scope, inspection_generation,
                           inspection_fingerprint, resource_kind, identity_kind,
                           identity_codec, quote(identity_value), proof_kind,
                           absence_basis, residual_reason, detail, recorded_at)
         FROM close_retirement_resource_history WHERE attempt_id = ?1 ORDER BY history_id",
    )
    .bind(attempt)
    .fetch_all(fixture.db.pool())
    .await
    .unwrap();
    serde_json::json!({
        "counts": close_row_counts(fixture).await,
        "receipt": receipt,
        "run_times": run_times,
        "writer_observations": writer_observations,
        "process_successes": process_successes,
        "history": history,
        "obligation": obligation,
        "run": persisted_run,
        "scopes": scopes,
        "expected": expected,
        "evidence": evidence,
        "anchor": anchor,
        "dispatches": dispatches,
        "target": durable_target_rows(fixture).await,
    })
}
