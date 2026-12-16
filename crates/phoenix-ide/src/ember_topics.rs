use std::sync::Arc;

use futures::FutureExt;
use phoenix_db::{
    coordinator_scanner::ScanMetrics,
    ember_topics::{Inference, Step, INSTRUCTIONS},
    DbResult,
};
use phoenix_llm::LlmService;
use phoenix_time::{Duration, Instant};
use tokio::sync::Notify;

use crate::{
    coordinator_scanner::{metrics, model, ScannerWake},
    runtime::RuntimeManager,
};

const COALESCE: Duration = Duration::from_millis(250);
const RECONCILE: Duration = Duration::from_secs(30);

pub(crate) fn start(runtime: Arc<RuntimeManager>, wake: &ScannerWake) {
    if let Some(hint) = wake.begin_once() {
        tokio::spawn(async move {
            if std::panic::AssertUnwindSafe(run(runtime, hint))
                .catch_unwind()
                .await
                .is_err()
            {
                tracing::error!(
                    "Ember recap scanner stopped unexpectedly; normal Ember is unaffected"
                );
            }
        });
    }
}

async fn run(runtime: Arc<RuntimeManager>, hint: Arc<Notify>) {
    let mut closed = runtime.fatal_local_authority_receiver();
    while !runtime.local_authority_is_closed() {
        let wait = tokio::select! {
            biased;
            _ = closed.changed() => return,
            result = pass(&runtime) => match result {
                Ok(true) => COALESCE,
                Ok(false) => RECONCILE,
                Err(_) => {
                    tracing::warn!("Ember recap index operation failed; will retry");
                    RECONCILE
                }
            },
        };
        tokio::select! {
            biased;
            _ = closed.changed() => return,
            () = phoenix_time::timer::sleep(wait) => {},
            () = hint.notified() => {
                tokio::select! {
                    biased;
                    _ = closed.changed() => return,
                    () = phoenix_time::timer::sleep(COALESCE) => {},
                }
            },
        }
    }
}

async fn pass(runtime: &RuntimeManager) -> DbResult<bool> {
    if !runtime.db().ember_topic_is_on().await? {
        return Ok(false);
    }
    let service = model::eligible_service(runtime.model_registry());
    let Ok(authority) = runtime.acquire_local_authority_pass() else {
        return Ok(false);
    };
    let step = runtime
        .db()
        .ember_topic_prepare(now(), service.is_some())
        .await?;
    drop(authority);
    let prepared = match step {
        Step::Idle => return Ok(false),
        Step::Progress => return Ok(true),
        Step::Ready(prepared) => prepared,
    };
    let Some(service) = service else {
        return Ok(false);
    };
    let Ok(request) =
        model::BoundedRequest::for_cache_key(INSTRUCTIONS, &prepared.batch, "ember-topic-recap-v1")
    else {
        tracing::warn!("Ember recap refused an oversized model request");
        return Ok(false);
    };
    let Ok(authority) = runtime.acquire_local_authority_pass() else {
        return Ok(false);
    };
    let attempt = runtime
        .db()
        .ember_topic_reserve(*prepared, request.content_bytes(), now())
        .await?;
    drop(authority);
    let Some(attempt) = attempt else {
        return Ok(false);
    };
    let (result, usage) = infer(service.as_ref(), &request).await;
    if let Ok(_authority) = runtime.acquire_local_authority_pass() {
        runtime
            .db()
            .ember_topic_finish(attempt, result, usage, now())
            .await?;
    }
    Ok(true)
}

async fn infer(
    service: &dyn LlmService,
    request: &model::BoundedRequest,
) -> (Result<Inference, &'static str>, ScanMetrics) {
    let start = Instant::now();
    let completion =
        std::panic::AssertUnwindSafe(service.complete(request.request())).catch_unwind();
    let result = phoenix_time::timer::timeout(model::TIMEOUT, completion).await;
    let elapsed_ms = u64::try_from(start.elapsed().as_millis()).unwrap_or(u64::MAX);
    if let Ok(Ok(Ok(response))) = result {
        let proposal = model::complete_text(&response)
            .and_then(|text| serde_json::from_str(&text).map_err(|_| "invalid recap output"));
        (proposal, metrics(&response, elapsed_ms))
    } else {
        (
            Err("recap inference unavailable"),
            ScanMetrics {
                elapsed_ms,
                usage: None,
            },
        )
    }
}

pub(crate) fn selected_provider(runtime: &RuntimeManager) -> Option<&'static str> {
    model::eligible_service(runtime.model_registry()).map(|service| {
        if service.uses_codex_bridge() {
            "Codex"
        } else {
            "OpenAI Responses"
        }
    })
}

pub(crate) fn now() -> i64 {
    phoenix_time::utc_now().timestamp_micros()
}
