use serde::Deserialize;
use std::fmt::Write as _;

use sha2::{Digest, Sha256};
use sqlx::{Acquire, Row, Sqlite, SqlitePool, Transaction};

use phoenix_core::domain::db_schema::{Message, MessageContent, MessageType};
use phoenix_core::domain::llm_types::ContentBlock;
use phoenix_core::domain::sm_state::{AssistantMessage, ConvState};

use crate::{DbError, DbResult};

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum LegacyCommissionReviewState {
    AwaitingCommissionReviewApproval {
        tool_use_id: String,
        #[serde(rename = "request")]
        _request: LegacyCommissionReviewInput,
        #[serde(rename = "scope")]
        _scope: LegacyCommissionReviewScope,
        assistant_message: AssistantMessage,
    },
}

#[derive(Deserialize)]
struct LegacyCommissionReviewInput {
    #[serde(rename = "brief")]
    _brief: String,
    #[serde(rename = "focus")]
    _focus: Option<String>,
}

#[derive(Deserialize)]
struct LegacyCommissionReviewScope {
    #[serde(rename = "kind")]
    _kind: String,
    #[serde(rename = "repo_root")]
    _repo_root: String,
    #[serde(rename = "base")]
    _base: String,
    #[serde(rename = "head")]
    _head: String,
    #[serde(rename = "approved_head")]
    _approved_head: Option<String>,
    #[serde(rename = "approved_base")]
    _approved_base: Option<String>,
    #[serde(rename = "dirty")]
    _dirty: bool,
    #[serde(rename = "changed_files")]
    _changed_files: usize,
    #[serde(rename = "insertions")]
    _insertions: u64,
    #[serde(rename = "deletions")]
    _deletions: u64,
}

impl LegacyCommissionReviewState {
    fn into_parts(self) -> (String, AssistantMessage) {
        let Self::AwaitingCommissionReviewApproval {
            tool_use_id,
            _request: _,
            _scope: _,
            assistant_message,
        } = self;
        (tool_use_id, assistant_message)
    }
}

async fn insert_message(tx: &mut Transaction<'_, Sqlite>, message: &Message) -> DbResult<()> {
    let content = serde_json::to_string(&message.content.to_stored_json())
        .map_err(|error| DbError::Serialization(error.to_string()))?;
    let display_data = message
        .display_data
        .as_ref()
        .map(serde_json::to_string)
        .transpose()
        .map_err(|error| DbError::Serialization(error.to_string()))?;
    let usage_data = message
        .usage_data
        .as_ref()
        .map(serde_json::to_string)
        .transpose()
        .map_err(|error| DbError::Serialization(error.to_string()))?;
    sqlx::query(
        "INSERT INTO messages (
             message_id, conversation_id, sequence_id, message_type,
             content, display_data, usage_data, created_at
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
    )
    .bind(&message.message_id)
    .bind(&message.conversation_id)
    .bind(message.sequence_id)
    .bind(message.message_type.to_string())
    .bind(content)
    .bind(display_data)
    .bind(usage_data)
    .bind(message.created_at.to_rfc3339())
    .execute(&mut **tx)
    .await?;
    Ok(())
}

fn validate_tool_call(
    conversation_id: &str,
    tool_use_id: &str,
    assistant_message: &AssistantMessage,
) -> DbResult<()> {
    let matching_calls = assistant_message
        .content
        .iter()
        .filter(|block| {
            matches!(
                block,
                ContentBlock::ToolUse { id, name, .. }
                    if id == tool_use_id && name == "commission_review"
            )
        })
        .count();
    if matching_calls != 1 {
        return Err(DbError::Serialization(format!(
            "migration 68 expected exactly one commission_review tool use {tool_use_id} in conversation {conversation_id}, found {matching_calls}"
        )));
    }
    Ok(())
}

fn recovery_result_id(conversation_id: &str, tool_use_id: &str) -> String {
    let digest = Sha256::digest(format!(
        "commission-review-retirement\0{conversation_id}\0{tool_use_id}"
    ));
    let mut hex = String::with_capacity(digest.len() * 2);
    for byte in digest {
        write!(hex, "{byte:02x}").expect("writing to String cannot fail");
    }
    format!("commission-review-retired-{hex}")
}

const RECOVERY_SETTLEMENT_SCHEMA: &str = r"
CREATE TABLE IF NOT EXISTS conversation_recovery_settlements (
    conversation_id TEXT PRIMARY KEY REFERENCES conversations(id) ON DELETE CASCADE,
    terminal_message_id TEXT NOT NULL,
    reason TEXT NOT NULL CHECK (reason IN ('retired_tool_call')),
    FOREIGN KEY (conversation_id, terminal_message_id)
        REFERENCES messages(conversation_id, message_id) ON DELETE CASCADE
);
";

