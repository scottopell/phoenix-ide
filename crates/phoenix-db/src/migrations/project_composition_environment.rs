use super::{DbError, DbResult, Migration};
use sqlx::{Connection, Sqlite, SqlitePool};

struct ForeignKeysGuard {
    connection: sqlx::pool::PoolConnection<Sqlite>,
    armed: bool,
}

impl Drop for ForeignKeysGuard {
    fn drop(&mut self) {
        if self.armed {
            self.connection.close_on_drop();
        }
    }
}

#[allow(clippy::too_many_lines)]
pub(super) async fn run(pool: &SqlitePool, migration: &Migration) -> DbResult<()> {
    let mut guard = ForeignKeysGuard {
        connection: pool.acquire().await?,
        armed: true,
    };
    sqlx::query("PRAGMA foreign_keys = OFF")
        .execute(&mut *guard.connection)
        .await?;
    let result = async {
        let mut tx = guard.connection.begin_with("BEGIN IMMEDIATE").await?;
        let result: DbResult<()> = async {
            let recorded: bool = sqlx::query_scalar(
                "SELECT EXISTS(SELECT 1 FROM _migrations WHERE version = ?1)",
            )
            .bind(migration.version)
            .fetch_one(&mut *tx)
            .await?;
            if recorded {
                return Ok(());
            }

            let table_sql: String = sqlx::query_scalar(
                "SELECT sql FROM sqlite_schema WHERE type = 'table' AND name = 'work_scopes'",
            )
            .fetch_one(&mut *tx)
            .await?;
            let old_check = "CHECK (environment_kind IN ('allocated_worktree', 'unowned_cwd', 'none', 'coordinator_home'))";
            if table_sql.matches(old_check).count() != 1 {
                return Err(DbError::Serialization(
                    "migration 218 found unexpected work_scopes environment CHECK".to_string(),
                ));
            }
            let new_table_sql = table_sql
                .replacen(
                    "CREATE TABLE work_scopes",
                    "CREATE TABLE project_composition_work_scopes_new",
                    1,
                )
                .replacen(
                    "CREATE TABLE \"work_scopes\"",
                    "CREATE TABLE project_composition_work_scopes_new",
                    1,
                )
                .replacen(
                    old_check,
                    "CHECK (environment_kind IN ('allocated_worktree', 'unowned_cwd', 'none', 'coordinator_home', 'project_composition'))",
                    1,
                );
            if !new_table_sql.starts_with("CREATE TABLE project_composition_work_scopes_new") {
                return Err(DbError::Serialization(
                    "migration 218 could not rebuild work_scopes".to_string(),
                ));
            }

            let objects: Vec<(String, String, String)> = sqlx::query_as(
                "SELECT type, name, sql FROM sqlite_schema WHERE sql IS NOT NULL
                 AND (type IN ('view', 'trigger') OR (type = 'index' AND tbl_name = 'work_scopes'))
                 ORDER BY CASE type WHEN 'view' THEN 0 WHEN 'index' THEN 1 ELSE 2 END, name",
            )
            .fetch_all(&mut *tx)
            .await?;
            for (kind, name, _) in objects.iter().rev() {
                let escaped = name.replace('"', "\"\"");
                sqlx::raw_sql(sqlx::AssertSqlSafe(format!("DROP {kind} \"{escaped}\";")))
                    .execute(&mut *tx)
                    .await?;
            }
            sqlx::raw_sql(sqlx::AssertSqlSafe(new_table_sql))
                .execute(&mut *tx)
                .await?;
            sqlx::raw_sql(
                "INSERT INTO project_composition_work_scopes_new SELECT * FROM work_scopes;
                 DROP TABLE work_scopes;
                 ALTER TABLE project_composition_work_scopes_new RENAME TO work_scopes;",
            )
            .execute(&mut *tx)
            .await?;

            for (_kind, name, sql) in objects {
                let sql = if matches!(
                    name.as_str(),
                    "work_scope_environment_shape_insert" | "work_scope_environment_shape_update"
                ) {
                    let old_shape = "NEW.environment_kind IN ('unowned_cwd', 'coordinator_home')";
                    if !sql.contains(old_shape) {
                        return Err(DbError::Serialization(format!(
                            "migration 218 found unexpected {name}"
                        )));
                    }
                    sql.replace(
                        old_shape,
                        "NEW.environment_kind IN ('unowned_cwd', 'coordinator_home', 'project_composition')",
                    )
                } else {
                    sql
                };
                sqlx::raw_sql(sqlx::AssertSqlSafe(sql))
                    .execute(&mut *tx)
                    .await?;
            }

            sqlx::raw_sql(migration.sql).execute(&mut *tx).await?;
            let violations = sqlx::query("PRAGMA foreign_key_check")
                .fetch_all(&mut *tx)
                .await?;
            if !violations.is_empty() {
                return Err(DbError::Serialization(
                    "migration 218 found foreign key violations".to_string(),
                ));
            }
            sqlx::query("INSERT INTO _migrations (version, name) VALUES (?1, ?2)")
                .bind(migration.version)
                .bind(migration.name)
                .execute(&mut *tx)
                .await?;
            Ok(())
        }
        .await;
        match result {
            Ok(()) => tx.commit().await.map_err(DbError::from),
            Err(error) => {
                tx.rollback().await?;
                Err(error)
            }
        }
    }
    .await;

    sqlx::query("PRAGMA foreign_keys = ON")
        .execute(&mut *guard.connection)
        .await?;
    let foreign_keys: i64 = sqlx::query_scalar("PRAGMA foreign_keys")
        .fetch_one(&mut *guard.connection)
        .await?;
    if foreign_keys != 1 {
        return Err(DbError::Serialization(
            "migration 218 could not restore foreign key enforcement".to_string(),
        ));
    }
    guard.armed = false;
    result
}

