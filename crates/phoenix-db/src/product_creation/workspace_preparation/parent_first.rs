use super::*;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::path::{Path, PathBuf};

impl Database {
    /// Exclusively establish the parent of a new managed Project checkout.
    /// An interrupted, unrecorded mkdir is never adopted on retry.
    ///
    /// # Errors
    /// Returns an error if claim, custody, capture, or filesystem identity is invalid.
    #[allow(clippy::too_many_lines)]
    pub async fn prepare_parent_first_project_directory(
        &self,
        request_id: &str,
        claim: &ProductCreationClaim,
    ) -> DbResult<PathBuf> {
        let authority = self.external_composition_parent.as_ref().ok_or_else(|| {
            DbError::Serialization("external parent authority unavailable".into())
        })?;
        let capture: (String, String, String, String, String, String, String) = sqlx::query_as(
            "SELECT j.product_conversation_id, g.resolved_path, g.checkout_identity, s.resolved_path, s.directory_identity, g.git_dir_identity, g.common_dir_identity FROM product_creation_jobs j JOIN product_creation_project_roots g ON g.request_id=j.request_id AND g.ordinal=0 AND g.kind='git_checkout' JOIN product_creation_project_roots s ON s.request_id=j.request_id AND s.ordinal=1 AND s.kind='directory' WHERE j.request_id=?1 AND j.status='claimed' AND j.claim_generation=?2 AND j.claim_worker_id=?3 AND j.claim_token=?4 AND j.claim_lease_until_unix_micros>?5",
        ).bind(request_id).bind(claim.generation).bind(&claim.worker_id).bind(&claim.token)
            .bind(self.product_creation_fence_now()).fetch_one(&self.pool).await?;
        let name = std::ffi::CString::new(capture.0.as_bytes())
            .map_err(|_| DbError::Serialization("invalid workspace name".into()))?;
        if !matches!(
            Path::new(&capture.0)
                .components()
                .collect::<Vec<_>>()
                .as_slice(),
            [std::path::Component::Normal(_)]
        ) {
            return Err(DbError::Serialization("invalid workspace name".into()));
        }
        let source = PathBuf::from(&capture.1);
        let shared = PathBuf::from(&capture.3);
        crate::project_root_observation::verify_checkout_identity(
            &source,
            &crate::project_root_observation::CheckoutIdentity {
                checkout: capture.2.clone(),
                git_dir: capture.5,
                common_dir: capture.6,
            },
        )
        .map_err(DbError::Serialization)?;
        if crate::project_root_observation::directory_identity(&shared)
            .map_err(DbError::Serialization)?
            != capture.4
        {
            return Err(DbError::Serialization("captured root changed".into()));
        }
        let parent_fd = authority.open_with_relationship(
            &[source.clone(), shared, source],
            crate::project_root_observation::physical_relationship,
        )?;
        let parent_identity = fd_identity(&parent_fd)?;
        let destination = authority.path.join(&capture.0);
        let destination_text = destination
            .to_str()
            .ok_or_else(|| DbError::Serialization("workspace path is not UTF-8".into()))?;
        #[cfg(feature = "test-support")]
        self.qualification_reach_parent_first(
            request_id,
            ParentFirstTestPoint::BeforeDirectoryAdmission,
        )
        .await;
        let (mut tx, conflict) = crate::product_creation::input_custody::custody_preflight(
            &self.pool,
            |references, reservations| {
                Ok(references.conflicts(request_id, &destination)?
                    || reservations.target_conflicts(request_id, &destination)?)
            },
        )
        .await?;
        if conflict.map_err(DbError::Serialization)? {
            return Err(DbError::Serialization(
                "workspace destination conflicts with existing custody".into(),
            ));
        }
        let inserted = sqlx::query("INSERT INTO project_parent_first_preparations(request_id,destination,parent_identity,generation,worker_id,claim_token) SELECT ?1,?2,?3,?4,?5,?6 WHERE EXISTS (SELECT 1 FROM product_creation_jobs j JOIN product_creation_projects p ON p.request_id=j.request_id AND p.git_policy='managed' WHERE j.request_id=?1 AND j.status='claimed' AND j.claim_generation=?4 AND j.claim_worker_id=?5 AND j.claim_token=?6 AND j.claim_lease_until_unix_micros>?7 AND j.published_product_id IS NULL AND j.published_conversation_id IS NULL AND (SELECT count(*) FROM product_creation_project_roots r WHERE r.request_id=j.request_id)=2 AND NOT EXISTS (SELECT 1 FROM product_creation_project_root_starts s WHERE s.request_id=j.request_id) AND NOT EXISTS (SELECT 1 FROM project_workspace_preparations w WHERE w.request_id=j.request_id OR w.destination=?2) AND NOT EXISTS (SELECT 1 FROM project_unowned_preparations u WHERE u.request_id=j.request_id OR u.destination=?2)) ON CONFLICT(request_id) DO NOTHING")
            .bind(request_id).bind(destination_text).bind(&parent_identity).bind(claim.generation).bind(&claim.worker_id).bind(&claim.token).bind(self.product_creation_fence_now()).execute(&mut *tx).await?.rows_affected();
        tx.commit().await?;
        if inserted == 1 {
            #[cfg(feature = "test-support")]
            self.qualification_reach_parent_first(
                request_id,
                ParentFirstTestPoint::AfterDirectoryAdmission,
            )
            .await;
            if unsafe { libc::mkdirat(parent_fd.as_raw_fd(), name.as_ptr(), 0o700) } != 0 {
                return Err(DbError::Serialization(
                    std::io::Error::last_os_error().to_string(),
                ));
            }
            let raw = unsafe {
                libc::openat(
                    parent_fd.as_raw_fd(),
                    name.as_ptr(),
                    libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
                )
            };
            if raw < 0 {
                return Err(DbError::Serialization(
                    std::io::Error::last_os_error().to_string(),
                ));
            }
            let directory_fd = unsafe { OwnedFd::from_raw_fd(raw) };
            require_private_fd(&directory_fd)?;
            let identity = fd_identity(&directory_fd)?;
            if fd_identity(&open_directory_nofollow(&authority.path)?)? != parent_identity
                || fd_identity(&open_directory_nofollow(&destination)?)? != identity
            {
                return Err(DbError::Serialization(
                    "workspace changed during creation".into(),
                ));
            }
            let updated = sqlx::query("UPDATE project_parent_first_preparations SET directory_identity=?1 WHERE request_id=?2 AND directory_identity IS NULL AND generation=?3 AND worker_id=?4 AND claim_token=?5 AND EXISTS (SELECT 1 FROM product_creation_jobs j WHERE j.request_id=?2 AND j.status='claimed' AND j.claim_generation=?3 AND j.claim_worker_id=?4 AND j.claim_token=?5 AND j.claim_lease_until_unix_micros>?6)")
                .bind(&identity).bind(request_id).bind(claim.generation).bind(&claim.worker_id).bind(&claim.token).bind(self.product_creation_fence_now()).execute(&self.pool).await?.rows_affected();
            if updated != 1 {
                return Err(DbError::Serialization(
                    "parent creation outcome uncertain".into(),
                ));
            }
        }
        let row: (String, String, Option<String>) = sqlx::query_as("SELECT destination,parent_identity,directory_identity FROM project_parent_first_preparations WHERE request_id=?1")
            .bind(request_id).fetch_one(&self.pool).await?;
        let fd = open_directory_nofollow(&destination)?;
        require_private_fd(&fd)?;
        if row.0 != destination_text
            || row.1 != parent_identity
            || row.2.as_deref() != Some(fd_identity(&fd)?.as_str())
        {
            return Err(DbError::Serialization(
                "workspace parent identity changed or creation uncertain".into(),
            ));
        }
        let claimed = sqlx::query("UPDATE project_parent_first_preparations SET generation=?2,worker_id=?3,claim_token=?4 WHERE request_id=?1 AND directory_identity=?5 AND (shared_link_attempted=0 OR shared_link_identity IS NOT NULL) AND EXISTS (SELECT 1 FROM product_creation_jobs j WHERE j.request_id=?1 AND j.status='claimed' AND j.claim_generation=?2 AND j.claim_worker_id=?3 AND j.claim_token=?4 AND j.claim_lease_until_unix_micros>?6)")
            .bind(request_id).bind(claim.generation).bind(&claim.worker_id).bind(&claim.token)
            .bind(&row.2).bind(self.product_creation_fence_now()).execute(&self.pool).await?.rows_affected();
        if claimed != 1 {
            return Err(DbError::Serialization(
                "parent claim lost or shared link outcome uncertain".into(),
            ));
        }
        require_live_lease(async { Ok(sqlx::query_scalar("SELECT claim_lease_until_unix_micros FROM product_creation_jobs WHERE request_id=?1 AND status='claimed' AND claim_generation=?2 AND claim_worker_id=?3 AND claim_token=?4").bind(request_id).bind(claim.generation).bind(&claim.worker_id).bind(&claim.token).fetch_optional(&self.pool).await?) }, || self.product_creation_fence_now()).await?;
        Ok(destination)
    }
}

