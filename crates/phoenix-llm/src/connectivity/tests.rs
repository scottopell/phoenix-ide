use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

use super::*;
use crate::access::parse_probe_for_test;

fn plan() -> AccessPlanName {
    AccessPlanName::parse("gateway").unwrap()
}

fn checker(probe: &str) -> ConnectivityChecker {
    ConnectivityChecker::new(plan(), parse_probe_for_test(probe).unwrap())
}

fn failure(outcome: ProbeOutcome) -> ProbeFailure {
    match outcome {
        ProbeOutcome::Unreachable(failure) => failure,
        ProbeOutcome::Reachable => panic!("expected unreachable"),
    }
}

/// Serves one canned status per connection and records each request head.
async fn http_server(status_line: &'static str) -> (u16, Arc<Mutex<Vec<String>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let requests = Arc::new(Mutex::new(Vec::new()));
    let seen = Arc::clone(&requests);
    tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            let mut buf = vec![0u8; 4096];
            let n = stream.read(&mut buf).await.unwrap_or(0);
            seen.lock()
                .unwrap()
                .push(String::from_utf8_lossy(&buf[..n]).into_owned());
            let response = format!(
                "HTTP/1.1 {status_line}\r\nContent-Length: 5\r\nConnection: close\r\n\r\nhello"
            );
            let _ = stream.write_all(response.as_bytes()).await;
        }
    });
    (port, requests)
}

#[tokio::test]
async fn http_any_response_is_reachable_and_sends_no_credentials() {
    let (port, requests) = http_server("503 Service Unavailable").await;
    let checker = checker(&format!(
        "kind = \"http\"\nurl = \"http://127.0.0.1:{port}/health?x=1\"\n"
    ));
    assert_eq!(
        checker.check(CheckFreshness::Fresh).await,
        ProbeOutcome::Reachable
    );
    let requests = requests.lock().unwrap();
    assert_eq!(requests.len(), 1);
    assert!(
        requests[0].starts_with("GET /health?x=1 HTTP/1.1"),
        "{}",
        requests[0]
    );
    assert!(!requests[0].to_ascii_lowercase().contains("authorization"));
}

#[tokio::test]
async fn http_redirect_is_not_followed_and_expect_status_mismatch_is_unreachable() {
    let (port, requests) = http_server("302 Found\r\nLocation: /elsewhere").await;
    let listed = checker(&format!(
        "kind = \"http\"\nurl = \"http://127.0.0.1:{port}/secret-path?token=abc\"\nexpect_status = [200, 204]\n"
    ));
    let failure = failure(listed.check(CheckFreshness::Fresh).await);
    assert_eq!(failure.reason(), ProbeFailureReason::UnexpectedStatus(302));
    assert_eq!(failure.target(), format!("http://127.0.0.1:{port}"));
    let message = listed.user_message(&failure);
    assert_eq!(
        message,
        format!(
            "Access plan 'gateway' can't be reached. Check your network or VPN connection, then retry.\n\n\
             Connectivity check: http://127.0.0.1:{port} returned HTTP 302"
        )
    );
    assert!(!message.contains("secret-path") && !message.contains("token"));
    assert_eq!(requests.lock().unwrap().len(), 1, "redirect was followed");

    let accepted = checker(&format!(
        "kind = \"http\"\nurl = \"http://127.0.0.1:{port}/\"\nexpect_status = [302]\n"
    ));
    assert_eq!(
        accepted.check(CheckFreshness::Fresh).await,
        ProbeOutcome::Reachable
    );
}

async fn closed_port() -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    listener.local_addr().unwrap().port()
}

#[tokio::test]
async fn tcp_reachable_and_refused() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let open = listener.local_addr().unwrap().port();
    let reachable = checker(&format!("kind = \"tcp\"\naddress = \"127.0.0.1:{open}\"\n"));
    assert_eq!(
        reachable.check(CheckFreshness::Fresh).await,
        ProbeOutcome::Reachable
    );

    let port = closed_port().await;
    let refused = checker(&format!(
        "kind = \"tcp\"\naddress = \"127.0.0.1:{port}\"\nmessage = \"Connect the VPN.\"\n"
    ));
    let failure = failure(refused.check(CheckFreshness::Fresh).await);
    assert_eq!(
        failure.reason(),
        ProbeFailureReason::Transport(TransportFailure::Connect)
    );
    assert_eq!(
        refused.user_message(&failure),
        format!("Connect the VPN.\n\nConnectivity check: 127.0.0.1:{port} connection failed")
    );
}

