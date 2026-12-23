use super::*;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::path::{Path, PathBuf};

struct CapturedPair {
    checkout: PathBuf,
    checkout_identity: crate::project_root_observation::CheckoutIdentity,
    shared: PathBuf,
    shared_identity: String,
}

impl Database {
    async fn private_managed_pair(
        &self,
        request: &str,
        claim: &ProductCreationClaim,
    ) -> DbResult<CapturedPair> {
        let (checkout, checkout_identity) =
            self.claimed_project_git_root(request, 0, claim).await?;
        type Row = (String, Option<String>);
        let shared: Option<Row> = sqlx::query_as(
            "SELECT r.resolved_path, r.directory_identity FROM product_creation_project_roots r
             JOIN product_creation_projects p ON p.request_id=r.request_id
             JOIN product_creation_jobs j ON j.request_id=r.request_id
             WHERE r.request_id=?1 AND r.ordinal=1 AND r.kind='directory' AND p.git_policy='managed'
             AND (SELECT count(*) FROM product_creation_project_roots x WHERE x.request_id=r.request_id)=2
             AND j.status='claimed' AND j.provisioning_stage='validate_intent' AND j.claim_generation=?2 AND j.claim_worker_id=?3
             AND j.claim_token=?4 AND j.claim_lease_until_unix_micros>?5
             AND j.published_product_id IS NULL AND j.published_conversation_id IS NULL",
        ).bind(request).bind(claim.generation).bind(&claim.worker_id).bind(&claim.token)
            .bind(self.product_creation_fence_now()).fetch_optional(&self.pool).await?;
        let (shared, shared_identity) = shared.ok_or_else(|| {
            DbError::Serialization("unsupported composition or lost claim".into())
        })?;
        let shared_identity = shared_identity.ok_or_else(|| {
            DbError::Serialization("shared directory identity unavailable".into())
        })?;
        let pair = CapturedPair {
            checkout: checkout.into(),
            checkout_identity,
            shared: shared.into(),
            shared_identity,
        };
        pair.verify()?;
        Ok(pair)
    }

