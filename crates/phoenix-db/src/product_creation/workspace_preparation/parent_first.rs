use super::*;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::path::{Path, PathBuf};

fn require_checkout_custody(fd: &OwnedFd, parent_identity: &str) -> DbResult<()> {
    use std::os::unix::fs::MetadataExt;
    require_private_fd(fd)?;
    #[cfg(target_os = "linux")]
    if unsafe { libc::flistxattr(fd.as_raw_fd(), std::ptr::null_mut(), 0) } != 0 {
        return Err(DbError::Serialization(
            "extended attributes are unsupported for private custody".into(),
        ));
    }
    let identity = fd_identity(fd)?;
    let metadata = std::fs::File::from(
        fd.try_clone()
            .map_err(|e| DbError::Serialization(e.to_string()))?,
    )
    .metadata()
    .map_err(|e| DbError::Serialization(e.to_string()))?;
    if metadata.mode() & 0o7777 != 0o700
        || parent_identity.split(':').next() != identity.split(':').next()
    {
        return Err(DbError::Serialization(
            "checkout custody is not private and same-device".into(),
        ));
    }
    Ok(())
}

fn require_checkout_custody_parent(path: &Path, fd: &OwnedFd, expected: &str) -> DbResult<()> {
    require_private_fd(fd)?;
    if fd_identity(fd)? != expected
        || fd_identity(&open_directory_nofollow(path)?)? != expected
        || crate::project_root_observation::has_git_marker(path).map_err(DbError::Serialization)?
    {
        return Err(DbError::Serialization(
            "checkout custody parent changed or belongs to a Git worktree".into(),
        ));
    }
    Ok(())
}

fn require_no_checkout_custody_git_marker(fd: &OwnedFd) -> DbResult<()> {
    let mut metadata = std::mem::MaybeUninit::<libc::stat>::uninit();
    if unsafe {
        libc::fstatat(
            fd.as_raw_fd(),
            c".git".as_ptr(),
            metadata.as_mut_ptr(),
            libc::AT_SYMLINK_NOFOLLOW,
        )
    } == 0
    {
        return Err(DbError::Serialization(
            "checkout custody contains a Git marker".into(),
        ));
    }
    let error = std::io::Error::last_os_error();
    if error.raw_os_error() != Some(libc::ENOENT) {
        return Err(DbError::Serialization(format!(
            "cannot inspect checkout custody Git marker: {error}"
        )));
    }
    Ok(())
}

fn verify_checkout_custody(
    path: &Path,
    expected: Option<&str>,
    parent_identity: &str,
) -> DbResult<()> {
    let expected =
        expected.ok_or_else(|| DbError::Serialization("checkout custody unsettled".into()))?;
    let parent = path
        .parent()
        .ok_or_else(|| DbError::Serialization("missing custody parent".into()))?;
    let parent_fd = open_directory_nofollow(parent)?;
    require_checkout_custody_parent(parent, &parent_fd, parent_identity)?;
    let fd = open_directory_nofollow(path)?;
    require_checkout_custody(&fd, parent_identity)?;
    require_checkout_custody_parent(parent, &parent_fd, parent_identity)?;
    if fd_identity(&fd)? != expected || fd_identity(&open_directory_nofollow(path)?)? != expected {
        return Err(DbError::Serialization(
            "checkout custody directory changed".into(),
        ));
    }
    require_no_checkout_custody_git_marker(&fd)
}

