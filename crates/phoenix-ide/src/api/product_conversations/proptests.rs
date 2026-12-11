//! The list stream against random sequences of list writes made through the
//! real write paths, with more streams connecting along the way: once the
//! writes settle, the latest list each stream sent equals the list read, and
//! a write rolled back sends nothing.

use super::{
    close_product_conversation, list_snapshots, read_product_conversation_list, ListLifecycle,
};
use crate::api::handlers::{create_router, hard_delete_cascade_tests::make_test_state};
use crate::api::wire::ProductConversationsSnapshot;
use crate::api::AppState;
use crate::db::{ConvState, MessageContent};
use axum::body::Body;
use axum::extract::{Path, State};
use axum::http::Request;
use futures::StreamExt as _;
use proptest::prelude::*;
use std::time::Duration;
use tower::ServiceExt as _;

pub(super) fn awaiting_approval() -> ConvState {
    ConvState::AwaitingTaskApproval {
        task_file: "tasks/x.md".into(),
        title: "t".into(),
        priority: phoenix_core::task_source::Priority::P1,
        plan: "plan".into(),
        reviewed_proposal: None,
    }
}

pub(super) fn awaiting_question() -> ConvState {
    ConvState::AwaitingUserResponse {
        ask_message_id: None,
        questions: vec![],
        tool_use_id: "t1".into(),
        request_authority: phoenix_core::domain::sm_state::QuestionRequestAuthority::new(),
    }
}

enum Applied {
    Write,
    RolledBack,
    Connect,
}

type ListStream =
    std::pin::Pin<Box<dyn futures::Stream<Item = ProductConversationsSnapshot> + Send>>;

#[derive(Debug, Clone)]
enum Step {
    Create,
    CreatePending,
    CompleteCreation,
    Connect,
    Close(usize),
    Rename(usize, u8),
    MarkUnread(usize),
    MarkRead(usize),
    Working(usize),
    AwaitApproval(usize),
    AwaitQuestion(usize),
    Idle(usize),
    Message(usize),
    Continue(usize),
    Watch(usize),
    PullRequest(usize, u8),
    RolledBack(usize),
}

fn step() -> impl Strategy<Value = Step> {
    prop_oneof![
        Just(Step::Create),
        Just(Step::CreatePending),
        Just(Step::CompleteCreation),
        Just(Step::Connect),
        any::<usize>().prop_map(Step::Close),
        (any::<usize>(), any::<u8>()).prop_map(|(at, title)| Step::Rename(at, title)),
        any::<usize>().prop_map(Step::MarkUnread),
        any::<usize>().prop_map(Step::MarkRead),
        any::<usize>().prop_map(Step::Working),
        any::<usize>().prop_map(Step::AwaitApproval),
        any::<usize>().prop_map(Step::AwaitQuestion),
        any::<usize>().prop_map(Step::Idle),
        any::<usize>().prop_map(Step::Message),
        any::<usize>().prop_map(Step::Continue),
        any::<usize>().prop_map(Step::Watch),
        (any::<usize>(), 1..u8::MAX).prop_map(|(at, number)| Step::PullRequest(at, number)),
        any::<usize>().prop_map(Step::RolledBack),
    ]
}

struct Fixture {
    state: AppState,
    roots: Vec<crate::db::Conversation>,
    next: usize,
}

impl Fixture {
    fn root(&self, at: usize) -> &crate::db::Conversation {
        &self.roots[at % self.roots.len()]
    }

    fn fresh_id(&mut self, prefix: &str) -> String {
        self.next += 1;
        format!("{prefix}-{}", self.next)
    }

    async fn create(&mut self) {
        let id = self.fresh_id("root");
        let conversation = self
            .state
            .db
            .create_conversation(&id, &id, "/tmp", true, None, None)
            .await
            .unwrap();
        self.roots.push(conversation);
    }

    async fn send(&self, method: &str, uri: String, body: Body) {
        // A refusal (a closed conversation, say) is a step that changes
        // nothing; a malformed request would be a broken step.
        let response = create_router(self.state.clone())
            .oneshot(
                Request::builder()
                    .method(method)
                    .uri(uri)
                    .header("content-type", "application/json")
                    .body(body)
                    .unwrap(),
            )
            .await
            .unwrap();
        assert!(
            !matches!(response.status().as_u16(), 400 | 415 | 422),
            "malformed step request: {}",
            response.status()
        );
    }

