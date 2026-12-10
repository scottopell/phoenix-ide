//! Browser tool implementations
//!
//! REQ-BT-001: Navigate to URLs
//! REQ-BT-002: Execute JavaScript
//! REQ-BT-003: Take Screenshots
//! REQ-BT-004: Capture Console Logs
//! REQ-BT-005: Resize Viewport

use crate::{Tool, ToolContext, ToolOutput};
use async_trait::async_trait;
use chromiumoxide::cdp::browser_protocol::page::CaptureScreenshotFormat;
use chromiumoxide::cdp::js_protocol::runtime::{
    EvaluateParams, ExceptionDetails, RemoteObjectSubtype, RemoteObjectType,
};
use chromiumoxide::page::ScreenshotParams;
use phoenix_browser::snapshot::BrowserTarget;
use phoenix_browser::BrowserSession;
use serde::Deserialize;
use serde_json::{json, Value};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::RwLock;

/// Parse duration from string like "15s", "1m", "500ms"
#[must_use]
pub fn parse_duration(s: &str) -> Option<Duration> {
    let s = s.trim();
    if let Some(ms) = s.strip_suffix("ms") {
        ms.trim().parse().ok().map(Duration::from_millis)
    } else if let Some(s_val) = s.strip_suffix('s') {
        s_val.trim().parse().ok().map(Duration::from_secs)
    } else if let Some(m) = s.strip_suffix('m') {
        m.trim()
            .parse::<u64>()
            .ok()
            .and_then(|m| m.checked_mul(60))
            .map(Duration::from_secs)
    } else {
        s.parse().ok().map(Duration::from_secs)
    }
}

const DEFAULT_TIMEOUT: Duration = Duration::from_secs(15);

fn checked_deadline(timeout: Duration) -> Option<phoenix_time::Instant> {
    phoenix_time::Instant::now().checked_add(timeout)
}

#[derive(Debug, Clone, Copy)]
enum BrowserOperationPhase {
    Navigation,
    Evaluation,
    Resize,
    WaitForSelector,
    TypeFocus,
    TypeClear,
    TypeInput,
}

impl std::fmt::Display for BrowserOperationPhase {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Navigation => "navigation",
            Self::Evaluation => "JavaScript evaluation",
            Self::Resize => "viewport resize",
            Self::WaitForSelector => "selector wait helper",
            Self::TypeFocus => "type focus readiness",
            Self::TypeClear => "type clear",
            Self::TypeInput => "type input",
        })
    }
}

async fn operation_phase<T>(
    phase: BrowserOperationPhase,
    timeout: Duration,
    future: impl std::future::Future<Output = T>,
) -> Result<T, String> {
    phoenix_time::timer::timeout(timeout, future)
        .await
        .map_err(|_| format!("Browser {phase} timed out after {timeout:?}"))
}

// ============================================================================
// browser_navigate (REQ-BT-001)
// ============================================================================

#[derive(Debug, Deserialize)]
struct NavigateInput {
    url: String,
    #[serde(default)]
    timeout: Option<String>,
}

pub struct BrowserNavigateTool;

#[async_trait]
impl Tool for BrowserNavigateTool {
    fn defer_loading(&self) -> bool {
        // deferred on discovery-capable routes: most transcripts never use the browser
        true
    }

    fn foreground_execution(&self) -> crate::ForegroundExecution {
        crate::ForegroundExecution::Concurrent
    }

    fn name(&self) -> &'static str {
        "browser_navigate"
    }

    fn description(&self) -> String {
        "Navigate the browser to a URL and wait for the page to load. Opening the current URL reloads the document; fragment navigation follows native browser behavior. Cookies and origin storage persist across calls, while full navigation replaces the page DOM and JavaScript state. Call this before interacting with a new URL. Prefer browser tools over bash curl/wget when you need a rendered page or JS-driven content.".to_string()
    }

    fn input_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "url": {
                    "type": "string",
                    "description": "The URL to navigate to"
                },
                "timeout": {
                    "type": "string",
                    "description": "Timeout duration (default: 15s). Examples: '5s', '1m', '500ms'"
                }
            },
            "required": ["url"]
        })
    }

    async fn run(&self, input: Value, ctx: ToolContext) -> ToolOutput {
        Self::run_browser(input, &ctx).await
    }
}

impl BrowserNavigateTool {
    pub(super) async fn run_browser(
        input: Value,
        access: &(impl super::BrowserAccess + ?Sized),
    ) -> ToolOutput {
        let input: NavigateInput = match serde_json::from_value(input) {
            Ok(i) => i,
            Err(e) => return ToolOutput::error(format!("Invalid input: {e}")),
        };

        let timeout = input
            .timeout
            .as_deref()
            .and_then(parse_duration)
            .unwrap_or(DEFAULT_TIMEOUT);

        // Get browser session
        let session: Arc<RwLock<BrowserSession>> = match access.browser().await {
            Ok(s) => s,
            Err(e) => return ToolOutput::error(format!("Failed to get browser: {e}")),
        };

        let mut guard = session.write().await;
        guard.last_activity = phoenix_time::Instant::now();

        if let Err(error) = guard.ensure_touch_idle() {
            return ToolOutput::error(format!("Navigation refused: {error}"));
        }

        // Navigate with timeout
        let result = operation_phase(
            BrowserOperationPhase::Navigation,
            timeout,
            guard.navigate(&input.url),
        )
        .await;

        match result {
            Ok(Ok(())) => {
                // Detect React and enrich the navigate result with __phoenix hints
                let react_info = match operation_phase(
                    BrowserOperationPhase::Evaluation,
                    Duration::from_secs(2),
                    guard
                        .page
                        .evaluate(phoenix_browser::react::REACT_DETECT_SCRIPT),
                )
                .await
                {
                    Ok(Ok(val)) => val.into_value::<String>().unwrap_or_default(),
                    _ => String::new(),
                };

                if react_info.is_empty() {
                    ToolOutput::success("done")
                } else {
                    ToolOutput::success(format!("done\n\n{react_info}"))
                }
            }
            Ok(Err(e)) => ToolOutput::error(e.to_string()),
            Err(error) => ToolOutput::error(error),
        }
    }
}

// ============================================================================
// browser_eval (REQ-BT-002)
// ============================================================================

#[derive(Debug, Deserialize)]
struct EvalInput {
    expression: String,
    #[serde(default)]
    timeout: Option<String>,
    #[serde(default = "default_true")]
    r#await: bool,
}

fn default_true() -> bool {
    true
}

pub struct BrowserEvalTool;

#[async_trait]
impl Tool for BrowserEvalTool {
    fn defer_loading(&self) -> bool {
        // deferred on discovery-capable routes: most transcripts never use the browser
        true
    }

    fn foreground_execution(&self) -> crate::ForegroundExecution {
        crate::ForegroundExecution::Concurrent
    }

    fn name(&self) -> &'static str {
        "browser_eval"
    }

    fn description(&self) -> String {
        "Evaluate JavaScript in the current page context and return the result. Use for reading page state, extracting data, or complex interactions not covered by the dedicated tools. For clicks and typing, prefer browser_click and browser_type — they use CDP-level events that reliably trigger React/Vue/Angular handlers. Large outputs (>4KB) are saved to a temp file.".to_string()
    }

    fn input_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "expression": {
                    "type": "string",
                    "description": "JavaScript expression to evaluate"
                },
                "timeout": {
                    "type": "string",
                    "description": "Timeout duration (default: 15s). Examples: '5s', '1m', '500ms'"
                },
                "await": {
                    "type": "boolean",
                    "description": "If true, wait for promises to resolve and return their resolved value (default: true)"
                }
            },
            "required": ["expression"]
        })
    }

    async fn run(&self, input: Value, ctx: ToolContext) -> ToolOutput {
        Self::run_browser(input, &ctx).await
    }
}

