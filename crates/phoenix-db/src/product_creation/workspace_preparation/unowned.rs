use super::*;

struct Evidence {
    destination: String,
    parent: String,
    targets: [std::path::PathBuf; 2],
    checkout: crate::project_root_observation::CheckoutIdentity,
    shared: String,
}

impl Database {
    async fn unowned_admit(
        &self,
        request: &str,
        claim: &ProductCreationClaim,
        destination: &str,
        parent: &str,
    ) -> DbResult<bool> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let changed = sqlx::query("INSERT INTO project_unowned_preparations (request_id,destination,parent_identity,generation,worker_id,claim_token)
            SELECT j.request_id,?5,?6,?2,?3,?4 FROM product_creation_jobs j
            JOIN product_creation_projects p ON p.request_id=j.request_id AND p.git_policy='direct'
            JOIN product_creation_project_roots g ON g.request_id=j.request_id AND g.ordinal=0 AND g.kind='git_checkout'
            JOIN product_creation_project_roots s ON s.request_id=j.request_id AND s.ordinal=1 AND s.kind='directory'
            WHERE j.request_id=?1 AND j.status='claimed' AND j.provisioning_stage='validate_intent' AND j.claim_generation=?2 AND j.claim_worker_id=?3
              AND j.claim_token=?4 AND j.claim_lease_until_unix_micros>?7
              AND j.pin_exact_checkout_oid IS NULL AND j.pin_logical_base IS NULL AND j.pin_freshness IS NULL
            AND j.staging_path IS NULL AND j.staging_repo_root IS NULL AND j.staging_exact_oid IS NULL
              AND (SELECT count(*) FROM product_creation_project_roots r WHERE r.request_id=j.request_id)=2
              AND NOT EXISTS (SELECT 1 FROM product_creation_resource_reservations r WHERE r.request_id=j.request_id OR (r.resource_identity=?5 AND r.status <> 'released'))
              AND NOT EXISTS (SELECT 1 FROM product_creation_project_root_starts r WHERE r.request_id=j.request_id)
              AND NOT EXISTS (SELECT 1 FROM product_creation_project_effect_admissions a WHERE a.request_id=j.request_id OR a.resource_identity=?5)
              AND NOT EXISTS (SELECT 1 FROM project_workspace_preparations w WHERE w.request_id=j.request_id OR w.destination=?5)
            ON CONFLICT DO NOTHING")
            .bind(request).bind(claim.generation).bind(&claim.worker_id).bind(&claim.token).bind(destination).bind(parent)
            .bind(self.product_creation_fence_now()).execute(&mut *tx).await?.rows_affected();
        let live: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM product_creation_jobs WHERE request_id=?1 AND status='claimed' AND claim_generation=?2 AND claim_worker_id=?3 AND claim_token=?4 AND claim_lease_until_unix_micros>?5)")
            .bind(request).bind(claim.generation).bind(&claim.worker_id).bind(&claim.token).bind(self.product_creation_fence_now()).fetch_one(&mut *tx).await?;
        if changed != 1 || !live {
            tx.rollback().await?;
            return Ok(false);
        }
        tx.commit().await?;
        Ok(true)
    }

    async fn unowned_settle(
        &self,
        request: &str,
        claim: &ProductCreationClaim,
        facts: &Evidence,
        directory: &str,
        links: &[String; 2],
    ) -> DbResult<bool> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let changed = sqlx::query("UPDATE project_unowned_preparations SET directory_identity=?5,checkout_link_identity=?6,shared_link_identity=?7
          WHERE request_id=?1 AND generation=?2 AND worker_id=?3 AND claim_token=?4 AND directory_identity IS NULL AND destination=?8 AND parent_identity=?9
          AND EXISTS (SELECT 1 FROM product_creation_jobs j JOIN product_creation_projects p ON p.request_id=j.request_id AND p.git_policy='direct'
            JOIN product_creation_project_roots g ON g.request_id=j.request_id AND g.ordinal=0 AND g.kind='git_checkout'
            JOIN product_creation_project_roots s ON s.request_id=j.request_id AND s.ordinal=1 AND s.kind='directory'
            WHERE j.request_id=?1 AND j.status='claimed' AND j.provisioning_stage='validate_intent' AND j.claim_generation=?2 AND j.claim_worker_id=?3 AND j.claim_token=?4 AND j.claim_lease_until_unix_micros>?10
            AND j.pin_exact_checkout_oid IS NULL AND j.pin_logical_base IS NULL AND j.pin_freshness IS NULL
            AND j.staging_path IS NULL AND j.staging_repo_root IS NULL AND j.staging_exact_oid IS NULL
            AND g.resolved_path=?11 AND g.checkout_identity=?12 AND g.git_dir_identity=?13 AND g.common_dir_identity=?14
            AND s.resolved_path=?15 AND s.directory_identity=?16
            AND (SELECT count(*) FROM product_creation_project_roots r WHERE r.request_id=j.request_id)=2
            AND NOT EXISTS (SELECT 1 FROM product_creation_resource_reservations r WHERE r.request_id=j.request_id OR (r.resource_identity=?8 AND r.status <> 'released'))
            AND NOT EXISTS (SELECT 1 FROM product_creation_project_root_starts r WHERE r.request_id=j.request_id)
            AND NOT EXISTS (SELECT 1 FROM product_creation_project_effect_admissions a WHERE a.request_id=j.request_id OR a.resource_identity=?8)
            AND NOT EXISTS (SELECT 1 FROM project_workspace_preparations w WHERE w.request_id=j.request_id OR w.destination=?8))")
          .bind(request).bind(claim.generation).bind(&claim.worker_id).bind(&claim.token).bind(directory).bind(&links[0]).bind(&links[1])
          .bind(&facts.destination).bind(&facts.parent).bind(self.product_creation_fence_now())
          .bind(facts.targets[0].to_string_lossy().as_ref()).bind(&facts.checkout.checkout).bind(&facts.checkout.git_dir).bind(&facts.checkout.common_dir)
          .bind(facts.targets[1].to_string_lossy().as_ref()).bind(&facts.shared).execute(&mut *tx).await?.rows_affected();
        let live: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM product_creation_jobs WHERE request_id=?1 AND status='claimed' AND claim_generation=?2 AND claim_worker_id=?3 AND claim_token=?4 AND claim_lease_until_unix_micros>?5)")
          .bind(request).bind(claim.generation).bind(&claim.worker_id).bind(&claim.token).bind(self.product_creation_fence_now()).fetch_one(&mut *tx).await?;
        if changed != 1 || !live {
            tx.rollback().await?;
            return Ok(false);
        }
        tx.commit().await?;
        Ok(true)
    }
}

