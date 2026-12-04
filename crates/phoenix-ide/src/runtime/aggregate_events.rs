//! Broadcast channel for the product-conversation list stream
//! (`GET /api/product-conversations/events`).

use super::SseEvent;
use std::sync::Mutex;
use tokio::sync::broadcast;

pub struct AggregateBroadcaster {
    tx: broadcast::Sender<SseEvent>,
    /// Highest sequence sent. Held while sending and while subscribing, so a
    /// subscriber's floor and the events it receives never overlap or gap.
    last_seq: Mutex<i64>,
}

/// A receiver plus the highest sequence sent before it subscribed. Every
/// event the receiver yields carries a higher sequence.
pub struct AggregateSubscription {
    pub receiver: broadcast::Receiver<SseEvent>,
    pub floor_sequence_id: i64,
}

impl AggregateBroadcaster {
    pub fn new(capacity: usize) -> Self {
        let (tx, _) = broadcast::channel(capacity);
        Self {
            tx,
            last_seq: Mutex::new(0),
        }
    }

    pub fn subscribe(&self) -> AggregateSubscription {
        let last_seq = self.last_seq.lock().expect("aggregate sequence mutex");
        AggregateSubscription {
            receiver: self.tx.subscribe(),
            floor_sequence_id: *last_seq,
        }
    }

    /// Allocate the next sequence and send the event `build` makes with it.
    #[cfg_attr(
        not(test),
        expect(dead_code, reason = "no list change is published on this channel")
    )]
    pub fn send_seq(&self, build: impl FnOnce(i64) -> SseEvent) {
        let mut last_seq = self.last_seq.lock().expect("aggregate sequence mutex");
        *last_seq += 1;
        // No receivers is not an error: nobody is watching the list.
        let _ = self.tx.send(build(*last_seq));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hard_deleted(sequence_id: i64, id: &str) -> SseEvent {
        SseEvent::ConversationHardDeleted {
            sequence_id,
            conversation_id: id.to_string(),
            deleted_conversation_ids: vec![id.to_string()],
        }
    }

    #[test]
    fn subscription_floor_separates_sent_from_received_events() {
        let broadcaster = AggregateBroadcaster::new(8);
        broadcaster.send_seq(|seq| hard_deleted(seq, "before"));
        broadcaster.send_seq(|seq| hard_deleted(seq, "before-2"));
        let mut subscription = broadcaster.subscribe();
        assert_eq!(subscription.floor_sequence_id, 2);
        broadcaster.send_seq(|seq| hard_deleted(seq, "after"));
        let Ok(SseEvent::ConversationHardDeleted {
            sequence_id,
            conversation_id,
            ..
        }) = subscription.receiver.try_recv()
        else {
            panic!("the subscriber receives the later event");
        };
        assert_eq!((sequence_id, conversation_id.as_str()), (3, "after"));
        assert!(subscription.receiver.try_recv().is_err());
    }
}
