//! One list reader per lifecycle per process, shared by every connected list
//! stream. It runs only while a stream is connected, and reads the list at
//! most once per settling interval however many writes land in it. Each
//! stream decides whether a list it reads differs from the last it sent.

use super::{list_value, read_list_snapshot, ListLifecycle, LIST_CHANGE_SETTLE};
use crate::api::wire::ProductConversationsSnapshot;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use tokio::sync::watch;

pub(crate) struct SharedList {
    pub(crate) snapshot: ProductConversationsSnapshot,
    pub(crate) value: serde_json::Value,
}

type Latest = Option<Arc<SharedList>>;

#[derive(Default)]
pub(crate) struct ListSnapshotHubs {
    hubs: Mutex<HashMap<ListLifecycle, watch::Sender<Latest>>>,
}

impl ListSnapshotHubs {
    /// A receiver of the latest list the shared reader for `lifecycle` read,
    /// starting that reader if none runs. The reader is subscribed to list
    /// writes before this returns.
    pub(crate) fn join(
        self: &Arc<Self>,
        db: &phoenix_db::Database,
        lifecycle: ListLifecycle,
    ) -> watch::Receiver<Latest> {
        let mut hubs = self.hubs.lock().expect("list hub mutex");
        if let Some(latest) = hubs.get(&lifecycle) {
            return latest.subscribe();
        }
        let (latest, receiver) = watch::channel(None);
        hubs.insert(lifecycle, latest.clone());
        tokio::spawn(read_on_change(
            Arc::clone(self),
            db.clone(),
            lifecycle,
            latest,
            crate::db::list_write::subscribe(),
        ));
        receiver
    }

    /// Removes the reader for `lifecycle` if it is `latest` and no stream
    /// receives from it; true when it was removed.
    fn leave_if_unwatched(&self, lifecycle: ListLifecycle, latest: &watch::Sender<Latest>) -> bool {
        let mut hubs = self.hubs.lock().expect("list hub mutex");
        if latest.receiver_count() > 0 {
            return false;
        }
        if hubs
            .get(&lifecycle)
            .is_some_and(|current| current.same_channel(latest))
        {
            hubs.remove(&lifecycle);
        }
        true
    }

    fn remove(&self, lifecycle: ListLifecycle, latest: &watch::Sender<Latest>) {
        let mut hubs = self.hubs.lock().expect("list hub mutex");
        if hubs
            .get(&lifecycle)
            .is_some_and(|current| current.same_channel(latest))
        {
            hubs.remove(&lifecycle);
        }
    }

    #[cfg(test)]
    fn running(&self) -> usize {
        self.hubs.lock().expect("list hub mutex").len()
    }
}

async fn read_on_change(
    hubs: Arc<ListSnapshotHubs>,
    db: phoenix_db::Database,
    lifecycle: ListLifecycle,
    latest: watch::Sender<Latest>,
    mut changes: watch::Receiver<u64>,
) {
    // `changes` was subscribed in `join`; a write between then and this
    // task's first poll is still unseen here, so it is read.
    while changes.changed().await.is_ok() {
        phoenix_time::timer::sleep(LIST_CHANGE_SETTLE).await;
        if hubs.leave_if_unwatched(lifecycle, &latest) {
            return;
        }
        match read_list_snapshot(&db, lifecycle, &mut changes).await {
            // Sent even when unchanged: a stream that joined since the last
            // read may hold an older list, and each stream compares for itself.
            Ok(snapshot) => {
                let value = list_value(&snapshot);
                latest.send_replace(Some(Arc::new(SharedList { snapshot, value })));
            }
            Err(error) => {
                // Dropping the last sender ends every stream on it; each
                // client reconnects and reads the list again.
                tracing::warn!(
                    ?error,
                    ?lifecycle,
                    "shared list read failed; closing list streams"
                );
                hubs.remove(lifecycle, &latest);
                return;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_write_before_the_reader_first_runs_is_read() {
        let db = phoenix_db::Database::open_in_memory().await.unwrap();
        let hubs = Arc::new(ListSnapshotHubs::default());
        let mut latest = hubs.join(&db, ListLifecycle::Open);
        // The reader task is spawned but has not run on this
        // single-threaded runtime when the write is counted.
        crate::db::list_write::count_write_for_test();
        phoenix_time::timer::timeout(std::time::Duration::from_secs(5), latest.changed())
            .await
            .expect("the reader reads the write counted before it first ran")
            .unwrap();
    }

    #[tokio::test]
    async fn streams_share_one_reader_that_stops_when_none_is_connected() {
        let db = phoenix_db::Database::open_in_memory().await.unwrap();
        let hubs = Arc::new(ListSnapshotHubs::default());
        let mut first = hubs.join(&db, ListLifecycle::Open);
        let mut second = hubs.join(&db, ListLifecycle::Open);
        assert_eq!(hubs.running(), 1, "one reader per lifecycle");

        db.create_conversation("shared", "shared", "/tmp", true, None, None)
            .await
            .unwrap();
        first.changed().await.unwrap();
        second.changed().await.unwrap();
        assert!(Arc::ptr_eq(
            first.borrow().as_ref().unwrap(),
            second.borrow().as_ref().unwrap()
        ));

        drop(first);
        drop(second);
        db.create_conversation("unwatched", "unwatched", "/tmp", true, None, None)
            .await
            .unwrap();
        phoenix_time::timer::timeout(std::time::Duration::from_secs(5), async {
            while hubs.running() > 0 {
                // test-timing-allow: the reader leaves only after its settling interval, and reports nothing when it does; this polls at that interval for the removal.
                phoenix_time::timer::sleep(LIST_CHANGE_SETTLE).await;
            }
        })
        .await
        .expect("the reader stops once no stream is connected");
    }
}
