//! When to write a record and what a window counts. Pure, so it is tested without
//! threads or clocks.

use super::{millis, HEALTH_EVERY, TICK};
use serde::Serialize;
use std::time::Duration;

#[derive(Clone, Copy)]
pub(super) struct Thresholds {
    pub slow_acquire: Duration,
    pub stalled_runtime: Duration,
    pub between_records: Duration,
    pub health_every: Duration,
}

impl Thresholds {
    pub const PRODUCTION: Self = Self {
        slow_acquire: Duration::from_secs(2),
        stalled_runtime: Duration::from_secs(2),
        between_records: Duration::from_secs(60),
        health_every: HEALTH_EVERY,
    };
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Trigger {
    SlowAcquire,
    StalledRuntime,
    FatalStop,
}

/// Quiet ticks that end an episode. Longer than the probe's blind spot, which looks
/// quiet but is not recovery: after its acquire times out it pauses, and its next
/// wait has to reach the slow threshold again before it counts.
const QUIET_TICKS: u32 = 16;

#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub(super) struct Window {
    pub peak_in_use: usize,
    pub longest_probe_wait_ms: u64,
    pub longest_silence_ms: u64,
    pub slow_acquires: u64,
    pub stalls: u64,
}

pub(super) struct Policy {
    thresholds: Thresholds,
    window: Window,
    window_since: Duration,
    episode: Option<Trigger>,
    /// The episode is not recorded yet.
    pending: bool,
    quiet: u32,
    written_at: Option<Duration>,
}

impl Policy {
    pub fn new(thresholds: Thresholds) -> Self {
        Self {
            thresholds,
            window: Window::default(),
            window_since: Duration::ZERO,
            episode: None,
            pending: false,
            quiet: 0,
            written_at: None,
        }
    }

    /// The record to write now, if any: one per episode, as early in it as one per
    /// interval allows, so a long trouble cannot replace its onset and one that
    /// starts soon after another is still recorded if it lasts.
    pub fn step(
        &mut self,
        now: Duration,
        silent: u64,
        probe_wait: Option<u64>,
        in_use: usize,
    ) -> Option<Trigger> {
        // A silent runtime cannot poll the probe, so its wait says nothing.
        let probe_wait = probe_wait.filter(|_| silent < millis(TICK * 2));
        let window = &mut self.window;
        window.peak_in_use = window.peak_in_use.max(in_use);
        window.longest_silence_ms = window.longest_silence_ms.max(silent);
        window.longest_probe_wait_ms = window.longest_probe_wait_ms.max(probe_wait.unwrap_or(0));
        let trigger = if silent >= millis(self.thresholds.stalled_runtime) {
            Trigger::StalledRuntime
        } else if probe_wait.is_some_and(|wait| wait >= millis(self.thresholds.slow_acquire)) {
            Trigger::SlowAcquire
        } else {
            self.quiet += 1;
            if self.quiet >= QUIET_TICKS {
                self.episode = None;
            }
            return None;
        };
        self.quiet = 0;
        if self.episode != Some(trigger) {
            self.episode = Some(trigger);
            self.pending = true;
            match trigger {
                Trigger::SlowAcquire => window.slow_acquires += 1,
                Trigger::StalledRuntime => window.stalls += 1,
                Trigger::FatalStop => {}
            }
        }
        let too_soon = self
            .written_at
            .is_some_and(|at| now.saturating_sub(at) < self.thresholds.between_records);
        if !self.pending || too_soon {
            return None;
        }
        self.pending = false;
        self.written_at = Some(now);
        Some(trigger)
    }

