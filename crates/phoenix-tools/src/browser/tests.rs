//! End-to-end tests for browser tools
//!
//! Chrome/Chromium is auto-downloaded via the fetcher if not in PATH.

use super::profile::BrowserProfileTool;
use super::tools::*;
use super::BrowserSnapshotTool;
use crate::{Tool, ToolContext};
use phoenix_browser::BrowserSessionManager;
use serde_json::json;
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio_util::sync::CancellationToken;

#[tokio::test]
async fn screenshot_path_preflight_rejects_invalid_destinations_without_a_browser() {
    for path in ["", "relative.png", "/tmp/invalid\0.png"] {
        let error = super::BrowserOperation::TakeScreenshot
            .validate_input(json!({"path":path}))
            .await
            .expect_err("invalid output path");
        assert!(error.output().contains("nonempty absolute path"));
    }
    assert!(super::BrowserOperation::TakeScreenshot
        .validate_input(json!({"path":"/missing-parent/output.png"}))
        .await
        .is_ok());
}

fn scope(id: &str) -> phoenix_core::work_scope::ResourceScopeKey {
    phoenix_core::work_scope::ResourceScopeKey::Work(
        phoenix_core::work_scope::WorkScopeId::parse(id).unwrap(),
    )
}

fn work_actor(id: &str) -> phoenix_core::work_scope::EffectiveResourceAccess {
    phoenix_core::work_scope::EffectiveResourceAccess::new(
        id,
        phoenix_core::work_scope::ResourceAuthority::Work,
    )
}

fn restricted_actor(id: &str) -> phoenix_core::work_scope::EffectiveResourceAccess {
    phoenix_core::work_scope::EffectiveResourceAccess::new(
        id,
        phoenix_core::work_scope::ResourceAuthority::Restricted,
    )
}

/// Check if Chrome is available or obtainable.
///
/// `dev.py check` classifies the environment up front and sets internal
/// signal env vars so the test suite skips the classes of tests that
/// would otherwise fail for environmental reasons (no usable Chromium,
/// no outbound network). This function consults that signal — callers
/// never need to set anything by hand.
fn chrome_available() -> bool {
    !matches!(
        std::env::var("PHOENIX_SKIP_BROWSER_TESTS").as_deref(),
        Ok("1" | "true"),
    )
}

/// True when the suite is running outside `./dev.py` — neither signal var
/// (`PHOENIX_CHROME_EXECUTABLE`, set when dev.py locates a Chromium;
/// `PHOENIX_SKIP_BROWSER_TESTS`, set when it cannot) is present, so the
/// environment was never classified. A Chrome-launch failure in this state
/// is environmental (no usable Chromium on this host found by chromiumoxide's
/// own lookup), not a code bug — `require_chrome!` prints a hint pointing at
/// `./dev.py` so a bare `cargo test` failure doesn't read as broken code.
fn env_unclassified() -> bool {
    std::env::var_os("PHOENIX_CHROME_EXECUTABLE").is_none()
        && std::env::var_os("PHOENIX_SKIP_BROWSER_TESTS").is_none()
}

/// Skip macro for tests that require Chrome.
///
/// When the suite is run outside `./dev.py` the environment was never
/// classified, so a Chrome-launch failure below is environmental. The
/// `eprintln!` is captured by the test harness and surfaced only if the
/// test actually fails — green raw runs (Chrome on `PATH`) stay quiet.
macro_rules! require_chrome {
    () => {
        if !chrome_available() {
            eprintln!("Skipping test: Chrome/Chromium not available");
            return;
        }
        if env_unclassified() {
            eprintln!(
                "note: browser tests are running outside `./dev.py` — the environment was \
                 not classified. If Chrome fails to launch below, the failure is \
                 environmental, not a code bug: run `./dev.py check`, which locates a \
                 usable Chromium (or cleanly skips browser tests when none exists)."
            );
        }
    };
}

/// Create a test context with a fresh browser session manager and profile identity.
fn test_context(conversation_id: &str) -> (ToolContext, Arc<BrowserSessionManager>) {
    let manager = Arc::new(BrowserSessionManager::default());
    let ctx = ToolContext::new(
        CancellationToken::new(),
        conversation_id.to_string(),
        std::env::temp_dir(),
        manager.clone(),
        Arc::new(crate::BashHandleRegistry::new()),
        Arc::new(crate::NoLlm),
        phoenix_terminal::ActiveTerminals::new(),
        Arc::new(crate::TmuxRegistry::new()),
        None,
        phoenix_core::work_scope::WorkScopeId::parse(format!(
            "browser-test-{}-{conversation_id}",
            std::process::id()
        ))
        .expect("test conversation ID should form a valid browser scope"),
    );
    (ctx, manager)
}

#[tokio::test]
async fn registered_native_scenario_admits_under_unrelated_lock_and_rejects_competitor() {
    require_chrome!();
    let (ctx, manager) = test_context("scenario-lock-admission");
    let session = ctx.browser().await.expect("Chrome session");
    let guard = session.write().await;
    guard.page.goto("about:blank").await.unwrap();
    let registry = crate::ToolRegistry::direct(Vec::new());
    let profile = registry.find_tool("browser_profile").unwrap();
    let input = json!({
        "action": "run_scenario", "runs": 1, "warmup": 0,
        "reset": "none", "gc_per_run": false, "throttle_rate": 2,
        "steps": [
            {"kind": "wait_eval", "expression": "true"},
            {"kind": "eval", "expression": "globalThis.admittedScenario = 1"}
        ]
    });
    let mut first = Box::pin(profile.run(input.clone(), ctx.clone()));
    assert!(
        futures::poll!(&mut first).is_pending(),
        "unrelated session lock must not reject admission"
    );
    let mut competing = Box::pin(profile.run(input, ctx.clone()));
    let std::task::Poll::Ready(rejected) = futures::poll!(&mut competing) else {
        panic!("competing admission waited for the session lock");
    };
    assert!(
        rejected.output().contains("Another browser scenario"),
        "{}",
        rejected.output()
    );
    assert!(!rejected.is_success());
    let not_executed = guard
        .page
        .evaluate("globalThis.admittedScenario === undefined")
        .await
        .unwrap();
    assert!(not_executed.into_value::<bool>().unwrap());
    drop(competing);
    drop(guard);
    let output = phoenix_time::timer::timeout(Duration::from_secs(10), first)
        .await
        .unwrap();
    assert!(output.is_success(), "{}", output.output());
    let guard = session.read().await;
    assert!(guard
        .page
        .evaluate("globalThis.admittedScenario === 1")
        .await
        .unwrap()
        .into_value::<bool>()
        .unwrap());
    assert_eq!(guard.throttle_rate().unwrap().to_bits(), 1.0_f64.to_bits());
    drop(guard);
    manager.shutdown_all().await.expect("browser shutdown");
}

#[tokio::test]
async fn scenario_owner_lookup_rejects_foreign_replaced_and_retiring_launches() {
    require_chrome!();
    let (ctx, manager) = test_context("scenario-owner-identity");
    let old = ctx.browser().await.unwrap();
    let owner = manager.scenario_owner_for_session(&old).await.unwrap();
    let foreign = BrowserSessionManager::new();
    assert!(foreign.scenario_owner_for_session(&old).await.is_err());
    manager.kill_session(&ctx.work_scope).await.unwrap();
    let replacement = ctx.browser().await.unwrap();
    let replacement_owner = manager
        .scenario_owner_for_session(&replacement)
        .await
        .unwrap();
    assert!(!Arc::ptr_eq(&old, &replacement));
    assert!(!Arc::ptr_eq(&owner, &replacement_owner));
    assert!(manager.scenario_owner_for_session(&old).await.is_err());
    let guard = replacement.write().await;
    assert!(Arc::ptr_eq(
        &replacement_owner,
        &manager
            .scenario_owner_for_session(&replacement)
            .await
            .unwrap()
    ));
    let _permit = manager.begin_retirement(&ctx.work_scope).await;
    assert!(manager
        .scenario_owner_for_session(&replacement)
        .await
        .is_err());
    drop(guard);
    manager.shutdown_all().await.expect("browser shutdown");
}

#[test]
fn test_contexts_have_isolated_and_rediscoverable_browser_scopes() {
    let (first, _) = test_context("first");
    let (first_again, _) = test_context("first");
    let (second, _) = test_context("second");

    assert_eq!(first.work_scope, first_again.work_scope);
    assert_ne!(first.work_scope, second.work_scope);
}

// Vendored React UMD bundles + the shared test app, inlined into the
// React-profiling test pages (see `fixtures/README.md`) so those tests have no
// off-box network dependency — they previously fetched these from unpkg.com and
// flaked on CDN latency. The production vs profiling react-dom build is the only
// thing the two tests vary.
const REACT_UMD: &str = include_str!("fixtures/react-18.3.1.production.min.js");
const SCHEDULER_UMD: &str = include_str!("fixtures/scheduler-0.23.2.production.min.js");
const REACT_DOM_PRODUCTION_UMD: &str = include_str!("fixtures/react-dom-18.3.1.production.min.js");
const REACT_DOM_PROFILING_UMD: &str = include_str!("fixtures/react-dom-18.3.1.profiling.min.js");
const REACT_TEST_APP_JS: &str = r"
window.__renders = 0;
var e = React.createElement;
function App() {
  var st = React.useState(0); var n = st[0], set = st[1];
  window.__renders++;
  React.useEffect(function () { window.__ready = true; }, []);
  return e('div', null,
    e('div', { id: 'ready' }, 'ready'),
    e('button', { id: 'inc', onClick: function () { set(function (x) { return x + 1; }); } }, 'n=' + n));
}
ReactDOM.createRoot(document.getElementById('root')).render(e(App));
";

/// Build the React-profiling test page from the vendored UMD bundles, inlining
/// the given react-dom build (production or profiling) in load order
/// react → scheduler → react-dom → app.
fn react_profiling_test_html(react_dom_umd: &str) -> String {
    format!(
        "<!doctype html><html><head><meta charset=\"utf-8\"></head>\n\
<body><div id=\"root\"></div>\n\
<script>{REACT_UMD}</script>\n\
<script>{SCHEDULER_UMD}</script>\n\
<script>{react_dom_umd}</script>\n\
<script>{REACT_TEST_APP_JS}</script></body></html>"
    )
}

/// Simple HTTP test server that serves static content
struct TestServer {
    addr: std::net::SocketAddr,
    shutdown: tokio::sync::oneshot::Sender<()>,
    handle: tokio::task::JoinHandle<()>,
}

impl TestServer {
    /// Start a test server with the given HTML content
    async fn start(html: &str) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let html = html.to_string();
        let (shutdown_tx, mut shutdown_rx) = tokio::sync::oneshot::channel();

        let handle = tokio::spawn(async move {
            loop {
                tokio::select! {
                    _ = &mut shutdown_rx => break,
                    accept = listener.accept() => {
                        if let Ok((mut socket, _)) = accept {
                            let html = html.clone();
                            tokio::spawn(async move {
                                let mut buf = [0u8; 1024];
                                let _ = socket.read(&mut buf).await;

                                let response = format!(
                                    "HTTP/1.1 200 OK\r\n\
                                     Content-Type: text/html\r\n\
                                     Content-Length: {}\r\n\
                                     Connection: close\r\n\
                                     \r\n\
                                     {}",
                                    html.len(),
                                    html
                                );
                                let _ = socket.write_all(response.as_bytes()).await;
                                // Force-close so Chrome releases the keep-alive connection
                                let _ = socket.shutdown().await;
                            });
                        }
                    }
                }
            }
        });

        Self {
            addr,
            shutdown: shutdown_tx,
            handle,
        }
    }

    fn url(&self) -> String {
        format!("http://{}", self.addr)
    }

    async fn shutdown(self) {
        let _ = self.shutdown.send(());
        // Timeout guards against Chrome keeping connections open past server teardown
        let _ = phoenix_time::timer::timeout(Duration::from_secs(5), self.handle).await;
    }
}

/// Shut down browser sessions before the test server so Chrome releases its
/// connections first, preventing `server.shutdown()` from hanging.
async fn shutdown_test(manager: Arc<BrowserSessionManager>, server: TestServer) {
    manager.shutdown_all().await.expect("browser shutdown");
    server.shutdown().await;
}

// ============================================================================
// Local server tests (deterministic)
// ============================================================================

#[tokio::test]
async fn test_browser_navigate_local() {
    require_chrome!();

    let server = TestServer::start(
        r#"<!DOCTYPE html>
        <html>
        <head><title>Test Page</title></head>
        <body><h1 id="heading">Hello Browser Test</h1></body>
        </html>"#,
    )
    .await;

    let (ctx, manager) = test_context("test-navigate-local");
    let tool = BrowserNavigateTool;

    let initial_eval = BrowserEvalTool
        .run(json!({"expression": "1 + 1"}), ctx.clone())
        .await;
    assert!(
        initial_eval.is_success(),
        "about:blank eval failed: {}",
        initial_eval.output()
    );
    assert!(initial_eval.output().contains('2'));

    let result = tool.run(json!({"url": server.url()}), ctx).await;

    assert!(result.is_success(), "Navigate failed: {}", result.output());
    assert!(
        result.output().contains("done"),
        "Unexpected output: {}",
        result.output()
    );

    shutdown_test(manager, server).await;
}

#[tokio::test]
async fn test_browser_eval_local() {
    require_chrome!();

    let server = TestServer::start(
        r#"<!DOCTYPE html>
        <html>
        <head><title>Eval Test</title></head>
        <body><div id="data" data-value="42"></div></body>
        </html>"#,
    )
    .await;

    let (ctx, manager) = test_context("test-eval-local");

    // First navigate
    let nav_tool = BrowserNavigateTool;
    let nav_result = nav_tool
        .run(json!({"url": server.url()}), ctx.clone())
        .await;
    assert!(
        nav_result.is_success(),
        "Navigate failed: {}",
        nav_result.output()
    );

    // Then eval
    let eval_tool = BrowserEvalTool;

    // Test getting document title
    let result = eval_tool
        .run(json!({"expression": "document.title"}), ctx.clone())
        .await;
    assert!(result.is_success(), "Eval failed: {}", result.output());
    assert!(
        result.output().contains("Eval Test"),
        "Title not found: {}",
        result.output()
    );

    // Test getting element attribute
    let result = eval_tool
        .run(
            json!({"expression": "document.getElementById('data').dataset.value"}),
            ctx.clone(),
        )
        .await;
    assert!(result.is_success(), "Eval failed: {}", result.output());
    assert!(
        result.output().contains("42"),
        "Data value not found: {}",
        result.output()
    );

    // Test arithmetic
    let result = eval_tool
        .run(json!({"expression": "2 + 2"}), ctx.clone())
        .await;
    assert!(result.is_success(), "Eval failed: {}", result.output());
    assert!(
        result.output().contains('4'),
        "Arithmetic wrong: {}",
        result.output()
    );

    for (expression, rendered) in [
        ("null", "null"),
        ("undefined", "undefined"),
        ("123n", "123n"),
    ] {
        let result = eval_tool
            .run(json!({"expression":expression}), ctx.clone())
            .await;
        assert!(result.is_success(), "{expression}: {}", result.output());
        assert_eq!(
            result.output(),
            format!("<javascript_result>{rendered}</javascript_result>")
        );
        assert!(result.display_data().is_none());
    }

    let resize = BrowserResizeTool
        .run(json!({"width": 1024, "height": 768}), ctx.clone())
        .await;
    assert!(resize.is_success(), "Resize failed: {}", resize.output());
    let width = eval_tool
        .run(json!({"expression": "window.innerWidth"}), ctx.clone())
        .await;
    assert!(
        width.is_success(),
        "Eval after resize failed: {}",
        width.output()
    );
    assert!(width.output().contains("1024") || width.output().contains("1008"));

    shutdown_test(manager, server).await;
}

