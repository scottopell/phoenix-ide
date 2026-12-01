use sqlx::{sqlite::SqliteRow, Row, Sqlite, SqliteConnection, Transaction};

use crate::DbResult;

const LOGGED_LEFTOVERS: i64 = 50;

/// What an attempt recorded about resources it may have left on disk, most
/// useful first: unretired resources, quarantine paths, then the Git admin
/// directories of attempts that left a resource unretired.
async fn recorded_leftovers(
    connection: &mut SqliteConnection,
) -> DbResult<Vec<(String, String, String)>> {
    let rows = sqlx::query(
        "SELECT 0 AS rank, attempt_id, 'unretired_' || resource_kind AS kind,
                COALESCE(identity_value, 'unknown') || ': ' || COALESCE(detail, '') AS value
         FROM close_retirement_resources
         WHERE proof_kind NOT IN ('retired', 'absence_adopted')
         UNION ALL
         SELECT 1, attempt_id, 'quarantine', final_tombstone_root_value
         FROM close_worktree_cleanup_plans WHERE final_tombstone_root_value IS NOT NULL
         UNION ALL
         SELECT 2, attempt_id, 'git_admin_dir', COALESCE(administrative_dir_value, 'unknown')
         FROM close_worktree_cleanup_plans plan
         WHERE EXISTS (SELECT 1 FROM close_retirement_resources resource
                       WHERE resource.attempt_id = plan.attempt_id
                         AND resource.proof_kind NOT IN ('retired', 'absence_adopted'))
         ORDER BY 1, 2, 3, 4
         LIMIT ?1",
    )
    .bind(LOGGED_LEFTOVERS + 1)
    .fetch_all(connection)
    .await?;
    let text = |row: &SqliteRow, column: &str| {
        row.try_get::<String, _>(column)
            .unwrap_or_else(|_| "unreadable".to_string())
    };
    Ok(rows
        .iter()
        .map(|row| {
            let value = decode_hex_path(&text(row, "value"));
            (
                text(row, "attempt_id"),
                text(row, "kind"),
                value.chars().take(1_000).collect(),
            )
        })
        .collect())
}

/// An unreadable value is logged as such. A failed query fails the migration:
/// `SQLite` may already have rolled the transaction back, and continuing would
/// run the drops outside it.
pub(super) async fn log_recorded_leftovers(tx: &mut Transaction<'_, Sqlite>) -> DbResult<()> {
    let attempts = sqlx::query(
        "SELECT phase || '/' || COALESCE(close_outcome, 'none') AS state, COUNT(*) AS count
         FROM close_obligations GROUP BY 1",
    )
    .fetch_all(&mut **tx)
    .await?;
    for row in attempts {
        let state: String = row.try_get("state").unwrap_or_default();
        let count: i64 = row.try_get("count").unwrap_or_default();
        tracing::info!(%state, count, "Dropping recorded Close attempts");
    }
    let leftovers = recorded_leftovers(tx).await?;
    let limit = usize::try_from(LOGGED_LEFTOVERS).unwrap_or(usize::MAX);
    for (attempt_id, kind, value) in leftovers.iter().take(limit) {
        tracing::info!(%attempt_id, %kind, %value, "Dropping recorded Close leftover; it may still exist");
    }
    if leftovers.len() > limit {
        tracing::warn!(limit, "More Close leftovers were recorded than are logged");
    }
    Ok(())
}

fn decode_hex_path(value: &str) -> String {
    let bytes: Option<Vec<u8>> = value
        .len()
        .is_multiple_of(2)
        .then(|| {
            value
                .as_bytes()
                .chunks(2)
                .map(|pair| {
                    let pair = std::str::from_utf8(pair).ok()?;
                    u8::from_str_radix(pair, 16).ok()
                })
                .collect()
        })
        .flatten();
    bytes.map_or_else(
        || value.to_string(),
        |bytes| String::from_utf8_lossy(&bytes).into_owned(),
    )
}

#[cfg(test)]
mod tests {
    use super::{decode_hex_path, recorded_leftovers};

