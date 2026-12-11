//! Stdio MCP transport: a child process exchanging JSON-RPC 2.0 over its
//! stdin/stdout (REQ-MCP-003).

use crate::{McpTransport, ServerMessageSink, TransportError};
use async_trait::async_trait;
use serde_json::Value;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, BufWriter};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};
use tokio::sync::{Mutex, RwLock};

const SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(5);

/// Server command with the shared passthrough environment plus the server's
/// configured `env`, never the Phoenix server environment (REQ-MCP-021).
fn server_command(command: &str, args: &[String], env: &HashMap<String, String>) -> Command {
    let mut cmd = Command::new(command);
    cmd.args(args)
        .env_clear()
        .envs(phoenix_core::child_env::child_env(&[]))
        .envs(env);
    cmd
}

/// Stdio transport: a child process exchanging JSON-RPC 2.0 over its
/// stdin/stdout (REQ-MCP-003).
pub struct StdioTransport {
    name: String,
    child: Mutex<Child>,
    /// Locked together with `stdout` for request-response serialization.
    stdin: Mutex<BufWriter<ChildStdin>>,
    stdout: Mutex<BufReader<ChildStdout>>,
    next_id: AtomicU64,
    /// Set synchronously when a request future is abandoned. Queued requests
    /// check this after acquiring serialization locks and refuse to touch the
    /// stream until the manager replaces the transport.
    invalidated: AtomicBool,
    /// Handle to the stderr drain task -- aborted on shutdown.
    stderr_task: Mutex<Option<tokio::task::JoinHandle<()>>>,
}

impl StdioTransport {
    /// Spawn the child process with stdin/stdout piped.
    ///
    /// # Errors
    /// Returns a display string when the child process cannot be spawned.
    #[allow(clippy::unused_async)] // async block inside spawns a task; keeping async for API consistency
    pub async fn spawn(
        name: &str,
        command: &str,
        args: &[String],
        env: &HashMap<String, String>,
        pending_oauth_urls: Arc<RwLock<HashMap<String, String>>>,
    ) -> Result<Self, String> {
        let mut cmd = server_command(command, args, env);
        cmd.stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .kill_on_drop(true);

        let mut child = cmd
            .spawn()
            .map_err(|e| format!("Failed to spawn MCP server '{name}': {e}"))?;

        let child_stdin = child
            .stdin
            .take()
            .ok_or_else(|| format!("MCP server '{name}': stdin not captured"))?;
        let child_stdout = child
            .stdout
            .take()
            .ok_or_else(|| format!("MCP server '{name}': stdout not captured"))?;

        // Drain stderr to debug logs so the child doesn't block on a full pipe.
        // Lines containing URLs are surfaced at warn and stored as pending OAuth
        // URLs so the UI can display a clickable auth link.
        let stderr_task = child.stderr.take().map(|stderr| {
            let server_name = name.to_string();
            let oauth_sink = Arc::clone(&pending_oauth_urls);
            tokio::spawn(async move {
                let mut reader = BufReader::new(stderr);
                let mut line = String::new();
                loop {
                    line.clear();
                    match reader.read_line(&mut line).await {
                        Ok(0) | Err(_) => break,
                        Ok(_) => {
                            let trimmed = line.trim_end();
                            if trimmed.contains("https://") {
                                tracing::warn!(
                                    server = %server_name,
                                    "MCP stderr: {trimmed}"
                                );
                                oauth_sink
                                    .write()
                                    .await
                                    .insert(server_name.clone(), trimmed.to_string());
                            } else {
                                tracing::debug!(
                                    server = %server_name,
                                    "MCP stderr: {trimmed}"
                                );
                            }
                        }
                    }
                }
            })
        });

        Ok(Self {
            name: name.to_string(),
            child: Mutex::new(child),
            stdin: Mutex::new(BufWriter::new(child_stdin)),
            stdout: Mutex::new(BufReader::new(child_stdout)),
            next_id: AtomicU64::new(1),
            invalidated: AtomicBool::new(false),
            stderr_task: Mutex::new(stderr_task),
        })
    }
}

