use phoenix_core::domain::db_schema::InputOrigin;
use sqlx::{Row, Sqlite, Transaction};

use super::{SourceFact, SourceFragment, SourceKind};
use crate::coordinator_scanner::source::{
    assistant_parts, encoded, hash, project_source, read_source_page, seq, ProseProjection,
    SourceReadAllowance,
};
use crate::coordinator_scanner::{ScanLane, ScanPosition};
use crate::{DbError, DbResult, MessageContent};

const SEED_ROWS: i64 = 2048;
const SEED_MEMBERS: usize = 4;
const SOURCE_PAGES: usize = 8;
const SOURCE_BYTES: usize = 8 * 1024;

#[derive(Debug)]
pub(super) struct Member {
    pub id: String,
    pub generation: i64,
    pub tail: i64,
}

pub(super) async fn owner(tx: &mut Transaction<'_, Sqlite>) -> DbResult<Option<(String, String)>> {
    Ok(sqlx::query_as(
        "SELECT p.id, c.id FROM conversations c
         JOIN product_conversations p ON p.id=c.product_conversation_id
         JOIN coordinator_identities i ON i.product_conversation_id=p.id AND i.name='ember'
         WHERE c.coordinator_head=1 AND c.runtime_role='coordinator'
           AND c.parent_conversation_id IS NULL AND c.continued_in_conv_id IS NULL
           AND p.kind='coordinator'
           AND NOT EXISTS(SELECT 1 FROM product_creation_jobs j
                          WHERE j.product_conversation_id=p.id AND j.status<>'published')",
    )
    .fetch_optional(&mut **tx)
    .await?)
}

pub(super) async fn seed(
    tx: &mut Transaction<'_, Sqlite>,
    product: &str,
    head: &str,
) -> DbResult<Vec<(Member, i64)>> {
    if owner(tx)
        .await?
        .as_ref()
        .map(|(p, h)| (p.as_str(), h.as_str()))
        != Some((product, head))
    {
        return Ok(Vec::new());
    }
    let mut seed = Vec::with_capacity(SEED_MEMBERS);
    let mut remaining = SEED_ROWS;
    let mut next = head.to_owned();
    for _ in 0..SEED_MEMBERS {
        let (generation, tail): (i64, i64) = sqlx::query_as(
            "SELECT transcript_generation,
                    COALESCE((SELECT MAX(sequence_id) FROM messages WHERE conversation_id=c.id),0)
             FROM conversations c WHERE c.id=?1",
        )
        .bind(&next)
        .fetch_one(&mut **tx)
        .await?;
        let (count, first): (i64, Option<i64>) = sqlx::query_as(
            "SELECT COUNT(*), MIN(sequence_id)
             FROM (SELECT sequence_id FROM messages WHERE conversation_id=?1
                   ORDER BY sequence_id DESC LIMIT ?2)",
        )
        .bind(&next)
        .bind(remaining)
        .fetch_one(&mut **tx)
        .await?;
        let start = if let Some(first) = first {
            sqlx::query_scalar(
                "SELECT COALESCE(MAX(sequence_id),?3) FROM messages
                 WHERE conversation_id=?1 AND sequence_id<?2",
            )
            .bind(&next)
            .bind(first)
            .bind(if first == 0 { -1_i64 } else { 0_i64 })
            .fetch_one(&mut **tx)
            .await?
        } else {
            0
        };
        let room_for_predecessor = remaining > count && seed.len() + 1 < SEED_MEMBERS;
        let previous: Option<String> = if room_for_predecessor {
            sqlx::query_scalar(
                "SELECT id FROM conversations WHERE continued_in_conv_id=?1
                 AND product_conversation_id=?2 AND runtime_role='coordinator'
                 AND parent_conversation_id IS NULL",
            )
            .bind(&next)
            .bind(product)
            .fetch_optional(&mut **tx)
            .await?
        } else {
            None
        };
        seed.push((
            Member {
                id: next,
                generation,
                tail,
            },
            start,
        ));
        let Some(previous) = previous else { break };
        next = previous;
        remaining -= count;
    }
    seed.reverse();
    Ok(seed)
}