impl Database {
    /// Load the ordered managed composition captured for this member.
    ///
    /// # Errors
    /// Returns an error if the durable capture is missing or malformed.
    pub async fn managed_project_plan(&self, request_id: &str) -> DbResult<ManagedProjectPlan> {
        type RootRow = (
            i64,
            String,
            String,
            Option<String>,
            Option<String>,
            Option<String>,
            Option<String>,
        );
        let expected: Option<i64> = sqlx::query_scalar("SELECT expected_root_count FROM product_creation_projects WHERE request_id=?1 AND git_policy='managed'")
            .bind(request_id).fetch_one(&self.pool).await?;
        let rows: Vec<RootRow> = sqlx::query_as("SELECT ordinal,kind,resolved_path,checkout_identity,git_dir_identity,common_dir_identity,directory_identity FROM product_creation_project_roots WHERE request_id=?1 ORDER BY ordinal")
            .bind(request_id).fetch_all(&self.pool).await?;
        if usize::try_from(expected.unwrap_or(2)).ok() != Some(rows.len()) {
            return Err(DbError::Serialization(
                "managed Project root count changed".into(),
            ));
        }
        let mut roots = Vec::with_capacity(rows.len());
        let mut shared = 0;
        let mut checkouts = 0;
        for (index, (ordinal, kind, source, checkout, git_dir, common_dir, directory)) in
            rows.into_iter().enumerate()
        {
            if i64::try_from(index).ok() != Some(ordinal) || !Path::new(&source).is_absolute() {
                return Err(DbError::Serialization(
                    "invalid managed Project root mapping".into(),
                ));
            }
            let nonempty = |s: &str| !s.trim().is_empty();
            let root = match (kind.as_str(), checkout, git_dir, common_dir, directory) {
                ("git_checkout", Some(checkout), Some(git_dir), Some(common_dir), None)
                    if [checkout.as_str(), git_dir.as_str(), common_dir.as_str()]
                        .iter()
                        .all(|s| nonempty(s)) =>
                {
                    checkouts += 1;
                    ManagedProjectRoot::Checkout {
                        ordinal,
                        source: source.into(),
                        identity: crate::project_root_observation::CheckoutIdentity {
                            checkout,
                            git_dir,
                            common_dir,
                        },
                    }
                }
                ("directory", None, None, None, Some(identity)) if nonempty(&identity) => {
                    shared += 1;
                    ManagedProjectRoot::Shared {
                        ordinal,
                        source: source.into(),
                        identity,
                    }
                }
                _ => {
                    return Err(DbError::Serialization(
                        "invalid managed Project root identity".into(),
                    ))
                }
            };
            roots.push(root);
        }
        if checkouts == 0
            || !(shared == 1 || (expected == Some(1) && checkouts == 1 && shared == 0))
            || (expected.is_none()
                && !matches!(
                    &roots[..],
                    [
                        ManagedProjectRoot::Checkout { ordinal: 0, .. },
                        ManagedProjectRoot::Shared { ordinal: 1, .. }
                    ]
                ))
        {
            return Err(DbError::Serialization(
                "managed Project requires checkout roots and one shared root".into(),
            ));
        }
        Ok(ManagedProjectPlan { roots })
    }
}

