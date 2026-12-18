//! Normalized persistence for the internal named Project blueprint authority.

use sqlx::{Acquire, Row, Sqlite, Transaction};

use crate::{Database, DbResult};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProjectRootKind {
    GitCheckout,
    Directory,
}

impl ProjectRootKind {
    pub(crate) const fn as_str(self) -> &'static str {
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
    pub archived: bool,
    pub roots: Vec<ProjectBlueprintRoot>,
}

impl Database {
    /// Atomically creates or edits a blueprint. Existing legacy `projects` rows are untouched.
    ///
    /// # Errors
    /// Returns [`crate::DbError`] when persistence fails or the roots violate database constraints.
    pub async fn put_project_blueprint(
        &self,
        id: &str,
        name: &str,
        roots: &[ProjectBlueprintRoot],
    ) -> DbResult<()> {
        let mut tx = self.pool.begin().await?;
        put_project_blueprint_tx(&mut tx, id, name, roots).await?;
        tx.commit().await?;
        Ok(())
    }

    /// Replaces roots only for an existing active blueprint.
    ///
    /// # Errors
    /// Returns an error if persistence or root constraints fail.
    pub async fn replace_active_project_blueprint_roots(
        &self,
        id: &str,
        roots: &[ProjectBlueprintRoot],
    ) -> DbResult<bool> {
        if roots.is_empty() {
            return Err(sqlx::Error::Protocol(
                "Project blueprint requires at least one root".into(),
            )
            .into());
        }
        let mut tx = self.pool.begin().await?;
        let changed =
            sqlx::query("UPDATE named_projects SET updated_at = ?2 WHERE id = ?1 AND archived = 0")
                .bind(id)
                .bind(phoenix_time::utc_now().timestamp_micros())
                .execute(&mut *tx)
                .await?
                .rows_affected();
        if changed == 0 {
            tx.rollback().await?;
            return Ok(false);
        }
        sqlx::query("DELETE FROM named_project_roots WHERE project_id = ?1")
            .bind(id)
            .execute(&mut *tx)
            .await?;
        for (ordinal, root) in roots.iter().enumerate() {
            sqlx::query("INSERT INTO named_project_roots (project_id, ordinal, kind, location) VALUES (?1, ?2, ?3, ?4)")
                .bind(id).bind(i64::try_from(ordinal).map_err(|_| sqlx::Error::Protocol("too many Project roots".into()))?)
                .bind(root.kind.as_str()).bind(&root.location).execute(&mut *tx).await?;
        }
        tx.commit().await?;
        Ok(true)
    }

    /// Reads a named Project blueprint and its ordered roots.
    ///
    /// # Errors
    /// Returns [`crate::DbError`] when persistence or row decoding fails.
    pub async fn get_project_blueprint(&self, id: &str) -> DbResult<Option<ProjectBlueprint>> {
        let mut tx = self.pool.begin().await?;
        let result = read_project_blueprint_tx(&mut tx, id).await?;
        tx.commit().await?;
        Ok(result)
    }

    /// Archives an active named Project blueprint.
    ///
    /// # Errors
    /// Returns [`crate::DbError`] when persistence fails.
    pub async fn archive_project_blueprint(&self, id: &str) -> DbResult<bool> {
        let mut tx = self.pool.begin().await?;
        let changed = archive_project_blueprint_tx(&mut tx, id).await?;
        tx.commit().await?;
        Ok(changed)
    }
}

/// Transaction-scoped primitives let creation acceptance check and capture the blueprint
/// in the very same `SQLite` write transaction that accepts the member intent.
///
/// # Errors
/// Returns [`crate::DbError`] when persistence fails or the roots violate database constraints.
pub async fn put_project_blueprint_tx(
    tx: &mut Transaction<'_, Sqlite>,
    id: &str,
    name: &str,
    roots: &[ProjectBlueprintRoot],
) -> DbResult<()> {
    let mut savepoint = tx.begin().await?;
    match put_project_blueprint_savepoint(&mut savepoint, id, name, roots).await {
        Ok(()) => savepoint.commit().await.map_err(Into::into),
        Err(error) => {
            savepoint.rollback().await?;
            Err(error)
        }
    }
}