#[cfg(test)]
mod tests {
    use super::super::run_through_for_test;
    use super::*;
    use sqlx::sqlite::SqlitePoolOptions;

    #[tokio::test]
    async fn migration_preserves_existing_rows_and_admits_composition_shape() {
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        super::super::setup_real_179_for_test(&pool).await;
        run_through_for_test(&pool, 217).await.unwrap();
        sqlx::query(
            "INSERT INTO work_scopes
                 (id, authority_kind, lifecycle, created_at, updated_at, environment_kind, cwd)
             VALUES ('legacy', 'work', 'active', 'now', 'now', 'unowned_cwd', '/legacy')",
        )
        .execute(&pool)
        .await
        .unwrap();

        run(
            &pool,
            &Migration {
                version: 218,
                name: "project_composition_work_scope_environment",
                sql: "SELECT 1;",
            },
        )
        .await
        .unwrap();

        let legacy: (String, String) =
            sqlx::query_as("SELECT environment_kind, cwd FROM work_scopes WHERE id = 'legacy'")
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(legacy, ("unowned_cwd".to_string(), "/legacy".to_string()));
        sqlx::query(
            "INSERT INTO work_scopes
                 (id, authority_kind, lifecycle, created_at, updated_at, environment_kind, cwd)
             VALUES ('project', 'work', 'active', 'now', 'now', 'project_composition', '/project')",
        )
        .execute(&pool)
        .await
        .unwrap();
        let composition: (String, Option<String>, Option<String>, Option<String>) = sqlx::query_as(
            "SELECT environment_kind, worktree_path, branch_name, base_branch FROM work_scopes WHERE id = 'project'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(composition.0, "project_composition");
        assert_eq!(
            (composition.1, composition.2, composition.3),
            (None, None, None)
        );
        assert!(sqlx::query(
            "UPDATE work_scopes SET environment_kind = 'project_composition', worktree_path = '/repo' WHERE id = 'legacy'",
        )
        .execute(&pool)
        .await
        .is_err());
        assert!(sqlx::query(
            "INSERT INTO work_scopes (id, authority_kind, lifecycle, created_at, updated_at, environment_kind, cwd, worktree_path)
             VALUES ('invalid', 'work', 'active', 'now', 'now', 'project_composition', '/project', '/repo')",
        )
        .execute(&pool)
        .await
        .is_err());
    }
}
