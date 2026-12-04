//! The list stream against random sequences of list writes made through the
//! real write paths: after each step settles, the latest list the stream sent
//! equals the list read, and a write rolled back sends nothing.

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

type ListStream =
    std::pin::Pin<Box<dyn futures::Stream<Item = ProductConversationsSnapshot> + Send>>;

#[derive(Debug, Clone)]
enum Step {
    Create,
    Close(usize),
    Rename(usize, u8),
    MarkUnread(usize),
    MarkRead(usize),
    Working(usize),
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
        any::<usize>().prop_map(Step::Close),
        (any::<usize>(), any::<u8>()).prop_map(|(at, title)| Step::Rename(at, title)),
        any::<usize>().prop_map(Step::MarkUnread),
        any::<usize>().prop_map(Step::MarkRead),
        any::<usize>().prop_map(Step::Working),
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
        // A refusal (a closed conversation, say) is a step that changes nothing.
        let _ = create_router(self.state.clone())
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

    /// Applies `step`; true when it is a write that was rolled back.
    async fn apply(&mut self, step: &Step) -> bool {
        let db = self.state.db.clone();
        match step {
            Step::Create => self.create().await,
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
                let action = if matches!(step, Step::MarkUnread(_)) {
                    "unread"
                } else {
                    "read"
                };
                self.send(
                    "POST",
                    format!("/api/product-conversations/{}/{action}", product.as_str()),
                    Body::empty(),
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
                return true;
            }
        }
        false
    }
}

fn list_json(list: &crate::api::types::ProductConversationListResponse) -> serde_json::Value {
    serde_json::to_value(list).unwrap()
}

async fn run(steps: Vec<Step>) {
    let mut fixture = Fixture {
        state: make_test_state().await,
        roots: Vec::new(),
        next: 0,
    };
    fixture.create().await;
    fixture.create().await;
    let changes = crate::db::list_write::subscribe();
    let mut stream: ListStream = Box::pin(
        list_snapshots(fixture.state.clone(), ListLifecycle::All, changes)
            .await
            .unwrap(),
    );
    let mut latest = list_json(&stream.next().await.unwrap().list);
    for step in &steps {
        let rolled_back = fixture.apply(step).await;
        let expected = list_json(
            &read_product_conversation_list(&fixture.state.db, ListLifecycle::All)
                .await
                .unwrap(),
        );
        if rolled_back {
            let quiet = tokio::time::timeout(super::LIST_CHANGE_SETTLE * 10, stream.next()).await;
            assert!(
                quiet.is_err(),
                "a rolled-back write sent a list after {step:?}"
            );
        } else {
            while latest != expected {
                let snapshot = tokio::time::timeout(Duration::from_secs(3), stream.next())
                    .await
                    .unwrap_or_else(|_| panic!("no fresh list after {step:?}"))
                    .expect("the stream stays open");
                latest = list_json(&snapshot.list);
            }
        }
        assert_eq!(latest, expected, "after {step:?}");
    }
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 12, max_shrink_iters: 16, ..ProptestConfig::default() })]

    #[test]
    fn list_stream_tracks_list_writes(steps in proptest::collection::vec(step(), 1..10)) {
        tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(run(steps));
    }
}