impl Database {
    pub async fn parent_first_directory_identity(
        &self,
        request_id: &str,
        claim: &ProductCreationClaim,
    ) -> DbResult<String> {
        Ok(sqlx::query_scalar("SELECT p.directory_identity FROM project_parent_first_preparations p JOIN product_creation_jobs j ON j.request_id=p.request_id WHERE p.request_id=?1 AND p.generation=?2 AND p.worker_id=?3 AND p.claim_token=?4 AND p.directory_identity IS NOT NULL AND j.status='claimed' AND j.claim_generation=?2 AND j.claim_worker_id=?3 AND j.claim_token=?4 AND j.claim_lease_until_unix_micros>?5")
            .bind(request_id).bind(claim.generation).bind(&claim.worker_id).bind(&claim.token).bind(self.product_creation_fence_now()).fetch_one(&self.pool).await?)
    }

    /// Settle the shared exposure after the managed child has settled.
    pub async fn prepare_parent_first_shared_link(
        &self,
        request_id: &str,
        claim: &ProductCreationClaim,
    ) -> DbResult<()> {
        use std::os::unix::ffi::OsStrExt;
        use std::os::unix::fs::MetadataExt;
        let destination = self
            .prepare_parent_first_project_directory(request_id, claim)
            .await?;
        let (target, expected, checkout, checkout_identity): (String, String, String, String) = sqlx::query_as("SELECT x.resolved_path,x.directory_identity,r.resource_identity,e.checkout_identity FROM product_creation_project_roots x JOIN product_creation_project_root_starts s ON s.request_id=x.request_id AND s.ordinal=0 JOIN product_creation_resource_reservations r ON r.id=s.reservation_id AND r.status='present' JOIN product_creation_project_physical_evidence e ON e.reservation_id=r.id WHERE x.request_id=?1 AND x.ordinal=1 AND x.kind='directory'")
            .bind(request_id).fetch_one(&self.pool).await?;
        if Path::new(&checkout) != destination.join("0-managed")
            || crate::project_root_observation::directory_identity(Path::new(&checkout))
                .map_err(DbError::Serialization)?
                != checkout_identity
            || crate::project_root_observation::directory_identity(Path::new(&target))
                .map_err(DbError::Serialization)?
                != expected
        {
            return Err(DbError::Serialization(
                "captured workspace target changed".into(),
            ));
        }
        let dir = open_directory_nofollow(&destination)?;
        #[cfg(feature = "test-support")]
        self.qualification_reach_parent_first(
            request_id,
            ParentFirstTestPoint::BeforeLinkAdmission,
        )
        .await;
        let attempt = sqlx::query("UPDATE project_parent_first_preparations SET shared_link_attempted=1 WHERE request_id=?1 AND generation=?2 AND worker_id=?3 AND claim_token=?4 AND shared_link_attempted=0 AND directory_identity=?5 AND EXISTS (SELECT 1 FROM product_creation_jobs j WHERE j.request_id=?1 AND j.status='claimed' AND j.claim_generation=?2 AND j.claim_worker_id=?3 AND j.claim_token=?4 AND j.claim_lease_until_unix_micros>?6)")
            .bind(request_id).bind(claim.generation).bind(&claim.worker_id).bind(&claim.token)
            .bind(fd_identity(&dir)?).bind(self.product_creation_fence_now()).execute(&self.pool).await?.rows_affected();
        if attempt == 1 {
            #[cfg(feature = "test-support")]
            self.qualification_reach_parent_first(
                request_id,
                ParentFirstTestPoint::AfterLinkAdmission,
            )
            .await;
            let target_c = std::ffi::CString::new(Path::new(&target).as_os_str().as_bytes())
                .map_err(|_| DbError::Serialization("invalid shared path".into()))?;
            if unsafe { libc::symlinkat(target_c.as_ptr(), dir.as_raw_fd(), c"1-shared".as_ptr()) }
                != 0
            {
                return Err(DbError::Serialization(
                    std::io::Error::last_os_error().to_string(),
                ));
            }
            let path = destination.join("1-shared");
            let metadata = std::fs::symlink_metadata(&path)
                .map_err(|e| DbError::Serialization(e.to_string()))?;
            if !metadata.file_type().is_symlink()
                || std::fs::read_link(&path).map_err(|e| DbError::Serialization(e.to_string()))?
                    != Path::new(&target)
                || fd_identity(&open_directory_nofollow(&destination)?)? != fd_identity(&dir)?
            {
                return Err(DbError::Serialization(
                    "shared link changed during creation".into(),
                ));
            }
            let identity = format!("{}:{}", metadata.dev(), metadata.ino());
            let changed = sqlx::query("UPDATE project_parent_first_preparations SET shared_link_identity=?5 WHERE request_id=?1 AND generation=?2 AND worker_id=?3 AND claim_token=?4 AND shared_link_attempted=1 AND shared_link_identity IS NULL AND EXISTS (SELECT 1 FROM product_creation_jobs j WHERE j.request_id=?1 AND j.status='claimed' AND j.claim_generation=?2 AND j.claim_worker_id=?3 AND j.claim_token=?4 AND j.claim_lease_until_unix_micros>?6)")
                .bind(request_id).bind(claim.generation).bind(&claim.worker_id).bind(&claim.token).bind(identity)
                .bind(self.product_creation_fence_now()).execute(&self.pool).await?.rows_affected();
            if changed != 1 {
                return Err(DbError::Serialization(
                    "shared link outcome uncertain".into(),
                ));
            }
        }
        self.verify_parent_first_workspace(request_id, Some(claim), 0)
            .await?;
        Ok(())
    }