    async fn private_managed_live(
        &self,
        request: &str,
        claim: &ProductCreationClaim,
    ) -> DbResult<bool> {
        Ok(sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM product_creation_jobs WHERE request_id=?1 AND status='claimed' AND provisioning_stage='validate_intent' AND claim_generation=?2 AND claim_worker_id=?3 AND claim_token=?4 AND claim_lease_until_unix_micros>?5 AND published_product_id IS NULL AND published_conversation_id IS NULL)")
            .bind(request).bind(claim.generation).bind(&claim.worker_id).bind(&claim.token)
            .bind(self.product_creation_fence_now()).fetch_one(&self.pool).await?)
    }

    pub(crate) async fn private_managed_parent(
        &self,
        request: &str,
        claim: &ProductCreationClaim,
        product_id: &str,
    ) -> DbResult<PathBuf> {
        let authority = self.external_composition_parent.as_ref().ok_or_else(|| {
            DbError::Serialization("external parent authority unavailable".into())
        })?;
        let pair = self.private_managed_pair(request, claim).await?;
        let id = uuid::Uuid::parse_str(product_id)
            .map_err(|_| DbError::Serialization("invalid product identifier".into()))?;
        let destination = authority.path.join(id.to_string());
        let destination_text = destination
            .to_str()
            .ok_or_else(|| DbError::Serialization("non UTF-8 destination".into()))?;
        let parent = authority.open_with_relationship(
            &[pair.checkout.clone(), pair.shared.clone()],
            crate::project_root_observation::physical_relationship,
        )?;
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let live: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM product_creation_jobs WHERE request_id=?1 AND product_conversation_id=?2 AND status='claimed' AND provisioning_stage='validate_intent' AND claim_generation=?3 AND claim_worker_id=?4 AND claim_token=?5 AND claim_lease_until_unix_micros>?6 AND published_product_id IS NULL AND published_conversation_id IS NULL)")
            .bind(request).bind(product_id).bind(claim.generation).bind(&claim.worker_id).bind(&claim.token)
            .bind(self.product_creation_fence_now()).fetch_one(&mut *tx).await?;
        if !live {
            return Err(DbError::ProductCreationClaimLost);
        }
        let existing: Option<(String, String, Option<String>)> = sqlx::query_as("SELECT destination,parent_identity,directory_identity FROM private_managed_compositions WHERE request_id=?1")
            .bind(request).fetch_optional(&mut *tx).await?;
        if let Some((stored, parent_identity, directory)) = existing {
            tx.commit().await?;
            if stored != destination_text || parent_identity != authority.identity {
                return Err(DbError::Serialization(
                    "composition reservation changed".into(),
                ));
            }
            let identity = directory.ok_or_else(|| {
                DbError::Serialization(
                    "ambiguous composition reservation; preserve destination".into(),
                )
            })?;
            verify_parent(&destination, &identity)?;
            pair.verify()?;
            if !self.private_managed_live(request, claim).await? {
                return Err(DbError::ProductCreationClaimLost);
            }
            return Ok(destination);
        }
        sqlx::query("INSERT INTO private_managed_compositions(request_id,destination,parent_identity,generation,worker_id,claim_token) VALUES(?1,?2,?3,?4,?5,?6)")
            .bind(request).bind(destination_text).bind(&authority.identity).bind(claim.generation).bind(&claim.worker_id).bind(&claim.token)
            .execute(&mut *tx).await?;
        tx.commit().await?;
        if !self.private_managed_live(request, claim).await? {
            return Err(DbError::ProductCreationClaimLost);
        }
        pair.verify()?;
        let name = std::ffi::CString::new(id.to_string())
            .map_err(|e| DbError::Serialization(e.to_string()))?;
        if unsafe { libc::mkdirat(parent.as_raw_fd(), name.as_ptr(), 0o700) } != 0 {
            return Err(DbError::Serialization(format!(
                "composition mkdir failed; preserve destination: {}",
                std::io::Error::last_os_error()
            )));
        }
        let raw = unsafe {
            libc::openat(
                parent.as_raw_fd(),
                name.as_ptr(),
                libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC | libc::O_NOFOLLOW,
            )
        };
        if raw < 0 {
            return Err(DbError::Serialization(
                "composition directory cannot be opened; preserve destination".into(),
            ));
        }
        let directory = unsafe { OwnedFd::from_raw_fd(raw) };
        require_private_fd(&directory)?;
        let identity = fd_identity(&directory)?;
        verify_parent(&destination, &identity)?;
        pair.verify()?;
        if fd_identity(&authority.open_with_relationship(
            &[pair.checkout.clone(), pair.shared.clone()],
            crate::project_root_observation::physical_relationship,
        )?)? != authority.identity
        {
            return Err(DbError::Serialization("external parent changed".into()));
        }
        let changed = sqlx::query("UPDATE private_managed_compositions SET directory_identity=?1 WHERE request_id=?2 AND generation=?3 AND worker_id=?4 AND claim_token=?5 AND directory_identity IS NULL AND EXISTS(SELECT 1 FROM product_creation_jobs j WHERE j.request_id=?2 AND j.status='claimed' AND j.provisioning_stage='validate_intent' AND j.claim_generation=?3 AND j.claim_worker_id=?4 AND j.claim_token=?5 AND j.claim_lease_until_unix_micros>?6 AND j.published_product_id IS NULL AND j.published_conversation_id IS NULL)")
            .bind(&identity).bind(request).bind(claim.generation).bind(&claim.worker_id).bind(&claim.token).bind(self.product_creation_fence_now())
            .execute(&self.pool).await?;
        if changed.rows_affected() != 1 {
            return Err(DbError::Serialization(
                "claim lost; preserve composition directory".into(),
            ));
        }
        Ok(destination)
    }
}