pub(super) async fn member(
    tx: &mut Transaction<'_, Sqlite>,
    product: &str,
    id: &str,
) -> DbResult<Option<Member>> {
    attached(tx, product, id, false).await
}

pub(super) async fn successor(
    tx: &mut Transaction<'_, Sqlite>,
    product: &str,
    id: &str,
) -> DbResult<Option<Member>> {
    attached(tx, product, id, true).await
}

async fn attached(
    tx: &mut Transaction<'_, Sqlite>,
    product: &str,
    id: &str,
    take_successor: bool,
) -> DbResult<Option<Member>> {
    let Some((actual_product, head)) = owner(tx).await? else {
        return Ok(None);
    };
    if product != actual_product {
        return Ok(None);
    }
    let row: Option<(String, i64, i64)> = sqlx::query_as(
        "WITH RECURSIVE path(id, next) AS (
            SELECT id, continued_in_conv_id FROM conversations WHERE id=?2
              AND product_conversation_id=?1 AND runtime_role='coordinator'
              AND parent_conversation_id IS NULL
            UNION
            SELECT c.id, c.continued_in_conv_id FROM path JOIN conversations c ON c.id=path.next
              WHERE c.product_conversation_id=?1 AND c.runtime_role='coordinator'
              AND c.parent_conversation_id IS NULL
         )
         SELECT c.id, c.transcript_generation,
                COALESCE((SELECT MAX(sequence_id) FROM messages WHERE conversation_id=c.id),0)
         FROM conversations c
         WHERE c.id=CASE WHEN ?4 THEN (SELECT next FROM path WHERE id=?2) ELSE ?2 END
           AND EXISTS (SELECT 1 FROM path WHERE id=?3)",
    )
    .bind(product)
    .bind(id)
    .bind(head)
    .bind(take_successor)
    .fetch_optional(&mut **tx)
    .await?;
    Ok(row.map(|(id, generation, tail)| Member {
        id,
        generation,
        tail,
    }))
}

pub(super) struct Capture {
    pub end: ScanPosition,
    pub fragments: Vec<SourceFragment>,
    pub fingerprint: String,
    pub raw_rows: usize,
    pub gaps: Vec<i64>,
    pub blocked: bool,
}

pub(super) async fn capture(
    tx: &mut Transaction<'_, Sqlite>,
    member: &Member,
    start: &ScanPosition,
    tail: i64,
) -> DbResult<Capture> {
    capture_pages(tx, member, start, tail, SOURCE_PAGES).await
}

pub(super) async fn capture_pages(
    tx: &mut Transaction<'_, Sqlite>,
    member: &Member,
    start: &ScanPosition,
    tail: i64,
    pages: usize,
) -> DbResult<Capture> {
    let mut batch = CaptureBuilder {
        remaining: SOURCE_BYTES - 2,
        end: start.clone(),
        fragments: Vec::new(),
        rows: Vec::new(),
        gaps: Vec::new(),
    };
    let through = ScanPosition::Boundary { sequence_id: tail };
    if seq(start) > tail || tail > member.tail {
        return batch.finish(member, start, tail, 0, true);
    }
    let mut raw_rows = 0;
    'pages: for _ in 0..pages.min(SOURCE_PAGES) {
        if batch.end == through {
            break;
        }
        let mut allowance = SourceReadAllowance::new();
        let rows = read_source_page(
            tx,
            &member.id,
            ScanLane::Live,
            &batch.end,
            Some(&through),
            &mut allowance,
        )
        .await?;
        raw_rows += rows.len();
        for row in rows {
            let Ok(message) = project_source(&row) else {
                let sequence = row.try_get("sequence_id")?;
                batch.gaps.push(sequence);
                batch.end = ScanPosition::Boundary {
                    sequence_id: sequence,
                };
                tracing::debug!(transcript=%member.id, sequence, "Ember recap source row unavailable");
                continue;
            };
            let projected = project_parts(tx, &member.id, message).await?;
            if let Advance::Yield = batch.advance(member, start, projected)? {
                break 'pages;
            }
        }
        if allowance.remaining() != 0 {
            break;
        }
    }
    batch.finish(member, start, tail, raw_rows, false)
}

