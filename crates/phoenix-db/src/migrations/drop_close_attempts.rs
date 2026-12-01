use sqlx::{Row, Sqlite, SqliteConnection, Transaction};

use crate::DbResult;

const LOGGED_LEFTOVERS: usize = 50;

/// What an attempt recorded about resources it may have left on disk: planned
/// quarantine and Git admin paths, and the detail of every unretired resource.
async fn recorded_leftovers(
    connection: &mut SqliteConnection,
) -> DbResult<Vec<(String, String, String)>> {
    let rows = sqlx::query(
        "SELECT attempt_id, 'quarantine' AS kind, final_tombstone_root_value AS value
         FROM close_worktree_cleanup_plans WHERE final_tombstone_root_value IS NOT NULL
         UNION ALL
         SELECT attempt_id, 'git_admin_dir', administrative_dir_value
         FROM close_worktree_cleanup_plans
         UNION ALL
         SELECT attempt_id, 'unretired_' || resource_kind, identity_value || ': ' || COALESCE(detail, '')
         FROM close_retirement_resources
         WHERE proof_kind NOT IN ('retired', 'absence_adopted')
         ORDER BY 1, 2",
    )
    .fetch_all(connection)
    .await?;
    Ok(rows
        .iter()
        .map(|row| {
            let value: String = row.get("value");
            let value = decode_hex_path(&value).chars().take(1_000).collect();
            (row.get("attempt_id"), row.get("kind"), value)
        })
        .collect())
}

pub(super) async fn log_recorded_leftovers(tx: &mut Transaction<'_, Sqlite>) -> DbResult<()> {
    let attempts: Vec<(String, Option<String>, i64)> = sqlx::query_as(
        "SELECT phase, close_outcome, COUNT(*) FROM close_obligations GROUP BY phase, close_outcome",
    )
    .fetch_all(&mut **tx)
    .await?;
    for (phase, outcome, count) in attempts {
        tracing::info!(
            %phase,
            outcome = outcome.as_deref().unwrap_or("none"),
            count,
            "Dropping recorded Close attempts"
        );
    }
    let leftovers = recorded_leftovers(tx).await?;
    for (attempt_id, kind, value) in leftovers.iter().take(LOGGED_LEFTOVERS) {
        tracing::info!(%attempt_id, %kind, %value, "Dropping recorded Close leftover; it may still exist");
    }
    if leftovers.len() > LOGGED_LEFTOVERS {
        tracing::warn!(
            omitted = leftovers.len() - LOGGED_LEFTOVERS,
            "More Close leftovers were recorded than are logged"
        );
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
            ("a", "git_admin_dir", "/g"),
            ("a", "quarantine", "/q"),
            ("b", "git_admin_dir", "/h"),
            ("b", "unretired_worktree", "w: moved to /x"),
        ]
        .map(|(attempt, kind, value)| (attempt.into(), kind.into(), value.into()));
        assert_eq!(found, expected);
    }

    #[test]
    fn hex_paths_decode_and_other_values_pass_through() {
        assert_eq!(decode_hex_path("2f746d70"), "/tmp");
        assert_eq!(decode_hex_path("/tmp"), "/tmp");
        assert_eq!(decode_hex_path("2f7"), "2f7");
    }
}
