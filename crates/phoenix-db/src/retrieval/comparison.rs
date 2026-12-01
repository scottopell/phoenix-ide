//! Bounded startup comparison of `messages` with the index (REQ-RET-003).

use std::collections::{HashMap, HashSet};

use phoenix_core::domain::db_schema::FileAttachment;
use phoenix_core::domain::message_text::index_text;

use super::{content_fingerprint, Fts5Retriever, RetrievalError};

const MESSAGE_PAGE: i64 = 250;
/// Stored content and display data a page may read, unless its first message
/// alone is larger.
const PAGE_BYTES: i64 = 8 * 1024 * 1024;
const LOCATOR_PAGE: i64 = 2_000;

/// `octet_length` reads a row's header, not its text.
const SIZE_PAGE_SQL: &str = "SELECT rowid, message_id, message_type,
    octet_length(content) + COALESCE(octet_length(display_data), 0)
    FROM messages
    WHERE rowid >= ?1 AND rowid <= ?2
    ORDER BY rowid LIMIT ?3";

/// `index_text` reads no usage data, and of the display data only `hidden`.
const MESSAGE_PAGE_SQL: &str = "SELECT message_id, conversation_id, sequence_id, message_type,
    content, NULL AS usage_data, created_at,
    CASE WHEN instr(display_data, 'hidden') > 0 OR instr(display_data, '\\u') > 0
    THEN display_data END AS display_data,
    origin_kind, origin_product_conversation_id, origin_transcript_id,
    origin_subscription_event_id, origin_source_instance_id,
    origin_source_message_id, origin_source_tool_use_id,
    origin_slack_request_id, origin_reminder_id
    FROM messages
    WHERE rowid >= ?1 AND rowid <= ?2
    ORDER BY rowid";

const LOCATOR_PAGE_SQL: &str = "SELECT fts_rowid FROM message_fts_rows
    WHERE fts_rowid >= ?1 ORDER BY fts_rowid LIMIT ?2";

const INDEXED_SQL: &str = "SELECT r.message_id, r.content_hash, f.rowid IS NOT NULL
    FROM json_each(?1) requested
    JOIN message_fts_rows r ON r.message_id = requested.value
    LEFT JOIN message_fts f ON f.rowid = r.fts_rowid";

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
    #[cfg(test)]
    thread: std::thread::ThreadId,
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
        let sizes: Vec<(i64, String, String, i64)> = sqlx::query_as(SIZE_PAGE_SQL)
            .bind(from)
            .bind(cursor.end)
            .bind(MESSAGE_PAGE)
            .fetch_all(&mut *tx)
            .await?;
        let page = bounded(&sizes);
        let Some((through, ..)) = page.last() else {
            return Ok(None);
        };
        let rows = sqlx::query(MESSAGE_PAGE_SQL)
            .bind(from)
            .bind(through)
            .fetch_all(&mut *tx)
            .await?;
        #[cfg(test)]
        self.wait_at_source_snapshot_test_barrier().await;
        let with_files = page
            .iter()
            .filter(|(_, _, kind, _)| {
                crate::message_attachments::may_have_files(crate::parse_message_type(kind))
            })
            .map(|(_, id, ..)| id.as_str());
        let files = crate::message_attachments::files_by_message(&mut tx, with_files).await?;
        let indexed = indexed_hashes(&mut tx, page.iter().map(|(_, id, ..)| id)).await?;
        tx.rollback().await?;
        cursor.from = through.checked_add(1);
        match tokio::task::spawn_blocking(move || compare(rows, files, &indexed)).await {
            Ok(compared) => compared.map(Some),
            Err(error) if error.is_panic() => std::panic::resume_unwind(error.into_panic()),
            Err(error) => Err(sqlx::Error::Io(std::io::Error::other(error)).into()),
        }
    }

    /// Whether any locator has no physical row, or any physical row no locator.
    /// Needs admission after each page that holds locators.
    pub(super) async fn locator_repair_required<F, G>(
        &self,
        admit: &mut F,
    ) -> Result<bool, RetrievalError>
    where
        F: FnMut() -> Result<G, RetrievalError> + Send,
        G: Send,
    {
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
            if !locators.is_empty() {
                drop(admit()?);
            }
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

/// The leading messages that fit in a page, at least one.
fn bounded(sizes: &[(i64, String, String, i64)]) -> &[(i64, String, String, i64)] {
    let mut bytes = 0;
    let fitting = sizes
        .iter()
        .take_while(|(.., size)| {
            bytes += size;
            bytes <= PAGE_BYTES
        })
        .count();
    &sizes[..fitting.max(1).min(sizes.len())]
}

fn compare(
    rows: Vec<sqlx::sqlite::SqliteRow>,
    mut files: HashMap<String, Vec<FileAttachment>>,
    indexed: &HashMap<String, Vec<(String, bool)>>,
) -> Result<ComparedPage, RetrievalError> {
    let mut page = ComparedPage {
        compared: rows.len(),
        differing: Vec::new(),
        #[cfg(test)]
        thread: std::thread::current().id(),
    };
    for row in rows {
        let mut message = crate::parse_message_row(row)?;
        crate::message_attachments::attach(
            std::slice::from_mut(&mut message),
            &mut files,
            &mut HashMap::new(),
        );
        let current = content_fingerprint(&index_text(&message));
        if !matches!(
            indexed.get(&message.message_id).map(Vec::as_slice),
            Some([(hash, true)]) if *hash == current
        ) {
            page.differing.push(message.message_id);
        }
    }
    Ok(page)
}

async fn indexed_hashes(
    connection: &mut sqlx::SqliteConnection,
    message_ids: impl Iterator<Item = &String>,
) -> Result<HashMap<String, Vec<(String, bool)>>, RetrievalError> {
    let ids: Vec<&String> = message_ids.collect();
    let ids = serde_json::to_string(&ids).map_err(|error| sqlx::Error::Encode(Box::new(error)))?;
    let rows: Vec<(String, String, bool)> = sqlx::query_as(INDEXED_SQL)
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