/// Facts are joined by the event input's exact identity and accepted destination,
/// not by words in the notification. An ended run is not a settled topic.
async fn watch_fact(
    tx: &mut Transaction<'_, Sqlite>,
    transcript: &str,
    message_id: &str,
    event_id: &str,
) -> DbResult<Option<SourceFact>> {
    if message_id != event_id || event_id.starts_with("federation:") {
        return Ok(None);
    }
    let kind: Option<String> = sqlx::query_scalar(
        "SELECT e.terminal_kind FROM coordinator_watch_events e WHERE e.event_id=?1
           AND e.delivery_state='accepted' AND (e.accepted_transcript_id=?2 OR EXISTS (
               SELECT 1 FROM steering_acceptance_receipts r
               JOIN conversations accepted ON accepted.id=e.accepted_transcript_id
               JOIN conversations target ON target.id=r.conversation_id
                   AND target.product_conversation_id=accepted.product_conversation_id
               WHERE r.conversation_id=?2 AND r.message_id=e.event_id
           ))",
    )
    .bind(event_id)
    .bind(transcript)
    .fetch_optional(&mut **tx)
    .await?;
    Ok(match kind.as_deref() {
        Some("awaiting_user_response" | "awaiting_task_approval") => Some(SourceFact::Waiting),
        Some("completed" | "failed" | "cancelled" | "cleanup_failed") => Some(SourceFact::Ended),
        Some("goal_changed") => Some(SourceFact::GoalChanged),
        Some(_) | None => None,
    })
}

struct Projected {
    message: String,
    sequence: i64,
    origin: InputOrigin,
    parts: Option<Parts>,
}

struct Parts {
    kind: SourceKind,
    fact: Option<SourceFact>,
    prose: Vec<(usize, String)>,
}

async fn project_parts(
    tx: &mut Transaction<'_, Sqlite>,
    transcript: &str,
    source: ProseProjection,
) -> DbResult<Projected> {
    let parts = match source.content {
        Some(MessageContent::User(user)) if !user.is_meta => {
            let kind = match &source.origin {
                InputOrigin::UserApi | InputOrigin::CoordinatorQuestionReply => {
                    Some(SourceKind::User)
                }
                InputOrigin::InternalConversation { .. }
                | InputOrigin::SlackGateway { .. }
                | InputOrigin::RemoteApi { .. }
                | InputOrigin::RemoteConversation { .. }
                | InputOrigin::RemoteCoordinator { .. }
                | InputOrigin::SubscriptionEvent { .. }
                | InputOrigin::SubAgentTask => Some(SourceKind::Report),
                InputOrigin::UnknownHistorical
                | InputOrigin::SystemGenerated
                | InputOrigin::ScheduledReminder { .. } => None,
            };
            let fact = if let InputOrigin::SubscriptionEvent { event_id } = &source.origin {
                watch_fact(tx, transcript, &source.message_id, event_id).await?
            } else {
                None
            };
            kind.map(|kind| Parts {
                kind,
                fact,
                prose: vec![(0, user.text)],
            })
        }
        Some(MessageContent::Agent(blocks)) => Some(Parts {
            kind: SourceKind::Assistant,
            fact: None,
            prose: assistant_parts(&source.message_id, blocks),
        }),
        Some(
            MessageContent::User(_)
            | MessageContent::Tool(_)
            | MessageContent::System(_)
            | MessageContent::Error(_)
            | MessageContent::Continuation(_)
            | MessageContent::Skill(_),
        )
        | None => None,
    };
    Ok(Projected {
        message: source.message_id,
        sequence: source.sequence_id,
        origin: source.origin,
        parts,
    })
}

struct CaptureBuilder {
    remaining: usize,
    end: ScanPosition,
    fragments: Vec<SourceFragment>,
    rows: Vec<(String, i64, InputOrigin)>,
    gaps: Vec<i64>,
}

enum Advance {
    Continue,
    Yield,
}