/// The value produced by one JavaScript evaluation, before harness-specific rendering.
#[derive(Debug)]
pub enum BrowserEvaluation {
    Json(Value),
    Undefined,
    Unserializable(String),
    JsonArtifact(SavedEvaluationArtifact),
    UnserializableArtifact(SavedEvaluationArtifact),
}

/// A result artifact successfully written by the evaluator.
#[derive(Debug)]
pub struct SavedEvaluationArtifact(String);

impl SavedEvaluationArtifact {
    #[must_use]
    pub fn into_path(self) -> String {
        self.0
    }
}

impl BrowserEvaluation {
    fn into_tool_output(self) -> ToolOutput {
        let text = match self {
            Self::Json(value) => serde_json::to_string(&value).expect("JSON values serialize"),
            Self::Undefined => "undefined".into(),
            Self::Unserializable(value) => value,
            Self::JsonArtifact(artifact) | Self::UnserializableArtifact(artifact) => {
                let path = artifact.into_path();
                return ToolOutput::success(format!(
                    "Output written to {path} (use `cat` to view)"
                ))
                .with_display(json!({"artifact_path": path}));
            }
        };
        ToolOutput::success(format!("<javascript_result>{text}</javascript_result>"))
    }
}

async fn save_evaluation_output(
    text: &str,
    extension: &str,
) -> Result<SavedEvaluationArtifact, String> {
    let path = format!(
        "/tmp/phoenix-js-result-{}.{extension}",
        uuid::Uuid::new_v4()
    );
    tokio::fs::write(&path, text)
        .await
        .map_err(|error| format!("Failed to write large output: {error}"))?;
    Ok(SavedEvaluationArtifact(path))
}

/// An evaluation failure retaining the browser's exception context until rendering.
#[derive(Debug)]
pub enum BrowserEvaluationError {
    Javascript(Box<ExceptionDetails>),
    Message(String),
}

impl From<String> for BrowserEvaluationError {
    fn from(message: String) -> Self {
        Self::Message(message)
    }
}

impl std::error::Error for BrowserEvaluationError {}

fn concise_line(text: &str, max_bytes: usize) -> String {
    let line = text.split_whitespace().collect::<Vec<_>>().join(" ");
    phoenix_browser::truncate_unicode_safe(line, max_bytes)
}

fn exception_description(description: &str) -> String {
    description
        .lines()
        .take_while(|line| !line.trim_start().starts_with("at "))
        .collect::<Vec<_>>()
        .join(" ")
}

impl std::fmt::Display for BrowserEvaluationError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let details = match self {
            Self::Javascript(details) => details,
            Self::Message(message) => return formatter.write_str(message),
        };
        let message = details.exception.as_ref().map_or_else(
            || details.text.clone(),
            |object| {
                if let Some(value) = &object.unserializable_value {
                    return value.inner().clone();
                }
                if object.subtype == Some(RemoteObjectSubtype::Null) {
                    return "null".into();
                }
                if let (Some(RemoteObjectSubtype::Error), Some(description)) =
                    (&object.subtype, &object.description)
                {
                    return exception_description(description);
                }
                if let Some(value) = &object.value {
                    return value.to_string();
                }
                if object.r#type == RemoteObjectType::Undefined {
                    return "undefined".into();
                }
                object.description.as_ref().map_or_else(
                    || details.text.clone(),
                    |description| exception_description(description),
                )
            },
        );
        let frame = details
            .stack_trace
            .as_ref()
            .and_then(|trace| trace.call_frames.first());
        let url = frame
            .map(|frame| frame.url.as_str())
            .filter(|url| !url.is_empty())
            .or(details.url.as_deref().filter(|url| !url.is_empty()))
            .unwrap_or("<eval>");
        let line = frame.map_or(details.line_number, |frame| frame.line_number);
        let column = frame.map_or(details.column_number, |frame| frame.column_number);
        let location = concise_line(url, 120);
        let location = if line >= 0 && column >= 0 {
            format!(
                "{location}:{}:{}",
                line.saturating_add(1),
                column.saturating_add(1)
            )
        } else {
            location
        };
        write!(
            formatter,
            "JavaScript error: {} ({location})",
            concise_line(&message, 300)
        )
    }
}

impl BrowserEvaluationError {
    #[must_use]
    pub fn exception(&self) -> Option<&ExceptionDetails> {
        match self {
            Self::Javascript(details) => Some(details),
            Self::Message(_) => None,
        }
    }

    fn into_tool_output(self) -> ToolOutput {
        let output = ToolOutput::error(self.to_string());
        match self {
            Self::Javascript(details) => output.with_display(json!(details)),
            Self::Message(_) => output,
        }
    }
}

impl BrowserEvalTool {
    pub(super) async fn run_browser(
        input: Value,
        access: &(impl super::BrowserAccess + ?Sized),
    ) -> ToolOutput {
        match Self::evaluate(input, access).await {
            Ok(value) => value.into_tool_output(),
            Err(error) => error.into_tool_output(),
        }
    }

    /// Evaluate once and retain the JavaScript value's type for the calling harness.
    ///
    /// # Errors
    /// Returns input, browser, evaluation, or output-file errors.
    pub async fn evaluate(
        input: Value,
        access: &(impl super::BrowserAccess + ?Sized),
    ) -> Result<BrowserEvaluation, BrowserEvaluationError> {
        let input: EvalInput =
            serde_json::from_value(input).map_err(|error| format!("Invalid input: {error}"))?;
        let timeout = input
            .timeout
            .as_deref()
            .and_then(parse_duration)
            .unwrap_or(DEFAULT_TIMEOUT);
        let session = access
            .browser()
            .await
            .map_err(|error| format!("Failed to get browser: {error}"))?;
        let mut guard = session.write().await;
        guard.last_activity = phoenix_time::Instant::now();
        let params = EvaluateParams::builder()
            .expression(&input.expression)
            .await_promise(input.r#await)
            .build()
            .map_err(|error| format!("Invalid evaluation parameters: {error}"))?;
        let result = operation_phase(
            BrowserOperationPhase::Evaluation,
            timeout,
            guard.page.evaluate(params),
        )
        .await?
        .map_err(|error| {
            if let chromiumoxide::error::CdpError::JavascriptException(details) = error {
                BrowserEvaluationError::Javascript(details)
            } else {
                BrowserEvaluationError::Message(format!("JavaScript error: {error}"))
            }
        })?;
        let object = result.object();
        if object.r#type == RemoteObjectType::Function {
            return Err(format!(
                "Expression evaluated to a function object, not a value. \
                 The expression `{}` defines a function but does not call it. \
                 To get a value, either write the expression directly \
                 (e.g. `typeof window.__phoenix`) or wrap it as an IIFE \
                 (e.g. `(() => typeof window.__phoenix)()`). \
                 Playwright-style `() => expr` syntax does not work with browser_eval.",
                input.expression
            )
            .into());
        }
        if let Some(value) = &object.unserializable_value {
            let text = value.inner().clone();
            return if text.len() > 4096 {
                Ok(BrowserEvaluation::UnserializableArtifact(
                    save_evaluation_output(&text, "txt").await?,
                ))
            } else {
                Ok(BrowserEvaluation::Unserializable(text))
            };
        }
        if let Some(value) = result.value() {
            let text = serde_json::to_string(value)
                .map_err(|error| format!("Failed to serialize JavaScript result: {error}"))?;
            if text.len() > 4096 {
                return Ok(BrowserEvaluation::JsonArtifact(
                    save_evaluation_output(&text, "json").await?,
                ));
            }
            return Ok(BrowserEvaluation::Json(value.clone()));
        }
        if object.subtype == Some(RemoteObjectSubtype::Null) {
            return Ok(BrowserEvaluation::Json(Value::Null));
        }
        if object.r#type == RemoteObjectType::Undefined {
            return Ok(BrowserEvaluation::Undefined);
        }
        Err(format!(
            "JavaScript result cannot be represented as JSON: {:?}",
            object.r#type
        )
        .into())
    }
}