impl Database {
    /// Establish checkout-root intent or exclusively create a composition directory.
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
        let product_id: String = sqlx::query_scalar(
            "SELECT product_conversation_id FROM product_creation_jobs WHERE request_id=?1 AND status='claimed' AND claim_generation=?2 AND claim_worker_id=?3 AND claim_token=?4 AND claim_lease_until_unix_micros>?5",
        ).bind(request_id).bind(claim.generation).bind(&claim.worker_id).bind(&claim.token)
            .bind(self.product_creation_fence_now()).fetch_one(&self.pool).await?;
        let plan = self.managed_project_plan(request_id).await?;
        let name = std::ffi::CString::new(product_id.as_bytes())
            .map_err(|_| DbError::Serialization("invalid workspace name".into()))?;
        if !matches!(
            Path::new(&product_id)
                .components()
                .collect::<Vec<_>>()
                .as_slice(),
            [std::path::Component::Normal(_)]
        ) {
            return Err(DbError::Serialization("invalid workspace name".into()));
        }
        let mut sources = Vec::with_capacity(plan.roots().len());
        for root in plan.roots() {
            match root {
                ManagedProjectRoot::Checkout {
                    source, identity, ..
                } => {
                    crate::project_root_observation::verify_checkout_identity(source, identity)
                        .map_err(DbError::Serialization)?;
                    sources.push(source.clone());
                }
                ManagedProjectRoot::Shared {
                    source, identity, ..
                } => {
                    if crate::project_root_observation::directory_identity(source)
                        .map_err(DbError::Serialization)?
                        != *identity
                    {
                        return Err(DbError::Serialization("captured root changed".into()));
                    }
                    sources.push(source.clone());
                }
            }
        }
        let parent_fd = authority.open_managed_plan_with_relationship(
            &sources,
            crate::project_root_observation::physical_relationship,
        )?;
        let parent_identity = fd_identity(&parent_fd)?;
        let destination = authority.path.join(&product_id);
        let custody = authority.path.join(format!("{product_id}-custody"));
        let destination_text = destination
            .to_str()
            .ok_or_else(|| DbError::Serialization("workspace path is not UTF-8".into()))?;
        #[cfg(feature = "test-support")]
        self.qualification_reach_parent_first(
            request_id,
            ParentFirstTestPoint::BeforeDirectoryAdmission,
        )
        .await;
        let existing_layout: Option<bool> = sqlx::query_scalar(
            "SELECT checkout_is_root FROM project_parent_first_preparations WHERE request_id=?1",
        )
        .bind(request_id)
        .fetch_optional(&self.pool)
        .await?;
        let needs_custody = existing_layout.unwrap_or(plan.roots().len() == 1);
        if needs_custody {
            require_checkout_custody_parent(&authority.path, &parent_fd, &parent_identity)?;
        }
        let (mut tx, conflict) = crate::product_creation::input_custody::custody_preflight(
            &self.pool,
            |references, reservations| {
                Ok(references.conflicts(request_id, &destination)?
                    || reservations.target_conflicts(request_id, &destination)?
                    || (needs_custody
                        && (references.conflicts(request_id, &custody)?
                            || reservations.target_conflicts(request_id, &custody)?)))
            },
        )
        .await?;
        if conflict.map_err(DbError::Serialization)? {
            return Err(DbError::Serialization(
                "workspace destination conflicts with existing custody".into(),
            ));
        }
        let inserted = sqlx::query("INSERT INTO project_parent_first_preparations(request_id,destination,parent_identity,generation,worker_id,claim_token,checkout_is_root) SELECT ?1,?2,?3,?4,?5,?6,(p.expected_root_count IS 1 AND EXISTS (SELECT 1 FROM product_creation_project_roots r WHERE r.request_id=p.request_id AND r.ordinal=0 AND r.kind='git_checkout')) FROM product_creation_jobs j JOIN product_creation_projects p ON p.request_id=j.request_id AND p.git_policy='managed' WHERE j.request_id=?1 AND j.status='claimed' AND j.claim_generation=?4 AND j.claim_worker_id=?5 AND j.claim_token=?6 AND j.claim_lease_until_unix_micros>?7 AND j.published_product_id IS NULL AND j.published_conversation_id IS NULL AND (SELECT count(*) FROM product_creation_project_roots r WHERE r.request_id=j.request_id)=COALESCE(p.expected_root_count,2) AND NOT EXISTS (SELECT 1 FROM product_creation_project_root_starts s WHERE s.request_id=j.request_id) AND NOT EXISTS (SELECT 1 FROM project_workspace_preparations w WHERE w.request_id=j.request_id OR w.destination=?2) AND NOT EXISTS (SELECT 1 FROM project_unowned_preparations u WHERE u.request_id=j.request_id OR u.destination=?2) ON CONFLICT(request_id) DO NOTHING")
            .bind(request_id).bind(destination_text).bind(&parent_identity).bind(claim.generation).bind(&claim.worker_id).bind(&claim.token).bind(self.product_creation_fence_now()).execute(&mut *tx).await?.rows_affected();
        tx.commit().await?;
        let checkout_is_root = self.parent_first_checkout_is_root(request_id).await?;
        if inserted == 1 {
            let private_path = if checkout_is_root {
                &custody
            } else {
                &destination
            };
            let custody_name = std::ffi::CString::new(format!("{product_id}-custody"))
                .map_err(|_| DbError::Serialization("invalid custody name".into()))?;
            let private_name = if checkout_is_root {
                &custody_name
            } else {
                &name
            };
            #[cfg(feature = "test-support")]
            self.qualification_reach_parent_first(
                request_id,
                ParentFirstTestPoint::AfterDirectoryAdmission,
            )
            .await;
            if checkout_is_root {
                require_live_lease(async { Ok(sqlx::query_scalar("SELECT claim_lease_until_unix_micros FROM product_creation_jobs WHERE request_id=?1 AND status='claimed' AND claim_generation=?2 AND claim_worker_id=?3 AND claim_token=?4").bind(request_id).bind(claim.generation).bind(&claim.worker_id).bind(&claim.token).fetch_optional(&self.pool).await?) }, || self.product_creation_fence_now()).await?;
                require_checkout_custody_parent(&authority.path, &parent_fd, &parent_identity)?;
                if !std::fs::symlink_metadata(&destination)
                    .is_err_and(|err| err.kind() == std::io::ErrorKind::NotFound)
                {
                    return Err(DbError::Serialization(
                        "checkout destination already exists or cannot be inspected".into(),
                    ));
                }
            }
            if unsafe { libc::mkdirat(parent_fd.as_raw_fd(), private_name.as_ptr(), 0o700) } != 0 {
                return Err(DbError::Serialization(
                    std::io::Error::last_os_error().to_string(),
                ));
            }
            let raw = unsafe {
                libc::openat(
                    parent_fd.as_raw_fd(),
                    private_name.as_ptr(),
                    libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
                )
            };
            if raw < 0 {
                return Err(DbError::Serialization(
                    std::io::Error::last_os_error().to_string(),
                ));
            }
            let directory_fd = unsafe { OwnedFd::from_raw_fd(raw) };
            if checkout_is_root {
                require_checkout_custody(&directory_fd, &parent_identity)?;
                require_no_checkout_custody_git_marker(&directory_fd)?;
                require_checkout_custody_parent(&authority.path, &parent_fd, &parent_identity)?;
            } else {
                require_private_fd(&directory_fd)?;
            }
            let identity = fd_identity(&directory_fd)?;
            if fd_identity(&open_directory_nofollow(&authority.path)?)? != parent_identity
                || fd_identity(&open_directory_nofollow(private_path)?)? != identity
            {
                return Err(DbError::Serialization(
                    "workspace changed during creation".into(),
                ));
            }
            let updated = sqlx::query("UPDATE project_parent_first_preparations SET directory_identity=CASE WHEN checkout_is_root=0 THEN ?1 END,custody_identity=CASE WHEN checkout_is_root=1 THEN ?1 END WHERE request_id=?2 AND directory_identity IS NULL AND custody_identity IS NULL AND generation=?3 AND worker_id=?4 AND claim_token=?5 AND EXISTS (SELECT 1 FROM product_creation_jobs j WHERE j.request_id=?2 AND j.status='claimed' AND j.claim_generation=?3 AND j.claim_worker_id=?4 AND j.claim_token=?5 AND j.claim_lease_until_unix_micros>?6)")
                .bind(&identity).bind(request_id).bind(claim.generation).bind(&claim.worker_id).bind(&claim.token).bind(self.product_creation_fence_now()).execute(&self.pool).await?.rows_affected();
            if updated != 1 {
                return Err(DbError::Serialization(
                    "parent creation outcome uncertain".into(),
                ));
            }
        }
        let row: (String, String, Option<String>, Option<String>) = sqlx::query_as("SELECT destination,parent_identity,directory_identity,custody_identity FROM project_parent_first_preparations WHERE request_id=?1")
            .bind(request_id).fetch_one(&self.pool).await?;
        if row.0 != destination_text || row.1 != parent_identity {
            return Err(DbError::Serialization(
                "workspace parent identity changed".into(),
            ));
        }
        if checkout_is_root {
            verify_checkout_custody(&custody, row.3.as_deref(), &parent_identity)?;
        }
        if let Some(expected) = row.2.as_deref() {
            let fd = open_directory_nofollow(&destination)?;
            require_private_fd(&fd)?;
            if fd_identity(&fd)? != expected {
                return Err(DbError::Serialization("workspace identity changed".into()));
            }
        } else if !checkout_is_root
            || !std::fs::symlink_metadata(&destination)
                .is_err_and(|err| err.kind() == std::io::ErrorKind::NotFound)
        {
            return Err(DbError::Serialization(
                "workspace parent identity changed or creation uncertain".into(),
            ));
        }
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let claimed = sqlx::query("UPDATE project_parent_first_preparations SET generation=?2,worker_id=?3,claim_token=?4 WHERE request_id=?1 AND directory_identity IS ?5 AND (directory_identity IS NOT NULL OR (checkout_is_root=1 AND custody_identity IS NOT NULL)) AND (shared_link_attempted=0 OR shared_link_identity IS NOT NULL) AND NOT EXISTS (SELECT 1 FROM product_creation_project_effect_admissions a WHERE a.request_id=?1) AND EXISTS (SELECT 1 FROM product_creation_jobs j WHERE j.request_id=?1 AND j.status='claimed' AND j.claim_generation=?2 AND j.claim_worker_id=?3 AND j.claim_token=?4 AND j.claim_lease_until_unix_micros>?6)")
            .bind(request_id).bind(claim.generation).bind(&claim.worker_id).bind(&claim.token)
            .bind(&row.2).bind(self.product_creation_fence_now()).execute(&mut *tx).await?.rows_affected();
        if claimed != 1 {
            return Err(DbError::Serialization(
                "parent claim lost or shared link outcome uncertain".into(),
            ));
        }
        sqlx::query("UPDATE product_creation_resource_reservations SET generation=?2, updated_at_unix_micros=?3 WHERE request_id=?1 AND status='present' AND id IN (SELECT reservation_id FROM product_creation_project_root_starts WHERE request_id=?1)")
            .bind(request_id).bind(claim.generation).bind(self.product_creation_fence_now()).execute(&mut *tx).await?;
        tx.commit().await?;
        require_live_lease(async { Ok(sqlx::query_scalar("SELECT claim_lease_until_unix_micros FROM product_creation_jobs WHERE request_id=?1 AND status='claimed' AND claim_generation=?2 AND claim_worker_id=?3 AND claim_token=?4").bind(request_id).bind(claim.generation).bind(&claim.worker_id).bind(&claim.token).fetch_optional(&self.pool).await?) }, || self.product_creation_fence_now()).await?;
        Ok(destination)
    }
}

