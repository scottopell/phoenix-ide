use super::{
    model,
    source::{self, Member},
    Anchor, Batch, Candidate, Card, CardClaim, ClaimKind, Coverage, Feedback, FeedbackRequest,
    Inference, Mode, Posture, SourceFragment, SourceKind, State,
};
use crate::{
    coordinator_scanner::{
        source::seq, ScanMetrics, ScanPosition, SCAN_MAX_INPUT_BYTES, SCAN_RETRY_BACKOFF_US,
    },
    Database, DbError, DbResult,
};
use sha2::{Digest, Sha256};
use sqlx::{sqlite::SqliteRow, Row, Sqlite, Transaction};

const HOUR: i64 = 3_600_000_000;
const DAY: i64 = 24 * HOUR;
const LEASE: i64 = 45_000_000;
const PAGE_SIZE: i64 = 5;
const CANDIDATES: i64 = 12;
const CLAIMS_PER_CARD: i64 = 8;
const LIVE: i64 = 0;
const SEED: i64 = 1;

type Tx<'a> = Transaction<'a, Sqlite>;

pub enum Step {
    Idle,
    Progress,
    Ready(Box<Prepared>),
}

pub struct Prepared {
    pub batch: Batch,
    binding: Binding,
    batch_digest: [u8; 32],
}

pub struct Attempt {
    prepared: Prepared,
    receipt: i64,
}

struct Binding {
    revision: i64,
    owner: String,
    member: Member,
    lane: i64,
    tail: i64,
    start: ScanPosition,
    end: ScanPosition,
    fingerprint: String,
    blocked_after: bool,
    gaps: Vec<i64>,
}

struct Settings {
    mode: Mode,
    revision: i64,
    owner: Option<String>,
    prefer_seed: bool,
    route_available: Option<bool>,
}

struct Checkpoint {
    transcript: String,
    lane: i64,
    ordinal: i64,
    frozen_tail: Option<i64>,
    position: ScanPosition,
    source_blocked: bool,
    retry_at: Option<i64>,
}

impl Database {
    /// Read the opt-in before starting any index work.
    ///
    /// # Errors
    /// Returns a database error if the preference cannot be read.
    pub async fn ember_topic_is_on(&self) -> DbResult<bool> {
        Ok(
            sqlx::query_scalar("SELECT mode = 2 FROM ember_topic_settings WHERE singleton = 1")
                .fetch_one(&self.pool)
                .await?,
        )
    }

    /// Reads the saved recap without scanning or scheduling source.
    ///
    /// # Errors
    /// Fails if the recap or current source metadata cannot be read.
    pub async fn ember_topic_state(&self, cursor: Option<i64>, now: i64) -> DbResult<State> {
        let mut tx = self.pool.begin().await?;
        let state = read_state(&mut tx, cursor, now).await?;
        tx.commit().await?;
        Ok(state)
    }

    /// Persists the new mode and freezes the first seed at opt-in.
    ///
    /// # Errors
    /// Fails if the setting or initial seed cannot be persisted.
    pub async fn ember_topic_set_mode(&self, mode: Mode) -> DbResult<()> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let settings = settings(&mut tx).await?;
        if mode_number(settings.mode) != mode_number(mode) {
            sqlx::query("UPDATE ember_topic_settings SET mode = ?, route_available = NULL, revision = revision + 1 WHERE singleton = 1")
                .bind(mode_number(mode))
                .execute(&mut *tx)
                .await?;
            if matches!(mode, Mode::On) && settings.owner.is_none() {
                initialize_current(&mut tx).await?;
            }
        }
        tx.commit().await?;
        Ok(())
    }

    /// Replaces only the derived index and its checkpoints.
    ///
    /// # Errors
    /// Fails if the replacement index cannot be initialized.
    pub async fn ember_topic_rebuild(&self) -> DbResult<()> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let mode = settings(&mut tx).await?.mode;
        reset(&mut tx).await?;
        if matches!(mode, Mode::On) {
            initialize_current(&mut tx).await?;
        }
        tx.commit().await?;
        Ok(())
    }

    /// Applies explicit feedback to the displayed card revision, or returns false if it changed.
    ///
    /// # Errors
    /// Fails if the current revision cannot be checked or feedback cannot be saved.
    pub async fn ember_topic_feedback(&self, req: FeedbackRequest) -> DbResult<bool> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let applied = write_feedback(&mut tx, &req).await?;
        tx.commit().await?;
        Ok(applied)
    }

    /// Prepares one bounded quantum or advances a proven empty prefix.
    ///
    /// # Errors
    /// Fails if the source or derived checkpoint cannot be read or saved.
    pub async fn ember_topic_prepare(&self, now: i64, route_available: bool) -> DbResult<Step> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let step = prepare(&mut tx, now, route_available).await?;
        tx.commit().await?;
        Ok(step)
    }

    /// Charges a bound, validated batch before dispatch and admits at most one live lease.
    ///
    /// # Errors
    /// Fails if the binding or budget cannot be checked and charged.
    pub async fn ember_topic_reserve(
        &self,
        prepared: Prepared,
        bytes: usize,
        now: i64,
    ) -> DbResult<Option<Attempt>> {
        if !(1..=SCAN_MAX_INPUT_BYTES).contains(&bytes)
            || digest(&prepared.batch)? != prepared.batch_digest
        {
            return Ok(None);
        }
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        expire_lease(&mut tx, now).await?;
        let attempt = if has_lease(&mut tx).await?
            || budget_limited(&mut tx, now).await?
            || !lane_ready(&mut tx, &prepared.binding, now).await?
            || !binding_current(&mut tx, &prepared.binding).await?
        {
            None
        } else {
            let receipt = sqlx::query_scalar(
                "INSERT INTO ember_topic_attempts(reserved_at, lease_until, input_bytes)
                 VALUES (?, ?, ?) RETURNING id",
            )
            .bind(now)
            .bind(now.saturating_add(LEASE))
            .bind(as_i64(bytes)?)
            .fetch_one(&mut *tx)
            .await?;
            retry(
                &mut tx,
                &prepared.binding,
                now.saturating_add(SCAN_RETRY_BACKOFF_US),
            )
            .await?;
            Some(Attempt { prepared, receipt })
        };
        tx.commit().await?;
        Ok(attempt)
    }

    /// Records attempt usage independently of accepting the result and advancing coverage.
    ///
    /// # Errors
    /// Fails if the attempt receipt, source binding or result cannot be persisted.
    pub async fn ember_topic_finish(
        &self,
        attempt: Attempt,
        result: Result<Inference, &'static str>,
        metrics: ScanMetrics,
        now: i64,
    ) -> DbResult<()> {
        let binding = &attempt.prepared.binding;
        let validated = result
            .and_then(|value| model::validate(&attempt.prepared.batch, &binding.member.id, value));
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let lease: Option<i64> =
            sqlx::query_scalar("SELECT lease_until FROM ember_topic_attempts WHERE id = ?")
                .bind(attempt.receipt)
                .fetch_one(&mut *tx)
                .await?;
        let usage = metrics.usage;
        sqlx::query("UPDATE ember_topic_attempts SET lease_until = NULL, input_tokens = ?, output_tokens = ? WHERE id = ?")
            .bind(tokens(usage.as_ref().and_then(|u| u.input_tokens)))
            .bind(tokens(usage.and_then(|u| u.output_tokens)))
            .bind(attempt.receipt)
            .execute(&mut *tx)
            .await?;
        if lease.is_some_and(|until| until > now) && binding_current(&mut tx, binding).await? {
            let applied = match validated {
                Ok(changes) => fold(&mut tx, &changes).await?,
                Err(_) => false,
            };
            if applied {
                advance(&mut tx, binding, binding.blocked_after).await?;
                tx.commit().await?;
                return Ok(());
            }
            retry(&mut tx, binding, now.saturating_add(SCAN_RETRY_BACKOFF_US)).await?;
        }
        tx.commit().await?;
        Ok(())
    }
}

