//! Clock and timer access for Phoenix.
//!
//! Use calendar time for persisted timestamps, and `timer` for scheduling on
//! the local Tokio runtime. Use `DeadlineClock` for a lifetime that must keep
//! advancing when the host is suspended.

use std::future::{poll_fn, Future};
use std::task::Poll;

pub use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

pub mod timer;

// Blocking waits belong on a dedicated thread or blocking task.
#[allow(clippy::disallowed_methods)]
pub fn sleep_blocking(duration: Duration) {
    std::thread::sleep(duration);
}

/// Block for up to `duration`. A signal can interrupt the wait.
///
/// Uses only an async-signal-safe native sleep so forked helpers may call it.
#[cfg(unix)]
pub fn sleep_interruptible(duration: Duration) {
    let Ok(tv_sec) = duration.as_secs().try_into() else {
        return;
    };
    let interval = libc::timespec {
        tv_sec,
        tv_nsec: duration.subsec_nanos().cast_signed().into(),
    };
    // SAFETY: interval is a valid timespec and we do not request a remainder.
    unsafe { libc::nanosleep(&raw const interval, std::ptr::null_mut()) };
}

#[must_use]
#[allow(clippy::disallowed_methods)]
pub fn utc_now() -> chrono::DateTime<chrono::Utc> {
    chrono::Utc::now()
}

#[must_use]
#[allow(clippy::disallowed_methods)]
pub fn local_now() -> chrono::DateTime<chrono::Local> {
    chrono::Local::now()
}

#[must_use]
#[allow(clippy::disallowed_methods)]
pub fn offset_utc_now() -> time::OffsetDateTime {
    time::OffsetDateTime::now_utc()
}

/// A shared native clock value for the Phoenix process and its tmux helper.
#[must_use]
pub fn monotonic_raw_ns() -> Option<u64> {
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    {
        u64::try_from(read_clock(libc::CLOCK_MONOTONIC_RAW)?.as_nanos()).ok()
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        None
    }
}

#[cfg(any(target_vendor = "apple", target_os = "linux"))]
fn read_clock(id: libc::clockid_t) -> Option<Duration> {
    let mut value = std::mem::MaybeUninit::<libc::timespec>::uninit();
    // SAFETY: clock_gettime initializes the supplied timespec on success.
    let value = unsafe {
        if libc::clock_gettime(id, value.as_mut_ptr()) != 0 {
            return None;
        }
        value.assume_init()
    };
    if !(0..1_000_000_000).contains(&value.tv_nsec) {
        return None;
    }
    Some(Duration::new(
        u64::try_from(value.tv_sec).ok()?,
        u32::try_from(value.tv_nsec).ok()?,
    ))
}

fn suspend_inclusive_now() -> Duration {
    #[cfg(target_vendor = "apple")]
    let id = libc::CLOCK_MONOTONIC;
    #[cfg(target_os = "linux")]
    let id = libc::CLOCK_BOOTTIME;

    #[cfg(any(target_vendor = "apple", target_os = "linux"))]
    return read_clock(id).expect("native suspend-inclusive monotonic clock");

    #[cfg(not(any(target_vendor = "apple", target_os = "linux")))]
    {
        static EPOCH: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
        EPOCH.get_or_init(Instant::now).elapsed()
    }
}

/// The clock for an absolute elapsed-time deadline.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeadlineClock {
    /// A monotonic clock that includes suspend on Phoenix server platforms.
    System,
    /// The controllable Tokio clock used by paused-time tests.
    #[cfg(any(test, feature = "test-support"))]
    Virtual,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DeadlineElapsed {
    pub elapsed: Duration,
}

impl DeadlineClock {
    /// Run one future within a fixed elapsed-time budget.
    ///
    /// # Errors
    ///
    /// Returns the measured elapsed time if the deadline expires first.
    pub async fn timeout<T>(
        self,
        budget: Duration,
        operation: impl Future<Output = T>,
    ) -> Result<T, DeadlineElapsed> {
        match self {
            Self::System => timeout_with(suspend_inclusive_now, budget, operation).await,
            #[cfg(any(test, feature = "test-support"))]
            Self::Virtual => {
                let epoch = timer::Instant::now();
                timeout_with(|| epoch.elapsed(), budget, operation).await
            }
        }
    }
}

async fn timeout_with<T>(
    now: impl Fn() -> Duration,
    budget: Duration,
    operation: impl Future<Output = T>,
) -> Result<T, DeadlineElapsed> {
    // Tokio's timer can pause during suspend. Bound the next clock check even
    // when the operation has no I/O that wakes it after resume.
    const RECHECK: Duration = Duration::from_secs(1);

    let started = now();
    let elapsed = || now().saturating_sub(started);
    tokio::pin!(operation);
    let operation = poll_fn(|cx| {
        let elapsed = elapsed();
        if elapsed >= budget {
            return Poll::Ready(Err(DeadlineElapsed { elapsed }));
        }
        operation.as_mut().poll(cx).map(Ok)
    });
    tokio::pin!(operation);

    loop {
        let elapsed = elapsed();
        let remaining = budget.saturating_sub(elapsed);
        if remaining.is_zero() {
            return Err(DeadlineElapsed { elapsed });
        }
        tokio::select! {
            result = &mut operation => return result,
            () = timer::sleep(remaining.min(RECHECK)) => {}
        }
    }
}

#[cfg(test)]
mod tests;
