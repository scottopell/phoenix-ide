use super::*;
use crate::{HttpAuth, SupervisorHandle, DEFAULT_TOOL_CALL_TIMEOUT};
use phoenix_time::timer::{advance, Duration};

fn flight(deadline: Instant) -> (BrokerFlight, watch::Sender<Option<RenewalResult>>) {
    let pin = BrokerGrantPin {
        slot: "flight-test".into(),
        endpoint: "https://mcp.example.invalid/mcp".parse().unwrap(),
        grant_id: McpOAuthGrantId::from_bytes([23; 16]),
        scopes: BTreeSet::from(["read".into()]),
    };
    let config = McpServerConfig::Http {
        url: pin.endpoint.to_string(),
        headers: HashMap::new(),
        auth: HttpAuth::None,
        tool_call_timeout: DEFAULT_TOOL_CALL_TIMEOUT,
    };
    let binding = McpConnectionBinding {
        server_name: pin.slot.clone(),
        handle: SupervisorHandle::connecting(config.clone()),
        epoch: 0,
        config,
        native_grant: None,
    };
    let (send, outcome) = watch::channel(None);
    (
        BrokerFlight {
            pin,
            binding,
            outcome,
            phase: Arc::new(Mutex::new(BrokerFlightPhase::Unsent(deadline))),
        },
        send,
    )
}

#[tokio::test(start_paused = true)]
async fn expired_unsent_flight_cannot_be_revived_while_its_owner_waits_for_the_gate() {
    let budget = Duration::from_secs(5);
    let deadline = Instant::now() + budget;
    let (flight, _send) = flight(deadline);
    let stop = CancellationToken::new();
    let gate = tokio::sync::Mutex::new(());
    let held = gate.lock().await;
    let wait = wait_for_mutation_gate(&gate, &flight.phase, &stop);
    tokio::pin!(wait);
    assert!(futures::poll!(&mut wait).is_pending());

    // Keep the owner unpolled so the arriving caller sees an untouched Unsent phase.
    advance(budget).await;
    assert!(flight
        .join(&flight.pin, &flight.binding, deadline + budget)
        .unwrap()
        .is_none());
    drop(held);
    assert!(matches!(wait.await, Err(Deadline)));
    assert_eq!(flight.phase.lock().unwrap().admit(&stop), Err(Deadline));
}

#[tokio::test(start_paused = true)]
async fn a_join_before_expiry_extends_the_same_unsent_flight() {
    let budget = Duration::from_secs(5);
    let deadline = Instant::now() + budget;
    let (flight, _send) = flight(deadline);
    let stop = CancellationToken::new();
    let gate = tokio::sync::Mutex::new(());
    let held = gate.lock().await;
    let wait = wait_for_mutation_gate(&gate, &flight.phase, &stop);
    tokio::pin!(wait);
    assert!(futures::poll!(&mut wait).is_pending());

    let joined = flight
        .join(&flight.pin, &flight.binding, deadline + budget)
        .unwrap()
        .unwrap();
    assert!(joined.same_channel(&flight.outcome));
    advance(budget).await;
    assert!(futures::poll!(&mut wait).is_pending());
    drop(held);
    let _owner = wait.await.unwrap();
    assert_eq!(flight.phase.lock().unwrap().admit(&stop), Ok(()));
}

#[tokio::test(start_paused = true)]
async fn admitted_flight_shares_its_result_after_the_starting_deadline() {
    let budget = Duration::from_secs(5);
    let deadline = Instant::now() + budget;
    let (flight, send) = flight(deadline);
    let stop = CancellationToken::new();
    let manager = Arc::new(McpClientManager::new());
    let pin = flight.pin.clone();
    let binding = flight.binding.clone();
    let first = flight.outcome.clone();
    let phase = flight.phase.clone();
    assert_eq!(phase.lock().unwrap().admit(&stop), Ok(()));
    manager
        .oauth
        .broker_renewals
        .0
        .lock()
        .unwrap()
        .insert(pin.slot.clone(), flight);

    advance(budget).await;
    let mut changed_binding = binding.clone();
    changed_binding.epoch += 1;
    assert!(matches!(
        manager.start_or_join_broker_renewal(
            pin.clone(),
            changed_binding,
            deadline + budget,
            stop.clone()
        ),
        Err(Unavailable)
    ));
    let mut joined = manager
        .start_or_join_broker_renewal(pin, binding, deadline + budget, stop.clone())
        .unwrap();
    assert!(joined.same_channel(&first));
    assert_eq!(phase.lock().unwrap().admit(&stop), Err(Unavailable));
    send.send_replace(Some(Err(ReauthRequired)));
    assert!(matches!(
        *joined.wait_for(Option::is_some).await.unwrap(),
        Some(Err(ReauthRequired))
    ));
}
