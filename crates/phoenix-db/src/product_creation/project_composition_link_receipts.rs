use super::project_workspace_plan::{invalid, serialization};
use super::*;
use sha2::Digest as _;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectCompositionLinkObjectIdentity {
    pub device: String,
    pub file: String,
    pub birth: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectCompositionLinkReceipt {
    pub ordinal: i64,
    /// Entry name relative to the private stage, not a filesystem path handle.
    pub entry_path: String,
    pub target_path: String,
    /// Identity observed with no-follow metadata for the link object itself.
    pub link_identity: ProjectCompositionLinkObjectIdentity,
}

pub struct ProjectCompositionLinkPermit {
    token: String,
    request_id: String,
    ordinal: i64,
    entry_path: String,
    target_path: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectCompositionLinkReceiptBatch {
    receipts: Vec<ProjectCompositionLinkReceipt>,
    complete: bool,
}

impl ProjectCompositionLinkReceiptBatch {
    #[must_use]
    pub fn receipts(&self) -> &[ProjectCompositionLinkReceipt] {
        &self.receipts
    }

    #[must_use]
    pub fn is_complete(&self) -> bool {
        self.complete
    }

    pub fn into_complete(self) -> DbResult<Vec<ProjectCompositionLinkReceipt>> {
        if !self.complete {
            return Err(invalid("Project composition has incomplete link receipts"));
        }
        Ok(self.receipts)
    }
}

impl Database {
    /// Atomically consume one exact pre-I/O permit and persist its observed link receipt.
    #[allow(
        clippy::too_many_lines,
        reason = "Receipt recording validates and commits one atomic persistence protocol"
    )]
    pub async fn record_project_composition_link_receipt(
        &self,
        request_id: &str,
        authority: &ProjectCompositionAuthority,
        stage_identity: &crate::project_root_capture::DirectoryIdentity,
        permit: ProjectCompositionLinkPermit,
        receipt: &ProjectCompositionLinkReceipt,
    ) -> DbResult<()> {
        validate_receipt(receipt)?;
        if request_id != authority.request_id
            || permit.request_id != request_id
            || permit.ordinal != receipt.ordinal
            || permit.entry_path != receipt.entry_path
            || permit.target_path != receipt.target_path
        {
            return Err(invalid(
                "Project composition receipt does not match its link permit",
            ));
        }
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let capture = Self::accepted_project_workspace_on(&mut tx, request_id)
            .await?
            .ok_or_else(|| invalid("request has no accepted Project workspace"))?;
        let plan = Self::project_workspace_plan_on(&mut tx, request_id, &capture)
            .await?
            .ok_or_else(|| invalid("request has no persisted Project plan"))?;
        let ordinal = receipt_root_index(receipt.ordinal)?;
        let planned_root = plan
            .roots
            .get(ordinal)
            .ok_or_else(|| invalid("Project composition receipt ordinal is outside the plan"))?;
        let expected_target = planned_root
            .managed_checkout_path
            .as_deref()
            .unwrap_or_else(|| match &planned_root.intent {
                ProjectRootIntent::ManagedGit { resolved, .. }
                | ProjectRootIntent::SharedGit { resolved, .. }
                | ProjectRootIntent::SharedDirectory { resolved, .. } => resolved,
            });
        validate_receipt_for_plan(&plan, planned_root, receipt, expected_target)?;
        let encoded = serde_json::to_vec(&plan).map_err(|error| serialization(&error))?;
        let fingerprint = sha256_hex(&encoded);
        if plan.owned_workspace_path.as_deref() != Some(authority.workspace_path.as_str())
            || fingerprint != authority.plan_fingerprint
        {
            return Err(invalid(
                "Project composition receipt plan authority changed",
            ));
        }
        let authority_matches: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM project_workspace_composition_authorities a
             JOIN project_workspace_composition_stage_claims s USING (request_id)
             WHERE a.request_id = ?1 AND a.product_conversation_id = ?2
               AND a.workspace_path = ?3 AND a.plan_fingerprint = ?4
               AND a.ownership_token = ?5 AND a.parent_device = ?6
               AND a.parent_file = ?7 AND a.parent_birth = ?8
               AND s.stage_device = ?9 AND s.stage_file = ?10 AND s.stage_birth = ?11
               AND s.cleanup_intent = 0 AND s.cleanup_completed = 0
               AND s.install_authorized = 0)",
        )
        .bind(request_id)
        .bind(authority.product_conversation_id.as_str())
        .bind(&authority.workspace_path)
        .bind(&authority.plan_fingerprint)
        .bind(&authority.ownership_token)
        .bind(&authority.parent_identity.device)
        .bind(&authority.parent_identity.file)
        .bind(&authority.parent_identity.birth)
        .bind(&stage_identity.device)
        .bind(&stage_identity.file)
        .bind(&stage_identity.birth)
        .fetch_one(&mut *tx)
        .await?;
        if !authority_matches {
            return Err(invalid(
                "Project composition receipt stage authority changed",
            ));
        }
        let auth = sqlx::query(
            "SELECT prefix_count, prefix_fingerprint FROM project_workspace_composition_link_authorizations
             WHERE request_id = ?1 AND authorization_token = ?2 AND ordinal = ?3
               AND plan_fingerprint = ?4 AND stage_device = ?5 AND stage_file = ?6 AND stage_birth = ?7
               AND entry_path = ?8 AND target_path = ?9 AND consumed = 0",
        )
        .bind(request_id)
        .bind(&permit.token)
        .bind(receipt.ordinal)
        .bind(&fingerprint)
        .bind(&stage_identity.device)
        .bind(&stage_identity.file)
        .bind(&stage_identity.birth)
        .bind(&receipt.entry_path)
        .bind(&receipt.target_path)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or_else(|| invalid("Project composition link permit is absent, consumed, or changed"))?;
        let prefix_count: i64 = auth.try_get("prefix_count")?;
        let prefix_fingerprint: String = auth.try_get("prefix_fingerprint")?;
        let rows = sqlx::query(
            "SELECT ordinal, entry_path, target_path, link_device, link_file, link_birth,
                    plan_fingerprint, stage_device, stage_file, stage_birth
             FROM project_workspace_composition_link_receipts WHERE request_id = ?1 ORDER BY ordinal",
        )
        .bind(request_id)
        .fetch_all(&mut *tx)
        .await?;
        if usize::try_from(prefix_count).ok() != Some(rows.len())
            || receipt_prefix_fingerprint_from_rows(&rows)? != prefix_fingerprint
        {
            return Err(invalid(
                "Project composition link authorization prefix changed",
            ));
        }
        let next_ordinal = i64::try_from(rows.len())
            .map_err(|_| invalid("Project composition receipt ordinal exceeds storage range"))?;
        validate_next_receipt_ordinal(receipt.ordinal, next_ordinal)?;
        sqlx::query(
            "INSERT INTO project_workspace_composition_link_receipts
             (request_id, ordinal, plan_fingerprint, stage_device, stage_file, stage_birth,
              entry_path, target_path, link_device, link_file, link_birth, authorization_token)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
        )
        .bind(request_id)
        .bind(receipt.ordinal)
        .bind(&fingerprint)
        .bind(&stage_identity.device)
        .bind(&stage_identity.file)
        .bind(&stage_identity.birth)
        .bind(&receipt.entry_path)
        .bind(&receipt.target_path)
        .bind(&receipt.link_identity.device)
        .bind(&receipt.link_identity.file)
        .bind(&receipt.link_identity.birth)
        .bind(&permit.token)
        .execute(&mut *tx)
        .await?;
        let consumed = sqlx::query(
            "UPDATE project_workspace_composition_link_authorizations SET consumed = 1
             WHERE request_id = ?1 AND authorization_token = ?2 AND consumed = 0",
        )
        .bind(request_id)
        .bind(&permit.token)
        .execute(&mut *tx)
        .await?;
        if consumed.rows_affected() != 1 {
            return Err(invalid(
                "Project composition link permit was already consumed",
            ));
        }
        tx.commit().await?;
        Ok(())
    }

    /// Admit creation of the next link only while the exact stage remains pre-install.
    /// Unlike receipt reads, this rejects authorized or cleanup-marked stages.
    #[allow(
        clippy::too_many_arguments,
        reason = "The atomic admission check binds every distinct authority and path input"
    )]
    #[allow(
        clippy::too_many_lines,
        reason = "Admission keeps the pre-I/O transaction and its validation together"
    )]
    pub async fn admit_project_composition_link_creation(
        &self,
        request_id: &str,
        claim: &ProductCreationClaim,
        authority: &ProjectCompositionAuthority,
        stage_identity: &crate::project_root_capture::DirectoryIdentity,
        expected_receipts: &[ProjectCompositionLinkReceipt],
        ordinal: usize,
        entry_path: &str,
        target_path: &str,
    ) -> DbResult<ProjectCompositionLinkPermit> {
        if request_id != authority.request_id {
            return Err(invalid(
                "Project composition receipt request does not match authority",
            ));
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
        let encoded = serde_json::to_vec(&plan).map_err(|error| serialization(&error))?;
        let fingerprint = sha256_hex(&encoded);
        if plan.owned_workspace_path.as_deref() != Some(authority.workspace_path.as_str())
            || fingerprint != authority.plan_fingerprint
        {
            return Err(invalid(
                "Project composition receipt plan authority changed",
            ));
        }
        let authority_matches: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM project_workspace_composition_authorities a
             JOIN project_workspace_composition_stage_claims s USING (request_id)
             WHERE a.request_id = ?1 AND a.product_conversation_id = ?2
               AND a.workspace_path = ?3 AND a.plan_fingerprint = ?4
               AND a.ownership_token = ?5 AND a.parent_device = ?6
               AND a.parent_file = ?7 AND a.parent_birth = ?8
               AND s.stage_device = ?9 AND s.stage_file = ?10 AND s.stage_birth = ?11
               AND s.cleanup_intent = 0 AND s.cleanup_completed = 0
               AND s.install_authorized = 0)",
        )
        .bind(request_id)
        .bind(authority.product_conversation_id.as_str())
        .bind(&authority.workspace_path)
        .bind(&authority.plan_fingerprint)
        .bind(&authority.ownership_token)
        .bind(&authority.parent_identity.device)
        .bind(&authority.parent_identity.file)
        .bind(&authority.parent_identity.birth)
        .bind(&stage_identity.device)
        .bind(&stage_identity.file)
        .bind(&stage_identity.birth)
        .fetch_one(&mut *tx)
        .await?;
        if !authority_matches {
            return Err(invalid(
                "Project composition link admission stage authority changed or is no longer pre-install",
            ));
        }
        if ordinal != expected_receipts.len() || ordinal >= plan.roots.len() {
            return Err(invalid(
                "Project composition link admission ordinal changed",
            ));
        }
        let rows = sqlx::query(
            "SELECT ordinal, plan_fingerprint, stage_device, stage_file, stage_birth,
                    entry_path, target_path, link_device, link_file, link_birth
             FROM project_workspace_composition_link_receipts
             WHERE request_id = ?1 ORDER BY ordinal",
        )
        .bind(request_id)
        .fetch_all(&mut *tx)
        .await?;
        if rows.len() != expected_receipts.len() {
            return Err(invalid("Project composition link receipt prefix changed"));
        }
        for (index, (row, expected)) in rows.iter().zip(expected_receipts).enumerate() {
            let stored = ProjectCompositionLinkReceipt {
                ordinal: row.try_get("ordinal")?,
                entry_path: row.try_get("entry_path")?,
                target_path: row.try_get("target_path")?,
                link_identity: ProjectCompositionLinkObjectIdentity {
                    device: row.try_get("link_device")?,
                    file: row.try_get("link_file")?,
                    birth: row.try_get("link_birth")?,
                },
            };
            let expected_ordinal = i64::try_from(index).map_err(|_| {
                invalid("Project composition receipt ordinal exceeds storage range")
            })?;
            if stored != *expected
                || stored.ordinal != expected_ordinal
                || row.try_get::<String, _>("plan_fingerprint")? != fingerprint
                || row.try_get::<String, _>("stage_device")? != stage_identity.device
                || row.try_get::<String, _>("stage_file")? != stage_identity.file
                || row.try_get::<String, _>("stage_birth")? != stage_identity.birth
            {
                return Err(invalid("Project composition link receipt prefix changed"));
            }
            let root = &plan.roots[index];
            let target =
                root.managed_checkout_path
                    .as_deref()
                    .unwrap_or_else(|| match &root.intent {
                        ProjectRootIntent::ManagedGit { resolved, .. }
                        | ProjectRootIntent::SharedGit { resolved, .. }
                        | ProjectRootIntent::SharedDirectory { resolved, .. } => resolved,
                    });
            validate_receipt_for_plan(&plan, root, &stored, target)?;
        }
        let root = &plan.roots[ordinal];
        let planned_target =
            root.managed_checkout_path
                .as_deref()
                .unwrap_or_else(|| match &root.intent {
                    ProjectRootIntent::ManagedGit { resolved, .. }
                    | ProjectRootIntent::SharedGit { resolved, .. }
                    | ProjectRootIntent::SharedDirectory { resolved, .. } => resolved,
                });
        let planned_entry = expected_entry_path(&plan, root)?;
        if entry_path != planned_entry || target_path != planned_target {
            return Err(invalid(
                "Project composition link permit does not match planned exposure",
            ));
        }
        let prefix_count = i64::try_from(expected_receipts.len())
            .map_err(|_| invalid("Project composition receipt prefix exceeds storage range"))?;
        let prefix_fingerprint = receipt_prefix_fingerprint(expected_receipts);
        let ordinal_i64 =
            i64::try_from(ordinal).map_err(|_| invalid("link ordinal exceeds storage range"))?;
        let existing = sqlx::query(
            "SELECT 1 FROM project_workspace_composition_link_authorizations
             WHERE request_id = ?1 AND ordinal = ?2",
        )
        .bind(request_id)
        .bind(ordinal_i64)
        .fetch_optional(&mut *tx)
        .await?;
        let token = if existing.is_some() {
            return Err(invalid(
                "Project composition link authorization already exists; admission cannot be retried",
            ));
        } else {
            let token = uuid::Uuid::new_v4().hyphenated().to_string();
            sqlx::query(
                "INSERT INTO project_workspace_composition_link_authorizations
                 (request_id, authorization_token, ordinal, plan_fingerprint,
                  stage_device, stage_file, stage_birth, entry_path, target_path,
                  prefix_count, prefix_fingerprint)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
            )
            .bind(request_id)
            .bind(&token)
            .bind(ordinal_i64)
            .bind(&fingerprint)
            .bind(&stage_identity.device)
            .bind(&stage_identity.file)
            .bind(&stage_identity.birth)
            .bind(entry_path)
            .bind(target_path)
            .bind(prefix_count)
            .bind(&prefix_fingerprint)
            .execute(&mut *tx)
            .await?;
            token
        };
        self.require_project_creation_claim_on(&mut tx, request_id, claim)
            .await?;
        tx.commit().await?;
        Ok(ProjectCompositionLinkPermit {
            token,
            request_id: request_id.to_owned(),
            ordinal: ordinal_i64,
            entry_path: entry_path.to_owned(),
            target_path: target_path.to_owned(),
        })
    }

    /// Read the persisted receipt prefix for the exact plan and stage.
    /// An incomplete prefix is useful for replaying only the entries not yet receipted.
    #[allow(
        clippy::too_many_lines,
        reason = "Receipt reads verify plan, stage, and receipt prefix in one transaction"
    )]
    pub async fn project_composition_link_receipts(
        &self,
        request_id: &str,
        claim: &ProductCreationClaim,
        authority: &ProjectCompositionAuthority,
        stage_identity: &crate::project_root_capture::DirectoryIdentity,
    ) -> DbResult<ProjectCompositionLinkReceiptBatch> {
        if request_id != authority.request_id {
            return Err(invalid(
                "Project composition receipt request does not match authority",
            ));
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
        let encoded = serde_json::to_vec(&plan).map_err(|error| serialization(&error))?;
        let fingerprint = sha256_hex(&encoded);
        if plan.owned_workspace_path.as_deref() != Some(authority.workspace_path.as_str())
            || fingerprint != authority.plan_fingerprint
        {
            return Err(invalid(
                "Project composition receipt plan authority changed",
            ));
        }
        let authority_matches: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM project_workspace_composition_authorities a
             JOIN project_workspace_composition_stage_claims s USING (request_id)
             WHERE a.request_id = ?1 AND a.product_conversation_id = ?2
               AND a.workspace_path = ?3 AND a.plan_fingerprint = ?4
               AND a.ownership_token = ?5 AND a.parent_device = ?6
               AND a.parent_file = ?7 AND a.parent_birth = ?8
               AND s.stage_device = ?9 AND s.stage_file = ?10 AND s.stage_birth = ?11)",
        )
        .bind(request_id)
        .bind(authority.product_conversation_id.as_str())
        .bind(&authority.workspace_path)
        .bind(&authority.plan_fingerprint)
        .bind(&authority.ownership_token)
        .bind(&authority.parent_identity.device)
        .bind(&authority.parent_identity.file)
        .bind(&authority.parent_identity.birth)
        .bind(&stage_identity.device)
        .bind(&stage_identity.file)
        .bind(&stage_identity.birth)
        .fetch_one(&mut *tx)
        .await?;
        if !authority_matches {
            return Err(invalid(
                "Project composition receipt stage authority changed",
            ));
        }
        let rows = sqlx::query(
            "SELECT r.ordinal, r.plan_fingerprint, r.stage_device, r.stage_file, r.stage_birth,
                    r.entry_path, r.target_path, r.link_device, r.link_file, r.link_birth
             FROM project_workspace_composition_link_receipts r
             WHERE r.request_id = ?1
             ORDER BY r.ordinal",
        )
        .bind(request_id)
        .fetch_all(&mut *tx)
        .await?;
        if rows.len() > plan.roots.len() {
            return Err(invalid(
                "Project composition has more link receipts than planned roots",
            ));
        }
        let mut receipts = Vec::with_capacity(rows.len());
        for (ordinal, row) in rows.into_iter().enumerate() {
            let stored_ordinal: i64 = row.try_get("ordinal")?;
            let expected_ordinal = i64::try_from(ordinal).map_err(|_| {
                invalid("Project composition receipt ordinal exceeds storage range")
            })?;
            if stored_ordinal != expected_ordinal {
                return Err(invalid(
                    "Project composition link receipt ordinals are incomplete",
                ));
            }
            if row.try_get::<String, _>("plan_fingerprint")? != fingerprint
                || row.try_get::<String, _>("stage_device")? != stage_identity.device
                || row.try_get::<String, _>("stage_file")? != stage_identity.file
                || row.try_get::<String, _>("stage_birth")? != stage_identity.birth
            {
                return Err(invalid(
                    "persisted Project composition receipt has stale stage or plan authority",
                ));
            }
            let receipt = ProjectCompositionLinkReceipt {
                ordinal: stored_ordinal,
                entry_path: row.try_get("entry_path")?,
                target_path: row.try_get("target_path")?,
                link_identity: ProjectCompositionLinkObjectIdentity {
                    device: row.try_get("link_device")?,
                    file: row.try_get("link_file")?,
                    birth: row.try_get("link_birth")?,
                },
            };
            validate_receipt(&receipt)?;
            let root = &plan.roots[ordinal];
            let expected_target =
                root.managed_checkout_path
                    .as_deref()
                    .unwrap_or_else(|| match &root.intent {
                        ProjectRootIntent::ManagedGit { resolved, .. }
                        | ProjectRootIntent::SharedGit { resolved, .. }
                        | ProjectRootIntent::SharedDirectory { resolved, .. } => resolved,
                    });
            validate_receipt_for_plan(&plan, root, &receipt, expected_target)?;
            receipts.push(receipt);
        }
        self.require_project_creation_claim_on(&mut tx, request_id, claim)
            .await?;
        let complete = receipts.len() == plan.roots.len();
        tx.commit().await?;
        Ok(ProjectCompositionLinkReceiptBatch { receipts, complete })
    }
}

