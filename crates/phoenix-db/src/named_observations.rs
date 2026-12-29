//! Explicit opt-in provisions one named product; no
//! default migration creates these tables.

use phoenix_core::domain::product_conversation::ProductConversationId;
use phoenix_core::domain::sm_event::{
    PreparedDirectTurnPayload, SubmittedDirectTurnExpansionPolicy,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sqlx::{Row, Sqlite, Transaction};

use crate::{
    named_coordinators::fence_named_coordinator_admission_tx,
    product_conversation_read::require_no_pending_named_opening_tx,
    workflow::direct_turn::qualify_direct_message_id, Database, DbError, DbResult, InputOrigin,
    MessageContent,
};

const MAX_REFERENCES: i64 = 32;
const MAX_VERSIONS_PER_REFERENCE: i64 = 16;
const MAX_CORRECTIONS_PER_VERSION: i64 = 16;
const MAX_CORRECTION_BYTES: usize = 2048;
const MAX_ARCHIVE_ID_BYTES: usize = 256;
const MAX_ARCHIVE_LABEL_BYTES: usize = 256;
const MAX_ARCHIVE_TEXT_BYTES: usize = 4096;

/// The exact archive coordinates that identify one observation in a product.
#[derive(Debug, Clone, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ArchiveReference {
    pub occurrence_id: String,
    pub artifact_id: String,
    pub turn_id: String,
}

impl ArchiveReference {
    fn validate(&self) -> DbResult<()> {
        for id in [&self.occurrence_id, &self.artifact_id, &self.turn_id] {
            validate_archive_id(id)?;
        }
        Ok(())
    }

    fn archive_ref(&self, revision: &str) -> String {
        format!(
            "{}/{}/{revision}/{}",
            self.occurrence_id, self.artifact_id, self.turn_id
        )
    }
}

/// One current speaker-attributed passage, validated by the host. Never
/// construct this from model-supplied tool arguments.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArchiveWitness {
    pub occurrence_id: String,
    pub artifact_id: String,
    pub revision: String,
    pub turn_id: String,
    pub speaker: String,
    pub text: String,
    /// Provider label, not an attribution or a claim.
    pub title: String,
}

impl ArchiveWitness {
    fn verified_reference(&self) -> DbResult<ArchiveReference> {
        let reference = ArchiveReference {
            occurrence_id: self.occurrence_id.clone(),
            artifact_id: self.artifact_id.clone(),
            turn_id: self.turn_id.clone(),
        };
        reference.validate()?;
        validate_archive_id(&self.revision)?;
        if [&self.speaker, &self.title].into_iter().any(|label| {
            label.trim().is_empty()
                || label.len() > MAX_ARCHIVE_LABEL_BYTES
                || label.chars().any(char::is_control)
        }) || !valid_text(&self.text, MAX_ARCHIVE_TEXT_BYTES)
        {
            return Err(rejected("invalid archive attribution, title, or text"));
        }
        Ok(reference)
    }
}

/// Bound to one materialized, active named-coordinator owner turn. A caller
/// must supply the runtime's turn ID, never a turn ID proposed by the model.
#[derive(Debug, PartialEq, Eq)]
pub struct ExperimentScope {
    product: ProductConversationId,
    transcript: String,
    turn_id: i64,
    generation: i64,
    canonical_message_id: String,
}

impl ExperimentScope {
    /// The exact generation captured by the host when it selected the tool.
    #[must_use]
    pub fn matches_dispatch_generation(&self, expected: u64) -> bool {
        u64::try_from(self.generation).ok() == Some(expected)
    }
}