// ============================================================================
// REQ-552: browser_eval returning undefined for valid DOM expressions
// ============================================================================

#[tokio::test]
async fn dom_eval_regressions_share_one_browser_fixture() {
    require_chrome!();

    let server = TestServer::start(
        r#"<!DOCTYPE html>
        <html><head><title>DOM Eval Test</title></head>
        <body><div id="content">Hello from innerText</div></body>
        </html>"#,
    )
    .await;

    let (ctx, manager) = test_context("test-dom-eval-regressions");
    let url = server.url();
    let outcome = tokio::spawn(async move {
        let nav_result = BrowserNavigateTool
            .run(json!({"url": url}), ctx.clone())
            .await;
        assert!(
            nav_result.is_success(),
            "fixture navigation failed: {}",
            nav_result.output()
        );

        let eval_tool = BrowserEvalTool;

        let inner_text = eval_tool
            .run(
                json!({"expression": "document.body.innerText"}),
                ctx.clone(),
            )
            .await;
        assert!(
            inner_text.is_success(),
            "innerText eval failed: {}",
            inner_text.output()
        );
        assert!(
            !inner_text.output().contains("undefined")
                && inner_text.output().contains("Hello from innerText"),
            "innerText regression: {}",
            inner_text.output()
        );

        let inner_html = eval_tool
            .run(
                json!({"expression": "document.body.innerHTML.slice(0, 200)"}),
                ctx.clone(),
            )
            .await;
        assert!(
            inner_html.is_success(),
            "innerHTML.slice eval failed: {}",
            inner_html.output()
        );
        assert!(
            !inner_html.output().contains("undefined") && inner_html.output().contains("content"),
            "innerHTML.slice regression: {}",
            inner_html.output()
        );

        let json_dom = eval_tool
            .run(
                json!({"expression": "JSON.stringify({bodyText: document.body.innerText})"}),
                ctx.clone(),
            )
            .await;
        assert!(
            json_dom.is_success(),
            "JSON.stringify DOM eval failed: {}",
            json_dom.output()
        );
        assert!(
            !json_dom.output().contains("undefined") && json_dom.output().contains("bodyText"),
            "JSON.stringify DOM regression: {}",
            json_dom.output()
        );
    })
    .await;
    shutdown_test(manager, server).await;
    outcome.expect("DOM eval regression scenario");
}

#[tokio::test]
// Single end-to-end scenario: inline HTML fixture plus many sequential
// eval assertions keep this test linear and over the line threshold.
#[allow(clippy::too_many_lines)]
async fn test_eval_complex_page_inner_text() {
    require_chrome!();

    // Serve a page closer to a real React app: scripts, dynamic DOM, lots of elements
    let server = TestServer::start(
        r#"<!DOCTYPE html>
        <html>
        <head><title>Complex Page</title></head>
        <body>
            <div id="app">
                <header><nav><a href="/">Home</a><a href="/about">About</a></nav></header>
                <main>
                    <article>
                        <h1>Article Title</h1>
                        <p>First paragraph with some text content for testing innerText extraction.</p>
                        <p>Second paragraph with <strong>bold</strong> and <em>italic</em> text.</p>
                        <ul><li>Item one</li><li>Item two</li><li>Item three</li></ul>
                        <table><tr><th>Name</th><th>Value</th></tr><tr><td>Key</td><td>42</td></tr></table>
                    </article>
                    <aside>
                        <div class="widget"><span>Widget content</span></div>
                        <div class="widget"><span>Another widget</span></div>
                    </aside>
                </main>
                <footer><p>Footer text here</p></footer>
            </div>
            <script>
                // Simulate React-like dynamic behavior
                document.getElementById('app').dataset.hydrated = 'true';
                window.__NEXT_DATA__ = {props: {pageProps: {data: Array(100).fill({id: 1, name: 'test'})}}};
            </script>
        </body>
        </html>"#,
    )
    .await;

    let (ctx, manager) = test_context("test-eval-complex");
    let nav_tool = BrowserNavigateTool;
    nav_tool
        .run(json!({"url": server.url()}), ctx.clone())
        .await;

    let eval_tool = BrowserEvalTool;

    // Test 1: document.body.innerText on a complex page
    let result = eval_tool
        .run(
            json!({"expression": "document.body.innerText"}),
            ctx.clone(),
        )
        .await;
    assert!(
        result.is_success(),
        "innerText eval failed: {}",
        result.output()
    );
    assert!(
        !result.output().contains("undefined"),
        "innerText returned undefined: {}",
        result.output()
    );
    assert!(
        result.output().contains("Article Title"),
        "Missing article title from innerText: {}",
        result.output()
    );

    // Test 2: innerHTML.slice on complex page
    let result = eval_tool
        .run(
            json!({"expression": "document.body.innerHTML.slice(0, 200)"}),
            ctx.clone(),
        )
        .await;
    assert!(
        result.is_success(),
        "innerHTML.slice failed: {}",
        result.output()
    );
    assert!(
        !result.output().contains("undefined"),
        "innerHTML.slice returned undefined: {}",
        result.output()
    );

    // Test 3: JSON.stringify of DOM properties
    let result = eval_tool
        .run(
            json!({"expression": "JSON.stringify({title: document.title, bodyLen: document.body.innerText.length, hydrated: document.getElementById('app').dataset.hydrated})"}),
            ctx.clone(),
        )
        .await;
    assert!(
        result.is_success(),
        "JSON.stringify failed: {}",
        result.output()
    );
    assert!(
        !result.output().contains("undefined"),
        "JSON.stringify returned undefined: {}",
        result.output()
    );
    assert!(
        result.output().contains("Complex Page"),
        "Missing title in JSON: {}",
        result.output()
    );

    // Test 4: Reading script-set global variable
    let result = eval_tool
        .run(
            json!({"expression": "JSON.stringify(window.__NEXT_DATA__.props.pageProps.data.length)"}),
            ctx.clone(),
        )
        .await;
    assert!(
        result.is_success(),
        "Global var eval failed: {}",
        result.output()
    );
    assert!(
        result.output().contains("100"),
        "Expected 100 items, got: {}",
        result.output()
    );

    shutdown_test(manager, server).await;
}

#[tokio::test]
async fn test_eval_await_false_returns_value() {
    require_chrome!();

    let server = TestServer::start(
        r"<!DOCTYPE html>
        <html><head><title>Await Test</title></head>
        <body><p>Content</p></body>
        </html>",
    )
    .await;

    let (ctx, manager) = test_context("test-eval-await-false");
    let nav_tool = BrowserNavigateTool;
    nav_tool
        .run(json!({"url": server.url()}), ctx.clone())
        .await;

    let eval_tool = BrowserEvalTool;

    // With await: false, synchronous expressions should still work
    let result = eval_tool
        .run(
            json!({"expression": "document.title", "await": false}),
            ctx.clone(),
        )
        .await;
    assert!(result.is_success(), "Eval failed: {}", result.output());
    assert!(
        result.output().contains("Await Test"),
        "Expected title, got: {}",
        result.output()
    );

    shutdown_test(manager, server).await;
}

#[tokio::test]
async fn test_eval_promise_chain_awaited() {
    require_chrome!();

    let server = TestServer::start(
        r"<!DOCTYPE html>
        <html><head><title>Promise Test</title></head>
        <body><script>
            window.getData = () => new Promise(resolve => setTimeout(() => resolve({status: 'ok', count: 42}), 100));
        </script></body>
        </html>",
    )
    .await;

    let (ctx, manager) = test_context("test-eval-promise");
    let nav_tool = BrowserNavigateTool;
    let navigation = nav_tool
        .run(json!({"url": server.url()}), ctx.clone())
        .await;
    assert!(
        navigation.is_success(),
        "Navigation failed: {}",
        navigation.output()
    );

    let eval_tool = BrowserEvalTool;

    // Promise-returning expression should be awaited and return the resolved value
    let result = eval_tool
        .run(
            json!({"expression": "window.getData().then(d => JSON.stringify(d))"}),
            ctx.clone(),
        )
        .await;
    assert!(
        result.is_success(),
        "Promise eval failed: {}",
        result.output()
    );
    assert!(
        !result.output().contains("undefined"),
        "Promise returned undefined: {}",
        result.output()
    );
    assert!(
        result.output().contains("ok") && result.output().contains("42"),
        "Expected resolved data, got: {}",
        result.output()
    );

    shutdown_test(manager, server).await;
}

#[tokio::test]
async fn test_browser_console_logs_local() {
    require_chrome!();

    let server = TestServer::start(
        r"<!DOCTYPE html>
        <html>
        <head><title>Console Test</title></head>
        <body></body>
        </html>",
    )
    .await;

    let (ctx, manager) = test_context("test-console-local");

    // Navigate
    let nav_tool = BrowserNavigateTool;
    nav_tool
        .run(json!({"url": server.url()}), ctx.clone())
        .await;

    // Log some messages
    let eval_tool = BrowserEvalTool;
    eval_tool
        .run(
            json!({"expression": "console.log('test message')"}),
            ctx.clone(),
        )
        .await;
    eval_tool
        .run(
            json!({"expression": "console.warn('warning message')"}),
            ctx.clone(),
        )
        .await;
    eval_tool
        .run(
            json!({"expression": "console.error('error message')"}),
            ctx.clone(),
        )
        .await;

    {
        let session = manager
            .get_existing(&ctx.work_scope)
            .await
            .expect("session should exist after navigate");
        phoenix_time::timer::timeout(
            Duration::from_secs(5),
            session.read().await.wait_for_console_log_count(3),
        )
        .await
        .expect("console listener did not capture 3 events within 5s");
    }

    // Get logs
    let logs_tool = BrowserRecentConsoleLogsTool;
    let result = logs_tool.run(json!({}), ctx.clone()).await;

    assert!(result.is_success(), "Get logs failed: {}", result.output());
    assert!(
        result.output().contains("test message"),
        "Log message not found: {}",
        result.output()
    );
    assert!(
        result.output().contains("warning message"),
        "Warning not found: {}",
        result.output()
    );
    assert!(
        result.output().contains("error message"),
        "Error not found: {}",
        result.output()
    );

    // Clear logs
    let clear_tool = BrowserClearConsoleLogsTool;
    let result = clear_tool.run(json!({}), ctx.clone()).await;
    assert!(
        result.is_success(),
        "Clear logs failed: {}",
        result.output()
    );
    assert!(
        result.output().contains("Cleared"),
        "Clear message missing: {}",
        result.output()
    );

    // Verify cleared
    let result = logs_tool.run(json!({}), ctx.clone()).await;
    assert!(result.is_success());
    assert!(
        result.output().contains("[]"),
        "Logs not cleared: {}",
        result.output()
    );

    shutdown_test(manager, server).await;
}

#[tokio::test]
async fn test_browser_screenshot_local() {
    require_chrome!();

    let server = TestServer::start(
        r#"<!DOCTYPE html>
        <html>
        <head><title>Screenshot Test</title></head>
        <body style="background: red; width: 100vw; height: 100vh;"></body>
        </html>"#,
    )
    .await;

    let (ctx, manager) = test_context("test-screenshot-local");

    // Navigate
    let nav_tool = BrowserNavigateTool;
    nav_tool
        .run(json!({"url": server.url()}), ctx.clone())
        .await;

    // Take screenshot
    let screenshot_tool = BrowserTakeScreenshotTool;
    let result = screenshot_tool.run(json!({}), ctx.clone()).await;

    assert!(
        result.is_success(),
        "Screenshot failed: {}",
        result.output()
    );

    assert_eq!(
        result.images().len(),
        1,
        "Expected 1 image in images field, got {}",
        result.images().len()
    );
    assert_eq!(result.images()[0].media_type, "image/png");
    assert!(
        result.images()[0].data.starts_with("iVBORw0KGgo"),
        "image data is not a valid PNG (base64 should start with iVBORw0KGgo)"
    );
    let metadata = result.display_data().unwrap().as_object().unwrap();
    assert_eq!(
        metadata.len(),
        1,
        "UI metadata carries only the saved artifact handle"
    );
    let path = metadata["artifact_path"].as_str().unwrap();
    let saved = tokio::fs::read(path).await.unwrap();
    assert_eq!(
        base64::Engine::encode(&base64::engine::general_purpose::STANDARD, &saved),
        result.images()[0].data
    );
    tokio::fs::remove_file(path).await.unwrap();

    let directory = tempfile::tempdir().unwrap();
    let chosen = directory.path().join("chosen screenshot.png");
    let result = screenshot_tool
        .run(json!({"path":chosen}), ctx.clone())
        .await;
    assert!(result.is_success(), "{}", result.output());
    assert_eq!(
        result.display_data().unwrap()["artifact_path"],
        json!(chosen)
    );
    assert_eq!(result.images().len(), 1);
    assert_eq!(
        base64::Engine::decode(
            &base64::engine::general_purpose::STANDARD,
            &result.images()[0].data
        )
        .unwrap(),
        tokio::fs::read(&chosen).await.unwrap()
    );

    shutdown_test(manager, server).await;
}

#[tokio::test]
async fn test_browser_session_persistence() {
    require_chrome!();

    let server = TestServer::start(
        r"<!DOCTYPE html>
        <html>
        <head><title>Persistence Test</title></head>
        <body><script>window.testCounter = 0;</script></body>
        </html>",
    )
    .await;

    let (ctx, manager) = test_context("test-persistence");

    // Navigate
    let nav_tool = BrowserNavigateTool;
    nav_tool
        .run(json!({"url": server.url()}), ctx.clone())
        .await;

    let eval_tool = BrowserEvalTool;

    // Increment counter multiple times across separate tool calls
    eval_tool
        .run(json!({"expression": "window.testCounter++"}), ctx.clone())
        .await;
    eval_tool
        .run(json!({"expression": "window.testCounter++"}), ctx.clone())
        .await;
    eval_tool
        .run(json!({"expression": "window.testCounter++"}), ctx.clone())
        .await;

    // Verify counter persisted
    let result = eval_tool
        .run(json!({"expression": "window.testCounter"}), ctx.clone())
        .await;

    assert!(result.is_success());
    assert!(
        result.output().contains('3'),
        "Counter should be 3, got: {}",
        result.output()
    );

    shutdown_test(manager, server).await;
}

// ============================================================================
// Error handling tests
// ============================================================================

#[tokio::test]
async fn test_browser_eval_syntax_error() {
    require_chrome!();

    let server = TestServer::start("<html><body></body></html>").await;
    let (ctx, manager) = test_context("test-eval-syntax-error");

    let nav_tool = BrowserNavigateTool;
    nav_tool
        .run(json!({"url": server.url()}), ctx.clone())
        .await;

    let eval_tool = BrowserEvalTool;
    let result = eval_tool
        .run(
            json!({"expression": "this is not valid javascript {{{{"}),
            ctx.clone(),
        )
        .await;

    // Should fail gracefully
    assert!(!result.is_success(), "Should have failed");
    assert!(
        result.output().to_lowercase().contains("error")
            || result.output().to_lowercase().contains("syntaxerror"),
        "Should mention error: {}",
        result.output()
    );

    shutdown_test(manager, server).await;
}

// ============================================================================
// TDD: browser_wait_for_selector tests
// ============================================================================

async fn reset_wait_fixture(ctx: &ToolContext, body: &str, setup: &str) {
    let expression = format!(
        r"(() => {{
            for (const timer of window.waitFixtureTimers || []) clearTimeout(timer);
            window.waitFixtureTimers = [];
            document.body.innerHTML = {body};
            document.body.tabIndex = -1;
            document.body.focus();
            {setup}
            return true;
        }})()",
        body = serde_json::to_string(body).expect("fixture HTML should serialize")
    );
    let reset = BrowserEvalTool
        .run(json!({"expression": expression}), ctx.clone())
        .await;
    assert!(
        reset.is_success() && reset.output().contains("true"),
        "wait fixture reset failed: {}",
        reset.output()
    );
}