// ============================================================================
// browser_take_screenshot (REQ-BT-003)
// ============================================================================

#[derive(Debug, Deserialize)]
#[serde(try_from = "String")]
struct ScreenshotPath(String);

impl TryFrom<String> for ScreenshotPath {
    type Error = String;

    fn try_from(path: String) -> Result<Self, Self::Error> {
        if path.is_empty() || path.contains('\0') || !std::path::Path::new(&path).is_absolute() {
            return Err(
                "screenshot path must be a nonempty absolute path without NUL bytes".into(),
            );
        }
        Ok(Self(path))
    }
}

impl ScreenshotPath {
    fn temporary() -> Self {
        Self(format!(
            "/tmp/phoenix-screenshot-{}.png",
            uuid::Uuid::new_v4()
        ))
    }
}

#[derive(Debug, Deserialize)]
struct ScreenshotInput {
    #[serde(default)]
    path: Option<ScreenshotPath>,
    #[serde(default)]
    selector: Option<String>,
    #[serde(default)]
    timeout: Option<String>,
}

pub struct BrowserTakeScreenshotTool;

#[async_trait]
impl Tool for BrowserTakeScreenshotTool {
    fn defer_loading(&self) -> bool {
        // deferred on discovery-capable routes: most transcripts never use the browser
        true
    }

    fn foreground_execution(&self) -> crate::ForegroundExecution {
        crate::ForegroundExecution::Concurrent
    }

    // clearable: re-queryable read — see specs/stale-tool-results (REQ-STR-002).
    fn clearable(&self) -> bool {
        true
    }

    fn name(&self) -> &'static str {
        "browser_take_screenshot"
    }

    fn description(&self) -> String {
        "Capture a screenshot of the current page or a specific element. The PNG image is saved to the optional absolute path (overwriting an existing regular file) or a generated temp path returned in the result. To view the screenshot content yourself, follow up with read_image on that path.".to_string()
    }

    fn input_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "path": {
                    "type": "string",
                    "description": "Absolute output file path. Existing regular files are overwritten; the parent directory must exist. Defaults to a generated temp PNG."
                },
                "selector": {
                    "type": "string",
                    "description": "CSS selector for the element to screenshot (optional)"
                },
                "timeout": {
                    "type": "string",
                    "description": "Timeout duration (default: 15s). Examples: '5s', '1m', '500ms'"
                }
            }
        })
    }

    async fn run(&self, input: Value, ctx: ToolContext) -> ToolOutput {
        Self::run_browser(input, &ctx).await
    }
}

async fn save_screenshot(path: &ScreenshotPath, png: &[u8]) -> std::io::Result<()> {
    use tokio::io::AsyncWriteExt;
    let mut options = tokio::fs::OpenOptions::new();
    options.write(true).create(true).truncate(false);
    #[cfg(unix)]
    options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    let mut file = options.open(&path.0).await?;
    if !file.metadata().await?.is_file() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "screenshot output must be a regular file",
        ));
    }
    file.set_len(0).await?;
    file.write_all(png).await?;
    file.flush().await
}

impl BrowserTakeScreenshotTool {
    pub(super) async fn run_browser(
        input: Value,
        access: &(impl super::BrowserAccess + ?Sized),
    ) -> ToolOutput {
        let input: ScreenshotInput = match serde_json::from_value(input) {
            Ok(i) => i,
            Err(e) => return ToolOutput::error(format!("Invalid input: {e}")),
        };

        let timeout = input
            .timeout
            .as_deref()
            .and_then(parse_duration)
            .unwrap_or(DEFAULT_TIMEOUT);

        // Get browser session
        let session: Arc<RwLock<BrowserSession>> = match access.browser().await {
            Ok(s) => s,
            Err(e) => return ToolOutput::error(format!("Failed to get browser: {e}")),
        };

        let mut guard = session.write().await;
        guard.last_activity = phoenix_time::Instant::now();

        // Take screenshot with timeout
        let result = if let Some(selector) = &input.selector {
            // Element screenshot
            let element_result =
                phoenix_time::timer::timeout(timeout, guard.page.find_element(selector)).await;

            match element_result {
                Ok(Ok(element)) => {
                    match phoenix_time::timer::timeout(
                        timeout,
                        element.screenshot(CaptureScreenshotFormat::Png),
                    )
                    .await
                    {
                        Ok(Ok(data)) => Ok(Ok(data)),
                        Ok(Err(e)) => Ok(Err(e)),
                        Err(e) => Err(e),
                    }
                }
                Ok(Err(e)) => return ToolOutput::error(format!("Element not found: {e}")),
                Err(_) => return ToolOutput::error(format!("Timeout finding element: {selector}")),
            }
        } else {
            // Full page screenshot
            let params = ScreenshotParams::builder().build();
            phoenix_time::timer::timeout(timeout, guard.page.screenshot(params)).await
        };

        match result {
            Ok(Ok(png_data)) => {
                let path = input.path.unwrap_or_else(ScreenshotPath::temporary);
                if let Err(error) = save_screenshot(&path, &png_data).await {
                    return ToolOutput::error(format!(
                        "Failed to save screenshot to {}: {error}",
                        path.0
                    ));
                }
                let path = path.0;

                // Carry the base64 payload via the typed `images` channel so it
                // reaches the LLM. `display_data` is UI-only and is never threaded
                // to the LLM (it terminates at the UI), so storing the screenshot
                // there would silently drop the image. Mirrors read_image.rs.
                let base64_data =
                    base64::Engine::encode(&base64::engine::general_purpose::STANDARD, &png_data);

                ToolOutput::success(format!("Screenshot taken (saved as {path})"))
                    .with_display(json!({"artifact_path": path}))
                    .with_images(vec![crate::ToolImage {
                        media_type: "image/png".to_string(),
                        data: base64_data,
                    }])
            }
            Ok(Err(e)) => ToolOutput::error(format!("Screenshot failed: {e}")),
            Err(_) => ToolOutput::error(format!("Timeout after {timeout:?}")),
        }
    }
}

// ============================================================================
// browser_recent_console_logs (REQ-BT-004, REQ-BT-015)
// ============================================================================

/// Maximum characters per entry shown inline in the tool result.
/// Protects the LLM context window. Full content is written untruncated
/// when the file escape hatch fires (REQ-BT-015).
const DISPLAY_ENTRY_LEN: usize = 500;

#[derive(Debug, Deserialize)]
struct ConsoleLogsInput {
    #[serde(default = "default_limit")]
    limit: usize,
}

fn default_limit() -> usize {
    100
}

pub struct BrowserRecentConsoleLogsTool;

#[async_trait]
impl Tool for BrowserRecentConsoleLogsTool {
    fn defer_loading(&self) -> bool {
        // deferred on discovery-capable routes: most transcripts never use the browser
        true
    }

    fn foreground_execution(&self) -> crate::ForegroundExecution {
        crate::ForegroundExecution::Concurrent
    }

    // clearable: re-queryable read — see specs/stale-tool-results (REQ-STR-002).
    fn clearable(&self) -> bool {
        true
    }

    fn name(&self) -> &'static str {
        "browser_recent_console_logs"
    }

    fn description(&self) -> String {
        "Retrieve captured browser console logs (console.log, .warn, .error, etc.). Use after page interactions to check for JS errors or debug output. Logs accumulate for the session — use browser_clear_console_logs to reset before a focused interaction.".to_string()
    }

    fn input_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "limit": {
                    "type": "integer",
                    "description": "Maximum number of log entries to return (default: 100)"
                }
            }
        })
    }

    async fn run(&self, input: Value, ctx: ToolContext) -> ToolOutput {
        Self::run_browser(input, &ctx).await
    }
}