async fn settings(tx: &mut Tx<'_>) -> DbResult<Settings> {
    let row = sqlx::query("SELECT mode, revision, owner_id, prefer_seed, route_available FROM ember_topic_settings WHERE singleton = 1")
        .fetch_one(&mut **tx)
        .await?;
    Ok(Settings {
        mode: match row.try_get::<i64, _>("mode")? {
            0 => Mode::Off,
            1 => Mode::Paused,
            2 => Mode::On,
            _ => return Err(invalid("mode")),
        },
        revision: row.try_get("revision")?,
        owner: row.try_get("owner_id")?,
        prefer_seed: row.try_get("prefer_seed")?,
        route_available: row.try_get("route_available")?,
    })
}

async fn reset(tx: &mut Tx<'_>) -> DbResult<()> {
    sqlx::query("DELETE FROM ember_topic_cards")
        .execute(&mut **tx)
        .await?;
    sqlx::query("DELETE FROM ember_topic_members")
        .execute(&mut **tx)
        .await?;
    sqlx::query("UPDATE ember_topic_settings SET owner_id = NULL, prefer_seed = 0, revision = revision + 1 WHERE singleton = 1")
        .execute(&mut **tx)
        .await?;
    Ok(())
}

async fn initialize_current(tx: &mut Tx<'_>) -> DbResult<()> {
    let Some((owner, head)) = source::owner(tx).await? else {
        return Ok(());
    };
    initialize(tx, &owner, &head).await
}