async fn recover_pending_reviews(tx: &mut Transaction<'_, Sqlite>) -> DbResult<()> {
    sqlx::raw_sql(RECOVERY_SETTLEMENT_SCHEMA)
        .execute(&mut **tx)
        .await?;
    let rows = sqlx::query(
        "SELECT id, state FROM conversations
         WHERE state_kind = 'awaiting_commission_review_approval'
         ORDER BY id",
    )
    .fetch_all(&mut **tx)
    .await?;

    for row in rows {
        let conversation_id: String = row.get("id");
        let state_json: String = row.get("state");
        let legacy: LegacyCommissionReviewState = serde_json::from_str(&state_json).map_err(
            |error| {
                DbError::Serialization(format!(
                    "migration 68 cannot decode pending commission review state for conversation {conversation_id}: {error}"
                ))
            },
        )?;
        let (tool_use_id, assistant_message) = legacy.into_parts();
        validate_tool_call(&conversation_id, &tool_use_id, &assistant_message)?;
        let result_message_id =
            replace_carried_tool_round(tx, &conversation_id, &tool_use_id, assistant_message)
                .await?;

        sqlx::query(
            "INSERT INTO conversation_recovery_settlements (
                 conversation_id, terminal_message_id, reason
             ) VALUES (?1, ?2, 'retired_tool_call')",
        )
        .bind(&conversation_id)
        .bind(result_message_id)
        .execute(&mut **tx)
        .await?;

        let idle_state = serde_json::to_string(&ConvState::Idle)
            .map_err(|error| DbError::Serialization(error.to_string()))?;
        sqlx::query(
            "UPDATE conversations
             SET state = ?1, state_kind = 'idle',
                 state_updated_at = STRFTIME('%Y-%m-%dT%H:%M:%fZ', 'now'),
                 updated_at = STRFTIME('%Y-%m-%dT%H:%M:%fZ', 'now')
             WHERE id = ?2",
        )
        .bind(idle_state)
        .bind(conversation_id)
        .execute(&mut **tx)
        .await?;
    }
    Ok(())
}

async fn replace_carried_tool_round(
    tx: &mut Transaction<'_, Sqlite>,
    conversation_id: &str,
    tool_use_id: &str,
    assistant_message: AssistantMessage,
) -> DbResult<String> {
    let carried_result_id = matching_tool_result_for_assistant(
        tx,
        conversation_id,
        &assistant_message.message_id,
        tool_use_id,
    )
    .await?;
    sqlx::query("DELETE FROM messages WHERE conversation_id = ?1 AND message_id = ?2")
        .bind(conversation_id)
        .bind(&assistant_message.message_id)
        .execute(&mut **tx)
        .await?;
    if let Some(message_id) = carried_result_id {
        sqlx::query("DELETE FROM messages WHERE conversation_id = ?1 AND message_id = ?2")
            .bind(conversation_id)
            .bind(message_id)
            .execute(&mut **tx)
            .await?;
    }

    let next_sequence: i64 = sqlx::query_scalar(
        "SELECT COALESCE(MAX(sequence_id), 0) + 1 FROM messages WHERE conversation_id = ?1",
    )
    .bind(conversation_id)
    .fetch_one(&mut **tx)
    .await?;
    insert_message(
        tx,
        &Message {
            origin: phoenix_core::domain::db_schema::InputOrigin::SystemGenerated,
            message_id: assistant_message.message_id,
            conversation_id: conversation_id.to_string(),
            sequence_id: next_sequence,
            message_type: MessageType::Agent,
            content: MessageContent::agent(assistant_message.content),
            display_data: assistant_message.display_data,
            usage_data: assistant_message.usage,
            created_at: assistant_message.created_at,
        },
    )
    .await?;
    let result_message_id = recovery_result_id(conversation_id, tool_use_id);
    insert_message(
        tx,
        &Message {
            origin: phoenix_core::domain::db_schema::InputOrigin::SystemGenerated,
            message_id: result_message_id.clone(),
            conversation_id: conversation_id.to_string(),
            sequence_id: next_sequence + 1,
            message_type: MessageType::Tool,
            content: MessageContent::tool(
                tool_use_id,
                "commission_review is unavailable because the capability was retired",
                true,
            ),
            display_data: None,
            usage_data: None,
            created_at: phoenix_time::utc_now(),
        },
    )
    .await?;
    Ok(result_message_id)
}

async fn matching_tool_result_for_assistant(
    tx: &mut Transaction<'_, Sqlite>,
    conversation_id: &str,
    assistant_message_id: &str,
    tool_use_id: &str,
) -> DbResult<Option<String>> {
    let row = sqlx::query(
        "SELECT next.message_id, next.content
         FROM messages AS assistant
         JOIN messages AS next
           ON next.conversation_id = assistant.conversation_id
          AND next.sequence_id = (
              SELECT MIN(candidate.sequence_id)
              FROM messages AS candidate
              WHERE candidate.conversation_id = assistant.conversation_id
                AND candidate.sequence_id > assistant.sequence_id
          )
         WHERE assistant.conversation_id = ?1
           AND assistant.message_id = ?2
           AND next.message_type = 'tool'",
    )
    .bind(conversation_id)
    .bind(assistant_message_id)
    .fetch_optional(&mut **tx)
    .await?;
    let Some(row) = row else {
        return Ok(None);
    };
    let message_id: String = row.get("message_id");
    let content: String = row.get("content");
    let value = serde_json::from_str::<serde_json::Value>(&content).map_err(|error| {
        DbError::Serialization(format!(
            "migration 68 cannot decode carried tool message {message_id} for conversation {conversation_id}: {error}"
        ))
    })?;
    let MessageContent::Tool(tool) = MessageContent::from_stored_json(MessageType::Tool, value)
        .map_err(DbError::Serialization)?
    else {
        return Err(DbError::Serialization(format!(
            "migration 68 found non-tool content in carried tool message {message_id} for conversation {conversation_id}"
        )));
    };
    Ok((tool.tool_use_id == tool_use_id).then_some(message_id))
}

struct SchemaDependencies {
    local_objects: Vec<String>,
    views: Vec<(String, String)>,
    cross_table_triggers: Vec<(String, String)>,
}

