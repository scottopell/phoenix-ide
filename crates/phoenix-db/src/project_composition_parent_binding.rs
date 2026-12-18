use sqlx::Row;

use crate::{Database, DbError, DbResult};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectCompositionParentBinding {
    pub parent_path: String,
    pub device: Option<String>,
    pub file: Option<String>,
    pub birth: Option<String>,
}

impl Database {
    /// Reserves the one composition parent before any caller performs filesystem work.
    /// Returns false when this database already has a reservation or binding.
    ///
    /// # Errors
    /// Returns an error if `path` is empty or the reservation cannot be persisted.
    pub async fn reserve_project_composition_parent(&self, path: &str) -> DbResult<bool> {
        if path.trim().is_empty() {
            return Err(DbError::Serialization(
                "composition parent path must not be empty".into(),
            ));
        }
        let mut tx = self.pool().begin_with("BEGIN IMMEDIATE").await?;
        let exists: i64 = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM project_composition_parent_binding WHERE singleton = 1)",
        )
        .fetch_one(&mut *tx)
        .await?;
        if exists != 0 {
            tx.commit().await?;
            return Ok(false);
        }
        sqlx::query(
            "INSERT INTO project_composition_parent_binding (singleton, parent_path, state) VALUES (1, ?, 'reserved')",
        )
        .bind(path)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(true)
    }

    /// Returns the persisted reservation or ready binding without performing filesystem I/O.
    ///
    /// # Errors
    /// Returns an error if the binding cannot be read or contains an invalid state.
    pub async fn project_composition_parent_binding(
        &self,
    ) -> DbResult<Option<ProjectCompositionParentBinding>> {
        let row = sqlx::query(
            "SELECT parent_path, state, device, file, birth FROM project_composition_parent_binding WHERE singleton = 1",
        )
        .fetch_optional(self.pool())
        .await?;
        row.map(|row| {
            let state: String = row.try_get("state")?;
            if state == "reserved" {
                return Ok(ProjectCompositionParentBinding {
                    parent_path: row.try_get("parent_path")?,
                    device: None,
                    file: None,
                    birth: None,
                });
            }
            if state != "ready" {
                return Err(DbError::Serialization(
                    "invalid composition parent binding state".into(),
                ));
            }
            Ok(ProjectCompositionParentBinding {
                parent_path: row.try_get("parent_path")?,
                device: Some(row.try_get("device")?),
                file: Some(row.try_get("file")?),
                birth: Some(row.try_get("birth")?),
            })
        })
        .transpose()
    }

    /// Finalizes only the previously reserved exact path, with observed physical identity.
    ///
    /// # Errors
    /// Returns an error if the reservation does not match or the binding cannot be persisted.
    pub async fn bind_project_composition_parent(
        &self,
        path: &str,
        device: &str,
        file: &str,
        birth: &str,
    ) -> DbResult<()> {
        let result = sqlx::query(
            "UPDATE project_composition_parent_binding SET state = 'ready', device = ?, file = ?, birth = ? WHERE singleton = 1 AND parent_path = ? AND state = 'reserved'",
        )
        .bind(device)
        .bind(file)
        .bind(birth)
        .bind(path)
        .execute(self.pool())
        .await?;
        if result.rows_affected() != 1 {
            return Err(DbError::Serialization(
                "composition parent reservation is absent or already bound".into(),
            ));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn composition_parent_reservation_is_singleton_and_identity_binding_is_immutable() {
        let db = Database::open_in_memory().await.unwrap();
        assert!(db
            .reserve_project_composition_parent("/runtime/owned-project-workspaces")
            .await
            .unwrap());
        assert!(!db
            .reserve_project_composition_parent("/other")
            .await
            .unwrap());
        let reserved = db
            .project_composition_parent_binding()
            .await
            .unwrap()
            .unwrap();
        assert_eq!(reserved.parent_path, "/runtime/owned-project-workspaces");
        assert!(reserved.device.is_none());
        db.bind_project_composition_parent(&reserved.parent_path, "1", "2", "3")
            .await
            .unwrap();
        let ready = db
            .project_composition_parent_binding()
            .await
            .unwrap()
            .unwrap();
        assert_eq!(ready.device.as_deref(), Some("1"));
        assert!(db
            .bind_project_composition_parent(&ready.parent_path, "4", "5", "6")
            .await
            .is_err());
    }
}
