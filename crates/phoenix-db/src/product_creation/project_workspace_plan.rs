use super::*;
use sha2::Digest as _;
use std::collections::HashSet;
use std::path::{Component, Path, PathBuf};

/// Durable destinations for one accepted request, in accepted ordinal order.
/// This is a plan, not evidence that anything exists or is owned on disk.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProjectWorkspacePlan {
    pub request_id: String,
    pub project_id: String,
    /// Composed root for multiple roots, checkout for one managed root, absent for one shared root.
    pub owned_workspace_path: Option<String>,
    pub roots: Vec<PlannedProjectRoot>,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PlannedProjectRoot {
    pub ordinal: i64,
    pub intent: ProjectRootIntent,
    /// Actual path made available to the conversation, not the target of a shared link.
    pub exposure_path: String,
    pub managed_checkout_path: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProposedProjectWorkspacePaths {
    /// Required for multiple roots, absent for a single root (whose layout is derived).
    pub composed_workspace_path: Option<String>,
    pub roots: Vec<ProposedProjectRootPaths>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProposedProjectRootPaths {
    pub ordinal: i64,
    /// Required for multiple roots, absent for a single root (whose exposure is derived).
    pub exposure_path: Option<String>,
    /// Required for an unreserved managed root, ignored for an already reserved managed root,
    /// and forbidden for shared roots.
    pub managed_checkout_path: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectCompositionAuthority {
    pub request_id: String,
    pub product_conversation_id: ProductConversationId,
    pub workspace_path: String,
    pub plan_fingerprint: String,
    pub ownership_token: String,
    pub parent_identity: crate::project_root_capture::DirectoryIdentity,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectCompositionCleanupState {
    pub authority: ProjectCompositionAuthority,
    pub stage_identity: Option<crate::project_root_capture::DirectoryIdentity>,
    pub cleanup_intent: bool,
    pub cleanup_completed: bool,
    pub no_stage_cleanup_completed: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProjectCompositionCleanupLookup {
    /// The current cleanup lease is no longer authoritative.
    ClaimExpired,
    /// The live cleanup lease won the transaction, but composition authority was never persisted.
    NoAuthority,
    Authority(Box<ProjectCompositionCleanupState>),
}

impl Database {
    pub async fn project_composition_cleanup_state(
        &self,
        cleanup: &ProductCreationCleanupJob,
    ) -> DbResult<ProjectCompositionCleanupLookup> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let now = self.product_creation_fence_now();
        let row = sqlx::query(
            "SELECT a.request_id AS authority_request_id,
                    a.product_conversation_id, a.workspace_path, a.plan_fingerprint,
                    a.ownership_token, a.parent_device, a.parent_file, a.parent_birth,
                    s.stage_device, s.stage_file, s.stage_birth,
                    s.cleanup_intent, s.cleanup_completed,
                    n.completed AS no_stage_cleanup_completed
             FROM product_creation_jobs j
             LEFT JOIN project_workspace_composition_authorities a ON a.request_id = j.request_id
             LEFT JOIN project_workspace_composition_stage_claims s ON s.request_id = j.request_id
             LEFT JOIN project_workspace_composition_no_stage_cleanup n ON n.request_id = j.request_id
             WHERE j.request_id = ?1 AND j.status IN ('cancelling', 'deletion_pending')
               AND j.claim_generation = ?2 AND j.cleanup_worker_id = ?3
               AND j.cleanup_token = ?4 AND j.cleanup_lease_until_unix_micros > ?5",
        )
        .bind(&cleanup.job.request_id)
        .bind(cleanup.claim.generation)
        .bind(&cleanup.claim.worker_id)
        .bind(&cleanup.claim.token)
        .bind(now)
        .fetch_optional(&mut *tx)
        .await?;
        let Some(row) = row else {
            tx.commit().await?;
            return Ok(ProjectCompositionCleanupLookup::ClaimExpired);
        };
        if row
            .try_get::<Option<String>, _>("authority_request_id")?
            .is_none()
        {
            tx.commit().await?;
            return Ok(ProjectCompositionCleanupLookup::NoAuthority);
        }
        let stage_device: Option<String> = row.try_get("stage_device")?;
        let stage_file: Option<String> = row.try_get("stage_file")?;
        let stage_birth: Option<String> = row.try_get("stage_birth")?;
        let stage_identity = match (stage_device, stage_file, stage_birth) {
            (None, None, None) => None,
            (Some(device), Some(file), Some(birth)) => {
                Some(crate::project_root_capture::DirectoryIdentity {
                    device,
                    file,
                    birth,
                })
            }
            _ => return Err(invalid("Project composition stage identity is incomplete")),
        };
        tx.commit().await?;
        Ok(ProjectCompositionCleanupLookup::Authority(Box::new(
            ProjectCompositionCleanupState {
                authority: ProjectCompositionAuthority {
                    request_id: cleanup.job.request_id.clone(),
                    product_conversation_id: ProductConversationId::parse(
                        row.try_get::<String, _>("product_conversation_id")?,
                    )
                    .map_err(|error| invalid(&error.to_string()))?,
                    workspace_path: row.try_get("workspace_path")?,
                    plan_fingerprint: row.try_get("plan_fingerprint")?,
                    ownership_token: row.try_get("ownership_token")?,
                    parent_identity: crate::project_root_capture::DirectoryIdentity {
                        device: row.try_get("parent_device")?,
                        file: row.try_get("parent_file")?,
                        birth: row.try_get("parent_birth")?,
                    },
                },
                stage_identity,
                cleanup_intent: row
                    .try_get::<Option<i64>, _>("cleanup_intent")?
                    .unwrap_or(0)
                    != 0,
                cleanup_completed: row
                    .try_get::<Option<i64>, _>("cleanup_completed")?
                    .unwrap_or(0)
                    != 0,
                no_stage_cleanup_completed: row
                    .try_get::<Option<i64>, _>("no_stage_cleanup_completed")?
                    .unwrap_or(0)
                    != 0,
            },
        )))
    }

    pub async fn authorize_project_composition_cleanup(
        &self,
        cleanup: &ProductCreationCleanupJob,
        authority: &ProjectCompositionAuthority,
        stage_identity: &crate::project_root_capture::DirectoryIdentity,
    ) -> DbResult<bool> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let now = self.product_creation_fence_now();
        let result = sqlx::query(
            "UPDATE project_workspace_composition_stage_claims
             SET cleanup_intent = 1
             WHERE request_id = ?1 AND stage_device = ?2 AND stage_file = ?3 AND stage_birth = ?4
               AND EXISTS (SELECT 1 FROM project_workspace_composition_authorities a
                 WHERE a.request_id = ?1 AND a.product_conversation_id = ?5
                   AND a.workspace_path = ?6 AND a.plan_fingerprint = ?7
                   AND a.ownership_token = ?8 AND a.parent_device = ?9
                   AND a.parent_file = ?10 AND a.parent_birth = ?11)
               AND NOT EXISTS (SELECT 1 FROM project_workspace_composition_link_receipts r
                 WHERE r.request_id = ?1)
               AND NOT EXISTS (SELECT 1 FROM project_workspace_composition_link_authorizations x
                 LEFT JOIN project_workspace_composition_link_receipts r
                   ON r.request_id = x.request_id AND r.ordinal = x.ordinal
                 WHERE x.request_id = ?1 AND r.request_id IS NULL)
               AND EXISTS (SELECT 1 FROM product_creation_jobs j WHERE j.request_id = ?1
                 AND j.status IN ('cancelling', 'deletion_pending') AND j.claim_generation = ?12
                 AND j.cleanup_worker_id = ?13 AND j.cleanup_token = ?14
                 AND j.cleanup_lease_until_unix_micros > ?15)",
        )
        .bind(&cleanup.job.request_id)
        .bind(&stage_identity.device)
        .bind(&stage_identity.file)
        .bind(&stage_identity.birth)
        .bind(authority.product_conversation_id.as_str())
        .bind(&authority.workspace_path)
        .bind(&authority.plan_fingerprint)
        .bind(&authority.ownership_token)
        .bind(&authority.parent_identity.device)
        .bind(&authority.parent_identity.file)
        .bind(&authority.parent_identity.birth)
        .bind(cleanup.claim.generation)
        .bind(&cleanup.claim.worker_id)
        .bind(&cleanup.claim.token)
        .bind(now)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(result.rows_affected() == 1)
    }

    pub async fn complete_project_composition_cleanup(
        &self,
        cleanup: &ProductCreationCleanupJob,
        stage_identity: &crate::project_root_capture::DirectoryIdentity,
    ) -> DbResult<bool> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let now = self.product_creation_fence_now();
        let result = sqlx::query(
            "UPDATE project_workspace_composition_stage_claims SET cleanup_completed = 1
             WHERE request_id = ?1 AND stage_device = ?2 AND stage_file = ?3 AND stage_birth = ?4
               AND cleanup_intent = 1 AND EXISTS (SELECT 1 FROM product_creation_jobs j
                 WHERE j.request_id = ?1 AND j.status IN ('cancelling', 'deletion_pending')
                   AND j.claim_generation = ?5 AND j.cleanup_worker_id = ?6 AND j.cleanup_token = ?7
                   AND j.cleanup_lease_until_unix_micros > ?8)",
        )
        .bind(&cleanup.job.request_id)
        .bind(&stage_identity.device)
        .bind(&stage_identity.file)
        .bind(&stage_identity.birth)
        .bind(cleanup.claim.generation)
        .bind(&cleanup.claim.worker_id)
        .bind(&cleanup.claim.token)
        .bind(now)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(result.rows_affected() == 1)
    }

    /// Records a fenced cleanup result when composition authority exists but no stage inode was claimed.
    pub async fn complete_project_composition_no_stage_cleanup(
        &self,
        cleanup: &ProductCreationCleanupJob,
        authority: &ProjectCompositionAuthority,
    ) -> DbResult<bool> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let now = self.product_creation_fence_now();
        sqlx::query(
            "INSERT INTO project_workspace_composition_no_stage_cleanup (request_id, completed)
             SELECT a.request_id, 1 FROM project_workspace_composition_authorities a
             WHERE a.request_id = ?1 AND a.product_conversation_id = ?2
               AND a.workspace_path = ?3 AND a.plan_fingerprint = ?4
               AND a.ownership_token = ?5 AND a.parent_device = ?6
               AND a.parent_file = ?7 AND a.parent_birth = ?8
               AND NOT EXISTS (SELECT 1 FROM project_workspace_composition_stage_claims s
                 WHERE s.request_id = a.request_id)
               AND NOT EXISTS (SELECT 1 FROM project_workspace_composition_link_authorizations x
                 LEFT JOIN project_workspace_composition_link_receipts r
                   ON r.request_id = x.request_id AND r.ordinal = x.ordinal
                 WHERE x.request_id = a.request_id AND r.request_id IS NULL)
               AND EXISTS (SELECT 1 FROM product_creation_jobs j WHERE j.request_id = ?1
                 AND j.status IN ('cancelling', 'deletion_pending') AND j.claim_generation = ?9
                 AND j.cleanup_worker_id = ?10 AND j.cleanup_token = ?11
                 AND j.cleanup_lease_until_unix_micros > ?12)
             ON CONFLICT(request_id) DO NOTHING",
        )
        .bind(&cleanup.job.request_id)
        .bind(authority.product_conversation_id.as_str())
        .bind(&authority.workspace_path)
        .bind(&authority.plan_fingerprint)
        .bind(&authority.ownership_token)
        .bind(&authority.parent_identity.device)
        .bind(&authority.parent_identity.file)
        .bind(&authority.parent_identity.birth)
        .bind(cleanup.claim.generation)
        .bind(&cleanup.claim.worker_id)
        .bind(&cleanup.claim.token)
        .bind(now)
        .execute(&mut *tx)
        .await?;
        let completed: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM project_workspace_composition_no_stage_cleanup n
             JOIN project_workspace_composition_authorities a USING (request_id)
             JOIN product_creation_jobs j ON j.request_id = n.request_id
             WHERE n.request_id = ?1 AND n.completed = 1 AND a.product_conversation_id = ?2
               AND a.workspace_path = ?3 AND a.plan_fingerprint = ?4 AND a.ownership_token = ?5
               AND a.parent_device = ?6 AND a.parent_file = ?7 AND a.parent_birth = ?8
               AND NOT EXISTS (SELECT 1 FROM project_workspace_composition_stage_claims s
                 WHERE s.request_id = n.request_id)
               AND NOT EXISTS (SELECT 1 FROM project_workspace_composition_link_authorizations x
                 LEFT JOIN project_workspace_composition_link_receipts r
                   ON r.request_id = x.request_id AND r.ordinal = x.ordinal
                 WHERE x.request_id = n.request_id AND r.request_id IS NULL)
               AND j.status IN ('cancelling', 'deletion_pending') AND j.claim_generation = ?9
               AND j.cleanup_worker_id = ?10 AND j.cleanup_token = ?11
               AND j.cleanup_lease_until_unix_micros > ?12)",
        )
        .bind(&cleanup.job.request_id)
        .bind(authority.product_conversation_id.as_str())
        .bind(&authority.workspace_path)
        .bind(&authority.plan_fingerprint)
        .bind(&authority.ownership_token)
        .bind(&authority.parent_identity.device)
        .bind(&authority.parent_identity.file)
        .bind(&authority.parent_identity.birth)
        .bind(cleanup.claim.generation)
        .bind(&cleanup.claim.worker_id)
        .bind(&cleanup.claim.token)
        .bind(now)
        .fetch_one(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(completed)
    }

    pub async fn claimed_project_composition_authority(
        &self,
        request_id: &str,
        claim: &ProductCreationClaim,
    ) -> DbResult<Option<ProjectCompositionAuthority>> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        self.require_project_creation_claim_on(&mut tx, request_id, claim)
            .await?;
        let row = sqlx::query(
            "SELECT product_conversation_id, workspace_path, plan_fingerprint, ownership_token,
                    parent_device, parent_file, parent_birth
             FROM project_workspace_composition_authorities WHERE request_id = ?1",
        )
        .bind(request_id)
        .fetch_optional(&mut *tx)
        .await?;
        self.require_project_creation_claim_on(&mut tx, request_id, claim)
            .await?;
        let authority = if let Some(row) = row {
            Some(ProjectCompositionAuthority {
                request_id: request_id.to_owned(),
                product_conversation_id: ProductConversationId::parse(
                    row.try_get::<String, _>("product_conversation_id")?,
                )
                .map_err(|error| invalid(&error.to_string()))?,
                workspace_path: row.try_get("workspace_path")?,
                plan_fingerprint: row.try_get("plan_fingerprint")?,
                ownership_token: row.try_get("ownership_token")?,
                parent_identity: crate::project_root_capture::DirectoryIdentity {
                    device: row.try_get("parent_device")?,
                    file: row.try_get("parent_file")?,
                    birth: row.try_get("parent_birth")?,
                },
            })
        } else {
            None
        };
        tx.commit().await?;
        Ok(authority)
    }

    /// Persist an exact plan-bound filesystem capability before materializing composition.
    pub async fn establish_project_composition_authority(
        &self,
        request_id: &str,
        product_conversation_id: &ProductConversationId,
        claim: &ProductCreationClaim,
        supplied_plan: &ProjectWorkspacePlan,
        ownership_token: &str,
        parent_identity: &crate::project_root_capture::DirectoryIdentity,
    ) -> DbResult<ProjectCompositionAuthority> {
        if ownership_token.trim().is_empty() || supplied_plan.roots.len() < 2 {
            return Err(invalid("invalid Project composition authority input"));
        }
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        self.require_project_creation_claim_on(&mut tx, request_id, claim)
            .await?;
        let capture = Self::accepted_project_workspace_on(&mut tx, request_id)
            .await?
            .ok_or_else(|| invalid("request has no accepted Project workspace"))?;
        let plan = Self::project_workspace_plan_on(&mut tx, request_id, &capture)
            .await?
            .ok_or_else(|| invalid("request has no persisted Project plan"))?;
        if plan != *supplied_plan || plan.owned_workspace_path.is_none() {
            return Err(invalid("Project composition plan changed before staging"));
        }
        let product: String = sqlx::query_scalar(
            "SELECT product_conversation_id FROM product_creation_jobs WHERE request_id = ?1",
        )
        .bind(request_id)
        .fetch_one(&mut *tx)
        .await?;
        if product != product_conversation_id.as_str() {
            return Err(invalid("Project composition product identity changed"));
        }
        let encoded = serde_json::to_vec(&plan).map_err(|error| serialization(&error))?;
        let fingerprint = sha2::Sha256::digest(encoded).iter().fold(
            String::with_capacity(64),
            |mut output, byte| {
                use std::fmt::Write as _;
                let _ = write!(output, "{byte:02x}");
                output
            },
        );
        let workspace_path = plan
            .owned_workspace_path
            .as_deref()
            .ok_or_else(|| invalid("Project composition plan has no owned workspace path"))?;
        sqlx::query(
            "INSERT OR IGNORE INTO project_workspace_composition_authorities
             (request_id, product_conversation_id, workspace_path, plan_fingerprint,
              ownership_token, parent_device, parent_file, parent_birth)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
        )
        .bind(request_id)
        .bind(product_conversation_id.as_str())
        .bind(workspace_path)
        .bind(&fingerprint)
        .bind(ownership_token)
        .bind(&parent_identity.device)
        .bind(&parent_identity.file)
        .bind(&parent_identity.birth)
        .execute(&mut *tx)
        .await?;
        self.require_project_creation_claim_on(&mut tx, request_id, claim)
            .await?;
        let row = sqlx::query(
            "SELECT product_conversation_id, workspace_path, plan_fingerprint, ownership_token,
                    parent_device, parent_file, parent_birth
             FROM project_workspace_composition_authorities WHERE request_id = ?1",
        )
        .bind(request_id)
        .fetch_one(&mut *tx)
        .await?;
        let authority = ProjectCompositionAuthority {
            request_id: request_id.to_owned(),
            product_conversation_id: ProductConversationId::parse(
                row.try_get::<String, _>("product_conversation_id")?,
            )
            .map_err(|error| invalid(&error.to_string()))?,
            workspace_path: row.try_get("workspace_path")?,
            plan_fingerprint: row.try_get("plan_fingerprint")?,
            ownership_token: row.try_get("ownership_token")?,
            parent_identity: crate::project_root_capture::DirectoryIdentity {
                device: row.try_get("parent_device")?,
                file: row.try_get("parent_file")?,
                birth: row.try_get("parent_birth")?,
            },
        };
        if &authority.product_conversation_id != product_conversation_id
            || authority.workspace_path != workspace_path
            || authority.plan_fingerprint != fingerprint
            || authority.parent_identity != *parent_identity
        {
            return Err(invalid(
                "persisted Project composition authority does not match",
            ));
        }
        tx.commit().await?;
        Ok(authority)
    }

    pub async fn project_composition_stage_identity(
        &self,
        request_id: &str,
        claim: &ProductCreationClaim,
        authority: &ProjectCompositionAuthority,
    ) -> DbResult<Option<crate::project_root_capture::DirectoryIdentity>> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        self.require_project_creation_claim_on(&mut tx, request_id, claim)
            .await?;
        let row = sqlx::query(
            "SELECT s.stage_device, s.stage_file, s.stage_birth
             FROM project_workspace_composition_stage_claims s
             JOIN project_workspace_composition_authorities a USING (request_id)
             WHERE s.request_id = ?1 AND a.product_conversation_id = ?2
               AND a.workspace_path = ?3 AND a.plan_fingerprint = ?4
               AND a.ownership_token = ?5 AND a.parent_device = ?6
               AND a.parent_file = ?7 AND a.parent_birth = ?8",
        )
        .bind(request_id)
        .bind(authority.product_conversation_id.as_str())
        .bind(&authority.workspace_path)
        .bind(&authority.plan_fingerprint)
        .bind(&authority.ownership_token)
        .bind(&authority.parent_identity.device)
        .bind(&authority.parent_identity.file)
        .bind(&authority.parent_identity.birth)
        .fetch_optional(&mut *tx)
        .await?;
        self.require_project_creation_claim_on(&mut tx, request_id, claim)
            .await?;
        let identity = if let Some(row) = row {
            Some(crate::project_root_capture::DirectoryIdentity {
                device: row.try_get("stage_device")?,
                file: row.try_get("stage_file")?,
                birth: row.try_get("stage_birth")?,
            })
        } else {
            None
        };
        tx.commit().await?;
        Ok(identity)
    }

    pub async fn claim_project_composition_stage(
        &self,
        request_id: &str,
        claim: &ProductCreationClaim,
        authority: &ProjectCompositionAuthority,
        stage_identity: &crate::project_root_capture::DirectoryIdentity,
    ) -> DbResult<crate::project_root_capture::DirectoryIdentity> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        self.require_project_creation_claim_on(&mut tx, request_id, claim)
            .await?;
        let authority_matches: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM project_workspace_composition_authorities
             WHERE request_id = ?1 AND product_conversation_id = ?2 AND workspace_path = ?3
               AND plan_fingerprint = ?4 AND ownership_token = ?5
               AND parent_device = ?6 AND parent_file = ?7 AND parent_birth = ?8)",
        )
        .bind(request_id)
        .bind(authority.product_conversation_id.as_str())
        .bind(&authority.workspace_path)
        .bind(&authority.plan_fingerprint)
        .bind(&authority.ownership_token)
        .bind(&authority.parent_identity.device)
        .bind(&authority.parent_identity.file)
        .bind(&authority.parent_identity.birth)
        .fetch_one(&mut *tx)
        .await?;
        if !authority_matches {
            return Err(invalid(
                "Project composition authority changed before stage claim",
            ));
        }
        sqlx::query(
            "INSERT OR IGNORE INTO project_workspace_composition_stage_claims
             (request_id, stage_device, stage_file, stage_birth) VALUES (?1, ?2, ?3, ?4)",
        )
        .bind(request_id)
        .bind(&stage_identity.device)
        .bind(&stage_identity.file)
        .bind(&stage_identity.birth)
        .execute(&mut *tx)
        .await?;
        self.require_project_creation_claim_on(&mut tx, request_id, claim)
            .await?;
        let row = sqlx::query(
            "SELECT stage_device, stage_file, stage_birth
             FROM project_workspace_composition_stage_claims WHERE request_id = ?1",
        )
        .bind(request_id)
        .fetch_one(&mut *tx)
        .await?;
        let persisted = crate::project_root_capture::DirectoryIdentity {
            device: row.try_get("stage_device")?,
            file: row.try_get("stage_file")?,
            birth: row.try_get("stage_birth")?,
        };
        if persisted != *stage_identity {
            return Err(invalid(
                "persisted Project composition stage identity does not match",
            ));
        }
        tx.commit().await?;
        Ok(persisted)
    }

    /// Authorize installation at the live-claim linearization point for the exact staged path.
    pub async fn authorize_project_composition_install(
        &self,
        request_id: &str,
        claim: &ProductCreationClaim,
        authority: &ProjectCompositionAuthority,
        stage_identity: &crate::project_root_capture::DirectoryIdentity,
    ) -> DbResult<()> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        self.require_project_creation_claim_on(&mut tx, request_id, claim)
            .await?;
        let capture = Self::accepted_project_workspace_on(&mut tx, request_id)
            .await?
            .ok_or_else(|| invalid("request has no accepted Project workspace"))?;
        let plan = Self::project_workspace_plan_on(&mut tx, request_id, &capture)
            .await?
            .ok_or_else(|| invalid("request has no persisted Project plan"))?;
        let encoded = serde_json::to_vec(&plan).map_err(|error| serialization(&error))?;
        let fingerprint = sha2::Sha256::digest(encoded).iter().fold(
            String::with_capacity(64),
            |mut output, byte| {
                use std::fmt::Write as _;
                let _ = write!(output, "{byte:02x}");
                output
            },
        );
        let product_id: String = sqlx::query_scalar(
            "SELECT product_conversation_id FROM product_creation_jobs WHERE request_id = ?1",
        )
        .bind(request_id)
        .fetch_one(&mut *tx)
        .await?;
        if authority.request_id != request_id
            || product_id != authority.product_conversation_id.as_str()
            || plan.owned_workspace_path.as_deref() != Some(authority.workspace_path.as_str())
            || fingerprint != authority.plan_fingerprint
        {
            return Err(invalid(
                "Project composition plan changed before install authorization",
            ));
        }
        super::project_composition_link_receipts::require_complete_receipts_on(
            &mut tx,
            &plan,
            &fingerprint,
            stage_identity,
            request_id,
        )
        .await?;
        let changed = sqlx::query(
            "UPDATE project_workspace_composition_stage_claims
             SET install_authorized = 1
             WHERE request_id = ?1 AND stage_device = ?2 AND stage_file = ?3 AND stage_birth = ?4
               AND EXISTS (SELECT 1 FROM project_workspace_composition_authorities a
                 WHERE a.request_id = ?1 AND a.product_conversation_id = ?5
                   AND a.workspace_path = ?6 AND a.plan_fingerprint = ?7
                   AND a.ownership_token = ?8 AND a.parent_device = ?9
                   AND a.parent_file = ?10 AND a.parent_birth = ?11)",
        )
        .bind(request_id)
        .bind(&stage_identity.device)
        .bind(&stage_identity.file)
        .bind(&stage_identity.birth)
        .bind(authority.product_conversation_id.as_str())
        .bind(&authority.workspace_path)
        .bind(&authority.plan_fingerprint)
        .bind(&authority.ownership_token)
        .bind(&authority.parent_identity.device)
        .bind(&authority.parent_identity.file)
        .bind(&authority.parent_identity.birth)
        .execute(&mut *tx)
        .await?;
        let authorized: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM project_workspace_composition_stage_claims s
             JOIN project_workspace_composition_authorities a USING (request_id)
             WHERE s.request_id = ?1 AND s.stage_device = ?2 AND s.stage_file = ?3
               AND s.stage_birth = ?4 AND s.install_authorized = 1
               AND a.product_conversation_id = ?5 AND a.workspace_path = ?6
               AND a.plan_fingerprint = ?7 AND a.ownership_token = ?8
               AND a.parent_device = ?9 AND a.parent_file = ?10 AND a.parent_birth = ?11)",
        )
        .bind(request_id)
        .bind(&stage_identity.device)
        .bind(&stage_identity.file)
        .bind(&stage_identity.birth)
        .bind(authority.product_conversation_id.as_str())
        .bind(&authority.workspace_path)
        .bind(&authority.plan_fingerprint)
        .bind(&authority.ownership_token)
        .bind(&authority.parent_identity.device)
        .bind(&authority.parent_identity.file)
        .bind(&authority.parent_identity.birth)
        .fetch_one(&mut *tx)
        .await?;
        if !authorized || changed.rows_affected() > 1 {
            return Err(invalid(
                "Project composition install authorization did not match",
            ));
        }
        self.require_project_creation_claim_on(&mut tx, request_id, claim)
            .await?;
        tx.commit().await?;
        Ok(())
    }

    /// Load or establish the complete path plan in one live-claim-fenced transaction.
    /// `propose` is synchronous and must only calculate paths (no I/O or effects). It is never
    /// called on replay. Its second argument is the existing reservation destination by ordinal.
    /// The returned paths, not the proposal, are authoritative on both first planning and replay.
    pub async fn load_or_create_project_workspace_plan(
        &self,
        request_id: &str,
        claim: &ProductCreationClaim,
        propose: impl FnOnce(
            &AcceptedProjectWorkspace,
            &[Option<String>],
        ) -> DbResult<ProposedProjectWorkspacePaths>,
    ) -> DbResult<ProjectWorkspacePlan> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        self.require_project_creation_claim_on(&mut tx, request_id, claim)
            .await?;
        let capture = Self::accepted_project_workspace_on(&mut tx, request_id)
            .await?
            .ok_or_else(|| invalid("request has no accepted Project workspace"))?;
        validate_capture(&capture)?;
        let reserved = reserved_destinations(&mut tx, request_id, claim, &capture).await?;
        let stored = Self::project_workspace_plan_on(&mut tx, request_id, &capture).await?;
        let is_new = stored.is_none();
        let plan = match stored {
            Some(plan) => plan,
            None => build_plan(
                request_id,
                &capture,
                &reserved,
                propose(&capture, &reserved)?,
            )?,
        };
        let owned_paths = validate_plan(&plan, request_id, &capture, &reserved)?;
        let foreign: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM product_creation_resource_reservations
             WHERE request_id <> ?1 AND status <> 'released'
               AND resource_identity IN (SELECT value FROM json_each(?2)))",
        )
        .bind(request_id)
        .bind(serde_json::to_string(&owned_paths).map_err(|error| serialization(&error))?)
        .fetch_one(&mut *tx)
        .await?;
        if foreign {
            return Err(invalid("destination has a foreign reservation"));
        }
        // Recheck the server clock after planning, including time spent in the proposal.
        self.require_project_creation_claim_on(&mut tx, request_id, claim)
            .await?;
        if is_new {
            sqlx::query(
                "INSERT INTO project_workspace_plans
                 (request_id, project_id, owned_workspace_path, root_count)
                 VALUES (?1, ?2, ?3, ?4)",
            )
            .bind(request_id)
            .bind(&plan.project_id)
            .bind(&plan.owned_workspace_path)
            .bind(i64::try_from(plan.roots.len()).map_err(|_| invalid("too many planned roots"))?)
            .execute(&mut *tx)
            .await?;
            for root in &plan.roots {
                sqlx::query(
                    "INSERT INTO project_workspace_plan_roots
                     (request_id, ordinal, exposure_path, managed_checkout_path)
                     VALUES (?1, ?2, ?3, ?4)",
                )
                .bind(request_id)
                .bind(root.ordinal)
                .bind(&root.exposure_path)
                .bind(&root.managed_checkout_path)
                .execute(&mut *tx)
                .await?;
            }
        }
        tx.commit().await?;
        Ok(plan)
    }

    #[cfg(any(test, feature = "test-support"))]
    pub(super) async fn validate_project_workspace_plan_for_publication_on(
        tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
        request_id: &str,
        claim: &ProductCreationClaim,
        capture: &AcceptedProjectWorkspace,
    ) -> DbResult<ProjectWorkspacePlan> {
        let reserved = reserved_destinations(tx, request_id, claim, capture).await?;
        let plan = Self::project_workspace_plan_on(tx, request_id, capture)
            .await?
            .ok_or_else(|| invalid("Project path plan is missing"))?;
        validate_plan(&plan, request_id, capture, &reserved)?;
        Ok(plan)
    }

    pub(super) async fn project_workspace_plan_on(
        tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
        request_id: &str,
        capture: &AcceptedProjectWorkspace,
    ) -> DbResult<Option<ProjectWorkspacePlan>> {
        let parent = sqlx::query(
            "SELECT project_id, owned_workspace_path, root_count
             FROM project_workspace_plans WHERE request_id = ?1",
        )
        .bind(request_id)
        .fetch_optional(&mut **tx)
        .await?;
        let Some(parent) = parent else {
            return Ok(None);
        };
        let project_id: String = parent.try_get("project_id")?;
        if project_id != capture.project_id {
            return Err(invalid(
                "persisted Project plan disagrees with accepted workspace",
            ));
        }
        let owned_workspace_path: Option<String> = parent.try_get("owned_workspace_path")?;
        let root_count: i64 = parent.try_get("root_count")?;
        let rows = sqlx::query(
            "SELECT ordinal, exposure_path, managed_checkout_path
             FROM project_workspace_plan_roots WHERE request_id = ?1 ORDER BY ordinal",
        )
        .bind(request_id)
        .fetch_all(&mut **tx)
        .await?;
        if i64::try_from(rows.len()).ok() != Some(root_count) || rows.len() != capture.roots.len() {
            return Err(invalid(
                "persisted Project plan disagrees with accepted roots",
            ));
        }
        let roots = rows
            .into_iter()
            .enumerate()
            .map(|(index, row)| {
                let ordinal: i64 = row.try_get("ordinal")?;
                if usize::try_from(ordinal).ok() != Some(index) {
                    return Err(invalid("persisted Project plan has invalid root ordinal"));
                }
                Ok(PlannedProjectRoot {
                    ordinal,
                    intent: capture.roots[index].clone(),
                    exposure_path: row.try_get("exposure_path")?,
                    managed_checkout_path: row.try_get("managed_checkout_path")?,
                })
            })
            .collect::<DbResult<Vec<_>>>()?;
        Ok(Some(ProjectWorkspacePlan {
            request_id: request_id.to_owned(),
            project_id,
            owned_workspace_path,
            roots,
        }))
    }
}