async fn initialize(tx: &mut Tx<'_>, owner: &str, head: &str) -> DbResult<()> {
    let Some(head_member) = source::member(tx, owner, head).await? else {
        return Ok(());
    };
    let mut ordinal = 0;
    for (member, start) in source::seed(tx, owner, head).await? {
        add_member(tx, &member, ordinal).await?;
        ordinal += 1;
        if start < member.tail {
            add_checkpoint(tx, &member.id, SEED, Some(member.tail), start).await?;
        }
    }
    add_member(tx, &head_member, ordinal).await?;
    add_checkpoint(tx, head, LIVE, None, head_member.tail).await?;
    sqlx::query(
        "UPDATE ember_topic_settings SET owner_id = ?, revision = revision + 1 WHERE singleton = 1",
    )
    .bind(owner)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

async fn add_member(tx: &mut Tx<'_>, member: &Member, ordinal: i64) -> DbResult<()> {
    sqlx::query("INSERT INTO ember_topic_members(transcript_id, generation, ordinal) VALUES (?, ?, ?) ON CONFLICT(transcript_id) DO NOTHING")
        .bind(&member.id)
        .bind(member.generation)
        .bind(ordinal)
        .execute(&mut **tx)
        .await?;
    Ok(())
}

async fn add_checkpoint(
    tx: &mut Tx<'_>,
    id: &str,
    lane: i64,
    tail: Option<i64>,
    start: i64,
) -> DbResult<()> {
    sqlx::query("INSERT INTO ember_topic_checkpoints(transcript_id, lane, frozen_tail, sequence) VALUES (?, ?, ?, ?)")
        .bind(id)
        .bind(lane)
        .bind(tail)
        .bind(start)
        .execute(&mut **tx)
        .await?;
    Ok(())
}

fn checkpoint(row: &SqliteRow) -> DbResult<Checkpoint> {
    let sequence_id = row.try_get("sequence")?;
    let position = if let Some(message_id) = row.try_get::<Option<String>, _>("message_id")? {
        ScanPosition::Fragment {
            sequence_id,
            message_id,
            part_ordinal: as_usize(row.try_get("part")?)?,
            utf8_offset: as_usize(row.try_get("byte_offset")?)?,
            prose_digest: row.try_get("digest")?,
        }
    } else {
        ScanPosition::Boundary { sequence_id }
    };
    Ok(Checkpoint {
        transcript: row.try_get("transcript_id")?,
        lane: row.try_get("lane")?,
        ordinal: row.try_get("ordinal")?,
        frozen_tail: row.try_get("frozen_tail")?,
        position,
        source_blocked: row.try_get("source_blocked")?,
        retry_at: row.try_get("retry_at")?,
    })
}

async fn live_checkpoint(tx: &mut Tx<'_>) -> DbResult<Option<Checkpoint>> {
    sqlx::query("SELECT p.*, m.ordinal FROM ember_topic_checkpoints p JOIN ember_topic_members m USING(transcript_id)
                 WHERE p.lane = 0 ORDER BY m.ordinal DESC LIMIT 1")
        .fetch_optional(&mut **tx)
        .await?
        .as_ref()
        .map(checkpoint)
        .transpose()
}

async fn seed_checkpoints(tx: &mut Tx<'_>) -> DbResult<Vec<Checkpoint>> {
    sqlx::query("SELECT p.*, m.ordinal FROM ember_topic_checkpoints p JOIN ember_topic_members m USING(transcript_id)
                 WHERE p.lane = 1 AND (p.sequence < p.frozen_tail OR p.message_id IS NOT NULL)
                 ORDER BY m.ordinal")
        .fetch_all(&mut **tx)
        .await?
        .iter()
        .map(checkpoint)
        .collect()
}

async fn index_stale(
    tx: &mut Tx<'_>,
    indexed_owner: Option<&str>,
    owner: &str,
    head: &str,
) -> DbResult<bool> {
    if indexed_owner != Some(owner) {
        return Ok(true);
    }
    Ok(sqlx::query_scalar("WITH RECURSIVE path(id, generation) AS (
        SELECT id, transcript_generation FROM conversations WHERE id = ?1
        UNION
        SELECT c.id, c.transcript_generation FROM path JOIN conversations c ON c.continued_in_conv_id = path.id
        WHERE c.product_conversation_id = ?2 AND c.parent_conversation_id IS NULL AND c.runtime_role = 'coordinator'
      ) SELECT EXISTS (
        SELECT 1 FROM ember_topic_members m LEFT JOIN path p ON p.id = m.transcript_id
        WHERE p.id IS NULL OR p.generation <> m.generation)")
        .bind(head)
        .bind(owner)
        .fetch_one(&mut **tx)
        .await?)
}

async fn prepare(tx: &mut Tx<'_>, now: i64, route_available: bool) -> DbResult<Step> {
    let settings = settings(tx).await?;
    if !matches!(settings.mode, Mode::On) {
        return Ok(Step::Idle);
    }
    if settings.route_available != Some(route_available) {
        sqlx::query("UPDATE ember_topic_settings SET route_available = ? WHERE singleton = 1")
            .bind(route_available)
            .execute(&mut **tx)
            .await?;
    }
    let Some((owner, head)) = source::owner(tx).await? else {
        return Ok(Step::Idle);
    };
    let previous = live_checkpoint(tx).await?;
    let live = if let Some(p) = previous.as_ref() {
        source::member(tx, &owner, &p.transcript).await?
    } else {
        None
    };
    if live.is_none() || index_stale(tx, settings.owner.as_deref(), &owner, &head).await? {
        reset(tx).await?;
        initialize(tx, &owner, &head).await?;
        return Ok(Step::Progress);
    }
    let (Some(old_live), Some(live)) = (previous, live) else {
        return Ok(Step::Idle);
    };
    expire_lease(tx, now).await?;
    if has_lease(tx).await? {
        return Ok(Step::Idle);
    }
    let available = route_available && !budget_limited(tx, now).await?;
    let seeds = seed_checkpoints(tx).await?;
    let mut choices: Vec<&Checkpoint> = seeds.iter().collect();
    if settings.prefer_seed {
        choices.push(&old_live);
    } else {
        choices.insert(0, &old_live);
    }
    for p in choices {
        if p.retry_at.is_some_and(|retry| retry > now) {
            continue;
        }
        let selected;
        let member = if p.lane == LIVE {
            &live
        } else {
            let Some(value) = source::member(tx, &owner, &p.transcript).await? else {
                set_blocked(tx, p, true).await?;
                continue;
            };
            selected = value;
            &selected
        };
        let tail = p.frozen_tail.unwrap_or(member.tail);
        if member.tail < tail || seq(&p.position) > tail {
            set_blocked(tx, p, true).await?;
            continue;
        }
        if covered(&p.position, tail) {
            if p.lane == LIVE && member.id != head {
                if let Some(next) = source::successor(tx, &owner, &member.id).await? {
                    add_member(tx, &next, p.ordinal + 1).await?;
                    add_checkpoint(tx, &next.id, LIVE, None, 0).await?;
                    bump_revision(tx).await?;
                    return Ok(Step::Progress);
                }
                set_blocked(tx, p, true).await?;
            }
            continue;
        }
        let step =
            prepare_quantum(tx, p, member, settings.revision, &owner, now, available).await?;
        if !matches!(step, Step::Idle) {
            return Ok(step);
        }
    }
    Ok(Step::Idle)
}

async fn prepare_quantum(
    tx: &mut Tx<'_>,
    p: &Checkpoint,
    member: &Member,
    revision: i64,
    owner: &str,
    now: i64,
    available: bool,
) -> DbResult<Step> {
    let tail = p.frozen_tail.unwrap_or(member.tail);
    let capture = if available {
        source::capture(tx, member, &p.position, tail).await?
    } else {
        source::capture_pages(tx, member, &p.position, tail, 1).await?
    };
    tracing::debug!(
        rows = capture.raw_rows,
        fragments = capture.fragments.len(),
        "Ember recap source quantum"
    );
    let binding = Binding {
        revision,
        owner: owner.to_owned(),
        member: Member {
            id: member.id.clone(),
            generation: member.generation,
            tail: member.tail,
        },
        lane: p.lane,
        tail,
        start: p.position.clone(),
        end: capture.end,
        fingerprint: capture.fingerprint,
        blocked_after: capture.blocked,
        gaps: capture.gaps,
    };
    if capture.fragments.is_empty() {
        if binding.end != binding.start {
            advance(tx, &binding, capture.blocked).await?;
            return Ok(Step::Progress);
        }
        set_blocked(tx, p, true).await?;
        retry(tx, &binding, now.saturating_add(SCAN_RETRY_BACKOFF_US)).await?;
        return Ok(Step::Progress);
    }
    set_blocked(tx, p, false).await?;
    if available {
        let candidates = candidates(tx, &capture.fragments).await?;
        let batch = Batch {
            fragments: capture.fragments,
            candidates,
        };
        return Ok(Step::Ready(Box::new(Prepared {
            batch_digest: digest(&batch)?,
            batch,
            binding,
        })));
    }
    Ok(Step::Idle)
}

async fn set_blocked(tx: &mut Tx<'_>, p: &Checkpoint, blocked: bool) -> DbResult<()> {
    if p.source_blocked != blocked {
        sqlx::query("UPDATE ember_topic_checkpoints SET source_blocked = ? WHERE transcript_id = ? AND lane = ?")
            .bind(blocked)
            .bind(&p.transcript)
            .bind(p.lane)
            .execute(&mut **tx)
            .await?;
    }
    Ok(())
}

async fn binding_current(tx: &mut Tx<'_>, bound: &Binding) -> DbResult<bool> {
    let settings = settings(tx).await?;
    if !matches!(settings.mode, Mode::On) || settings.revision != bound.revision {
        return Ok(false);
    }
    let Some((owner, head)) = source::owner(tx).await? else {
        return Ok(false);
    };
    if owner != bound.owner || index_stale(tx, settings.owner.as_deref(), &owner, &head).await? {
        return Ok(false);
    }
    let Some(member) = source::member(tx, &owner, &bound.member.id).await? else {
        return Ok(false);
    };
    if member.generation != bound.member.generation || member.tail < bound.tail {
        return Ok(false);
    }
    let cap = source::capture(tx, &member, &bound.start, bound.tail).await?;
    Ok(cap.end == bound.end && cap.fingerprint == bound.fingerprint && !cap.fragments.is_empty())
}

async fn advance(tx: &mut Tx<'_>, bound: &Binding, blocked: bool) -> DbResult<()> {
    for sequence in &bound.gaps {
        sqlx::query(
            "INSERT OR IGNORE INTO ember_topic_source_gaps(transcript_id, sequence) VALUES (?, ?)",
        )
        .bind(&bound.member.id)
        .bind(sequence)
        .execute(&mut **tx)
        .await?;
    }
    let (message, part, offset, digest) = match &bound.end {
        ScanPosition::Boundary { .. } => (None, None, None, None),
        ScanPosition::Fragment {
            message_id,
            part_ordinal,
            utf8_offset,
            prose_digest,
            ..
        } => (
            Some(message_id),
            Some(as_i64(*part_ordinal)?),
            Some(as_i64(*utf8_offset)?),
            Some(prose_digest),
        ),
    };
    sqlx::query("UPDATE ember_topic_checkpoints SET sequence = ?, message_id = ?, part = ?, byte_offset = ?,
                 digest = ?, source_blocked = ?, retry_at = NULL WHERE transcript_id = ? AND lane = ?")
        .bind(seq(&bound.end))
        .bind(message)
        .bind(part)
        .bind(offset)
        .bind(digest)
        .bind(blocked)
        .bind(&bound.member.id)
        .bind(bound.lane)
        .execute(&mut **tx)
        .await?;
    sqlx::query("UPDATE ember_topic_settings SET prefer_seed = ?, revision = revision + 1 WHERE singleton = 1")
        .bind(bound.lane == LIVE)
        .execute(&mut **tx)
        .await?;
    Ok(())
}

async fn lane_ready(tx: &mut Tx<'_>, binding: &Binding, now: i64) -> DbResult<bool> {
    Ok(sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM ember_topic_checkpoints p
         JOIN ember_topic_settings s ON s.singleton = 1 WHERE s.route_available = 1
         AND p.transcript_id = ? AND p.lane = ? AND (p.retry_at IS NULL OR p.retry_at <= ?))",
    )
    .bind(&binding.member.id)
    .bind(binding.lane)
    .bind(now)
    .fetch_one(&mut **tx)
    .await?)
}

async fn retry(tx: &mut Tx<'_>, binding: &Binding, at: i64) -> DbResult<()> {
    sqlx::query(
        "UPDATE ember_topic_checkpoints SET retry_at = ? WHERE transcript_id = ? AND lane = ?",
    )
    .bind(at)
    .bind(&binding.member.id)
    .bind(binding.lane)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

async fn bump_revision(tx: &mut Tx<'_>) -> DbResult<()> {
    sqlx::query("UPDATE ember_topic_settings SET revision = revision + 1 WHERE singleton = 1")
        .execute(&mut **tx)
        .await?;
    Ok(())
}

async fn expire_lease(tx: &mut Tx<'_>, now: i64) -> DbResult<()> {
    sqlx::query("UPDATE ember_topic_attempts SET lease_until = NULL WHERE lease_until <= ?")
        .bind(now)
        .execute(&mut **tx)
        .await?;
    Ok(())
}

async fn has_lease(tx: &mut Tx<'_>) -> DbResult<bool> {
    Ok(sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM ember_topic_attempts WHERE lease_until IS NOT NULL)",
    )
    .fetch_one(&mut **tx)
    .await?)
}

async fn budget_limited(tx: &mut Tx<'_>, now: i64) -> DbResult<bool> {
    Ok(sqlx::query_scalar(
        "SELECT count(*) FILTER (WHERE reserved_at > ?1) >= 8
                       OR count(*) FILTER (WHERE reserved_at >= ?2) >= 32
                         FROM ember_topic_attempts WHERE reserved_at >= min(?1, ?2)",
    )
    .bind(now.saturating_sub(HOUR))
    .bind(day_start(now))
    .fetch_one(&mut **tx)
    .await?)
}

async fn read_state(tx: &mut Tx<'_>, cursor: Option<i64>, now: i64) -> DbResult<State> {
    let settings = settings(tx).await?;
    let (attempts_today, input_bytes_today, input_tokens_today, output_tokens_today) =
        sqlx::query_as(
            "SELECT count(*), coalesce(sum(input_bytes), 0), CASE WHEN count(input_tokens) = count(*) THEN sum(input_tokens) END,
                    CASE WHEN count(output_tokens) = count(*) THEN sum(output_tokens) END
                       FROM ember_topic_attempts WHERE reserved_at >= ?",
        )
        .bind(day_start(now))
        .fetch_one(&mut **tx)
        .await?;
    let mut state = State {
        mode: settings.mode,
        coverage: Coverage::Off,
        attempts_today,
        input_bytes_today,
        input_tokens_today,
        output_tokens_today,
        unmatched_feedback: 0,
        unavailable_rows: 0,
        topics: Vec::new(),
        next_cursor: None,
        omitted_topics: 0,
    };
    if matches!(state.mode, Mode::Off) {
        return Ok(state);
    }
    let paused = matches!(state.mode, Mode::Paused);
    state.coverage = if paused {
        Coverage::Paused
    } else {
        Coverage::SourceUnavailable
    };
    let Some((owner, head)) = source::owner(tx).await? else {
        state.unmatched_feedback = unmatched(tx, settings.owner.as_deref(), false).await?;
        return Ok(state);
    };
    let live = live_checkpoint(tx).await?;
    let member = if let Some(p) = &live {
        source::member(tx, &owner, &p.transcript).await?
    } else {
        None
    };
    let source_changed =
        index_stale(tx, settings.owner.as_deref(), &owner, &head).await? || member.is_none();
    state.unmatched_feedback = unmatched(tx, Some(&owner), !source_changed).await?;
    if source_changed {
        return Ok(state);
    }
    state.unavailable_rows = sqlx::query_scalar("SELECT count(*) FROM ember_topic_source_gaps")
        .fetch_one(&mut **tx)
        .await?;
    if !paused {
        let (Some(live), Some(member)) = (live, member) else {
            return Ok(state);
        };
        state.coverage = coverage(tx, &live, &member, &head, now, settings.route_available).await?;
        if state.coverage == Coverage::CaughtUp && state.unavailable_rows > 0 {
            state.coverage = Coverage::SourceUnavailable;
        }
    }
    recap_page(tx, cursor, &mut state).await?;
    Ok(state)
}

async fn unmatched(tx: &mut Tx<'_>, owner: Option<&str>, trust_index: bool) -> DbResult<i64> {
    Ok(sqlx::query_scalar("SELECT count(*) FROM ember_topic_feedback f
        WHERE f.owner_id = ? AND (NOT ? OR NOT EXISTS (SELECT 1 FROM ember_topic_feedback_matches m WHERE m.id = f.id))")
        .bind(owner)
        .bind(trust_index)
        .fetch_one(&mut **tx)
        .await?)
}

async fn coverage(
    tx: &mut Tx<'_>,
    live: &Checkpoint,
    member: &Member,
    head: &str,
    now: i64,
    route_available: Option<bool>,
) -> DbResult<Coverage> {
    let seed = seed_checkpoints(tx).await?;
    if seed.is_empty() && member.id == head && covered(&live.position, member.tail) {
        return Ok(Coverage::CaughtUp);
    }
    Ok(
        if live.source_blocked || seed.iter().any(|p| p.source_blocked) {
            Coverage::SourceUnavailable
        } else if route_available == Some(false) {
            Coverage::RouteUnavailable
        } else if budget_limited(tx, now).await? {
            Coverage::BudgetLimited
        } else if live.retry_at.is_some_and(|at| at > now)
            || seed.iter().any(|p| p.retry_at.is_some_and(|at| at > now))
        {
            let leased: bool = sqlx::query_scalar(
                "SELECT EXISTS (SELECT 1 FROM ember_topic_attempts WHERE lease_until > ?)",
            )
            .bind(now)
            .fetch_one(&mut **tx)
            .await?;
            if leased {
                Coverage::CatchingUp
            } else {
                Coverage::Retrying
            }
        } else {
            Coverage::CatchingUp
        },
    )
}

async fn recap_page(tx: &mut Tx<'_>, cursor: Option<i64>, state: &mut State) -> DbResult<()> {
    let total: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM ember_topic_visible WHERE topic_id > COALESCE(?1, 0)",
    )
    .bind(cursor)
    .fetch_one(&mut **tx)
    .await?;
    let rows = if let Some(after) = cursor {
        sqlx::query(
            "SELECT * FROM ember_topic_visible WHERE topic_id > ?1 ORDER BY topic_id LIMIT ?2",
        )
        .bind(after)
        .bind(PAGE_SIZE)
        .fetch_all(&mut **tx)
        .await?
    } else {
        sqlx::query("SELECT * FROM ember_topic_visible WHERE posture < 3
            ORDER BY posture, ordinal DESC, sequence DESC, part DESC, byte_start DESC, topic_id DESC LIMIT ?1")
            .bind(PAGE_SIZE).fetch_all(&mut **tx).await?
    };
    for row in rows {
        let id = row.try_get("topic_id")?;
        let correction: Option<String> = row.try_get("correction")?;
        let claims = sqlx::query(
            "SELECT c.*, coalesce((SELECT f.correction FROM ember_topic_feedback_matches f
                    WHERE f.claim_id = c.id AND f.correction IS NOT NULL ORDER BY f.id DESC LIMIT 1), c.text) AS shown_text,
                    EXISTS (SELECT 1 FROM ember_topic_feedback_matches f WHERE f.claim_id = c.id AND f.correction IS NOT NULL) AS corrected
             FROM ember_topic_claims c JOIN ember_topic_members m USING (transcript_id)
             WHERE c.topic_id = ?1
             ORDER BY (c.id = ?2) DESC, m.ordinal DESC, c.sequence DESC, c.part DESC, c.byte_start DESC, c.id DESC LIMIT ?3",
        )
        .bind(id)
        .bind(row.try_get::<i64, _>("claim_id")?)
        .bind(CLAIMS_PER_CARD)
        .fetch_all(&mut **tx)
        .await?
        .iter()
        .map(|c| Ok(CardClaim { kind: kind_from_number(c.try_get("kind")?)?, text: c.try_get("shown_text")?, source: anchor(c)?, corrected: c.try_get("corrected")? }))
        .collect::<DbResult<Vec<_>>>()?;
        let corrected = correction.is_some();
        state.topics.push(Card {
            id,
            revision: row.try_get("revision")?,
            title: row.try_get("title")?,
            where_left: correction.unwrap_or(row.try_get("text")?),
            why_now: if corrected {
                String::new()
            } else {
                row.try_get("why_now")?
            },
            posture: posture_from_number(row.try_get("posture")?)?,
            claims,
            corrected,
        });
    }
    state.omitted_topics = total - as_i64(state.topics.len())?;
    if state.omitted_topics > 0 {
        state.next_cursor =
            Some(cursor.map_or(0, |after| state.topics.last().map_or(after, |c| c.id)));
    }
    Ok(())
}