impl BrowserRecentConsoleLogsTool {
    pub(super) async fn run_browser(
        input: Value,
        access: &(impl super::BrowserAccess + ?Sized),
    ) -> ToolOutput {
        let input: ConsoleLogsInput = match serde_json::from_value(input) {
            Ok(i) => i,
            Err(e) => return ToolOutput::error(format!("Invalid input: {e}")),
        };

        // Get browser session
        let session: Arc<RwLock<BrowserSession>> = match access.browser().await {
            Ok(s) => s,
            Err(e) => return ToolOutput::error(format!("Failed to get browser: {e}")),
        };

        let guard = session.read().await;

        // Collect raw entries once; build display and full variants separately.
        let raw_entries: Vec<_> = {
            let console_logs = guard.console_logs.lock().unwrap();
            console_logs
                .iter()
                .rev()
                .take(input.limit)
                .map(|entry| (entry.level, entry.text.clone()))
                .collect()
        };

        // Display version: per-entry truncation for LLM context safety
        let display_logs: Vec<_> = raw_entries
            .iter()
            .map(|(level, text)| {
                let display_text =
                    phoenix_browser::truncate_unicode_safe(text.clone(), DISPLAY_ENTRY_LEN);
                json!({"level": level, "text": display_text})
            })
            .collect();

        let json_str = serde_json::to_string(&display_logs).unwrap_or_else(|_| "[]".to_string());

        if json_str.len() > 4096 {
            // File escape hatch: write FULL untruncated entries so the agent
            // can retrieve complete content via bash/cat (REQ-BT-015)
            let full_logs: Vec<_> = raw_entries
                .iter()
                .map(|(level, text)| json!({"level": level, "text": text}))
                .collect();
            let full_json = serde_json::to_string(&full_logs).unwrap_or_else(|_| "[]".to_string());
            let path = format!("/tmp/phoenix-console-logs-{}.json", uuid::Uuid::new_v4());
            if let Err(e) = tokio::fs::write(&path, &full_json).await {
                return ToolOutput::error(format!("Failed to write logs: {e}"));
            }
            ToolOutput::success(format!("Logs written to {path} (use `cat` to view)"))
                .with_display(json!({"artifact_path": path}))
        } else {
            ToolOutput::success(json_str)
        }
    }
}

// ============================================================================
// browser_clear_console_logs (REQ-BT-004)
// ============================================================================

pub struct BrowserClearConsoleLogsTool;

#[async_trait]
impl Tool for BrowserClearConsoleLogsTool {
    fn defer_loading(&self) -> bool {
        // deferred on discovery-capable routes: most transcripts never use the browser
        true
    }

    fn foreground_execution(&self) -> crate::ForegroundExecution {
        crate::ForegroundExecution::Concurrent
    }

    fn name(&self) -> &'static str {
        "browser_clear_console_logs"
    }

    fn description(&self) -> String {
        "Clear the console log buffer. Use before a focused interaction to isolate logs from that specific action.".to_string()
    }

    fn input_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {}
        })
    }

    async fn run(&self, input: Value, ctx: ToolContext) -> ToolOutput {
        Self::run_browser(input, &ctx).await
    }
}

impl BrowserClearConsoleLogsTool {
    pub(super) async fn run_browser(
        _input: Value,
        access: &(impl super::BrowserAccess + ?Sized),
    ) -> ToolOutput {
        // Get browser session
        let session: Arc<RwLock<BrowserSession>> = match access.browser().await {
            Ok(s) => s,
            Err(e) => return ToolOutput::error(format!("Failed to get browser: {e}")),
        };

        let guard = session.write().await;
        let count = {
            let mut console_logs = guard.console_logs.lock().unwrap();
            let len = console_logs.len();
            console_logs.clear();
            len
        };

        ToolOutput::success(format!("Cleared {count} console log entries."))
    }
}

// ============================================================================
// browser_resize (REQ-BT-005)
// ============================================================================

#[derive(Debug, Deserialize)]
struct ResizeInput {
    width: u32,
    height: u32,
    #[serde(default)]
    timeout: Option<String>,
}

pub struct BrowserResizeTool;

#[async_trait]
impl Tool for BrowserResizeTool {
    fn defer_loading(&self) -> bool {
        // deferred on discovery-capable routes: most transcripts never use the browser
        true
    }

    fn foreground_execution(&self) -> crate::ForegroundExecution {
        crate::ForegroundExecution::Concurrent
    }

    fn name(&self) -> &'static str {
        "browser_resize"
    }

    fn description(&self) -> String {
        "Resize the browser viewport. Use to test responsive layouts or match a device width (e.g. 375 for mobile, 768 for tablet, 1280 for desktop).".to_string()
    }

    fn input_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "width": {
                    "type": "integer",
                    "description": "Viewport width in pixels"
                },
                "height": {
                    "type": "integer",
                    "description": "Viewport height in pixels"
                },
                "timeout": {
                    "type": "string",
                    "description": "Timeout duration (default: 15s). Examples: '5s', '1m', '500ms'"
                }
            },
            "required": ["width", "height"]
        })
    }

    async fn run(&self, input: Value, ctx: ToolContext) -> ToolOutput {
        Self::run_browser(input, &ctx).await
    }
}

impl BrowserResizeTool {
    pub(super) async fn run_browser(
        input: Value,
        access: &(impl super::BrowserAccess + ?Sized),
    ) -> ToolOutput {
        let input: ResizeInput = match serde_json::from_value(input) {
            Ok(i) => i,
            Err(e) => return ToolOutput::error(format!("Invalid input: {e}")),
        };

        if input.width == 0 || input.height == 0 {
            return ToolOutput::error("Invalid dimensions: width and height must be positive");
        }

        let timeout = input
            .timeout
            .as_deref()
            .and_then(parse_duration)
            .unwrap_or(DEFAULT_TIMEOUT);

        // Get browser session
        let session: Arc<RwLock<BrowserSession>> = match access.browser().await {
            Ok(s) => s,
            Err(e) => return ToolOutput::error(format!("Failed to get browser: {e}")),
        };

        let mut guard = session.write().await;
        guard.last_activity = phoenix_time::Instant::now();

        let result = operation_phase(
            BrowserOperationPhase::Resize,
            timeout,
            guard.resize_viewport(input.width, input.height),
        )
        .await;

        match result {
            Ok(Ok(())) => ToolOutput::success("done"),
            Ok(Err(error)) => ToolOutput::error(format!("Resize refused or failed: {error}")),
            Err(error) => ToolOutput::error(error),
        }
    }
}

// ============================================================================
// browser_wait_for_selector (TDD)
// ============================================================================

#[derive(Debug, Deserialize)]
struct WaitForSelectorInput {
    /// CSS selector to wait for
    selector: String,
    /// Timeout as duration string (default: "30s")
    #[serde(default)]
    timeout: Option<String>,
    /// If true, wait for element to be visible (not just present in DOM)
    #[serde(default)]
    visible: bool,
}

pub struct BrowserWaitForSelectorTool;

#[async_trait]
impl Tool for BrowserWaitForSelectorTool {
    fn defer_loading(&self) -> bool {
        // deferred on discovery-capable routes: most transcripts never use the browser
        true
    }

    fn foreground_execution(&self) -> crate::ForegroundExecution {
        crate::ForegroundExecution::Concurrent
    }