#[tokio::test]
async fn http_connection_refused_is_unreachable() {
    let port = closed_port().await;
    let checker = checker(&format!(
        "kind = \"http\"\nurl = \"http://127.0.0.1:{port}/h\"\n"
    ));
    let failure = failure(checker.check(CheckFreshness::Fresh).await);
    assert_eq!(
        failure.reason(),
        ProbeFailureReason::Transport(TransportFailure::Connect)
    );
}

#[tokio::test]
async fn command_exit_status_decides_reachability() {
    assert_eq!(
        checker("kind = \"command\"\ncommand = \"exit 0\"\n")
            .check(CheckFreshness::Fresh)
            .await,
        ProbeOutcome::Reachable
    );
    let failing = checker("kind = \"command\"\ncommand = \"echo secret-text; exit 1\"\n");
    let failure = failure(failing.check(CheckFreshness::Fresh).await);
    assert_eq!(failure.reason(), ProbeFailureReason::ExitStatus(Some(1)));
    let message = failing.user_message(&failure);
    assert!(
        message.ends_with("\n\nConnectivity check: command exited with status 1"),
        "{message}"
    );
    assert!(!message.contains("secret-text") && !message.contains("echo"));
}

#[tokio::test]
async fn timeout_kills_the_command_and_returns_promptly() {
    let dir = tempfile::tempdir().unwrap();
    let marker = dir.path().join("ran");
    let checker = checker(&format!(
        "kind = \"command\"\ncommand = \"sleep 1; touch '{}'\"\ntimeout_ms = 200\n",
        marker.display()
    ));
    let started = phoenix_time::Instant::now();
    let failure = failure(checker.check(CheckFreshness::Fresh).await);
    assert!(
        started.elapsed() < Duration::from_millis(900),
        "{:?}",
        started.elapsed()
    );
    assert_eq!(
        failure.reason(),
        ProbeFailureReason::TimedOut {
            after: Duration::from_millis(200)
        }
    );
    assert!(checker
        .user_message(&failure)
        .ends_with("Connectivity check: command timed out after 200ms"));
    // test-timing-allow: outliving the command's own sleep proves it was killed
    phoenix_time::timer::sleep(Duration::from_millis(1300)).await;
    assert!(!marker.exists(), "timed-out probe kept running");
}

#[tokio::test]
async fn timeout_kills_processes_the_command_started() {
    let dir = tempfile::tempdir().unwrap();
    let marker = dir.path().join("ran");
    let checker = checker(&format!(
        "kind = \"command\"\ncommand = \"(sleep 1; touch '{}') & wait\"\ntimeout_ms = 200\n",
        marker.display()
    ));
    failure(checker.check(CheckFreshness::Fresh).await);
    // test-timing-allow: outliving the grandchild's sleep proves it was killed
    phoenix_time::timer::sleep(Duration::from_millis(1300)).await;
    assert!(
        !marker.exists(),
        "a process the probe started outlived its timeout"
    );
}

fn counting_probe(file: &std::path::Path, extra: &str) -> ConnectivityProbe {
    parse_probe_for_test(&format!(
        "kind = \"command\"\ncommand = \"echo x >> '{}'; sleep 0.2\"\n{extra}",
        file.display()
    ))
    .unwrap()
}

fn runs(file: &std::path::Path) -> usize {
    std::fs::read_to_string(file)
        .map(|text| text.lines().count())
        .unwrap_or(0)
}

#[tokio::test]
async fn concurrent_checks_share_one_run() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("runs");
    let checker = Arc::new(ConnectivityChecker::new(plan(), counting_probe(&file, "")));
    let checks = (0..8).map(|i| {
        let checker = Arc::clone(&checker);
        let freshness = if i % 2 == 0 {
            CheckFreshness::Fresh
        } else {
            CheckFreshness::ReuseRecent
        };
        tokio::spawn(async move { checker.check(freshness).await })
    });
    for outcome in futures::future::join_all(checks).await {
        assert_eq!(outcome.unwrap(), ProbeOutcome::Reachable);
    }
    assert_eq!(runs(&file), 1);
}