async fn reserved_destinations(
    tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
    request_id: &str,
    claim: &ProductCreationClaim,
    capture: &AcceptedProjectWorkspace,
) -> DbResult<Vec<Option<String>>> {
    // Include both all rows owned by the job (unexpected ones fail closed) and any foreign
    // row using one of its expected keys. The accepted pin need not exist until reservation.
    let rows = sqlx::query(
        "SELECT r.id, r.request_id, r.generation, r.repository_identity, r.resource_identity,
                r.status, r.ownership_token, root.ordinal, root.exact_checkout_oid
         FROM product_creation_resource_reservations r
         LEFT JOIN product_creation_project_roots root
           ON root.request_id = ?1 AND r.id = ?1 || ':project-root:' || root.ordinal
         WHERE r.request_id = ?1 OR r.id IN (
             SELECT ?1 || ':project-root:' || ordinal FROM product_creation_project_roots
             WHERE request_id = ?1
         )",
    )
    .bind(request_id)
    .fetch_all(&mut **tx)
    .await?;
    let mut destinations = vec![None; capture.roots.len()];
    let mut seen = HashSet::new();
    for row in rows {
        let reservation = parse_product_creation_resource_reservation_row(&row)?;
        let ordinal: Option<i64> = row.try_get("ordinal")?;
        let index = ordinal
            .and_then(|ordinal| usize::try_from(ordinal).ok())
            .filter(|&i| i < capture.roots.len())
            .ok_or_else(|| invalid("unexpected Project reservation key"))?;
        let ProjectRootIntent::ManagedGit { resolved, .. } = &capture.roots[index] else {
            return Err(invalid("reservation for a shared Project root"));
        };
        let pin: Option<String> = row.try_get("exact_checkout_oid")?;
        if reservation.request_id != request_id
            || &reservation.repository_identity != resolved
            || !(1..=claim.generation).contains(&reservation.generation)
            || !matches!(reservation.status.as_str(), "reserved" | "present")
            || reservation
                .ownership_token
                .as_deref()
                .is_none_or(|token| token.trim().is_empty())
            || pin.is_none()
            || destinations[index].is_some()
            || !seen.insert(reservation.resource_identity.clone())
        {
            return Err(invalid("inconsistent Project managed root reservation"));
        }
        absolute_path(&reservation.resource_identity)?;
        destinations[index] = Some(reservation.resource_identity);
    }
    Ok(destinations)
}