    fn name(&self) -> &'static str {
        "browser_wait_for_selector"
    }

    fn description(&self) -> String {
        "Poll until a CSS selector appears in (or becomes visible in) the DOM. Use after navigation or interactions that trigger async content. Prefer this over manually polling with browser_eval. Set visible:true when the element may be in the DOM but hidden.".to_string()
    }

    fn input_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "selector": {
                    "type": "string",
                    "description": "CSS selector to wait for"
                },
                "timeout": {
                    "type": "string",
                    "description": "Timeout as a duration string (default: 30s). Examples: '5s', '1m', '500ms'"
                },
                "visible": {
                    "type": "boolean",
                    "description": "If true, wait for element to be visible, not just in DOM (default: false)"
                }
            },
            "required": ["selector"]
        })
    }

    async fn run(&self, input: Value, ctx: ToolContext) -> ToolOutput {
        Self::run_browser(input, &ctx).await
    }
}

impl BrowserWaitForSelectorTool {
    pub(super) async fn run_browser(
        input: Value,
        access: &(impl super::BrowserAccess + ?Sized),
    ) -> ToolOutput {
        let input: WaitForSelectorInput = match serde_json::from_value(input) {
            Ok(i) => i,
            Err(e) => return ToolOutput::error(format!("Invalid input: {e}")),
        };

        let timeout = input
            .timeout
            .as_deref()
            .and_then(parse_duration)
            .unwrap_or(Duration::from_secs(30));

        // Get browser session
        let session: Arc<RwLock<BrowserSession>> = match access.browser().await {
            Ok(s) => s,
            Err(e) => return ToolOutput::error(format!("Failed to get browser: {e}")),
        };

        let guard = session.read().await;

        // Build the JavaScript to check for the element
        let check_script = if input.visible {
            format!(
                r"(() => {{
                    const el = document.querySelector({selector});
                    if (!el) return false;
                    const style = window.getComputedStyle(el);
                    return style.display !== 'none' && 
                           style.visibility !== 'hidden' && 
                           style.opacity !== '0' &&
                           el.offsetParent !== null;
                }})()",
                selector = serde_json::to_string(&input.selector).unwrap()
            )
        } else {
            format!(
                "document.querySelector({}) !== null",
                serde_json::to_string(&input.selector).unwrap()
            )
        };

        let poll_interval = Duration::from_millis(100);
        let start = phoenix_time::Instant::now();

        loop {
            // Check if element exists/is visible
            match operation_phase(
                BrowserOperationPhase::WaitForSelector,
                timeout.saturating_sub(start.elapsed()),
                guard.page.evaluate(check_script.clone()),
            )
            .await
            {
                Ok(Ok(result)) => {
                    if let Ok(found) = result.into_value::<bool>() {
                        if found {
                            let elapsed = start.elapsed();
                            return ToolOutput::success(format!(
                                "Element '{}' found after {:.1}s",
                                input.selector,
                                elapsed.as_secs_f64()
                            ));
                        }
                    }
                }
                Ok(Err(e)) => {
                    // Check if it's a selector syntax error
                    let err_str = e.to_string();
                    if err_str.contains("SyntaxError")
                        || err_str.contains("is not a valid selector")
                    {
                        return ToolOutput::error(format!(
                            "Invalid selector '{}': {}",
                            input.selector, e
                        ));
                    }
                    // Other errors might be transient, continue polling
                }
                Err(_) => {
                    return ToolOutput::error(format!(
                        "Browser selector wait helper timed out after {timeout:?}: element '{}' not found{}",
                        input.selector,
                        if input.visible { " or not visible" } else { "" }
                    ));
                }
            }

            // Check timeout
            if start.elapsed() >= timeout {
                return ToolOutput::error(format!(
                    "Timeout after {:?}: element '{}' not found{}",
                    timeout,
                    input.selector,
                    if input.visible { " or not visible" } else { "" }
                ));
            }

            // Wait before next poll
            phoenix_time::timer::sleep(poll_interval).await;
        }
    }
}

// ============================================================================
// browser_click (TDD)
// ============================================================================

#[derive(Debug, Deserialize)]
struct ClickInput {
    #[serde(flatten)]
    target: BrowserTarget,
    /// If true, wait for element to appear before clicking (default: false)
    #[serde(default)]
    wait: bool,
    /// Timeout for waiting (default: "30s")
    #[serde(default)]
    timeout: Option<String>,
}

pub struct BrowserClickTool;

#[async_trait]
impl Tool for BrowserClickTool {
    fn defer_loading(&self) -> bool {
        // deferred on discovery-capable routes: most transcripts never use the browser
        true
    }

    fn foreground_execution(&self) -> crate::ForegroundExecution {
        crate::ForegroundExecution::Concurrent
    }

    fn name(&self) -> &'static str {
        "browser_click"
    }

    fn description(&self) -> String {
        "Click using CDP mouse events. Provide exactly one of selector (CSS) or ref (from browser_snapshot). Set wait:true to wait for a selector. A stale ref requires a new snapshot and is never retargeted.".to_string()
    }

    fn input_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "selector": {
                    "type": "string",
                    "description": "CSS selector for the element to click"
                },
                "ref": {"type":"string", "description":"Opaque element ref from browser_snapshot; alternative to selector."},
                "wait": {
                    "type": "boolean",
                    "description": "If true, wait for element to appear before clicking (default: false)"
                },
                "timeout": {
                    "type": "string",
                    "description": "Timeout for waiting (default: 30s)"
                }
            }
        })
    }

    async fn run(&self, input: Value, ctx: ToolContext) -> ToolOutput {
        Self::run_browser(input, &ctx).await
    }
}

impl BrowserClickTool {
    pub(super) async fn run_browser(
        input: Value,
        access: &(impl super::BrowserAccess + ?Sized),
    ) -> ToolOutput {
        let input: ClickInput = match serde_json::from_value(input) {
            Ok(i) => i,
            Err(e) => return ToolOutput::error(format!("Invalid input: {e}")),
        };

        let timeout = input
            .timeout
            .as_deref()
            .and_then(parse_duration)
            .unwrap_or(Duration::from_secs(30));

        // Get browser session
        let session: Arc<RwLock<BrowserSession>> = match access.browser().await {
            Ok(s) => s,
            Err(e) => return ToolOutput::error(format!("Failed to get browser: {e}")),
        };

        let mut guard = session.write().await;
        guard.last_activity = phoenix_time::Instant::now();
        let selector = match &input.target {
            BrowserTarget::Selector(selector) => selector,
            BrowserTarget::Reference(reference) => {
                let result =
                    phoenix_time::timer::timeout(timeout, guard.click_reference(reference)).await;
                guard.last_activity = phoenix_time::Instant::now();
                return match result {
                    Ok(Ok(())) => ToolOutput::success(format!("Clicked {reference}")),
                    Ok(Err(error)) => ToolOutput::error(error.to_string()),
                    Err(_) => ToolOutput::error(format!(
                        "Reference click timed out after {timeout:?}; the click may already have happened. Inspect page state before retrying; do not blindly replay the click. Take a new browser_snapshot for fresh refs."
                    )),
                };
            }
        };

        let _input = guard.lock_native_input().await;
        // Optionally wait for element
        if input.wait {
            let check_script = format!(
                "document.querySelector({}) !== null",
                serde_json::to_string(selector).unwrap()
            );
            let poll_interval = Duration::from_millis(100);
            let start = phoenix_time::Instant::now();

            loop {
                match operation_phase(
                    BrowserOperationPhase::WaitForSelector,
                    timeout.saturating_sub(start.elapsed()),
                    guard.page.evaluate(check_script.clone()),
                )
                .await
                {
                    Ok(Ok(result)) => {
                        if let Ok(true) = result.into_value::<bool>() {
                            break;
                        }
                    }
                    Err(_) => {
                        return ToolOutput::error(format!(
                            "Browser selector wait helper timed out after {timeout:?} waiting for element '{selector}'"
                        ));
                    }
                    _ => {}
                }
                if start.elapsed() >= timeout {
                    return ToolOutput::error(format!("Timeout waiting for element '{selector}'"));
                }
                phoenix_time::timer::sleep(poll_interval).await;
            }
        }

        // Find the element
        let element = match guard.page.find_element(selector).await {
            Ok(el) => el,
            Err(e) => {
                return ToolOutput::error(format!("Could not find element '{selector}': {e}"));
            }
        };

        // Click using CDP (works with React, Vue, etc.)
        match element.click().await {
            Ok(_) => ToolOutput::success(format!("Clicked element '{selector}'")),
            Err(e) => ToolOutput::error(format!("Click failed: {e}")),
        }
    }
}