impl Database {
    /// Explicitly enroll one named trial product without resetting its observations.
    ///
    /// # Errors
    /// Rejects unnamed/Ember products, a second product, or database errors.
    pub async fn named_observation_initialize(
        &self,
        product: &ProductConversationId,
        archive_namespace: &str,
        reader_name: &str,
    ) -> DbResult<()> {
        validate_archive_id(archive_namespace)?;
        validate_archive_id(reader_name)?;
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let named: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM coordinator_identities i
             JOIN product_conversations p ON p.id = i.product_conversation_id
             WHERE p.id = ?1 AND p.kind = 'coordinator' AND i.name <> 'ember')",
        )
        .bind(product.as_str())
        .fetch_one(&mut *tx)
        .await?;
        if !named {
            return Err(rejected(
                "provisioning requires a named coordinator product",
            ));
        }
        sqlx::raw_sql(
            "CREATE TABLE IF NOT EXISTS named_observation_source (
                 singleton INTEGER PRIMARY KEY CHECK (singleton = 1),
                 product_id TEXT NOT NULL UNIQUE REFERENCES product_conversations(id) ON DELETE CASCADE,
                 archive_namespace TEXT NOT NULL,
                 reader_name TEXT NOT NULL
             ) STRICT;
             CREATE TABLE IF NOT EXISTS named_observation_reference (
                 id INTEGER PRIMARY KEY,
                 product_id TEXT NOT NULL REFERENCES named_observation_source(product_id) ON DELETE CASCADE,
                 occurrence_id TEXT NOT NULL CHECK (length(CAST(occurrence_id AS BLOB)) BETWEEN 1 AND 256),
                 artifact_id TEXT NOT NULL CHECK (length(CAST(artifact_id AS BLOB)) BETWEEN 1 AND 256),
                 turn_id TEXT NOT NULL CHECK (length(CAST(turn_id AS BLOB)) BETWEEN 1 AND 256),
                 UNIQUE (product_id, occurrence_id, artifact_id, turn_id)
             ) STRICT;
             CREATE TABLE IF NOT EXISTS named_observation_version (
                 id INTEGER PRIMARY KEY,
                 reference_id INTEGER NOT NULL REFERENCES named_observation_reference(id) ON DELETE CASCADE,
                 revision TEXT NOT NULL CHECK (length(CAST(revision AS BLOB)) BETWEEN 1 AND 256),
                 title TEXT NOT NULL CHECK (length(CAST(title AS BLOB)) BETWEEN 1 AND 256),
                 speaker TEXT NOT NULL CHECK (length(CAST(speaker AS BLOB)) BETWEEN 1 AND 256),
                 archive_text TEXT NOT NULL CHECK (length(CAST(archive_text AS BLOB)) BETWEEN 1 AND 4096),
                 superseded INTEGER NOT NULL DEFAULT 0 CHECK (superseded IN (0, 1)),
                 UNIQUE (reference_id, revision)
             ) STRICT;
             CREATE INDEX IF NOT EXISTS named_observation_version_order
                 ON named_observation_version(reference_id, id DESC);
             CREATE UNIQUE INDEX IF NOT EXISTS named_observation_active_version
                 ON named_observation_version(reference_id) WHERE superseded = 0;
             CREATE TABLE IF NOT EXISTS named_observation_correction (
                 version_id INTEGER NOT NULL REFERENCES named_observation_version(id) ON DELETE CASCADE,
                 evidence_turn_id INTEGER NOT NULL REFERENCES durable_turns(turn_id) ON DELETE RESTRICT,
                 evidence_message_id TEXT NOT NULL REFERENCES messages(message_id) ON DELETE RESTRICT,
                 PRIMARY KEY (version_id, evidence_turn_id)
             ) STRICT;",
        )
        .execute(&mut *tx)
        .await?;
        sqlx::query(
            "INSERT INTO named_observation_source (singleton, product_id, archive_namespace, reader_name)
             VALUES (1, ?1, ?2, ?3) ON CONFLICT (singleton) DO NOTHING",
        )
        .bind(product.as_str())
        .bind(archive_namespace)
        .bind(reader_name)
        .execute(&mut *tx)
        .await?;
        let same: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM named_observation_source
              WHERE product_id = ?1 AND archive_namespace = ?2 AND reader_name = ?3)",
        )
        .bind(product.as_str())
        .bind(archive_namespace)
        .bind(reader_name)
        .fetch_one(&mut *tx)
        .await?;
        if !same {
            return Err(rejected(
                "existing trial uses a different product or archive reader",
            ));
        }
        tx.commit().await?;
        Ok(())
    }

    /// Bind the runtime turn ID to its exact committed literal owner message.
    ///
    /// # Errors
    /// Rejects non-trial products, stale heads, non-owner/non-literal input,
    /// unmaterialized or inactive turns, and database errors.
    pub async fn named_observation_active_scope(
        &self,
        product: &ProductConversationId,
        transcript: &str,
        turn_id: u64,
    ) -> DbResult<ExperimentScope> {
        let turn_id = i64::try_from(turn_id).map_err(|_| rejected("invalid runtime turn ID"))?;
        let mut tx = self.pool.begin().await?;
        let (scope, _) = active_owner(&mut tx, product, transcript, turn_id).await?;
        tx.commit().await?;
        Ok(scope)
    }

    /// List the current descriptor for each enrolled reference, without claim text.
    ///
    /// # Errors
    /// Rejects stale scope or database errors.
    pub async fn named_observation_list(&self, scope: &ExperimentScope) -> DbResult<Value> {
        let mut tx = self.pool.begin().await?;
        recheck_scope(&mut tx, scope).await?;
        let rows = sqlx::query(
            "SELECT r.occurrence_id, r.artifact_id, r.turn_id, v.title,
                    CASE WHEN v.superseded = 1 THEN 'superseded'
                         WHEN EXISTS (SELECT 1 FROM named_observation_correction c
                                      WHERE c.version_id = v.id) THEN 'corrected'
                         ELSE 'observed' END AS state
             FROM named_observation_reference r
             JOIN named_observation_version v ON v.id = (
                 SELECT id FROM named_observation_version
                 WHERE reference_id = r.id ORDER BY id DESC LIMIT 1
             )
             WHERE r.product_id = ?1
             ORDER BY r.occurrence_id, r.artifact_id, r.turn_id LIMIT ?2",
        )
        .bind(scope.product.as_str())
        .bind(MAX_REFERENCES)
        .fetch_all(&mut *tx)
        .await?;
        let mut observations = Vec::with_capacity(rows.len());
        for row in rows {
            observations.push(json!({
                "reference": ArchiveReference {
                    occurrence_id: row.try_get("occurrence_id")?,
                    artifact_id: row.try_get("artifact_id")?,
                    turn_id: row.try_get("turn_id")?,
                },
                "title": row.try_get::<String, _>("title")?,
                "state": row.try_get::<String, _>("state")?,
            }));
        }
        tx.commit().await?;
        Ok(json!({"observations": observations}))
    }

    /// Enroll a host-verified reference or begin an uncorrected observation for
    /// a never-observed revision. Previously superseded revisions stay superseded.
    ///
    /// # Errors
    /// Rejects stale scope, invalid witnesses, full history, or database errors.
    pub async fn named_observation_observe(
        &self,
        scope: &ExperimentScope,
        archive: &ArchiveWitness,
    ) -> DbResult<Value> {
        let reference = archive.verified_reference()?;
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        recheck_scope(&mut tx, scope).await?;
        let reference_id = match verify_current(&mut tx, scope, &reference, archive).await? {
            None => insert_reference(&mut tx, &scope.product, &reference).await?,
            Some(version) if !version.superseded => {
                let value = stored_view(&mut tx, scope, &reference, archive, version.id).await?;
                tx.commit().await?;
                return Ok(value);
            }
            Some(version) => {
                let (count, seen): (i64, bool) = sqlx::query_as(
                    "SELECT count(*), EXISTS (SELECT 1 FROM named_observation_version
                                              WHERE reference_id = ?1 AND revision = ?2)
                     FROM named_observation_version WHERE reference_id = ?1",
                )
                .bind(version.reference_id)
                .bind(&archive.revision)
                .fetch_one(&mut *tx)
                .await?;
                if seen {
                    tx.commit().await?;
                    return Ok(superseded(&reference, &version));
                }
                if count >= MAX_VERSIONS_PER_REFERENCE {
                    tx.commit().await?;
                    return Err(rejected("archive version limit reached"));
                }
                version.reference_id
            }
        };
        sqlx::query(
            "INSERT INTO named_observation_version
                 (reference_id, revision, title, speaker, archive_text) VALUES (?1, ?2, ?3, ?4, ?5)",
        )
        .bind(reference_id)
        .bind(&archive.revision)
        .bind(&archive.title)
        .bind(&archive.speaker)
        .bind(&archive.text)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(archive_view(&reference, archive, None))
    }

    /// Read a current observed passage or its latest attested correction. An
    /// unobserved reference is unavailable even when the host returns a witness.
    ///
    /// # Errors
    /// Rejects stale scope, invalid witnesses or correction evidence, or database errors.
    pub async fn named_observation_read(
        &self,
        scope: &ExperimentScope,
        archive: &ArchiveWitness,
    ) -> DbResult<Value> {
        self.named_observation_refresh(scope, archive, None).await
    }

    /// Correct an already observed revision using the complete committed owner
    /// message. The archive speaker remains the archive's attribution.
    ///
    /// # Errors
    /// Rejects stale scope or expected revision, invalid witnesses or owner text,
    /// a replay older than the latest correction, full history, or database errors.
    pub async fn named_observation_revise(
        &self,
        scope: &ExperimentScope,
        expected_revision: &str,
        archive: &ArchiveWitness,
    ) -> DbResult<Value> {
        self.named_observation_refresh(scope, archive, Some(expected_revision))
            .await
    }

    /// Report a transiently unavailable witness without mutating the reference
    /// or returning a view from the database.
    ///
    /// # Errors
    /// Rejects stale scope, invalid reference, or database errors.
    pub async fn named_observation_unavailable(
        &self,
        scope: &ExperimentScope,
        reference: &ArchiveReference,
    ) -> DbResult<Value> {
        reference.validate()?;
        let mut tx = self.pool.begin().await?;
        recheck_scope(&mut tx, scope).await?;
        tx.commit().await?;
        Ok(unavailable(reference))
    }

    async fn named_observation_refresh(
        &self,
        scope: &ExperimentScope,
        archive: &ArchiveWitness,
        expected_revision: Option<&str>,
    ) -> DbResult<Value> {
        let reference = archive.verified_reference()?;
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let owner_text = recheck_scope(&mut tx, scope).await?;
        let value = match verify_current(&mut tx, scope, &reference, archive).await? {
            None => unavailable(&reference),
            Some(version) if version.superseded => superseded(&reference, &version),
            Some(version) => {
                if let Some(expected_revision) = expected_revision {
                    if expected_revision != archive.revision {
                        return Err(rejected(
                            "expected revision does not match the archive witness",
                        ));
                    }
                    let body = correction_body(&owner_text)?;
                    record_correction(&mut tx, scope, version.id).await?;
                    archive_view(
                        &reference,
                        archive,
                        Some(CorrectionView {
                            body,
                            transcript_id: &scope.transcript,
                            turn_id: scope.turn_id,
                            message_id: &scope.canonical_message_id,
                        }),
                    )
                } else {
                    stored_view(&mut tx, scope, &reference, archive, version.id).await?
                }
            }
        };
        tx.commit().await?;
        Ok(value)
    }
}

