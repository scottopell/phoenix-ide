use sqlx::{Row, Sqlite, Transaction};

use crate::DbResult;

pub(super) const LOGGED_PATHS: usize = 50;

/// Paths an attempt planned to delete through, as recorded in its cleanup plan.
/// The dropped rows are the only place a quarantine path is stored as data.
pub(super) async fn recorded_leftovers(
    tx: &mut Transaction<'_, Sqlite>,
) -> DbResult<Vec<(String, String)>> {
    let rows = sqlx::query(
        "SELECT obligation.attempt_id, plan.final_tombstone_root_value AS path
         FROM close_worktree_cleanup_plans plan
         JOIN close_obligations obligation ON obligation.attempt_id = plan.attempt_id
         WHERE plan.final_tombstone_root_value IS NOT NULL
         ORDER BY obligation.chronology_ordinal",
    )
    .fetch_all(&mut **tx)
    .await?;
    Ok(rows
        .iter()
        .map(|row| {
            let path: String = row.get("path");
            (row.get("attempt_id"), decode_hex_path(&path))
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
    for (attempt_id, path) in leftovers.iter().take(LOGGED_PATHS) {
        tracing::info!(%attempt_id, %path, "Dropping recorded Close deletion path; it may still exist");
    }
    if leftovers.len() > LOGGED_PATHS {
        tracing::warn!(
            omitted = leftovers.len() - LOGGED_PATHS,
            "More Close deletion paths were recorded than are logged"
        );
    }
    Ok(())
}

fn decode_hex_path(value: &str) -> String {
    let bytes: Option<Vec<u8>> = (value.len() % 2 == 0)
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
    use super::decode_hex_path;

    #[test]
    fn hex_paths_decode_and_other_values_pass_through() {
        assert_eq!(decode_hex_path("2f746d70"), "/tmp");
        assert_eq!(decode_hex_path("/tmp"), "/tmp");
        assert_eq!(decode_hex_path("2f7"), "2f7");
    }
}