async fn detach_schema_dependencies(
    tx: &mut Transaction<'_, Sqlite>,
) -> DbResult<SchemaDependencies> {
    let local_objects = sqlx::query_scalar(
        "SELECT sql FROM sqlite_schema
         WHERE tbl_name = 'conversations'
           AND type IN ('index', 'trigger')
           AND sql IS NOT NULL
         ORDER BY type, name",
    )
    .fetch_all(&mut **tx)
    .await?;
    let cross_table_triggers: Vec<(String, String)> = sqlx::query_as(
        "SELECT name, sql FROM sqlite_schema
         WHERE type = 'trigger' AND tbl_name <> 'conversations'
           AND sql IS NOT NULL AND instr(lower(sql), 'conversations') > 0
         ORDER BY name",
    )
    .fetch_all(&mut **tx)
    .await?;
    let views: Vec<(String, String)> = sqlx::query_as(
        "SELECT name, sql FROM sqlite_schema
         WHERE type = 'view' AND sql IS NOT NULL
           AND instr(lower(sql), 'conversations') > 0
         ORDER BY name",
    )
    .fetch_all(&mut **tx)
    .await?;
    for (object_type, objects) in [("TRIGGER", &cross_table_triggers), ("VIEW", &views)] {
        for (name, _) in objects {
            let quoted_name = format!("\"{}\"", name.replace('"', "\"\""));
            sqlx::raw_sql(sqlx::AssertSqlSafe(format!(
                "DROP {object_type} {quoted_name}"
            )))
            .execute(&mut **tx)
            .await?;
        }
    }
    Ok(SchemaDependencies {
        local_objects,
        views,
        cross_table_triggers,
    })
}

async fn restore_schema_dependencies(
    tx: &mut Transaction<'_, Sqlite>,
    dependencies: SchemaDependencies,
) -> DbResult<()> {
    for sql in dependencies.local_objects {
        sqlx::raw_sql(sqlx::AssertSqlSafe(sql))
            .execute(&mut **tx)
            .await?;
    }
    for (_, sql) in dependencies.views {
        sqlx::raw_sql(sqlx::AssertSqlSafe(sql))
            .execute(&mut **tx)
            .await?;
    }
    for (_, sql) in dependencies.cross_table_triggers {
        sqlx::raw_sql(sqlx::AssertSqlSafe(sql))
            .execute(&mut **tx)
            .await?;
    }
    Ok(())
}

async fn rebuild_conversations(tx: &mut Transaction<'_, Sqlite>) -> DbResult<()> {
    let table_sql: String = sqlx::query_scalar(
        "SELECT sql FROM sqlite_schema WHERE type = 'table' AND name = 'conversations'",
    )
    .fetch_one(&mut **tx)
    .await?;
    if !table_sql.contains("awaiting_commission_review_approval") {
        return Ok(());
    }
    let contracted_sql = table_sql.replacen("'awaiting_commission_review_approval',", "", 1);
    if contracted_sql == table_sql || contracted_sql.contains("awaiting_commission_review_approval")
    {
        return Err(DbError::Serialization(
            "migration 68 could not contract the conversations state_kind domain".to_string(),
        ));
    }
    let opening_paren = contracted_sql.find('(').ok_or_else(|| {
        DbError::Serialization("migration 68 found malformed conversations table SQL".to_string())
    })?;
    let table_body = contracted_sql.get(opening_paren..).ok_or_else(|| {
        DbError::Serialization("migration 68 found malformed UTF-8 table SQL".to_string())
    })?;
    let create_new_sql = format!("CREATE TABLE conversations_new {table_body}");
    let columns: Vec<String> =
        sqlx::query_scalar("SELECT name FROM pragma_table_info('conversations') ORDER BY cid")
            .fetch_all(&mut **tx)
            .await?;
    if columns.is_empty() {
        return Err(DbError::Serialization(
            "migration 68 found no conversations columns".to_string(),
        ));
    }
    let quoted_columns = columns
        .iter()
        .map(|column| format!("\"{}\"", column.replace('"', "\"\"")))
        .collect::<Vec<_>>()
        .join(", ");
    let copy_sql = format!(
        "INSERT INTO conversations_new ({quoted_columns}) SELECT {quoted_columns} FROM conversations"
    );
    let dependencies = detach_schema_dependencies(tx).await?;

    sqlx::raw_sql(sqlx::AssertSqlSafe(create_new_sql))
        .execute(&mut **tx)
        .await?;
    sqlx::raw_sql(sqlx::AssertSqlSafe(copy_sql))
        .execute(&mut **tx)
        .await?;
    sqlx::raw_sql(
        "DROP TABLE conversations; ALTER TABLE conversations_new RENAME TO conversations;",
    )
    .execute(&mut **tx)
    .await?;
    restore_schema_dependencies(tx, dependencies).await?;
    let violation: Option<(String, i64, String, i64)> = sqlx::query_as("PRAGMA foreign_key_check")
        .fetch_optional(&mut **tx)
        .await?;
    if let Some((table, rowid, parent, foreign_key)) = violation {
        return Err(DbError::Serialization(format!(
            "migration 68 foreign key check failed: table={table} rowid={rowid} parent={parent} foreign_key={foreign_key}"
        )));
    }
    Ok(())
}