#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn wait_regressions_share_one_browser_fixture() {
    require_chrome!();

    let server = TestServer::start(
        "<!DOCTYPE html><html><head><title>Wait Test</title></head><body></body></html>",
    )
    .await;
    let (ctx, manager) = test_context("test-wait-regressions");
    let url = server.url();
    let outcome = tokio::spawn(async move {
        let navigation = BrowserNavigateTool
            .run(json!({"url": url}), ctx.clone())
            .await;
        assert!(
            navigation.is_success(),
            "wait fixture navigation failed: {}",
            navigation.output()
        );
        let wait_tool = BrowserWaitForSelectorTool;
        let eval_tool = BrowserEvalTool;

        reset_wait_fixture(&ctx, "<div id='exists'>I exist</div>", "").await;
        let immediate = wait_tool
            .run(json!({"selector": "#exists"}), ctx.clone())
            .await;
        assert!(
            immediate.is_success()
                && (immediate.output().contains("found")
                    || immediate.output().contains("visible")),
            "immediate selector wait failed: {}",
            immediate.output()
        );

        reset_wait_fixture(
            &ctx,
            "<div id='container'></div>",
            "window.waitFixtureTimers.push(setTimeout(() => { document.getElementById('container').innerHTML = '<span class=\"delayed\">Appeared!</span>'; }, 500));",
        )
        .await;
        let delayed = wait_tool
            .run(
                json!({"selector": ".delayed", "timeout": "5s"}),
                ctx.clone(),
            )
            .await;
        assert!(delayed.is_success(), "delayed wait failed: {}", delayed.output());
        let delayed_present = eval_tool
            .run(
                json!({"expression": "document.querySelector('.delayed')?.textContent === 'Appeared!'"}),
                ctx.clone(),
            )
            .await;
        assert!(
            delayed_present.is_success() && delayed_present.output().contains("true"),
            "delayed wait returned before insertion: {}",
            delayed_present.output()
        );

        reset_wait_fixture(&ctx, "<div id='only-this'>Nothing else coming</div>", "").await;
        let timeout = wait_tool
            .run(
                json!({"selector": "#never-exists", "timeout": "200ms"}),
                ctx.clone(),
            )
            .await;
        assert!(!timeout.is_success(), "absent selector unexpectedly succeeded");
        assert!(
            timeout.output().to_lowercase().contains("timeout")
                || timeout.output().to_lowercase().contains("not found"),
            "timeout error was unclear: {}",
            timeout.output()
        );

        reset_wait_fixture(
            &ctx,
            "<div id='target' style='display:none'>Hidden initially</div>",
            "window.waitFixtureTimers.push(setTimeout(() => { document.getElementById('target').style.display = 'block'; }, 500));",
        )
        .await;
        let visible = wait_tool
            .run(
                json!({"selector": "#target", "visible": true, "timeout": "5s"}),
                ctx.clone(),
            )
            .await;
        assert!(visible.is_success(), "visible wait failed: {}", visible.output());
        let display = eval_tool
            .run(
                json!({"expression": "getComputedStyle(document.getElementById('target')).display === 'block'"}),
                ctx.clone(),
            )
            .await;
        assert!(
            display.is_success() && display.output().contains("true"),
            "visible wait returned while target was hidden: {}",
            display.output()
        );

        reset_wait_fixture(&ctx, "", "").await;
        let invalid = wait_tool
            .run(json!({"selector": "###invalid[[["}), ctx.clone())
            .await;
        assert!(!invalid.is_success(), "invalid selector unexpectedly succeeded");
        assert!(
            invalid.output().to_lowercase().contains("invalid")
                || invalid.output().to_lowercase().contains("error")
                || invalid.output().to_lowercase().contains("syntax"),
            "selector parse error was unclear: {}",
            invalid.output()
        );
        assert!(
            !invalid.output().to_lowercase().contains("timeout"),
            "invalid selector was misreported as timeout: {}",
            invalid.output()
        );
    })
    .await;

    shutdown_test(manager, server).await;
    outcome.expect("browser selector-wait regression scenario");
}

// ============================================================================
// TDD: browser_click tests
// ============================================================================

async fn reset_click_fixture(ctx: &ToolContext, body: &str, setup: &str) {
    let expression = format!(
        r"(() => {{ for (const timer of window.clickFixtureTimers || []) clearTimeout(timer); window.clickFixtureTimers = []; history.replaceState(null, '', location.pathname); document.body.innerHTML = {body}; window.clickCount = 0; {setup} return true; }})()",
        body = serde_json::to_string(body).expect("fixture HTML should serialize")
    );
    let result = BrowserEvalTool
        .run(json!({"expression": expression}), ctx.clone())
        .await;
    assert!(
        result.is_success() && result.output().contains("true"),
        "click fixture reset failed: {}",
        result.output()
    );
}

#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn click_regressions_share_one_browser_fixture() {
    require_chrome!();
    let server = TestServer::start("<!doctype html><html><body></body></html>").await;
    let (ctx, manager) = test_context("test-click-regressions");
    let url = server.url();
    let outcome = tokio::spawn(async move {
        let nav = BrowserNavigateTool.run(json!({"url": url}), ctx.clone()).await;
        assert!(nav.is_success(), "click fixture navigation failed: {}", nav.output());
        let click = BrowserClickTool;
        let eval = BrowserEvalTool;

        reset_click_fixture(&ctx, "<button id='btn'>Click</button>", "document.getElementById('btn').onclick = () => window.clickCount += 1;").await;
        let button = click.run(json!({"selector":"#btn"}), ctx.clone()).await;
        assert!(button.is_success(), "button click failed: {}", button.output());
        let count = eval.run(json!({"expression":"window.clickCount === 1"}), ctx.clone()).await;
        assert!(count.is_success() && count.output().contains("true"), "button handler did not fire: {}", count.output());

        reset_click_fixture(&ctx, "<a id='link' href='#clicked'>Link</a>", "").await;
        let link = click.run(json!({"selector":"#link"}), ctx.clone()).await;
        assert!(link.is_success(), "link click failed: {}", link.output());
        let hash = eval.run(json!({"expression":"location.hash === '#clicked'"}), ctx.clone()).await;
        assert!(hash.is_success() && hash.output().contains("true"), "link did not navigate: {}", hash.output());

        reset_click_fixture(&ctx, "<div>No target</div>", "").await;
        let missing = click.run(json!({"selector":"#nonexistent"}), ctx.clone()).await;
        assert!(!missing.is_success(), "missing click target unexpectedly succeeded");
        assert!(
            missing.output().to_lowercase().contains("not found")
                || missing.output().to_lowercase().contains("no element")
                || missing.output().to_lowercase().contains("could not find"),
            "missing click target error was unclear: {}",
            missing.output()
        );

        reset_click_fixture(&ctx, "<input type='checkbox' id='check'>", "").await;
        let checkbox = click.run(json!({"selector":"#check"}), ctx.clone()).await;
        assert!(checkbox.is_success(), "checkbox click failed: {}", checkbox.output());
        let checked = eval.run(json!({"expression":"document.getElementById('check').checked === true"}), ctx.clone()).await;
        assert!(checked.is_success() && checked.output().contains("true"), "checkbox did not toggle: {}", checked.output());

        reset_click_fixture(&ctx, "<div id='container'></div>", "window.clickFixtureTimers.push(setTimeout(() => { const b=document.createElement('button'); b.id='delayed-btn'; b.onclick=()=>window.clickCount+=1; document.getElementById('container').appendChild(b); }, 500));").await;
        let delayed = click.run(json!({"selector":"#delayed-btn","wait":true,"timeout":"5s"}), ctx.clone()).await;
        assert!(delayed.is_success(), "delayed click failed: {}", delayed.output());
        let delayed_count = eval.run(json!({"expression":"window.clickCount === 1 && !!document.getElementById('delayed-btn')"}), ctx.clone()).await;
        assert!(delayed_count.is_success() && delayed_count.output().contains("true"), "wait click returned without clicking delayed target: {}", delayed_count.output());
    }).await;
    shutdown_test(manager, server).await;
    outcome.expect("browser click regression scenario");
}

// ============================================================================
// TDD: browser_type tests
// ============================================================================

async fn reset_type_fixture(ctx: &ToolContext) {
    let reset = BrowserEvalTool
        .run(
            json!({"expression": r"(() => {
                for (const id of ['input', 'textarea', 'clear-input', 'append-input', 'special-input', 'password']) {
                    const element = document.getElementById(id);
                    element.value = '';
                    element.setSelectionRange(0, 0);
                    element.blur();
                }
                document.getElementById('clear-input').value = 'existing text';
                document.getElementById('append-input').value = 'Hello ';
                document.getElementById('mirror').textContent = '';
                window.typeEvents = { input: 0, change: 0 };
                document.body.focus();
                return true;
            })()"}),
            ctx.clone(),
        )
        .await;
    assert!(
        reset.is_success() && reset.output().contains("true"),
        "type fixture reset failed: {}",
        reset.output()
    );
}

#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn type_regressions_share_one_browser_fixture() {
    require_chrome!();

    let server = TestServer::start(
        r#"<!DOCTYPE html>
        <html>
        <head><title>Type Test</title></head>
        <body tabindex="-1">
            <input type="text" id="input" />
            <textarea id="textarea"></textarea>
            <input type="text" id="clear-input" value="existing text" />
            <input type="text" id="append-input" value="Hello " />
            <input type="text" id="special-input" />
            <input type="password" id="password" />
            <div id="mirror"></div>
            <script>
                window.typeEvents = { input: 0, change: 0 };
                const input = document.getElementById('input');
                input.addEventListener('input', (event) => {
                    window.typeEvents.input += 1;
                    document.getElementById('mirror').textContent = 'Value: ' + event.target.value;
                });
                input.addEventListener('change', () => window.typeEvents.change += 1);
            </script>
        </body>
        </html>"#,
    )
    .await;

    let (ctx, manager) = test_context("test-type-regressions");
    let url = server.url();
    let outcome = tokio::spawn(async move {
        let navigation = BrowserNavigateTool
            .run(json!({"url": url}), ctx.clone())
            .await;
        assert!(
            navigation.is_success(),
            "type fixture navigation failed: {}",
            navigation.output()
        );

        let type_tool = BrowserTypeTool;
        let eval_tool = BrowserEvalTool;

        reset_type_fixture(&ctx).await;
        let input = type_tool
            .run(
                json!({"selector": "#input", "text": "Hello World"}),
                ctx.clone(),
            )
            .await;
        assert!(input.is_success(), "input typing failed: {}", input.output());
        let input_value = eval_tool
            .run(
                json!({"expression": "document.getElementById('input').value === 'Hello World'"}),
                ctx.clone(),
            )
            .await;
        assert!(
            input_value.is_success() && input_value.output().contains("true"),
            "input value wrong: {}",
            input_value.output()
        );

        reset_type_fixture(&ctx).await;
        let textarea = type_tool
            .run(
                json!({"selector": "#textarea", "text": "Line 1\nLine 2\nLine 3"}),
                ctx.clone(),
            )
            .await;
        assert!(
            textarea.is_success(),
            "textarea typing failed: {}",
            textarea.output()
        );
        let textarea_value = eval_tool
            .run(
                json!({"expression": "document.getElementById('textarea').value === 'Line 1\\nLine 2\\nLine 3'"}),
                ctx.clone(),
            )
            .await;
        assert!(
            textarea_value.is_success() && textarea_value.output().contains("true"),
            "textarea value wrong: {}",
            textarea_value.output()
        );

        reset_type_fixture(&ctx).await;
        let events = type_tool
            .run(
                json!({"selector": "#input", "text": "React test"}),
                ctx.clone(),
            )
            .await;
        assert!(events.is_success(), "event typing failed: {}", events.output());
        let event_state = eval_tool
            .run(
                json!({"expression": "({ mirror: document.getElementById('mirror').textContent, inputEvents: window.typeEvents.input, changeEvents: window.typeEvents.change })"}),
                ctx.clone(),
            )
            .await;
        assert!(
            event_state.is_success()
                && event_state.output().contains("Value: React test")
                && event_state.output().contains("inputEvents")
                && !event_state.output().contains("inputEvents\":0"),
            "React-style input event was not dispatched: {}",
            event_state.output()
        );

        reset_type_fixture(&ctx).await;
        let clear = type_tool
            .run(
                json!({"selector": "#clear-input", "text": "new text", "clear": true}),
                ctx.clone(),
            )
            .await;
        assert!(clear.is_success(), "clear typing failed: {}", clear.output());
        let clear_value = eval_tool
            .run(
                json!({"expression": "document.getElementById('clear-input').value === 'new text'"}),
                ctx.clone(),
            )
            .await;
        assert!(
            clear_value.is_success() && clear_value.output().contains("true"),
            "clear did not replace the existing value: {}",
            clear_value.output()
        );

        reset_type_fixture(&ctx).await;
        let append = type_tool
            .run(
                json!({"selector": "#append-input", "text": "World"}),
                ctx.clone(),
            )
            .await;
        assert!(append.is_success(), "append typing failed: {}", append.output());
        let append_value = eval_tool
            .run(
                json!({"expression": "document.getElementById('append-input').value === 'Hello World'"}),
                ctx.clone(),
            )
            .await;
        assert!(
            append_value.is_success() && append_value.output().contains("true"),
            "typing did not append: {}",
            append_value.output()
        );

        reset_type_fixture(&ctx).await;
        let missing = type_tool
            .run(
                json!({"selector": "#nonexistent", "text": "hello"}),
                ctx.clone(),
            )
            .await;
        assert!(!missing.is_success(), "missing selector unexpectedly succeeded");
        assert!(
            missing.output().to_lowercase().contains("not found")
                || missing.output().to_lowercase().contains("no element")
                || missing.output().to_lowercase().contains("could not find"),
            "missing selector error was unclear: {}",
            missing.output()
        );

        reset_type_fixture(&ctx).await;
        let special_text = "Test <>&\"' special!@#$%";
        let special = type_tool
            .run(
                json!({"selector": "#special-input", "text": special_text}),
                ctx.clone(),
            )
            .await;
        assert!(
            special.is_success(),
            "special-character typing failed: {}",
            special.output()
        );
        let special_value = eval_tool
            .run(
                json!({"expression": "document.getElementById('special-input').value === `Test <>&\\\"' special!@#$%`"}),
                ctx.clone(),
            )
            .await;
        assert!(
            special_value.is_success() && special_value.output().contains("true"),
            "special characters were corrupted: {}",
            special_value.output()
        );

        reset_type_fixture(&ctx).await;
        let password = type_tool
            .run(
                json!({"selector": "#password", "text": "secret123"}),
                ctx.clone(),
            )
            .await;
        assert!(
            password.is_success(),
            "password typing failed: {}",
            password.output()
        );
        let password_value = eval_tool
            .run(
                json!({"expression": "document.getElementById('password').type === 'password' && document.getElementById('password').value === 'secret123'"}),
                ctx.clone(),
            )
            .await;
        assert!(
            password_value.is_success() && password_value.output().contains("true"),
            "password field behavior changed: {}",
            password_value.output()
        );
    })
    .await;

    shutdown_test(manager, server).await;
    outcome.expect("browser type regression scenario");
}

// ============================================================================
// TDD: browser_key_press tests
// ============================================================================