impl CaptureBuilder {
    fn advance(
        &mut self,
        member: &Member,
        start: &ScanPosition,
        row: Projected,
    ) -> DbResult<Advance> {
        let Projected {
            message,
            sequence,
            origin,
            parts,
        } = row;
        let resume = if self.end == *start {
            if let ScanPosition::Fragment {
                sequence_id,
                message_id,
                part_ordinal,
                utf8_offset,
                prose_digest,
            } = start
            {
                let valid = sequence == *sequence_id
                    && message == *message_id
                    && parts.as_ref().is_some_and(|p| {
                        p.prose.iter().any(|(part, text)| {
                            part == part_ordinal
                                && text.is_char_boundary(*utf8_offset)
                                && hash(text) == *prose_digest
                        })
                    });
                if !valid {
                    return Ok(Advance::Yield);
                }
                Some((*part_ordinal, *utf8_offset))
            } else {
                None
            }
        } else {
            None
        };
        if let Some(Parts { kind, fact, prose }) = parts {
            for (part, text) in prose {
                if resume.is_some_and(|(last, _)| part < last) {
                    continue;
                }
                let offset = resume
                    .filter(|(last, _)| part == *last)
                    .map_or(0, |(_, offset)| offset);
                if offset == text.len() {
                    continue;
                }
                let separator = usize::from(!self.fragments.is_empty());
                let digest = hash(&text);
                let proposed = SourceFragment {
                    id: String::new(),
                    message_id: message.clone(),
                    sequence,
                    part,
                    start: offset,
                    digest,
                    kind,
                    fact,
                    opening_context: (kind == SourceKind::User && offset > 0).then(|| {
                        let mut end = offset.min(240);
                        while !text.is_char_boundary(end) {
                            end -= 1;
                        }
                        text.get(..end).unwrap_or_default().to_owned()
                    }),
                    text: String::new(),
                };
                let Some((fragment, bytes)) = fit_fragment(
                    member,
                    proposed,
                    &text,
                    self.remaining.saturating_sub(separator),
                )?
                else {
                    if seq(&self.end) == sequence {
                        self.rows.push((message, sequence, origin));
                    }
                    return Ok(Advance::Yield);
                };
                let stop = offset + fragment.text.len();
                self.end = ScanPosition::Fragment {
                    sequence_id: sequence,
                    message_id: message.clone(),
                    part_ordinal: part,
                    utf8_offset: stop,
                    prose_digest: fragment.digest.clone(),
                };
                self.remaining -= separator + bytes;
                self.fragments.push(fragment);
                if stop < text.len() {
                    self.rows.push((message, sequence, origin));
                    return Ok(Advance::Yield);
                }
            }
        }
        self.end = ScanPosition::Boundary {
            sequence_id: sequence,
        };
        self.rows.push((message, sequence, origin));
        Ok(Advance::Continue)
    }

    fn finish(
        self,
        member: &Member,
        start: &ScanPosition,
        tail: i64,
        raw_rows: usize,
        invalid: bool,
    ) -> DbResult<Capture> {
        let blocked = invalid
            || (self.end == *start
                && !matches!(start, ScanPosition::Boundary { sequence_id } if *sequence_id == tail));
        let fingerprint = hash(encoded(&(
            "ember-topic-source-v1",
            &member.id,
            member.generation,
            start,
            &self.end,
            tail,
            &self.rows,
            &self.gaps,
            &self.fragments,
            blocked,
        ))?);
        Ok(Capture {
            end: self.end,
            fragments: self.fragments,
            fingerprint,
            raw_rows,
            gaps: self.gaps,
            blocked,
        })
    }
}