#[async_trait]
impl McpTransport for StdioTransport {
    /// Send a JSON-RPC request and read the response with a timeout.
    ///
    /// Both stdin and stdout locks are held for the duration to serialize
    /// concurrent calls on the same server. This is intentional and
    /// stdio-specific: a proper multiplexing dispatcher (lock stdin briefly
    /// to write, then match responses by ID from a reader task) would be
    /// complex and provide little real benefit -- the MCP server is a single
    /// process that serializes work internally anyway, so parallel requests
    /// would just queue on the server side.
    async fn request(
        &self,
        method: &str,
        params: Value,
        timeout: Duration,
        sink: &dyn ServerMessageSink,
    ) -> Result<Value, TransportError> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);

        let request = serde_json::json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params,
        });

        let request_line = format!(
            "{}\n",
            serde_json::to_string(&request).map_err(|e| TransportError::Protocol(format!(
                "failed to serialize request: {e}"
            )))?
        );

        // Detect contention: if the lock is already held, another call is
        // in-flight and this one will queue behind it.
        if self.stdin.try_lock().is_err() {
            tracing::debug!(
                server = %self.name,
                method = %method,
                id = id,
                "MCP request queued behind in-flight call"
            );
        }

        // Lock both to serialize the request-response pair. See doc comment
        // above for why we don't multiplex.
        let mut stdin = self.stdin.lock().await;
        let mut stdout = self.stdout.lock().await;

        if self.invalidated.load(Ordering::Acquire) {
            return Err(TransportError::Disconnected(format!(
                "transport invalidated while waiting to send '{method}'"
            )));
        }

        let deadline = phoenix_time::timer::Instant::now() + timeout;

        // Write request.
        let write_fut = async {
            stdin
                .write_all(request_line.as_bytes())
                .await
                .map_err(|e| TransportError::Disconnected(format!("stdin write failed: {e}")))?;
            stdin
                .flush()
                .await
                .map_err(|e| TransportError::Disconnected(format!("stdin flush failed: {e}")))
        };

        phoenix_time::timer::timeout_at(deadline, write_fut)
            .await
            .map_err(|_| {
                TransportError::Timeout(format!("timed out writing request for '{method}'"))
            })??;

        // Read response -- loop to forward server-initiated messages to the sink.
        let read_fut = async {
            loop {
                let mut line = String::new();
                let bytes_read = stdout.read_line(&mut line).await.map_err(|e| {
                    // An io error on read is not crash-like; only EOF (below)
                    // and stdin write failures evidence a dead process.
                    TransportError::Protocol(format!("stdout read failed: {e}"))
                })?;

                if bytes_read == 0 {
                    return Err(TransportError::Disconnected(format!(
                        "stdout closed (process exited) while waiting for response to '{method}'"
                    )));
                }

                let parsed: Value = serde_json::from_str(line.trim()).map_err(|e| {
                    TransportError::Protocol(format!("invalid JSON from stdout: {e}"))
                })?;

                // A message carrying a `method` is server-initiated (a
                // request or a notification); responses never carry one. Its
                // id space (if any) is independent of ours -- a server `ping`
                // whose id collides with our request id is not our reply --
                // so this check must come before id correlation. Forward to
                // the protocol layer and keep waiting for the response.
                if parsed.get("method").is_some() {
                    sink.on_message(parsed);
                    continue;
                }

                // Verify the response id matches our request.
                if parsed.get("id").and_then(Value::as_u64) != Some(id) {
                    tracing::warn!(
                        server = %self.name,
                        expected_id = id,
                        got = ?parsed.get("id"),
                        "Mismatched response id, skipping"
                    );
                    continue;
                }

                // Check for JSON-RPC error.
                if let Some(error) = parsed.get("error") {
                    let message = error
                        .get("message")
                        .and_then(|v| v.as_str())
                        .unwrap_or("unknown error")
                        .to_string();
                    let code = error.get("code").and_then(Value::as_i64).unwrap_or(0);
                    return Err(TransportError::Rpc { code, message });
                }

                return parsed.get("result").cloned().ok_or_else(|| {
                    TransportError::Protocol(
                        "response missing both 'result' and 'error'".to_string(),
                    )
                });
            }
        };

        phoenix_time::timer::timeout_at(deadline, read_fut)
            .await
            .map_err(|_| {
                TransportError::Timeout(format!("timed out reading response for '{method}'"))
            })?
    }

    async fn notify(&self, notification: &Value) -> Result<(), TransportError> {
        let line = format!(
            "{}\n",
            serde_json::to_string(notification).map_err(|e| TransportError::Protocol(format!(
                "failed to serialize notification: {e}"
            )))?
        );

        let mut stdin = self.stdin.lock().await;
        stdin
            .write_all(line.as_bytes())
            .await
            .map_err(|e| TransportError::Disconnected(format!("notification write failed: {e}")))?;
        stdin
            .flush()
            .await
            .map_err(|e| TransportError::Disconnected(format!("notification flush failed: {e}")))
    }

    fn requested_protocol_version(&self) -> &'static str {
        "2024-11-05"
    }

    fn is_alive(&self) -> bool {
        // try_wait returns Ok(Some(status)) if exited, Ok(None) if still running.
        self.child
            .try_lock()
            .is_ok_and(|mut child| matches!(child.try_wait(), Ok(None)))
    }

    fn requires_reestablish_after_cancel(&self) -> bool {
        true
    }

    fn invalidate(&self) {
        self.invalidated.store(true, Ordering::Release);
    }

    async fn shutdown(&self) -> Result<(), TransportError> {
        let mut background_error = None;
        if let Some(task) = self.stderr_task.lock().await.take() {
            task.abort();
            if let Err(error) = task.await {
                if !error.is_cancelled() {
                    background_error =
                        Some(format!("stderr drain task failed during shutdown: {error}"));
                }
            }
        }

        let mut child = self.child.lock().await;
        if child
            .try_wait()
            .map_err(|error| {
                TransportError::Disconnected(format!(
                    "MCP server '{}': failed to inspect child during shutdown: {error}",
                    self.name
                ))
            })?
            .is_none()
        {
            child.start_kill().map_err(|error| {
                TransportError::Disconnected(format!(
                    "MCP server '{}': failed to terminate child during shutdown: {error}",
                    self.name
                ))
            })?;
        }

        phoenix_time::timer::timeout(SHUTDOWN_TIMEOUT, child.wait())
            .await
            .map_err(|_| {
                TransportError::Timeout(format!(
                    "MCP server '{}': child did not exit within {}s during shutdown",
                    self.name,
                    SHUTDOWN_TIMEOUT.as_secs()
                ))
            })?
            .map_err(|error| {
                TransportError::Disconnected(format!(
                    "MCP server '{}': failed waiting for child exit during shutdown: {error}",
                    self.name
                ))
            })?;
        match background_error {
            Some(error) => Err(TransportError::Disconnected(format!(
                "MCP server '{}': {error}",
                self.name
            ))),
            None => Ok(()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn stdio_servers_never_inherit_the_server_environment() {
        // The test process carries many CARGO_* variables; none may reach the server.
        assert!(std::env::vars_os().any(|(k, _)| k.to_string_lossy().starts_with("CARGO_")));
        let configured = HashMap::from([("SERVER_CONFIGURED".to_string(), "1".to_string())]);
        let output = server_command(
            "/bin/sh",
            &[
                "-c".to_string(),
                "env -0 | tr '\\0' '\\n' | cut -d= -f1".to_string(),
            ],
            &configured,
        )
        .output()
        .await
        .expect("run env");
        assert!(output.status.success());
        let expected: std::collections::BTreeSet<String> = phoenix_core::child_env::child_env(&[])
            .into_iter()
            .map(|(k, _)| k.to_string_lossy().into_owned())
            .chain(["SERVER_CONFIGURED", "PWD", "SHLVL", "_", "OLDPWD"].map(str::to_owned))
            .collect();
        let keys: Vec<&str> = std::str::from_utf8(&output.stdout)
            .expect("utf8")
            .lines()
            .filter(|key| !key.is_empty())
            .collect();
        assert!(keys.contains(&"SERVER_CONFIGURED"), "{keys:?}");
        for key in keys {
            assert!(
                expected.contains(key),
                "stdio server inherited unexpected variable {key}"
            );
        }
    }

    #[tokio::test]
    async fn shutdown_confirms_child_exit_and_settles_stderr_task() {
        let transport = StdioTransport::spawn(
            "sleeping",
            "/bin/sh",
            &["-c".to_string(), "sleep 30".to_string()],
            &HashMap::new(),
            Arc::new(RwLock::new(HashMap::new())),
        )
        .await
        .expect("spawn child");

        transport.shutdown().await.expect("shutdown child");

        assert!(
            transport
                .child
                .lock()
                .await
                .try_wait()
                .expect("inspect child")
                .is_some(),
            "shutdown returns only after the child exits"
        );
        assert!(
            transport.stderr_task.lock().await.is_none(),
            "shutdown consumes stderr-drain ownership"
        );
    }
}