pub(super) async fn require_complete_receipts_on(
    tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
    plan: &ProjectWorkspacePlan,
    fingerprint: &str,
    stage_identity: &crate::project_root_capture::DirectoryIdentity,
    request_id: &str,
) -> DbResult<()> {
    let rows = sqlx::query(
        "SELECT ordinal, plan_fingerprint, stage_device, stage_file, stage_birth,
                entry_path, target_path, link_device, link_file, link_birth
         FROM project_workspace_composition_link_receipts
         WHERE request_id = ?1 ORDER BY ordinal",
    )
    .bind(request_id)
    .fetch_all(&mut **tx)
    .await?;
    if rows.len() != plan.roots.len() {
        return Err(invalid("Project composition has incomplete link receipts"));
    }
    for (ordinal, row) in rows.into_iter().enumerate() {
        let root = &plan.roots[ordinal];
        let expected_ordinal = i64::try_from(ordinal)
            .map_err(|_| invalid("Project composition receipt ordinal exceeds storage range"))?;
        let receipt = ProjectCompositionLinkReceipt {
            ordinal: row.try_get("ordinal")?,
            entry_path: row.try_get("entry_path")?,
            target_path: row.try_get("target_path")?,
            link_identity: ProjectCompositionLinkObjectIdentity {
                device: row.try_get("link_device")?,
                file: row.try_get("link_file")?,
                birth: row.try_get("link_birth")?,
            },
        };
        if receipt.ordinal != expected_ordinal
            || row.try_get::<String, _>("plan_fingerprint")? != fingerprint
            || row.try_get::<String, _>("stage_device")? != stage_identity.device
            || row.try_get::<String, _>("stage_file")? != stage_identity.file
            || row.try_get::<String, _>("stage_birth")? != stage_identity.birth
        {
            return Err(invalid(
                "persisted Project composition receipt has stale authority",
            ));
        }
        validate_receipt(&receipt)?;
        let expected_target = root
            .managed_checkout_path
            .as_deref()
            .unwrap_or_else(|| match &root.intent {
                ProjectRootIntent::ManagedGit { resolved, .. }
                | ProjectRootIntent::SharedGit { resolved, .. }
                | ProjectRootIntent::SharedDirectory { resolved, .. } => resolved,
            });
        validate_receipt_for_plan(plan, root, &receipt, expected_target)?;
    }
    Ok(())
}

