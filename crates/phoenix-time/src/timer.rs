//! Timers driven by the local Tokio runtime, including its virtual test clock.

use std::future::IntoFuture;

pub use tokio::time::{error, Duration, Instant, Interval, MissedTickBehavior, Sleep, Timeout};

#[cfg(any(test, feature = "test-support"))]
pub use tokio::time::{advance, pause, resume};

#[track_caller]
#[allow(clippy::disallowed_methods)]
pub fn sleep(duration: Duration) -> Sleep {
    tokio::time::sleep(duration)
}

#[track_caller]
#[allow(clippy::disallowed_methods)]
pub fn sleep_until(deadline: Instant) -> Sleep {
    tokio::time::sleep_until(deadline)
}

#[track_caller]
#[allow(clippy::disallowed_methods)]
pub fn timeout<F: IntoFuture>(duration: Duration, future: F) -> Timeout<F::IntoFuture> {
    tokio::time::timeout(duration, future)
}

#[track_caller]
#[allow(clippy::disallowed_methods)]
pub fn timeout_at<F: IntoFuture>(deadline: Instant, future: F) -> Timeout<F::IntoFuture> {
    tokio::time::timeout_at(deadline, future)
}

#[must_use]
#[track_caller]
#[allow(clippy::disallowed_methods)]
pub fn interval(period: Duration) -> Interval {
    tokio::time::interval(period)
}
