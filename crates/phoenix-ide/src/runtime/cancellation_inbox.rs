use super::{
    AcknowledgedEventOutcome, AcknowledgedEventRequest, AcknowledgedRuntimeRequest, Event,
};
use phoenix_core::domain::sm_event::CancelCause;
use tokio::sync::{mpsc, oneshot};

pub(crate) struct UserCancellation {
    pub(crate) reason: Option<String>,
    pub(crate) cause: CancelCause,
}

impl UserCancellation {
    fn into_event(self) -> Event {
        Event::UserCancel {
            reason: self.reason,
            cause: self.cause,
        }
    }
}

pub(crate) enum CancellationInput {
    Addressed(UserCancellation),
    Acknowledged {
        cancellation: UserCancellation,
        acknowledgement: oneshot::Sender<Result<AcknowledgedEventOutcome, String>>,
        retirement: oneshot::Receiver<()>,
    },
}

pub(crate) enum CancellationReceipt {
    Addressed,
    Acknowledged {
        acknowledgement: oneshot::Sender<Result<AcknowledgedEventOutcome, String>>,
        retirement: oneshot::Receiver<()>,
    },
}

impl CancellationInput {
    pub(crate) fn cause(&self) -> &CancelCause {
        match self {
            Self::Addressed(cancellation) | Self::Acknowledged { cancellation, .. } => {
                &cancellation.cause
            }
        }
    }

    pub(crate) fn into_parts(self) -> (Event, CancellationReceipt) {
        match self {
            Self::Addressed(cancellation) => {
                (cancellation.into_event(), CancellationReceipt::Addressed)
            }
            Self::Acknowledged {
                cancellation,
                acknowledgement,
                retirement,
            } => (
                cancellation.into_event(),
                CancellationReceipt::Acknowledged {
                    acknowledgement,
                    retirement,
                },
            ),
        }
    }
}

#[derive(Clone)]
pub struct ConversationEventSender(EventDestination);

#[derive(Clone)]
enum EventDestination {
    Runtime {
        ordinary: mpsc::Sender<Event>,
        cancellation: mpsc::Sender<CancellationInput>,
    },
    #[cfg(test)]
    TestReceiver(mpsc::Sender<Event>),
}

#[derive(Clone)]
pub(crate) struct AcknowledgedEventSender(AcknowledgedDestination);

#[derive(Clone)]
enum AcknowledgedDestination {
    Runtime {
        ordinary: mpsc::Sender<AcknowledgedRuntimeRequest>,
        cancellation: mpsc::Sender<CancellationInput>,
    },
    #[cfg(test)]
    TestReceiver(mpsc::Sender<AcknowledgedRuntimeRequest>),
}

pub(crate) fn channel(
    events: mpsc::Sender<Event>,
    acknowledgements: mpsc::Sender<AcknowledgedRuntimeRequest>,
) -> (
    ConversationEventSender,
    AcknowledgedEventSender,
    mpsc::Receiver<CancellationInput>,
) {
    let (cancellation, receiver) = mpsc::channel(1);
    (
        ConversationEventSender(EventDestination::Runtime {
            ordinary: events,
            cancellation: cancellation.clone(),
        }),
        AcknowledgedEventSender(AcknowledgedDestination::Runtime {
            ordinary: acknowledgements,
            cancellation,
        }),
        receiver,
    )
}

impl ConversationEventSender {
    #[cfg(unix)]
    pub fn is_closed(&self) -> bool {
        match &self.0 {
            EventDestination::Runtime { ordinary, .. } => ordinary.is_closed(),
            #[cfg(test)]
            EventDestination::TestReceiver(ordinary) => ordinary.is_closed(),
        }
    }

    #[cfg(test)]
    pub async fn closed(&self) {
        match &self.0 {
            EventDestination::Runtime { ordinary, .. }
            | EventDestination::TestReceiver(ordinary) => ordinary.closed().await,
        }
    }

    pub fn try_send(&self, event: Event) -> Result<(), Box<mpsc::error::TrySendError<Event>>> {
        let result = match &self.0 {
            EventDestination::Runtime {
                ordinary,
                cancellation,
            } => match event {
                Event::UserCancel { reason, cause } => cancellation
                    .try_send(CancellationInput::Addressed(UserCancellation {
                        reason,
                        cause,
                    }))
                    .map_err(|error| match error {
                        mpsc::error::TrySendError::Full(CancellationInput::Addressed(input)) => {
                            mpsc::error::TrySendError::Full(input.into_event())
                        }
                        mpsc::error::TrySendError::Closed(CancellationInput::Addressed(input)) => {
                            mpsc::error::TrySendError::Closed(input.into_event())
                        }
                        _ => unreachable!("try_send returns the same owned input"),
                    }),
                event => ordinary.try_send(event),
            },
            #[cfg(test)]
            EventDestination::TestReceiver(sender) => sender.try_send(event),
        };
        result.map_err(Box::new)
    }