    pub(super) async fn verify_parent_first_workspace(
        &self,
        request_id: &str,
        claim: Option<&ProductCreationClaim>,
        mode: i64,
    ) -> DbResult<String> {
        use std::os::unix::fs::MetadataExt;
        #[allow(clippy::type_complexity)]
        let facts: (String,String,String,String,String,String,String,String,String,String,String,String,String,String) = sqlx::query_as(
            "SELECT p.destination,p.parent_identity,p.directory_identity,p.shared_link_identity,g.resolved_path,g.checkout_identity,g.git_dir_identity,g.common_dir_identity,x.resolved_path,x.directory_identity,r.resource_identity,e.checkout_identity,e.registration_identity,e.common_identity FROM project_parent_first_preparations p JOIN product_creation_project_roots g ON g.request_id=p.request_id AND g.ordinal=0 AND g.kind='git_checkout' JOIN product_creation_project_roots x ON x.request_id=p.request_id AND x.ordinal=1 AND x.kind='directory' JOIN product_creation_project_root_starts s ON s.request_id=p.request_id AND s.ordinal=0 JOIN product_creation_resource_reservations r ON r.id=s.reservation_id AND r.status='present' JOIN product_creation_project_physical_evidence e ON e.reservation_id=r.id WHERE p.request_id=?1 AND p.directory_identity IS NOT NULL AND p.shared_link_identity IS NOT NULL AND (SELECT count(*) FROM product_creation_project_roots z WHERE z.request_id=p.request_id)=2")
            .bind(request_id).fetch_one(&self.pool).await?;
        let source = PathBuf::from(&facts.4);
        let shared = PathBuf::from(&facts.8);
        let destination = PathBuf::from(&facts.0);
        let checkout = PathBuf::from(&facts.10);
        if checkout != destination.join("0-managed") {
            return Err(DbError::Serialization("managed child path changed".into()));
        }
        let source_identity = crate::project_root_observation::CheckoutIdentity {
            checkout: facts.5.clone(),
            git_dir: facts.6.clone(),
            common_dir: facts.7.clone(),
        };
        crate::project_root_observation::verify_checkout_identity(&source, &source_identity)
            .map_err(DbError::Serialization)?;
        let authority = self.external_composition_parent.as_ref().ok_or_else(|| {
            DbError::Serialization("external parent authority unavailable".into())
        })?;
        if destination.parent() != Some(authority.path.as_path()) {
            return Err(DbError::Serialization("workspace parent changed".into()));
        }
        let parent = authority.open_with_relationship(
            &[source.clone(), shared.clone(), source.clone()],
            crate::project_root_observation::physical_relationship,
        )?;
        let dir = open_directory_nofollow(&destination)?;
        require_private_fd(&dir)?;
        if fd_identity(&parent)? != facts.1
            || fd_identity(&dir)? != facts.2
            || crate::project_root_observation::directory_identity(&shared)
                .map_err(DbError::Serialization)?
                != facts.9
        {
            return Err(DbError::Serialization(
                "workspace directory or shared target changed".into(),
            ));
        }
        let link = destination.join("1-shared");
        let meta =
            std::fs::symlink_metadata(&link).map_err(|e| DbError::Serialization(e.to_string()))?;
        if !meta.file_type().is_symlink()
            || format!("{}:{}", meta.dev(), meta.ino()) != facts.3
            || std::fs::read_link(&link).map_err(|e| DbError::Serialization(e.to_string()))?
                != shared
        {
            return Err(DbError::Serialization("shared link changed".into()));
        }
        let observed = crate::project_root_observation::checkout_identity(&checkout)
            .map_err(DbError::Serialization)?;
        let fingerprint = phoenix_core::git::observe_linked_worktree_fingerprint(&checkout)
            .ok_or_else(|| DbError::Serialization("missing registration".into()))?;
        if observed.checkout != facts.11
            || format!("{}:{}", observed.git_dir, fingerprint) != facts.12
            || observed.common_dir != facts.13
            || observed.common_dir != source_identity.common_dir
        {
            return Err(DbError::Serialization("managed child changed".into()));
        }
        if mode == 2 {
            let valid: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM valid_project_workspace_bindings b JOIN product_creation_jobs j ON j.request_id=b.request_id JOIN conversations c ON c.work_scope_id=b.work_scope_id AND c.id=j.published_conversation_id AND c.archived=0 WHERE j.request_id=?1 AND j.status='published' AND b.destination=?2)").bind(request_id).bind(&facts.0).fetch_one(&self.pool).await?;
            if !valid {
                return Err(DbError::Serialization("published workspace changed".into()));
            }
        } else {
            let oid: String = sqlx::query_scalar("SELECT exact_checkout_oid FROM product_creation_project_root_starts WHERE request_id=?1 AND ordinal=0").bind(request_id).fetch_one(&self.pool).await?;
            verify_checkout_head(&checkout, &oid)?;
            let claim = claim.ok_or_else(|| DbError::Serialization("missing claim".into()))?;
            require_live_lease(async { Ok(sqlx::query_scalar("SELECT j.claim_lease_until_unix_micros FROM product_creation_jobs j JOIN project_parent_first_preparations p ON p.request_id=j.request_id WHERE j.request_id=?1 AND j.claim_generation=?2 AND j.claim_worker_id=?3 AND j.claim_token=?4 AND p.destination=?5 AND p.directory_identity=?6 AND ((?7=0 AND j.status='claimed' AND p.generation=?2 AND p.worker_id=?3 AND p.claim_token=?4) OR (?7=1 AND j.status='delivery_pending' AND EXISTS (SELECT 1 FROM valid_project_workspace_bindings b WHERE b.request_id=j.request_id)))")
                .bind(request_id).bind(claim.generation).bind(&claim.worker_id).bind(&claim.token).bind(&facts.0).bind(&facts.2).bind(mode).fetch_optional(&self.pool).await?) }, || self.product_creation_fence_now()).await?;
        }
        if fd_identity(&open_directory_nofollow(&destination)?)? != facts.2 {
            return Err(DbError::Serialization(
                "workspace changed during verification".into(),
            ));
        }
        Ok(facts.0)
    }
}