impl Database {
    /// Whether this preparation reserves its destination for the checkout itself.
    ///
    /// # Errors
    /// Returns a database error if the layout cannot be read.
    pub async fn parent_first_checkout_is_root(&self, request_id: &str) -> DbResult<bool> {
        Ok(sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM project_parent_first_preparations WHERE request_id=?1 AND checkout_is_root=1)")
            .bind(request_id).fetch_one(&self.pool).await?)
    }

    /// Returns the verified private sibling for checkout-root preparations only.
    ///
    /// # Errors
    /// Returns an error for missing, unsettled, replaced, nonprivate or Git-visible custody.
    pub async fn parent_first_checkout_custody(
        &self,
        request_id: &str,
    ) -> DbResult<Option<(String, String)>> {
        let row: Option<(String, Option<String>, String)> = sqlx::query_as("SELECT destination || '-custody',custody_identity,parent_identity FROM project_parent_first_preparations WHERE request_id=?1 AND checkout_is_root=1")
            .bind(request_id).fetch_optional(&self.pool).await?;
        if let Some((path, identity, parent)) = row {
            verify_checkout_custody(Path::new(&path), identity.as_deref(), &parent)?;
            return Ok(identity.map(|identity| (path, identity)));
        }
        Ok(None)
    }

    pub async fn parent_first_checkout_parent_identity(
        &self,
        request_id: &str,
        claim: &ProductCreationClaim,
    ) -> DbResult<String> {
        Ok(sqlx::query_scalar("SELECT CASE WHEN p.checkout_is_root=1 THEN p.parent_identity ELSE p.directory_identity END FROM project_parent_first_preparations p JOIN product_creation_jobs j ON j.request_id=p.request_id WHERE p.request_id=?1 AND p.generation=?2 AND p.worker_id=?3 AND p.claim_token=?4 AND ((p.checkout_is_root=1 AND p.custody_identity IS NOT NULL) OR p.directory_identity IS NOT NULL) AND j.status='claimed' AND j.claim_generation=?2 AND j.claim_worker_id=?3 AND j.claim_token=?4 AND j.claim_lease_until_unix_micros>?5")
            .bind(request_id).bind(claim.generation).bind(&claim.worker_id).bind(&claim.token).bind(self.product_creation_fence_now()).fetch_one(&self.pool).await?)
    }

    async fn verify_managed_plan_children(
        &self,
        request_id: &str,
        plan: &ManagedProjectPlan,
        destination: &Path,
        verify_head: bool,
    ) -> DbResult<()> {
        let checkout_is_root = self.parent_first_checkout_is_root(request_id).await?;
        if checkout_is_root
            && !matches!(
                plan.roots(),
                [ManagedProjectRoot::Checkout { ordinal: 0, .. }]
            )
        {
            return Err(DbError::Serialization(
                "invalid checkout-root capture".into(),
            ));
        }
        for root in plan.roots() {
            if let ManagedProjectRoot::Checkout {
                ordinal,
                source,
                identity,
            } = root
            {
                crate::project_root_observation::verify_checkout_identity(source, identity)
                    .map_err(DbError::Serialization)?;
                let facts: (String, String, String, String, String) = sqlx::query_as(
                    "SELECT r.resource_identity,e.checkout_identity,e.registration_identity,e.common_identity,s.exact_checkout_oid FROM product_creation_project_root_starts s JOIN product_creation_resource_reservations r ON r.id=s.reservation_id AND r.request_id=s.request_id AND r.status='present' JOIN product_creation_project_physical_evidence e ON e.reservation_id=r.id WHERE s.request_id=?1 AND s.ordinal=?2 AND r.repository_identity=?3",
                ).bind(request_id).bind(ordinal).bind(source.to_str().ok_or_else(|| DbError::Serialization("non-UTF-8 root".into()))?).fetch_one(&self.pool).await?;
                let checkout = if checkout_is_root {
                    destination.to_owned()
                } else {
                    destination.join(root.exposure())
                };
                if Path::new(&facts.0) != checkout {
                    return Err(DbError::Serialization("managed child path changed".into()));
                }
                let observed = crate::project_root_observation::checkout_identity(&checkout)
                    .map_err(DbError::Serialization)?;
                let fingerprint = phoenix_core::git::observe_linked_worktree_fingerprint(&checkout)
                    .ok_or_else(|| DbError::Serialization("missing registration".into()))?;
                if observed.checkout != facts.1
                    || format!("{}:{}", observed.git_dir, fingerprint) != facts.2
                    || observed.common_dir != facts.3
                    || observed.common_dir != identity.common_dir
                {
                    return Err(DbError::Serialization("managed child changed".into()));
                }
                if verify_head {
                    verify_checkout_head(&checkout, &facts.4)?;
                }
            }
        }
        let count: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM product_creation_project_root_starts WHERE request_id=?1",
        )
        .bind(request_id)
        .fetch_one(&self.pool)
        .await?;
        let expected = plan
            .roots()
            .iter()
            .filter(|r| matches!(r, ManagedProjectRoot::Checkout { .. }))
            .count();
        if usize::try_from(count).ok() != Some(expected) {
            return Err(DbError::Serialization(
                "unexpected managed checkout reservation".into(),
            ));
        }
        Ok(())
    }

    /// Settle the shared exposure after every managed child has settled.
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
        let plan = self.managed_project_plan(request_id).await?;
        self.verify_managed_plan_children(request_id, &plan, &destination, true)
            .await?;
        let Some(shared) = plan.shared() else {
            self.verify_parent_first_workspace(request_id, Some(claim), 0)
                .await?;
            return Ok(());
        };
        let ManagedProjectRoot::Shared {
            source: target,
            identity: expected,
            ..
        } = shared
        else {
            return Err(DbError::Serialization("missing shared root".into()));
        };
        let exposure = shared.exposure();
        if crate::project_root_observation::directory_identity(target)
            .map_err(DbError::Serialization)?
            != *expected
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
            let target_c = std::ffi::CString::new(target.as_os_str().as_bytes())
                .map_err(|_| DbError::Serialization("invalid shared path".into()))?;
            let exposure_c = std::ffi::CString::new(exposure.as_bytes())
                .map_err(|_| DbError::Serialization("invalid shared exposure".into()))?;
            if unsafe { libc::symlinkat(target_c.as_ptr(), dir.as_raw_fd(), exposure_c.as_ptr()) }
                != 0
            {
                return Err(DbError::Serialization(
                    std::io::Error::last_os_error().to_string(),
                ));
            }
            let path = destination.join(&exposure);
            let metadata = std::fs::symlink_metadata(&path)
                .map_err(|e| DbError::Serialization(e.to_string()))?;
            if !metadata.file_type().is_symlink()
                || std::fs::read_link(&path).map_err(|e| DbError::Serialization(e.to_string()))?
                    != *target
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
        let facts: (String, String, String, i64, Option<String>) = sqlx::query_as(
            "SELECT destination,parent_identity,directory_identity,shared_link_attempted,shared_link_identity FROM project_parent_first_preparations WHERE request_id=?1 AND directory_identity IS NOT NULL",
        ).bind(request_id).fetch_one(&self.pool).await?;
        let plan = self.managed_project_plan(request_id).await?;
        let destination = PathBuf::from(&facts.0);
        let authority = self.external_composition_parent.as_ref().ok_or_else(|| {
            DbError::Serialization("external parent authority unavailable".into())
        })?;
        if destination.parent() != Some(authority.path.as_path()) {
            return Err(DbError::Serialization("workspace parent changed".into()));
        }
        let sources: Vec<PathBuf> = plan
            .roots()
            .iter()
            .map(|root| match root {
                ManagedProjectRoot::Checkout { source, .. }
                | ManagedProjectRoot::Shared { source, .. } => source.clone(),
            })
            .collect();
        let parent = authority.open_managed_plan_with_relationship(
            &sources,
            crate::project_root_observation::physical_relationship,
        )?;
        let dir = open_directory_nofollow(&destination)?;
        require_private_fd(&dir)?;
        if fd_identity(&parent)? != facts.1 || fd_identity(&dir)? != facts.2 {
            return Err(DbError::Serialization("workspace directory changed".into()));
        }
        match (plan.shared(), facts.3, facts.4.as_deref()) {
            (None, 0, None) => {}
            (
                Some(
                    root @ ManagedProjectRoot::Shared {
                        source, identity, ..
                    },
                ),
                1,
                Some(link_identity),
            ) => {
                if crate::project_root_observation::directory_identity(source)
                    .map_err(DbError::Serialization)?
                    != *identity
                {
                    return Err(DbError::Serialization("shared target changed".into()));
                }
                let link = destination.join(root.exposure());
                let meta = std::fs::symlink_metadata(&link)
                    .map_err(|e| DbError::Serialization(e.to_string()))?;
                if !meta.file_type().is_symlink()
                    || format!("{}:{}", meta.dev(), meta.ino()) != link_identity
                    || std::fs::read_link(&link)
                        .map_err(|e| DbError::Serialization(e.to_string()))?
                        != *source
                {
                    return Err(DbError::Serialization("shared link changed".into()));
                }
            }
            _ => {
                return Err(DbError::Serialization(
                    "shared link proof does not match capture".into(),
                ))
            }
        }
        self.verify_managed_plan_children(request_id, &plan, &destination, mode != 2)
            .await?;
        if mode == 2 {
            let valid: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM valid_project_workspace_bindings b JOIN product_creation_jobs j ON j.request_id=b.request_id JOIN conversations c ON c.work_scope_id=b.work_scope_id AND c.id=j.published_conversation_id AND c.archived=0 WHERE j.request_id=?1 AND j.status='published' AND b.destination=?2)").bind(request_id).bind(&facts.0).fetch_one(&self.pool).await?;
            if !valid {
                return Err(DbError::Serialization("published workspace changed".into()));
            }
        } else {
            let claim = claim.ok_or_else(|| DbError::Serialization("missing claim".into()))?;
            require_live_lease(async { Ok(sqlx::query_scalar("SELECT j.claim_lease_until_unix_micros FROM product_creation_jobs j JOIN project_parent_first_preparations p ON p.request_id=j.request_id WHERE j.request_id=?1 AND j.claim_generation=?2 AND j.claim_worker_id=?3 AND j.claim_token=?4 AND p.destination=?5 AND p.directory_identity=?6 AND ((?7=0 AND j.status='claimed' AND p.generation=?2 AND p.worker_id=?3 AND p.claim_token=?4) OR (?7=1 AND j.status='delivery_pending' AND EXISTS (SELECT 1 FROM valid_project_workspace_bindings b WHERE b.request_id=j.request_id)))")
                .bind(request_id).bind(claim.generation).bind(&claim.worker_id).bind(&claim.token).bind(&facts.0).bind(&facts.2).bind(mode).fetch_optional(&self.pool).await?) }, || self.product_creation_fence_now()).await?;
        }
        self.parent_first_checkout_custody(request_id).await?;
        if fd_identity(&open_directory_nofollow(&destination)?)? != facts.2 {
            return Err(DbError::Serialization(
                "workspace changed during verification".into(),
            ));
        }
        Ok(facts.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn checkout_custody_marker_check_accepts_only_absence() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().canonicalize().unwrap();
        let fd = open_directory_nofollow(&path).unwrap();
        require_no_checkout_custody_git_marker(&fd).unwrap();
        let marker = path.join(".git");
        let assert_marker = || {
            assert!(require_no_checkout_custody_git_marker(&fd)
                .unwrap_err()
                .to_string()
                .contains("checkout custody contains a Git marker"));
        };
        std::fs::create_dir(&marker).unwrap();
        assert_marker();
        std::fs::remove_dir(&marker).unwrap();
        std::fs::write(&marker, b"gitdir: ../elsewhere\n").unwrap();
        assert_marker();
        let not_directory = std::fs::File::open(&marker).unwrap().into();
        assert!(require_no_checkout_custody_git_marker(&not_directory)
            .unwrap_err()
            .to_string()
            .contains("cannot inspect checkout custody Git marker"));
        std::fs::remove_file(&marker).unwrap();
        std::os::unix::fs::symlink(path.join("missing"), &marker).unwrap();
        assert_marker();
    }
}