    pub async fn send(&self, event: Event) -> Result<(), mpsc::error::SendError<Event>> {
        match &self.0 {
            EventDestination::Runtime {
                ordinary,
                cancellation,
            } => match event {
                Event::UserCancel { reason, cause } => cancellation
                    .send(CancellationInput::Addressed(UserCancellation {
                        reason,
                        cause,
                    }))
                    .await
                    .map_err(|mpsc::error::SendError(input)| {
                        let CancellationInput::Addressed(cancellation) = input else {
                            unreachable!("send returns the same owned input")
                        };
                        mpsc::error::SendError(cancellation.into_event())
                    }),
                event => ordinary.send(event).await,
            },
            #[cfg(test)]
            EventDestination::TestReceiver(sender) => sender.send(event).await,
        }
    }

    #[cfg(test)]
    pub(crate) fn same_channel(&self, other: &Self) -> bool {
        match (&self.0, &other.0) {
            (
                EventDestination::Runtime {
                    ordinary,
                    cancellation,
                },
                EventDestination::Runtime {
                    ordinary: other,
                    cancellation: other_cancellation,
                },
            ) => ordinary.same_channel(other) && cancellation.same_channel(other_cancellation),
            (EventDestination::TestReceiver(sender), EventDestination::TestReceiver(other)) => {
                sender.same_channel(other)
            }
            _ => false,
        }
    }

    #[cfg(test)]
    pub(crate) fn for_test_receiver(sender: mpsc::Sender<Event>) -> Self {
        Self(EventDestination::TestReceiver(sender))
    }
}

impl AcknowledgedEventSender {
    pub(crate) async fn send(
        &self,
        request: impl Into<AcknowledgedRuntimeRequest>,
    ) -> Result<(), mpsc::error::SendError<AcknowledgedRuntimeRequest>> {
        let request = request.into();
        match &self.0 {
            AcknowledgedDestination::Runtime {
                ordinary,
                cancellation,
            } => {
                let AcknowledgedRuntimeRequest::Event(request) = request;
                let Event::UserCancel { reason, cause } = request.event else {
                    return ordinary
                        .send(AcknowledgedRuntimeRequest::Event(request))
                        .await;
                };
                cancellation
                    .send(CancellationInput::Acknowledged {
                        cancellation: UserCancellation { reason, cause },
                        acknowledgement: request.acknowledgement,
                        retirement: request.retirement,
                    })
                    .await
                    .map_err(|mpsc::error::SendError(input)| {
                        let CancellationInput::Acknowledged {
                            cancellation,
                            acknowledgement,
                            retirement,
                        } = input
                        else {
                            unreachable!("send returns the same owned request")
                        };
                        mpsc::error::SendError(AcknowledgedRuntimeRequest::from(
                            AcknowledgedEventRequest {
                                event: cancellation.into_event(),
                                acknowledgement,
                                retirement,
                            },
                        ))
                    })
            }
            #[cfg(test)]
            AcknowledgedDestination::TestReceiver(sender) => sender.send(request).await,
        }
    }