async fn put_project_blueprint_savepoint(
    tx: &mut Transaction<'_, Sqlite>,
    id: &str,
    name: &str,
    roots: &[ProjectBlueprintRoot],
) -> DbResult<()> {
    if roots.is_empty() {
        return Err(
            sqlx::Error::Protocol("Project blueprint requires at least one root".into()).into(),
        );
    }
    let now = phoenix_time::utc_now().timestamp_micros();
    sqlx::query(
        "INSERT INTO named_projects (id, name, archived, created_at, updated_at) VALUES (?1, ?2, 0, ?3, ?3) \
         ON CONFLICT(id) DO UPDATE SET name = excluded.name, updated_at = excluded.updated_at",
    )
    .bind(id).bind(name).bind(now).execute(&mut **tx).await?;
    sqlx::query("DELETE FROM named_project_roots WHERE project_id = ?1")
        .bind(id)
        .execute(&mut **tx)
        .await?;
    for (ordinal, root) in roots.iter().enumerate() {
        sqlx::query("INSERT INTO named_project_roots (project_id, ordinal, kind, location) VALUES (?1, ?2, ?3, ?4)")
            .bind(id).bind(i64::try_from(ordinal).map_err(|_| sqlx::Error::Protocol("too many Project roots".into()))?)
            .bind(root.kind.as_str()).bind(&root.location).execute(&mut **tx).await?;
    }
    Ok(())
}

/// Reads a blueprint and its ordered roots inside the caller's transaction.
///
/// # Errors
/// Returns [`crate::DbError`] when persistence or row decoding fails.
pub async fn read_project_blueprint_tx(
    tx: &mut Transaction<'_, Sqlite>,
    id: &str,
) -> DbResult<Option<ProjectBlueprint>> {
    let Some(row) = sqlx::query("SELECT id, name, archived FROM named_projects WHERE id = ?1")
        .bind(id)
        .fetch_optional(&mut **tx)
        .await?
    else {
        return Ok(None);
    };
    let mut roots = Vec::new();
    for row in sqlx::query(
        "SELECT kind, location FROM named_project_roots WHERE project_id = ?1 ORDER BY ordinal",
    )
    .bind(id)
    .fetch_all(&mut **tx)
    .await?
    {
        roots.push(ProjectBlueprintRoot {
            kind: ProjectRootKind::parse(row.try_get("kind")?)?,
            location: row.try_get("location")?,
        });
    }
    Ok(Some(ProjectBlueprint {
        id: row.try_get("id")?,
        name: row.try_get("name")?,
        archived: row.try_get::<i64, _>("archived")? != 0,
        roots,
    }))
}

/// Archives an active blueprint inside the caller's transaction.
///
/// # Errors
/// Returns [`crate::DbError`] when persistence fails.
pub async fn archive_project_blueprint_tx(
    tx: &mut Transaction<'_, Sqlite>,
    id: &str,
) -> DbResult<bool> {
    let result = sqlx::query(
        "UPDATE named_projects SET archived = 1, updated_at = ?2 WHERE id = ?1 AND archived = 0",
    )
    .bind(id)
    .bind(phoenix_time::utc_now().timestamp_micros())
    .execute(&mut **tx)
    .await?;
    Ok(result.rows_affected() == 1)
}