impl Database {
    async fn unowned_facts(&self, request: &str) -> DbResult<Evidence> {
        self.unowned_facts_for(request, 0).await
    }

    async fn unowned_facts_for(&self, request: &str, mode: i64) -> DbResult<Evidence> {
        let row: (String,String,String,String,String,String,String,String) = sqlx::query_as(
          "SELECT u.destination,u.parent_identity,g.resolved_path,g.checkout_identity,g.git_dir_identity,g.common_dir_identity,s.resolved_path,s.directory_identity
           FROM project_unowned_preparations u JOIN product_creation_projects p ON p.request_id=u.request_id AND p.git_policy='direct'
           JOIN product_creation_jobs j ON j.request_id=u.request_id
             AND ((?2=0 AND j.status='claimed' AND j.provisioning_stage='validate_intent' AND j.staging_path IS NULL)
               OR (?2=1 AND j.status='delivery_pending' AND j.staging_path=u.destination AND EXISTS (SELECT 1 FROM valid_project_workspace_bindings b WHERE b.request_id=j.request_id))
               OR (?2=2 AND j.status='published' AND j.staging_path=u.destination AND EXISTS (SELECT 1 FROM valid_project_workspace_bindings b JOIN conversations c ON c.work_scope_id=b.work_scope_id AND c.id=j.published_conversation_id AND c.archived=0 WHERE b.request_id=j.request_id)))
           JOIN product_creation_project_roots g ON g.request_id=u.request_id AND g.ordinal=0 AND g.kind='git_checkout'
           JOIN product_creation_project_roots s ON s.request_id=u.request_id AND s.ordinal=1 AND s.kind='directory'
           WHERE u.request_id=?1 AND (SELECT count(*) FROM product_creation_project_roots r WHERE r.request_id=u.request_id)=2
           AND j.pin_exact_checkout_oid IS NULL AND j.pin_logical_base IS NULL AND j.pin_freshness IS NULL
            AND j.staging_repo_root IS NULL AND j.staging_exact_oid IS NULL
           AND NOT EXISTS(SELECT 1 FROM product_creation_resource_reservations r WHERE r.request_id=u.request_id OR (r.resource_identity=u.destination AND r.status <> 'released'))
           AND NOT EXISTS(SELECT 1 FROM product_creation_project_root_starts r WHERE r.request_id=u.request_id)
           AND NOT EXISTS(SELECT 1 FROM product_creation_project_effect_admissions a WHERE a.request_id=u.request_id OR a.resource_identity=u.destination)
           AND NOT EXISTS(SELECT 1 FROM project_workspace_preparations w WHERE w.request_id=u.request_id OR w.destination=u.destination)")
          .bind(request).bind(mode).fetch_one(&self.pool).await?;
        Ok(Evidence {
            destination: row.0,
            parent: row.1,
            targets: [row.2.into(), row.6.into()],
            checkout: crate::project_root_observation::CheckoutIdentity {
                checkout: row.3,
                git_dir: row.4,
                common_dir: row.5,
            },
            shared: row.7,
        })
    }

    #[cfg(any(test, feature = "test-support"))]
    async fn unowned_verify(
        &self,
        request: &str,
        authority: &ExternalCompositionParent,
    ) -> DbResult<String> {
        self.unowned_verify_for(request, authority, 0).await
    }

    async fn unowned_verify_for(
        &self,
        request: &str,
        authority: &ExternalCompositionParent,
        mode: i64,
    ) -> DbResult<String> {
        let facts = self.unowned_facts_for(request, mode).await?;
        let (directory, first, second): (String,String,String) = sqlx::query_as("SELECT directory_identity,checkout_link_identity,shared_link_identity FROM project_unowned_preparations WHERE request_id=?1 AND directory_identity IS NOT NULL")
          .bind(request).fetch_one(&self.pool).await?;
        crate::project_root_observation::verify_checkout_identity(
            &facts.targets[0],
            &facts.checkout,
        )
        .map_err(DbError::Serialization)?;
        verify_workspace_paths_named(
            std::path::Path::new(&facts.destination),
            &facts.parent,
            &facts.checkout.checkout,
            facts.targets[0]
                .to_str()
                .ok_or_else(|| DbError::Serialization("non UTF-8 root".into()))?,
            ParentKind::External,
            Some(authority),
            &directory,
            &facts.targets,
            &[facts.checkout.checkout.clone(), facts.shared.clone()],
            &[first, second],
            ["0-direct", "1-shared"],
        )?;
        Ok(facts.destination)
    }

    pub(super) async fn verify_unowned_for_lifecycle(
        &self,
        request: &str,
        claim: Option<&ProductCreationClaim>,
        mode: i64,
    ) -> DbResult<String> {
        let authority = self.external_composition_parent.as_ref().ok_or_else(|| {
            DbError::Serialization("external parent authority unavailable".into())
        })?;
        if mode != 2 {
            let claim = claim.ok_or_else(|| DbError::Serialization("missing claim".into()))?;
            if !self
                .unowned_lifecycle_claim_live(request, claim, mode)
                .await?
            {
                return Err(DbError::Serialization(
                    "unowned claim lost; preserve destination and seek operator review".into(),
                ));
            }
        }
        let destination = self.unowned_verify_for(request, authority, mode).await?;
        if mode == 2 {
            let valid: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM valid_project_workspace_bindings b JOIN product_creation_jobs j ON j.request_id=b.request_id JOIN conversations c ON c.work_scope_id=b.work_scope_id AND c.id=j.published_conversation_id AND c.archived=0 WHERE j.request_id=?1 AND j.status='published' AND b.destination=?2)")
                .bind(request).bind(&destination).fetch_one(&self.pool).await?;
            if !valid {
                return Err(DbError::Serialization("published workspace changed".into()));
            }
        } else if let Some(claim) = claim {
            if !self
                .unowned_lifecycle_claim_live(request, claim, mode)
                .await?
            {
                return Err(DbError::Serialization(
                    "unowned claim lost; preserve destination and seek operator review".into(),
                ));
            }
        }
        Ok(destination)
    }