    #[cfg(test)]
    pub(crate) fn for_test_receiver(sender: mpsc::Sender<AcknowledgedRuntimeRequest>) -> Self {
        Self(AcknowledgedDestination::TestReceiver(sender))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct EventReceiptPeer {
        outcome: oneshot::Receiver<Result<AcknowledgedEventOutcome, String>>,
        retired: oneshot::Sender<()>,
    }

    impl EventReceiptPeer {
        fn request(event: Event) -> (AcknowledgedEventRequest, Self) {
            let (acknowledgement, outcome) = oneshot::channel();
            let (retired, retirement) = oneshot::channel();
            (
                AcknowledgedEventRequest {
                    event,
                    acknowledgement,
                    retirement,
                },
                Self { outcome, retired },
            )
        }

        fn assert_round_trip(
            mut self,
            acknowledgement: oneshot::Sender<Result<AcknowledgedEventOutcome, String>>,
            mut retirement: oneshot::Receiver<()>,
        ) {
            let outcome = AcknowledgedEventOutcome::StaleAuthority;
            acknowledgement.send(Ok(outcome)).unwrap();
            assert_eq!(self.outcome.try_recv().unwrap(), Ok(outcome));
            self.retired.send(()).unwrap();
            retirement.try_recv().unwrap();
        }
    }

    #[tokio::test]
    async fn acknowledged_exact_stop_routes_to_cancellation_with_original_authority_and_receipt() {
        let (events, _events_rx) = mpsc::channel(1);
        let (ordinary, mut ordinary_rx) = mpsc::channel(1);
        let (_events, sender, mut cancellation_rx) = channel(events, ordinary);
        let (request, peer) = EventReceiptPeer::request(Event::UserCancel {
            reason: Some("stop".into()),
            cause: CancelCause::OwnerStop {
                turn_id: 41,
                generation: 4,
                authenticated: true,
            },
        });

        sender
            .send(AcknowledgedRuntimeRequest::from(request))
            .await
            .unwrap();

        assert!(matches!(
            ordinary_rx.try_recv(),
            Err(mpsc::error::TryRecvError::Empty)
        ));
        let input = cancellation_rx.try_recv().unwrap();
        assert!(matches!(
            input.cause(),
            CancelCause::OwnerStop {
                turn_id: 41,
                generation: 4,
                authenticated: true,
            }
        ));
        let (event, receipt) = input.into_parts();
        assert!(matches!(
            event,
            Event::UserCancel {
                reason: Some(reason),
                cause: CancelCause::OwnerStop {
                    turn_id: 41,
                    generation: 4,
                    authenticated: true,
                },
            } if reason == "stop"
        ));
        let CancellationReceipt::Acknowledged {
            acknowledgement,
            retirement,
        } = receipt
        else {
            panic!("acknowledged Stop must retain its receipt");
        };
        peer.assert_round_trip(acknowledgement, retirement);
    }

    #[tokio::test]
    async fn ordinary_acknowledged_event_keeps_its_envelope() {
        let (events, _events_rx) = mpsc::channel(1);
        let (ordinary, mut ordinary_rx) = mpsc::channel(1);
        let (_events, sender, mut cancellation_rx) = channel(events, ordinary);
        let (request, peer) = EventReceiptPeer::request(Event::DismissError);
        let request = Box::new(request);
        let original = std::ptr::from_ref(request.as_ref());

        sender
            .send(AcknowledgedRuntimeRequest::Event(request))
            .await
            .unwrap();

        assert!(matches!(
            cancellation_rx.try_recv(),
            Err(mpsc::error::TryRecvError::Empty)
        ));
        let AcknowledgedRuntimeRequest::Event(request) = ordinary_rx.try_recv().unwrap();
        assert!(std::ptr::eq(request.as_ref(), original));
        assert!(matches!(request.event, Event::DismissError));
        peer.assert_round_trip(request.acknowledgement, request.retirement);
    }

    #[tokio::test]
    async fn closed_cancellation_inbox_returns_stop_envelope_with_original_receipt() {
        let (events, _events_rx) = mpsc::channel(1);
        let (ordinary, mut ordinary_rx) = mpsc::channel(1);
        let (_events, sender, mut cancellation_rx) = channel(events, ordinary);
        cancellation_rx.close();
        let (request, peer) = EventReceiptPeer::request(Event::UserCancel {
            reason: Some("close race".into()),
            cause: CancelCause::Timeout,
        });

        let AcknowledgedRuntimeRequest::Event(request) = sender.send(request).await.unwrap_err().0;
        assert!(matches!(
            ordinary_rx.try_recv(),
            Err(mpsc::error::TryRecvError::Empty)
        ));
        assert!(matches!(
            request.event,
            Event::UserCancel { reason: Some(reason), cause: CancelCause::Timeout }
                if reason == "close race"
        ));
        peer.assert_round_trip(request.acknowledgement, request.retirement);
    }

    #[tokio::test]
    async fn test_receiver_accepts_raw_acknowledged_stop_without_splitting_it() {
        let (sender, mut receiver) = mpsc::channel(1);
        let sender = AcknowledgedEventSender::for_test_receiver(sender);
        let (request, peer) = EventReceiptPeer::request(Event::UserCancel {
            reason: None,
            cause: CancelCause::UserRequested,
        });

        sender.send(request).await.unwrap();

        let AcknowledgedRuntimeRequest::Event(request) = receiver.try_recv().unwrap();
        assert!(matches!(
            request.event,
            Event::UserCancel {
                reason: None,
                cause: CancelCause::UserRequested
            }
        ));
        peer.assert_round_trip(request.acknowledgement, request.retirement);
    }
}