fn rejected(reason: &str) -> DbError {
    DbError::Serialization(format!("named_observations: {reason}"))
}

fn validate_archive_id(id: &str) -> DbResult<()> {
    if id.is_empty()
        || id.len() > MAX_ARCHIVE_ID_BYTES
        || id
            .chars()
            .any(|c| c == '/' || c.is_whitespace() || c.is_control())
    {
        return Err(rejected("invalid archive identifier"));
    }
    Ok(())
}

fn valid_text(text: &str, max_bytes: usize) -> bool {
    !text.trim().is_empty()
        && text.len() <= max_bytes
        && !text
            .chars()
            .any(|c| c.is_control() && !matches!(c, '\t' | '\r' | '\n'))
}

fn correction_body(text: &str) -> DbResult<&str> {
    valid_text(text, MAX_CORRECTION_BYTES)
        .then_some(text)
        .ok_or_else(|| rejected("active owner message is not bounded nonblank text"))
}

async fn require_enrolled(
    tx: &mut Transaction<'_, Sqlite>,
    product: &ProductConversationId,
) -> DbResult<()> {
    let enrolled = sqlx::query_scalar::<_, bool>(
        "SELECT EXISTS (SELECT 1 FROM named_observation_source WHERE product_id = ?1)",
    )
    .bind(product.as_str())
    .fetch_one(&mut **tx)
    .await?;
    if !enrolled {
        return Err(rejected("product is not provisioned for the trial"));
    }
    Ok(())
}

async fn active_owner(
    tx: &mut Transaction<'_, Sqlite>,
    product: &ProductConversationId,
    transcript: &str,
    turn_id: i64,
) -> DbResult<(ExperimentScope, String)> {
    require_enrolled(tx, product).await?;
    if !fence_named_coordinator_admission_tx(tx, transcript).await? {
        return Err(rejected("not a named coordinator transcript"));
    }
    require_no_pending_named_opening_tx(tx, transcript).await?;
    let generation = sqlx::query_scalar(
        "SELECT d.generation
         FROM durable_turns d
         JOIN conversations c ON c.id = d.conversation_id
         JOIN messages m ON m.conversation_id = c.id AND m.message_id = d.canonical_message_id
         WHERE c.product_conversation_id = ?1 AND c.id = ?2 AND d.turn_id = ?3
           AND d.owns_conversation = 1 AND d.terminal_kind IS NULL
           AND NOT EXISTS (SELECT 1 FROM steering_messages s WHERE s.conversation_id = c.id)
           AND NOT EXISTS (SELECT 1 FROM messages later
              WHERE later.conversation_id = c.id AND later.sequence_id > m.sequence_id
                AND later.message_type = 'user')
           AND NOT EXISTS (SELECT 1 FROM completed_continuation_handoffs h
               WHERE h.successor_conversation_id = c.id AND h.accepted_successor_message_id = m.message_id)
           AND NOT EXISTS (SELECT 1 FROM continuation_dispatch_intents i
               WHERE i.successor_conversation_id = c.id
                 AND (i.message_id = m.message_id OR c.id || ':' || i.message_id = m.message_id))",
    )
    .bind(product.as_str())
    .bind(transcript)
    .bind(turn_id)
    .fetch_optional(&mut **tx)
    .await?
    .ok_or_else(|| rejected("no active, committed owner message for this exact turn"))?;
    let owner = literal_owner(tx, product, turn_id).await?;
    let scope = ExperimentScope {
        product: product.clone(),
        transcript: owner.transcript_id,
        turn_id,
        generation,
        canonical_message_id: owner.message_id,
    };
    Ok((scope, owner.text))
}

struct LiteralOwner {
    transcript_id: String,
    message_id: String,
    text: String,
}

async fn literal_owner(
    tx: &mut Transaction<'_, Sqlite>,
    product: &ProductConversationId,
    turn_id: i64,
) -> DbResult<LiteralOwner> {
    let row = sqlx::query(
        "SELECT m.*, d.prepared_payload AS trial_payload
         FROM durable_turns d
         JOIN conversations c ON c.id = d.conversation_id
         JOIN messages m ON m.conversation_id = c.id AND m.message_id = d.canonical_message_id
         WHERE c.product_conversation_id = ?1 AND d.turn_id = ?2
           AND d.disposition = 'Runtime' AND d.materialized = 1 AND d.origin_kind = 'user_api'
           AND NOT EXISTS (SELECT 1 FROM durable_turn_submitted_images a WHERE a.turn_id = d.turn_id)
           AND NOT EXISTS (SELECT 1 FROM durable_turn_submitted_files a WHERE a.turn_id = d.turn_id)
           AND NOT EXISTS (SELECT 1 FROM durable_turn_delivery_images a WHERE a.turn_id = d.turn_id)
           AND NOT EXISTS (SELECT 1 FROM durable_turn_delivery_files a WHERE a.turn_id = d.turn_id)
           AND NOT EXISTS (SELECT 1 FROM message_images a WHERE a.message_id = m.message_id)
           AND NOT EXISTS (SELECT 1 FROM message_files a WHERE a.message_id = m.message_id)",
    )
    .bind(product.as_str())
    .bind(turn_id)
    .fetch_optional(&mut **tx)
    .await?
    .ok_or_else(|| rejected("no retained owner message for this exact turn"))?;
    let payload: Vec<u8> = row.try_get("trial_payload")?;
    let message = crate::parse_prompt_message_row(row)?;
    let prepared = PreparedDirectTurnPayload::rehydrate_from_normalized_bytes(
        &payload,
        vec![],
        vec![],
        vec![],
        vec![],
    )
    .map_err(|_| rejected("unable to decode the accepted owner input"))?;
    if prepared
        .to_normalized_bytes_without_attachments()
        .map_err(|_| rejected("unable to encode the accepted owner input"))?
        != payload
    {
        return Err(rejected(
            "owner input is not the normalized direct-turn payload",
        ));
    }
    let MessageContent::User(user) = message.content else {
        return Err(rejected("canonical message is not user text"));
    };
    if message.origin != InputOrigin::UserApi
        || prepared.submitted.expansion_policy != SubmittedDirectTurnExpansionPolicy::LiteralText
        || !prepared.submitted.images.is_empty()
        || !prepared.submitted.files.is_empty()
        || prepared.submitted.skill_invocation.is_some()
        || !prepared.delivery.images.is_empty()
        || !prepared.delivery.files.is_empty()
        || prepared.delivery.skill_invocation.is_some()
        || prepared.delivery.llm_text.is_some()
        || user.is_meta
        || !user.images.is_empty()
        || !user.files.is_empty()
        || user.llm_text.is_some()
        || user.text != prepared.submitted.text
        || user.text != prepared.delivery.text
        || message.message_id
            != qualify_direct_message_id(&message.conversation_id, prepared.message_id())
    {
        return Err(rejected(
            "canonical message is not the accepted literal owner input",
        ));
    }
    Ok(LiteralOwner {
        transcript_id: message.conversation_id,
        message_id: message.message_id,
        text: user.text,
    })
}

