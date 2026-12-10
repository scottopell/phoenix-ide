use std::cell::Cell;
use std::future::pending;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use super::{timeout_with, timer, DeadlineElapsed, Duration};

#[tokio::test(start_paused = true)]
async fn an_overdue_request_expires_before_polling_a_ready_provider_on_resume() {
    let elapsed = Cell::new(Duration::ZERO);
    let provider_polls = Cell::new(0);
    let operation = std::future::poll_fn(|cx| {
        provider_polls.set(provider_polls.get() + 1);
        if provider_polls.get() == 1 {
            cx.waker().wake_by_ref();
            elapsed.set(Duration::from_secs(77 * 60));
            return std::task::Poll::Pending;
        }
        std::task::Poll::Ready(())
    });

    let error = timeout_with(|| elapsed.get(), Duration::from_mins(10), operation)
        .await
        .unwrap_err();

    assert_eq!(error.elapsed, Duration::from_mins(77));
    assert_eq!(provider_polls.get(), 1);
}

#[tokio::test(start_paused = true)]
async fn an_overdue_request_expires_when_the_provider_never_wakes() {
    let elapsed_seconds = Arc::new(AtomicU64::new(0));
    let (started_tx, started_rx) = tokio::sync::oneshot::channel();
    let attempt = tokio::spawn({
        let elapsed_seconds = Arc::clone(&elapsed_seconds);
        async move {
            let operation = async {
                started_tx.send(()).unwrap();
                pending::<()>().await;
            };
            timeout_with(
                || Duration::from_secs(elapsed_seconds.load(Ordering::Relaxed)),
                Duration::from_mins(10),
                operation,
            )
            .await
        }
    });
    started_rx.await.unwrap();
    elapsed_seconds.store(Duration::from_mins(77).as_secs(), Ordering::Relaxed);

    let result = timer::timeout(Duration::from_secs(2), attempt)
        .await
        .expect("deadline timer must wake the attempt")
        .unwrap();
    assert_eq!(
        result,
        Err(DeadlineElapsed {
            elapsed: Duration::from_mins(77),
        })
    );
}
