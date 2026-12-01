use crate::{run_pending_migrations_observed, Database, MessageContent};
use phoenix_core::domain::llm_types::ContentBlock;
use phoenix_core::startup_phases::StartupTimeline;
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use tracing::field::{Field, Visit};
use tracing_subscriber::{layer::Context, prelude::*, Layer};

type Event = BTreeMap<String, String>;

#[derive(Clone, Default)]
struct Capture(Arc<Mutex<Vec<Event>>>);

struct Fields(Event);

impl Visit for Fields {
    fn record_str(&mut self, field: &Field, value: &str) {
        self.0.insert(field.name().to_string(), value.to_string());
    }

    fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
        self.0
            .insert(field.name().to_string(), format!("{value:?}"));
    }
}

impl<S: tracing::Subscriber> Layer<S> for Capture {
    fn on_event(&self, event: &tracing::Event<'_>, _: Context<'_, S>) {
        let mut fields = Fields(Event::new());
        event.record(&mut fields);
        self.0.lock().unwrap().push(fields.0);
    }
}

fn message_contains(event: &Event, needle: &str) -> bool {
    event
        .get("message")
        .is_some_and(|message| message.contains(needle))
}

fn completed<'a>(events: &'a [Event], phase: &str) -> &'a Event {
    events
        .iter()
        .find(|event| {
            event.get("phase").map(String::as_str) == Some(phase)
                && message_contains(event, "Startup phase complete")
        })
        .unwrap_or_else(|| panic!("no completion for {phase}"))
}

async fn add_orphaned_tool_use(db: &Database) {
    db.create_conversation("conv", "slug", "/tmp", true, None, None)
        .await
        .unwrap();
    let user = MessageContent::user("private-sentinel");
    db.add_message("user", "conv", &user, None, None)
        .await
        .unwrap();
    let agent = MessageContent::agent(vec![ContentBlock::tool_use(
        "tool",
        "bash",
        serde_json::json!({"op": "run", "cmd": "private-sentinel"}),
    )]);
    db.add_message("agent", "conv", &agent, None, None)
        .await
        .unwrap();
}

#[tokio::test]
async fn each_migration_backfill_and_recovery_scan_is_timed_without_content() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("startup.db");
    let path = path.to_str().unwrap();
    drop(Database::open_prefix_for_test(path, 192).await.unwrap());

    let capture = Capture::default();
    let subscriber = tracing_subscriber::registry().with(capture.clone());
    let guard = tracing::subscriber::set_default(subscriber);
    let mut startup = StartupTimeline::begin("open_database");
    let db = Database::open_observed(path, &startup.observer())
        .await
        .unwrap();
    startup.enter("database_migrations");
    let applied = run_pending_migrations_observed(db.pool(), &startup.observer())
        .await
        .unwrap();
    assert!(applied >= 2);
    add_orphaned_tool_use(&db).await;
    startup.enter("recover_conversation_state");
    db.reset_all_to_idle_observed(&startup.observer())
        .await
        .unwrap();
    startup.finish();
    drop(guard);

    let mut events = capture.0.lock().unwrap().clone();
    events.retain(|event| message_contains(event, "Startup"));
    for phase in [
        "open_database/connect_and_configure_pool",
        "open_database/backfill_typed_state",
        "database_migrations/migration_194_question_resolutions/backfill_question_resolutions",
        "recover_conversation_state/reset_restartable_conversations",
    ] {
        assert!(completed(&events, phase).contains_key("duration_ms"));
    }
    let migrations = events
        .iter()
        .filter(|event| {
            message_contains(event, "Startup phase complete")
                && event.get("phase").is_some_and(|phase| {
                    phase.starts_with("database_migrations/migration_")
                        && phase.matches('/').count() == 1
                })
        })
        .count();
    assert_eq!(u32::try_from(migrations).unwrap(), applied);
    let scan = completed(
        &events,
        "recover_conversation_state/repair_orphaned_tool_use",
    );
    assert_eq!(
        scan["counts"],
        "conversations=1 conversations_scanned=1 full_pass=1 messages_scanned=2"
    );
    assert!(!format!("{events:?}").contains("private-sentinel"));
}