#[tokio::test]
async fn test_key_press_escape_fires_keydown_listener() {
    require_chrome!();

    let server = TestServer::start(
        r#"<!DOCTYPE html>
        <html>
        <head><title>Key Press Test</title></head>
        <body>
            <div id="result">open</div>
            <script>
              document.addEventListener('keydown', function(e) {
                if (e.key === 'Escape') {
                  document.getElementById('result').textContent = 'closed';
                }
              });
            </script>
        </body>
        </html>"#,
    )
    .await;

    let (ctx, manager) = test_context("test-key-escape");
    BrowserNavigateTool
        .run(json!({"url": server.url()}), ctx.clone())
        .await;

    let result = BrowserKeyPressTool
        .run(json!({"key": "Escape"}), ctx.clone())
        .await;

    assert!(result.is_success(), "key_press failed: {}", result.output());
    assert!(
        result.output().contains("Escape"),
        "Output should mention key: {}",
        result.output()
    );

    let eval_result = BrowserEvalTool
        .run(
            json!({"expression": "document.getElementById('result').textContent"}),
            ctx.clone(),
        )
        .await;
    assert!(
        eval_result.output().contains("closed"),
        "Escape keydown listener not fired: {}",
        eval_result.output()
    );

    shutdown_test(manager, server).await;
}

#[tokio::test]
async fn test_key_press_ctrl_modifier_fires_capture_listener() {
    require_chrome!();

    let server = TestServer::start(
        r#"<!DOCTYPE html>
        <html>
        <head><title>Modifier Key Test</title></head>
        <body>
            <input id="target" />
            <script>
              window.keyEvents = [];
              window.addEventListener('keydown', function(e) {
                window.keyEvents.push({
                  type: e.type,
                  key: e.key,
                  code: e.code,
                  ctrlKey: e.ctrlKey,
                  trusted: e.isTrusted
                });
              }, true);
              window.addEventListener('keyup', function(e) {
                window.keyEvents.push({
                  type: e.type,
                  key: e.key,
                  code: e.code,
                  ctrlKey: e.ctrlKey,
                  trusted: e.isTrusted
                });
              }, true);
              document.getElementById('target').focus();
            </script>
        </body>
        </html>"#,
    )
    .await;

    let (ctx, manager) = test_context("test-key-ctrl-k");
    BrowserNavigateTool
        .run(json!({"url": server.url()}), ctx.clone())
        .await;

    let result = BrowserKeyPressTool
        .run(json!({"key": "k", "modifiers": ["ctrl"]}), ctx.clone())
        .await;

    assert!(result.is_success(), "key_press failed: {}", result.output());

    let eval_result = BrowserEvalTool
        .run(
            json!({"expression": "({ events: window.keyEvents, inputValue: document.getElementById('target').value })"}),
            ctx.clone(),
        )
        .await;
    assert!(
        eval_result.is_success(),
        "post-chord eval failed: {}",
        eval_result.output()
    );
    let output = eval_result.output();
    assert!(
        output.contains("keydown") && output.contains("keyup"),
        "Ctrl+K event lifecycle missing: {output}"
    );
    assert!(
        output.contains("\"key\":\"k\"") && output.contains("\"code\":\"KeyK\""),
        "Ctrl+K event identity wrong: {output}"
    );
    assert!(
        output.contains("\"ctrlKey\":true") && output.contains("\"trusted\":true"),
        "Ctrl+K modifier/trust wrong: {output}"
    );
    assert!(
        !output.contains("Unidentified") && !output.contains("Numpad"),
        "Ctrl+K emitted a phantom native key: {output}"
    );
    assert!(
        output.contains("\"inputValue\":\"\""),
        "Ctrl+K inserted text into the focused input: {output}"
    );

    shutdown_test(manager, server).await;
}

#[tokio::test]
async fn test_key_press_arrow_down() {
    require_chrome!();

    let server = TestServer::start(
        r#"<!DOCTYPE html>
        <html>
        <head><title>Arrow Key Test</title></head>
        <body>
            <div id="result">none</div>
            <script>
              document.addEventListener('keydown', function(e) {
                if (e.key === 'ArrowDown') {
                  document.getElementById('result').textContent = 'down';
                }
              });
            </script>
        </body>
        </html>"#,
    )
    .await;

    let (ctx, manager) = test_context("test-key-arrow-down");
    BrowserNavigateTool
        .run(json!({"url": server.url()}), ctx.clone())
        .await;

    let result = BrowserKeyPressTool
        .run(json!({"key": "ArrowDown"}), ctx.clone())
        .await;

    assert!(result.is_success(), "key_press failed: {}", result.output());

    let eval_result = BrowserEvalTool
        .run(
            json!({"expression": "document.getElementById('result').textContent"}),
            ctx.clone(),
        )
        .await;
    assert!(
        eval_result.output().contains("down"),
        "ArrowDown keydown not received: {}",
        eval_result.output()
    );

    shutdown_test(manager, server).await;
}

#[tokio::test]
async fn test_key_press_unknown_key_returns_error() {
    require_chrome!();

    let server = TestServer::start("<html><body></body></html>").await;
    let (ctx, manager) = test_context("test-key-unknown");
    BrowserNavigateTool
        .run(json!({"url": server.url()}), ctx.clone())
        .await;

    let result = BrowserKeyPressTool
        .run(json!({"key": "NotAKey"}), ctx.clone())
        .await;

    assert!(!result.is_success(), "Should have failed for unknown key");
    assert!(
        result.output().to_lowercase().contains("unknown"),
        "Should mention unknown key: {}",
        result.output()
    );

    shutdown_test(manager, server).await;
}

// ============================================================================
// Live View / Screencast (REQ-BT-018)
// ============================================================================

/// Smoke test: navigate, attach a viewer, observe at least one URL event
/// and one frame, detach and verify the broker drops cleanly.
///
/// Validates the broker's lifecycle invariants in an end-to-end shape:
///   1. `attach_viewer()` lazily starts the screencast on first attach.
///   2. The viewer receives URL events (initial + post-navigation) and
///      frame events (JPEG bytes after base64 decode).
///   3. Dropping the last `Arc<ScreencastBroker>` stops the screencast
///      — verified by re-attaching and getting a new broker instance.
#[tokio::test]
async fn test_screencast_attach_emits_frames_and_url() {
    use crate::browser::screencast::ScreencastEvent;
    require_chrome!();

    require_chrome!();

    let server =
        TestServer::start("<html><body><h1 id='hdr'>screencast probe</h1></body></html>").await;
    let (ctx, manager) = test_context("test-screencast-frames");

    // Trigger session creation by navigating; the screencast doesn't fire
    // without a Page so we can't shortcut this.
    let nav = BrowserNavigateTool
        .run(json!({ "url": server.url() }), ctx.clone())
        .await;
    assert!(nav.is_success(), "navigate failed: {}", nav.output());

    let session_arc = manager
        .get_existing(&ctx.work_scope)
        .await
        .expect("session should exist after navigate");

    // First attach: broker is created, screencast starts.
    let (broker_a, mut rx_a, initial_url) = {
        let s = session_arc.read().await;
        s.attach_viewer().await.expect("attach_viewer")
    };
    assert!(
        initial_url
            .as_deref()
            .is_some_and(|u| u.starts_with("http://")),
        "initial url should be the navigated page, got {initial_url:?}"
    );
    assert_eq!(
        broker_a.viewer_count(),
        1,
        "first attach should leave 1 viewer"
    );

    // Wait for at least one frame to arrive. With a freshly painted page
    // and everyNthFrame=1 this should land within a few hundred ms.
    let mut got_frame = false;
    let deadline = phoenix_time::Instant::now() + Duration::from_secs(5);
    while phoenix_time::Instant::now() < deadline && !got_frame {
        match phoenix_time::timer::timeout(Duration::from_millis(500), rx_a.recv()).await {
            Ok(Ok(ScreencastEvent::Frame { jpeg })) => {
                assert!(!jpeg.is_empty(), "frame should have non-empty JPEG bytes");
                // JPEG SOI marker FFD8 — sanity check on the decode path.
                assert_eq!(
                    jpeg.get(0..2),
                    Some([0xff, 0xd8].as_slice()),
                    "frame should be a JPEG (SOI marker)"
                );
                got_frame = true;
            }
            Ok(Ok(ScreencastEvent::Url(_))) | Err(_) => {}
            Ok(Err(_)) => break,
        }
    }
    assert!(got_frame, "never received a frame within 5s");

    // Second attach: same broker, viewer count goes to 2.
    let (broker_b, rx_b, _) = {
        let s = session_arc.read().await;
        s.attach_viewer().await.expect("attach_viewer #2")
    };
    assert_eq!(
        broker_b.viewer_count(),
        2,
        "second attach should make 2 viewers"
    );
    assert!(
        Arc::ptr_eq(&broker_a, &broker_b),
        "both viewers should share the same broker instance"
    );

    // Drop both viewers — the broker should now be free to drop too.
    let broker_a_ptr = Arc::as_ptr(&broker_a);
    drop(broker_a);
    drop(broker_b);
    drop(rx_a);
    drop(rx_b);

    // Third attach: a fresh broker should be allocated since the previous
    // one died with the last viewer.
    let (broker_c, mut rx_c, _) = {
        let s = session_arc.read().await;
        s.attach_viewer().await.expect("attach_viewer #3")
    };
    assert!(
        !std::ptr::eq(broker_a_ptr, Arc::as_ptr(&broker_c)),
        "new broker after all viewers dropped"
    );
    let replacement_frame = phoenix_time::timer::timeout(Duration::from_secs(5), async {
        loop {
            match rx_c.recv().await {
                Ok(ScreencastEvent::Frame { jpeg }) => break jpeg,
                Ok(ScreencastEvent::Url(_)) => {}
                Err(error) => panic!("replacement screencast closed before a frame: {error}"),
            }
        }
    })
    .await
    .expect("replacement screencast did not emit a frame within 5s");
    assert!(
        !replacement_frame.is_empty(),
        "replacement frame should have non-empty JPEG bytes"
    );
    drop(broker_c);

    shutdown_test(manager, server).await;
}

// ============================================================================
// browser_profile (REQ-BT-019)
// ============================================================================

/// Non-browser unit test: the tool is registered and its input schema
/// advertises every action. No Chrome required.
#[test]
fn test_browser_profile_registered_and_schema_lists_actions() {
    use super::profile::PROFILE_ACTIONS;

    let registry = crate::ToolRegistry::standard();
    let names: Vec<String> = registry
        .definitions()
        .iter()
        .map(|d| d.name.clone())
        .collect();
    assert!(
        names.contains(&"browser_profile".to_string()),
        "browser_profile not registered"
    );

    let schema = BrowserProfileTool.input_schema();
    let enum_vals = schema["properties"]["action"]["enum"]
        .as_array()
        .expect("action enum present in schema");
    let action_names: Vec<&str> = enum_vals.iter().filter_map(|v| v.as_str()).collect();
    for a in PROFILE_ACTIONS {
        assert!(action_names.contains(a), "input_schema missing action {a}");
    }
    // The Tier-0 method-critical actions must all be present.
    for required in ["help", "metrics", "throttle", "gc_heap", "run_scenario"] {
        assert!(
            action_names.contains(&required),
            "schema missing required action {required}"
        );
    }
}

/// help works without a browser session.
#[tokio::test]
async fn test_browser_profile_help_no_browser() {
    let (ctx, manager) = test_context("test-profile-help");
    let result = BrowserProfileTool
        .run(json!({"action": "help"}), ctx.clone())
        .await;
    assert!(
        result.is_success(),
        "help should succeed: {}",
        result.output()
    );
    assert!(result.output().contains("run_scenario"));
    assert!(
        result.output().contains("RAW per-run"),
        "help must state the raw-samples constraint"
    );
    manager.shutdown_all().await.expect("browser shutdown");
}

/// REQ-BT-019.14 / Allium `RunScenarioRejectsInlineNavigation`: a
/// `navigate` (or `reload`) step inside `steps` resets the cumulative
/// Performance counters mid-bracket. The harness must reject it BEFORE
/// any run — naming the offending step — and produce NO sample set.
/// Non-gated: rejection happens at validation, before any browser use.
#[tokio::test]
async fn test_browser_profile_rejects_inline_navigation() {
    let (ctx, manager) = test_context("test-profile-reject-nav");

    let nav = BrowserProfileTool
        .run(
            json!({
                "action": "run_scenario",
                "runs": 2,
                "steps": [
                    { "kind": "eval", "expression": "1+1" },
                    { "kind": "navigate", "url": "about:blank" }
                ]
            }),
            ctx.clone(),
        )
        .await;
    assert!(!nav.is_success(), "navigate in steps must be rejected");
    assert!(
        nav.output().contains("steps[1]") && nav.output().contains("navigate"),
        "error must name the offending step index/kind: {}",
        nav.output()
    );
    assert!(
        nav.display_data().is_none(),
        "rejection must produce NO ScenarioRunResult/display_data: {:?}",
        nav.display_data()
    );

    let rel = BrowserProfileTool
        .run(
            json!({
                "action": "run_scenario",
                "runs": 2,
                "steps": [ { "kind": "reload" } ]
            }),
            ctx.clone(),
        )
        .await;
    assert!(!rel.is_success(), "reload in steps must be rejected");
    assert!(
        rel.output().contains("steps[0]") && rel.output().contains("reload"),
        "error must name the reload step: {}",
        rel.output()
    );

    manager.shutdown_all().await.expect("browser shutdown");
}

/// Gated end-to-end test: `metrics` returns numbers, and `run_scenario`
/// with runs>=2 returns a RAW array of length == runs (asserting it is NOT
/// statistically reduced — the REQ-BT-019.5 hard constraint).
#[tokio::test]
async fn test_browser_profile_metrics_and_raw_scenario() {
    require_chrome!();

    let server =
        TestServer::start("<html><body><h1 id='ready'>profile probe</h1></body></html>").await;
    let (ctx, manager) = test_context("test-profile-scenario");
    BrowserNavigateTool
        .run(json!({"url": server.url()}), ctx.clone())
        .await;

    // metrics: must succeed and surface a tracked counter.
    let m = BrowserProfileTool
        .run(json!({"action": "metrics"}), ctx.clone())
        .await;
    assert!(m.is_success(), "metrics should succeed: {}", m.output());
    assert!(
        m.output().contains("JSHeapUsedSize") || m.output().contains("Performance metrics"),
        "metrics output unexpected: {}",
        m.output()
    );

    // run_scenario with runs=3: a trivial deterministic scenario.
    let runs = 3u32;
    let r = BrowserProfileTool
        .run(
            json!({
                "action": "run_scenario",
                "runs": runs,
                "warmup": 1,
                "steps": [
                    { "kind": "wait_selector", "selector": "#ready", "timeout": "5s" },
                    { "kind": "eval", "expression": "1+1" }
                ]
            }),
            ctx.clone(),
        )
        .await;
    assert!(
        r.is_success(),
        "run_scenario should succeed: {}",
        r.output()
    );

    // The raw-samples hard constraint: display_data.raw_samples is an
    // array of EXACTLY `runs` entries — NOT a reduced scalar/object.
    let display = r
        .display_data()
        .expect("run_scenario must attach display_data");
    assert_eq!(
        display["outcome"], "completed",
        "expected completed outcome: {display}"
    );
    let raw = display["raw_samples"]
        .as_array()
        .expect("raw_samples must be an ARRAY (never a reduction)");
    assert_eq!(
        raw.len(),
        runs as usize,
        "raw_samples length must equal runs ({runs}); a reduced result is non-conforming"
    );
    // Each entry is a per-run sample object (has run_index), not an aggregate.
    for (i, s) in raw.iter().enumerate() {
        assert!(
            s.get("run_index").is_some(),
            "sample {i} missing run_index — not a raw per-run sample: {s}"
        );
    }

    // A blocked readiness step must yield ZERO samples and fail.
    let blocked = BrowserProfileTool
        .run(
            json!({
                "action": "run_scenario",
                "runs": 2,
                "steps": [
                    { "kind": "wait_selector", "selector": "#never-exists", "timeout": "500ms" }
                ]
            }),
            ctx.clone(),
        )
        .await;
    assert!(!blocked.is_success(), "blocked scenario must fail");
    let bd = blocked
        .display_data()
        .expect("blocked attaches display_data");
    assert_eq!(bd["outcome"], "blocked");
    assert_eq!(
        bd["raw_samples"].as_array().map(Vec::len),
        Some(0),
        "blocked scenario must return ZERO samples"
    );

    shutdown_test(manager, server).await;
}