impl Database {
    async fn verify_private_managed_checkout(
        &self,
        request: &str,
        destination: &Path,
    ) -> DbResult<()> {
        type Facts = (String, String, String, String, String);
        let facts: Facts = sqlx::query_as("SELECT r.resource_identity,e.checkout_identity,e.registration_identity,e.common_identity,s.exact_checkout_oid FROM product_creation_project_root_starts s JOIN product_creation_resource_reservations r ON r.id=s.reservation_id AND r.request_id=s.request_id JOIN product_creation_project_physical_evidence e ON e.reservation_id=r.id WHERE s.request_id=?1 AND s.ordinal=0 AND r.status='present'")
            .bind(request).fetch_one(&self.pool).await?;
        let path = destination.join("0-managed");
        if Path::new(&facts.0) != path {
            return Err(DbError::Serialization(
                "managed checkout destination changed".into(),
            ));
        }
        let observed = crate::project_root_observation::checkout_identity(&path)
            .map_err(DbError::Serialization)?;
        let fingerprint = phoenix_core::git::observe_linked_worktree_fingerprint(&path)
            .ok_or_else(|| DbError::Serialization("missing checkout registration".into()))?;
        if observed.checkout != facts.1
            || format!("{}:{}", observed.git_dir, fingerprint) != facts.2
            || observed.common_dir != facts.3
        {
            return Err(DbError::Serialization(
                "managed checkout identity changed".into(),
            ));
        }
        verify_checkout_head(&path, &facts.4)
    }

    pub(crate) async fn private_managed_finish(
        &self,
        request: &str,
        claim: &ProductCreationClaim,
        product_id: &str,
    ) -> DbResult<PathBuf> {
        use std::os::unix::ffi::OsStrExt;
        use std::os::unix::fs::MetadataExt;
        let destination = self
            .private_managed_parent(request, claim, product_id)
            .await?;
        let pair = self.private_managed_pair(request, claim).await?;
        self.verify_private_managed_checkout(request, &destination)
            .await?;
        let state: (String, Option<i64>, Option<String>) = sqlx::query_as("SELECT directory_identity,link_generation,shared_link_identity FROM private_managed_compositions WHERE request_id=?1 AND directory_identity IS NOT NULL")
            .bind(request).fetch_one(&self.pool).await?;
        let link = destination.join("1-shared");
        if let Some(identity) = state.2 {
            verify_shared_link(&link, &pair.shared, &identity)?;
        } else {
            if state.1.is_some() {
                return Err(DbError::Serialization(
                    "ambiguous shared link; preserve destination".into(),
                ));
            }
            let admitted = sqlx::query("UPDATE private_managed_compositions SET link_generation=?1,link_worker_id=?2,link_claim_token=?3 WHERE request_id=?4 AND directory_identity=?5 AND link_generation IS NULL AND EXISTS(SELECT 1 FROM product_creation_jobs j WHERE j.request_id=?4 AND j.status='claimed' AND j.provisioning_stage='validate_intent' AND j.claim_generation=?1 AND j.claim_worker_id=?2 AND j.claim_token=?3 AND j.claim_lease_until_unix_micros>?6 AND j.published_product_id IS NULL AND j.published_conversation_id IS NULL)")
                .bind(claim.generation).bind(&claim.worker_id).bind(&claim.token).bind(request).bind(&state.0).bind(self.product_creation_fence_now()).execute(&self.pool).await?;
            if admitted.rows_affected() != 1 {
                return Err(DbError::ProductCreationClaimLost);
            }
            if !self.private_managed_live(request, claim).await? {
                return Err(DbError::ProductCreationClaimLost);
            }
            pair.verify()?;
            self.verify_private_managed_checkout(request, &destination)
                .await?;
            verify_parent(&destination, &state.0)?;
            let directory = open_directory_nofollow(&destination)?;
            require_private_fd(&directory)?;
            if fd_identity(&directory)? != state.0 {
                return Err(DbError::Serialization(
                    "composition directory changed".into(),
                ));
            }
            let target = std::ffi::CString::new(pair.shared.as_os_str().as_bytes())
                .map_err(|e| DbError::Serialization(e.to_string()))?;
            if unsafe {
                libc::symlinkat(target.as_ptr(), directory.as_raw_fd(), c"1-shared".as_ptr())
            } != 0
            {
                return Err(DbError::Serialization(format!(
                    "shared link creation failed; preserve destination: {}",
                    std::io::Error::last_os_error()
                )));
            }
            let m = std::fs::symlink_metadata(&link)
                .map_err(|e| DbError::Serialization(e.to_string()))?;
            let identity = format!("{}:{}", m.dev(), m.ino());
            verify_shared_link(&link, &pair.shared, &identity)?;
            pair.verify()?;
            verify_parent(&destination, &state.0)?;
            self.verify_private_managed_checkout(request, &destination)
                .await?;
            let settled = sqlx::query("UPDATE private_managed_compositions SET shared_link_identity=?1 WHERE request_id=?2 AND directory_identity=?3 AND link_generation=?4 AND link_worker_id=?5 AND link_claim_token=?6 AND shared_link_identity IS NULL AND EXISTS(SELECT 1 FROM product_creation_jobs j WHERE j.request_id=?2 AND j.status='claimed' AND j.provisioning_stage='validate_intent' AND j.claim_generation=?4 AND j.claim_worker_id=?5 AND j.claim_token=?6 AND j.claim_lease_until_unix_micros>?7 AND j.published_product_id IS NULL AND j.published_conversation_id IS NULL)")
                .bind(&identity).bind(request).bind(&state.0).bind(claim.generation).bind(&claim.worker_id).bind(&claim.token).bind(self.product_creation_fence_now()).execute(&self.pool).await?;
            if settled.rows_affected() != 1 {
                return Err(DbError::Serialization(
                    "claim lost; preserve shared link".into(),
                ));
            }
        }
        pair.verify()?;
        verify_parent(&destination, &state.0)?;
        self.verify_private_managed_checkout(request, &destination)
            .await?;
        if !self.private_managed_live(request, claim).await? {
            return Err(DbError::ProductCreationClaimLost);
        }
        Ok(destination)
    }
}