    /// The finished window, once one has passed.
    pub fn take_window(&mut self, now: Duration) -> Option<Window> {
        if now.saturating_sub(self.window_since) < self.thresholds.health_every {
            return None;
        }
        self.window_since = now;
        Some(std::mem::take(&mut self.window))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SLOW: Option<u64> = Some(2_000);

    fn at(tick: u32) -> Duration {
        TICK * tick
    }

    #[test]
    fn a_long_episode_is_recorded_and_counted_once() {
        let mut policy = Policy::new(Thresholds::PRODUCTION);
        let written = (0..1_000)
            .filter(|tick| policy.step(at(*tick), 0, SLOW, 10).is_some())
            .count();
        assert_eq!(written, 1, "a sustained episode keeps its onset record");
        let window = policy.take_window(at(1_000)).unwrap();
        assert_eq!((window.slow_acquires, window.stalls), (1, 0));
    }

    /// What the probe really reports during one long starvation: it waits out its
    /// 30 s acquire timeout, pauses for 1 s, and starts waiting from nothing.
    #[test]
    fn a_starvation_longer_than_the_probes_timeout_is_one_episode() {
        let mut policy = Policy::new(Thresholds::PRODUCTION);
        let cycle = Duration::from_secs(31);
        let mut written = Vec::new();
        for tick in 0..4 * 60 * 10 {
            let into = Duration::from_nanos(
                u64::try_from(at(tick).as_nanos() % cycle.as_nanos()).unwrap(),
            );
            let wait = (into < Duration::from_secs(30)).then(|| millis(into));
            if policy.step(at(tick), 0, wait, 10).is_some() {
                written.push(at(tick));
            }
        }
        assert_eq!(written, [Duration::from_secs(2)]);
        assert_eq!(policy.window.slow_acquires, 1);
    }

    #[test]
    fn brief_gaps_do_not_split_an_episode_but_a_quiet_spell_ends_it() {
        let mut policy = Policy::new(Thresholds::PRODUCTION);
        for tick in 0..40 {
            let wait = (tick % QUIET_TICKS == 0).then_some(2_000);
            policy.step(at(tick), 0, wait, 10);
        }
        assert_eq!(policy.window.slow_acquires, 1);
        for tick in 40..40 + QUIET_TICKS {
            policy.step(at(tick), 0, None, 0);
        }
        policy.step(at(40 + QUIET_TICKS), 0, SLOW, 10);
        assert_eq!(policy.window.slow_acquires, 2);
    }

    #[test]
    fn separate_episodes_write_at_most_one_record_an_interval() {
        let mut policy = Policy::new(Thresholds::PRODUCTION);
        let mut written = Vec::new();
        for tick in 0..480 {
            // Two seconds of trouble, then a quiet spell that ends the episode.
            let wait = (tick % (8 + QUIET_TICKS) < 8).then_some(2_000);
            if policy.step(at(tick), 0, wait, 10).is_some() {
                written.push(at(tick));
            }
        }
        assert_eq!(written.len(), 2, "{written:?}");
        assert!(written[1].saturating_sub(written[0]) >= Duration::from_secs(60));
        assert_eq!(
            policy.window.slow_acquires,
            480 / (8 + u64::from(QUIET_TICKS))
        );
    }

    /// First episode at 0 s; second from 30 s, inside the first one's interval.
    fn second_episode_record(lasts_until: u32) -> Vec<Duration> {
        let mut policy = Policy::new(Thresholds::PRODUCTION);
        (0..400)
            .filter(|tick| {
                let trouble = *tick < 8 || (120..lasts_until).contains(tick);
                let wait = trouble.then_some(2_000);
                policy.step(at(*tick), 0, wait, 10).is_some()
            })
            .map(at)
            .collect()
    }

    #[test]
    fn an_episode_inside_the_interval_is_recorded_when_it_outlasts_it() {
        let recorded = second_episode_record(300);
        assert_eq!(recorded, [at(0), Duration::from_secs(60)]);
    }

    #[test]
    fn an_episode_that_ends_inside_the_interval_is_counted_but_not_recorded() {
        assert_eq!(second_episode_record(200), [at(0)]);
    }

    #[test]
    fn a_silent_runtime_is_a_stall_and_its_probe_wait_is_ignored() {
        let mut policy = Policy::new(Thresholds::PRODUCTION);
        assert_eq!(policy.step(at(0), 1_999, Some(9_000), 3), None);
        assert_eq!(
            policy.step(at(1), 2_000, Some(9_000), 3),
            Some(Trigger::StalledRuntime)
        );
        let window = policy.take_window(Duration::from_secs(60)).unwrap();
        assert_eq!(
            window,
            Window {
                peak_in_use: 3,
                longest_probe_wait_ms: 0,
                longest_silence_ms: 2_000,
                slow_acquires: 0,
                stalls: 1,
            }
        );
    }

    #[test]
    fn a_window_is_taken_once_an_interval_and_starts_empty() {
        let mut policy = Policy::new(Thresholds::PRODUCTION);
        policy.step(at(0), 0, Some(10), 7);
        assert!(policy.take_window(Duration::from_millis(59_999)).is_none());
        let window = policy.take_window(Duration::from_secs(60)).unwrap();
        assert_eq!((window.peak_in_use, window.longest_probe_wait_ms), (7, 10));
        assert!(policy.take_window(Duration::from_secs(61)).is_none());
        assert_eq!(
            policy.take_window(Duration::from_secs(120)),
            Some(Window::default())
        );
    }
}