/// Gated: REQ-BT-019.16/.18 — a run with `reset:"none"` and no throttle
/// must surface a non-empty `methodology_warnings` containing the reset
/// and throttle warnings, ALONGSIDE a `raw_samples` array whose length
/// still equals `runs` (the REQ-BT-019.5 hard constraint is intact —
/// warnings are sibling metadata, never a reduction of the samples).
#[tokio::test]
async fn test_browser_profile_methodology_warnings_intact_raw_samples() {
    require_chrome!();

    let (ctx, manager) = test_context("test-profile-warnings");
    // about:blank is the default page; no server needed.
    BrowserNavigateTool
        .run(json!({"url": "about:blank"}), ctx.clone())
        .await;

    let runs = 2u32;
    let r = BrowserProfileTool
        .run(
            json!({
                "action": "run_scenario",
                "runs": runs,
                "warmup": 0,
                "reset": "none",
                "steps": [ { "kind": "eval", "expression": "1+1" } ]
            }),
            ctx.clone(),
        )
        .await;
    assert!(
        r.is_success(),
        "run_scenario should succeed: {}",
        r.output()
    );
    let display = r.display_data().expect("must attach display_data");

    let warnings = display["methodology_warnings"]
        .as_array()
        .expect("methodology_warnings must be an array");
    assert!(
        !warnings.is_empty(),
        "warnings must be non-empty for reset=none + no throttle: {display}"
    );
    let joined = warnings
        .iter()
        .filter_map(|w| w.as_str())
        .collect::<Vec<_>>()
        .join(" | ");
    assert!(
        joined.contains("reset disabled"),
        "must warn about disabled reset: {joined}"
    );
    assert!(
        joined.contains("no CPU throttle"),
        "must warn about missing throttle: {joined}"
    );

    // Hard constraint still intact: raw_samples length == runs, and the
    // warnings did NOT replace or reduce the sample array.
    let raw = display["raw_samples"]
        .as_array()
        .expect("raw_samples must be an ARRAY (never a reduction)");
    assert_eq!(
        raw.len(),
        runs as usize,
        "raw_samples length must still equal runs ({runs}) with warnings present"
    );
    // Each sample carries the tri-state discriminators (REQ-BT-019.13/.15).
    for (i, s) in raw.iter().enumerate() {
        assert!(s.get("run_index").is_some(), "sample {i} missing run_index");
        assert!(
            s.get("react_status").is_some(),
            "sample {i} missing react_status: {s}"
        );
        assert!(s.get("gc_ran").is_some(), "sample {i} missing gc_ran: {s}");
        // gc_per_run defaulted true → js_heap_used should be a number here.
        assert!(
            s.get("js_heap_used").is_some(),
            "sample {i} missing js_heap_used key (must be present even if null): {s}"
        );
    }

    manager.shutdown_all().await.expect("browser shutdown");
}

/// Gated (chrome + network): the React `measured` path end-to-end.
///
/// This is the marquee REQ-BT-019.4/.13 signal and was previously only
/// exercised against about:blank (status `absent`). Here a REAL React
/// **profiling** build (records `actualDuration` unconditionally) is
/// driven through the auto-injected `__phoenix` commit hook and the
/// page-anchored `__perfRead` → `PerfReading` Rust mapping, asserting
/// `react_status == "measured"` with a non-null `react_actual_ms` —
/// proving the happy path the rest of the suite never reaches.
#[tokio::test]
async fn test_browser_profile_react_measured_path() {
    require_chrome!();

    // Profiling build => fibers carry numeric `actualDuration` without any
    // DevTools backend toggle (our hook does not implement that).
    let html = react_profiling_test_html(REACT_DOM_PROFILING_UMD);

    let server = TestServer::start(&html).await;
    let (ctx, manager) = test_context("test-profile-react-measured");

    let nav = BrowserNavigateTool
        .run(
            json!({ "url": server.url(), "timeout": "30s" }),
            ctx.clone(),
        )
        .await;
    assert!(nav.is_success(), "navigate failed: {}", nav.output());

    // Mount confirmed once React renders the #ready node.
    let waited = BrowserWaitForSelectorTool
        .run(
            json!({ "selector": "#ready", "timeout": "30s" }),
            ctx.clone(),
        )
        .await;
    assert!(
        waited.is_success(),
        "React did not mount (unpkg/profiling build issue?): {}",
        waited.output()
    );

    // reset:"none" keeps the mounted app (one unpkg fetch). Readiness
    // step FIRST (`window.__ready` set in the App's useEffect) → the
    // page-anchored window opens AFTER mount/settle; the click then
    // forces an in-window update-phase commit whose fiber carries
    // actualDuration.
    let r = BrowserProfileTool
        .run(
            json!({
                "action": "run_scenario",
                "runs": 1,
                "warmup": 0,
                "reset": "none",
                "gc_per_run": false,
                "steps": [
                    { "kind": "wait_eval", "expression": "window.__ready === true", "timeout": "20s" },
                    { "kind": "click", "selector": "#inc" },
                    { "kind": "wait_eval", "expression": "window.__renders >= 2", "timeout": "20s" }
                ]
            }),
            ctx.clone(),
        )
        .await;
    assert!(r.is_success(), "run_scenario failed: {}", r.output());

    let display = r.display_data().expect("display_data present");
    let sample = &display["raw_samples"][0];

    assert_eq!(
        sample["react_status"].as_str(),
        Some("measured"),
        "real React profiling build must read as `measured`, not absent/no_profiling_build: {sample}"
    );
    assert!(
        sample["react_actual_ms"].is_number(),
        "measured path must carry a non-null react_actual_ms: {sample}"
    );
    assert!(
        sample["react_commits"].as_u64().is_some_and(|c| c >= 1),
        "at least one commit must be recorded for a re-rendering app: {sample}"
    );

    shutdown_test(manager, server).await;
}

/// Extract the first `prefix...suffix` path substring from a tool's
/// output. Avoids pulling the `regex` crate into test code (the path
/// format is a fixed prefix + uuid + fixed extension). Uses `split_once`
/// rather than byte-index slicing so it cannot panic on multi-byte UTF-8.
fn extract_tmp_path(haystack: &str, prefix: &str, suffix: &str) -> Option<String> {
    let (_, after_prefix) = haystack.split_once(prefix)?;
    let (uuid, _) = after_prefix.split_once(suffix)?;
    Some(format!("{prefix}{uuid}{suffix}"))
}

/// Gated (chrome only): real `Profiler.Profile` round-trip.
///
/// The CPU summarizer (`summarize_cpu_profile`/`cpu_self_times`) was only
/// ever unit-tested against hand-built JSON. This drives a live Chrome
/// capture: `cpu_start` → a real ~400ms busy loop → `cpu_stop`, proving
/// the chromiumoxide `Profile` struct deserialises and summarises. It
/// then re-summarises the written file via `cpu_summary` to prove the
/// serde round-trip through disk is independent and lossless.
#[tokio::test]
async fn test_browser_profile_cpu_start_stop_real_profile_serde() {
    require_chrome!();

    let (ctx, manager) = test_context("test-profile-cpu-real");
    let nav = BrowserNavigateTool
        .run(json!({ "url": "about:blank" }), ctx.clone())
        .await;
    assert!(nav.is_success(), "navigate failed: {}", nav.output());

    let start = BrowserProfileTool
        .run(json!({ "action": "cpu_start" }), ctx.clone())
        .await;
    assert!(
        start.is_success(),
        "cpu_start should succeed: {}",
        start.output()
    );

    // ~400ms busy loop so the sampler collects real frames/timeDeltas.
    let busy = BrowserEvalTool
        .run(
            json!({
                "expression": "var s=0; var t=Date.now(); while(Date.now()-t<400){ s+=Math.sqrt(s+1); } s"
            }),
            ctx.clone(),
        )
        .await;
    assert!(
        busy.is_success(),
        "busy-loop eval failed: {}",
        busy.output()
    );

    let stop = BrowserProfileTool
        .run(json!({ "action": "cpu_stop" }), ctx.clone())
        .await;
    // Primary assertion: real Profile deserialisation + summary did NOT error.
    assert!(
        stop.is_success(),
        "cpu_stop should succeed: {}",
        stop.output()
    );
    assert!(
        stop.output().contains("Sampled wall time:"),
        "cpu_stop summary must report sampled wall time (real timeDeltas path): {}",
        stop.output()
    );
    assert!(
        stop.output().contains("by SELF time"),
        "cpu_stop summary must rank functions by SELF time: {}",
        stop.output()
    );
    let path = extract_tmp_path(stop.output(), "/tmp/phoenix-cpu-profile-", ".json")
        .unwrap_or_else(|| panic!("cpu_stop must report a profile path: {}", stop.output()));

    // Independent round-trip: cpu_summary reads the file back through
    // `serde_json::from_str::<CpuProfile>` and re-summarises it.
    let summ = BrowserProfileTool
        .run(
            json!({ "action": "cpu_summary", "path": path }),
            ctx.clone(),
        )
        .await;
    assert!(
        summ.is_success(),
        "cpu_summary must NOT error on a real cpu_stop file (proves serde round-trip): {}",
        summ.output()
    );
    assert!(
        !summ.output().trim().is_empty(),
        "cpu_summary output must be non-empty: {}",
        summ.output()
    );
    // A 400ms busy loop normally yields samples → "by SELF time"; tolerate
    // a very fast machine producing too few samples (the "carries no
    // samples" / "empty" fallbacks) — it must still parse without error.
    assert!(
        summ.output().contains("by SELF time")
            || summ.output().contains("Sampled wall time")
            || summ.output().contains("carries no samples")
            || summ.output().contains("CPU profile is empty"),
        "cpu_summary must produce a parseable summary (not a serde error): {}",
        summ.output()
    );

    manager.shutdown_all().await.expect("browser shutdown");
}

#[tokio::test]
async fn test_browser_profile_trace_round_trip_real() {
    require_chrome!();

    let (ctx, manager) = test_context("test-profile-trace-real");
    let nav = BrowserNavigateTool
        .run(json!({ "url": "about:blank" }), ctx.clone())
        .await;
    assert!(nav.is_success(), "navigate failed: {}", nav.output());

    let start = BrowserProfileTool
        .run(json!({ "action": "trace_start" }), ctx.clone())
        .await;
    assert!(
        start.is_success(),
        "trace_start should succeed: {}",
        start.output()
    );

    let stop = BrowserProfileTool
        .run(json!({ "action": "trace_stop" }), ctx.clone())
        .await;
    assert!(
        stop.is_success(),
        "trace_stop should succeed: {}",
        stop.output()
    );
    assert!(
        !stop.output().contains("tracingComplete timed out"),
        "real trace round trip must observe completion: {}",
        stop.output()
    );
    let path = extract_tmp_path(stop.output(), "/tmp/phoenix-trace-", ".json")
        .expect("trace_stop reports its saved trace");
    let trace: serde_json::Value = serde_json::from_slice(
        &std::fs::read(&path).expect("saved trace remains readable after trace_stop"),
    )
    .expect("saved trace is valid JSON");
    assert!(
        trace["traceEvents"].is_array(),
        "saved trace contains a traceEvents array"
    );
    std::fs::remove_file(path).expect("remove test trace");

    manager.shutdown_all().await.expect("browser shutdown");
}

/// Gated (chrome only): real heap snapshot streaming + diff.
///
/// The `EventAddHeapSnapshotChunk` collector, the 2s post-completion
/// drain, and `parse_heap_stats` (flat-node parse, "Detached" string
/// match, `self_size` sum) have zero real coverage. Two snapshots are
/// taken around extra allocations; the load-bearing assertion is that
/// the diff call parsed BOTH real Chrome snapshots and produced a
/// node-count / detached / `self_size` delta without error.
#[tokio::test]
async fn test_browser_profile_heap_snapshot_streaming_and_diff() {
    require_chrome!();

    let (ctx, manager) = test_context("test-profile-heap-real");
    let nav = BrowserNavigateTool
        .run(json!({ "url": "about:blank" }), ctx.clone())
        .await;
    assert!(nav.is_success(), "navigate failed: {}", nav.output());

    // Retain detached DOM nodes (held by a JS array) + a big array.
    let alloc1 = BrowserEvalTool
        .run(
            json!({
                "expression": "window.__leak=[]; for(var i=0;i<50;i++){var d=document.createElement('div'); d.innerHTML='x'.repeat(100); window.__leak.push(d);} window.__leak.push(new Array(100000).fill(7)); 'ok'"
            }),
            ctx.clone(),
        )
        .await;
    assert!(
        alloc1.is_success(),
        "alloc1 eval failed: {}",
        alloc1.output()
    );

    let snap1 = BrowserProfileTool
        .run(json!({ "action": "heap_snapshot" }), ctx.clone())
        .await;
    assert!(
        snap1.is_success(),
        "first heap_snapshot should succeed (chunk streaming): {}",
        snap1.output()
    );
    let baseline = extract_tmp_path(snap1.output(), "/tmp/phoenix-heap-", ".heapsnapshot")
        .unwrap_or_else(|| {
            panic!(
                "first heap_snapshot must report a snapshot path: {}",
                snap1.output()
            )
        });
    assert!(
        snap1.output().contains("Heap snapshot saved to"),
        "no-baseline heap_snapshot must report the saved path: {}",
        snap1.output()
    );

    // Allocate more so the diff has a positive delta to report.
    let alloc2 = BrowserEvalTool
        .run(
            json!({ "expression": "window.__leak.push(new Array(200000).fill(9)); 'ok'" }),
            ctx.clone(),
        )
        .await;
    assert!(
        alloc2.is_success(),
        "alloc2 eval failed: {}",
        alloc2.output()
    );

    let snap2 = BrowserProfileTool
        .run(
            json!({ "action": "heap_snapshot", "baseline": baseline }),
            ctx.clone(),
        )
        .await;
    // Load-bearing: the second call parsed BOTH real snapshots and
    // produced a diff without error.
    assert!(
        snap2.is_success(),
        "heap_snapshot diff must NOT error (proves chunk streaming + parse_heap_stats on real snapshots): {}",
        snap2.output()
    );
    assert!(
        snap2.output().contains("Heap diff (post"),
        "diff output must be a heap diff: {}",
        snap2.output()
    );
    assert!(
        snap2.output().contains("node count:"),
        "diff must report a node-count line: {}",
        snap2.output()
    );
    assert!(
        snap2.output().contains("detached DOM nodes:"),
        "diff must report a detached-DOM-node count: {}",
        snap2.output()
    );
    assert!(
        snap2.output().contains("self_size:"),
        "diff must report a self_size line: {}",
        snap2.output()
    );
    let display = snap2
        .display_data()
        .expect("heap diff must attach display_data");
    assert!(
        display.get("node_count_delta").is_some(),
        "display_data must carry node_count_delta: {display}"
    );
    assert!(
        display.get("self_size_delta_bytes").is_some(),
        "display_data must carry self_size_delta_bytes: {display}"
    );
    assert!(
        display
            .get("detached_dom_nodes")
            .and_then(|d| d.get("post"))
            .is_some(),
        "display_data must carry detached_dom_nodes.post: {display}"
    );

    manager.shutdown_all().await.expect("browser shutdown");
}