    async fn unowned_lifecycle_claim_live(
        &self,
        request: &str,
        claim: &ProductCreationClaim,
        mode: i64,
    ) -> DbResult<bool> {
        let live: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM product_creation_jobs j JOIN project_unowned_preparations u ON u.request_id=j.request_id WHERE j.request_id=?1 AND j.claim_generation=?2 AND j.claim_worker_id=?3 AND j.claim_token=?4 AND j.claim_lease_until_unix_micros>?5 AND ((?6=0 AND j.status='claimed' AND j.provisioning_stage='validate_intent' AND u.generation=?2 AND u.worker_id=?3 AND u.claim_token=?4) OR (?6=1 AND j.status='delivery_pending' AND j.provisioning_stage='bootstrap_initial_turn')))")
            .bind(request).bind(claim.generation).bind(&claim.worker_id).bind(&claim.token)
            .bind(self.product_creation_fence_now()).bind(mode).fetch_one(&self.pool).await?;
        Ok(live)
    }

    async fn unowned_prepare(
        &self,
        request: &str,
        claim: &ProductCreationClaim,
        destination: &str,
        authority: &ExternalCompositionParent,
    ) -> DbResult<()> {
        if !self
            .unowned_admit(request, claim, destination, &authority.identity)
            .await?
        {
            return Err(DbError::Serialization(
                "claim lost or preparation already admitted; preserve destination".into(),
            ));
        }
        let live: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM product_creation_jobs j JOIN project_unowned_preparations u ON u.request_id=j.request_id WHERE j.request_id=?1 AND j.status='claimed' AND j.provisioning_stage='validate_intent' AND j.claim_generation=?2 AND j.claim_worker_id=?3 AND j.claim_token=?4 AND j.claim_lease_until_unix_micros>?5 AND u.generation=?2 AND u.worker_id=?3 AND u.claim_token=?4 AND u.directory_identity IS NULL)")
            .bind(request).bind(claim.generation).bind(&claim.worker_id).bind(&claim.token).bind(self.product_creation_fence_now()).fetch_one(&self.pool).await?;
        if !live {
            return Err(DbError::Serialization(
                "claim lost; preserve destination".into(),
            ));
        }
        let facts = self.unowned_facts(request).await?;
        crate::project_root_observation::verify_checkout_identity(
            &facts.targets[0],
            &facts.checkout,
        )
        .map_err(DbError::Serialization)?;
        let (directory, links) = compose_workspace_links(
            std::path::Path::new(&facts.destination),
            &facts.targets,
            &[facts.checkout.checkout.clone(), facts.shared.clone()],
            &facts.parent,
            facts.targets[0]
                .to_str()
                .ok_or_else(|| DbError::Serialization("non UTF-8 root".into()))?,
            &facts.checkout.checkout,
            ParentKind::External,
            Some(authority),
            ["0-direct", "1-shared"],
        )?;
        crate::project_root_observation::verify_checkout_identity(
            &facts.targets[0],
            &facts.checkout,
        )
        .map_err(DbError::Serialization)?;
        verify_workspace_paths_named(
            std::path::Path::new(&facts.destination),
            &facts.parent,
            &facts.checkout.checkout,
            facts.targets[0]
                .to_str()
                .ok_or_else(|| DbError::Serialization("non UTF-8 root".into()))?,
            ParentKind::External,
            Some(authority),
            &directory,
            &facts.targets,
            &[facts.checkout.checkout.clone(), facts.shared.clone()],
            &links,
            ["0-direct", "1-shared"],
        )?;
        if !self
            .unowned_settle(request, claim, &facts, &directory, &links)
            .await?
        {
            return Err(DbError::Serialization(
                "claim lost; preserve destination".into(),
            ));
        }
        Ok(())
    }
    pub async fn prepare_or_read_direct_project_workspace(
        &self,
        claimed: &ClaimedProductCreationJob,
    ) -> DbResult<String> {
        let admitted: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM project_unowned_preparations WHERE request_id=?1)",
        )
        .bind(&claimed.job.request_id)
        .fetch_one(&self.pool)
        .await?;
        if admitted {
            self.read_prepared_project_workspace(&claimed.job.request_id, &claimed.claim)
                .await
        } else {
            self.prepare_direct_project_workspace(claimed).await
        }
    }

    pub async fn prepare_direct_project_workspace(
        &self,
        claimed: &ClaimedProductCreationJob,
    ) -> DbResult<String> {
        let authority = self.external_composition_parent.as_ref().ok_or_else(|| {
            DbError::Serialization("external parent authority unavailable".into())
        })?;
        let job = self
            .get_product_creation_job(&claimed.job.request_id)
            .await?
            .ok_or_else(|| DbError::Serialization("Project job missing".into()))?;
        if job.product_conversation_id != claimed.job.product_conversation_id {
            return Err(DbError::Serialization(
                "Project product identifier changed".into(),
            ));
        }
        let id = uuid::Uuid::parse_str(job.product_conversation_id.as_str())
            .map_err(|_| DbError::Serialization("invalid Project product identifier".into()))?;
        let destination = authority.path.join(id.to_string());
        let destination = destination
            .to_str()
            .ok_or_else(|| DbError::Serialization("non UTF-8 workspace destination".into()))?;
        self.unowned_prepare(
            &claimed.job.request_id,
            &claimed.claim,
            destination,
            authority,
        )
        .await?;
        self.read_prepared_project_workspace(&claimed.job.request_id, &claimed.claim)
            .await
    }

    #[cfg(any(test, feature = "test-support"))]
    pub async fn prepare_unowned_project_for_qualification(
        &self,
        request: &str,
        claim: &ProductCreationClaim,
        destination: &str,
    ) -> DbResult<()> {
        let authority = self.external_composition_parent.as_ref().ok_or_else(|| {
            DbError::Serialization("external parent authority unavailable".into())
        })?;
        self.unowned_prepare(request, claim, destination, authority)
            .await
    }

    #[cfg(any(test, feature = "test-support"))]
    pub async fn verify_unowned_project_for_qualification(
        &self,
        request: &str,
    ) -> DbResult<String> {
        let authority = self.external_composition_parent.as_ref().ok_or_else(|| {
            DbError::Serialization("external parent authority unavailable".into())
        })?;
        self.unowned_verify(request, authority).await
    }
}