async fn recheck_scope(
    tx: &mut Transaction<'_, Sqlite>,
    scope: &ExperimentScope,
) -> DbResult<String> {
    let (current, text) =
        active_owner(tx, &scope.product, &scope.transcript, scope.turn_id).await?;
    if current != *scope {
        return Err(rejected("runtime turn or canonical message changed"));
    }
    Ok(text)
}

struct Version {
    id: i64,
    reference_id: i64,
    revision: String,
    title: String,
    speaker: String,
    text: String,
    superseded: bool,
}

async fn verify_current(
    tx: &mut Transaction<'_, Sqlite>,
    scope: &ExperimentScope,
    reference: &ArchiveReference,
    archive: &ArchiveWitness,
) -> DbResult<Option<Version>> {
    let Some(row) = sqlx::query(
        "SELECT v.id, v.reference_id, v.revision, v.title, v.speaker, v.archive_text, v.superseded
         FROM named_observation_reference r
         JOIN named_observation_version v ON v.reference_id = r.id
         WHERE r.product_id = ?1 AND r.occurrence_id = ?2 AND r.artifact_id = ?3 AND r.turn_id = ?4
         ORDER BY v.id DESC LIMIT 1",
    )
    .bind(scope.product.as_str())
    .bind(&reference.occurrence_id)
    .bind(&reference.artifact_id)
    .bind(&reference.turn_id)
    .fetch_optional(&mut **tx)
    .await?
    else {
        return Ok(None);
    };
    let mut version = Version {
        id: row.try_get("id")?,
        reference_id: row.try_get("reference_id")?,
        revision: row.try_get("revision")?,
        title: row.try_get("title")?,
        speaker: row.try_get("speaker")?,
        text: row.try_get("archive_text")?,
        superseded: row.try_get("superseded")?,
    };
    if !version.superseded
        && (version.revision != archive.revision
            || version.title != archive.title
            || version.speaker != archive.speaker
            || version.text != archive.text)
    {
        sqlx::query("UPDATE named_observation_version SET superseded = 1 WHERE id = ?1")
            .bind(version.id)
            .execute(&mut **tx)
            .await?;
        version.superseded = true;
    }
    Ok(Some(version))
}

async fn insert_reference(
    tx: &mut Transaction<'_, Sqlite>,
    product: &ProductConversationId,
    reference: &ArchiveReference,
) -> DbResult<i64> {
    let count: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM named_observation_reference WHERE product_id = ?1",
    )
    .bind(product.as_str())
    .fetch_one(&mut **tx)
    .await?;
    if count >= MAX_REFERENCES {
        return Err(rejected("observation reference limit reached"));
    }
    let inserted = sqlx::query(
        "INSERT INTO named_observation_reference (product_id, occurrence_id, artifact_id, turn_id)
         VALUES (?1, ?2, ?3, ?4)",
    )
    .bind(product.as_str())
    .bind(&reference.occurrence_id)
    .bind(&reference.artifact_id)
    .bind(&reference.turn_id)
    .execute(&mut **tx)
    .await?;
    Ok(inserted.last_insert_rowid())
}

async fn latest_correction(
    tx: &mut Transaction<'_, Sqlite>,
    version_id: i64,
) -> DbResult<Option<(i64, String)>> {
    Ok(sqlx::query_as(
        "SELECT evidence_turn_id, evidence_message_id FROM named_observation_correction
         WHERE version_id = ?1 ORDER BY evidence_turn_id DESC LIMIT 1",
    )
    .bind(version_id)
    .fetch_optional(&mut **tx)
    .await?)
}

async fn record_correction(
    tx: &mut Transaction<'_, Sqlite>,
    scope: &ExperimentScope,
    version_id: i64,
) -> DbResult<()> {
    if let Some((latest_turn, message_id)) = latest_correction(tx, version_id).await? {
        if latest_turn == scope.turn_id && message_id == scope.canonical_message_id {
            return Ok(());
        }
        if latest_turn >= scope.turn_id {
            return Err(rejected(
                "correction evidence is not newer than the latest correction",
            ));
        }
    }
    let count: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM named_observation_correction WHERE version_id = ?1",
    )
    .bind(version_id)
    .fetch_one(&mut **tx)
    .await?;
    if count >= MAX_CORRECTIONS_PER_VERSION {
        return Err(rejected("correction history limit reached"));
    }
    sqlx::query(
        "INSERT INTO named_observation_correction (version_id, evidence_turn_id, evidence_message_id)
         VALUES (?1, ?2, ?3)",
    )
    .bind(version_id)
    .bind(scope.turn_id)
    .bind(&scope.canonical_message_id)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

async fn stored_view(
    tx: &mut Transaction<'_, Sqlite>,
    scope: &ExperimentScope,
    reference: &ArchiveReference,
    archive: &ArchiveWitness,
    version_id: i64,
) -> DbResult<Value> {
    let Some((turn_id, message_id)) = latest_correction(tx, version_id).await? else {
        return Ok(archive_view(reference, archive, None));
    };
    let owner = literal_owner(tx, &scope.product, turn_id).await?;
    if owner.message_id != message_id {
        return Err(rejected("pinned owner evidence no longer matches its turn"));
    }
    Ok(archive_view(
        reference,
        archive,
        Some(CorrectionView {
            body: correction_body(&owner.text)?,
            transcript_id: &owner.transcript_id,
            turn_id,
            message_id: &message_id,
        }),
    ))
}

struct CorrectionView<'a> {
    body: &'a str,
    transcript_id: &'a str,
    turn_id: i64,
    message_id: &'a str,
}

fn archive_view(
    reference: &ArchiveReference,
    archive: &ArchiveWitness,
    correction: Option<CorrectionView<'_>>,
) -> Value {
    let (status, view, evidence) = match correction {
        Some(correction) => (
            "corrected",
            correction.body,
            json!({ "transcript_id": correction.transcript_id,
                    "message_id": correction.message_id, "turn_id": correction.turn_id }),
        ),
        None => ("observed", archive.text.as_str(), Value::Null),
    };
    json!({
        "status": status,
        "reference": reference,
        "archive_ref": reference.archive_ref(&archive.revision),
        "revision": archive.revision,
        "speaker": archive.speaker,
        "view": view,
        "correction_evidence": evidence,
    })
}

fn superseded(reference: &ArchiveReference, version: &Version) -> Value {
    json!({
        "status": "superseded",
        "reference": reference,
        "archive_ref": reference.archive_ref(&version.revision),
        "revision": version.revision,
        "speaker": version.speaker,
        "correction_evidence": null,
    })
}