fn verify_shared_link(path: &Path, target: &Path, identity: &str) -> DbResult<()> {
    use std::os::unix::fs::MetadataExt;
    let meta =
        std::fs::symlink_metadata(path).map_err(|e| DbError::Serialization(e.to_string()))?;
    if !meta.file_type().is_symlink()
        || format!("{}:{}", meta.dev(), meta.ino()) != identity
        || std::fs::read_link(path).map_err(|e| DbError::Serialization(e.to_string()))? != target
    {
        return Err(DbError::Serialization("shared link changed".into()));
    }
    Ok(())
}

impl CapturedPair {
    fn verify(&self) -> DbResult<()> {
        crate::project_root_observation::verify_checkout_identity(
            &self.checkout,
            &self.checkout_identity,
        )
        .map_err(DbError::Serialization)?;
        if crate::project_root_observation::directory_identity(&self.shared)
            .map_err(DbError::Serialization)?
            != self.shared_identity
        {
            return Err(DbError::Serialization("shared directory changed".into()));
        }
        if crate::project_root_observation::physical_relationship(&self.checkout, &self.shared)
            .map_err(DbError::Serialization)?
            .is_some()
        {
            return Err(DbError::Serialization("composition roots overlap".into()));
        }
        Ok(())
    }
}

fn verify_parent(path: &Path, identity: &str) -> DbResult<()> {
    let fd = open_directory_nofollow(path)?;
    require_private_fd(&fd)?;
    if fd_identity(&fd)? != identity
        || crate::project_root_observation::directory_identity(path)
            .map_err(DbError::Serialization)?
            != identity
    {
        return Err(DbError::Serialization(
            "composition directory changed".into(),
        ));
    }
    Ok(())
}