fn receipt_root_index(ordinal: i64) -> DbResult<usize> {
    usize::try_from(ordinal)
        .map_err(|_| invalid("Project composition receipt ordinal is outside the plan"))
}

fn validate_next_receipt_ordinal(ordinal: i64, next_ordinal: i64) -> DbResult<()> {
    if ordinal == next_ordinal {
        Ok(())
    } else {
        Err(invalid(
            "Project composition link receipts must be inserted as a contiguous prefix",
        ))
    }
}

fn validate_receipt_for_plan(
    plan: &ProjectWorkspacePlan,
    root: &PlannedProjectRoot,
    receipt: &ProjectCompositionLinkReceipt,
    expected_target: &str,
) -> DbResult<()> {
    if receipt.target_path != expected_target
        || receipt.entry_path != expected_entry_path(plan, root)?
    {
        return Err(invalid(
            "Project composition receipt does not match its planned exposure",
        ));
    }
    Ok(())
}

fn expected_entry_path(plan: &ProjectWorkspacePlan, root: &PlannedProjectRoot) -> DbResult<String> {
    let workspace = plan
        .owned_workspace_path
        .as_deref()
        .ok_or_else(|| invalid("Project composition plan has no owned workspace"))?;
    let exposure = std::path::Path::new(&root.exposure_path);
    let relative = exposure
        .strip_prefix(workspace)
        .map_err(|_| invalid("Project exposure is outside its owned workspace"))?;
    let mut components = relative.components();
    let Some(std::path::Component::Normal(entry)) = components.next() else {
        return Err(invalid(
            "Project exposure does not have a safe stage-relative entry",
        ));
    };
    if components.next().is_some() {
        return Err(invalid("Project exposure is not a direct workspace child"));
    }
    let entry = entry
        .to_str()
        .ok_or_else(|| invalid("Project exposure entry is not valid UTF-8"))?;
    if entry.is_empty()
        || entry == "."
        || entry == ".."
        || entry.contains('/')
        || entry.contains('\\')
    {
        return Err(invalid(
            "Project exposure entry is not a safe stage-relative name",
        ));
    }
    Ok(entry.to_owned())
}