fn build_plan(
    request_id: &str,
    capture: &AcceptedProjectWorkspace,
    reserved: &[Option<String>],
    proposed: ProposedProjectWorkspacePaths,
) -> DbResult<ProjectWorkspacePlan> {
    let composed = capture.roots.len() > 1;
    if proposed.roots.len() != capture.roots.len()
        || proposed.composed_workspace_path.is_some() != composed
    {
        return Err(invalid(
            "proposal does not cover the accepted Project layout",
        ));
    }
    let mut owned_workspace_path = proposed.composed_workspace_path;
    let mut roots = Vec::with_capacity(capture.roots.len());
    for (index, ((intent, reserved), paths)) in capture
        .roots
        .iter()
        .zip(reserved)
        .zip(proposed.roots)
        .enumerate()
    {
        let ordinal = i64::try_from(index).map_err(|_| invalid("too many Project roots"))?;
        if paths.ordinal != ordinal || paths.exposure_path.is_some() != composed {
            return Err(invalid("invalid Project proposal ordinal or exposure"));
        }
        let managed_checkout_path = if matches!(intent, ProjectRootIntent::ManagedGit { .. }) {
            Some(
                reserved
                    .clone()
                    .or(paths.managed_checkout_path)
                    .ok_or_else(|| invalid("missing managed checkout destination"))?,
            )
        } else {
            if paths.managed_checkout_path.is_some() {
                return Err(invalid(
                    "shared Project root cannot have a checkout destination",
                ));
            }
            None
        };
        let exposure_path = paths.exposure_path.unwrap_or_else(|| {
            managed_checkout_path
                .as_deref()
                .unwrap_or_else(|| root_source(intent).0)
                .to_owned()
        });
        if !composed {
            owned_workspace_path.clone_from(&managed_checkout_path);
        }
        roots.push(PlannedProjectRoot {
            ordinal,
            intent: intent.clone(),
            exposure_path,
            managed_checkout_path,
        });
    }
    Ok(ProjectWorkspacePlan {
        request_id: request_id.into(),
        project_id: capture.project_id.clone(),
        owned_workspace_path,
        roots,
    })
}