fn retired_tail_identity(
    conversation_id: &str,
    result_message_id: &str,
    result: MessageContent,
    assistant: MessageContent,
) -> Option<String> {
    let MessageContent::Tool(result) = result else {
        return None;
    };
    if !result.is_error
        || result.content() != "commission_review is unavailable because the capability was retired"
    {
        return None;
    }
    let MessageContent::Agent(assistant) = assistant else {
        return None;
    };
    let matching_calls = assistant
        .iter()
        .filter(|block| {
            matches!(
                block,
                ContentBlock::ToolUse { id, name, .. }
                    if id.as_str() == result.tool_use_id && name == "commission_review"
            )
        })
        .count();
    (matching_calls == 1
        && result_message_id == recovery_result_id(conversation_id, &result.tool_use_id))
    .then_some(result.tool_use_id)
}

async fn backfill_current_retired_tails(tx: &mut Transaction<'_, Sqlite>) -> DbResult<()> {
    let rows = sqlx::query(
        "SELECT tail.conversation_id,
                tail.message_id AS result_message_id,
                tail.content AS result_content,
                assistant.message_type AS assistant_type,
                assistant.content AS assistant_content
         FROM messages tail
         JOIN messages assistant
           ON assistant.conversation_id = tail.conversation_id
          AND assistant.sequence_id = tail.sequence_id - 1
         WHERE tail.message_type = 'tool'
           AND tail.sequence_id = (
               SELECT MAX(candidate.sequence_id)
               FROM messages candidate
               WHERE candidate.conversation_id = tail.conversation_id
           )",
    )
    .fetch_all(&mut **tx)
    .await?;
    for row in rows {
        let conversation_id: String = row.get("conversation_id");
        let result_message_id: String = row.get("result_message_id");
        let Ok(result_value) = serde_json::from_str(&row.get::<String, _>("result_content")) else {
            continue;
        };
        let Ok(result) = MessageContent::from_stored_json(MessageType::Tool, result_value) else {
            continue;
        };
        let assistant_type: String = row.get("assistant_type");
        let Ok(assistant_type) =
            serde_json::from_value::<MessageType>(serde_json::Value::String(assistant_type))
        else {
            continue;
        };
        let Ok(assistant_value) = serde_json::from_str(&row.get::<String, _>("assistant_content"))
        else {
            continue;
        };
        let Ok(assistant) = MessageContent::from_stored_json(assistant_type, assistant_value)
        else {
            continue;
        };
        if retired_tail_identity(&conversation_id, &result_message_id, result, assistant).is_some()
        {
            sqlx::query(
                "INSERT OR IGNORE INTO conversation_recovery_settlements (
                     conversation_id, terminal_message_id, reason
                 ) VALUES (?1, ?2, 'retired_tool_call')",
            )
            .bind(conversation_id)
            .bind(result_message_id)
            .execute(&mut **tx)
            .await?;
        }
    }
    Ok(())
}

pub(super) async fn backfill_settlements(
    pool: &SqlitePool,
    version: u32,
    name: &str,
) -> DbResult<()> {
    let mut tx = pool.begin().await?;
    sqlx::raw_sql(RECOVERY_SETTLEMENT_SCHEMA)
        .execute(&mut *tx)
        .await?;
    backfill_current_retired_tails(&mut tx).await?;
    sqlx::query("INSERT INTO _migrations (version, name) VALUES (?1, ?2)")
        .bind(version)
        .bind(name)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(())
}