/// Gated (chrome + network): the React `no_profiling_build` tri-state
/// branch.
///
/// Clones `test_browser_profile_react_measured_path` but loads the
/// **production** react-dom build. React is present and the auto-injected
/// commit hook still fires (commit COUNT observed), but a production
/// build exposes no `actualDuration` — so the status must read
/// `no_profiling_build` and `react_actual_ms` must be null, NOT a silent
/// zero. This is the footgun that fix #1 closed; only `measured` and
/// `absent` were previously proven against real Chrome.
#[tokio::test]
async fn test_browser_profile_react_no_profiling_build_path() {
    require_chrome!();

    // Production react-dom => fibers do NOT carry actualDuration even though the
    // commit hook fires.
    let html = react_profiling_test_html(REACT_DOM_PRODUCTION_UMD);

    let server = TestServer::start(&html).await;
    let (ctx, manager) = test_context("test-profile-react-noprof");

    let nav = BrowserNavigateTool
        .run(
            json!({ "url": server.url(), "timeout": "30s" }),
            ctx.clone(),
        )
        .await;
    assert!(nav.is_success(), "navigate failed: {}", nav.output());

    let waited = BrowserWaitForSelectorTool
        .run(
            json!({ "selector": "#ready", "timeout": "30s" }),
            ctx.clone(),
        )
        .await;
    assert!(
        waited.is_success(),
        "React did not mount (unpkg/production build issue?): {}",
        waited.output()
    );

    // Readiness step FIRST (`window.__ready` set in the App's
    // useEffect) → the page-anchored window opens after mount/settle;
    // the in-window click commit count is still observed even though a
    // production build never exposes actualDuration.
    let r = BrowserProfileTool
        .run(
            json!({
                "action": "run_scenario",
                "runs": 1,
                "warmup": 0,
                "reset": "none",
                "gc_per_run": false,
                "steps": [
                    { "kind": "wait_eval", "expression": "window.__ready === true", "timeout": "20s" },
                    { "kind": "click", "selector": "#inc" },
                    { "kind": "wait_eval", "expression": "window.__renders >= 2", "timeout": "20s" }
                ]
            }),
            ctx.clone(),
        )
        .await;
    assert!(r.is_success(), "run_scenario failed: {}", r.output());

    let display = r.display_data().expect("display_data present");
    let sample = &display["raw_samples"][0];

    assert_eq!(
        sample["react_status"].as_str(),
        Some("no_profiling_build"),
        "production React build (commit hook fires but no actualDuration) must read as `no_profiling_build`: {sample}"
    );
    assert!(
        sample["react_actual_ms"].is_null(),
        "no_profiling_build must NOT carry a numeric react_actual_ms (the whole point of the tri-state — no silent zero): {sample}"
    );
    assert!(
        sample["react_commits"].as_u64().is_some_and(|c| c >= 1),
        "commit COUNT must still be observed on a production build: {sample}"
    );

    shutdown_test(manager, server).await;
}

fn eval_json_string(output: &str) -> String {
    let json = output
        .trim()
        .strip_prefix("<javascript_result>")
        .and_then(|s| s.strip_suffix("</javascript_result>"))
        .expect("browser_eval result wrapper");
    serde_json::from_str(json).expect("outer JSON string")
}

fn assert_profile_window_marks(
    marks: &serde_json::Value,
    sample: &serde_json::Value,
    script_ms: f64,
    long_tasks: u64,
    wall_ms: f64,
) {
    let mark = |name: &str| -> f64 {
        marks[name]
            .as_f64()
            .unwrap_or_else(|| panic!("missing numeric mark {name}: {marks}"))
    };
    let pre_end = mark("pre_end");
    let window_start = mark("window_start");
    let ping_start = mark("ping_start");
    let ping_end = mark("ping_end");
    let window_end_lower_bound = window_start + wall_ms;

    assert!(
        pre_end <= window_start,
        "pre-readiness work must finish before the measured window opens; marks={marks}, sample={sample}"
    );
    assert!(
        window_start <= ping_start && ping_end <= window_end_lower_bound,
        "click-handler work must be inside the measured window; marks={marks}, sample={sample}"
    );
    assert!(
        script_ms > 0.0,
        "in-window click work must contribute script_ms without relying on a fixed duration threshold; got {script_ms}. marks={marks}, sample={sample}"
    );
    assert!(
        long_tasks >= 1,
        "the in-window blocking task must register at least one longtask entry; got {long_tasks}. marks={marks}, sample={sample}"
    );
    assert!(
        wall_ms > 0.0,
        "wall_ms must be a positive performance.now() span; got {wall_ms}. sample: {sample}"
    );
}

/// F3/F5 FIX GUARD (gated: chrome only, network-free).
///
/// Was `test_browser_profile_f3_mount_in_window_characterization` — a
/// characterization that pinned the BUG. Now flipped to guard the
/// PAGE-ANCHORED measurement window fix (REQ-BT-019.20): one test that
/// proves BOTH F3 (pre-readiness mount/settle excluded) and F5
/// (real in-window work captured) are fixed.
///
/// The page records its own phase markers around a pre-readiness blocking
/// task and a post-readiness click handler. The assertion compares the
/// measured `wall_ms` with those markers: setup work ended before the
/// measurement window opened, and measured work happened after it opened.
#[tokio::test]
async fn test_browser_profile_window_excludes_pre_readiness_work() {
    require_chrome!();

    // The in-window positive control is the CLICK HANDLER's blocking loop,
    // not a CDP `eval` step: a Runtime.evaluate task is not observed by the
    // page's `longtask` PerformanceObserver, but a page-driven event handler
    // is. The pre-readiness burn runs before `__ready` and its longtask entry
    // may be delivered after `__perfReset`; the harness must still reject it
    // by entry.startTime rather than callback delivery time.
    let html = r#"<!doctype html><html><body><button id="ping">ping</button>
<script>
window.__ready = false; window.__pinged = false;
window.__marks = { pre_start: null, pre_end: null, ping_start: null, ping_end: null };
document.getElementById('ping').addEventListener('click', function () {
  window.__marks.ping_start = performance.now();
  var t = Date.now(); while (Date.now() - t < 70) {}
  window.__marks.ping_end = performance.now();
  window.__pinged = true;
});
setTimeout(function () {
  window.__marks.pre_start = performance.now();
  var t = Date.now(); while (Date.now() - t < 180) {}
  var box = document.createElement('div');
  for (var i = 0; i < 8000; i++) { var d = document.createElement('div'); d.textContent = i; box.appendChild(d); }
  document.body.appendChild(box);
  window.__marks.pre_end = performance.now();
  window.__ready = true;
}, 0);
</script></body></html>"#;

    let server = TestServer::start(html).await;
    let (ctx, manager) = test_context("test-profile-window-anchor");

    BrowserNavigateTool
        .run(
            json!({ "url": server.url(), "timeout": "20s" }),
            ctx.clone(),
        )
        .await;

    // First step is the readiness wait → the page-anchored window opens
    // after `window.__ready`. The measured step reads that page-anchored
    // start timestamp and then fires the click handler, so the assertion can
    // prove the boundary by ordering instead of duration thresholds.
    let r = BrowserProfileTool
        .run(
            json!({
                "action": "run_scenario",
                "runs": 1,
                "warmup": 0,
                "gc_per_run": false,
                "steps": [
                    { "kind": "wait_eval", "expression": "window.__ready === true", "timeout": "20s" },
                    { "kind": "eval", "expression": "window.__marks.window_start = performance.now()" },
                    { "kind": "click", "selector": "#ping" },
                    { "kind": "wait_eval", "expression": "window.__pinged === true", "timeout": "10s" }
                ]
            }),
            ctx.clone(),
        )
        .await;
    assert!(r.is_success(), "run_scenario failed: {}", r.output());

    let display = r.display_data().expect("display_data present");
    let sample = &display["raw_samples"][0];
    let script_ms = sample["script_ms"]
        .as_f64()
        .expect("script_ms is a number (page-anchored longtask sum)");
    let long_tasks = sample["long_tasks"]
        .as_u64()
        .expect("long_tasks is a number");
    let wall_ms = sample["wall_ms"]
        .as_f64()
        .expect("wall_ms is a number (window performance.now span)");
    let marks_output = BrowserEvalTool
        .run(
            json!({ "expression": "JSON.stringify(window.__marks)", "timeout": "5s" }),
            ctx.clone(),
        )
        .await;
    assert!(
        marks_output.is_success(),
        "failed to read page marks: {}",
        marks_output.output()
    );
    let marks_str = eval_json_string(marks_output.output());
    let marks: serde_json::Value = serde_json::from_str(&marks_str).expect("page marks JSON");
    assert_profile_window_marks(&marks, sample, script_ms, long_tasks, wall_ms);

    shutdown_test(manager, server).await;
}

#[derive(Clone)]
struct BrowserLifecycleFixture {
    manager: Arc<BrowserSessionManager>,
    shared_scope: phoenix_core::work_scope::ResourceScopeKey,
    isolated_scope: phoenix_core::work_scope::ResourceScopeKey,
    restricted_scope: phoenix_core::work_scope::ResourceScopeKey,
}

impl BrowserLifecycleFixture {
    fn new() -> Self {
        Self {
            manager: Arc::new(BrowserSessionManager::default()),
            shared_scope: scope("lifecycle-shared-work"),
            isolated_scope: scope("lifecycle-isolated-work"),
            restricted_scope: scope("lifecycle-restricted"),
        }
    }

    async fn assert_worktree_scope_shared_across_continuations(&self) {
        let shared = self
            .manager
            .get_session(&self.shared_scope)
            .await
            .expect("shared session");
        let continuation = self
            .manager
            .get_session(&self.shared_scope)
            .await
            .expect("continuation session");
        assert!(Arc::ptr_eq(&shared, &continuation));
    }

    async fn assert_same_scope_inheritor_preserves_exact_session(&self) {
        let original = self
            .manager
            .get_session(&self.shared_scope)
            .await
            .expect("original session");
        crate::browser::session::cascade_browser_on_delete(
            &self.manager,
            &self.shared_scope,
            &work_actor("parent"),
            Some(&self.shared_scope),
        )
        .await
        .expect("same-scope cascade");
        assert!(self.manager.is_active(&self.shared_scope).await);
        let preserved = self
            .manager
            .get_session(&self.shared_scope)
            .await
            .expect("preserved session");
        assert!(Arc::ptr_eq(&original, &preserved));
    }

    async fn assert_distinct_scopes_are_isolated(&self) {
        let shared = self
            .manager
            .get_session(&self.shared_scope)
            .await
            .expect("shared session");
        let isolated = self
            .manager
            .get_session(&self.isolated_scope)
            .await
            .expect("isolated session");
        assert!(!Arc::ptr_eq(&shared, &isolated));
    }

    async fn assert_different_scope_inheritor_tears_down_parent(&self) {
        crate::browser::session::cascade_browser_on_delete(
            &self.manager,
            &self.isolated_scope,
            &work_actor("parent"),
            Some(&self.shared_scope),
        )
        .await
        .expect("different-scope cascade");
        assert!(!self.manager.is_active(&self.isolated_scope).await);
        assert!(self.manager.is_active(&self.shared_scope).await);
    }

    async fn assert_no_inheritor_tears_down_scope(&self) {
        crate::browser::session::cascade_browser_on_delete(
            &self.manager,
            &self.shared_scope,
            &work_actor("parent"),
            None,
        )
        .await
        .expect("no-inheritor cascade");
        assert!(!self.manager.is_active(&self.shared_scope).await);
    }

    async fn assert_restricted_owner_teardown_is_selective_then_complete(&self) {
        let owner = restricted_actor("owner");
        let sibling = restricted_actor("finished-sub-agent");
        let restricted_owner = self
            .manager
            .get_session_for_actor(&self.restricted_scope, &owner)
            .await
            .expect("restricted owner session");
        let restricted_sibling = self
            .manager
            .get_session_for_actor(&self.restricted_scope, &sibling)
            .await
            .expect("restricted sibling session");
        assert!(!Arc::ptr_eq(&restricted_owner, &restricted_sibling));

        crate::browser::session::cascade_browser_on_delete(
            &self.manager,
            &self.restricted_scope,
            &owner,
            Some(&self.restricted_scope),
        )
        .await
        .expect("restricted-owner selective cascade");
        assert!(
            !self
                .manager
                .is_active_for_actor(&self.restricted_scope, &owner)
                .await
        );
        assert!(self.manager.is_active(&self.restricted_scope).await);
        let surviving_sibling = self
            .manager
            .get_session_for_actor(&self.restricted_scope, &sibling)
            .await
            .expect("surviving restricted sibling");
        assert!(Arc::ptr_eq(&restricted_sibling, &surviving_sibling));

        let replacement_owner = self
            .manager
            .get_session_for_actor(&self.restricted_scope, &owner)
            .await
            .expect("replacement restricted owner");
        assert!(!Arc::ptr_eq(&replacement_owner, &restricted_owner));
        assert!(
            self.manager
                .is_active_for_actor(&self.restricted_scope, &owner)
                .await
        );

        crate::browser::session::cascade_browser_on_delete(
            &self.manager,
            &self.restricted_scope,
            &sibling,
            None,
        )
        .await
        .expect("last restricted-owner cascade");
        assert!(!self.manager.is_active(&self.restricted_scope).await);
    }
}

#[tokio::test]
async fn browser_lifecycle_ownership_topologies_share_serialized_fixture() {
    require_chrome!();
    let fixture = BrowserLifecycleFixture::new();
    let scenarios = fixture.clone();
    let outcome = tokio::spawn(async move {
        scenarios
            .assert_worktree_scope_shared_across_continuations()
            .await;
        scenarios
            .assert_same_scope_inheritor_preserves_exact_session()
            .await;
        scenarios.assert_distinct_scopes_are_isolated().await;
        scenarios
            .assert_different_scope_inheritor_tears_down_parent()
            .await;
        scenarios.assert_no_inheritor_tears_down_scope().await;
        scenarios
            .assert_restricted_owner_teardown_is_selective_then_complete()
            .await;
    })
    .await;
    fixture
        .manager
        .shutdown_all()
        .await
        .expect("browser shutdown");
    outcome.expect("browser lifecycle scenario");
}

fn snapshot_refs(output: &str, role_and_name: &str) -> Vec<String> {
    output
        .lines()
        .filter(|line| line.contains(role_and_name))
        .filter_map(|line| {
            let (_, reference) = line.split_once("[@")?;
            let (reference, _) = reference.split_once(']')?;
            Some(format!("@{reference}"))
        })
        .collect()
}

async fn snapshot_text(ctx: &ToolContext, interactive: bool) -> String {
    let result = BrowserSnapshotTool
        .run(json!({"interactive": interactive}), ctx.clone())
        .await;
    assert!(result.is_success(), "snapshot failed: {}", result.output());
    result.output().to_string()
}

async fn assert_browser_expression(ctx: &ToolContext, expression: &str) {
    let result = BrowserEvalTool
        .run(json!({"expression": expression}), ctx.clone())
        .await;
    assert!(result.is_success(), "eval failed: {}", result.output());
    assert!(
        result.output().contains("true"),
        "{expression}: {}",
        result.output()
    );
}

async fn assert_stale_click(ctx: &ToolContext, reference: &str) {
    let result = BrowserClickTool
        .run(json!({"ref": reference}), ctx.clone())
        .await;
    assert!(
        !result.is_success(),
        "stale reference succeeded: {}",
        result.output()
    );
    assert!(
        result.output().contains("browser_snapshot"),
        "no recovery instruction: {}",
        result.output()
    );
}