fn validate_capture(capture: &AcceptedProjectWorkspace) -> DbResult<()> {
    for (index, intent) in capture.roots.iter().enumerate() {
        let (source, identity) = root_source(intent);
        let source = absolute_path(source)?;
        if [&identity.device, &identity.file, &identity.birth]
            .iter()
            .any(|value| value.trim().is_empty())
            || capture.roots[..index].iter().any(|prior| {
                let (prior, prior_identity) = root_source(prior);
                // Device and file identify aliases even if birth evidence disagrees.
                (prior_identity.device == identity.device && prior_identity.file == identity.file)
                    || overlaps(source, Path::new(prior))
            })
        {
            return Err(invalid(
                "invalid or duplicate captured Project root identity",
            ));
        }
    }
    Ok(())
}

fn validate_plan<'a>(
    plan: &'a ProjectWorkspacePlan,
    request_id: &str,
    capture: &AcceptedProjectWorkspace,
    reserved: &[Option<String>],
) -> DbResult<HashSet<&'a str>> {
    if plan.request_id != request_id
        || plan.project_id != capture.project_id
        || plan.roots.len() != capture.roots.len()
    {
        return Err(invalid(
            "stored Project plan does not match accepted capture",
        ));
    }
    let composed = plan.roots.len() > 1;
    let workspace = plan
        .owned_workspace_path
        .as_deref()
        .map(absolute_path)
        .transpose()?;
    let mut owned_paths = HashSet::new();
    let mut exposures = HashSet::new();
    let mut checkouts: Vec<&Path> = Vec::new();
    if composed {
        let workspace_path = plan
            .owned_workspace_path
            .as_deref()
            .ok_or_else(|| invalid("missing composed workspace destination"))?;
        validate_owned_path(Path::new(workspace_path), capture)?;
        owned_paths.insert(workspace_path);
    }
    for (index, ((root, intent), reserved)) in plan
        .roots
        .iter()
        .zip(&capture.roots)
        .zip(reserved)
        .enumerate()
    {
        if usize::try_from(root.ordinal).ok() != Some(index)
            || &root.intent != intent
            || root.managed_checkout_path.is_some()
                != matches!(intent, ProjectRootIntent::ManagedGit { .. })
            || reserved
                .as_ref()
                .is_some_and(|path| root.managed_checkout_path.as_ref() != Some(path))
        {
            return Err(invalid(
                "Project plan root does not match capture or reservation",
            ));
        }
        let exposure = absolute_path(&root.exposure_path)?;
        let checkout = root
            .managed_checkout_path
            .as_deref()
            .map(absolute_path)
            .transpose()?;
        if composed {
            if exposure.parent() != workspace || !exposures.insert(exposure) {
                return Err(invalid(
                    "Project exposure is not a unique direct child of its workspace",
                ));
            }
            owned_paths.insert(root.exposure_path.as_str());
        } else if workspace != checkout
            || exposure != checkout.unwrap_or_else(|| Path::new(root_source(intent).0))
        {
            return Err(invalid(
                "single-root Project layout disagrees with its root role",
            ));
        }
        if let (Some(path), Some(checkout)) = (&root.managed_checkout_path, checkout) {
            validate_owned_path(checkout, capture)?;
            if checkouts.iter().any(|prior| overlaps(prior, checkout))
                || composed && checkout == exposure
                || composed && workspace.is_some_and(|workspace| overlaps(workspace, checkout))
            {
                return Err(invalid("overlapping Project checkout destinations"));
            }
            checkouts.push(checkout);
            owned_paths.insert(path.as_str());
        }
    }
    Ok(owned_paths)
}

