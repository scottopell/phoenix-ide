use super::*;
use std::path::PathBuf;

struct Root {
    kind: String,
    path: PathBuf,
    configured: PathBuf,
    checkout: Option<crate::project_root_observation::CheckoutIdentity>,
    directory: Option<String>,
}

fn unambiguous_checkout(root: &Root, roots: &[Root]) -> bool {
    let Some(name) = root.path.file_name() else {
        return false;
    };
    roots
        .iter()
        .filter(|other| other.path.file_name() == Some(name))
        .count()
        == 1
}

impl Database {
    async fn supplied_roots(&self, request: &str) -> DbResult<Vec<Root>> {
        type Row = (
            String,
            String,
            String,
            Option<String>,
            Option<String>,
            Option<String>,
            Option<String>,
        );
        let rows: Vec<Row> = sqlx::query_as("SELECT kind,resolved_path,location,checkout_identity,git_dir_identity,common_dir_identity,directory_identity FROM product_creation_project_roots WHERE request_id=?1 ORDER BY ordinal")
            .bind(request).fetch_all(&self.pool).await?;
        let mut roots = Vec::new();
        for (kind, path, configured, checkout, git_dir, common_dir, directory) in rows {
            let checkout = match (checkout, git_dir, common_dir) {
                (Some(checkout), Some(git_dir), Some(common_dir)) => {
                    Some(crate::project_root_observation::CheckoutIdentity {
                        checkout,
                        git_dir,
                        common_dir,
                    })
                }
                (None, None, None) => None,
                _ => {
                    return Err(DbError::Serialization(
                        "incomplete supplied checkout identity".into(),
                    ))
                }
            };
            roots.push(Root {
                kind,
                path: PathBuf::from(path),
                configured: PathBuf::from(configured),
                checkout,
                directory,
            });
        }
        if !matches!(roots.as_slice(), [a] if a.kind == "git_checkout")
            && !matches!(roots.as_slice(), [a,b,c] if a.kind == "git_checkout" && b.kind == "git_checkout" && c.kind == "directory")
        {
            return Err(DbError::Serialization(
                "invalid supplied Project shape".into(),
            ));
        }
        for root in &roots {
            let resolved_id = crate::project_root_observation::directory_identity(&root.path)
                .map_err(DbError::Serialization)?;
            if crate::project_root_observation::directory_identity(&root.configured)
                .map_err(DbError::Serialization)?
                != resolved_id
            {
                return Err(DbError::Serialization(
                    "configured supplied root was replaced".into(),
                ));
            }
            match (root.kind.as_str(), &root.checkout, &root.directory) {
                ("git_checkout", Some(id), None) => {
                    crate::project_root_observation::verify_checkout_identity(&root.path, id)
                        .map_err(DbError::Serialization)?;
                }
                ("directory", None, Some(id))
                    if crate::project_root_observation::directory_identity(&root.path)
                        .map_err(DbError::Serialization)?
                        == *id => {}
                _ => {
                    return Err(DbError::Serialization(
                        "supplied Project root identity changed".into(),
                    ))
                }
            }
        }
        Ok(roots)
    }

    pub(super) async fn supplied_browser_roots(
        &self,
        request: &str,
    ) -> DbResult<Vec<ProjectBrowserRoot>> {
        self.verify_published_direct_project_workspace(request)
            .await?;
        self.supplied_roots(request)
            .await?
            .into_iter()
            .enumerate()
            .map(|(ordinal, root)| {
                let shared = root.kind == "directory";
                let identity = if shared {
                    root.directory
                } else {
                    root.checkout.map(|id| id.checkout)
                }
                .ok_or_else(|| DbError::Serialization("unidentified supplied root".into()))?;
                let ordinal = i64::try_from(ordinal)
                    .map_err(|_| DbError::Serialization("invalid root ordinal".into()))?;
                Ok(ProjectBrowserRoot::new(
                    ordinal,
                    &root.configured,
                    root.path,
                    identity,
                    shared,
                ))
            })
            .collect()
    }

    pub async fn supplied_project_tool_roots(
        &self,
        request: &str,
    ) -> DbResult<Vec<(i64, String, String)>> {
        self.verify_supplied_for_lifecycle(request, None, 2).await?;
        let roots = self.supplied_roots(request).await?;
        roots
            .iter()
            .enumerate()
            .filter(|(_, root)| unambiguous_checkout(root, &roots))
            .filter_map(|(ordinal, root)| {
                root.checkout.as_ref().map(|identity| {
                    let path = root
                        .path
                        .to_str()
                        .ok_or_else(|| DbError::Serialization("non UTF-8 root".into()))?
                        .to_owned();
                    let ordinal = i64::try_from(ordinal)
                        .map_err(|_| DbError::Serialization("invalid root ordinal".into()))?;
                    Ok((ordinal, path, identity.checkout.clone()))
                })
            })
            .collect()
    }