    async fn continue_root(&mut self, at: usize) {
        let db = self.state.db.clone();

        let root = self.root(at).id.clone();
        let key = self.fresh_id("opening");
        let exhausted = ConvState::ContextExhausted {
            summary: "exhausted".to_string(),
        };
        if db
            .update_conversation_state(&root, &exhausted)
            .await
            .is_ok()
        {
            let _ = db
                .continue_conversation_with_intent(
                    &root,
                    crate::db::NewContinuationDispatchIntent::user_authorized(
                        phoenix_workflow::ClientTurnKey::try_from(key).unwrap(),
                        "handoff".to_string(),
                        None,
                    ),
                )
                .await;
        }
    }

    async fn observe_pull_request(&self, at: usize, number: u8) {
        let db = self.state.db.clone();

        let scope: String =
            sqlx::query_scalar("SELECT work_scope_id FROM conversations WHERE id = ?1")
                .bind(&self.root(at).id)
                .fetch_one(db.pool())
                .await
                .unwrap();
        let scope = phoenix_core::work_scope::WorkScopeId::parse(scope).unwrap();
        let _ = db
            .upsert_work_scope_pr_observations(
                &scope,
                &[crate::db::WorkScopePrObservation {
                    repo_owner: "acme".to_string(),
                    repo_name: "repo".to_string(),
                    pr_number: u64::from(number),
                    title: format!("PR {number}"),
                    url: format!("https://example.test/acme/repo/{number}"),
                    state: "OPEN".to_string(),
                    draft: false,
                    display_state: crate::api::PrDisplayState::Open,
                    base: "main".to_string(),
                    head: "feature".to_string(),
                    github_updated_at: None,
                }],
            )
            .await;
    }

    /// A root whose creation job is still pending, so the list leaves it out.
    async fn create_pending(&mut self) {
        let id = self.fresh_id("pending");
        let message = self.fresh_id("pending-message");
        self.state
            .db
            .create_conversation(&id, &id, "/tmp", true, None, None)
            .await
            .unwrap();
        self.state
            .db
            .insert_conversation_creation_job(&crate::db::InsertConversationCreationJob {
                id: format!("job-{id}"),
                conversation_id: id.clone(),
                message_id: Some(message.clone()),
                intent: crate::db::ConversationCreationIntent {
                    access_plan: None,
                    cwd: "/tmp".to_string(),
                    model: None,
                    effort: None,
                    text: "pending".to_string(),
                    expansion_preflighted: false,
                    llm_text: None,
                    skill_invocation: None,
                    message_id: message,
                    images: vec![],
                    files: vec![],
                    mode: None,
                    base_branch: None,
                    checkout_ref: None,
                    seed_parent_id: None,
                    seed_label: None,
                    approved_task: None,
                },
            })
            .await
            .unwrap();
    }

    /// Completes one pending creation job, which lists its root.
    async fn complete_creation(&self) {
        use phoenix_core::domain::creation_protocol::{
            CreationClaimToken, CreationStatus, CreationWorkerId,
        };
        let claimed = self
            .state
            .db
            .claim_next_conversation_creation_job(
                &CreationWorkerId("proptest".into()),
                &CreationClaimToken("proptest".into()),
                phoenix_time::utc_now(),
                chrono::Duration::minutes(1),
            )
            .await
            .unwrap();
        let crate::db::CreationClaimOutcome::Claimed(job) = claimed else {
            return;
        };
        let CreationStatus::Claimed(claim) = job.protocol.status else {
            return;
        };
        let _ = self
            .state
            .db
            .complete_conversation_creation_job(&job.id, &claim, phoenix_time::utc_now())
            .await;
    }

