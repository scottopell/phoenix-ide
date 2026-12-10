use super::{StartupObserver, StartupTimeline};
use phoenix_time::{Duration, Instant};
use std::fmt::Write as _;
use std::sync::{Arc, Mutex, Weak};
use tracing::field::{Field, Visit};
use tracing::span;

const FAST: Duration = Duration::from_millis(20);
const NEVER: Duration = Duration::from_hours(1);

#[derive(Clone, Default)]
struct Capture(Arc<Mutex<Vec<String>>>);

impl Capture {
    fn lines(&self) -> Vec<String> {
        self.0.lock().unwrap().clone()
    }

    fn matching(&self, needle: &str) -> Vec<String> {
        let mut lines = self.lines();
        lines.retain(|line| line.contains(needle));
        lines
    }
}

struct Render(String);

impl Visit for Render {
    fn record_str(&mut self, field: &Field, value: &str) {
        write!(self.0, "{}={value}; ", field.name()).unwrap();
    }

    fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
        write!(self.0, "{}={value:?}; ", field.name()).unwrap();
    }
}

impl tracing::Subscriber for Capture {
    fn enabled(&self, _: &tracing::Metadata<'_>) -> bool {
        true
    }
    fn new_span(&self, _: &span::Attributes<'_>) -> span::Id {
        span::Id::from_u64(1)
    }
    fn record(&self, _: &span::Id, _: &span::Record<'_>) {}
    fn record_follows_from(&self, _: &span::Id, _: &span::Id) {}
    fn event(&self, event: &tracing::Event<'_>) {
        let mut render = Render(String::new());
        event.record(&mut render);
        self.0.lock().unwrap().push(render.0);
    }
    fn enter(&self, _: &span::Id) {}
    fn exit(&self, _: &span::Id) {}
}

fn captured(body: impl FnOnce(&Capture)) -> Capture {
    let capture = Capture::default();
    tracing::subscriber::with_default(capture.clone(), || body(&capture));
    capture
}

fn duration_ms(line: &str) -> u64 {
    line.split("duration_ms=")
        .nth(1)
        .and_then(|rest| rest.split(';').next())
        .unwrap()
        .parse()
        .unwrap()
}

fn block_thread_until(condition: impl Fn() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(30);
    while !condition() {
        assert!(Instant::now() < deadline, "condition not met");
        // test-timing-allow: polls observed events while deliberately blocking the thread
        phoenix_time::sleep_blocking(Duration::from_millis(1));
    }
}

#[test]
fn heartbeat_fires_while_the_only_async_thread_is_blocked() {
    let capture = captured(|capture| {
        tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap()
            .block_on(async {
                let mut timeline = StartupTimeline::begin_with_interval("first", FAST);
                timeline.enter("slow");
                let step = timeline.observer().step("scan");
                step.count("rows", 7_u64);
                block_thread_until(|| capture.matching("rows=7").len() >= 2);
                step.finish();
                timeline.finish();
            });
    });
    let beat = capture
        .matching("Startup still in phase")
        .into_iter()
        .find(|line| line.contains("rows=7"))
        .unwrap();
    assert!(beat.contains(" phase=slow;"), "{beat}");
    assert!(beat.contains(" step=slow/scan;"), "{beat}");
    assert!(beat.contains(" elapsed_ms="), "{beat}");
}

#[test]
fn every_phase_and_step_logs_its_duration_and_counts() {
    let capture = captured(|_| {
        let mut timeline = StartupTimeline::begin_with_interval("one", NEVER);
        // test-timing-allow: measured elapsed time is the behavior
        phoenix_time::sleep_blocking(Duration::from_millis(15));
        timeline.enter("two");
        timeline.count("conversations", 3_usize);
        let outer = timeline.observer().step("outer");
        let inner = timeline.observer().step("inner");
        // test-timing-allow: measured elapsed time is the behavior
        phoenix_time::sleep_blocking(Duration::from_millis(30));
        inner.finish();
        outer.finish();
        timeline.finish();
    });
    let complete = capture.matching("Startup phase complete");
    let of = |phase: &str| {
        complete
            .iter()
            .find(|line| line.contains(&format!("phase={phase};")))
            .unwrap_or_else(|| panic!("{phase} missing in {complete:?}"))
    };
    assert!(duration_ms(of("one")) >= 15);
    assert!(duration_ms(of("two/outer/inner")) >= 30);
    assert!(duration_ms(of("two")) >= duration_ms(of("two/outer/inner")));
    assert!(of("two").contains("counts=conversations=3;"));
    assert_eq!(capture.matching("Startup phase started").len(), 4);
    let summary = capture.lines().pop().unwrap();
    assert!(summary.contains("Startup complete"), "{summary}");
    assert!(summary.contains("phases=2;"), "{summary}");
    assert!(summary.contains("two/outer/inner="), "{summary}");
}

#[test]
fn no_heartbeat_follows_completion() {
    let capture = captured(|capture| {
        let timeline = StartupTimeline::begin_with_interval("slow", FAST);
        block_thread_until(|| !capture.matching("Startup still in phase").is_empty());
        timeline.finish();
    });
    let at_finish = capture.lines();
    assert!(at_finish.last().unwrap().contains("Startup complete"));
    // test-timing-allow: a later heartbeat can only be ruled out over elapsed time
    phoenix_time::sleep_blocking(FAST * 5);
    assert_eq!(capture.lines(), at_finish);
}

#[test]
fn quick_phases_have_no_heartbeat_and_finishing_does_not_wait_for_one() {
    let started = Instant::now();
    let capture = captured(|_| {
        let mut timeline = StartupTimeline::begin_with_interval("one", NEVER);
        timeline.enter("two");
        timeline.finish();
    });
    assert!(capture.matching("Startup still in phase").is_empty());
    assert!(started.elapsed() < Duration::from_mins(1));
}

/// The heartbeat thread holds its own strong reference while it runs.
fn assert_thread_gone(shared: &Weak<super::Shared>) {
    assert_eq!(shared.strong_count(), 0);
}

#[test]
fn early_return_stops_the_thread_and_names_the_interrupted_phase() {
    let mut weak = Weak::new();
    let capture = captured(|_| {
        let mut failing = || -> Result<(), &'static str> {
            let mut timeline = StartupTimeline::begin_with_interval("one", NEVER);
            weak = Arc::downgrade(&timeline.shared);
            timeline.enter("failing");
            let _step = timeline.observer().step("migration");
            Err("refused")
        };
        assert!(failing().is_err());
    });
    assert_thread_gone(&weak);
    let interrupted = capture.matching("ended without completing");
    assert!(interrupted[0].contains(" phase=failing/migration;"));
    assert!(interrupted[1].contains(" phase=failing;"));
    assert!(capture.matching("Startup complete").is_empty());
    let last = capture.lines().pop().unwrap();
    assert!(last.contains("Startup ended before completion"));
}