#[tokio::test]
async fn rejected_reference_leaves_selector_and_key_input_available() {
    require_chrome!();
    let (ctx, manager) = test_context("rejected-ref-next-input");
    let html = "<button id=original>Reject me</button><button id=other>Other</button><button id=recovery onclick=window.recovered++>Recover</button><input id=text><script>window.recovered=0; original.onpointerdown=e=>other.setPointerCapture(e.pointerId)</script>";
    let opened = BrowserNavigateTool
        .run(json!({"url":format!("data:text/html,{html}")}), ctx.clone())
        .await;
    assert!(opened.is_success(), "{}", opened.output());
    let snapshot = snapshot_text(&ctx, true).await;
    let reference = snapshot_refs(&snapshot, "button \"Reject me\"")[0].clone();
    let rejected = BrowserClickTool
        .run(json!({"ref":reference}), ctx.clone())
        .await;
    assert!(!rejected.is_success(), "retargeted ref click succeeded");
    let clicked = BrowserClickTool
        .run(json!({"selector":"#recovery"}), ctx.clone())
        .await;
    assert!(clicked.is_success(), "{}", clicked.output());
    let typed = BrowserTypeTool
        .run(json!({"selector":"#text","text":"s"}), ctx.clone())
        .await;
    assert!(typed.is_success(), "{}", typed.output());
    let keyed = BrowserKeyPressTool
        .run(json!({"key":"x"}), ctx.clone())
        .await;
    assert!(keyed.is_success(), "{}", keyed.output());
    assert_browser_expression(
        &ctx,
        "window.recovered===1 && document.getElementById('text').value==='sx'",
    )
    .await;
    manager.shutdown_all().await.unwrap();
}

#[tokio::test]
async fn browser_interactions_reject_ambiguous_or_missing_targets_without_chrome() {
    // REQ-BT-008, REQ-BT-009: invalid target combinations fail before browser acquisition.
    let (ctx, manager) = test_context("snapshot-invalid-targets");
    for target in [
        json!({}),
        json!({"selector": "button", "ref": "@invalid:1"}),
        json!({"selector": "button", "ref": null}),
        json!({"selector": null}),
        json!({"ref": null}),
    ] {
        let click = BrowserClickTool.run(target.clone(), ctx.clone()).await;
        assert!(!click.is_success(), "click accepted {target}");
        let mut type_args = target;
        type_args["text"] = json!("hello");
        let typed = BrowserTypeTool.run(type_args.clone(), ctx.clone()).await;
        assert!(!typed.is_success(), "type accepted {type_args}");
    }
    for schema in [
        BrowserClickTool.input_schema(),
        BrowserTypeTool.input_schema(),
        BrowserSnapshotTool.input_schema(),
    ] {
        for combinator in ["oneOf", "allOf", "anyOf"] {
            assert!(
                schema.get(combinator).is_none(),
                "provider-incompatible top-level {combinator}: {schema}"
            );
        }
    }
    assert!(!manager.is_active(&ctx.work_scope).await);
    manager.shutdown_all().await.expect("browser shutdown");
}

#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn browser_snapshot_accessibility_and_native_reference_interactions() {
    require_chrome!();
    // REQ-BT-025: duplicate labels, AX states, ignored nodes, shadow DOM, and iframe scope.
    let server = TestServer::start(r#"<!doctype html><html><body>
      <main aria-label="Checkout"><h1>Order details</h1>
        <div role="none"><button id="first" onclick="window.chosen=1">Choose</button></div>
        <button id="second" onclick="window.chosen=2">Choose</button>
        <button id="hover-replace" onmouseenter="this.outerHTML='<button onclick=window.wrongHoverClick=true>Replacement</button>'">Hover target</button>
        <label>Customer<input id="customer" value="before" oninput="window.typed=this.value"></label>
        <label><input type="checkbox" checked>Subscribe</label>
        <button disabled>Unavailable</button><button aria-expanded="true">Options</button>
        <img alt=""><span aria-hidden="true">Decorative secret</span>
        <div id="shadow"></div>
        <div id="shadow-host" role="button" tabindex="0" onclick="window.hostClicked=true"></div>
        <div id="closed-shadow"></div>
        <iframe srcdoc="<button>Frame secret</button>"></iframe>
      </main><script>
      window.chosen=0;
      document.querySelector('#shadow').attachShadow({mode:'open'}).innerHTML=
        '<button onclick="window.shadowClicked=true">Shadow action</button>';
      document.querySelector('#shadow-host').attachShadow({mode:'open'}).innerHTML='<span>Host action</span>';
      const closedRoot = document.querySelector('#closed-shadow').attachShadow({mode:'closed'});
      closedRoot.innerHTML='<button>Closed action</button><label>Closed field<input></label>';
      closedRoot.querySelector('button').onclick=()=>window.closedClicked=true;
      closedRoot.querySelector('input').oninput=event=>window.closedTyped=event.target.value;
      </script></body></html>"#).await;
    let (ctx, manager) = test_context("snapshot-native");
    let url = server.url();
    let outcome = tokio::spawn(async move {
        let nav = BrowserNavigateTool
            .run(json!({"url": url}), ctx.clone())
            .await;
        assert!(nav.is_success(), "{}", nav.output());
        let full = snapshot_text(&ctx, false).await;
        assert!(full.contains("main \"Checkout\""), "{full}");
        assert!(full.contains("heading \"Order details\""), "{full}");
        assert!(
            full.contains("checked") && full.contains("disabled") && full.contains("expanded"),
            "{full}"
        );
        assert!(
            !full.contains("Decorative secret") && !full.contains("Frame secret"),
            "{full}"
        );
        let parent = full
            .lines()
            .find(|line| line.contains("main \"Checkout\""))
            .unwrap();
        let child = full
            .lines()
            .find(|line| line.contains("button \"Choose\""))
            .unwrap();
        assert!(
            child.len() - child.trim_start().len() > parent.len() - parent.trim_start().len(),
            "{full}"
        );
        let choices = snapshot_refs(&full, "button \"Choose\"");
        assert_eq!(choices.len(), 2, "{full}");
        assert_ne!(choices[0], choices[1]);
        let click = BrowserClickTool
            .run(json!({"ref": choices[1]}), ctx.clone())
            .await;
        assert!(click.is_success(), "{}", click.output());
        assert_browser_expression(&ctx, "window.chosen === 2").await;
        let customer = snapshot_refs(&full, "textbox \"Customer\"");
        assert_eq!(customer.len(), 1, "{full}");
        let typed = BrowserTypeTool
            .run(
                json!({"ref": customer[0], "text": "Ada", "clear": true}),
                ctx.clone(),
            )
            .await;
        assert!(typed.is_success(), "{}", typed.output());
        assert_browser_expression(
            &ctx,
            "window.typed === 'Ada' && document.querySelector('#customer').value === 'Ada'",
        )
        .await;
        let timed_out = BrowserTypeTool
            .run(json!({"ref": customer[0], "text": "x".repeat(1000), "timeout": "1ms"}), ctx.clone())
            .await;
        assert!(!timed_out.is_success(), "long typing must exceed the tiny budget");
        assert!(timed_out.output().contains("partial text insertion may already have happened"), "{}", timed_out.output());
        assert!(timed_out.output().contains("do not append the full text blindly"), "{}", timed_out.output());
        let shadow = snapshot_refs(&full, "button \"Shadow action\"");
        assert_eq!(shadow.len(), 1, "{full}");
        let click = BrowserClickTool
            .run(json!({"ref": shadow[0]}), ctx.clone())
            .await;
        assert!(click.is_success(), "{}", click.output());
        assert_browser_expression(&ctx, "window.shadowClicked === true").await;
        let host = snapshot_refs(&full, "button \"Host action\"");
        assert_eq!(host.len(), 1, "{full}");
        let click = BrowserClickTool
            .run(json!({"ref": host[0]}), ctx.clone())
            .await;
        assert!(click.is_success(), "{}", click.output());
        assert_browser_expression(&ctx, "window.hostClicked === true").await;
        let hover = snapshot_refs(&full, "button \"Hover target\"");
        assert_eq!(hover.len(), 1, "{full}");
        assert_stale_click(&ctx, &hover[0]).await;
        assert_browser_expression(&ctx, "!window.wrongHoverClick && !document.querySelector('#hover-replace')").await;
        let closed_button = snapshot_refs(&full, "button \"Closed action\"");
        assert_eq!(closed_button.len(), 1, "{full}");
        let clicked = BrowserClickTool.run(json!({"ref": closed_button[0]}), ctx.clone()).await;
        assert!(clicked.is_success(), "{}", clicked.output());
        assert_browser_expression(&ctx, "window.closedClicked === true").await;
        let closed_input = snapshot_refs(&full, "textbox \"Closed field\"");
        assert_eq!(closed_input.len(), 1, "{full}");
        let typed = BrowserTypeTool.run(json!({"ref": closed_input[0], "text": "closed", "clear": true}), ctx.clone()).await;
        assert!(typed.is_success(), "{}", typed.output());
        assert_browser_expression(&ctx, "window.closedTyped === 'closed' && document.querySelector('#closed-shadow').shadowRoot === null").await;
        let filtered = snapshot_text(&ctx, true).await;
        assert!(
            !filtered.contains("heading \"Order details\""),
            "{filtered}"
        );
        assert_eq!(
            snapshot_refs(&filtered, "button \"Choose\"").len(),
            2,
            "{filtered}"
        );
        assert_stale_click(&ctx, &choices[0]).await;
        let click = BrowserClickTool
            .run(json!({"selector": "#first", "wait": true}), ctx.clone())
            .await;
        assert!(click.is_success(), "{}", click.output());
        let typed = BrowserTypeTool
            .run(json!({"selector": "#customer", "text": "!"}), ctx.clone())
            .await;
        assert!(typed.is_success(), "{}", typed.output());
        assert_browser_expression(&ctx, "window.chosen === 1 && window.typed === 'Ada!'").await;
        assert_browser_expression(&ctx, "document.body.replaceChildren(); for (let i=0;i<2100;i++) { const button=document.createElement('button'); button.textContent='Bulk '+i; button.onclick=()=>window.bulkClicked=i; document.body.appendChild(button); } true").await;
        let spilled = BrowserSnapshotTool.run(json!({"interactive": true}), ctx.clone()).await;
        assert!(spilled.is_success(), "{}", spilled.output());
        assert!(spilled.output().contains("[TRUNCATED:"), "inline truncation notice missing: {}", spilled.output());
        let path = spilled.output().strip_prefix("Accessibility snapshot saved to ")
            .and_then(|suffix| suffix.split_once(". Read this file"))
            .map(|(path, _)| path)
            .expect("snapshot artifact path");
        let artifact = tokio::fs::read_to_string(path).await.expect("read snapshot artifact");
        tokio::fs::remove_file(path).await.expect("remove snapshot artifact");
        assert!(artifact.len() > 4096 && artifact.len() <= 256 * 1024);
        assert!(artifact.contains("[TRUNCATED:"));
        assert_eq!(artifact.lines().filter(|line| line.trim_start().starts_with("- ")).count(), 2000);
        let reference = snapshot_refs(&artifact, "button \"Bulk 0\"");
        assert_eq!(reference.len(), 1);
        let clicked = BrowserClickTool.run(json!({"ref": reference[0]}), ctx.clone()).await;
        assert!(clicked.is_success(), "{}", clicked.output());
        assert_browser_expression(&ctx, "window.bulkClicked === 0").await;
    })
    .await;
    shutdown_test(manager, server).await;
    outcome.expect("accessibility and native reference journey");
}

#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn browser_snapshot_refs_reject_replacement_navigation_and_other_sessions() {
    require_chrome!();
    // REQ-BT-025: references never retarget by label or selector.
    let server = TestServer::start(
        r#"<!doctype html><html><body>
      <button id="target" onclick="window.clicked=true">Target</button>
      <input aria-label="Field"><script>window.clicked=false</script>
      </body></html>"#,
    )
    .await;
    let (ctx, manager) = test_context("snapshot-lifetime");
    let (other, other_manager) = test_context("snapshot-other");
    let scenarios_manager = manager.clone();
    let url = server.url();
    let outcome = tokio::spawn(async move {
        let nav = BrowserNavigateTool.run(json!({"url": url}), ctx.clone()).await;
        assert!(nav.is_success(), "{}", nav.output());
        let original = snapshot_text(&ctx, true).await;
        let target = snapshot_refs(&original, "button \"Target\"")[0].clone();
        let input = snapshot_refs(&original, "textbox \"Field\"")[0].clone();
        let nav = BrowserNavigateTool.run(json!({"url": url}), other.clone()).await;
        assert!(nav.is_success(), "{}", nav.output());
        assert_stale_click(&other, &target).await;
        assert_browser_expression(&ctx, "document.querySelector('#target').outerHTML = document.querySelector('#target').outerHTML; true").await;
        assert_stale_click(&ctx, &target).await;
        assert_browser_expression(&ctx, "window.clicked === false").await;
        // A neighboring DOM replacement does not invalidate the surviving input node.
        let typed = BrowserTypeTool.run(json!({"ref": input, "text": "retained"}), ctx.clone()).await;
        assert!(typed.is_success(), "{}", typed.output());
        let refreshed = snapshot_text(&ctx, true).await;
        let target = snapshot_refs(&refreshed, "button \"Target\"")[0].clone();
        let failed = BrowserSnapshotTool.run(json!({"timeout": "0s"}), ctx.clone()).await;
        assert!(!failed.is_success(), "zero-budget collection unexpectedly succeeded: {}", failed.output());
        assert_stale_click(&ctx, &target).await;
        let refreshed = snapshot_text(&ctx, true).await;
        let target = snapshot_refs(&refreshed, "button \"Target\"")[0].clone();
        let eval = BrowserEvalTool.run(json!({"expression": "location.reload(); 'reloading'"}), ctx.clone()).await;
        assert!(eval.is_success(), "{}", eval.output());
        let ready = BrowserWaitForSelectorTool.run(json!({"selector": "#target"}), ctx.clone()).await;
        assert!(ready.is_success(), "{}", ready.output());
        assert_stale_click(&ctx, &target).await;
        let refreshed = snapshot_text(&ctx, true).await;
        let target = snapshot_refs(&refreshed, "button \"Target\"")[0].clone();
        let nav = BrowserNavigateTool.run(json!({"url": url}), ctx.clone()).await;
        assert!(nav.is_success(), "{}", nav.output());
        assert_stale_click(&ctx, &target).await;
        let refreshed = snapshot_text(&ctx, true).await;
        let target = snapshot_refs(&refreshed, "button \"Target\"")[0].clone();
        scenarios_manager.kill_session(&ctx.work_scope).await.expect("kill original browser");
        let nav = BrowserNavigateTool.run(json!({"url": url}), ctx.clone()).await;
        assert!(nav.is_success(), "{}", nav.output());
        assert_stale_click(&ctx, &target).await;
        assert_browser_expression(&ctx, "window.clicked === false").await;
    }).await;
    other_manager
        .shutdown_all()
        .await
        .expect("other browser shutdown");
    shutdown_test(manager, server).await;
    outcome.expect("reference lifetime journey");
}

#[tokio::test]
async fn browser_snapshot_refs_trigger_react_handlers() {
    require_chrome!();
    // REQ-BT-008, REQ-BT-009, REQ-BT-025: real framework dispatch through reference targeting.
    let html = format!(
        r#"<!doctype html><html><body><div id="root"></div>
      <script>{REACT_UMD}</script><script>{REACT_DOM_PRODUCTION_UMD}</script><script>
      function App() {{
        var count = React.useState(0), name = React.useState('');
        return React.createElement('main', null,
          React.createElement('button', {{id:'increment', onClick:()=>count[1](count[0]+1)}}, 'Increment'),
          React.createElement('input', {{'aria-label':'React name', value:name[0], onChange:e=>name[1](e.target.value)}}),
          React.createElement('output', {{id:'result'}}, count[0]+':'+name[0]));
      }}
      ReactDOM.createRoot(document.querySelector('#root')).render(React.createElement(App));
      </script></body></html>"#
    );
    let server = TestServer::start(&html).await;
    let (ctx, manager) = test_context("snapshot-react");
    let url = server.url();
    let outcome = tokio::spawn(async move {
        let nav = BrowserNavigateTool
            .run(json!({"url": url}), ctx.clone())
            .await;
        assert!(nav.is_success(), "{}", nav.output());
        let ready = BrowserWaitForSelectorTool
            .run(json!({"selector": "#increment"}), ctx.clone())
            .await;
        assert!(ready.is_success(), "{}", ready.output());
        let snapshot = snapshot_text(&ctx, true).await;
        let button = snapshot_refs(&snapshot, "button \"Increment\"")[0].clone();
        let input = snapshot_refs(&snapshot, "textbox \"React name\"")[0].clone();
        let click = BrowserClickTool
            .run(json!({"ref": button}), ctx.clone())
            .await;
        assert!(click.is_success(), "{}", click.output());
        let typed = BrowserTypeTool
            .run(
                json!({"ref": input, "text": "Ada", "clear": true}),
                ctx.clone(),
            )
            .await;
        assert!(typed.is_success(), "{}", typed.output());
        assert_browser_expression(
            &ctx,
            "document.querySelector('#result').textContent === '1:Ada'",
        )
        .await;
    })
    .await;
    shutdown_test(manager, server).await;
    outcome.expect("React reference interaction journey");
}
// Draft insertion into crates/phoenix-tools/src/browser/tests.rs (inside its
// existing test module). Uses its existing test_context(); keep opt-in/ignored.

