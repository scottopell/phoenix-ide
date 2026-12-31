//! Storage for named Project blueprints, independent of legacy repository projects.
use crate::{Database, DbResult};
use sqlx::Row;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProjectRootKind {
    GitCheckout,
    Directory,
}

impl ProjectRootKind {
    const fn as_str(self) -> &'static str {
        match self {
            Self::GitCheckout => "git_checkout",
            Self::Directory => "directory",
        }
    }
    fn parse(value: &str) -> Result<Self, sqlx::Error> {
        match value {
            "git_checkout" => Ok(Self::GitCheckout),
            "directory" => Ok(Self::Directory),
            _ => Err(sqlx::Error::Decode("invalid Project root kind".into())),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectBlueprintRoot {
    pub kind: ProjectRootKind,
    pub location: String,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectBlueprint {
    pub id: String,
    pub name: String,
    pub roots: Vec<ProjectBlueprintRoot>,
}

impl Database {
    /// Inserts a new Project and its ordered roots atomically; an existing identity is never replaced.
    ///
    /// # Errors
    /// Returns an error for invalid data, duplicate identity, or a persistence failure.
    pub async fn insert_project_blueprint(
        &self,
        id: &str,
        name: &str,
        roots: &[ProjectBlueprintRoot],
    ) -> DbResult<()> {
        if roots.is_empty() {
            return Err(sqlx::Error::Protocol("Project requires at least one root".into()).into());
        }
        let invalid = |value: &str| value.trim().is_empty() || value.contains('\0');
        if invalid(id) || invalid(name) || roots.iter().any(|root| invalid(&root.location)) {
            return Err(sqlx::Error::Protocol(
                "invalid Project identity, name, or root location".into(),
            )
            .into());
        }
        let mut tx = self.pool.begin().await?;
        sqlx::query("INSERT INTO named_projects (id, name, created_at_us) VALUES (?1, ?2, ?3)")
            .bind(id)
            .bind(name)
            .bind(phoenix_time::utc_now().timestamp_micros())
            .execute(&mut *tx)
            .await?;
        for (ordinal, root) in roots.iter().enumerate() {
            let ordinal = i64::try_from(ordinal)
                .map_err(|_| sqlx::Error::Protocol("too many Project roots".into()))?;
            sqlx::query("INSERT INTO named_project_roots (project_id, ordinal, kind, location) VALUES (?1, ?2, ?3, ?4)")
                .bind(id).bind(ordinal).bind(root.kind.as_str()).bind(&root.location).execute(&mut *tx).await?;
        }
        tx.commit().await?;
        Ok(())
    }

    /// Replaces ordered roots atomically, preserving the Project identity and name.
    ///
    /// # Errors
    /// Returns an error for invalid roots or a persistence failure. A missing identity returns false.
    pub async fn replace_project_blueprint_roots(
        &self,
        id: &str,
        roots: &[ProjectBlueprintRoot],
    ) -> DbResult<bool> {
        if roots.is_empty()
            || roots
                .iter()
                .any(|r| r.location.trim().is_empty() || r.location.contains('\0'))
        {
            return Err(sqlx::Error::Protocol("invalid Project roots".into()).into());
        }
        let mut tx = self.pool.begin().await?;
        let updated =
            sqlx::query("UPDATE named_projects SET name = name WHERE id = ?1 AND archived = 0")
                .bind(id)
                .execute(&mut *tx)
                .await?
                .rows_affected();
        if updated == 0 {
            return Ok(false);
        }
        sqlx::query("DELETE FROM named_project_roots WHERE project_id = ?1")
            .bind(id)
            .execute(&mut *tx)
            .await?;
        for (ordinal, root) in roots.iter().enumerate() {
            let ordinal = i64::try_from(ordinal)
                .map_err(|_| sqlx::Error::Protocol("too many Project roots".into()))?;
            sqlx::query("INSERT INTO named_project_roots (project_id, ordinal, kind, location) VALUES (?1, ?2, ?3, ?4)")
                .bind(id).bind(ordinal).bind(root.kind.as_str()).bind(&root.location).execute(&mut *tx).await?;
        }
        tx.commit().await?;
        Ok(true)
    }

    /// Replaces an active Project only if the complete recipe still matches the editor's snapshot.
    ///
    /// # Errors
    /// Returns an error on invalid input or persistence failure. A stale or archived recipe returns false.
    pub async fn compare_replace_project_blueprint(
        &self,
        expected: &ProjectBlueprint,
        replacement: &ProjectBlueprint,
    ) -> DbResult<bool> {
        let invalid = |value: &str| value.trim().is_empty() || value.contains('\0');
        if expected.id != replacement.id
            || invalid(&replacement.name)
            || replacement.roots.is_empty()
            || replacement.roots.iter().any(|r| invalid(&r.location))
        {
            return Err(sqlx::Error::Protocol("invalid Project replacement".into()).into());
        }
        let mut tx = self.pool.begin().await?;
        let updated = sqlx::query(
            "UPDATE named_projects SET name = name WHERE id = ?1 AND name = ?2 AND archived = 0",
        )
        .bind(&expected.id)
        .bind(&expected.name)
        .execute(&mut *tx)
        .await?
        .rows_affected();
        if updated == 0 {
            return Ok(false);
        }
        let rows = sqlx::query(
            "SELECT kind, location FROM named_project_roots WHERE project_id = ?1 ORDER BY ordinal",
        )
        .bind(&expected.id)
        .fetch_all(&mut *tx)
        .await?;
        let mut actual = Vec::with_capacity(rows.len());
        for row in rows {
            actual.push(ProjectBlueprintRoot {
                kind: ProjectRootKind::parse(row.try_get("kind")?)?,
                location: row.try_get("location")?,
            });
        }
        if actual != expected.roots {
            return Ok(false);
        }
        sqlx::query("UPDATE named_projects SET name = ?2 WHERE id = ?1")
            .bind(&expected.id)
            .bind(&replacement.name)
            .execute(&mut *tx)
            .await?;
        sqlx::query("DELETE FROM named_project_roots WHERE project_id = ?1")
            .bind(&expected.id)
            .execute(&mut *tx)
            .await?;
        for (ordinal, root) in replacement.roots.iter().enumerate() {
            let ordinal = i64::try_from(ordinal)
                .map_err(|_| sqlx::Error::Protocol("too many Project roots".into()))?;
            sqlx::query("INSERT INTO named_project_roots (project_id, ordinal, kind, location) VALUES (?1, ?2, ?3, ?4)")
                .bind(&expected.id).bind(ordinal).bind(root.kind.as_str()).bind(&root.location).execute(&mut *tx).await?;
        }
        tx.commit().await?;
        Ok(true)
    }

    /// Lists active Projects with their ordered roots from one database snapshot.
    ///
    /// # Errors
    /// Returns an error if persistence or row decoding fails.
    pub async fn list_project_blueprints(&self) -> DbResult<Vec<ProjectBlueprint>> {
        let rows = sqlx::query("SELECT p.id, p.name, r.kind, r.location FROM named_projects p JOIN named_project_roots r ON r.project_id = p.id WHERE p.archived = 0 ORDER BY p.id, r.ordinal")
            .fetch_all(&self.pool).await?;
        let mut projects: Vec<ProjectBlueprint> = Vec::new();
        for row in rows {
            let id: String = row.try_get("id")?;
            let root = ProjectBlueprintRoot {
                kind: ProjectRootKind::parse(row.try_get("kind")?)?,
                location: row.try_get("location")?,
            };
            match projects.last_mut() {
                Some(project) if project.id == id => project.roots.push(root),
                _ => projects.push(ProjectBlueprint {
                    id,
                    name: row.try_get("name")?,
                    roots: vec![root],
                }),
            }
        }
        Ok(projects)
    }

    /// Archives only the active Project whose name and ordered roots match the reviewed recipe.
    ///
    /// # Errors
    /// Returns an error on persistence failure.
    pub async fn compare_archive_project_blueprint(
        &self,
        expected: &ProjectBlueprint,
    ) -> DbResult<bool> {
        let mut tx = self.pool.begin().await?;
        let locked = sqlx::query(
            "UPDATE named_projects SET name = name WHERE id = ?1 AND name = ?2 AND archived = 0",
        )
        .bind(&expected.id)
        .bind(&expected.name)
        .execute(&mut *tx)
        .await?
        .rows_affected();
        if locked == 0 {
            return Ok(false);
        }
        let rows = sqlx::query(
            "SELECT kind, location FROM named_project_roots WHERE project_id = ?1 ORDER BY ordinal",
        )
        .bind(&expected.id)
        .fetch_all(&mut *tx)
        .await?;
        let mut actual = Vec::with_capacity(rows.len());
        for row in rows {
            actual.push(ProjectBlueprintRoot {
                kind: ProjectRootKind::parse(row.try_get("kind")?)?,
                location: row.try_get("location")?,
            });
        }
        if actual != expected.roots {
            return Ok(false);
        }
        sqlx::query("UPDATE named_projects SET archived = 1 WHERE id = ?1")
            .bind(&expected.id)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(true)
    }

    /// Archives an active Project without changing its roots.
    ///
    /// # Errors
    /// Returns an error on persistence failure; missing or archived identities return false.
    pub async fn archive_project_blueprint(&self, id: &str) -> DbResult<bool> {
        Ok(
            sqlx::query("UPDATE named_projects SET archived = 1 WHERE id = ?1 AND archived = 0")
                .bind(id)
                .execute(&self.pool)
                .await?
                .rows_affected()
                == 1,
        )
    }

    /// Reads a Project and its roots in insertion order from one database snapshot.
    ///
    /// # Errors
    /// Returns an error if persistence or row decoding fails.
    pub async fn get_project_blueprint(&self, id: &str) -> DbResult<Option<ProjectBlueprint>> {
        let mut tx = self.pool.begin().await?;
        let Some(row) =
            sqlx::query("SELECT id, name FROM named_projects WHERE id = ?1 AND archived = 0")
                .bind(id)
                .fetch_optional(&mut *tx)
                .await?
        else {
            return Ok(None);
        };
        let mut roots = Vec::new();
        for root in sqlx::query(
            "SELECT kind, location FROM named_project_roots WHERE project_id = ?1 ORDER BY ordinal",
        )
        .bind(id)
        .fetch_all(&mut *tx)
        .await?
        {
            roots.push(ProjectBlueprintRoot {
                kind: ProjectRootKind::parse(root.try_get("kind")?)?,
                location: root.try_get("location")?,
            });
        }
        let project = ProjectBlueprint {
            id: row.try_get("id")?,
            name: row.try_get("name")?,
            roots,
        };
        tx.commit().await?;
        Ok(Some(project))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn roots() -> Vec<ProjectBlueprintRoot> {
        vec![
            ProjectBlueprintRoot {
                kind: ProjectRootKind::GitCheckout,
                location: "/repo".into(),
            },
            ProjectBlueprintRoot {
                kind: ProjectRootKind::Directory,
                location: "/docs".into(),
            },
        ]
    }

    #[tokio::test]
    async fn insert_round_trip_preserves_identity_order_and_rejects_duplicates() {
        let db = Database::open_in_memory().await.unwrap();
        db.insert_project_blueprint("one", "One", &roots())
            .await
            .unwrap();
        let expected = ProjectBlueprint {
            id: "one".into(),
            name: "One".into(),
            roots: roots(),
        };
        assert_eq!(
            db.get_project_blueprint("one").await.unwrap(),
            Some(expected.clone())
        );
        assert!(db
            .insert_project_blueprint("one", "Changed", &roots()[..1])
            .await
            .is_err());
        assert_eq!(
            db.get_project_blueprint("one").await.unwrap(),
            Some(expected)
        );
        assert_eq!(db.get_project_blueprint("missing").await.unwrap(), None);
    }

    #[tokio::test]
    async fn compare_archive_refuses_same_name_changed_roots() {
        let db = Database::open_in_memory().await.unwrap();
        db.insert_project_blueprint("one", "One", &roots())
            .await
            .unwrap();
        let reviewed = db.get_project_blueprint("one").await.unwrap().unwrap();
        let mut changed = reviewed.clone();
        changed.roots[0].location = "/other".into();
        assert!(db
            .compare_replace_project_blueprint(&reviewed, &changed)
            .await
            .unwrap());
        assert!(!db
            .compare_archive_project_blueprint(&reviewed)
            .await
            .unwrap());
        assert_eq!(
            db.get_project_blueprint("one").await.unwrap(),
            Some(changed.clone())
        );
        assert!(db
            .compare_archive_project_blueprint(&changed)
            .await
            .unwrap());
        assert!(!db
            .compare_archive_project_blueprint(&changed)
            .await
            .unwrap());
    }

    #[tokio::test]
    async fn compare_replace_refuses_stale_and_archived_snapshots() {
        let db = Database::open_in_memory().await.unwrap();
        db.insert_project_blueprint("one", "One", &roots())
            .await
            .unwrap();
        let original = db.get_project_blueprint("one").await.unwrap().unwrap();
        let mut replacement = original.clone();
        replacement.name = "New name".into();
        replacement.roots.truncate(1);
        assert!(db
            .compare_replace_project_blueprint(&original, &replacement)
            .await
            .unwrap());
        assert!(!db
            .compare_replace_project_blueprint(&original, &original)
            .await
            .unwrap());
        assert_eq!(
            db.get_project_blueprint("one").await.unwrap(),
            Some(replacement.clone())
        );
        assert!(db.archive_project_blueprint("one").await.unwrap());
        assert!(!db
            .compare_replace_project_blueprint(&replacement, &original)
            .await
            .unwrap());
        assert_eq!(db.get_project_blueprint("one").await.unwrap(), None);
    }

    #[tokio::test]
    async fn replacement_is_atomic_and_missing_identity_is_refused() {
        let db = Database::open_in_memory().await.unwrap();
        db.insert_project_blueprint("one", "One", &roots())
            .await
            .unwrap();
        let before = db.get_project_blueprint("one").await.unwrap().unwrap();
        let mut replacement = roots();
        replacement[1].location = "/replacement".into();
        assert!(!db
            .replace_project_blueprint_roots("missing", &replacement)
            .await
            .unwrap());
        sqlx::query("CREATE TRIGGER reject_replacement BEFORE INSERT ON named_project_roots WHEN NEW.ordinal = 1 BEGIN SELECT RAISE(ABORT, 'injected failure'); END")
            .execute(db.pool()).await.unwrap();
        assert!(db
            .replace_project_blueprint_roots("one", &replacement)
            .await
            .is_err());
        assert_eq!(db.get_project_blueprint("one").await.unwrap(), Some(before));
        sqlx::query("DROP TRIGGER reject_replacement")
            .execute(db.pool())
            .await
            .unwrap();
        assert!(db
            .replace_project_blueprint_roots("one", &replacement)
            .await
            .unwrap());
        let after = db.get_project_blueprint("one").await.unwrap().unwrap();
        assert_eq!(after.id, "one");
        assert_eq!(after.name, "One");
        assert_eq!(after.roots, replacement);
    }

    #[tokio::test]
    async fn archive_preserves_roots_and_blocks_stale_edits() {
        let db = Database::open_in_memory().await.unwrap();
        db.insert_project_blueprint("one", "One", &roots())
            .await
            .unwrap();
        db.insert_project_blueprint("two", "Two", &roots())
            .await
            .unwrap();
        assert_eq!(db.list_project_blueprints().await.unwrap().len(), 2);
        assert!(db.archive_project_blueprint("one").await.unwrap());
        assert!(!db.archive_project_blueprint("one").await.unwrap());
        assert!(!db
            .replace_project_blueprint_roots("one", &roots())
            .await
            .unwrap());
        assert!(db.get_project_blueprint("one").await.unwrap().is_none());
        let active = db.list_project_blueprints().await.unwrap();
        assert_eq!(active.len(), 1);
        assert_eq!(active[0].id, "two");
        let archived: i64 =
            sqlx::query_scalar("SELECT archived FROM named_projects WHERE id = 'one'")
                .fetch_one(db.pool())
                .await
                .unwrap();
        let retained: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM named_project_roots WHERE project_id = 'one'")
                .fetch_one(db.pool())
                .await
                .unwrap();
        assert_eq!(archived, 1);
        assert_eq!(retained, 2);
    }

    #[tokio::test]
    async fn invalid_insert_rolls_back_all_rows() {
        let db = Database::open_in_memory().await.unwrap();
        sqlx::query("CREATE TRIGGER reject_second_root BEFORE INSERT ON named_project_roots WHEN NEW.ordinal = 1 BEGIN SELECT RAISE(ABORT, 'injected failure'); END")
            .execute(db.pool()).await.unwrap();
        assert!(db
            .insert_project_blueprint("rollback", "Rollback", &roots())
            .await
            .is_err());
        assert_eq!(db.get_project_blueprint("rollback").await.unwrap(), None);
        let rolled_back: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM named_project_roots WHERE project_id='rollback'",
        )
        .fetch_one(db.pool())
        .await
        .unwrap();
        assert_eq!(rolled_back, 0);
        sqlx::query("DROP TRIGGER reject_second_root")
            .execute(db.pool())
            .await
            .unwrap();
        let mut invalid = roots();
        invalid[1].location = " ".into();
        assert!(db
            .insert_project_blueprint("bad", "Bad", &invalid)
            .await
            .is_err());
        assert_eq!(db.get_project_blueprint("bad").await.unwrap(), None);
        let count: i64 =
            sqlx::query_scalar("SELECT count(*) FROM named_project_roots WHERE project_id='bad'")
                .fetch_one(db.pool())
                .await
                .unwrap();
        assert_eq!(count, 0);
        assert!(db
            .insert_project_blueprint("empty", "Empty", &[])
            .await
            .is_err());
        assert!(db
            .insert_project_blueprint(" ", "Invalid", &roots())
            .await
            .is_err());
        assert!(db
            .insert_project_blueprint("invalid", " ", &roots())
            .await
            .is_err());
        for value in ["\t\n", "\u{2003}", "bad\0value"] {
            assert!(db
                .insert_project_blueprint(value, "Valid", &roots())
                .await
                .is_err());
            assert!(db
                .insert_project_blueprint("valid", value, &roots())
                .await
                .is_err());
            let mut invalid_roots = roots();
            invalid_roots[1].location = value.into();
            assert!(db
                .insert_project_blueprint("valid", "Valid", &invalid_roots)
                .await
                .is_err());
        }
        let mut unnormalized = roots();
        unnormalized[1].location = "  /path with spaces  ".into();
        db.insert_project_blueprint("valid", "Valid", &unnormalized)
            .await
            .unwrap();
        assert_eq!(
            db.get_project_blueprint("valid")
                .await
                .unwrap()
                .unwrap()
                .roots,
            unnormalized
        );
    }

    #[tokio::test]
    async fn upgrade_from_209_preserves_legacy_project_and_reopens_new_blueprint() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("upgrade.db");
        let path = path.to_str().unwrap();
        let old = Database::open_prefix_for_test(path, 209).await.unwrap();
        sqlx::query("INSERT INTO projects (id, canonical_path, main_ref, created_at) VALUES ('legacy', '/legacy', 'main', '2025-01-01T00:00:00Z')")
            .execute(old.pool()).await.unwrap();
        old.pool().close().await;
        drop(old);
        let db = Database::open(path).await.unwrap();
        crate::run_pending_migrations(db.pool()).await.unwrap();
        let migration: String =
            sqlx::query_scalar("SELECT name FROM _migrations WHERE version = 210")
                .fetch_one(db.pool())
                .await
                .unwrap();
        assert_eq!(migration, "named_project_storage");
        let legacy: (String, String, String, String) = sqlx::query_as(
            "SELECT id, canonical_path, main_ref, created_at FROM projects WHERE id='legacy'",
        )
        .fetch_one(db.pool())
        .await
        .unwrap();
        assert_eq!(
            legacy,
            (
                "legacy".into(),
                "/legacy".into(),
                "main".into(),
                "2025-01-01T00:00:00Z".into()
            )
        );
        db.insert_project_blueprint("new", "New", &roots())
            .await
            .unwrap();
        db.pool().close().await;
        drop(db);
        let reopened = Database::open(path).await.unwrap();
        assert_eq!(
            crate::run_pending_migrations(reopened.pool())
                .await
                .unwrap(),
            0
        );
        assert_eq!(
            reopened
                .get_project_blueprint("new")
                .await
                .unwrap()
                .unwrap()
                .roots,
            roots()
        );
        let legacy_count: i64 = sqlx::query_scalar("SELECT count(*) FROM projects")
            .fetch_one(reopened.pool())
            .await
            .unwrap();
        assert_eq!(legacy_count, 1);
    }
}