// ============================================================================
// browser_type (TDD)
// ============================================================================

#[derive(Debug, Deserialize)]
struct TypeInput {
    #[serde(flatten)]
    target: BrowserTarget,
    /// Text to type
    text: String,
    /// If true, clear existing text before typing (default: false)
    #[serde(default)]
    clear: bool,
    /// Timeout (default: "30s")
    #[serde(default)]
    timeout: Option<String>,
}

pub struct BrowserTypeTool;

async fn focus_element_until(
    page: &chromiumoxide::Page,
    selector: &str,
    deadline: phoenix_time::Instant,
) -> Result<chromiumoxide::element::Element, String> {
    let selector_json = serde_json::to_string(selector).unwrap();
    match operation_phase(
        BrowserOperationPhase::TypeFocus,
        deadline.saturating_duration_since(phoenix_time::Instant::now()),
        async {
            let element = page
                .find_element(selector)
                .await
                .map_err(|error| format!("Could not find element '{selector}': {error}"))?;
            element
                .click()
                .await
                .map_err(|error| format!("Failed to focus element: {error}"))?;
            loop {
                let result = page
                    .evaluate(format!(
                        "document.activeElement === document.querySelector({selector_json})"
                    ))
                    .await
                    .map_err(|error| format!("Failed to verify element focus: {error}"))?;
                if result.into_value::<bool>().unwrap_or(false) {
                    return Ok::<_, String>(element);
                }
                tokio::task::yield_now().await;
            }
        },
    )
    .await
    {
        Ok(result) => result,
        Err(message) => Err(message),
    }
}

#[async_trait]
impl Tool for BrowserTypeTool {
    fn defer_loading(&self) -> bool {
        // deferred on discovery-capable routes: most transcripts never use the browser
        true
    }

    fn foreground_execution(&self) -> crate::ForegroundExecution {
        crate::ForegroundExecution::Concurrent
    }

    fn name(&self) -> &'static str {
        "browser_type"
    }

    fn description(&self) -> String {
        "Type text using CDP keyboard input. Provide exactly one of selector (CSS) or ref (from browser_snapshot). Set clear:true to replace existing text instead of appending. Stale refs require a new snapshot.".to_string()
    }

    fn input_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "selector": {
                    "type": "string",
                    "description": "CSS selector for the input element"
                },
                "ref": {"type":"string", "description":"Opaque element ref from browser_snapshot; alternative to selector."},
                "text": {
                    "type": "string",
                    "description": "Text to type into the element"
                },
                "clear": {
                    "type": "boolean",
                    "description": "If true, clear existing text before typing (default: false)"
                },
                "timeout": {
                    "type": "string",
                    "description": "Timeout (default: 30s)"
                }
            },
            "required": ["text"]
        })
    }

    async fn run(&self, input: Value, ctx: ToolContext) -> ToolOutput {
        Self::run_browser(input, &ctx).await
    }
}

impl BrowserTypeTool {
    pub(super) async fn run_browser(
        input: Value,
        access: &(impl super::BrowserAccess + ?Sized),
    ) -> ToolOutput {
        let input: TypeInput = match serde_json::from_value(input) {
            Ok(i) => i,
            Err(e) => return ToolOutput::error(format!("Invalid input: {e}")),
        };

        let timeout = input
            .timeout
            .as_deref()
            .and_then(parse_duration)
            .unwrap_or(Duration::from_secs(30));

        // Get browser session
        let session: Arc<RwLock<BrowserSession>> = match access.browser().await {
            Ok(s) => s,
            Err(e) => return ToolOutput::error(format!("Failed to get browser: {e}")),
        };

        let mut guard = session.write().await;
        guard.last_activity = phoenix_time::Instant::now();
        let selector = match &input.target {
            BrowserTarget::Selector(selector) => selector,
            BrowserTarget::Reference(reference) => {
                let result = phoenix_time::timer::timeout(
                    timeout,
                    guard.type_reference(reference, &input.text, input.clear),
                )
                .await;
                guard.last_activity = phoenix_time::Instant::now();
                return match result {
                    Ok(Ok(())) => ToolOutput::success(format!(
                        "Typed {} characters into {reference}",
                        input.text.len()
                    )),
                    Ok(Err(error)) => ToolOutput::error(error.to_string()),
                    Err(_) => ToolOutput::error(format!(
                        "Reference typing timed out after {timeout:?}; focus, clearing, and partial text insertion may already have happened. Inspect the actual field value before retrying; do not append the full text blindly. Take a new browser_snapshot for fresh refs."
                    )),
                };
            }
        };
        let _input = guard.lock_native_input().await;
        type_selector(&guard.page, selector, &input.text, input.clear, timeout).await
    }
}

async fn type_selector(
    page: &chromiumoxide::Page,
    selector: &str,
    text: &str,
    clear: bool,
    timeout: Duration,
) -> ToolOutput {
    let Some(deadline) = checked_deadline(timeout) else {
        return ToolOutput::error("Invalid timeout: duration exceeds the supported deadline range");
    };

    let selector_json = serde_json::to_string(selector).unwrap();
    let element = match focus_element_until(page, selector, deadline).await {
        Ok(element) => element,
        Err(message) => return ToolOutput::error(message),
    };

    // Clear existing text if requested
    if clear {
        match operation_phase(
            BrowserOperationPhase::TypeClear,
            deadline.saturating_duration_since(phoenix_time::Instant::now()),
            page.evaluate(format!("document.querySelector({selector_json}).select()")),
        )
        .await
        {
            Ok(Ok(_)) => {}
            Ok(Err(error)) => {
                return ToolOutput::error(format!("Failed to select text: {error}"));
            }
            Err(message) => return ToolOutput::error(message),
        }
        match operation_phase(
            BrowserOperationPhase::TypeClear,
            deadline.saturating_duration_since(phoenix_time::Instant::now()),
            element.press_key("Backspace"),
        )
        .await
        {
            Ok(Ok(_)) => {}
            Ok(Err(error)) => {
                return ToolOutput::error(format!("Failed to clear text: {error}"));
            }
            Err(message) => return ToolOutput::error(message),
        }
    }

    // Type the text using CDP keyboard events
    // Handle newlines specially since type_str doesn't support them
    let parts: Vec<&str> = text.split('\n').collect();
    for (i, part) in parts.iter().enumerate() {
        // Type the text part
        if !part.is_empty() {
            match operation_phase(
                BrowserOperationPhase::TypeInput,
                deadline.saturating_duration_since(phoenix_time::Instant::now()),
                element.type_str(part),
            )
            .await
            {
                Ok(Ok(_)) => {}
                Ok(Err(error)) => {
                    return ToolOutput::error(format!("Type failed: {error}"));
                }
                Err(message) => return ToolOutput::error(message),
            }
        }
        // Add Enter between parts (not after last)
        if i < parts.len() - 1 {
            match operation_phase(
                BrowserOperationPhase::TypeInput,
                deadline.saturating_duration_since(phoenix_time::Instant::now()),
                element.press_key("Enter"),
            )
            .await
            {
                Ok(Ok(_)) => {}
                Ok(Err(error)) => {
                    return ToolOutput::error(format!("Failed to press Enter: {error}"));
                }
                Err(message) => return ToolOutput::error(message),
            }
        }
    }

    ToolOutput::success(format!(
        "Typed {} characters into '{}'",
        text.len(),
        selector
    ))
}

// ============================================================================
// browser_key_press
// ============================================================================