fn validate_receipt(receipt: &ProjectCompositionLinkReceipt) -> DbResult<()> {
    let mut components = std::path::Path::new(&receipt.entry_path).components();
    let safe_entry = matches!(components.next(), Some(std::path::Component::Normal(_)))
        && components.next().is_none()
        && !receipt.entry_path.contains('\\');
    if !safe_entry
        || receipt.target_path.trim().is_empty()
        || receipt.link_identity.device.trim().is_empty()
        || receipt.link_identity.file.trim().is_empty()
        || receipt.link_identity.birth.trim().is_empty()
    {
        return Err(invalid(
            "Project composition link receipt evidence is incomplete",
        ));
    }
    Ok(())
}

fn receipt_prefix_fingerprint(receipts: &[ProjectCompositionLinkReceipt]) -> String {
    let mut hash = sha2::Sha256::new();
    for receipt in receipts {
        for value in [
            receipt.ordinal.to_string(),
            receipt.entry_path.clone(),
            receipt.target_path.clone(),
            receipt.link_identity.device.clone(),
            receipt.link_identity.file.clone(),
            receipt.link_identity.birth.clone(),
        ] {
            hash.update((value.len() as u64).to_be_bytes());
            hash.update(value.as_bytes());
        }
    }
    hash.finalize()
        .iter()
        .fold(String::with_capacity(64), |mut output, byte| {
            use std::fmt::Write;
            let _ = write!(output, "{byte:02x}");
            output
        })
}