async fn write_feedback(tx: &mut Tx<'_>, req: &FeedbackRequest) -> DbResult<bool> {
    let correction = match &req.feedback {
        Feedback::Correct { text } => {
            if text.trim().is_empty()
                || text.chars().count() > 300
                || text.contains(['\r', '\n', '\0'])
            {
                return Ok(false);
            }
            Some(text.as_str())
        }
        Feedback::Dismiss => None,
    };
    let settings = settings(tx).await?;
    if matches!(settings.mode, Mode::Off) {
        return Ok(false);
    }
    let Some((owner, head)) = source::owner(tx).await? else {
        return Ok(false);
    };
    if index_stale(tx, settings.owner.as_deref(), &owner, &head).await? {
        return Ok(false);
    }
    let Some(live) = live_checkpoint(tx).await? else {
        return Ok(false);
    };
    if source::member(tx, &owner, &live.transcript)
        .await?
        .is_none()
    {
        return Ok(false);
    }
    let changed = sqlx::query("INSERT INTO ember_topic_feedback(owner_id, transcript_id, message_id, part, byte_start, byte_end, digest, kind, correction)
        SELECT ?1, c.transcript_id, c.message_id, c.part, c.byte_start, c.byte_end, c.digest, c.kind, ?2
        FROM ember_topic_visible v JOIN ember_topic_claims c ON c.id = v.claim_id
        WHERE v.topic_id = ?3 AND v.revision = ?4")
        .bind(&owner)
        .bind(correction)
        .bind(req.topic_id)
        .bind(req.revision)
        .execute(&mut **tx)
        .await?
        .rows_affected() != 0;
    if changed {
        revise_card(tx, req.topic_id).await?;
        bump_revision(tx).await?;
    }
    Ok(changed)
}

async fn candidates(tx: &mut Tx<'_>, fragments: &[SourceFragment]) -> DbResult<Vec<Candidate>> {
    let source_prose = fragments
        .iter()
        .filter(|f| !matches!(f.kind, SourceKind::Assistant))
        .map(|f| f.text.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    sqlx::query("SELECT topic_id, title, posture,
                 CASE WHEN EXISTS (SELECT 1 FROM ember_topic_feedback_matches f
                                   WHERE f.claim_id = h.claim_id AND f.correction IS NOT NULL)
                      THEN 'Owner corrected this claim; use new source evidence instead.'
                      ELSE h.text END AS text
                 FROM ember_topic_heads h
                 ORDER BY (instr(lower(?), lower(title)) > 0) DESC,
                          ordinal DESC, sequence DESC, part DESC, byte_start DESC, topic_id DESC LIMIT ?")
        .bind(source_prose)
        .bind(CANDIDATES)
        .fetch_all(&mut **tx)
        .await?
        .iter()
        .map(|row| Ok(Candidate {
            id: row.try_get("topic_id")?,
            title: row.try_get("title")?,
            where_left: row.try_get("text")?,
            posture: posture_from_number(row.try_get("posture")?)?,
        }))
        .collect()
}

async fn fold(tx: &mut Tx<'_>, changes: &[super::Change]) -> DbResult<bool> {
    let mut seen = std::collections::HashMap::new();
    let mut novel = Vec::new();
    let mut groups = std::collections::HashMap::new();
    for c in changes {
        let a = &c.source;
        let kind = kind_number(c.kind);
        let span = (
            &a.transcript_id,
            &a.message_id,
            a.part,
            a.start,
            a.end,
            &a.digest,
            kind,
        );
        if let Some(previous) = seen.insert(span, (c.topic_id, c.group)) {
            if previous != (c.topic_id, c.group) {
                return Ok(false);
            }
            continue;
        }
        let existing: Option<i64> = sqlx::query_scalar("SELECT topic_id FROM ember_topic_claims
            WHERE transcript_id = ? AND message_id = ? AND part = ? AND byte_start = ? AND byte_end = ? AND digest = ? AND kind = ?")
            .bind(&a.transcript_id)
            .bind(&a.message_id)
            .bind(as_i64(a.part)?)
            .bind(as_i64(a.start)?)
            .bind(as_i64(a.end)?)
            .bind(&a.digest)
            .bind(kind)
            .fetch_optional(&mut **tx)
            .await?;
        if let Some(id) = existing {
            if c.topic_id.is_some_and(|requested| requested != id) {
                return Ok(false);
            }
            if let Some(group) = c.group {
                if groups
                    .insert(group, id)
                    .is_some_and(|previous| previous != id)
                {
                    return Ok(false);
                }
            }
        } else {
            novel.push(c);
        }
    }
    for c in novel {
        let id = if let Some(id) = c
            .topic_id
            .or_else(|| c.group.and_then(|g| groups.get(&g).copied()))
        {
            revise_card(tx, id).await?;
            id
        } else {
            let id =
                sqlx::query_scalar("INSERT INTO ember_topic_cards DEFAULT VALUES RETURNING id")
                    .fetch_one(&mut **tx)
                    .await?;
            if let Some(group) = c.group {
                groups.insert(group, id);
            }
            id
        };
        let a = &c.source;
        let claim_id: i64 = sqlx::query_scalar("INSERT INTO ember_topic_claims(topic_id, transcript_id,
            message_id, sequence, part, byte_start, byte_end, digest, kind, text) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?) RETURNING id")
            .bind(id)
            .bind(&a.transcript_id)
            .bind(&a.message_id)
            .bind(c.sequence)
            .bind(as_i64(a.part)?)
            .bind(as_i64(a.start)?)
            .bind(as_i64(a.end)?)
            .bind(&a.digest)
            .bind(kind_number(c.kind))
            .bind(&c.where_left)
            .fetch_one(&mut **tx)
            .await?;
        sqlx::query("INSERT INTO ember_topic_versions(claim_id, title, why_now, posture) VALUES (?, ?, ?, ?)")
            .bind(claim_id)
            .bind(&c.title)
            .bind(&c.why_now)
            .bind(posture_number(c.posture))
            .execute(&mut **tx)
            .await?;
    }
    Ok(true)
}

async fn revise_card(tx: &mut Tx<'_>, id: i64) -> DbResult<()> {
    sqlx::query("UPDATE ember_topic_cards SET revision = revision + 1 WHERE id = ?")
        .bind(id)
        .execute(&mut **tx)
        .await?;
    Ok(())
}

fn anchor(row: &SqliteRow) -> DbResult<Anchor> {
    Ok(Anchor {
        transcript_id: row.try_get("transcript_id")?,
        message_id: row.try_get("message_id")?,
        part: as_usize(row.try_get("part")?)?,
        start: as_usize(row.try_get("byte_start")?)?,
        end: as_usize(row.try_get("byte_end")?)?,
        digest: row.try_get("digest")?,
    })
}

fn mode_number(mode: Mode) -> i64 {
    match mode {
        Mode::Off => 0,
        Mode::Paused => 1,
        Mode::On => 2,
    }
}

fn posture_number(posture: Posture) -> i64 {
    match posture {
        Posture::Active => 0,
        Posture::Waiting => 1,
        Posture::Revisit => 2,
        Posture::Dormant => 3,
        Posture::Settled => 4,
    }
}

fn posture_from_number(n: i64) -> DbResult<Posture> {
    Ok(match n {
        0 => Posture::Active,
        1 => Posture::Waiting,
        2 => Posture::Revisit,
        3 => Posture::Dormant,
        4 => Posture::Settled,
        _ => return Err(invalid("posture")),
    })
}

fn kind_number(kind: ClaimKind) -> i64 {
    match kind {
        ClaimKind::Request => 0,
        ClaimKind::Thinking => 1,
        ClaimKind::Decision => 2,
        ClaimKind::Restriction => 3,
        ClaimKind::Report => 4,
        ClaimKind::Lead => 5,
        ClaimKind::Verified => 6,
    }
}

fn kind_from_number(n: i64) -> DbResult<ClaimKind> {
    Ok(match n {
        0 => ClaimKind::Request,
        1 => ClaimKind::Thinking,
        2 => ClaimKind::Decision,
        3 => ClaimKind::Restriction,
        4 => ClaimKind::Report,
        5 => ClaimKind::Lead,
        6 => ClaimKind::Verified,
        _ => return Err(invalid("claim kind")),
    })
}

fn digest(batch: &Batch) -> DbResult<[u8; 32]> {
    let bytes = serde_json::to_vec(batch).map_err(|e| DbError::Serialization(e.to_string()))?;
    Ok(Sha256::digest(bytes).into())
}

fn covered(p: &ScanPosition, tail: i64) -> bool {
    matches!(p, ScanPosition::Boundary { sequence_id } if *sequence_id >= tail)
}

fn day_start(now: i64) -> i64 {
    now.saturating_sub(now.rem_euclid(DAY))
}

fn as_usize(n: i64) -> DbResult<usize> {
    usize::try_from(n).map_err(|_| invalid("source coordinate"))
}
fn as_i64(n: usize) -> DbResult<i64> {
    i64::try_from(n).map_err(|_| invalid("source coordinate"))
}
fn invalid(what: &str) -> DbError {
    DbError::Serialization(format!("invalid Ember topic {what}"))
}
fn tokens(n: Option<u64>) -> Option<i64> {
    n.and_then(|n| i64::try_from(n).ok())
        .filter(|&n| n <= i64::MAX / 32)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ember_topics::Change;
    use crate::{MessageContent, UserContent};
    use phoenix_core::{domain::db_schema::InputOrigin, llm_language::LlmLanguage};

    async fn fixture() -> (Database, String) {
        let db = Database::open_in_memory().await.unwrap();
        db.get_or_create_coordinator(None, LlmLanguage::default())
            .await
            .unwrap();
        let mut tx = db.pool().begin().await.unwrap();
        let (_, transcript) = source::owner(&mut tx).await.unwrap().unwrap();
        tx.commit().await.unwrap();
        (db, transcript)
    }

    async fn message(db: &Database, transcript: &str, seq: i64) {
        db.add_message_with_seq_and_origin(
            &format!("test-message-{seq}"),
            transcript,
            seq,
            &MessageContent::User(UserContent::new("Could we revisit the room booking?")),
            None,
            None,
            &InputOrigin::UserApi,
        )
        .await
        .unwrap();
    }

    async fn ready(db: &Database, now: i64) -> Prepared {
        let Step::Ready(prepared) = db.ember_topic_prepare(now, true).await.unwrap() else {
            panic!("expected shadow batch");
        };
        *prepared
    }

    #[tokio::test]
    async fn opt_in_freezes_seed_and_appends_do_not_stale_a_reserved_range() {
        let (db, transcript) = fixture().await;
        message(&db, &transcript, 10).await;
        assert!(matches!(
            db.ember_topic_prepare(0, true).await.unwrap(),
            Step::Idle
        ));
        db.ember_topic_set_mode(Mode::On).await.unwrap();
        message(&db, &transcript, 20).await;
        let prepared = ready(&db, 0).await;
        assert_eq!(prepared.binding.lane, LIVE);
        assert_eq!(
            prepared.binding.start,
            ScanPosition::Boundary { sequence_id: 10 }
        );
        let attempt = db
            .ember_topic_reserve(prepared, 123, 0)
            .await
            .unwrap()
            .unwrap();
        message(&db, &transcript, 30).await;
        let mut tx = db.pool().begin().await.unwrap();
        assert!(binding_current(&mut tx, &attempt.prepared.binding)
            .await
            .unwrap());
        assert_eq!(
            seed_checkpoints(&mut tx).await.unwrap()[0].frozen_tail,
            Some(10)
        );
        tx.commit().await.unwrap();
        db.ember_topic_set_mode(Mode::Paused).await.unwrap();
        db.ember_topic_set_mode(Mode::On).await.unwrap();
        let mut tx = db.pool().begin().await.unwrap();
        assert!(!binding_current(&mut tx, &attempt.prepared.binding)
            .await
            .unwrap());
        tx.commit().await.unwrap();
        let usage = crate::coordinator_scanner::ScanUsage {
            input_tokens: Some(17),
            cache_read_tokens: None,
            cache_creation_tokens: None,
            output_tokens: None,
        };
        db.ember_topic_finish(
            attempt,
            Err("test failure"),
            ScanMetrics {
                elapsed_ms: 10,
                usage: Some(usage),
            },
            100,
        )
        .await
        .unwrap();
        db.ember_topic_rebuild().await.unwrap();
        let state = db.ember_topic_state(None, 100).await.unwrap();
        assert_eq!(
            (
                state.attempts_today,
                state.input_bytes_today,
                state.input_tokens_today,
                state.output_tokens_today
            ),
            (1, 123, Some(17), None)
        );
        assert!(state.topics.is_empty());
    }

    #[tokio::test]
    async fn durable_reservation_rejects_duplicates_and_prepared_retries_in_backoff() {
        let (db, transcript) = fixture().await;
        db.ember_topic_set_mode(Mode::On).await.unwrap();
        message(&db, &transcript, 10).await;
        let first = ready(&db, 0).await;
        let duplicate = ready(&db, 0).await;
        let retry_too_soon = ready(&db, 0).await;
        let attempt = db
            .ember_topic_reserve(first, 100, 0)
            .await
            .unwrap()
            .unwrap();
        assert!(db
            .ember_topic_reserve(duplicate, 100, 0)
            .await
            .unwrap()
            .is_none());
        db.ember_topic_finish(
            attempt,
            Err("test failure"),
            ScanMetrics {
                elapsed_ms: 0,
                usage: None,
            },
            1,
        )
        .await
        .unwrap();
        assert!(db
            .ember_topic_reserve(retry_too_soon, 100, 1)
            .await
            .unwrap()
            .is_none());
        assert!(matches!(
            db.ember_topic_state(None, 1).await.unwrap().coverage,
            Coverage::Retrying
        ));
        let now = SCAN_RETRY_BACKOFF_US + 1;
        sqlx::query("INSERT INTO ember_topic_attempts(reserved_at, input_bytes) VALUES (1, 100), (1, 100), (1, 100), (1, 100), (1, 100), (1, 100), (1, 100)")
            .execute(db.pool()).await.unwrap();
        assert!(matches!(
            db.ember_topic_prepare(now, true).await.unwrap(),
            Step::Idle
        ));
        assert!(matches!(
            db.ember_topic_state(None, now).await.unwrap().coverage,
            Coverage::BudgetLimited
        ));
        let resumed = ready(&db, HOUR + 1).await;
        assert!(db
            .ember_topic_reserve(resumed, 100, HOUR + 1)
            .await
            .unwrap()
            .is_some());
    }

    fn change(
        transcript: &str,
        seq: i64,
        start: usize,
        posture: Posture,
        kind: ClaimKind,
    ) -> Change {
        Change {
            topic_id: None,
            group: None,
            title: format!("Title {seq}:{start}"),
            where_left: format!("Context {seq}:{start}"),
            why_now: "Evidence changed".into(),
            posture,
            kind,
            source: Anchor {
                transcript_id: transcript.to_owned(),
                message_id: format!("test-message-{seq}"),
                part: 0,
                start,
                end: start + 3,
                digest: format!("anchor-digest-{seq}"),
            },
            sequence: seq,
        }
    }

    async fn apply_fixture(db: &Database, changes: &[Change]) {
        let mut tx = db.pool().begin().await.unwrap();
        assert!(fold(&mut tx, changes).await.unwrap());
        tx.commit().await.unwrap();
    }

    #[tokio::test]
    async fn corrections_replay_verbatim_and_uncertain_dismissals_are_not_resurrected() {
        let (db, transcript) = fixture().await;
        message(&db, &transcript, 10).await;
        db.ember_topic_set_mode(Mode::On).await.unwrap();
        apply_fixture(
            &db,
            &[
                change(&transcript, 10, 0, Posture::Revisit, ClaimKind::Lead),
                change(&transcript, 10, 5, Posture::Revisit, ClaimKind::Lead),
                change(&transcript, 10, 10, Posture::Revisit, ClaimKind::Lead),
            ],
        )
        .await;
        let first = db.ember_topic_state(None, 0).await.unwrap();
        assert_eq!(first.topics.len(), 3);
        let card = &first.topics[1];
        let correction = "  I already confirmed it.  ";
        assert!(db
            .ember_topic_feedback(FeedbackRequest {
                topic_id: card.id,
                revision: card.revision,
                feedback: Feedback::Correct {
                    text: correction.into()
                }
            })
            .await
            .unwrap());
        assert!(!db
            .ember_topic_feedback(FeedbackRequest {
                topic_id: card.id,
                revision: card.revision,
                feedback: Feedback::Dismiss
            })
            .await
            .unwrap());
        let dismissed = &first.topics[2];
        assert!(db
            .ember_topic_feedback(FeedbackRequest {
                topic_id: dismissed.id,
                revision: dismissed.revision,
                feedback: Feedback::Dismiss
            })
            .await
            .unwrap());
        db.ember_topic_rebuild().await.unwrap();
        let mut overlapping = change(&transcript, 10, 1, Posture::Revisit, ClaimKind::Lead);
        overlapping.source.digest = "different-digest".into();
        apply_fixture(
            &db,
            &[
                overlapping,
                change(&transcript, 10, 5, Posture::Revisit, ClaimKind::Lead),
                change(&transcript, 10, 10, Posture::Revisit, ClaimKind::Lead),
            ],
        )
        .await;
        db.ember_topic_set_mode(Mode::Paused).await.unwrap();
        let recap = db.ember_topic_state(None, 0).await.unwrap();
        assert!(matches!(recap.coverage, Coverage::Paused));
        assert_eq!(recap.topics.len(), 2);
        assert_eq!(recap.unmatched_feedback, 1);
        let corrected = recap.topics.iter().find(|c| c.corrected).unwrap();
        assert_ne!(corrected.id, card.id);
        assert_eq!(corrected.where_left, correction);
        assert_eq!(corrected.claims[0].source.start, 5);
    }

    #[tokio::test]
    async fn earlier_correction_does_not_replace_newer_prose_and_paging_survives_reranking() {
        let (db, transcript) = fixture().await;
        db.ember_topic_set_mode(Mode::On).await.unwrap();
        for seq in 1..=7 {
            apply_fixture(
                &db,
                &[change(
                    &transcript,
                    seq,
                    0,
                    Posture::Active,
                    ClaimKind::Request,
                )],
            )
            .await;
        }
        let first = db.ember_topic_state(None, 0).await.unwrap();
        assert_eq!(first.topics.len(), 5);
        let selected = first.topics.last().unwrap();
        assert!(db
            .ember_topic_feedback(FeedbackRequest {
                topic_id: selected.id,
                revision: selected.revision,
                feedback: Feedback::Correct {
                    text: "I already spoke to them; I promised a harder assignment.".into()
                },
            })
            .await
            .unwrap());
        let current = db.ember_topic_state(None, 0).await.unwrap();
        assert!(
            current
                .topics
                .iter()
                .find(|t| t.id == selected.id)
                .unwrap()
                .corrected
        );
        let mut tx = db.pool().begin().await.unwrap();
        let against_corrected_claim = candidates(&mut tx, &[]).await.unwrap();
        let candidate = against_corrected_claim
            .iter()
            .find(|c| c.id == selected.id)
            .unwrap();
        assert_eq!(
            candidate.where_left,
            "Owner corrected this claim; use new source evidence instead."
        );
        tx.commit().await.unwrap();
        let moved = Change {
            topic_id: Some(selected.id),
            ..change(&transcript, 8, 0, Posture::Waiting, ClaimKind::Decision)
        };
        apply_fixture(&db, &[moved]).await;
        let page = db.ember_topic_state(first.next_cursor, 0).await.unwrap();
        assert_eq!(
            page.topics.iter().map(|t| t.id).collect::<Vec<_>>(),
            vec![1, 2, 3, 4, 5]
        );
        let updated = page.topics.iter().find(|t| t.id == selected.id).unwrap();
        assert_eq!(updated.where_left, "Context 8:0");
        assert!(!updated.corrected);
        assert!(updated
            .claims
            .iter()
            .any(|c| c.corrected && c.text.contains("harder assignment")));
    }

    #[tokio::test]
    async fn any_unobserved_usage_prevents_showing_a_complete_token_total() {
        let (db, _) = fixture().await;
        sqlx::query("INSERT INTO ember_topic_attempts(reserved_at,input_bytes,input_tokens,output_tokens) VALUES (0,100,0,0)")
            .execute(db.pool()).await.unwrap();
        assert_eq!(
            db.ember_topic_state(None, 1)
                .await
                .unwrap()
                .input_tokens_today,
            Some(0)
        );
        sqlx::query("INSERT INTO ember_topic_attempts(reserved_at,input_bytes,input_tokens,output_tokens) VALUES (1,100,NULL,0)")
            .execute(db.pool()).await.unwrap();
        let usage = db.ember_topic_state(None, 2).await.unwrap();
        assert_eq!(usage.input_tokens_today, None);
        assert_eq!(usage.output_tokens_today, Some(0));
        assert_eq!(usage.attempts_today, 2);
    }

    #[tokio::test]
    async fn later_lead_and_late_arriving_seed_cannot_undo_a_settlement() {
        let (db, transcript) = fixture().await;
        db.ember_topic_set_mode(Mode::On).await.unwrap();
        apply_fixture(
            &db,
            &[change(
                &transcript,
                20,
                0,
                Posture::Settled,
                ClaimKind::Decision,
            )],
        )
        .await;
        let recap = db.ember_topic_state(None, 0).await.unwrap();
        assert!(recap.topics.is_empty());
        assert_eq!(recap.omitted_topics, 1);
        let settled = db.ember_topic_state(recap.next_cursor, 0).await.unwrap();
        let topic_id = Some(settled.topics[0].id);
        let lead = Change {
            topic_id,
            ..change(&transcript, 30, 0, Posture::Active, ClaimKind::Lead)
        };
        let historical = Change {
            topic_id,
            ..change(&transcript, 10, 0, Posture::Active, ClaimKind::Request)
        };
        apply_fixture(&db, &[lead, historical]).await;
        let page = db.ember_topic_state(Some(0), 0).await.unwrap();
        assert!(matches!(page.topics[0].posture, Posture::Settled));
        assert_eq!(page.topics[0].claims.len(), 3);
        let reopen = Change {
            topic_id,
            ..change(&transcript, 31, 0, Posture::Active, ClaimKind::Request)
        };
        apply_fixture(&db, &[reopen]).await;
        assert!(matches!(
            db.ember_topic_state(None, 0).await.unwrap().topics[0].posture,
            Posture::Active
        ));
    }
}

#[cfg(test)]
#[path = "qualification.rs"]
mod qualification;