fn root_source(
    intent: &ProjectRootIntent,
) -> (&str, &crate::project_root_capture::DirectoryIdentity) {
    match intent {
        ProjectRootIntent::ManagedGit {
            resolved, identity, ..
        }
        | ProjectRootIntent::SharedGit {
            resolved, identity, ..
        }
        | ProjectRootIntent::SharedDirectory {
            resolved, identity, ..
        } => (resolved, identity),
    }
}

fn validate_owned_path(path: &Path, capture: &AcceptedProjectWorkspace) -> DbResult<()> {
    if path.parent().is_none()
        || capture.roots.iter().any(|intent| {
            let source = Path::new(root_source(intent).0);
            // Existing Git worktree paths may sit beneath a managed source checkout. Never
            // cover a source itself or allocate owned destinations inside shared roots.
            source.starts_with(path)
                || (!matches!(intent, ProjectRootIntent::ManagedGit { .. })
                    && path.starts_with(source))
        })
    {
        return Err(invalid("Project destination overlaps a captured source"));
    }
    Ok(())
}

fn absolute_path(value: &str) -> DbResult<&Path> {
    let path = Path::new(value);
    if !path.is_absolute()
        || value.contains('\0')
        || path
            .components()
            .any(|part| matches!(part, Component::ParentDir | Component::CurDir))
        || path.components().collect::<PathBuf>().as_os_str() != path.as_os_str()
    {
        return Err(invalid("Project paths must be normalized absolute paths"));
    }
    Ok(path)
}

fn overlaps(a: &Path, b: &Path) -> bool {
    a.starts_with(b) || b.starts_with(a)
}

pub(super) fn invalid(message: &str) -> DbError {
    DbError::ProductCreationIntentInvalid(message.into())
}

pub(super) fn serialization(error: &serde_json::Error) -> DbError {
    DbError::Serialization(format!("Project workspace plan: {error}"))
}