#[tokio::test]
async fn reuse_recent_reuses_within_the_window_and_fresh_reruns() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("runs");
    let checker = ConnectivityChecker::new(plan(), counting_probe(&file, ""));
    checker.check(CheckFreshness::ReuseRecent).await;
    checker.check(CheckFreshness::ReuseRecent).await;
    assert_eq!(runs(&file), 1);
    checker.check(CheckFreshness::Fresh).await;
    assert_eq!(runs(&file), 2);

    let short = ConnectivityChecker {
        plan: plan(),
        runner: Arc::new(ProbeRunner::new(
            counting_probe(&dir.path().join("short"), ""),
            Duration::from_millis(50),
        )),
    };
    short.check(CheckFreshness::ReuseRecent).await;
    // test-timing-allow: the reuse window elapsing is the behavior under test
    phoenix_time::timer::sleep(Duration::from_millis(100)).await;
    short.check(CheckFreshness::ReuseRecent).await;
    assert_eq!(runs(&dir.path().join("short")), 2);
}

#[tokio::test]
async fn cancelled_caller_does_not_cancel_the_shared_run() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("runs");
    let checker = Arc::new(ConnectivityChecker::new(plan(), counting_probe(&file, "")));
    let first = tokio::spawn({
        let checker = Arc::clone(&checker);
        async move { checker.check(CheckFreshness::Fresh).await }
    });
    while runs(&file) == 0 {
        tokio::task::yield_now().await;
    }
    first.abort();
    assert_eq!(
        checker.check(CheckFreshness::ReuseRecent).await,
        ProbeOutcome::Reachable
    );
    assert_eq!(runs(&file), 1);
}

#[test]
fn plans_with_equal_probes_share_a_runner() {
    let probe = "connectivity_probe = { kind = \"tcp\", address = \"h.test:443\" }\n";
    let access = crate::access::parse_declared_access_for_test(&format!(
        "[access.a]\nauth = {{ kind = \"codex_oauth\" }}\n{probe}\n\
         [access.b]\nauth = {{ kind = \"env\", var = \"K\" }}\n\
         endpoints = {{ anthropic = \"https://gw.example.test/v1/messages\" }}\n{probe}\n\
         [access.c]\nauth = {{ kind = \"env\", var = \"K\" }}\n\
         endpoints = {{ anthropic = \"https://gw.example.test/v1/messages\" }}\n\
         connectivity_probe = {{ kind = \"tcp\", address = \"other.test:443\" }}\n\
         [access.d]\nauth = {{ kind = \"env\", var = \"K\" }}\n\
         endpoints = {{ anthropic = \"https://gw.example.test/v1/messages\" }}\n"
    ))
    .unwrap();
    let checkers = build_plan_checkers(&access);
    assert_eq!(
        checkers
            .keys()
            .map(AccessPlanName::as_str)
            .collect::<Vec<_>>(),
        ["a", "b", "c"]
    );
    assert!(Arc::ptr_eq(&checkers["a"].runner, &checkers["b"].runner));
    assert!(!Arc::ptr_eq(&checkers["a"].runner, &checkers["c"].runner));
    assert_eq!(checkers["b"].plan().as_str(), "b");
}

#[derive(Clone, Default)]
struct LogBuffer(Arc<Mutex<Vec<u8>>>);

impl std::io::Write for LogBuffer {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// Uses the process-global subscriber: a scoped one misses callsites whose
/// interest another test thread cached first. Other tests' lines land in the
/// buffer too, so assertions use strings unique to this test.
#[tokio::test]
async fn logs_name_the_display_target_only() {
    let logs = LogBuffer::default();
    let writer = logs.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_max_level(tracing::Level::DEBUG)
        .with_ansi(false)
        .with_writer(move || writer.clone())
        .finish();
    tracing::subscriber::set_global_default(subscriber).expect("only this test sets it");

    let port = closed_port().await;
    checker(&format!(
        "kind = \"http\"\nurl = \"http://127.0.0.1:{port}/probe-secret-path?probe-token=abc\"\n"
    ))
    .check(CheckFreshness::Fresh)
    .await;
    checker("kind = \"command\"\ncommand = \"probe-vpn-cli --probe-token=abc; exit 3\"\n")
        .check(CheckFreshness::Fresh)
        .await;

    let text = String::from_utf8(logs.0.lock().unwrap().clone()).unwrap();
    assert!(
        text.contains(&format!(
            "target=http://127.0.0.1:{port} reason=\"connect\""
        )),
        "{text}"
    );
    assert!(
        text.contains("target=command reason=\"exit_status\""),
        "{text}"
    );
    for secret in ["probe-secret-path", "probe-token", "probe-vpn-cli"] {
        assert!(!text.contains(secret), "log leaked '{secret}':\n{text}");
    }
}