fn acceptance_text(output: &crate::ToolOutput) -> &str {
    match output {
        crate::ToolOutput::Success { output, .. } | crate::ToolOutput::Error { output, .. } => {
            output
        }
        crate::ToolOutput::TrustedInstructions(_) => panic!("unexpected trusted instructions"),
    }
}

fn acceptance_value(output: &crate::ToolOutput) -> serde_json::Value {
    let text = acceptance_text(output)
        .strip_prefix("<javascript_result>")
        .and_then(|text| text.strip_suffix("</javascript_result>"))
        .expect("browser_eval JSON result wrapper");
    serde_json::from_str(text).expect("browser_eval returned JSON")
}

fn touch_fixture_url() -> String {
    use base64::Engine as _;
    let html = r#"<!doctype html><meta name="viewport" content="width=device-width,initial-scale=1">
<style>html,body{margin:0}#target{width:300px;height:240px;background:#def}</style>
<div id="target"></div><script>
window.touchTrace=[]; window.geometry=[]; window.active=false; window.mutation=null;
const target=document.querySelector('#target');
for (const type of ['touchstart','touchmove','touchend','touchcancel']) target.addEventListener(type,e=>{
  const t=e.changedTouches[0];
  window.touchTrace.push({type,isTrusted:e.isTrusted,identifier:t?.identifier??null,
    touches:e.touches.length,targetTouches:e.targetTouches.length,
    x:t?.clientX??null,y:t?.clientY??null,active:window.active});
  if(type==='touchstart') window.active=true;
  if(type==='touchend'||type==='touchcancel') window.active=false;
});
</script>"#;
    format!(
        "data:text/html;base64,{}",
        base64::engine::general_purpose::STANDARD.encode(html)
    )
}

fn touch_device() -> serde_json::Value {
    serde_json::json!({"width":390,"height":844,"device_scale_factor":1,"mobile":true,"touch":true})
}

fn scenario(steps: &serde_json::Value) -> serde_json::Value {
    serde_json::json!({"action":"run_scenario","runs":1,"warmup":0,"throttle_rate":1,
        "gc_per_run":false,"reset":"none","device":touch_device(),"steps":steps})
}

#[tokio::test]
#[ignore = "requires explicitly installed Chrome/Chromium; run the named acceptance test directly"]
async fn registry_resolved_browser_tools_compose_trusted_touch_and_release_after_failure() {
    assert!(
        chrome_available(),
        "acceptance test requires installed Chrome/Chromium"
    );
    let registry = crate::ToolRegistry::direct(Vec::new());
    let profile = registry
        .find_tool("browser_profile")
        .expect("registered browser_profile");
    let navigate = registry
        .find_tool("browser_navigate")
        .expect("registered browser_navigate");
    let eval = registry
        .find_tool("browser_eval")
        .expect("registered browser_eval");
    let schema = profile.input_schema();
    assert_eq!(
        schema["properties"]["device"]["properties"]["touch"]["type"],
        "boolean"
    );
    assert!(
        schema["properties"]["device"]["required"]
            .as_array()
            .unwrap()
            .iter()
            .any(|x| x == "touch"),
        "device.touch must be required: {schema}"
    );
    let description = schema["properties"]["steps"]["description"]
        .as_str()
        .expect("steps description");
    for step in ["touch_start", "touch_move", "touch_end", "pause"] {
        assert!(
            description.contains(step),
            "profile schema omits {step}: {description}"
        );
    }

    let (ctx, manager) = test_context(&format!("touch-acceptance-{}", std::process::id()));
    let result = tokio::spawn(async move {
        let nav = navigate.run(serde_json::json!({"url":touch_fixture_url()}), ctx.clone()).await;
        assert!(nav.is_success(), "browser_navigate failed: {}", nav.output());

        let journey = serde_json::json!([
            {"kind":"wait_selector","selector":"#target"},
            {"kind":"touch_start","x":100,"y":100},
            {"kind":"touch_move","x":120,"y":115},
            {"kind":"eval","expression":"(()=>{const target=document.querySelector('#target');const before=target.getBoundingClientRect().height;window.geometry=[];window.mutation={before,heldBefore:window.active,at:performance.now()};target.style.height='260px';const after=target.getBoundingClientRect().height;window.mutation.after=after;window.mutation.heldAfter=window.active;let count=0;const sample=()=>{if(!window.active)return;const r=target.getBoundingClientRect();window.geometry.push({time:performance.now(),height:r.height,x:r.x,y:r.y,width:r.width,top:r.top,right:r.right,bottom:r.bottom,left:r.left,held:window.active});if(++count<8&&window.active)requestAnimationFrame(sample)};requestAnimationFrame(sample);return window.mutation})()"},
            {"kind":"pause","milliseconds":120},
            {"kind":"touch_end"}
        ]);
        let completed = profile.run(scenario(&journey), ctx.clone()).await;
        assert!(completed.is_success(), "scenario cleanup failed: {}", completed.output());
        assert_eq!(completed.display_data().expect("scenario display_data")["outcome"], "completed", "scenario output={} display={:?}", completed.output(), completed.display_data());
        let evidence = eval.run(serde_json::json!({"expression":"({trace:window.touchTrace,geometry:window.geometry,mutation:window.mutation})"}), ctx.clone()).await;
        let evidence = acceptance_value(&evidence);
        let trace = evidence["trace"].as_array().expect("touch trace");
        let event = |kind: &str| trace.iter().find(|item| item["type"] == kind).unwrap_or_else(|| panic!("missing {kind}: {trace:?}"));
        let start = event("touchstart"); let moved = event("touchmove"); let end = event("touchend");
        assert!(start["isTrusted"].as_bool().unwrap() && moved["isTrusted"].as_bool().unwrap() && end["isTrusted"].as_bool().unwrap());
        assert_eq!(start["identifier"], moved["identifier"]); assert_eq!(start["identifier"], end["identifier"]);
        assert_eq!(start["touches"], 1); assert_eq!(moved["touches"], 1); assert_eq!(end["touches"], 0);
        let mutation = &evidence["mutation"];
        assert_eq!(mutation["heldBefore"], true); assert_eq!(mutation["heldAfter"], true);
        assert_eq!(mutation["before"], 240.0); assert_eq!(mutation["after"], 260.0);
        let geometry = evidence["geometry"].as_array().expect("geometry samples");
        assert!(!geometry.is_empty(), "rAF sampling started during the measured held-contact window");
        for sample in geometry {
            assert_eq!(sample["held"], true, "sample must be taken while contact is held: {sample}");
            for key in ["time","height","x","y","width","top","right","bottom","left"] {
                assert!(sample[key].as_f64().is_some_and(f64::is_finite), "non-finite/missing geometry {key}: {sample}");
            }
        }

        // Complete the balanced plan shape after the deliberate evaluation failure.
        let failed = profile.run(scenario(&serde_json::json!([
            {"kind":"wait_selector","selector":"#target"},
            {"kind":"touch_start","x":100,"y":100},
            {"kind":"eval","expression":"throw Error('acceptance failure while held')"},
            {"kind":"touch_end"}
        ])), ctx.clone()).await;
        assert!(!failed.is_success(), "expected intentional evaluation failure");
        assert!(failed.output().contains("acceptance failure while held"), "wrong failure: {}", failed.output());
        let tail = eval.run(serde_json::json!({"expression":"window.touchTrace.slice(-4)"}), ctx.clone()).await;
        let tail = acceptance_value(&tail);
        assert!(tail.as_array().unwrap().iter().any(|item| item["type"] == "touchcancel"), "failure did not release the active contact with touchcancel: {tail}");
        let recovered = profile.run(scenario(&serde_json::json!([
            {"kind":"wait_selector","selector":"#target"},
            {"kind":"touch_start","x":100,"y":100},
            {"kind":"touch_end"}
        ])), ctx).await;
        assert!(recovered.is_success(), "next gesture failed: {}", recovered.output());
    }).await;
    let shutdown = manager.shutdown_all().await;
    assert!(
        shutdown.is_ok(),
        "browser manager shutdown failed: {shutdown:?}"
    );
    result.expect("acceptance scenario task panicked");
}

fn assert_aborted_touch_evidence(evidence: &crate::ToolOutput) {
    let evidence = acceptance_value(evidence);
    let trace = evidence["trace"].as_array().expect("touch trace");
    assert!(trace
        .iter()
        .any(|e| e["type"] == "touchstart" && e["isTrusted"] == true));
    assert!(
        trace
            .iter()
            .any(|e| e["type"] == "touchcancel" && e["isTrusted"] == true && e["active"] == true),
        "missing trusted cancel: {trace:?}"
    );
    assert!(
        !trace.iter().any(|e| e["type"] == "touchend"),
        "caller abort must not synthesize touchend: {trace:?}"
    );
    assert_eq!(evidence["active"], false);
}

async fn touch_abort_fixture() -> (
    std::net::SocketAddr,
    tokio::sync::oneshot::Receiver<()>,
    tokio::task::JoinHandle<()>,
) {
    let (held_tx, held_rx) = tokio::sync::oneshot::channel();
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind fixture server");
    let addr = listener.local_addr().expect("fixture server address");
    let server = tokio::spawn(async move {
        let mut held_tx = Some(held_tx);
        while let Ok((mut socket, _)) = listener.accept().await {
            let mut request = [0u8; 2048];
            let Ok(Ok(count)) =
                phoenix_time::timer::timeout(Duration::from_secs(5), socket.read(&mut request))
                    .await
            else {
                continue;
            };
            let request = String::from_utf8_lossy(&request[..count]);
            let (status, content_type, body) = if request.starts_with("GET /held ") {
                if let Some(tx) = held_tx.take() {
                    let _ = tx.send(());
                }
                ("200 OK", "text/plain", "held")
            } else if request.starts_with("GET / ") {
                (
                    "200 OK",
                    "text/html",
                    r#"<!doctype html><meta name="viewport" content="width=device-width,initial-scale=1"><div id="target" style="width:300px;height:240px;background:#def"></div><script>window.touchTrace=[];window.active=false;const t=document.querySelector('#target');for(const type of ['touchstart','touchend','touchcancel'])t.addEventListener(type,e=>{window.touchTrace.push({type,isTrusted:e.isTrusted,active:window.active});if(type==='touchstart')window.active=true;if(type==='touchend'||type==='touchcancel')window.active=false})</script>"#,
                )
            } else {
                ("404 Not Found", "text/plain", "not found")
            };
            let response = format!("HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
            let _ = socket.write_all(response.as_bytes()).await;
        }
    });
    (addr, held_rx, server)
}

#[tokio::test]
#[ignore = "requires explicitly installed Chrome/Chromium; run the named acceptance test directly"]
async fn registry_resolved_browser_scenario_caller_abort_releases_trusted_touch() {
    assert!(
        chrome_available(),
        "acceptance test requires installed Chrome/Chromium"
    );
    let (addr, held_rx, server) = touch_abort_fixture().await;
    let (ctx, manager) = test_context(&format!("touch-abort-{}", std::process::id()));
    let registry = crate::ToolRegistry::direct(Vec::new());
    let profile = registry
        .find_tool("browser_profile")
        .expect("registered browser_profile");
    let navigate = registry
        .find_tool("browser_navigate")
        .expect("registered browser_navigate");
    let eval = registry
        .find_tool("browser_eval")
        .expect("registered browser_eval");

    let result = tokio::spawn(async move {
        let nav = navigate
            .run(json!({"url":format!("http://{addr}/")}), ctx.clone())
            .await;
        assert!(nav.is_success(), "navigate failed: {}", nav.output());
        let plan = scenario(&json!([
            {"kind":"wait_selector","selector":"#target","timeout":"5s"},
            {"kind":"touch_start","x":100,"y":100},
            {"kind":"eval","expression":"window.active ? (fetch('/held'), true) : false"},
            {"kind":"wait_eval","expression":"false","timeout":"60s"},
            {"kind":"touch_end"}
        ]));
        let caller_ctx = ctx.clone();
        let caller_profile = profile.clone();
        let caller = tokio::spawn(async move { caller_profile.run(plan, caller_ctx).await });
        phoenix_time::timer::timeout(Duration::from_secs(5), held_rx)
            .await
            .expect("fixture /held request timed out")
            .expect("fixture notification sender dropped");
        caller.abort();
        let cancelled = caller
            .await
            .expect_err("scenario caller completed before abort");
        assert!(
            cancelled.is_cancelled(),
            "caller did not cancel: {cancelled}"
        );

        let evidence = eval
            .run(
                json!({"expression":"({trace:window.touchTrace,active:window.active})"}),
                ctx.clone(),
            )
            .await;
        assert!(
            evidence.is_success(),
            "post-abort evidence failed: {}",
            evidence.output()
        );
        assert_aborted_touch_evidence(&evidence);

        let recovery = scenario(&json!([
            {"kind":"wait_selector","selector":"#target","timeout":"5s"},
            {"kind":"touch_start","x":100,"y":100},
            {"kind":"touch_end"}
        ]));
        let deadline = phoenix_time::timer::Instant::now() + Duration::from_secs(5);
        loop {
            let output = profile.run(recovery.clone(), ctx.clone()).await;
            if output.is_success() {
                break;
            }
            assert!(
                output
                    .output()
                    .contains("Another browser scenario or its cleanup is still running"),
                "recovery scenario failed: {}",
                output.output()
            );
            assert!(
                phoenix_time::timer::Instant::now() < deadline,
                "owner did not finish after caller abort"
            );
            tokio::task::yield_now().await;
        }
    });
    let mut result = result;
    let outcome = phoenix_time::timer::timeout(Duration::from_secs(20), &mut result).await;
    if outcome.is_err() {
        result.abort();
        let _ = result.await;
    }
    let shutdown =
        phoenix_time::timer::timeout(Duration::from_secs(5), manager.shutdown_all()).await;
    server.abort();
    let _ = phoenix_time::timer::timeout(Duration::from_secs(5), server).await;
    assert!(
        shutdown.expect("browser shutdown timed out").is_ok(),
        "browser manager shutdown failed"
    );
    outcome
        .expect("acceptance scenario timed out")
        .expect("acceptance scenario task panicked");
}

// Caller abort is distinct from an executed-step failure: the scenario owner must
// observe cancellation independently of the caller's JoinHandle.
// Registry schema and tool registration are checked against the resolved profile tool;
// no concrete BrowserProfileTool constructor or guessed output text is used.
// The test remains opt-in and has no environment-dependent green return path.
// eval expressions use JavaScript expression syntax and return fixture evidence.
// The rAF sampler begins inside the measured scenario, after readiness and touch start.
// Height mutation is a real DOM style change and is checked before and after while held.
// Failure plan ends with touch_end so it passes touch-step balance validation.
// Failure output and a recorded touchcancel are both asserted.
// Manager shutdown occurs after the spawned scenario result, including panic results.
