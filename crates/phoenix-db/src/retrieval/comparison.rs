//! Bounded startup comparison of `messages` with the index (REQ-RET-003).

use std::collections::{HashMap, HashSet};

use phoenix_core::domain::db_schema::Message;
use phoenix_core::domain::message_text::index_text;
use sqlx::Row;

use super::{content_fingerprint, Fts5Retriever, RetrievalError};

const MESSAGE_PAGE: i64 = 250;
const LOCATOR_PAGE: i64 = 2_000;

/// `index_text` reads no usage data, and of the display data only `hidden`.
const MESSAGE_PAGE_SQL: &str =
    "SELECT rowid AS source_rowid, message_id, conversation_id, sequence_id, message_type,
    content, NULL AS usage_data, created_at,
    CASE WHEN instr(display_data, 'hidden') > 0 OR instr(display_data, '\\u') > 0
    THEN display_data END AS display_data,
    origin_kind, origin_product_conversation_id, origin_transcript_id,
    origin_subscription_event_id, origin_source_instance_id,
    origin_source_message_id, origin_source_tool_use_id,
    origin_slack_request_id, origin_reminder_id
    FROM messages
    WHERE rowid >= ?1 AND rowid <= ?2
    ORDER BY rowid LIMIT ?3";

const LOCATOR_PAGE_SQL: &str = "SELECT fts_rowid FROM message_fts_rows
    WHERE fts_rowid >= ?1 ORDER BY fts_rowid LIMIT ?2";

const PHYSICAL_PAGE_SQL: &str =
    "SELECT rowid FROM message_fts WHERE rowid >= ?1 AND rowid <= ?2 LIMIT ?3";

/// Position in one pass over `messages`, up to the last row it started with.
#[derive(Debug)]
pub(super) struct ComparisonCursor {
    /// Where the next page starts; `None` when the pass has reached its end.
    from: Option<i64>,
    end: i64,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) struct ComparedPage {
    pub compared: usize,
    /// Messages whose index rows are missing, duplicated or of another text.
    pub differing: Vec<String>,
}

impl Fts5Retriever {
    pub(super) async fn start_comparison(&self) -> Result<ComparisonCursor, RetrievalError> {
        let end: Option<i64> = sqlx::query_scalar("SELECT MAX(rowid) FROM messages")
            .fetch_one(&self.pool)
            .await?;
        Ok(ComparisonCursor {
            from: end.map(|_| i64::MIN),
            end: end.unwrap_or(i64::MIN),
        })
    }

    /// Compare the next page against the index in one read transaction, or
    /// `None` at the end of the pass. Holds one page of messages and nothing
    /// else.
    pub(super) async fn compare_page(
        &self,
        cursor: &mut ComparisonCursor,
    ) -> Result<Option<ComparedPage>, RetrievalError> {
        let Some(from) = cursor.from else {
            return Ok(None);
        };
        let mut tx = self.pool.begin().await?;
        let mut messages = Vec::new();
        let rows = sqlx::query(MESSAGE_PAGE_SQL)
            .bind(from)
            .bind(cursor.end)
            .bind(MESSAGE_PAGE)
            .fetch_all(&mut *tx)
            .await?;
        for row in rows {
            let rowid: i64 = row.try_get("source_rowid")?;
            cursor.from = rowid.checked_add(1);
            messages.push(crate::parse_message_row(row)?);
        }
        if messages.is_empty() {
            return Ok(None);
        }
        crate::message_attachments::hydrate_files(&mut tx, &mut messages).await?;
        let indexed = indexed_hashes(&mut tx, &messages).await?;
        tx.rollback().await?;
        let differing = messages
            .iter()
            .filter(|message| {
                let current = content_fingerprint(&index_text(message));
                !matches!(
                    indexed.get(&message.message_id).map(Vec::as_slice),
                    Some([(hash, true)]) if *hash == current
                )
            })
            .map(|message| message.message_id.clone())
            .collect();
        Ok(Some(ComparedPage {
            compared: messages.len(),
            differing,
        }))
    }

    /// Whether any locator has no physical row, or any physical row no locator.
    ///
    /// # Errors
    /// Returns [`RetrievalError`] when a query fails.
    pub async fn locator_repair_required(&self) -> Result<bool, RetrievalError> {
        let mut from = i64::MIN;
        loop {
            let mut tx = self.pool.begin().await?;
            let locators: Vec<i64> = sqlx::query_scalar(LOCATOR_PAGE_SQL)
                .bind(from)
                .bind(LOCATOR_PAGE)
                .fetch_all(&mut *tx)
                .await?;
            // The last page also covers physical rows past the last locator.
            let full = i64::try_from(locators.len()).is_ok_and(|count| count == LOCATOR_PAGE);
            let through = match locators.last() {
                Some(last) if full => *last,
                _ => i64::MAX,
            };
            let physical: HashSet<i64> = sqlx::query_scalar(PHYSICAL_PAGE_SQL)
                .bind(from)
                .bind(through)
                .bind(LOCATOR_PAGE + 1)
                .fetch_all(&mut *tx)
                .await?
                .into_iter()
                .collect();
            tx.rollback().await?;
            if physical.len() != locators.len()
                || locators.iter().any(|rowid| !physical.contains(rowid))
            {
                return Ok(true);
            }
            let Some(next) = through.checked_add(1) else {
                return Ok(false);
            };
            from = next;
        }
    }
}

async fn indexed_hashes(
    connection: &mut sqlx::SqliteConnection,
    messages: &[Message],
) -> Result<HashMap<String, Vec<(String, bool)>>, RetrievalError> {
    let ids: Vec<&str> = messages.iter().map(|m| m.message_id.as_str()).collect();
    let ids = serde_json::to_string(&ids).map_err(|error| sqlx::Error::Encode(Box::new(error)))?;
    let rows: Vec<(String, String, bool)> = sqlx::query_as(
        "SELECT r.message_id, r.content_hash, f.rowid IS NOT NULL
         FROM json_each(?1) requested
         JOIN message_fts_rows r ON r.message_id = requested.value
         LEFT JOIN message_fts f ON f.rowid = r.fts_rowid",
    )
    .bind(&ids)
    .fetch_all(&mut *connection)
    .await?;
    let mut indexed: HashMap<String, Vec<(String, bool)>> = HashMap::new();
    for (message_id, hash, physical) in rows {
        indexed
            .entry(message_id)
            .or_default()
            .push((hash, physical));
    }
    Ok(indexed)
}

#[cfg(test)]
mod tests;