fn receipt_prefix_fingerprint_from_rows(rows: &[sqlx::sqlite::SqliteRow]) -> DbResult<String> {
    let receipts = rows
        .iter()
        .map(|row| {
            Ok(ProjectCompositionLinkReceipt {
                ordinal: row.try_get("ordinal")?,
                entry_path: row.try_get("entry_path")?,
                target_path: row.try_get("target_path")?,
                link_identity: ProjectCompositionLinkObjectIdentity {
                    device: row.try_get("link_device")?,
                    file: row.try_get("link_file")?,
                    birth: row.try_get("link_birth")?,
                },
            })
        })
        .collect::<DbResult<Vec<_>>>()?;
    Ok(receipt_prefix_fingerprint(&receipts))
}

fn sha256_hex(bytes: &[u8]) -> String {
    sha2::Sha256::digest(bytes)
        .iter()
        .fold(String::with_capacity(64), |mut output, byte| {
            use std::fmt::Write as _;
            let _ = write!(output, "{byte:02x}");
            output
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn planned_root(exposure_path: &str) -> PlannedProjectRoot {
        let identity = crate::project_root_capture::DirectoryIdentity {
            device: "1".into(),
            file: "2".into(),
            birth: "3".into(),
        };
        PlannedProjectRoot {
            ordinal: 0,
            intent: ProjectRootIntent::SharedDirectory {
                configured: "/source/root-a".into(),
                resolved: "/source/root-a".into(),
                identity,
            },
            exposure_path: exposure_path.into(),
            managed_checkout_path: None,
        }
    }

    #[allow(
        clippy::too_many_lines,
        reason = "The shared fixture establishes a complete accepted composition state"
    )]
    async fn composition_fixture(
        db: &Database,
        request: &str,
    ) -> (
        ProductCreationClaim,
        ProjectWorkspacePlan,
        ProjectCompositionAuthority,
        crate::project_root_capture::DirectoryIdentity,
    ) {
        use crate::ProjectRootKind::Directory;

        let roots = vec![
            crate::ProjectBlueprintRoot {
                kind: Directory,
                location: "/root-0".into(),
            },
            crate::ProjectBlueprintRoot {
                kind: Directory,
                location: "/root-1".into(),
            },
        ];
        let capture = ProjectCreationCapture {
            project_id: request.to_owned(),
            roots: roots
                .iter()
                .map(|root| ProjectCreationRootCapture {
                    kind: root.kind,
                    configured_location: root.location.clone(),
                    resolved_path: format!("/resolved{}", root.location),
                    identity: crate::project_root_capture::DirectoryIdentity {
                        device: "root-device".into(),
                        file: format!("root-file-{}", root.location),
                        birth: "root-birth".into(),
                    },
                })
                .collect(),
        };
        db.put_project_blueprint(request, "composition receipt test", &roots)
            .await
            .unwrap();
        db.accept_project_product_creation(request, &capture, |_| {
            Ok(ProductCreationIntent {
                access_plan: None,
                origin: ProductCreationOrigin::UserApi,
                cwd: "/resolved/root-0".into(),
                objective: "composition receipt test".into(),
                model: Some("gpt-5".into()),
                effort: Some(ModelEffort::High),
                images: Vec::new(),
                llm_language: LlmLanguage::default(),
                workspace: ProductCreationWorkspace::ManagedWorktree,
            })
        })
        .await
        .unwrap();
        let now = phoenix_time::utc_now();
        db.test_set_product_creation_now(now);
        let claim = db
            .claim_product_creation(
                request,
                "composition-receipt-test-worker",
                "composition-receipt-test-token",
                now,
                chrono::Duration::minutes(2),
            )
            .await
            .unwrap()
            .unwrap()
            .claim;
        let plan = db
            .load_or_create_project_workspace_plan(request, &claim, |_, _| {
                Ok(ProposedProjectWorkspacePaths {
                    composed_workspace_path: Some("/workspace".into()),
                    roots: vec![
                        ProposedProjectRootPaths {
                            ordinal: 0,
                            exposure_path: Some("/workspace/root-0".into()),
                            managed_checkout_path: None,
                        },
                        ProposedProjectRootPaths {
                            ordinal: 1,
                            exposure_path: Some("/workspace/root-1".into()),
                            managed_checkout_path: None,
                        },
                    ],
                })
            })
            .await
            .unwrap();
        let job = db.get_product_creation_job(request).await.unwrap().unwrap();
        let parent_identity = crate::project_root_capture::DirectoryIdentity {
            device: "parent-device".into(),
            file: "parent-file".into(),
            birth: "parent-birth".into(),
        };
        let authority = db
            .establish_project_composition_authority(
                request,
                &job.product_conversation_id,
                &claim,
                &plan,
                "composition-receipt-owner",
                &parent_identity,
            )
            .await
            .unwrap();
        let stage = crate::project_root_capture::DirectoryIdentity {
            device: "stage-device".into(),
            file: "stage-file".into(),
            birth: "stage-birth".into(),
        };
        db.claim_project_composition_stage(request, &claim, &authority, &stage)
            .await
            .unwrap();
        (claim, plan, authority, stage)
    }

    fn test_receipt(ordinal: i64, target_path: &str) -> ProjectCompositionLinkReceipt {
        ProjectCompositionLinkReceipt {
            ordinal,
            entry_path: format!("root-{ordinal}"),
            target_path: target_path.into(),
            link_identity: ProjectCompositionLinkObjectIdentity {
                device: format!("link-device-{ordinal}"),
                file: format!("link-file-{ordinal}"),
                birth: format!("link-birth-{ordinal}"),
            },
        }
    }

    #[tokio::test]
    async fn admission_refuses_historical_authorized_incomplete_stage_without_mutation() {
        let db = Database::open_in_memory().await.unwrap();
        let request = "historical-authorized-incomplete-stage";
        let (claim, _plan, authority, stage) = composition_fixture(&db, request).await;

        // Historical fixture: the pre-migration database could contain an authorized stage
        // without complete link receipts. New API paths cannot create this state; seed only
        // the historical authorization flag and deliberately do not fabricate receipts.
        sqlx::query(
            "UPDATE project_workspace_composition_stage_claims
             SET install_authorized = 1 WHERE request_id = ?1",
        )
        .bind(request)
        .execute(db.pool())
        .await
        .unwrap();
        let before_flags: (i64, i64, i64) = sqlx::query_as(
            "SELECT install_authorized, cleanup_intent, cleanup_completed
             FROM project_workspace_composition_stage_claims WHERE request_id = ?1",
        )
        .bind(request)
        .fetch_one(db.pool())
        .await
        .unwrap();
        let before_receipts: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM project_workspace_composition_link_receipts WHERE request_id = ?1",
        )
        .bind(request)
        .fetch_one(db.pool())
        .await
        .unwrap();
        assert_eq!(before_flags, (1, 0, 0));
        assert_eq!(before_receipts, 0);

        assert!(db
            .admit_project_composition_link_creation(
                request,
                &claim,
                &authority,
                &stage,
                &[],
                0,
                "root-0",
                "/resolved/root-0",
            )
            .await
            .is_err());

        let after_flags: (i64, i64, i64) = sqlx::query_as(
            "SELECT install_authorized, cleanup_intent, cleanup_completed
             FROM project_workspace_composition_stage_claims WHERE request_id = ?1",
        )
        .bind(request)
        .fetch_one(db.pool())
        .await
        .unwrap();
        let after_receipts: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM project_workspace_composition_link_receipts WHERE request_id = ?1",
        )
        .bind(request)
        .fetch_one(db.pool())
        .await
        .unwrap();
        assert_eq!(after_flags, before_flags);
        assert_eq!(after_receipts, before_receipts);
    }

    #[tokio::test]
    async fn repeated_admission_fails_closed_without_reissuing_unconsumed_permit() {
        let db = Database::open_in_memory().await.unwrap();
        let request = "repeated-link-admission";
        let (claim, _plan, authority, stage) = composition_fixture(&db, request).await;
        let permit = db
            .admit_project_composition_link_creation(
                request,
                &claim,
                &authority,
                &stage,
                &[],
                0,
                "root-0",
                "/resolved/root-0",
            )
            .await
            .unwrap();
        let stored: (String, i64) = sqlx::query_as(
            "SELECT authorization_token, consumed
             FROM project_workspace_composition_link_authorizations
             WHERE request_id = ?1 AND ordinal = 0",
        )
        .bind(request)
        .fetch_one(db.pool())
        .await
        .unwrap();
        assert_eq!(stored.1, 0);

        assert!(db
            .admit_project_composition_link_creation(
                request,
                &claim,
                &authority,
                &stage,
                &[],
                0,
                "root-0",
                "/resolved/root-0",
            )
            .await
            .is_err());
        let after: (String, i64) = sqlx::query_as(
            "SELECT authorization_token, consumed
             FROM project_workspace_composition_link_authorizations
             WHERE request_id = ?1 AND ordinal = 0",
        )
        .bind(request)
        .fetch_one(db.pool())
        .await
        .unwrap();
        assert_eq!(after, stored);

        // The original in-memory permit remains usable once; admission did not issue its token again.
        db.record_project_composition_link_receipt(
            request,
            &authority,
            &stage,
            permit,
            &test_receipt(0, "/resolved/root-0"),
        )
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn complete_receipts_remain_readable_after_install_authorization() {
        let db = Database::open_in_memory().await.unwrap();
        let request = "authorized-complete-receipts-readable";
        let (claim, plan, authority, stage) = composition_fixture(&db, request).await;
        let receipts = vec![
            test_receipt(0, "/resolved/root-0"),
            test_receipt(1, "/resolved/root-1"),
        ];
        let mut prefix = Vec::new();
        for receipt in &receipts {
            let permit = db
                .admit_project_composition_link_creation(
                    request,
                    &claim,
                    &authority,
                    &stage,
                    &prefix,
                    usize::try_from(receipt.ordinal).expect("test receipt ordinal is nonnegative"),
                    &receipt.entry_path,
                    &receipt.target_path,
                )
                .await
                .unwrap();
            db.record_project_composition_link_receipt(
                request, &authority, &stage, permit, receipt,
            )
            .await
            .unwrap();
            prefix.push(receipt.clone());
        }
        db.authorize_project_composition_install(request, &claim, &authority, &stage)
            .await
            .unwrap();

        let batch = db
            .project_composition_link_receipts(request, &claim, &authority, &stage)
            .await
            .unwrap();
        assert!(batch.is_complete());
        assert_eq!(batch.receipts(), receipts);
        assert_eq!(plan.roots.len(), batch.receipts().len());
    }

    #[tokio::test]
    async fn install_receipt_gate_requires_exact_complete_stage_bound_receipts() {
        let pool = sqlx::sqlite::SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        sqlx::query(
            "CREATE TABLE project_workspace_composition_link_receipts (
                request_id TEXT NOT NULL, ordinal INTEGER NOT NULL, plan_fingerprint TEXT NOT NULL,
                stage_device TEXT NOT NULL, stage_file TEXT NOT NULL, stage_birth TEXT NOT NULL,
                entry_path TEXT NOT NULL, target_path TEXT NOT NULL,
                link_device TEXT NOT NULL, link_file TEXT NOT NULL, link_birth TEXT NOT NULL)",
        )
        .execute(&pool)
        .await
        .unwrap();
        let plan = ProjectWorkspacePlan {
            request_id: "request".into(),
            project_id: "project".into(),
            owned_workspace_path: Some("/workspace/project".into()),
            roots: vec![planned_root("/workspace/project/root-a")],
        };
        let stage = crate::project_root_capture::DirectoryIdentity {
            device: "stage-device".into(),
            file: "stage-file".into(),
            birth: "stage-birth".into(),
        };
        let mut tx = pool.begin().await.unwrap();
        assert!(
            require_complete_receipts_on(&mut tx, &plan, "fingerprint", &stage, "request")
                .await
                .is_err()
        );
        tx.rollback().await.unwrap();

        sqlx::query(
            "INSERT INTO project_workspace_composition_link_receipts VALUES
             ('request', 0, 'fingerprint', 'stage-device', 'stage-file', 'stage-birth',
              'root-a', '/source/root-a', 'link-device', 'link-file', 'link-birth')",
        )
        .execute(&pool)
        .await
        .unwrap();
        let mut tx = pool.begin().await.unwrap();
        require_complete_receipts_on(&mut tx, &plan, "fingerprint", &stage, "request")
            .await
            .unwrap();
        tx.rollback().await.unwrap();

        sqlx::query(
            "UPDATE project_workspace_composition_link_receipts SET target_path = '/wrong'",
        )
        .execute(&pool)
        .await
        .unwrap();
        let mut tx = pool.begin().await.unwrap();
        assert!(
            require_complete_receipts_on(&mut tx, &plan, "fingerprint", &stage, "request")
                .await
                .is_err()
        );
    }

    #[test]
    fn receipt_ordinals_use_checked_conversions_and_only_append_the_next_prefix_item() {
        assert!(receipt_root_index(-1).is_err());
        assert_eq!(receipt_root_index(0).unwrap(), 0);
        assert!(validate_next_receipt_ordinal(1, 0).is_err());
        assert!(validate_next_receipt_ordinal(0, 1).is_err());
        assert!(validate_next_receipt_ordinal(1, 1).is_ok());
    }

    #[test]
    fn receipt_entry_is_the_safe_relative_name_of_its_persisted_exposure() {
        let plan = ProjectWorkspacePlan {
            request_id: "request".into(),
            project_id: "project".into(),
            owned_workspace_path: Some("/workspace/project".into()),
            roots: Vec::new(),
        };
        let root = planned_root("/workspace/project/root-a");
        assert_eq!(expected_entry_path(&plan, &root).unwrap(), "root-a");
        assert!(expected_entry_path(&plan, &planned_root("/elsewhere/root-a")).is_err());
        assert!(
            expected_entry_path(&plan, &planned_root("/workspace/project/sub/root-a")).is_err()
        );
    }

    #[test]
    fn receipt_must_bind_exact_entry_and_target_from_the_persisted_plan() {
        let plan = ProjectWorkspacePlan {
            request_id: "request".into(),
            project_id: "project".into(),
            owned_workspace_path: Some("/workspace/project".into()),
            roots: Vec::new(),
        };
        let root = planned_root("/workspace/project/root-a");
        let receipt = ProjectCompositionLinkReceipt {
            ordinal: 0,
            entry_path: "root-b".into(),
            target_path: "/source/root-a".into(),
            link_identity: ProjectCompositionLinkObjectIdentity {
                device: "1".into(),
                file: "2".into(),
                birth: "3".into(),
            },
        };
        assert!(validate_receipt_for_plan(&plan, &root, &receipt, "/source/root-a").is_err());
        let correct = ProjectCompositionLinkReceipt {
            entry_path: "root-a".into(),
            ..receipt
        };
        assert!(validate_receipt_for_plan(&plan, &root, &correct, "/source/root-a").is_ok());
        assert!(validate_receipt_for_plan(&plan, &root, &correct, "/source/other").is_err());
    }

    #[test]
    fn partial_receipt_batch_cannot_be_used_as_complete_evidence() {
        let batch = ProjectCompositionLinkReceiptBatch {
            receipts: Vec::new(),
            complete: false,
        };
        assert!(batch.into_complete().is_err());
    }

    #[test]
    fn receipt_entry_rejects_paths_and_incomplete_no_follow_identity() {
        let receipt = ProjectCompositionLinkReceipt {
            ordinal: 0,
            entry_path: "../root-a".into(),
            target_path: "/workspace/root-a".into(),
            link_identity: ProjectCompositionLinkObjectIdentity {
                device: "1".into(),
                file: String::new(),
                birth: "1:0".into(),
            },
        };
        assert!(validate_receipt(&receipt).is_err());
    }
}