/// Returns this request's immutable ordered capture only while the Project is active.
/// Call inside the authoritative acceptance transaction; `None` means absent or archived.
///
/// # Errors
/// Returns [`crate::DbError`] when persistence or row decoding fails.
pub async fn capture_active_project_blueprint_tx(
    tx: &mut Transaction<'_, Sqlite>,
    id: &str,
) -> DbResult<Option<ProjectBlueprint>> {
    Ok(read_project_blueprint_tx(tx, id)
        .await?
        .filter(|blueprint| !blueprint.archived))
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
                location: "/shared".into(),
            },
        ]
    }

    #[tokio::test]
    async fn ordered_blueprint_edit_archive_and_capture_are_transactional() {
        let db = Database::open_in_memory().await.unwrap();
        let roots = roots();
        db.put_project_blueprint("stable-id", "Alpha", &roots)
            .await
            .unwrap();
        let first = db
            .get_project_blueprint("stable-id")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(first.roots, roots);
        assert!(!first.archived);
        db.put_project_blueprint("stable-id", "Renamed", &roots[1..])
            .await
            .unwrap();
        assert_eq!(
            db.get_project_blueprint("stable-id")
                .await
                .unwrap()
                .unwrap()
                .roots,
            roots[1..]
        );

        let mut tx = db.pool.begin().await.unwrap();
        assert!(capture_active_project_blueprint_tx(&mut tx, "stable-id")
            .await
            .unwrap()
            .is_some());
        archive_project_blueprint_tx(&mut tx, "stable-id")
            .await
            .unwrap();
        assert!(capture_active_project_blueprint_tx(&mut tx, "stable-id")
            .await
            .unwrap()
            .is_none());
        tx.commit().await.unwrap();
        let archived = db
            .get_project_blueprint("stable-id")
            .await
            .unwrap()
            .unwrap();
        assert!(archived.archived);
        assert_eq!(archived.roots, roots[1..]);
        assert!(!db.archive_project_blueprint("stable-id").await.unwrap());
    }

    #[tokio::test]
    async fn replace_roots_requires_active_existing_project_and_rolls_back_invalid_roots() {
        let db = Database::open_in_memory().await.unwrap();
        let original = roots();
        assert!(!db
            .replace_active_project_blueprint_roots("missing", &original)
            .await
            .unwrap());
        assert!(db.get_project_blueprint("missing").await.unwrap().is_none());
        db.put_project_blueprint("active", "Keep name", &original)
            .await
            .unwrap();
        let mut updated = original.clone();
        updated[1].location = "/new-shared".into();
        assert!(db
            .replace_active_project_blueprint_roots("active", &updated)
            .await
            .unwrap());
        let active = db.get_project_blueprint("active").await.unwrap().unwrap();
        assert_eq!(active.name, "Keep name");
        assert_eq!(active.roots, updated);
        let mut invalid = updated.clone();
        invalid[1].location = String::new();
        assert!(db
            .replace_active_project_blueprint_roots("active", &invalid)
            .await
            .is_err());
        assert_eq!(
            db.get_project_blueprint("active")
                .await
                .unwrap()
                .unwrap()
                .roots,
            updated
        );
        assert!(db.archive_project_blueprint("active").await.unwrap());
        assert!(!db
            .replace_active_project_blueprint_roots("active", &original)
            .await
            .unwrap());
        let archived = db.get_project_blueprint("active").await.unwrap().unwrap();
        assert!(archived.archived);
        assert_eq!(archived.roots, updated);
    }

    #[tokio::test]
    async fn failed_blueprint_edit_rolls_back_to_savepoint_before_outer_commit() {
        let db = Database::open_in_memory().await.unwrap();
        let initial = roots();
        db.put_project_blueprint("stable-id", "Original", &initial)
            .await
            .unwrap();

        let mut tx = db.pool.begin().await.unwrap();
        sqlx::query("CREATE TRIGGER reject_blueprint_root BEFORE INSERT ON named_project_roots BEGIN SELECT RAISE(ABORT, 'rejected root'); END")
            .execute(&mut *tx).await.unwrap();
        let result =
            put_project_blueprint_tx(&mut tx, "stable-id", "Corrupted", &initial[1..]).await;
        assert!(result.is_err());
        tx.commit().await.unwrap();

        let stored = db
            .get_project_blueprint("stable-id")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(stored.name, "Original");
        assert_eq!(stored.roots, initial);
    }

    #[tokio::test]
    async fn rootless_blueprint_rejected_without_partial_project() {
        let db = Database::open_in_memory().await.unwrap();
        assert!(db
            .put_project_blueprint("empty", "Empty", &[])
            .await
            .is_err());
        assert!(db.get_project_blueprint("empty").await.unwrap().is_none());
    }
}