#[derive(Debug, serde::Deserialize, Default, PartialEq)]
#[serde(rename_all = "lowercase")]
enum KeyPressMethod {
    /// CDP Input.dispatchKeyEvent — isTrusted=true, but Chrome intercepts
    /// browser-native shortcuts (Ctrl+P, Ctrl+W, Ctrl+T) before the page sees them.
    #[default]
    Cdp,
    /// JavaScript `new KeyboardEvent()` — reaches the page even for browser-intercepted
    /// shortcuts, but `isTrusted=false` (rarely checked by app code).
    Js,
}

#[derive(Debug, serde::Deserialize)]
struct KeyPressInput {
    key: String,
    #[serde(default)]
    modifiers: Vec<String>,
    #[serde(default)]
    method: KeyPressMethod,
}

/// Map a key name to (`key`, `code`, `windows_virtual_key_code`).
/// Returns `None` for unrecognised keys.
fn key_info(key: &str) -> Option<(String, String, i64)> {
    // Helper to convert static strings for named keys.
    fn named(k: &'static str, c: &'static str, vk: i64) -> (String, String, i64) {
        (k.to_string(), c.to_string(), vk)
    }

    match key {
        // Navigation / editing
        "Escape" => Some(named("Escape", "Escape", 27)),
        "Enter" => Some(named("Enter", "Enter", 13)),
        "Tab" => Some(named("Tab", "Tab", 9)),
        "Backspace" => Some(named("Backspace", "Backspace", 8)),
        "Delete" => Some(named("Delete", "Delete", 46)),
        "Home" => Some(named("Home", "Home", 36)),
        "End" => Some(named("End", "End", 35)),
        "PageUp" => Some(named("PageUp", "PageUp", 33)),
        "PageDown" => Some(named("PageDown", "PageDown", 34)),
        "ArrowUp" => Some(named("ArrowUp", "ArrowUp", 38)),
        "ArrowDown" => Some(named("ArrowDown", "ArrowDown", 40)),
        "ArrowLeft" => Some(named("ArrowLeft", "ArrowLeft", 37)),
        "ArrowRight" => Some(named("ArrowRight", "ArrowRight", 39)),
        // Function keys
        "F1" => Some(named("F1", "F1", 112)),
        "F2" => Some(named("F2", "F2", 113)),
        "F3" => Some(named("F3", "F3", 114)),
        "F4" => Some(named("F4", "F4", 115)),
        "F5" => Some(named("F5", "F5", 116)),
        "F6" => Some(named("F6", "F6", 117)),
        "F7" => Some(named("F7", "F7", 118)),
        "F8" => Some(named("F8", "F8", 119)),
        "F9" => Some(named("F9", "F9", 120)),
        "F10" => Some(named("F10", "F10", 121)),
        "F11" => Some(named("F11", "F11", 122)),
        "F12" => Some(named("F12", "F12", 123)),
        // Single printable chars: compute key and code from the character itself.
        c if c.len() == 1 => {
            let ch = c.chars().next().unwrap();
            match ch {
                'a'..='z' => {
                    let vk = ch as i64 - 'a' as i64 + 65; // VK codes use uppercase: A=65
                    let upper = ch.to_ascii_uppercase();
                    Some((c.to_string(), format!("Key{upper}"), vk))
                }
                'A'..='Z' => {
                    let vk = ch as i64 - 'A' as i64 + 65;
                    Some((c.to_string(), format!("Key{ch}"), vk))
                }
                '0'..='9' => {
                    let vk = ch as i64 - '0' as i64 + 48;
                    Some((c.to_string(), format!("Digit{ch}"), vk))
                }
                _ => None,
            }
        }
        _ => None,
    }
}

/// Compute modifier bitmask: Alt=1, Ctrl=2, Meta=4, Shift=8
fn modifier_mask(modifiers: &[String]) -> i64 {
    let mut mask = 0i64;
    for m in modifiers {
        match m.to_lowercase().as_str() {
            "alt" => mask |= 1,
            "ctrl" | "control" => mask |= 2,
            "meta" | "cmd" | "command" => mask |= 4,
            "shift" => mask |= 8,
            _ => {}
        }
    }
    mask
}

pub struct BrowserKeyPressTool;

#[async_trait::async_trait]
impl Tool for BrowserKeyPressTool {
    fn defer_loading(&self) -> bool {
        // deferred on discovery-capable routes: most transcripts never use the browser
        true
    }

    fn foreground_execution(&self) -> crate::ForegroundExecution {
        crate::ForegroundExecution::Concurrent
    }

    fn name(&self) -> &'static str {
        "browser_key_press"
    }

    fn description(&self) -> String {
        "Send a key chord (key + optional modifiers) to the page using CDP-level keyboard events. \
         Use for non-printable keys and modifier shortcuts that browser_type cannot send: \
         Escape, Enter, ArrowUp/Down, Tab, F1-F12, Ctrl+K, Meta+K, etc. \
         Events target the focused element and bubble normally, so window/document \
         capture listeners receive them. \
         method=\"cdp\" (default): isTrusted=true but Chrome intercepts browser-native \
         shortcuts (Ctrl+P=print, Ctrl+W=close tab, Ctrl+T=new tab) before the page sees them. \
         Fires separate keydown events for each modifier and the key (e.g. Ctrl+P fires two events). \
         method=\"js\": dispatches via JavaScript KeyboardEvent so the page receives even \
         browser-intercepted shortcuts; isTrusted=false (rarely checked by app code). \
         Fires a single synthetic event with modifier flags set (e.g. ctrlKey=true)."
            .to_string()
    }

    fn input_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "key": {
                    "type": "string",
                    "description": "Key to press. Named keys: Escape, Enter, Tab, Backspace, Delete, Home, End, PageUp, PageDown, ArrowUp, ArrowDown, ArrowLeft, ArrowRight, F1-F12. Single chars: a-z, 0-9."
                },
                "modifiers": {
                    "type": "array",
                    "items": { "type": "string" },
                    "description": "Modifier keys to hold: ctrl, shift, alt, meta. Example: [\"ctrl\"] for Ctrl+P."
                },
                "method": {
                    "type": "string",
                    "enum": ["cdp", "js"],
                    "description": "How to dispatch the key event. \"cdp\" (default): CDP hardware simulation, isTrusted=true, fires separate events per modifier key, but Chrome intercepts Ctrl+P/Ctrl+W/Ctrl+T before the page sees them. \"js\": single synthetic KeyboardEvent with modifier flags set, reaches the page even for browser-intercepted shortcuts, isTrusted=false."
                }
            },
            "required": ["key"]
        })
    }

    async fn run(&self, input: Value, ctx: ToolContext) -> ToolOutput {
        Self::run_browser(input, &ctx).await
    }
}