    pub async fn supplied_project_effect_custody(
        &self,
        request: &str,
    ) -> DbResult<(String, String)> {
        self.verify_supplied_for_lifecycle(request, None, 2).await?;
        let (destination, directory, custody, custody_identity): (String, Option<String>, Option<String>, Option<String>) = sqlx::query_as("SELECT destination,directory_identity,custody_destination,custody_identity FROM project_supplied_preparations WHERE request_id=?1")
            .bind(request).fetch_one(&self.pool).await?;
        match (directory, custody, custody_identity) {
            (Some(identity), None, None) => Ok((destination, identity)),
            (None, Some(path), Some(identity)) => Ok((path, identity)),
            _ => Err(DbError::Serialization(
                "supplied effect custody is incomplete".into(),
            )),
        }
    }

    async fn supplied_claim_live(
        &self,
        request: &str,
        claim: &ProductCreationClaim,
        mode: i64,
    ) -> DbResult<bool> {
        Ok(sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM product_creation_jobs j WHERE j.request_id=?1 AND j.claim_generation=?2 AND j.claim_worker_id=?3 AND j.claim_token=?4 AND j.claim_lease_until_unix_micros>?5 AND ((?6=0 AND j.status='claimed' AND j.provisioning_stage='validate_intent') OR (?6=1 AND j.status='delivery_pending' AND j.provisioning_stage='bootstrap_initial_turn')))")
            .bind(request).bind(claim.generation).bind(&claim.worker_id).bind(&claim.token).bind(self.product_creation_fence_now()).bind(mode).fetch_one(&self.pool).await?)
    }

    #[allow(clippy::too_many_lines)]
    pub(super) async fn verify_supplied_for_lifecycle(
        &self,
        request: &str,
        claim: Option<&ProductCreationClaim>,
        mode: i64,
    ) -> DbResult<String> {
        if mode != 2
            && !self
                .supplied_claim_live(
                    request,
                    claim.ok_or_else(|| DbError::Serialization("missing claim".into()))?,
                    mode,
                )
                .await?
        {
            return Err(DbError::Serialization("supplied Project claim lost".into()));
        }
        let (destination, parent, directory, custody, custody_identity): (String, Option<String>, Option<String>, Option<String>, Option<String>) = sqlx::query_as(
            "SELECT p.destination,p.parent_identity,p.directory_identity,p.custody_destination,p.custody_identity FROM project_supplied_preparations p              JOIN product_creation_jobs j ON j.request_id=p.request_id              WHERE p.request_id=?1 AND (               ?2=0 OR (?2=1 AND EXISTS (SELECT 1 FROM valid_project_workspace_bindings b WHERE b.request_id=j.request_id)) OR                (?2=2 AND j.status='published' AND EXISTS (SELECT 1 FROM valid_project_workspace_bindings b                  JOIN conversations c ON c.work_scope_id=b.work_scope_id AND c.id=j.published_conversation_id AND c.archived=0                  WHERE b.request_id=j.request_id)))"
        ).bind(request).bind(mode).fetch_one(&self.pool).await?;
        let roots = self.supplied_roots(request).await?;
        if roots.len() == 1 {
            if parent.is_some()
                || directory.is_some()
                || roots[0].path != std::path::Path::new(&destination)
            {
                return Err(DbError::Serialization(
                    "direct checkout binding changed".into(),
                ));
            }
            let authority = self.external_composition_parent.as_ref().ok_or_else(|| {
                DbError::Serialization("external custody authority unavailable".into())
            })?;
            let custody = PathBuf::from(
                custody
                    .ok_or_else(|| DbError::Serialization("missing custody destination".into()))?,
            );
            if custody.parent() != Some(authority.path.as_path()) {
                return Err(DbError::Serialization("custody parent changed".into()));
            }
            let parent_fd = open_authorized_parent(
                &authority.path,
                roots[0]
                    .path
                    .to_str()
                    .ok_or_else(|| DbError::Serialization("non UTF-8 root".into()))?,
                &roots[0]
                    .checkout
                    .as_ref()
                    .ok_or_else(|| DbError::Serialization("missing checkout identity".into()))?
                    .checkout,
                &[],
                ParentKind::External,
                Some(authority),
            )?;
            let fd = open_directory_nofollow(&custody)?;
            require_private_fd(&fd)?;
            if fd_identity(&fd)?
                != custody_identity.ok_or_else(|| {
                    DbError::Serialization("uncertain custody; preserve directory".into())
                })?
                || fd_identity(&parent_fd)?
                    != fd_identity(&open_authorized_parent(
                        &authority.path,
                        roots[0]
                            .path
                            .to_str()
                            .ok_or_else(|| DbError::Serialization("non UTF-8 root".into()))?,
                        &roots[0]
                            .checkout
                            .as_ref()
                            .ok_or_else(|| {
                                DbError::Serialization("missing checkout identity".into())
                            })?
                            .checkout,
                        &[],
                        ParentKind::External,
                        Some(authority),
                    )?)?
            {
                return Err(DbError::Serialization("custody identity changed".into()));
            }
        } else {
            let authority = self.external_composition_parent.as_ref().ok_or_else(|| {
                DbError::Serialization("external parent authority unavailable".into())
            })?;
            if PathBuf::from(&destination).parent() != Some(authority.path.as_path()) {
                return Err(DbError::Serialization(
                    "supplied workspace parent changed".into(),
                ));
            }
            let parent =
                parent.ok_or_else(|| DbError::Serialization("missing parent identity".into()))?;
            let directory = directory.ok_or_else(|| {
                DbError::Serialization("uncertain supplied composition; preserve workspace".into())
            })?;
            let links: Vec<String> = sqlx::query_scalar("SELECT link_identity FROM project_supplied_links WHERE request_id=?1 ORDER BY ordinal").bind(request).fetch_all(&self.pool).await?;
            let links: [String; 3] = links
                .try_into()
                .map_err(|_| DbError::Serialization("incomplete supplied links".into()))?;
            let targets: [PathBuf; 3] = std::array::from_fn(|i| roots[i].path.clone());
            let identities = [
                roots[0]
                    .checkout
                    .as_ref()
                    .ok_or_else(|| DbError::Serialization("missing checkout identity".into()))?
                    .checkout
                    .clone(),
                roots[1]
                    .checkout
                    .as_ref()
                    .ok_or_else(|| DbError::Serialization("missing checkout identity".into()))?
                    .checkout
                    .clone(),
                roots[2]
                    .directory
                    .as_ref()
                    .ok_or_else(|| DbError::Serialization("missing directory identity".into()))?
                    .clone(),
            ];
            verify_workspace_paths_named(
                std::path::Path::new(&destination),
                &parent,
                &identities[0],
                roots[0]
                    .path
                    .to_str()
                    .ok_or_else(|| DbError::Serialization("non UTF-8 root".into()))?,
                ParentKind::External,
                Some(authority),
                &directory,
                &targets,
                &identities,
                &links,
                ["0-direct", "1-direct", "2-shared"],
            )?;
        }
        if mode == 2 {
            let valid: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM valid_project_workspace_bindings b JOIN product_creation_jobs j ON j.request_id=b.request_id JOIN conversations c ON c.id=j.published_conversation_id AND c.work_scope_id=b.work_scope_id AND c.archived=0 WHERE j.request_id=?1 AND j.status='published' AND b.destination=?2)").bind(request).bind(&destination).fetch_one(&self.pool).await?;
            if !valid {
                return Err(DbError::Serialization(
                    "published supplied binding changed".into(),
                ));
            }
        } else if !self
            .supplied_claim_live(request, claim.unwrap(), mode)
            .await?
        {
            return Err(DbError::Serialization("supplied Project claim lost".into()));
        }
        Ok(destination)
    }

    #[allow(clippy::too_many_lines)]
    pub async fn prepare_or_read_supplied_project_workspace(
        &self,
        claimed: &ClaimedProductCreationJob,
    ) -> DbResult<String> {
        let request = &claimed.job.request_id;
        let claim = &claimed.claim;
        let existing: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM project_supplied_preparations WHERE request_id=?1)",
        )
        .bind(request)
        .fetch_one(&self.pool)
        .await?;
        if existing {
            return self
                .verify_supplied_for_lifecycle(request, Some(claim), 0)
                .await;
        }
        if !self.supplied_claim_live(request, claim, 0).await? {
            return Err(DbError::Serialization("supplied Project claim lost".into()));
        }
        let roots = self.supplied_roots(request).await?;
        let authority = self.external_composition_parent.as_ref();
        let custody_destination = if roots.len() == 1 {
            let parent = authority.ok_or_else(|| {
                DbError::Serialization("external custody authority unavailable".into())
            })?;
            let product = uuid::Uuid::parse_str(claimed.job.product_conversation_id.as_str())
                .map_err(|_| DbError::Serialization("invalid product identity".into()))?;
            Some(parent.path.join(format!("{product}-custody")))
        } else {
            None
        };
        let destination = if roots.len() == 1 {
            roots[0].path.clone()
        } else {
            let parent = authority.ok_or_else(|| {
                DbError::Serialization("external parent authority unavailable".into())
            })?;
            let product = uuid::Uuid::parse_str(claimed.job.product_conversation_id.as_str())
                .map_err(|_| DbError::Serialization("invalid product identity".into()))?;
            parent.path.join(product.to_string())
        };
        let destination = destination
            .to_str()
            .ok_or_else(|| DbError::Serialization("non UTF-8 workspace".into()))?;
        let parent_id = if roots.len() == 1 {
            None
        } else {
            let targets: Vec<PathBuf> = roots.iter().map(|root| root.path.clone()).collect();
            Some(fd_identity(&open_authorized_parent(
                &authority
                    .ok_or_else(|| {
                        DbError::Serialization("missing supplied parent authority".into())
                    })?
                    .path,
                roots[0]
                    .path
                    .to_str()
                    .ok_or_else(|| DbError::Serialization("non UTF-8 root".into()))?,
                &roots[0]
                    .checkout
                    .as_ref()
                    .ok_or_else(|| DbError::Serialization("missing checkout identity".into()))?
                    .checkout,
                &targets,
                ParentKind::External,
                authority,
            )?)?)
        };
        let parent = parent_id.as_deref();
        let inserted = sqlx::query("INSERT INTO project_supplied_preparations(request_id,destination,parent_identity,generation,worker_id,claim_token,custody_destination) SELECT j.request_id,?5,?6,?2,?3,?4,?8 FROM product_creation_jobs j JOIN product_creation_projects p ON p.request_id=j.request_id AND p.git_policy='direct' JOIN managed_project_members m ON m.request_id=j.request_id WHERE j.request_id=?1 AND j.status='claimed' AND j.provisioning_stage='validate_intent' AND j.claim_generation=?2 AND j.claim_worker_id=?3 AND j.claim_token=?4 AND j.claim_lease_until_unix_micros>?7 AND j.staging_path IS NULL AND NOT EXISTS (SELECT 1 FROM product_creation_resource_reservations r WHERE r.request_id=j.request_id OR (r.resource_identity=?5 AND r.status<>'released')) AND NOT EXISTS (SELECT 1 FROM product_creation_project_effect_admissions a WHERE a.request_id=j.request_id OR a.resource_identity=?5)")
            .bind(request).bind(claim.generation).bind(&claim.worker_id).bind(&claim.token).bind(destination).bind(parent).bind(self.product_creation_fence_now()).bind(custody_destination.as_ref().and_then(|path| path.to_str())).execute(&self.pool).await?.rows_affected();
        if inserted != 1 {
            return Err(DbError::Serialization(
                "supplied preparation admission lost".into(),
            ));
        }
        if roots.len() == 1 {
            if !self.supplied_claim_live(request, claim, 0).await? {
                return Err(DbError::Serialization("supplied claim lost".into()));
            }
            let authority = authority.ok_or_else(|| {
                DbError::Serialization("missing supplied parent authority".into())
            })?;
            let source = roots[0]
                .path
                .to_str()
                .ok_or_else(|| DbError::Serialization("non UTF-8 root".into()))?;
            let source_identity = &roots[0]
                .checkout
                .as_ref()
                .ok_or_else(|| DbError::Serialization("missing checkout identity".into()))?
                .checkout;
            let parent = open_authorized_parent(
                &authority.path,
                source,
                source_identity,
                &[],
                ParentKind::External,
                Some(authority),
            )?;
            let parent_identity = fd_identity(&parent)?;
            let (identity, _): (String, [String; 0]) = compose_workspace_links(
                custody_destination
                    .as_ref()
                    .ok_or_else(|| DbError::Serialization("missing custody destination".into()))?,
                &[],
                &[],
                &parent_identity,
                source,
                source_identity,
                ParentKind::External,
                Some(authority),
                [],
            )?;
            self.supplied_roots(request).await?;
            let changed = sqlx::query("UPDATE project_supplied_preparations SET custody_identity=?5 WHERE request_id=?1 AND generation=?2 AND worker_id=?3 AND claim_token=?4 AND custody_identity IS NULL AND EXISTS (SELECT 1 FROM product_creation_jobs j WHERE j.request_id=?1 AND j.status='claimed' AND j.claim_generation=?2 AND j.claim_worker_id=?3 AND j.claim_token=?4 AND j.claim_lease_until_unix_micros>?6)")
                .bind(request).bind(claim.generation).bind(&claim.worker_id).bind(&claim.token).bind(identity).bind(self.product_creation_fence_now()).execute(&self.pool).await?.rows_affected();
            if changed != 1 {
                return Err(DbError::Serialization(
                    "supplied claim lost; preserve custody".into(),
                ));
            }
        }
        if roots.len() == 3 {
            if !self.supplied_claim_live(request, claim, 0).await? {
                return Err(DbError::Serialization(
                    "supplied claim lost; preserve workspace".into(),
                ));
            }
            let targets: [PathBuf; 3] = std::array::from_fn(|i| roots[i].path.clone());
            let identities = [
                roots[0]
                    .checkout
                    .as_ref()
                    .ok_or_else(|| DbError::Serialization("missing checkout identity".into()))?
                    .checkout
                    .clone(),
                roots[1]
                    .checkout
                    .as_ref()
                    .ok_or_else(|| DbError::Serialization("missing checkout identity".into()))?
                    .checkout
                    .clone(),
                roots[2]
                    .directory
                    .as_ref()
                    .ok_or_else(|| DbError::Serialization("missing directory identity".into()))?
                    .clone(),
            ];
            let (directory, links) = compose_workspace_links(
                std::path::Path::new(destination),
                &targets,
                &identities,
                parent.ok_or_else(|| DbError::Serialization("missing parent identity".into()))?,
                roots[0]
                    .path
                    .to_str()
                    .ok_or_else(|| DbError::Serialization("non UTF-8 root".into()))?,
                &identities[0],
                ParentKind::External,
                authority,
                ["0-direct", "1-direct", "2-shared"],
            )?;
            self.supplied_roots(request).await?;
            let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
            let changed = sqlx::query("UPDATE project_supplied_preparations SET directory_identity=?5 WHERE request_id=?1 AND generation=?2 AND worker_id=?3 AND claim_token=?4 AND directory_identity IS NULL AND EXISTS (SELECT 1 FROM product_creation_jobs j WHERE j.request_id=?1 AND j.status='claimed' AND j.claim_generation=?2 AND j.claim_worker_id=?3 AND j.claim_token=?4 AND j.claim_lease_until_unix_micros>?6)")
                .bind(request).bind(claim.generation).bind(&claim.worker_id).bind(&claim.token).bind(&directory).bind(self.product_creation_fence_now()).execute(&mut *tx).await?.rows_affected();
            if changed != 1 {
                return Err(DbError::Serialization(
                    "supplied claim lost; preserve workspace".into(),
                ));
            }
            for (ordinal, link) in links.iter().enumerate() {
                sqlx::query("INSERT INTO project_supplied_links(request_id,ordinal,link_identity) VALUES (?1,?2,?3)").bind(request).bind(i64::try_from(ordinal).map_err(|_| DbError::Serialization("invalid link ordinal".into()))?).bind(link).execute(&mut *tx).await?;
            }
            tx.commit().await?;
        }
        self.verify_supplied_for_lifecycle(request, Some(claim), 0)
            .await
    }
}

#[cfg(test)]
mod supplied_name_tests {
    use super::*;

    fn root(path: &str) -> Root {
        Root {
            kind: String::new(),
            path: path.into(),
            configured: path.into(),
            checkout: None,
            directory: None,
        }
    }

    #[test]
    fn supplied_checkout_names_refuse_collisions_with_any_root() {
        let roots = vec![root("/a/repo"), root("/b/repo"), root("/c/shared")];
        assert!(!unambiguous_checkout(&roots[0], &roots));
        assert!(!unambiguous_checkout(&roots[1], &roots));
        assert!(unambiguous_checkout(&roots[2], &roots));
        let shared_collision = vec![root("/a/repo"), root("/b/other"), root("/c/repo")];
        assert!(!unambiguous_checkout(
            &shared_collision[0],
            &shared_collision
        ));
        assert!(unambiguous_checkout(
            &shared_collision[1],
            &shared_collision
        ));
    }
}