    /// Applies `step`.
    async fn apply(&mut self, step: &Step) -> Applied {
        let db = self.state.db.clone();
        match step {
            Step::Create => self.create().await,
            Step::CreatePending => self.create_pending().await,
            Step::CompleteCreation => self.complete_creation().await,
            Step::Connect => return Applied::Connect,
            Step::Close(at) => {
                let id = self.root(*at).id.clone();
                let _ = close_product_conversation(State(self.state.clone()), Path(id)).await;
            }
            Step::Rename(at, title) => {
                let product = self.root(*at).product_conversation_id.clone();
                let body = Body::from(format!(r#"{{"title":"Title {title}"}}"#));
                self.send(
                    "PATCH",
                    format!("/api/product-conversations/{}/title", product.as_str()),
                    body,
                )
                .await;
            }
            Step::MarkUnread(at) | Step::MarkRead(at) => {
                let product = self.root(*at).product_conversation_id.clone();
                let (action, body) = if matches!(step, Step::MarkUnread(_)) {
                    ("unread", "")
                } else {
                    ("read", r#"{"kind":"acknowledged"}"#)
                };
                self.send(
                    "POST",
                    format!("/api/product-conversations/{}/{action}", product.as_str()),
                    Body::from(body),
                )
                .await;
            }
            Step::Working(at) => {
                let _ = db
                    .update_conversation_state(
                        &self.root(*at).id,
                        &ConvState::LlmRequesting { attempt: 1 },
                    )
                    .await;
            }
            Step::AwaitApproval(at) => {
                let _ = db
                    .update_conversation_state(&self.root(*at).id, &awaiting_approval())
                    .await;
            }
            Step::AwaitQuestion(at) => {
                let _ = db
                    .update_conversation_state(&self.root(*at).id, &awaiting_question())
                    .await;
            }
            Step::Idle(at) => {
                let _ = db
                    .update_conversation_state(&self.root(*at).id, &ConvState::Idle)
                    .await;
            }
            Step::Message(at) => {
                let root = self.root(*at).id.clone();
                let id = self.fresh_id("message");
                let _ = db
                    .add_message(&id, &root, &MessageContent::user("hello"), None, None)
                    .await;
            }
            Step::Continue(at) => self.continue_root(*at).await,
            Step::Watch(at) => {
                let _ = db
                    .watch_product_conversation(&self.root(*at).product_conversation_id)
                    .await;
            }
            Step::PullRequest(at, number) => self.observe_pull_request(*at, *number).await,
            Step::RolledBack(at) => {
                let mut tx = db.pool().begin().await.unwrap();
                crate::db::list_write::query(
                    "UPDATE conversations SET title = 'rolled back' WHERE id = ?1",
                )
                .bind(&self.root(*at).id)
                .execute(&mut *tx)
                .await
                .unwrap();
                tx.rollback().await.unwrap();
                return Applied::RolledBack;
            }
        }
        Applied::Write
    }
}

fn list_json(list: &crate::api::types::ProductConversationListResponse) -> serde_json::Value {
    serde_json::to_value(list).unwrap()
}

struct Connected {
    stream: ListStream,
    latest: serde_json::Value,
    sequence_id: i64,
}

async fn connect(state: &AppState) -> Connected {
    let changes = crate::db::list_write::subscribe();
    let mut stream: ListStream = Box::pin(
        list_snapshots(state.clone(), ListLifecycle::All, changes)
            .await
            .unwrap(),
    );
    let first = stream.next().await.unwrap();
    Connected {
        stream,
        latest: list_json(&first.list),
        sequence_id: first.sequence_id,
    }
}

/// Each step with whether the streams are checked after it. Unchecked steps
/// land within one settling interval of the next, so a stream can connect
/// between two writes the shared reader has not read yet.
async fn run(steps: Vec<(Step, bool)>) {
    use futures::FutureExt as _;
    let mut fixture = Fixture {
        state: make_test_state().await,
        roots: Vec::new(),
        next: 0,
    };
    fixture.create().await;
    fixture.create().await;
    let mut streams = vec![connect(&fixture.state).await];
    let mut unchecked = false;
    let last = steps.len() - 1;
    for (at, (step, checked)) in steps.iter().enumerate() {
        let applied = fixture.apply(step).await;
        if matches!(applied, Applied::Connect) {
            streams.push(connect(&fixture.state).await);
        }
        if !checked && at != last {
            unchecked = true;
            continue;
        }
        let expected = list_json(
            &read_product_conversation_list(&fixture.state.db, ListLifecycle::All)
                .await
                .unwrap(),
        );
        if matches!(applied, Applied::RolledBack) && !unchecked {
            let quiet = phoenix_time::timer::timeout(
                super::LIST_CHANGE_SETTLE * 10,
                streams[0].stream.next(),
            )
            .await;
            assert!(
                quiet.is_err(),
                "a rolled-back write sent a list after {step:?}"
            );
            for connected in &mut streams[1..] {
                assert!(
                    connected.stream.next().now_or_never().is_none(),
                    "a rolled-back write sent a list after {step:?}"
                );
            }
        }
        for (index, connected) in streams.iter_mut().enumerate() {
            while connected.latest != expected {
                let snapshot =
                    phoenix_time::timer::timeout(Duration::from_secs(3), connected.stream.next())
                        .await
                        .unwrap_or_else(|_| {
                            panic!("stream {index} got no fresh list after {step:?}")
                        })
                        .expect("the stream stays open");
                assert!(
                    snapshot.sequence_id > connected.sequence_id,
                    "stream {index} sent sequence {} after {}",
                    snapshot.sequence_id,
                    connected.sequence_id
                );
                connected.sequence_id = snapshot.sequence_id;
                connected.latest = list_json(&snapshot.list);
            }
        }
        unchecked = false;
    }
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 12, max_shrink_iters: 16, ..ProptestConfig::default() })]

    #[test]
    fn list_stream_tracks_list_writes(
        steps in proptest::collection::vec((step(), any::<bool>()), 1..12)
    ) {
        tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(run(steps));
    }
}
