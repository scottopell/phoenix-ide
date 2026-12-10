//! Gap-free timing of server startup.
//!
//! A [`StartupTimeline`] is always inside exactly one phase until it is finished, so
//! statements added between two [`StartupTimeline::enter`] calls are attributed to the
//! enclosing phase and cannot be untimed. Library code that only borrows a
//! [`StartupObserver`] refines the current phase with nested steps.
//!
//! Phase names and counts are the only payload; callers must not put content, paths or
//! conversation identifiers in either.

use phoenix_time::{Duration, Instant};
use std::borrow::Cow;
use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::future::Future;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::thread::JoinHandle;

/// Event target of every startup line, under the server's own log target so the default
/// filter admits it.
pub const TARGET: &str = "phoenix_ide::startup";

const HEARTBEAT_INTERVAL: Duration = Duration::from_secs(5);
const SUMMARY_LIMIT: usize = 10;

type Counts = BTreeMap<&'static str, u64>;

#[derive(Debug)]
struct Active {
    id: u64,
    path: String,
    started: Instant,
    counts: Counts,
}

#[derive(Debug)]
struct Completed {
    path: String,
    duration: Duration,
}

#[derive(Debug)]
struct State {
    next_id: u64,
    phase: Active,
    steps: Vec<Active>,
    completed: Vec<Completed>,
    phase_count: usize,
    stopped: bool,
}

impl State {
    fn allocate(&mut self, path: String) -> Active {
        let id = self.next_id;
        self.next_id += 1;
        Active {
            id,
            path,
            started: Instant::now(),
            counts: Counts::new(),
        }
    }
}

#[derive(Debug)]
struct Shared {
    state: Mutex<State>,
    stop: Condvar,
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

fn render_counts(counts: &Counts) -> Option<String> {
    let mut rendered = String::new();
    for (name, value) in counts {
        if !rendered.is_empty() {
            rendered.push(' ');
        }
        let _ = write!(rendered, "{name}={value}");
    }
    (!rendered.is_empty()).then_some(rendered)
}

fn millis(duration: Duration) -> u64 {
    u64::try_from(duration.as_millis()).unwrap_or(u64::MAX)
}

fn log_started(path: &str) {
    tracing::info!(target: TARGET, phase = path, "Startup phase started");
}

fn log_completed(path: &str, duration: Duration, counts: &Counts) {
    tracing::info!(
        target: TARGET,
        phase = path,
        duration_ms = millis(duration),
        counts = render_counts(counts),
        "Startup phase complete"
    );
}

fn log_interrupted(path: &str, duration: Duration, counts: &Counts) {
    tracing::warn!(
        target: TARGET,
        phase = path,
        duration_ms = millis(duration),
        counts = render_counts(counts),
        "Startup phase ended without completing"
    );
}

fn heartbeat_loop(shared: &Shared, interval: Duration) {
    let mut phase_id = None;
    let mut beats = 0_u32;
    let mut state = shared.lock();
    while !state.stopped {
        if phase_id != Some(state.phase.id) {
            phase_id = Some(state.phase.id);
            beats = 0;
        }
        let elapsed = state.phase.started.elapsed();
        let due = interval.saturating_mul(beats.saturating_add(1));
        if let Some(wait) = due.checked_sub(elapsed).filter(|wait| !wait.is_zero()) {
            state = shared
                .stop
                .wait_timeout(state, wait)
                .unwrap_or_else(PoisonError::into_inner)
                .0;
            continue;
        }
        while interval.saturating_mul(beats.saturating_add(1)) <= elapsed {
            beats = beats.saturating_add(1);
        }
        let innermost = state.steps.last();
        let phase = state.phase.path.clone();
        let step = innermost.map(|step| step.path.clone());
        let step_elapsed_ms = innermost.map(|step| millis(step.started.elapsed()));
        let counts = render_counts(&innermost.unwrap_or(&state.phase).counts);
        drop(state);
        tracing::info!(
            target: TARGET,
            phase,
            elapsed_ms = millis(elapsed),
            step,
            step_elapsed_ms,
            counts,
            "Startup still in phase"
        );
        state = shared.lock();
    }
}

/// Owner of the startup timing and its heartbeat thread.
///
/// Dropping it before [`StartupTimeline::finish`] (early return or panic) stops and
/// joins the heartbeat and records which phase startup ended in.
#[must_use = "dropping the timeline ends startup timing"]
#[derive(Debug)]
pub struct StartupTimeline {
    shared: Arc<Shared>,
    started: Instant,
    heartbeat: Option<JoinHandle<()>>,
    finished: bool,
}

impl StartupTimeline {
    /// Start timing in `phase`.
    pub fn begin(phase: &'static str) -> Self {
        Self::begin_with_interval(phase, HEARTBEAT_INTERVAL)
    }