fn unavailable(reference: &ArchiveReference) -> Value {
    json!({
        "status": "unavailable",
        "reference": reference,
        "archive_ref": null,
        "revision": null,
        "speaker": null,
        "correction_evidence": null,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::workflow::{
        AcceptAuthoritativeTurn, ClaimAuthoritativeTurnInput, MaterializeAuthoritativeTurnInput,
        MaterializeAuthoritativeTurnOutcome, TerminalizeAuthoritativeTurnInput,
    };
    use crate::ConvState;
    use phoenix_core::domain::provider_replay::ProviderReplaySettlement;
    use phoenix_core::domain::sm_event::{PreparedDirectTurnDelivery, SubmittedDirectTurnIdentity};
    use phoenix_core::llm_language::LlmLanguage;
    use phoenix_workflow::{
        AcceptedDisposition, ClientTurnKey, ConversationAuthority, LeaseExpiry, PreparedTurn,
        ProcessIncarnation, Timestamp, TurnAuthorityId, TurnCommand, TurnOutcome,
    };

    const REVISION: &str = "r2";
    const CORRECTION: &str =
        " I committed to reviewing the checklist.\nSpeaker A was going to publish it. ";

    fn archive() -> ArchiveWitness {
        ArchiveWitness {
            occurrence_id: "occ-01".into(),
            artifact_id: "art-01".into(),
            revision: REVISION.into(),
            turn_id: "t01".into(),
            speaker: "Speaker A".into(),
            title: "Checklist discussion".into(),
            text: "I'll publish the fixture handoff checklist.".into(),
        }
    }

    async fn named(db: &Database, name: &str) -> (ProductConversationId, String) {
        let product = db
            .provision_named_coordinator(name, "mock", LlmLanguage::default(), "mock")
            .await
            .unwrap();
        let transcript =
            sqlx::query_scalar("SELECT id FROM conversations WHERE product_conversation_id = ?1")
                .bind(product.as_str())
                .fetch_one(&db.pool)
                .await
                .unwrap();
        (product, transcript)
    }

    async fn admit(
        db: &Database,
        transcript: &str,
        text: &str,
        time: u64,
    ) -> (TurnAuthorityId, PreparedDirectTurnPayload) {
        let submitted_id = uuid::Uuid::new_v4().to_string();
        let prepared = PreparedDirectTurnPayload::from_parts(
            SubmittedDirectTurnIdentity {
                text: text.into(),
                origin: InputOrigin::UserApi,
                images: vec![],
                files: vec![],
                message_id: submitted_id.clone(),
                user_agent: None,
                skill_invocation: None,
                expansion_policy: SubmittedDirectTurnExpansionPolicy::LiteralText,
            },
            PreparedDirectTurnDelivery {
                text: text.into(),
                llm_text: None,
                images: vec![],
                files: vec![],
                user_agent: None,
                skill_invocation: None,
            },
        );
        let step = db
            .workflow_repository()
            .accept_authoritative_turn(&AcceptAuthoritativeTurn {
                client_key: ClientTurnKey::new(&submitted_id).unwrap(),
                prepared: PreparedTurn::from_exact_payload(
                    &ConversationAuthority(transcript.into()),
                    prepared.to_exact_bytes().unwrap(),
                ),
                disposition: AcceptedDisposition::Runtime,
                accepted_at: Timestamp(time),
            })
            .await
            .established()
            .unwrap()
            .unwrap();
        let TurnOutcome::Created { turn_id, .. } = step.outcome else {
            panic!("expected a new turn: {:?}", step.outcome);
        };
        (turn_id, prepared)
    }

    async fn materialize(
        db: &Database,
        turn_id: TurnAuthorityId,
        prepared: PreparedDirectTurnPayload,
        time: u64,
    ) -> String {
        let repo = db.workflow_repository();
        let authority = repo
            .claim_authoritative_turn(&ClaimAuthoritativeTurnInput {
                turn_id,
                workflow_id: repo.workflow_id_for_turn(turn_id).await.unwrap().unwrap(),
                process_incarnation: ProcessIncarnation(1),
                now: Timestamp(time),
                lease_until: LeaseExpiry(time + 20),
            })
            .await
            .unwrap()
            .authority
            .unwrap();
        let outcome = repo
            .materialize_authoritative_turn(&MaterializeAuthoritativeTurnInput {
                turn_id,
                authority,
                prepared,
                sequence_id: i64::try_from(time).unwrap(),
                now: Timestamp(time + 1),
                created_at: Timestamp(time),
                state_updated_at: phoenix_time::utc_now(),
                accepted_state: ConvState::LlmRequesting { attempt: 1 },
            })
            .await
            .established()
            .unwrap();
        let MaterializeAuthoritativeTurnOutcome::Materialized(materialized) = outcome else {
            panic!("unexpected materialization: {outcome:?}");
        };
        materialized.message.message_id
    }

    async fn cancel(db: &Database, turn_id: TurnAuthorityId) {
        db.workflow_repository()
            .terminalize_authoritative_turn(&TerminalizeAuthoritativeTurnInput {
                command: TurnCommand::Cancel {
                    turn_id,
                    expected_generation: 0,
                },
                projection: None,
                provider_replay_settlement: ProviderReplaySettlement::Preserve,
            })
            .await
            .unwrap();
    }

    async fn start_turn(
        db: &Database,
        product: &ProductConversationId,
        transcript: &str,
        text: &str,
        time: u64,
    ) -> (TurnAuthorityId, ExperimentScope, String) {
        let (id, prepared) = admit(db, transcript, text, time).await;
        let message = materialize(db, id, prepared, time + 1).await;
        let scope = db
            .named_observation_active_scope(product, transcript, id.0)
            .await
            .unwrap();
        (id, scope, message)
    }

    async fn correction_count(db: &Database) -> i64 {
        sqlx::query_scalar("SELECT count(*) FROM named_observation_correction")
            .fetch_one(&db.pool)
            .await
            .unwrap()
    }

    fn assert_withheld(value: &Value, status: &str, archive: &ArchiveWitness) {
        assert_eq!(value["status"], status);
        assert_eq!(
            value["reference"],
            json!(archive.verified_reference().unwrap())
        );
        assert!(value.get("view").is_none());
        assert!(value["correction_evidence"].is_null());
    }

    #[tokio::test]
    #[allow(clippy::too_many_lines)] // Keep the two reference histories in one restart scenario.
    async fn independent_references_keep_verbatim_correction_history_across_reopen() {
        let first = archive();
        let second = ArchiveWitness {
            turn_id: "t02".into(),
            title: "Budget discussion".into(),
            text: "The fixture budget is settled.".into(),
            ..archive()
        };
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("trial.sqlite");
        let path = path.to_str().unwrap();
        let db = Database::open_migrated_for_test(path).await.unwrap();
        let (product, transcript) = named(&db, "trial").await;
        let (other, other_transcript) = named(&db, "other").await;
        let tables: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM sqlite_schema WHERE type = 'table' AND name GLOB 'named_observation_*'",
        )
        .fetch_one(&db.pool)
        .await
        .unwrap();
        assert_eq!(tables, 0);
        db.named_observation_initialize(&product, "synthetic-archive", "mock__read_observation")
            .await
            .unwrap();
        assert!(db
            .named_observation_initialize(&product, "different-archive", "mock__read_observation")
            .await
            .is_err());
        assert!(db
            .named_observation_initialize(&product, "synthetic-archive", "other__read_observation")
            .await
            .is_err());
        assert!(db
            .named_observation_initialize(&other, "synthetic-archive", "mock__read_observation")
            .await
            .is_err());
        let (other_turn, prepared) = admit(&db, &other_transcript, "Other product text", 1).await;
        materialize(&db, other_turn, prepared, 2).await;
        assert!(db
            .named_observation_active_scope(&other, &other_transcript, other_turn.0)
            .await
            .is_err());
        assert!(db
            .named_observation_active_scope(&product, &other_transcript, other_turn.0)
            .await
            .is_err());

        let (turn_id, prepared) = admit(&db, &transcript, CORRECTION, 3).await;
        assert!(db
            .named_observation_active_scope(&product, &transcript, turn_id.0)
            .await
            .is_err());
        let message_id = materialize(&db, turn_id, prepared, 4).await;
        let scope = db
            .named_observation_active_scope(&product, &transcript, turn_id.0)
            .await
            .unwrap();
        assert_eq!(
            db.named_observation_list(&scope).await.unwrap(),
            json!({"observations": []})
        );
        assert_eq!(
            db.named_observation_observe(&scope, &second).await.unwrap()["status"],
            "observed"
        );
        let observed = db.named_observation_observe(&scope, &first).await.unwrap();
        assert_eq!(observed["status"], "observed");
        assert_eq!(observed["view"], first.text);
        assert_eq!(observed["speaker"], first.speaker);
        assert!(db
            .named_observation_revise(&scope, "r1", &first)
            .await
            .is_err());
        let corrected = db
            .named_observation_revise(&scope, REVISION, &first)
            .await
            .unwrap();
        assert_eq!(corrected["status"], "corrected");
        assert_eq!(corrected["archive_ref"], "occ-01/art-01/r2/t01");
        assert_eq!(corrected["speaker"], "Speaker A");
        assert_eq!(corrected["view"], CORRECTION);
        assert_eq!(
            corrected["correction_evidence"],
            json!({
                "turn_id": turn_id.0, "message_id": message_id, "transcript_id": transcript,
            })
        );
        assert_eq!(
            db.named_observation_revise(&scope, REVISION, &first)
                .await
                .unwrap(),
            corrected
        );
        assert_eq!(
            db.named_observation_observe(&scope, &first).await.unwrap(),
            corrected
        );
        assert_eq!(correction_count(&db).await, 1);
        assert_eq!(
            db.named_observation_list(&scope).await.unwrap(),
            json!({"observations": [
                {"reference": first.verified_reference().unwrap(), "title": first.title, "state": "corrected"},
                {"reference": second.verified_reference().unwrap(), "title": second.title, "state": "observed"},
            ]})
        );
        cancel(&db, turn_id).await;
        db.pool.close().await;
        drop(db);

        let db = Database::open(path).await.unwrap();
        db.named_observation_initialize(&product, "synthetic-archive", "mock__read_observation")
            .await
            .unwrap();
        let budget = "We still need to review the fixture budget.";
        let (next, next_scope, _) = start_turn(&db, &product, &transcript, budget, 10).await;
        assert_eq!(
            db.named_observation_read(&next_scope, &first)
                .await
                .unwrap(),
            corrected
        );
        let second_correction = db
            .named_observation_revise(&next_scope, REVISION, &second)
            .await
            .unwrap();
        assert_eq!(second_correction["view"], budget);
        cancel(&db, next).await;

        let final_text = "I'll draft the checklist; Speaker A will publish it.";
        let (_, final_scope, _) = start_turn(&db, &product, &transcript, final_text, 20).await;
        let final_correction = db
            .named_observation_revise(&final_scope, REVISION, &first)
            .await
            .unwrap();
        assert_eq!(final_correction["view"], final_text);
        assert!(db
            .named_observation_revise(&scope, REVISION, &first)
            .await
            .is_err());
        assert_eq!(
            db.named_observation_read(&final_scope, &first)
                .await
                .unwrap(),
            final_correction
        );
        assert_eq!(
            db.named_observation_read(&final_scope, &second)
                .await
                .unwrap(),
            second_correction
        );
        assert_eq!(correction_count(&db).await, 3);
        let retained: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM named_observation_correction
                            WHERE evidence_turn_id = ?1 AND evidence_message_id = ?2)",
        )
        .bind(i64::try_from(turn_id.0).unwrap())
        .bind(&message_id)
        .fetch_one(&db.pool)
        .await
        .unwrap();
        assert!(retained);
    }

    #[tokio::test]
    async fn consent_migration_preserves_observations_and_both_query_boundaries() {
        use crate::coordinator_query::{CoordinatorQueryAudience, CoordinatorQueryError};

        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("combined.sqlite");
        let path = path.to_str().unwrap();
        let db = Database::open(path).await.unwrap();
        crate::migrations::run_through_for_test(db.pool(), 236)
            .await
            .unwrap();
        sqlx::query("INSERT INTO mcp_oauth_tokens (server_name, resource_uri, scopes, access_token, expires_at, grant_id)
                     VALUES ('fixture', 'https://example.test/mcp', 'records.read', 'synthetic-token', 100, zeroblob(16))")
            .execute(db.pool()).await.unwrap();
        let (product, transcript) = named(&db, "trial").await;
        db.named_observation_initialize(&product, "synthetic-archive", "mock__read_observation")
            .await
            .unwrap();
        let (turn, scope, message) = start_turn(&db, &product, &transcript, CORRECTION, 5).await;
        let witness = archive();
        db.named_observation_observe(&scope, &witness)
            .await
            .unwrap();
        let corrected = db
            .named_observation_revise(&scope, REVISION, &witness)
            .await
            .unwrap();
        assert_eq!(corrected["correction_evidence"]["message_id"], message);
        db.pool().close().await;

        let db = Database::open(path).await.unwrap();
        assert_eq!(
            crate::migrations::run_through_for_test(db.pool(), 237)
                .await
                .unwrap(),
            1
        );
        assert_eq!(
            crate::migrations::run_through_for_test(db.pool(), 237)
                .await
                .unwrap(),
            0
        );
        let legacy: (String, Option<i64>, i64) = sqlx::query_as(
            "SELECT scopes, consent_scope_mode_v1, issued_scope_evidence_v1 FROM mcp_oauth_tokens",
        )
        .fetch_one(db.pool())
        .await
        .unwrap();
        assert_eq!(legacy, ("records.read".into(), None, 0));
        sqlx::query("UPDATE mcp_oauth_tokens SET consent_scope_mode_v1 = 2, consent_scope_text_v1 = 'records.requested', consent_source_v1 = 0")
            .execute(db.pool()).await.unwrap();
        for audience in [
            CoordinatorQueryAudience::Local,
            CoordinatorQueryAudience::Peer,
        ] {
            for sql in [
                "SELECT consent_scope_text_v1 FROM mcp_oauth_tokens",
                "SELECT count(*) FROM named_observation_correction",
            ] {
                assert!(matches!(
                    db.coordinator_query_for(sql, audience).await,
                    Err(CoordinatorQueryError::Denied(_))
                ));
            }
            let summary = db.coordinator_query_for("SELECT scopes, consent_scope_mode_v1, issued_scope_evidence_v1 FROM mcp_oauth_tokens", audience).await.unwrap();
            assert_eq!(summary.rows.len(), 1);
        }
        let scope = db
            .named_observation_active_scope(&product, &transcript, turn.0)
            .await
            .unwrap();
        assert_eq!(
            db.named_observation_read(&scope, &witness).await.unwrap(),
            corrected
        );
        let revised = ArchiveWitness {
            revision: "r3".into(),
            ..witness
        };
        let result = db.named_observation_read(&scope, &revised).await.unwrap();
        assert_withheld(&result, "superseded", &revised);
        assert_eq!(correction_count(&db).await, 1);
    }

    #[tokio::test]
    async fn only_observe_enrolls_and_transient_unavailability_withholds_without_latching() {
        let db = Database::open_in_memory().await.unwrap();
        let (product, transcript) = named(&db, "trial").await;
        db.named_observation_initialize(&product, "synthetic-archive", "mock__read_observation")
            .await
            .unwrap();
        let (_, scope, _) = start_turn(&db, &product, &transcript, CORRECTION, 1).await;
        let original = archive();
        db.named_observation_observe(&scope, &original)
            .await
            .unwrap();
        let corrected = db
            .named_observation_revise(&scope, REVISION, &original)
            .await
            .unwrap();
        let foreign_refs: [fn(&mut ArchiveWitness); 3] = [
            |witness| witness.occurrence_id.push('x'),
            |witness| witness.artifact_id.push('x'),
            |witness| witness.turn_id.push('x'),
        ];
        for mutate in foreign_refs {
            let mut foreign = archive();
            mutate(&mut foreign);
            let read = db.named_observation_read(&scope, &foreign).await.unwrap();
            assert_withheld(&read, "unavailable", &foreign);
            assert_eq!(
                db.named_observation_revise(&scope, REVISION, &foreign)
                    .await
                    .unwrap(),
                read
            );
        }
        let reference = original.verified_reference().unwrap();
        assert_withheld(
            &db.named_observation_unavailable(&scope, &reference)
                .await
                .unwrap(),
            "unavailable",
            &original,
        );
        assert_eq!(
            db.named_observation_read(&scope, &original).await.unwrap(),
            corrected
        );
        assert_eq!(
            db.named_observation_list(&scope).await.unwrap()["observations"]
                .as_array()
                .unwrap()
                .len(),
            1
        );
        assert_eq!(correction_count(&db).await, 1);
    }

    #[tokio::test]
    #[allow(clippy::too_many_lines)] // Exercise the same reference before and after reopening.
    async fn valid_mismatches_latch_and_only_a_new_revision_can_be_observed() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("trial.sqlite");
        let path = path.to_str().unwrap();
        let db = Database::open_migrated_for_test(path).await.unwrap();
        let (product, transcript) = named(&db, "trial").await;
        db.named_observation_initialize(&product, "synthetic-archive", "mock__read_observation")
            .await
            .unwrap();
        let (_, scope, _) = start_turn(&db, &product, &transcript, CORRECTION, 1).await;
        let original = archive();
        let unrelated = ArchiveWitness {
            occurrence_id: "occ-02".into(),
            ..archive()
        };
        db.named_observation_observe(&scope, &original)
            .await
            .unwrap();
        db.named_observation_revise(&scope, REVISION, &original)
            .await
            .unwrap();
        let unrelated_view = db
            .named_observation_observe(&scope, &unrelated)
            .await
            .unwrap();

        let revised = ArchiveWitness {
            revision: "r3".into(),
            text: "Updated archive text.".into(),
            ..archive()
        };
        let invalid = ArchiveWitness {
            text: "x".repeat(MAX_ARCHIVE_TEXT_BYTES + 1),
            ..revised.clone()
        };
        assert!(db.named_observation_read(&scope, &invalid).await.is_err());
        assert_eq!(
            db.named_observation_read(&scope, &original).await.unwrap()["status"],
            "corrected"
        );
        let current = db
            .named_observation_revise(&scope, "stale", &revised)
            .await
            .unwrap();
        assert_withheld(&current, "superseded", &original);
        assert_eq!(current["revision"], REVISION);
        assert_eq!(
            db.named_observation_list(&scope).await.unwrap()["observations"][0]["state"],
            "superseded"
        );

        db.pool.close().await;
        drop(db);
        let db = Database::open(path).await.unwrap();
        assert_withheld(
            &db.named_observation_read(&scope, &original).await.unwrap(),
            "superseded",
            &original,
        );
        assert_withheld(
            &db.named_observation_observe(&scope, &original)
                .await
                .unwrap(),
            "superseded",
            &original,
        );
        let new_view = db
            .named_observation_observe(&scope, &revised)
            .await
            .unwrap();
        assert_eq!(new_view["status"], "observed");
        assert_eq!(new_view["view"], revised.text);
        assert!(new_view["correction_evidence"].is_null());
        assert_eq!(
            db.named_observation_read(&scope, &revised).await.unwrap(),
            new_view
        );
        assert_eq!(
            db.named_observation_read(&scope, &unrelated).await.unwrap(),
            unrelated_view
        );
        assert_withheld(
            &db.named_observation_observe(&scope, &original)
                .await
                .unwrap(),
            "superseded",
            &original,
        );
        assert_withheld(
            &db.named_observation_observe(&scope, &revised)
                .await
                .unwrap(),
            "superseded",
            &revised,
        );
        let original_text: String = sqlx::query_scalar(
            "SELECT v.archive_text FROM named_observation_version v
             JOIN named_observation_reference r ON r.id = v.reference_id
             WHERE r.occurrence_id = ?1 AND v.revision = ?2",
        )
        .bind(&original.occurrence_id)
        .bind(&original.revision)
        .fetch_one(&db.pool)
        .await
        .unwrap();
        assert_eq!(original_text, original.text);
        assert_eq!(correction_count(&db).await, 1);
    }

    #[tokio::test]
    async fn same_revision_attribution_text_and_label_drift_latch_independently() {
        let db = Database::open_in_memory().await.unwrap();
        let (product, transcript) = named(&db, "trial").await;
        db.named_observation_initialize(&product, "synthetic-archive", "mock__read_observation")
            .await
            .unwrap();
        let (_, scope, _) = start_turn(&db, &product, &transcript, CORRECTION, 1).await;
        let mutations: [fn(&mut ArchiveWitness); 3] = [
            |witness| witness.speaker.push('x'),
            |witness| witness.text.push('x'),
            |witness| witness.title.push('x'),
        ];
        for (index, mutate) in mutations.into_iter().enumerate() {
            let original = ArchiveWitness {
                turn_id: format!("t{index}"),
                ..archive()
            };
            let mut changed = original.clone();
            mutate(&mut changed);
            db.named_observation_observe(&scope, &original)
                .await
                .unwrap();
            db.named_observation_revise(&scope, REVISION, &original)
                .await
                .unwrap();
            assert_withheld(
                &db.named_observation_read(&scope, &changed).await.unwrap(),
                "superseded",
                &original,
            );
            assert_withheld(
                &db.named_observation_observe(&scope, &original)
                    .await
                    .unwrap(),
                "superseded",
                &original,
            );
        }
        assert_eq!(correction_count(&db).await, 3);
    }

    #[tokio::test]
    async fn rejects_changed_owner_evidence_and_current_owner_attachments() {
        let db = Database::open_in_memory().await.unwrap();
        let (product, transcript) = named(&db, "trial").await;
        db.named_observation_initialize(&product, "synthetic-archive", "mock__read_observation")
            .await
            .unwrap();
        let (turn, scope, message) = start_turn(&db, &product, &transcript, CORRECTION, 1).await;
        let archive = archive();
        db.named_observation_observe(&scope, &archive)
            .await
            .unwrap();
        db.named_observation_revise(&scope, REVISION, &archive)
            .await
            .unwrap();
        cancel(&db, turn).await;
        let (_, scope, canonical) =
            start_turn(&db, &product, &transcript, "What did I say?", 10).await;
        let replacement = crate::MessageContent::user("I committed to a different task.")
            .to_json()
            .to_string();
        sqlx::query("UPDATE messages SET content = ?2 WHERE message_id = ?1")
            .bind(&message)
            .bind(replacement)
            .execute(&db.pool)
            .await
            .unwrap();
        assert!(db.named_observation_read(&scope, &archive).await.is_err());
        sqlx::query("INSERT INTO message_images (message_id, ordinal, media_type, data) VALUES (?1, 0, 'image/png', 'fake')")
            .bind(&canonical)
            .execute(&db.pool)
            .await
            .unwrap();
        assert!(db.named_observation_list(&scope).await.is_err());
        assert!(db
            .named_observation_revise(&scope, REVISION, &archive)
            .await
            .is_err());
        assert_eq!(correction_count(&db).await, 1);
    }

    #[tokio::test]
    async fn observing_at_capacity_preserves_references_and_latches_verified_version_change() {
        let db = Database::open_in_memory().await.unwrap();
        let (product, transcript) = named(&db, "trial").await;
        db.named_observation_initialize(&product, "synthetic-archive", "mock__read_observation")
            .await
            .unwrap();
        let (_, scope, _) = start_turn(&db, &product, &transcript, CORRECTION, 1).await;
        for index in (0..MAX_REFERENCES).rev() {
            let witness = ArchiveWitness {
                turn_id: format!("t{index:02}"),
                ..archive()
            };
            db.named_observation_observe(&scope, &witness)
                .await
                .unwrap();
        }
        let extra = ArchiveWitness {
            turn_id: "extra".into(),
            ..archive()
        };
        assert!(db.named_observation_observe(&scope, &extra).await.is_err());
        let list = db.named_observation_list(&scope).await.unwrap();
        let observations = list["observations"].as_array().unwrap();
        assert_eq!(i64::try_from(observations.len()).unwrap(), MAX_REFERENCES);
        for (index, item) in observations.iter().enumerate() {
            assert_eq!(item["reference"]["turn_id"], format!("t{index:02}"));
        }
        let mut witness = archive();
        for index in 1..MAX_VERSIONS_PER_REFERENCE {
            witness.revision = format!("alt{index}");
            assert_eq!(
                db.named_observation_observe(&scope, &witness)
                    .await
                    .unwrap()["status"],
                "observed"
            );
        }
        let extra = ArchiveWitness {
            revision: "extra".into(),
            ..archive()
        };
        assert!(db.named_observation_observe(&scope, &extra).await.is_err());
        assert_withheld(
            &db.named_observation_read(&scope, &witness).await.unwrap(),
            "superseded",
            &witness,
        );
        assert_eq!(
            db.named_observation_read(
                &scope,
                &ArchiveWitness {
                    turn_id: "t00".into(),
                    ..archive()
                }
            )
            .await
            .unwrap()["status"],
            "observed"
        );
    }

    #[test]
    fn correction_is_exact_and_bounded_and_reference_rejects_extra_fields() {
        assert_eq!(correction_body(CORRECTION).unwrap(), CORRECTION);
        for invalid in ["", "  \t\n", "embedded\0control"] {
            assert!(correction_body(invalid).is_err());
        }
        let max = "é".repeat(MAX_CORRECTION_BYTES / 2);
        assert!(correction_body(&max).is_ok());
        assert!(correction_body(&format!("{max}x")).is_err());
        assert!(serde_json::from_value::<ArchiveReference>(json!({
            "occurrence_id": "o", "artifact_id": "a", "turn_id": "t", "revision": "r",
        }))
        .is_err());
    }

    #[tokio::test]
    async fn mutation_rechecks_head_and_generation_after_obtaining_writer_lock() {
        let archive = archive();
        let db = Database::open_in_memory().await.unwrap();
        let (product, transcript) = named(&db, "trial").await;
        db.named_observation_initialize(&product, "synthetic-archive", "mock__read_observation")
            .await
            .unwrap();
        let (turn_id, prepared) = admit(&db, &transcript, CORRECTION, 1).await;
        materialize(&db, turn_id, prepared, 2).await;
        let scope = db
            .named_observation_active_scope(&product, &transcript, turn_id.0)
            .await
            .unwrap();
        assert!(scope.matches_dispatch_generation(0));
        db.named_observation_observe(&scope, &archive)
            .await
            .unwrap();
        let changed = ArchiveWitness {
            revision: "new".into(),
            ..archive.clone()
        };
        sqlx::query("UPDATE durable_turns SET generation = 1 WHERE turn_id = ?1")
            .bind(i64::try_from(turn_id.0).unwrap())
            .execute(&db.pool)
            .await
            .unwrap();
        let current = db
            .named_observation_active_scope(&product, &transcript, turn_id.0)
            .await
            .unwrap();
        assert!(!current.matches_dispatch_generation(0));
        assert!(current.matches_dispatch_generation(1));
        assert!(db
            .named_observation_revise(&scope, REVISION, &archive)
            .await
            .is_err());
        assert!(db.named_observation_read(&scope, &changed).await.is_err());
        assert!(db
            .named_observation_observe(&scope, &changed)
            .await
            .is_err());
        assert!(db.named_observation_list(&scope).await.is_err());
        assert!(db
            .named_observation_unavailable(&scope, &archive.verified_reference().unwrap())
            .await
            .is_err());
        assert_eq!(
            db.named_observation_read(&current, &archive).await.unwrap()["status"],
            "observed"
        );
        sqlx::query("UPDATE durable_turns SET generation = 0 WHERE turn_id = ?1")
            .bind(i64::try_from(turn_id.0).unwrap())
            .execute(&db.pool)
            .await
            .unwrap();
        cancel(&db, turn_id).await;
        let summary = "Synthetic handoff";
        db.update_conversation_state(
            &transcript,
            &ConvState::ContextExhausted {
                summary: summary.into(),
            },
        )
        .await
        .unwrap();
        let (_, winner) = db
            .continue_conversation_with_intent(
                &transcript,
                crate::NewContinuationDispatchIntent::generated_predecessor_context(
                    ClientTurnKey::new("scratch-opening").unwrap(),
                    summary.into(),
                ),
            )
            .await
            .unwrap();
        assert!(winner.is_some());
        assert!(matches!(
            db.named_observation_revise(&scope, REVISION, &archive)
                .await,
            Err(DbError::NamedCoordinatorStaleHead)
        ));
        assert!(db.named_observation_read(&scope, &archive).await.is_err());
        assert_eq!(correction_count(&db).await, 0);
    }
}