fn fit_fragment(
    member: &Member,
    mut fragment: SourceFragment,
    text: &str,
    budget: usize,
) -> DbResult<Option<(SourceFragment, usize)>> {
    // A SHA-256 hex digest always occupies 64 JSON bytes; hash only the winning span.
    fragment.id = "0".repeat(64);
    let mut low = fragment.start;
    let mut high = text.len().min(fragment.start.saturating_add(budget));
    let mut bytes = 0;
    while low < high {
        let middle = low + (high - low).div_ceil(2);
        let mut stop = middle;
        while !text.is_char_boundary(stop) {
            stop -= 1;
        }
        let chunk = text
            .get(fragment.start..stop)
            .ok_or_else(|| DbError::Serialization("invalid recap source byte span".into()))?;
        chunk.clone_into(&mut fragment.text);
        let size = encoded(&fragment)?.len();
        if size <= budget {
            // Search raw byte offsets; round down only for measuring a valid span.
            low = middle;
            bytes = size;
        } else {
            high = middle - 1;
        }
    }
    let mut stop = low;
    while !text.is_char_boundary(stop) {
        stop -= 1;
    }
    if stop == fragment.start {
        return Ok(None);
    }
    fragment.id = hash(encoded(&(
        &member.id,
        &fragment.message_id,
        member.generation,
        fragment.part,
        fragment.start,
        stop,
        &fragment.digest,
    ))?);
    let chunk = text
        .get(fragment.start..stop)
        .ok_or_else(|| DbError::Serialization("invalid recap source byte span".into()))?;
    chunk.clone_into(&mut fragment.text);
    Ok(Some((fragment, bytes)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ContinueOutcome, Database, UserContent};
    use phoenix_core::domain::{llm_types::ContentBlock, sm_state::ConvState};
    use phoenix_core::llm_language::LlmLanguage;

    async fn setup() -> (Database, String, String) {
        let db = Database::open_in_memory().await.unwrap();
        db.get_or_create_coordinator(None, LlmLanguage::default())
            .await
            .unwrap();
        let mut tx = db.pool().begin().await.unwrap();
        let (product, head) = owner(&mut tx).await.unwrap().unwrap();
        tx.commit().await.unwrap();
        (db, product, head)
    }

    async fn tool_rows(db: &Database, transcript: &str, count: i64) {
        crate::list_write::query(
            "WITH RECURSIVE numbers(n) AS (SELECT 1 UNION ALL SELECT n+1 FROM numbers WHERE n<?2)
             INSERT INTO messages(message_id, conversation_id, sequence_id, message_type, content, created_at)
             SELECT ?1 || '-tool-' || n, ?1, n*3, 'tool', 'ignored opaque payload', '2025-01-01T00:00:00Z'
             FROM numbers ORDER BY n",
        )
        .bind(transcript)
        .bind(count)
        .execute(db.pool())
        .await
        .unwrap();
    }

    async fn advance_head(db: &Database, transcript: &str) -> String {
        db.update_conversation_state(
            transcript,
            &ConvState::ContextExhausted {
                summary: "Continue".to_owned(),
            },
        )
        .await
        .unwrap();
        match db.continue_conversation(transcript).await.unwrap() {
            ContinueOutcome::Created(next) => next.id,
            outcome @ (ContinueOutcome::AlreadyContinued(_)
            | ContinueOutcome::ParentNotContextExhausted { .. }) => {
                panic!("expected continuation: {outcome:?}")
            }
        }
    }

    #[tokio::test]
    async fn seed_counts_physical_sparse_rows_in_at_most_four_actual_members() {
        let (db, product, mut head) = setup().await;
        let mut ids = Vec::new();
        for count in [1, 1, 1, 900] {
            tool_rows(&db, &head, count).await;
            ids.push(head.clone());
            head = advance_head(&db, &head).await;
        }
        tool_rows(&db, &head, 900).await;
        ids.push(head.clone());
        let mut tx = db.pool().begin().await.unwrap();
        let window = seed(&mut tx, &product, &head).await.unwrap();
        assert_eq!(
            window
                .iter()
                .map(|(m, _)| m.id.as_str())
                .collect::<Vec<_>>(),
            ids[1..]
        );
        assert_eq!(window.last().unwrap().0.tail, 2700);
        assert_eq!(
            successor(&mut tx, &product, &ids[1])
                .await
                .unwrap()
                .unwrap()
                .id,
            ids[2]
        );
        assert!(successor(&mut tx, &product, &head).await.unwrap().is_none());
        assert!(member(&mut tx, "another product", &head)
            .await
            .unwrap()
            .is_none());
        tx.commit().await.unwrap();

        head = advance_head(&db, &head).await;
        tool_rows(&db, &head, 1200).await;
        let mut tx = db.pool().begin().await.unwrap();
        let window = seed(&mut tx, &product, &head).await.unwrap();
        assert_eq!(window.len(), 2);
        let (previous, exclusive) = &window[0];
        assert_eq!(previous.id, ids[4]);
        assert_eq!(*exclusive, 156); // 900 - (2048 - 1200) = 52 omitted physical rows.
    }

    #[tokio::test]
    async fn pages_skip_tool_rows_and_resume_exact_utf8_with_frozen_tail() {
        let (db, product, head) = setup().await;
        tool_rows(&db, &head, 257).await;
        let text = "🔥〽\"\n".repeat(1100);
        db.add_message_with_seq_and_origin(
            "utf8",
            &head,
            800,
            &MessageContent::User(UserContent::new(&text)),
            None,
            None,
            &InputOrigin::UserApi,
        )
        .await
        .unwrap();
        let start = ScanPosition::Boundary { sequence_id: 0 };
        let mut tx = db.pool().begin().await.unwrap();
        let frozen = member(&mut tx, &product, &head).await.unwrap().unwrap();
        let tool_page = capture(&mut tx, &frozen, &start, frozen.tail)
            .await
            .unwrap();
        assert!(!tool_page.blocked);
        assert_eq!(tool_page.raw_rows, 256);
        assert!(tool_page.fragments.is_empty());
        assert_eq!(seq(&tool_page.end), 768);
        let first = capture(&mut tx, &frozen, &tool_page.end, frozen.tail)
            .await
            .unwrap();
        assert!(!first.blocked);
        assert_eq!(first.fragments.len(), 1);
        assert!(matches!(
            first.end,
            ScanPosition::Fragment {
                sequence_id: 800,
                ..
            }
        ));
        let mut text_read = first.fragments[0].text.clone();
        assert!(text.is_char_boundary(text_read.len()));
        assert!(encoded(&first.fragments).unwrap().len() <= SOURCE_BYTES);
        tx.commit().await.unwrap();

        db.add_message_with_seq_and_origin(
            "after-freeze",
            &head,
            801,
            &MessageContent::User(UserContent::new("not yet")),
            None,
            None,
            &InputOrigin::UserApi,
        )
        .await
        .unwrap();
        let mut tx = db.pool().begin().await.unwrap();
        let current = member(&mut tx, &product, &head).await.unwrap().unwrap();
        let replay = capture(&mut tx, &current, &tool_page.end, frozen.tail)
            .await
            .unwrap();
        assert_eq!(replay.end, first.end);
        assert_eq!(replay.fingerprint, first.fingerprint);
        let mut end = first.end;
        while end != (ScanPosition::Boundary { sequence_id: 800 }) {
            let suffix = capture(&mut tx, &current, &end, frozen.tail).await.unwrap();
            assert!(!suffix.blocked);
            assert_eq!(suffix.fragments[0].start, text_read.len());
            assert_eq!(suffix.fragments[0].digest, first.fragments[0].digest);
            text_read.push_str(&suffix.fragments[0].text);
            end = suffix.end;
        }
        assert_eq!(text_read, text);
        tx.commit().await.unwrap();

        sqlx::query("UPDATE messages SET content=?1 WHERE message_id='utf8'")
            .bind(
                MessageContent::User(UserContent::new("changed original"))
                    .to_stored_json()
                    .to_string(),
            )
            .execute(db.pool())
            .await
            .unwrap();
        let mut tx = db.pool().begin().await.unwrap();
        let invalid = capture(&mut tx, &current, &replay.end, frozen.tail)
            .await
            .unwrap();
        assert!(invalid.blocked);
        assert_eq!(invalid.end, replay.end);
        assert!(invalid.fragments.is_empty());
    }

    #[tokio::test]
    async fn watch_fact_requires_an_exact_accepted_local_event() {
        use phoenix_core::task_source::Priority;

        let (db, _, head) = setup().await;
        let watched = db
            .create_conversation("shadow-watch", "Fixture", "/tmp", true, None, None)
            .await
            .unwrap();
        db.watch_product_conversation(&watched.product_conversation_id)
            .await
            .unwrap();
        db.update_conversation_state(
            &watched.id,
            &ConvState::AwaitingTaskApproval {
                task_file: "tasks/12345-p1-ready--example.md".into(),
                title: "Fixture".into(),
                priority: Priority::P1,
                plan: "Review".into(),
                reviewed_proposal: None,
            },
        )
        .await
        .unwrap();
        let events = db.pending_coordinator_watch_events(2).await.unwrap();
        let event = &events[0].event_id;
        let mut tx = db.pool().begin().await.unwrap();
        assert!(watch_fact(&mut tx, &head, event, event)
            .await
            .unwrap()
            .is_none());
        sqlx::query("UPDATE coordinator_watch_events SET delivery_state='accepted', accepted_transcript_id=?2 WHERE event_id=?1")
            .bind(event).bind(&head).execute(&mut *tx).await.unwrap();
        assert!(watch_fact(&mut tx, &head, "different-message", event)
            .await
            .unwrap()
            .is_none());
        assert!(watch_fact(&mut tx, &watched.id, event, event)
            .await
            .unwrap()
            .is_none());
        assert!(matches!(
            watch_fact(&mut tx, &head, event, event).await.unwrap(),
            Some(SourceFact::Waiting)
        ));
    }

    #[tokio::test]
    async fn source_typing_precedes_inference_and_unreadable_rows_leave_exact_gaps() {
        use phoenix_core::domain::db_schema::coordinator_question_reply_message_id;
        let (db, product, head) = setup().await;
        let mut meta = UserContent::new("not human intent");
        meta.is_meta = true;
        let reply = coordinator_question_reply_message_id("fixture");
        for (id, sequence, content, origin) in [
            ("meta", 1, MessageContent::User(meta), InputOrigin::UserApi),
            (
                "history",
                2,
                MessageContent::User(UserContent::new("unknown origin")),
                InputOrigin::UnknownHistorical,
            ),
            (
                &reply,
                3,
                MessageContent::User(UserContent::new("actual reply")),
                InputOrigin::CoordinatorQuestionReply,
            ),
            (
                "report",
                4,
                MessageContent::User(UserContent::new("[looks finished]")),
                InputOrigin::InternalConversation {
                    product_conversation_id: product.parse().unwrap(),
                    transcript_id: head.clone(),
                    source_call: None,
                },
            ),
            (
                "agent",
                5,
                MessageContent::Agent(vec![ContentBlock::Text {
                    text: "assistant suggestion".into(),
                }]),
                InputOrigin::SystemGenerated,
            ),
            (
                "malformed",
                6,
                MessageContent::User(UserContent::new("not readable anymore")),
                InputOrigin::UserApi,
            ),
            (
                "pending",
                7,
                MessageContent::User(UserContent::new("do not skip to here")),
                InputOrigin::UserApi,
            ),
        ] {
            db.add_message_with_seq_and_origin(id, &head, sequence, &content, None, None, &origin)
                .await
                .unwrap();
        }
        sqlx::query("UPDATE messages SET content='{' WHERE message_id='malformed'")
            .execute(db.pool())
            .await
            .unwrap();
        let mut tx = db.pool().begin().await.unwrap();
        let member = member(&mut tx, &product, &head).await.unwrap().unwrap();
        let page = capture(
            &mut tx,
            &member,
            &ScanPosition::Boundary { sequence_id: 0 },
            member.tail,
        )
        .await
        .unwrap();
        assert_eq!(page.fragments.len(), 4);
        assert!(matches!(page.fragments[0].kind, SourceKind::User));
        assert!(matches!(page.fragments[1].kind, SourceKind::Report));
        assert!(page.fragments[1].fact.is_none());
        assert!(matches!(page.fragments[2].kind, SourceKind::Assistant));
        assert_eq!(page.gaps, vec![6]);
        assert_eq!(seq(&page.end), 7);
        assert_eq!(page.fragments[3].message_id, "pending");
    }
}