    fn begin_with_interval(phase: &'static str, interval: Duration) -> Self {
        let started = Instant::now();
        let shared = Arc::new(Shared {
            state: Mutex::new(State {
                next_id: 1,
                phase: Active {
                    id: 0,
                    path: phase.to_string(),
                    started,
                    counts: Counts::new(),
                },
                steps: Vec::new(),
                completed: Vec::new(),
                phase_count: 1,
                stopped: false,
            }),
            stop: Condvar::new(),
        });
        log_started(phase);
        let dispatch = tracing::dispatcher::get_default(Clone::clone);
        let thread_shared = Arc::clone(&shared);
        // An OS thread, so a phase that blocks every async worker cannot silence it.
        let heartbeat = std::thread::Builder::new()
            .name("startup-heartbeat".to_string())
            .spawn(move || {
                tracing::dispatcher::with_default(&dispatch, || {
                    heartbeat_loop(&thread_shared, interval);
                });
            })
            .inspect_err(
                |error| tracing::warn!(target: TARGET, %error, "Startup heartbeat unavailable"),
            )
            .ok();
        Self {
            shared,
            started,
            heartbeat,
            finished: false,
        }
    }

    /// Complete the current phase and enter `phase`.
    pub fn enter(&mut self, phase: &'static str) {
        let (previous, duration) = {
            let mut state = self.shared.lock();
            let next = state.allocate(phase.to_string());
            let previous = std::mem::replace(&mut state.phase, next);
            let duration = state.phase.started.duration_since(previous.started);
            state.steps.clear();
            state.phase_count += 1;
            state.completed.push(Completed {
                path: previous.path.clone(),
                duration,
            });
            (previous, duration)
        };
        log_completed(&previous.path, duration, &previous.counts);
        log_started(phase);
    }

    /// Attach a count to the current phase.
    pub fn count(&mut self, name: &'static str, value: impl TryInto<u64>) {
        let value = value.try_into().unwrap_or(u64::MAX);
        self.shared.lock().phase.counts.insert(name, value);
    }

    /// Handle that lets borrowed code record steps inside the current phase.
    #[must_use]
    pub fn observer(&self) -> StartupObserver {
        StartupObserver(Some(Arc::clone(&self.shared)))
    }

    /// Complete the last phase, stop the heartbeat and log the summary.
    pub fn finish(mut self) {
        self.finished = true;
        self.stop_heartbeat();
        let total = self.started.elapsed();
        let (path, duration, counts, slowest, phases) = {
            let mut state = self.shared.lock();
            let path = state.phase.path.clone();
            let duration = state.phase.started.elapsed();
            let counts = std::mem::take(&mut state.phase.counts);
            state.completed.push(Completed {
                path: path.clone(),
                duration,
            });
            state
                .completed
                .sort_by_key(|completed| std::cmp::Reverse(completed.duration));
            let slowest = state
                .completed
                .iter()
                .take(SUMMARY_LIMIT)
                .map(|completed| format!("{}={}ms", completed.path, millis(completed.duration)))
                .collect::<Vec<_>>()
                .join(" ");
            (path, duration, counts, slowest, state.phase_count)
        };
        log_completed(&path, duration, &counts);
        tracing::info!(
            target: TARGET,
            total_ms = millis(total),
            phases,
            slowest,
            "Startup complete"
        );
    }