pub(super) async fn run(pool: &SqlitePool, version: u32, name: &str) -> DbResult<()> {
    let mut connection = pool.acquire().await?;
    sqlx::query("PRAGMA foreign_keys = OFF")
        .execute(&mut *connection)
        .await?;
    let migration_result = async {
        let mut tx = connection.begin().await?;
        recover_pending_reviews(&mut tx).await?;
        rebuild_conversations(&mut tx).await?;
        sqlx::query("INSERT INTO _migrations (version, name) VALUES (?1, ?2)")
            .bind(version)
            .bind(name)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok::<(), DbError>(())
    }
    .await;
    let restore_result = sqlx::query("PRAGMA foreign_keys = ON")
        .execute(&mut *connection)
        .await;
    migration_result?;
    restore_result?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use sqlx::sqlite::SqlitePoolOptions;

    use super::*;

    const LEGACY_CONVERSATIONS_TABLE: &str = r#"
        CREATE TABLE conversations (
            id TEXT PRIMARY KEY,
            slug TEXT UNIQUE,
            parent_conversation_id TEXT,
            user_initiated BOOLEAN NOT NULL,
            state TEXT NOT NULL DEFAULT '{"type":"idle"}',
            state_kind TEXT NOT NULL DEFAULT 'idle'
                CHECK (state_kind IN (
                    'idle', 'llm_requesting', 'tool_executing', 'cancelling_tool',
                    'awaiting_sub_agents', 'cancelling_sub_agents', 'error',
                    'awaiting_continuation', 'recoverable_continuation_failure',
                    'awaiting_recovery', 'awaiting_task_approval', 'awaiting_user_response',
                    'awaiting_commission_review_approval', 'context_exhausted', 'handed_off',
                    'terminal', 'completed', 'failed', 'provisioning', 'creation_failed',
                    'creation_cancelled', 'seeded_llm_requesting'
                )),
            state_updated_at TEXT NOT NULL,
            created_at TEXT NOT NULL,
            updated_at TEXT NOT NULL,
            archived BOOLEAN NOT NULL DEFAULT 0,
            model TEXT,
            project_id TEXT REFERENCES projects(id),
            title TEXT,
            desired_base_branch TEXT,
            seed_parent_id TEXT,
            seed_label TEXT,
            steering_queue TEXT NOT NULL DEFAULT '[]',
            continued_in_conv_id TEXT REFERENCES conversations(id),
            chain_name TEXT,
            llm_language TEXT NOT NULL DEFAULT 'phoenix-native',
            spawned_from_conversation_id TEXT,
            cm_kind TEXT,
            cm_task_id TEXT,
            cm_task_title TEXT,
            cm_next_taskmd_id_hint TEXT,
            clear_watermark INTEGER NOT NULL DEFAULT 0,
            transcript_generation INTEGER NOT NULL DEFAULT 1,
            runtime_role TEXT NOT NULL DEFAULT 'user'
                CHECK (runtime_role IN ('user', 'sub_agent', 'coordinator')),
            work_scope_id TEXT REFERENCES work_scopes(id),
            sub_agent_cwd_override TEXT,
            coordinator_head INTEGER NOT NULL DEFAULT 0 CHECK (coordinator_head IN (0, 1)),
            effort TEXT CHECK (effort IS NULL OR effort IN ('none', 'minimal', 'low', 'medium', 'high', 'xhigh', 'max')),
            service_tier TEXT NOT NULL DEFAULT 'standard' CHECK (service_tier IN ('standard', 'fast')),
            FOREIGN KEY (parent_conversation_id) REFERENCES conversations(id) ON DELETE CASCADE
        );
    "#;

    const PENDING_STATE: &str = r#"{
        "type":"awaiting_commission_review_approval",
        "tool_use_id":"tool-review",
        "request":{"brief":"Review it","focus":"correctness"},
        "scope":{
            "kind":"committed_branch_diff",
            "repo_root":"/repo",
            "base":"origin/main",
            "head":"HEAD",
            "approved_head":null,
            "approved_base":"main",
            "dirty":false,
            "changed_files":1,
            "insertions":2,
            "deletions":1
        },
        "assistant_message":{
            "message_id":"assistant-review",
            "content":[{
                "type":"tool_use",
                "id":"tool-review",
                "name":"commission_review",
                "input":{"brief":"Review it","focus":"correctness"}
            }],
            "usage":{"input_tokens":12,"output_tokens":3},
            "display_data":{"retry_count":1},
            "created_at":"2026-01-01T00:00:01Z"
        }
    }"#;

    async fn conversation_columns(
        pool: &SqlitePool,
    ) -> Vec<(String, String, i64, Option<String>, i64)> {
        sqlx::query("PRAGMA table_info(conversations)")
            .fetch_all(pool)
            .await
            .unwrap()
            .into_iter()
            .map(|row| {
                (
                    row.get("name"),
                    row.get("type"),
                    row.get("notnull"),
                    row.get("dflt_value"),
                    row.get("pk"),
                )
            })
            .collect()
    }

    async fn legacy_pool() -> SqlitePool {
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        sqlx::raw_sql(
            r"
            PRAGMA foreign_keys = ON;
            CREATE TABLE projects (id TEXT PRIMARY KEY);
            CREATE TABLE work_scopes (id TEXT PRIMARY KEY);
            CREATE TABLE git_repositories (id TEXT PRIMARY KEY);
            CREATE TABLE _migrations (
                version INTEGER PRIMARY KEY,
                name TEXT NOT NULL,
                applied_at TEXT NOT NULL DEFAULT (datetime('now'))
            );
            ",
        )
        .execute(&pool)
        .await
        .unwrap();

        sqlx::raw_sql(LEGACY_CONVERSATIONS_TABLE)
            .execute(&pool)
            .await
            .unwrap();
        sqlx::raw_sql(
            r"
            CREATE INDEX idx_conversations_slug ON conversations(slug);
            CREATE INDEX idx_conversations_state_kind ON conversations(state_kind);
            CREATE TRIGGER conversations_touch_updated
            AFTER UPDATE ON conversations
            BEGIN
                SELECT NEW.updated_at;
            END;
            CREATE TABLE messages (
                message_id TEXT PRIMARY KEY,
                conversation_id TEXT NOT NULL REFERENCES conversations(id) ON DELETE CASCADE,
                sequence_id INTEGER NOT NULL,
                message_type TEXT NOT NULL,
                content TEXT NOT NULL,
                display_data TEXT,
                usage_data TEXT,
                created_at TEXT NOT NULL
            );
            CREATE UNIQUE INDEX messages_conversation_sequence
                ON messages(conversation_id, sequence_id);
            CREATE UNIQUE INDEX idx_messages_conversation_message
                ON messages(conversation_id, message_id);
            ",
        )
        .execute(&pool)
        .await
        .unwrap();
        pool
    }

    async fn insert_pending(pool: &SqlitePool, state: &str) {
        sqlx::query(
            "INSERT INTO conversations (
                 id, slug, user_initiated, state, state_kind, state_updated_at,
                 created_at, updated_at
             ) VALUES (
                 'pending', 'pending', 1, ?1,
                 'awaiting_commission_review_approval',
                 '2026-01-01T00:00:01Z', '2026-01-01T00:00:00Z',
                 '2026-01-01T00:00:01Z'
             )",
        )
        .bind(state)
        .execute(pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO messages (
                 message_id, conversation_id, sequence_id, message_type, content, created_at
             ) VALUES ('prior', 'pending', 4, 'user', '{\"text\":\"review this\"}', '2026-01-01T00:00:00Z')",
        )
        .execute(pool)
        .await
        .unwrap();
    }

    async fn run_migration(pool: &SqlitePool) -> DbResult<()> {
        run(pool, 68, "retire_commission_review_approvals").await
    }

    #[tokio::test]
    async fn pending_approval_decodes_and_becomes_error_paired_idle_transcript() {
        let pool = legacy_pool().await;
        insert_pending(&pool, PENDING_STATE).await;

        run_migration(&pool).await.unwrap();

        let state: (String, String) =
            sqlx::query_as("SELECT state, state_kind FROM conversations WHERE id = 'pending'")
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(state, (r#"{"type":"idle"}"#.into(), "idle".into()));
        let messages: Vec<(i64, String, String, String)> = sqlx::query_as(
            "SELECT sequence_id, message_id, message_type, content
             FROM messages WHERE conversation_id = 'pending' ORDER BY sequence_id",
        )
        .fetch_all(&pool)
        .await
        .unwrap();
        assert_eq!(messages.len(), 3);
        assert_eq!(
            (
                messages[1].0,
                messages[1].1.as_str(),
                messages[1].2.as_str()
            ),
            (5, "assistant-review", "agent")
        );
        assert_eq!(
            (
                messages[2].0,
                messages[2].1.as_str(),
                messages[2].2.as_str()
            ),
            (
                6,
                recovery_result_id("pending", "tool-review").as_str(),
                "tool"
            )
        );
        let result: serde_json::Value = serde_json::from_str(&messages[2].3).unwrap();
        assert_eq!(result["tool_use_id"], "tool-review");
        assert_eq!(result["is_error"], true);
        assert!(result["content"].as_str().unwrap().contains("retired"));
        let settlement: (String, String) = sqlx::query_as(
            "SELECT terminal_message_id, reason
             FROM conversation_recovery_settlements
             WHERE conversation_id = 'pending'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(settlement.0, recovery_result_id("pending", "tool-review"));
        assert_eq!(settlement.1, "retired_tool_call");
        assert_eq!(
            sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM _migrations WHERE version = 68")
                .fetch_one(&pool)
                .await
                .unwrap(),
            1
        );
        let objects: Vec<String> = sqlx::query_scalar(
            "SELECT name FROM sqlite_schema
             WHERE tbl_name = 'conversations' AND type IN ('index', 'trigger')",
        )
        .fetch_all(&pool)
        .await
        .unwrap();
        assert!(objects.iter().any(|name| name == "idx_conversations_slug"));
        assert!(objects
            .iter()
            .any(|name| name == "idx_conversations_state_kind"));
        assert!(objects
            .iter()
            .any(|name| name == "conversations_touch_updated"));
    }

    #[tokio::test]
    async fn repeated_tool_use_id_in_historical_turn_is_preserved() {
        let pool = legacy_pool().await;
        insert_pending(&pool, PENDING_STATE).await;
        sqlx::raw_sql(
            "CREATE TABLE message_child_fixture (
                 message_id TEXT PRIMARY KEY REFERENCES messages(message_id) ON DELETE CASCADE,
                 value TEXT NOT NULL
             );",
        )
        .execute(&pool)
        .await
        .unwrap();
        let historical_assistant = MessageContent::agent(vec![ContentBlock::ToolUse {
            id: "tool-review".to_string(),
            name: "commission_review".to_string(),
            input: serde_json::json!({"brief": "historical"}),
        }]);
        let pending_assistant = MessageContent::agent(vec![ContentBlock::ToolUse {
            id: "tool-review".to_string(),
            name: "commission_review".to_string(),
            input: serde_json::json!({"brief": "Review it", "focus": "correctness"}),
        }]);
        for (message_id, sequence_id, content) in [
            ("historical-assistant", 1, historical_assistant),
            (
                "historical-result",
                2,
                MessageContent::tool("tool-review", "historical result", false),
            ),
            ("assistant-review", 5, pending_assistant),
            (
                "pending-result",
                6,
                MessageContent::tool("tool-review", "partial pending result", false),
            ),
        ] {
            let content_json = serde_json::to_string(&content.to_stored_json()).unwrap();
            sqlx::query(
                "INSERT INTO messages (
                     message_id, conversation_id, sequence_id, message_type, content, created_at
                 ) VALUES (?1, 'pending', ?2, ?3, ?4, '2026-01-01T00:00:00Z')",
            )
            .bind(message_id)
            .bind(sequence_id)
            .bind(content.message_type().to_string())
            .bind(content_json)
            .execute(&pool)
            .await
            .unwrap();
        }
        sqlx::query(
            "INSERT INTO message_child_fixture (message_id, value)
             VALUES ('historical-result', 'preserve me')",
        )
        .execute(&pool)
        .await
        .unwrap();

        run_migration(&pool).await.unwrap();

        let historical: Vec<String> = sqlx::query_scalar(
            "SELECT message_id FROM messages
             WHERE conversation_id = 'pending' AND sequence_id IN (1, 2)
             ORDER BY sequence_id",
        )
        .fetch_all(&pool)
        .await
        .unwrap();
        assert_eq!(historical, ["historical-assistant", "historical-result"]);
        assert_eq!(
            sqlx::query_scalar::<_, String>(
                "SELECT value FROM message_child_fixture WHERE message_id = 'historical-result'",
            )
            .fetch_one(&pool)
            .await
            .unwrap(),
            "preserve me"
        );
        assert_eq!(
            sqlx::query_scalar::<_, i64>(
                "SELECT COUNT(*) FROM messages WHERE message_id = 'pending-result'",
            )
            .fetch_one(&pool)
            .await
            .unwrap(),
            0
        );
    }

    #[tokio::test]
    async fn malformed_pending_state_aborts_without_fabricating_transcript() {
        let pool = legacy_pool().await;
        insert_pending(
            &pool,
            r#"{"type":"awaiting_commission_review_approval","tool_use_id":7}"#,
        )
        .await;

        let error = run_migration(&pool).await.unwrap_err();
        assert!(error
            .to_string()
            .contains("cannot decode pending commission review state"));
        assert_eq!(
            sqlx::query_scalar::<_, String>(
                "SELECT state_kind FROM conversations WHERE id = 'pending'",
            )
            .fetch_one(&pool)
            .await
            .unwrap(),
            "awaiting_commission_review_approval"
        );
        assert_eq!(
            sqlx::query_scalar::<_, i64>(
                "SELECT COUNT(*) FROM messages WHERE conversation_id = 'pending'",
            )
            .fetch_one(&pool)
            .await
            .unwrap(),
            1
        );
        assert_eq!(
            sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM _migrations WHERE version = 68")
                .fetch_one(&pool)
                .await
                .unwrap(),
            0
        );
    }

    #[tokio::test]
    async fn only_result_after_materialized_assistant_is_replaced_in_order() {
        let pool = legacy_pool().await;
        insert_pending(&pool, PENDING_STATE).await;
        for (id, sequence, message_type, content) in [
            (
                "assistant-review",
                7,
                "agent",
                r#"[{"type":"tool_use","id":"tool-review","name":"commission_review","input":{}}]"#,
            ),
            (
                "stale-success",
                6,
                "tool",
                r#"{"tool_use_id":"tool-review","content":"looks good","is_error":false}"#,
            ),
            (
                "stale-error",
                8,
                "tool",
                r#"{"tool_use_id":"tool-review","content":"old error","is_error":true}"#,
            ),
        ] {
            sqlx::query(
                "INSERT INTO messages (
                     message_id, conversation_id, sequence_id, message_type, content, created_at
                 ) VALUES (?1, 'pending', ?2, ?3, ?4, '2026-01-01T00:00:02Z')",
            )
            .bind(id)
            .bind(sequence)
            .bind(message_type)
            .bind(content)
            .execute(&pool)
            .await
            .unwrap();
        }

        run_migration(&pool).await.unwrap();

        let rows: Vec<(i64, String, String)> = sqlx::query_as(
            "SELECT sequence_id, message_id, content FROM messages
             WHERE conversation_id = 'pending' ORDER BY sequence_id",
        )
        .fetch_all(&pool)
        .await
        .unwrap();
        assert_eq!(rows.len(), 4);
        assert_eq!((rows[1].0, rows[1].1.as_str()), (6, "stale-success"));
        assert_eq!((rows[2].0, rows[2].1.as_str()), (7, "assistant-review"));
        assert_eq!(
            (rows[3].0, rows[3].1.as_str()),
            (8, recovery_result_id("pending", "tool-review").as_str())
        );
        let result: serde_json::Value = serde_json::from_str(&rows[3].2).unwrap();
        assert_eq!(result["is_error"], true);
        assert_ne!(result["content"], "looks good");
    }

    #[tokio::test]
    async fn migration_068_preserves_preexisting_historical_close_snapshot() {
        let pool = legacy_pool().await;
        insert_pending(&pool, PENDING_STATE).await;
        sqlx::raw_sql(
            r"
            CREATE TABLE close_attempts (
                attempt_id TEXT PRIMARY KEY,
                root_conversation_id TEXT NOT NULL,
                status TEXT NOT NULL
            );
            CREATE TABLE close_attempt_members (
                attempt_id TEXT NOT NULL REFERENCES close_attempts(attempt_id) ON DELETE CASCADE,
                conversation_id TEXT NOT NULL REFERENCES conversations(id) ON DELETE CASCADE,
                member_ordinal INTEGER NOT NULL,
                role TEXT NOT NULL,
                captured_state_kind TEXT NOT NULL CHECK (captured_state_kind IN (
                    'idle', 'llm_requesting', 'tool_executing', 'cancelling_tool',
                    'awaiting_sub_agents', 'cancelling_sub_agents', 'error',
                    'awaiting_continuation', 'recoverable_continuation_failure',
                    'awaiting_recovery', 'awaiting_task_approval', 'awaiting_user_response',
                    'awaiting_commission_review_approval', 'context_exhausted', 'handed_off',
                    'terminal', 'completed', 'failed', 'provisioning', 'creation_failed',
                    'creation_cancelled', 'seeded_llm_requesting'
                )),
                PRIMARY KEY (attempt_id, conversation_id)
            );
            INSERT INTO close_attempts VALUES ('historical-attempt', 'pending', 'active');
            INSERT INTO close_attempt_members VALUES (
                'historical-attempt', 'pending', 0, 'root_latest',
                'awaiting_commission_review_approval'
            );
            ",
        )
        .execute(&pool)
        .await
        .unwrap();

        run_migration(&pool).await.unwrap();

        let captured: String = sqlx::query_scalar(
            "SELECT captured_state_kind FROM close_attempt_members
             WHERE attempt_id = 'historical-attempt' AND conversation_id = 'pending'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(captured, "awaiting_commission_review_approval");
        assert_eq!(
            phoenix_core::domain::close::CapturedConversationStateKind::from_db_str(&captured),
            Some(
                phoenix_core::domain::close::CapturedConversationStateKind::HistoricalAwaitingCommissionReviewApproval
            )
        );
    }

    #[tokio::test]
    async fn migration_069_backfills_tail_settlement_for_already_migrated_database() {
        let pool = legacy_pool().await;
        insert_pending(&pool, PENDING_STATE).await;
        run_migration(&pool).await.unwrap();
        sqlx::raw_sql("DROP TABLE conversation_recovery_settlements;")
            .execute(&pool)
            .await
            .unwrap();

        backfill_settlements(&pool, 69, "settle_retired_tool_recovery")
            .await
            .unwrap();

        let settlement: (String, String) = sqlx::query_as(
            "SELECT terminal_message_id, reason
             FROM conversation_recovery_settlements
             WHERE conversation_id = 'pending'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(settlement.0, recovery_result_id("pending", "tool-review"));
        assert_eq!(settlement.1, "retired_tool_call");
    }

    #[tokio::test]
    async fn migration_069_ignores_malformed_and_lookalike_unrelated_tails() {
        let pool = legacy_pool().await;
        for id in ["other", "malformed"] {
            sqlx::query(
                "INSERT INTO conversations (
                     id, slug, user_initiated, state, state_kind, state_updated_at,
                     created_at, updated_at
                 ) VALUES (?1, ?1, 1, '{\"type\":\"idle\"}', 'idle',
                           '2026-01-01', '2026-01-01', '2026-01-01')",
            )
            .bind(id)
            .execute(&pool)
            .await
            .unwrap();
        }
        sqlx::raw_sql(
            r#"
            INSERT INTO messages VALUES (
                'assistant-other', 'other', 1, 'agent',
                '[{"type":"tool_use","id":"other-tool","name":"commission_review","input":{}}]',
                NULL, NULL, '2026-01-01'
            );
            INSERT INTO messages VALUES (
                'lookalike-result', 'other', 2, 'tool',
                '{"tool_use_id":"other-tool","content":"commission_review is unavailable because the capability was retired","is_error":true}',
                NULL, NULL, '2026-01-01'
            );
            INSERT INTO messages VALUES (
                'assistant-malformed', 'malformed', 1, 'agent',
                '[{"type":"tool_use","id":"bad-tool","name":"think","input":{}}]',
                NULL, NULL, '2026-01-01'
            );
            INSERT INTO messages VALUES (
                'result-malformed', 'malformed', 2, 'tool',
                'not-json', NULL, NULL, '2026-01-01'
            );
            "#,
        )
        .execute(&pool)
        .await
        .unwrap();

        backfill_settlements(&pool, 69, "settle_retired_tool_recovery")
            .await
            .unwrap();

        assert_eq!(
            sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM conversation_recovery_settlements")
                .fetch_one(&pool)
                .await
                .unwrap(),
            0
        );
    }

    #[tokio::test]
    async fn upgraded_schema_matches_fresh_conversation_columns() {
        let upgraded = legacy_pool().await;
        run_migration(&upgraded).await.unwrap();
        sqlx::raw_sql(
            "CREATE TABLE product_conversations (
                 id TEXT PRIMARY KEY CHECK (typeof(id) = 'text' AND id <> ''),
                 kind TEXT NOT NULL CHECK (kind IN ('ordinary', 'coordinator')),
                 ordinary_lifecycle TEXT CHECK (
                     (kind = 'ordinary' AND ordinary_lifecycle IN ('open', 'history'))
                     OR (kind = 'coordinator' AND ordinary_lifecycle IS NULL)
                 )
             );
             ALTER TABLE conversations ADD COLUMN product_conversation_id TEXT
                 REFERENCES product_conversations(id) ON DELETE CASCADE;
             ALTER TABLE conversations DROP COLUMN chain_name;
             ALTER TABLE conversations ADD COLUMN name_revision INTEGER NOT NULL DEFAULT 0
                 CHECK (typeof(name_revision) = 'integer' AND name_revision >= 0);
             ALTER TABLE conversations ADD COLUMN access_plan TEXT
                 CHECK (access_plan IS NULL OR length(trim(access_plan)) > 0);",
        )
        .execute(&upgraded)
        .await
        .unwrap();
        let fresh = crate::Database::open_in_memory().await.unwrap();

        assert_eq!(
            conversation_columns(&upgraded).await,
            conversation_columns(fresh.pool()).await
        );
        let fresh_sql: String = sqlx::query_scalar(
            "SELECT sql FROM sqlite_schema WHERE type = 'table' AND name = 'conversations'",
        )
        .fetch_one(fresh.pool())
        .await
        .unwrap();
        let upgraded_sql: String = sqlx::query_scalar(
            "SELECT sql FROM sqlite_schema WHERE type = 'table' AND name = 'conversations'",
        )
        .fetch_one(&upgraded)
        .await
        .unwrap();
        for allowed in [
            "creation_failed",
            "creation_cancelled",
            "seeded_llm_requesting",
            "sub_agent",
            "coordinator",
            "fast",
        ] {
            assert!(fresh_sql.contains(allowed));
            assert!(upgraded_sql.contains(allowed));
        }
    }

    #[tokio::test]
    async fn upgraded_schema_rejects_retired_state_kind() {
        let pool = legacy_pool().await;
        run_migration(&pool).await.unwrap();

        let table_sql: String = sqlx::query_scalar(
            "SELECT sql FROM sqlite_schema WHERE type = 'table' AND name = 'conversations'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert!(!table_sql.contains("awaiting_commission_review_approval"));
        let error = sqlx::query(
            "INSERT INTO conversations (
                 id, slug, user_initiated, state, state_kind, state_updated_at,
                 created_at, updated_at
             ) VALUES (
                 'retired', 'retired', 1, '{\"type\":\"idle\"}',
                 'awaiting_commission_review_approval', '2026-01-01',
                 '2026-01-01', '2026-01-01'
             )",
        )
        .execute(&pool)
        .await
        .unwrap_err();
        assert!(error.to_string().contains("CHECK constraint failed"));
    }
}