    #[tokio::test]
    async fn leftovers_include_quarantine_admin_and_unretired_resources() {
        let db = crate::Database::open_in_memory_prefix_for_test(195)
            .await
            .unwrap();
        let mut connection = db.pool().acquire().await.unwrap();
        // Only the columns read here matter, so constraints and guards are out of scope.
        sqlx::raw_sql(
            "CREATE TEMP TABLE close_worktree_cleanup_plans
                 (attempt_id TEXT, final_tombstone_root_value TEXT, administrative_dir_value TEXT);
             CREATE TEMP TABLE close_retirement_resources
                 (attempt_id TEXT, resource_kind TEXT, identity_value TEXT, detail TEXT, proof_kind TEXT);
             INSERT INTO close_worktree_cleanup_plans VALUES ('a', '2f71', '2f67'), ('b', NULL, '2f68');
             INSERT INTO close_retirement_resources VALUES
                 ('b', 'worktree', 'w', 'moved to /x', 'residual'),
                 ('b', 'tmux', 't', NULL, 'retired');",
        )
        .execute(&mut *connection)
        .await
        .unwrap();
        let found = recorded_leftovers(&mut connection).await.unwrap();
        let expected = [
            ("b", "unretired_worktree", "w: moved to /x"),
            ("a", "quarantine", "/q"),
            ("b", "git_admin_dir", "/h"),
        ]
        .map(|(attempt, kind, value)| (attempt.into(), kind.into(), value.into()));
        assert_eq!(found, expected);
    }

    const STAND_INS: &str = "CREATE TEMP TABLE close_worktree_cleanup_plans
             (attempt_id TEXT, final_tombstone_root_value BLOB, administrative_dir_value TEXT);
         CREATE TEMP TABLE close_retirement_resources
             (attempt_id TEXT, resource_kind TEXT, identity_value TEXT, detail TEXT, proof_kind TEXT);
         INSERT INTO close_worktree_cleanup_plans VALUES ('a', X'FF', NULL);
         INSERT INTO close_retirement_resources VALUES ('b', 'worktree', NULL, NULL, 'residual');";

    #[tokio::test]
    async fn unreadable_values_are_logged_as_such() {
        let db = crate::Database::open_in_memory_prefix_for_test(195)
            .await
            .unwrap();
        let mut tx = db.pool().begin().await.unwrap();
        sqlx::raw_sql(STAND_INS).execute(&mut *tx).await.unwrap();
        super::log_recorded_leftovers(&mut tx).await.unwrap();
        let found = recorded_leftovers(&mut tx).await.unwrap();
        assert_eq!(found.len(), 2);
        assert_eq!(found[0].2, "unknown: ");
        assert_eq!(found[1].2, "unreadable");
    }

    #[tokio::test]
    async fn a_failed_read_fails_the_migration_and_changes_nothing() {
        let db = crate::Database::open_in_memory_prefix_for_test(195)
            .await
            .unwrap();
        let schema = "SELECT name, sql FROM sqlite_schema ORDER BY name";
        sqlx::raw_sql("ALTER TABLE close_retirement_resources RENAME COLUMN detail TO moved")
            .execute(db.pool())
            .await
            .unwrap();
        let before: Vec<(String, Option<String>)> =
            sqlx::query_as(schema).fetch_all(db.pool()).await.unwrap();
        assert!(crate::migrations::run_through_for_test(db.pool(), 196)
            .await
            .is_err());
        let after: Vec<(String, Option<String>)> =
            sqlx::query_as(schema).fetch_all(db.pool()).await.unwrap();
        assert_eq!(before, after);
        let ledger: i64 = sqlx::query_scalar("SELECT MAX(version) FROM _migrations")
            .fetch_one(db.pool())
            .await
            .unwrap();
        assert_eq!(ledger, 195);
    }

    #[test]
    fn hex_paths_decode_and_other_values_pass_through() {
        assert_eq!(decode_hex_path("2f746d70"), "/tmp");
        assert_eq!(decode_hex_path("/tmp"), "/tmp");
        assert_eq!(decode_hex_path("2f7"), "2f7");
    }
}