#[cfg(all(test, target_os = "linux", feature = "test-support"))]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[tokio::test]
    #[allow(clippy::too_many_lines)]
    async fn unowned_member_preparation_survives_database_reopen() {
        let temp = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(temp.path()).unwrap();
        let checkout = root.join("checkout");
        let shared = root.join("shared");
        let parent = root.join("parent");
        for p in [&checkout, &shared, &parent] {
            std::fs::create_dir(p).unwrap();
        }
        std::fs::set_permissions(&parent, std::fs::Permissions::from_mode(0o700)).unwrap();
        assert!(phoenix_core::git::test_command(&[])
            .args(["init", "-q"])
            .arg(&checkout)
            .status()
            .unwrap()
            .success());
        std::fs::write(checkout.join("existing"), b"keep").unwrap();
        let inventory = phoenix_core::git::test_command(&[])
            .args(["worktree", "list", "--porcelain"])
            .current_dir(&checkout)
            .output()
            .unwrap();
        assert!(inventory.status.success());
        let before_status = phoenix_core::git::test_command(&[])
            .args(["status", "--porcelain=v1", "--untracked-files=all"])
            .current_dir(&checkout)
            .output()
            .unwrap();
        assert!(before_status.status.success());
        let database = root.join("test.db");
        let db = Database::open_migrated_for_test(database.to_str().unwrap())
            .await
            .unwrap();
        sqlx::query("INSERT INTO named_projects (id,name,created_at_us) VALUES ('p','Project',0)")
            .execute(db.pool())
            .await
            .unwrap();
        sqlx::query("INSERT INTO named_project_roots (project_id,ordinal,kind,location) VALUES ('p',0,'git_checkout',?1),('p',1,'directory',?2)")
          .bind(checkout.to_str().unwrap()).bind(shared.to_str().unwrap()).execute(db.pool()).await.unwrap();
        let project = db.get_project_blueprint("p").await.unwrap().unwrap();
        let capture = crate::project_root_observation::validate_project_capture(&project).unwrap();
        let intent = ProductCreationIntent {
            access_plan: None,
            origin: ProductCreationOrigin::UserApi,
            cwd: checkout.to_string_lossy().into_owned(),
            objective: "inspect".into(),
            model: Some("gpt-5".into()),
            effort: None,
            images: vec![],
            llm_language: LlmLanguage::Caveman,
            workspace: ProductCreationWorkspace::UseThisCheckout,
        };
        assert!(db
            .accept_project_member("ordinary-direct", "p", &intent, Some(&capture))
            .await
            .is_err());
        db.accept_unowned_project_for_qualification("direct", "p", &intent, Some(&capture))
            .await
            .unwrap();
        assert!(matches!(
            db.accept_project_member("direct", "p", &intent, None)
                .await
                .unwrap(),
            ProductCreationAcceptOutcome::Conflict
        ));
        let claim = db
            .claim_project_product_creation(
                "direct",
                "worker",
                "token",
                phoenix_time::utc_now(),
                chrono::Duration::minutes(10),
            )
            .await
            .unwrap()
            .unwrap()
            .claim;
        db.accept_unowned_project_for_qualification("uncertain", "p", &intent, Some(&capture))
            .await
            .unwrap();
        let uncertain = db
            .claim_project_product_creation(
                "uncertain",
                "worker",
                "uncertain-token",
                phoenix_time::utc_now(),
                chrono::Duration::minutes(10),
            )
            .await
            .unwrap()
            .unwrap()
            .claim;
        let stale = ProductCreationClaim {
            worker_id: uncertain.worker_id.clone(),
            token: "stale".into(),
            generation: uncertain.generation,
            lease_until: uncertain.lease_until,
        };
        db.accept_unowned_project_for_qualification("other", "p", &intent, Some(&capture))
            .await
            .unwrap();
        let other = db
            .claim_project_product_creation(
                "other",
                "other-worker",
                "other-token",
                phoenix_time::utc_now(),
                chrono::Duration::minutes(10),
            )
            .await
            .unwrap()
            .unwrap()
            .claim;
        let occupied_destination = parent.join("occupied");
        assert!(db
            .reserve_product_creation_resource(
                "other-reservation",
                "other",
                &other,
                "repository",
                occupied_destination.to_str().unwrap(),
                phoenix_time::utc_now()
            )
            .await
            .unwrap());
        let uncertain_destination = parent.join("uncertain");
        let authority = ExternalCompositionParent::observe(&parent).unwrap();
        assert!(!db
            .unowned_admit(
                "uncertain",
                &uncertain,
                occupied_destination.to_str().unwrap(),
                &authority.identity
            )
            .await
            .unwrap());
        assert!(!db
            .unowned_admit(
                "uncertain",
                &stale,
                uncertain_destination.to_str().unwrap(),
                &authority.identity
            )
            .await
            .unwrap());
        assert!(db
            .unowned_admit(
                "uncertain",
                &uncertain,
                uncertain_destination.to_str().unwrap(),
                &authority.identity
            )
            .await
            .unwrap());
        assert!(!db
            .reserve_product_creation_resource(
                "other-collision",
                "other",
                &other,
                "repository",
                uncertain_destination.to_str().unwrap(),
                phoenix_time::utc_now()
            )
            .await
            .unwrap());
        assert!(!db
            .unowned_admit(
                "uncertain",
                &uncertain,
                parent.join("second-uncertain").to_str().unwrap(),
                &authority.identity
            )
            .await
            .unwrap());
        assert!(!db
            .cancel_product_creation("uncertain", phoenix_time::utc_now())
            .await
            .unwrap());
        assert!(!db
            .request_product_creation_deletion("uncertain", phoenix_time::utc_now())
            .await
            .unwrap());
        assert!(db.unowned_verify("uncertain", &authority).await.is_err());
        assert!(!db
            .record_product_creation_staging("uncertain", &uncertain, "staging", "repo", "oid")
            .await
            .unwrap());
        let uncertain_facts = db.unowned_facts("uncertain").await.unwrap();
        let (uncertain_directory, uncertain_links) = compose_workspace_links(
            &uncertain_destination,
            &uncertain_facts.targets,
            &[
                uncertain_facts.checkout.checkout.clone(),
                uncertain_facts.shared.clone(),
            ],
            &uncertain_facts.parent,
            uncertain_facts.targets[0].to_str().unwrap(),
            &uncertain_facts.checkout.checkout,
            ParentKind::External,
            Some(&authority),
            ["0-direct", "1-shared"],
        )
        .unwrap();
        sqlx::query("UPDATE product_creation_jobs SET claim_lease_until_unix_micros=1 WHERE request_id='uncertain'")
            .execute(db.pool()).await.unwrap();
        assert!(!db
            .unowned_settle(
                "uncertain",
                &uncertain,
                &uncertain_facts,
                &uncertain_directory,
                &uncertain_links
            )
            .await
            .unwrap());
        assert!(db.unowned_verify("uncertain", &authority).await.is_err());
        assert!(uncertain_destination.join("0-direct").exists());
        let replacement_claim = db
            .claim_project_product_creation(
                "uncertain",
                "replacement-worker",
                "replacement-token",
                phoenix_time::utc_now(),
                chrono::Duration::minutes(10),
            )
            .await
            .unwrap()
            .unwrap()
            .claim;
        assert!(db
            .unowned_prepare(
                "uncertain",
                &replacement_claim,
                parent.join("replacement-attempt").to_str().unwrap(),
                &authority,
            )
            .await
            .is_err());
        assert!(!parent.join("replacement-attempt").exists());
        assert!(db
            .unowned_prepare(
                "uncertain",
                &uncertain,
                parent.join("uncertain-retry").to_str().unwrap(),
                &authority
            )
            .await
            .is_err());
        assert!(!parent.join("uncertain-retry").exists());
        let destination = parent.join("workspace");
        db.unowned_prepare("direct", &claim, destination.to_str().unwrap(), &authority)
            .await
            .unwrap();
        assert!(db
            .unowned_prepare(
                "direct",
                &claim,
                parent.join("second").to_str().unwrap(),
                &authority
            )
            .await
            .is_err());
        assert!(!parent.join("second").exists());
        assert_eq!(
            phoenix_core::git::test_command(&[])
                .args(["worktree", "list", "--porcelain"])
                .current_dir(&checkout)
                .output()
                .unwrap()
                .stdout,
            inventory.stdout
        );
        assert_eq!(
            phoenix_core::git::test_command(&[])
                .args(["status", "--porcelain=v1", "--untracked-files=all"])
                .current_dir(&checkout)
                .output()
                .unwrap()
                .stdout,
            before_status.stdout
        );
        let managed_count: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM product_creation_project_root_starts WHERE request_id='direct'",
        )
        .fetch_one(db.pool())
        .await
        .unwrap();
        assert_eq!(managed_count, 0);
        assert!(db
            .get_product_creation_resource_reservations("direct")
            .await
            .unwrap()
            .is_empty());
        assert!(!db
            .record_product_creation_staging("direct", &claim, "staging", "repo", "oid")
            .await
            .unwrap());
        let job = db
            .get_product_creation_job("direct")
            .await
            .unwrap()
            .unwrap();
        let scope = phoenix_core::work_scope::WorkScopeId::new();
        let mut conversation =
            crate::product_creation::product_creation_tests::published_conversation(
                "stale-unowned-publication",
                job.product_conversation_id.clone(),
                scope,
                destination.to_str().unwrap(),
            );
        conversation.archived = true;
        let input = crate::product_creation::ProductCreationPublishInput {
            request_id: "direct".into(),
            claim: claim.clone(),
            conversation,
            authority_kind: phoenix_core::work_scope::AuthorityKind::Direct,
            environment: phoenix_core::work_scope::EnvironmentContext::UnownedCwd {
                cwd: destination.to_str().unwrap().into(),
            },
            git_publication: None,
        };
        assert!(!db
            .publish_product_creation_inner_impl(
                &input,
                Some(destination.to_str().unwrap()),
                true,
                true
            )
            .await
            .unwrap());
        assert_eq!(db.test_product_creation_now(), Some(claim.lease_until));
        let after_fence: (i64, i64, Option<String>) = sqlx::query_as("SELECT (SELECT count(*) FROM conversations WHERE id='stale-unowned-publication'), (SELECT count(*) FROM work_scopes WHERE project_mapping_request_id='direct'), published_conversation_id FROM product_creation_jobs WHERE request_id='direct'").fetch_one(db.pool()).await.unwrap();
        assert_eq!(after_fence, (0, 0, None));
        db.product_creation_test_now.lock().unwrap().now = None;
        sqlx::query("UPDATE product_creation_jobs SET claim_lease_until_unix_micros=1 WHERE request_id='direct'").execute(db.pool()).await.unwrap();
        assert!(!db
            .publish_product_creation_inner(&input, Some(destination.to_str().unwrap()), true)
            .await
            .unwrap());
        let replacement = db
            .claim_project_product_creation(
                "direct",
                "new-worker",
                "new-token",
                phoenix_time::utc_now(),
                chrono::Duration::minutes(10),
            )
            .await
            .unwrap()
            .unwrap()
            .claim;
        assert!(!db
            .publish_product_creation_inner(&input, Some(destination.to_str().unwrap()), true)
            .await
            .unwrap());
        let successor_input = crate::product_creation::ProductCreationPublishInput {
            claim: replacement.clone(),
            ..input
        };
        assert!(!db
            .publish_product_creation_inner(
                &successor_input,
                Some(destination.to_str().unwrap()),
                true
            )
            .await
            .unwrap());
        let partial: (i64, i64, i64) = sqlx::query_as("SELECT (SELECT count(*) FROM conversations WHERE id='stale-unowned-publication'), (SELECT count(*) FROM work_scopes WHERE project_mapping_request_id='direct'), (SELECT count(*) FROM valid_project_workspace_bindings WHERE request_id='direct')").fetch_one(db.pool()).await.unwrap();
        assert_eq!(partial, (0, 0, 0));
        let current = db
            .get_product_creation_job("direct")
            .await
            .unwrap()
            .unwrap();
        assert!(current.published_conversation_id.is_none());
        assert!(destination.exists());
        assert!(db.unowned_verify("direct", &authority).await.is_ok());
        assert!(db
            .unowned_prepare(
                "direct",
                &replacement,
                parent.join("settled-retry").to_str().unwrap(),
                &authority
            )
            .await
            .is_err());
        assert!(!parent.join("settled-retry").exists());
        assert!(db
            .unowned_prepare(
                "direct",
                &claim,
                parent.join("after-expiry").to_str().unwrap(),
                &authority
            )
            .await
            .is_err());
        assert!(!parent.join("after-expiry").exists());
        db.pool().close().await;
        drop(db);
        drop(capture);
        drop(project);
        drop(authority);
        drop(claim);
        let reopened = Database::open(database.to_str().unwrap()).await.unwrap();
        assert!(reopened
            .verify_unowned_project_for_qualification("direct")
            .await
            .is_err());
        let wrong_parent = root.join("wrong-parent");
        std::fs::create_dir(&wrong_parent).unwrap();
        std::fs::set_permissions(&wrong_parent, std::fs::Permissions::from_mode(0o700)).unwrap();
        let reopened = reopened
            .with_qualification_composition_parent(&wrong_parent)
            .unwrap();
        assert!(reopened
            .verify_unowned_project_for_qualification("direct")
            .await
            .is_err());
        let reopened = reopened
            .with_qualification_composition_parent(&parent)
            .unwrap();
        assert!(reopened
            .verify_unowned_project_for_qualification("uncertain")
            .await
            .is_err());
        let verified = reopened
            .verify_unowned_project_for_qualification("direct")
            .await
            .unwrap();
        std::fs::write(
            std::path::Path::new(&verified).join("0-direct/written"),
            b"created",
        )
        .unwrap();
        assert_eq!(std::fs::read(checkout.join("written")).unwrap(), b"created");
        std::fs::write(
            std::path::Path::new(&verified).join("1-shared/visible"),
            b"shared",
        )
        .unwrap();
        assert_eq!(std::fs::read(shared.join("visible")).unwrap(), b"shared");
        std::fs::rename(&shared, root.join("old-shared")).unwrap();
        std::fs::create_dir(&shared).unwrap();
        assert!(reopened
            .verify_unowned_project_for_qualification("direct")
            .await
            .is_err());
        std::fs::rename(&shared, root.join("replacement-shared")).unwrap();
        std::fs::rename(root.join("old-shared"), &shared).unwrap();
        assert!(reopened
            .verify_unowned_project_for_qualification("direct")
            .await
            .is_ok());
        std::fs::rename(&checkout, root.join("old-checkout")).unwrap();
        std::fs::create_dir(&checkout).unwrap();
        assert!(phoenix_core::git::test_command(&[])
            .args(["init", "-q"])
            .arg(&checkout)
            .status()
            .unwrap()
            .success());
        assert!(reopened
            .verify_unowned_project_for_qualification("direct")
            .await
            .is_err());
        assert_eq!(
            std::fs::read(root.join("old-checkout/existing")).unwrap(),
            b"keep"
        );
    }
}