#[tokio::test]
async fn private_managed_checkout_shared_link_round_trip() {
    use crate::product_creation::{
        ProductCreationIntent, ProductCreationOrigin, ProjectCreationPhysicalEvidence,
    };
    use phoenix_core::domain::product_creation::ProductCreationWorkspace;
    use phoenix_core::llm_language::LlmLanguage;
    use std::os::unix::fs::{symlink, DirBuilderExt};
    fn git(dir: &Path, args: &[&str]) -> String {
        let result = phoenix_core::git::test_command(&[])
            .current_dir(dir)
            .args(args)
            .output()
            .unwrap();
        assert!(
            result.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&result.stderr)
        );
        String::from_utf8(result.stdout).unwrap().trim().to_owned()
    }
    let temp = tempfile::tempdir().unwrap();
    let source = temp.path().join("source");
    let shared = temp.path().join("shared");
    let parent = temp.path().join("parent");
    std::fs::create_dir(&source).unwrap();
    std::fs::create_dir(&shared).unwrap();
    std::fs::DirBuilder::new()
        .mode(0o700)
        .create(&parent)
        .unwrap();
    git(&source, &["init", "-q"]);
    git(
        &source,
        &[
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=fixture@example.invalid",
            "commit",
            "--allow-empty",
            "-qm",
            "fixture",
        ],
    );
    let oid = git(&source, &["rev-parse", "HEAD"]);
    let mut db = Database::open_in_memory().await.unwrap();
    db.external_composition_parent = Some(ExternalCompositionParent::observe(&parent).unwrap());
    sqlx::query("INSERT INTO named_projects(id,name,created_at_us) VALUES('p','Project',0)")
        .execute(db.pool())
        .await
        .unwrap();
    sqlx::query("INSERT INTO named_project_roots(project_id,ordinal,kind,location) VALUES('p',0,'git_checkout',?1),('p',1,'directory',?2)")
        .bind(source.to_str().unwrap()).bind(shared.to_str().unwrap()).execute(db.pool()).await.unwrap();
    let project = db.get_project_blueprint("p").await.unwrap().unwrap();
    let capture = crate::project_root_observation::validate_project_capture(&project).unwrap();
    let intent = ProductCreationIntent {
        access_plan: None,
        origin: ProductCreationOrigin::UserApi,
        cwd: source.to_str().unwrap().into(),
        objective: "fixture".into(),
        model: None,
        effort: None,
        images: vec![],
        llm_language: LlmLanguage::Caveman,
        workspace: ProductCreationWorkspace::default(),
    };
    db.accept_project_member("private-fixture", "p", &intent, Some(&capture))
        .await
        .unwrap();
    let claimed = db
        .claim_project_product_creation(
            "private-fixture",
            "worker",
            "token",
            phoenix_time::utc_now(),
            chrono::Duration::minutes(10),
        )
        .await
        .unwrap()
        .unwrap();
    let id = claimed.job.product_conversation_id.as_str();
    let destination = db
        .private_managed_parent("private-fixture", &claimed.claim, id)
        .await
        .unwrap();
    assert_eq!(destination, parent.join(id));
    assert_eq!(
        db.private_managed_parent("private-fixture", &claimed.claim, id)
            .await
            .unwrap(),
        destination
    );
    let checkout = destination.join("0-managed");
    let path = checkout.to_str().unwrap();
    let started = db
        .project_root_start(
            "private-fixture",
            0,
            &claimed.claim,
            Some((&oid, "HEAD", path)),
        )
        .await
        .unwrap()
        .unwrap();
    assert_eq!(started.2, path);
    assert!(db
        .admit_project_creation_effect("private-fixture", 0, &claimed.claim, "effect")
        .await
        .unwrap());
    git(&source, &["worktree", "add", "--detach", path, &oid]);
    let identities = crate::project_root_observation::checkout_identity(&checkout).unwrap();
    let registration = phoenix_core::git::observe_linked_worktree_fingerprint(&checkout).unwrap();
    let registration_identity = format!("{}:{}", identities.git_dir, registration);
    let physical = ProjectCreationPhysicalEvidence {
        ownership_token: "fixture-owner",
        exact_checkout_oid: &oid,
        checkout_identity: &identities.checkout,
        registration_identity: &registration_identity,
        common_identity: &identities.common_dir,
    };
    assert!(db
        .settle_project_creation_effect("private-fixture", 0, &claimed.claim, "effect", &physical)
        .await
        .unwrap());
    assert_eq!(
        db.private_managed_finish("private-fixture", &claimed.claim, id)
            .await
            .unwrap(),
        destination
    );
    assert_eq!(
        std::fs::read_link(destination.join("1-shared")).unwrap(),
        shared
    );
    assert_eq!(
        db.private_managed_finish("private-fixture", &claimed.claim, id)
            .await
            .unwrap(),
        destination
    );
    let persisted: (String, Option<String>, Option<String>) = sqlx::query_as("SELECT destination,directory_identity,shared_link_identity FROM private_managed_compositions WHERE request_id='private-fixture'").fetch_one(db.pool()).await.unwrap();
    assert_eq!(persisted.0, destination.to_str().unwrap());
    assert_eq!(
        persisted.1.as_deref(),
        Some(
            crate::project_root_observation::directory_identity(&destination)
                .unwrap()
                .as_str()
        )
    );
    assert!(persisted.2.is_some());
    let mut stale_claim = claimed.claim.clone();
    stale_claim.token = "stale-token".into();
    assert!(db
        .private_managed_finish("private-fixture", &stale_claim, id)
        .await
        .is_err());
    let publication: (Option<String>, Option<String>) = sqlx::query_as("SELECT published_product_id,published_conversation_id FROM product_creation_jobs WHERE request_id='private-fixture'").fetch_one(db.pool()).await.unwrap();
    assert_eq!(publication, (None, None));
    for sql in [
        "INSERT OR REPLACE INTO private_managed_compositions SELECT * FROM private_managed_compositions WHERE request_id = 'private-fixture'",
        "INSERT OR REPLACE INTO product_creation_project_roots SELECT * FROM product_creation_project_roots WHERE request_id = 'private-fixture' AND ordinal = 1",
        "INSERT OR REPLACE INTO product_creation_projects SELECT * FROM product_creation_projects WHERE request_id = 'private-fixture'",
    ] {
        assert!(sqlx::query(sql).execute(db.pool()).await.is_err(), "{sql}");
    }
    let saved_shared = temp.path().join("saved-shared");
    std::fs::rename(&shared, &saved_shared).unwrap();
    std::fs::create_dir(&shared).unwrap();
    assert!(db
        .private_managed_finish("private-fixture", &claimed.claim, id)
        .await
        .is_err());
    std::fs::remove_dir(&shared).unwrap();
    std::fs::rename(&saved_shared, &shared).unwrap();

    let saved_checkout = destination.join("saved-checkout");
    std::fs::rename(&checkout, &saved_checkout).unwrap();
    std::fs::create_dir(&checkout).unwrap();
    assert!(db
        .private_managed_finish("private-fixture", &claimed.claim, id)
        .await
        .is_err());
    std::fs::remove_dir(&checkout).unwrap();
    std::fs::rename(&saved_checkout, &checkout).unwrap();

    let saved_parent = temp.path().join("saved-parent");
    std::fs::rename(&parent, &saved_parent).unwrap();
    std::fs::DirBuilder::new()
        .mode(0o700)
        .create(&parent)
        .unwrap();
    assert!(db
        .private_managed_finish("private-fixture", &claimed.claim, id)
        .await
        .is_err());
    std::fs::remove_dir(&parent).unwrap();
    std::fs::rename(&saved_parent, &parent).unwrap();

    let link = destination.join("1-shared");
    std::fs::rename(&link, destination.join("saved-link")).unwrap();
    symlink(&shared, &link).unwrap();
    assert!(db
        .private_managed_finish("private-fixture", &claimed.claim, id)
        .await
        .is_err());
    assert_eq!(std::fs::read_link(&link).unwrap(), shared);
    assert!(shared.is_dir() && checkout.is_dir());
}