    fn stop_heartbeat(&mut self) {
        self.shared.lock().stopped = true;
        self.shared.stop.notify_all();
        if let Some(heartbeat) = self.heartbeat.take() {
            if heartbeat.join().is_err() {
                tracing::warn!(target: TARGET, "Startup heartbeat panicked");
            }
        }
    }
}

impl Drop for StartupTimeline {
    fn drop(&mut self) {
        if self.finished {
            return;
        }
        self.stop_heartbeat();
        let (path, duration, counts) = {
            let mut state = self.shared.lock();
            (
                state.phase.path.clone(),
                state.phase.started.elapsed(),
                std::mem::take(&mut state.phase.counts),
            )
        };
        log_interrupted(&path, duration, &counts);
        tracing::warn!(
            target: TARGET,
            phase = path,
            total_ms = millis(self.started.elapsed()),
            "Startup ended before completion"
        );
    }
}

/// Records steps inside whichever phase the timeline is in. [`Self::disabled`] makes
/// every operation a no-op, for callers outside server startup.
#[derive(Debug, Clone)]
pub struct StartupObserver(Option<Arc<Shared>>);

impl StartupObserver {
    #[must_use]
    pub fn disabled() -> Self {
        Self(None)
    }

    /// Enter a step nested in the innermost open step.
    pub fn step(&self, name: impl Into<Cow<'static, str>>) -> StartupStep {
        let Some(shared) = &self.0 else {
            return StartupStep(None);
        };
        let (id, path, started) = {
            let mut state = shared.lock();
            let parent = state.steps.last().unwrap_or(&state.phase);
            let path = format!("{}/{}", parent.path, name.into());
            let step = state.allocate(path.clone());
            let (id, started) = (step.id, step.started);
            state.steps.push(step);
            (id, path, started)
        };
        log_started(&path);
        StartupStep(Some(OpenStep {
            shared: Arc::clone(shared),
            id,
            path,
            started,
            completed: false,
        }))
    }

    /// Time a fallible operation as one step; an error records it as not completed.
    ///
    /// # Errors
    ///
    /// Returns the operation's own error.
    pub async fn run<T, E>(
        &self,
        name: impl Into<Cow<'static, str>>,
        operation: impl Future<Output = Result<T, E>>,
    ) -> Result<T, E> {
        let step = self.step(name);
        let value = operation.await?;
        step.finish();
        Ok(value)
    }
}

#[derive(Debug)]
struct OpenStep {
    shared: Arc<Shared>,
    id: u64,
    path: String,
    started: Instant,
    completed: bool,
}

impl Drop for OpenStep {
    fn drop(&mut self) {
        let duration = self.started.elapsed();
        let counts = {
            let mut state = self.shared.lock();
            let counts = state
                .steps
                .iter()
                .position(|step| step.id == self.id)
                .map(|index| state.steps.remove(index).counts)
                .unwrap_or_default();
            state.completed.push(Completed {
                path: self.path.clone(),
                duration,
            });
            counts
        };
        if self.completed {
            log_completed(&self.path, duration, &counts);
        } else {
            log_interrupted(&self.path, duration, &counts);
        }
    }
}

/// An open step. Dropping it without [`Self::finish`] records it as not completed.
#[must_use = "dropping a step ends its timing"]
#[derive(Debug)]
pub struct StartupStep(Option<OpenStep>);

impl StartupStep {
    /// Set a count on this step. Heartbeats report it while the step is innermost.
    pub fn count(&self, name: &'static str, value: impl TryInto<u64>) {
        let Some(open) = &self.0 else { return };
        let value = value.try_into().unwrap_or(u64::MAX);
        let mut state = open.shared.lock();
        if let Some(step) = state.steps.iter_mut().find(|step| step.id == open.id) {
            step.counts.insert(name, value);
        }
    }

    /// Record the step as completed.
    pub fn finish(mut self) {
        if let Some(open) = &mut self.0 {
            open.completed = true;
        }
    }
}

#[cfg(test)]
mod tests;