impl BrowserKeyPressTool {
    pub(super) async fn run_browser(
        input: Value,
        access: &(impl super::BrowserAccess + ?Sized),
    ) -> ToolOutput {
        let input: KeyPressInput = match serde_json::from_value(input) {
            Ok(i) => i,
            Err(e) => return ToolOutput::error(format!("Invalid input: {e}")),
        };

        // Resolve key name, code, and virtual key code.
        let key_str = input.key.as_str();
        let (key_name, code, vk): (String, String, i64) = match key_info(key_str) {
            Some(info) => info,
            None => {
                return ToolOutput::error(format!(
                    "Unknown key '{}'. Supported: Escape, Enter, Tab, Backspace, Delete, \
                     Home, End, PageUp, PageDown, ArrowUp/Down/Left/Right, F1-F12, a-z, 0-9",
                    input.key
                ));
            }
        };

        let modifiers = modifier_mask(&input.modifiers);
        let mod_opt = if modifiers != 0 {
            Some(modifiers)
        } else {
            None
        };

        let session = match access.browser().await {
            Ok(s) => s,
            Err(e) => return ToolOutput::error(format!("Failed to get browser: {e}")),
        };
        let guard = session.read().await;

        let _input = guard.lock_native_input().await;
        let chord = if input.modifiers.is_empty() {
            input.key.clone()
        } else {
            format!("{},{}", input.modifiers.join("+"), input.key)
        };

        match input.method {
            KeyPressMethod::Js => {
                // Dispatch via JavaScript KeyboardEvent — bypasses Chrome's browser-level
                // shortcut interception (Ctrl+P=print, etc.) at the cost of isTrusted=false.
                let ctrl = input
                    .modifiers
                    .iter()
                    .any(|m| m == "ctrl" || m == "control");
                let shift = input.modifiers.iter().any(|m| m == "shift");
                let alt = input.modifiers.iter().any(|m| m == "alt");
                let meta = input
                    .modifiers
                    .iter()
                    .any(|m| m == "meta" || m == "cmd" || m == "command");

                let js = format!(
                    "(function() {{\
  var opts = {{key:{key_name:?}, code:{code:?}, ctrlKey:{ctrl}, shiftKey:{shift}, altKey:{alt}, metaKey:{meta}, bubbles:true, cancelable:true, composed:true}};\
  var down = new KeyboardEvent('keydown', opts);\
  var up   = new KeyboardEvent('keyup',   opts);\
  window.dispatchEvent(down);\
  window.dispatchEvent(up);\
  return 'ok';\
}})()"
                );

                match guard.page.evaluate(js).await {
                    Ok(_) => ToolOutput::success(format!("Pressed {chord} [js]")),
                    Err(e) => ToolOutput::error(format!("JS dispatch failed: {e}")),
                }
            }

            KeyPressMethod::Cdp => {
                dispatch_key_cdp(&guard.page, &key_name, &code, key_str, vk, mod_opt, &chord).await
            }
        }
    }
}

/// Send rawKeyDown + optional keypress (for printable chars) + keyUp via CDP.
async fn dispatch_key_cdp(
    page: &chromiumoxide::Page,
    key: &str,
    code: &str,
    key_str: &str,
    vk: i64,
    mod_opt: Option<i64>,
    chord: &str,
) -> ToolOutput {
    use chromiumoxide::cdp::browser_protocol::input::{
        DispatchKeyEventParams, DispatchKeyEventType,
    };

    let is_printable =
        key_str.len() == 1 && key_str.chars().next().is_some_and(|c| !c.is_control());

    let mut keydown = DispatchKeyEventParams::builder()
        .r#type(DispatchKeyEventType::RawKeyDown)
        .key(key.to_string())
        .code(code.to_string())
        .windows_virtual_key_code(vk);
    if let Some(m) = mod_opt {
        keydown = keydown.modifiers(m);
    }
    let keydown = match keydown.build() {
        Ok(p) => p,
        Err(e) => return ToolOutput::error(format!("Failed to build key event: {e}")),
    };
    if let Err(e) = page.execute(keydown).await {
        return ToolOutput::error(format!("Failed to dispatch keydown: {e}"));
    }

    if is_printable {
        let mut kp = DispatchKeyEventParams::builder()
            .r#type(DispatchKeyEventType::KeyDown)
            .key(key.to_string())
            .code(code.to_string())
            .text(key_str.to_string())
            .windows_virtual_key_code(vk);
        if let Some(m) = mod_opt {
            kp = kp.modifiers(m);
        }
        let kp = match kp.build() {
            Ok(p) => p,
            Err(e) => return ToolOutput::error(format!("Failed to build keypress: {e}")),
        };
        if let Err(e) = page.execute(kp).await {
            return ToolOutput::error(format!("Failed to dispatch keypress: {e}"));
        }
    }

    let mut keyup = DispatchKeyEventParams::builder()
        .r#type(DispatchKeyEventType::KeyUp)
        .key(key.to_string())
        .code(code.to_string())
        .windows_virtual_key_code(vk);
    if let Some(m) = mod_opt {
        keyup = keyup.modifiers(m);
    }
    let keyup = match keyup.build() {
        Ok(p) => p,
        Err(e) => return ToolOutput::error(format!("Failed to build key event: {e}")),
    };
    if let Err(e) = page.execute(keyup).await {
        return ToolOutput::error(format!("Failed to dispatch keyup: {e}"));
    }

    ToolOutput::success(format!("Pressed {chord} [cdp]"))
}

#[cfg(test)]
mod phase_tests {
    use super::*;

    #[test]
    fn evaluation_errors_are_concise_and_keep_full_browser_context() {
        let details: ExceptionDetails = serde_json::from_value(json!({
            "exceptionId":1,"text":"Uncaught","lineNumber":0,"columnNumber":6,
            "exception":{"type":"object","subtype":"error","className":"TypeError","value":{},"description":"TypeError: first line\nsecond line\n    at fail (http://example.test/app.js:5:9)"},
            "stackTrace":{"callFrames":[{"functionName":"fail","scriptId":"1","url":"http://example.test/app.js","lineNumber":4,"columnNumber":8}]}
        })).unwrap();
        let error = BrowserEvaluationError::Javascript(Box::new(details.clone()));
        assert_eq!(
            error.to_string(),
            "JavaScript error: TypeError: first line second line (http://example.test/app.js:5:9)"
        );
        let output = error.into_tool_output();
        assert_eq!(output.display_data(), Some(&json!(details)));
        assert!(!output.output().contains("ExceptionDetails"));
        let mut long = details.clone();
        long.exception.as_mut().unwrap().description = Some(format!(
            "Error: {}\nsecond line\n    at fail",
            "界".repeat(1000)
        ));
        long.stack_trace.as_mut().unwrap().call_frames[0].url =
            format!("data:text/javascript,{}", "界".repeat(1000));
        let error = BrowserEvaluationError::Javascript(Box::new(long.clone()));
        let summary = error.to_string();
        assert!(summary.len() < 500, "{summary}");
        assert!(summary.contains('…'));
        assert!(!summary.contains('\n'));
        assert_eq!(error.into_tool_output().display_data(), Some(&json!(long)));
        let mut primitive = details;
        primitive.stack_trace = None;
        primitive.exception = Some(
            serde_json::from_value(json!({"type":"object","subtype":"null","value":null})).unwrap(),
        );
        assert_eq!(
            BrowserEvaluationError::Javascript(Box::new(primitive)).to_string(),
            "JavaScript error: null (<eval>:1:7)"
        );
        let message =
            BrowserEvaluationError::Message("existing transport error".into()).into_tool_output();
        assert_eq!(message.output(), "existing transport error");
        assert!(message.display_data().is_none());
    }

    #[test]
    fn typing_deadline_rejects_unrepresentable_duration() {
        assert!(checked_deadline(Duration::from_secs(30)).is_some());
        assert!(checked_deadline(Duration::MAX).is_none());
    }

    #[tokio::test]
    async fn operation_phase_preserves_success_error_and_phase_timeout() {
        let value = operation_phase(
            BrowserOperationPhase::Navigation,
            Duration::from_secs(5),
            async { Ok::<_, &str>(42) },
        )
        .await
        .expect("phase completes")
        .expect("operation succeeds");
        assert_eq!(value, 42);

        let error = operation_phase(
            BrowserOperationPhase::Resize,
            Duration::from_secs(5),
            async { Err::<(), _>("CDP rejected resize") },
        )
        .await
        .expect("phase completes")
        .expect_err("operation error is preserved");
        assert_eq!(error, "CDP rejected resize");

        let timeout = operation_phase(
            BrowserOperationPhase::Evaluation,
            Duration::ZERO,
            std::future::pending::<()>(),
        )
        .await
        .expect_err("pending operation times out");
        assert!(timeout.contains("JavaScript evaluation"));
        assert!(timeout.contains("0ns"));
    }
}