#[test]
fn panic_stops_the_thread() {
    let mut weak = Weak::new();
    let capture = captured(|_| {
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let timeline = StartupTimeline::begin_with_interval("one", NEVER);
            weak = Arc::downgrade(&timeline.shared);
            let _step = timeline.observer().step("inner");
            panic!("startup invariant");
        }));
        assert!(result.is_err());
    });
    assert_thread_gone(&weak);
    assert_eq!(capture.matching("Startup ended before completion").len(), 1);
}

#[test]
fn disabled_observer_is_silent() {
    let capture = captured(|_| {
        let step = StartupObserver::disabled().step("anything");
        step.count("rows", 1_u64);
        step.finish();
    });
    assert!(capture.lines().is_empty());
}

#[tokio::test]
async fn run_returns_the_operation_result_and_marks_errors_incomplete() {
    let capture = Capture::default();
    let _default = tracing::subscriber::set_default(capture.clone());
    let timeline = StartupTimeline::begin_with_interval("one", NEVER);
    let observer = timeline.observer();
    let ok: Result<u8, ()> = observer.run("good", async { Ok(4) }).await;
    let err: Result<(), u8> = observer.run("bad", async { Err(5) }).await;
    assert_eq!(ok, Ok(4));
    assert_eq!(err, Err(5));
    assert!(capture.matching("Startup phase complete")[0].contains(" phase=one/good;"));
    assert!(capture.matching("ended without completing")[0].contains(" phase=one/bad;"));
    timeline.finish();
}
