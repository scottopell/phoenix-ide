use std::time::Duration;

use chrono::SecondsFormat;

/// Time source for deadlines, polling pauses and persisted timestamps.
pub trait Clock {
    /// Monotonic time since an arbitrary fixed origin.
    fn monotonic(&self) -> Duration;
    fn sleep(&self, duration: Duration);
    /// RFC 3339 UTC timestamp with microseconds, as persisted in status files.
    fn timestamp(&self) -> String;
}

pub struct SystemClock {
    origin: phoenix_time::Instant,
}

impl SystemClock {
    #[must_use]
    pub fn new() -> Self {
        Self {
            origin: phoenix_time::Instant::now(),
        }
    }
}

impl Default for SystemClock {
    fn default() -> Self {
        Self::new()
    }
}

impl Clock for SystemClock {
    fn monotonic(&self) -> Duration {
        self.origin.elapsed()
    }

    fn sleep(&self, duration: Duration) {
        phoenix_time::sleep_blocking(duration);
    }

    fn timestamp(&self) -> String {
        phoenix_time::utc_now().to_rfc3339_opts(SecondsFormat::Micros, false)
    }
}
