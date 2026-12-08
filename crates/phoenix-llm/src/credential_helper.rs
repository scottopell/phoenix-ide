//! Interactive credential helper lifecycle management.
//!
//! `CredentialHelper` manages the full lifecycle of a shell-based credential helper:
//! idle → running → valid/failed, with SSE fan-out to multiple concurrent subscribers.

use crate::registry::{CredentialSource, RejectionRecovery, RejectionTerminal};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::{mpsc, Mutex as TokioMutex};

/// Longest a single helper run may take before it is killed and settles Failed.
pub const HELPER_RUN_DEADLINE: Duration = Duration::from_mins(15);

const REFRESHED_CREDENTIAL_REJECTED: &str =
    "the provider also rejected the credential the helper produced after a rejection";

/// Events emitted by the credential helper stream.
#[derive(Debug, Clone)]
pub enum HelperEvent {
    /// An instruction line from the helper (all lines except the last).
    Line(String),
    /// Helper exited 0; credential is now cached.
    Complete,
    /// Helper exited non-zero, failed to spawn, or exceeded its run deadline.
    Error {
        exit_code: Option<i32>,
        stderr: String,
    },
}

/// Why a helper run was started, and therefore why its credential exists.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CredentialOrigin {
    /// Started by `get()` or a user-requested run.
    Ordinary,
    /// Started because the provider rejected the previous credential.
    AfterRejection,
}

#[derive(Debug)]
enum HelperInner {
    Idle,
    Running {
        origin: CredentialOrigin,
        lines_so_far: Vec<String>,
        subscribers: Vec<mpsc::Sender<HelperEvent>>,
    },
    Valid {
        credential: String,
        expires_at: Instant,
        origin: CredentialOrigin,
    },
    Failed {
        #[allow(dead_code)] // written on failure, read via Debug
        exit_code: Option<i32>,
        #[allow(dead_code)] // written on failure, read via Debug
        stderr: String,
    },
}

/// Observable status of the helper, suitable for API responses.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CredentialStatus {
    Idle,
    Running,
    Valid,
    Failed,
}

/// Manages the lifecycle of an interactive shell credential helper.
pub struct CredentialHelper {
    command: String,
    ttl: Duration,
    run_deadline: Duration,
    inner: TokioMutex<HelperInner>,
    /// Signalled when the helper task transitions out of Running (to Valid or Failed).
    settled: tokio::sync::Notify,
    /// Weak self-reference for starting runs from `&self` trait methods.
    self_ref: std::sync::OnceLock<std::sync::Weak<Self>>,
}

impl std::fmt::Debug for CredentialHelper {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CredentialHelper")
            .field("command", &"[redacted]")
            .field("ttl", &self.ttl)
            .finish_non_exhaustive()
    }
}

impl CredentialHelper {
    #[must_use]
    pub fn new(command: String, ttl: Duration) -> Arc<Self> {
        Self::with_run_deadline(command, ttl, HELPER_RUN_DEADLINE)
    }

    fn with_run_deadline(command: String, ttl: Duration, run_deadline: Duration) -> Arc<Self> {
        let this = Arc::new(Self {
            command,
            ttl,
            run_deadline,
            inner: TokioMutex::new(HelperInner::Idle),
            settled: tokio::sync::Notify::new(),
            self_ref: std::sync::OnceLock::new(),
        });
        let _ = this.self_ref.set(Arc::downgrade(&this));
        this
    }

    /// Build a helper whose runs are killed after `run_deadline` instead of
    /// [`HELPER_RUN_DEADLINE`].
    #[cfg(test)]
    #[must_use]
    pub(crate) fn new_with_run_deadline(
        command: String,
        ttl: Duration,
        run_deadline: Duration,
    ) -> Arc<Self> {
        Self::with_run_deadline(command, ttl, run_deadline)
    }

    /// Return the cached credential only when it is already valid. Does not start
    /// the helper subprocess.
    pub async fn cached_credential(&self) -> Option<String> {
        match &*self.inner.lock().await {
            HelperInner::Valid {
                credential,
                expires_at,
                ..
            } if Instant::now() < *expires_at => Some(credential.clone()),
            HelperInner::Valid { .. }
            | HelperInner::Idle
            | HelperInner::Running { .. }
            | HelperInner::Failed { .. } => None,
        }
    }

    /// Wait until the helper transitions out of Running (to Valid or Failed).
    /// Returns immediately if not currently Running.
    pub async fn wait_for_settlement(&self) {
        // Register the notification future BEFORE checking the lock.
        // If we checked first then registered, a settlement between
        // the check and the registration would be lost (TOCTOU).
        let notified = self.settled.notified();
        if !matches!(&*self.inner.lock().await, HelperInner::Running { .. }) {
            return;
        }
        notified.await;
    }

    /// Return the current observable status. An expired credential reports
    /// Idle; it stays stored so a later rejection of it still sees its origin.
    pub async fn credential_status(&self) -> CredentialStatus {
        match &*self.inner.lock().await {
            HelperInner::Running { .. } => CredentialStatus::Running,
            HelperInner::Failed { .. } => CredentialStatus::Failed,
            HelperInner::Valid { expires_at, .. } if Instant::now() < *expires_at => {
                CredentialStatus::Valid
            }
            HelperInner::Idle | HelperInner::Valid { .. } => CredentialStatus::Idle,
        }
    }

    /// Run the helper (or join an in-progress run) and return a stream of events.
    ///
    /// - Already `Valid` (not expired): returns a stream with one `Complete` event.
    /// - `Running`: replays buffered lines then streams live events.
    /// - `Idle` or `Failed`: starts a fresh run.
    pub async fn run_and_stream(
        self: Arc<Self>,
    ) -> tokio_stream::wrappers::ReceiverStream<HelperEvent> {
        let (tx, rx) = mpsc::channel::<HelperEvent>(256);

        // Snapshot replay lines while holding the lock; release before any async send.
        let replay_lines: Vec<String> = {
            let mut inner = self.inner.lock().await;

            match &mut *inner {
                HelperInner::Valid { expires_at, .. } if Instant::now() < *expires_at => {
                    let _ = tx.send(HelperEvent::Complete).await;
                    return tokio_stream::wrappers::ReceiverStream::new(rx);
                }
                HelperInner::Running {
                    lines_so_far,
                    subscribers,
                    ..
                } => {
                    // Join existing run: snapshot replay buffer, add our sender.
                    let replay = lines_so_far.clone();
                    subscribers.push(tx.clone());
                    replay
                }
                HelperInner::Valid { .. } | HelperInner::Idle | HelperInner::Failed { .. } => {
                    Self::start_run(
                        Arc::clone(&self),
                        &mut inner,
                        CredentialOrigin::Ordinary,
                        vec![tx.clone()],
                    );
                    vec![]
                }
            }
        };

        // Replay buffered lines into tx (no lock held).
        for line in replay_lines {
            let _ = tx.send(HelperEvent::Line(line)).await;
        }

        tokio_stream::wrappers::ReceiverStream::new(rx)
    }

    /// Move `inner` to Running with `origin` and spawn the helper subprocess.
    fn start_run(
        this: Arc<Self>,
        inner: &mut HelperInner,
        origin: CredentialOrigin,
        subscribers: Vec<mpsc::Sender<HelperEvent>>,
    ) {
        *inner = HelperInner::Running {
            origin,
            lines_so_far: vec![],
            subscribers,
        };
        Self::spawn_helper_task(this);
    }

    /// Start a run from a `&self` context, through the weak self-reference.
    fn start_run_from_ref(&self, inner: &mut HelperInner, origin: CredentialOrigin) {
        if let Some(this) = self.self_ref.get().and_then(std::sync::Weak::upgrade) {
            Self::start_run(this, inner, origin, vec![]);
        } else {
            tracing::warn!("credential helper dropped; cannot start a run");
        }
    }

    /// Record a non-empty instruction line and fan it out to current subscribers.
    async fn broadcast_line(&self, line: String) {
        let subs = {
            let mut inner = self.inner.lock().await;
            if let HelperInner::Running {
                lines_so_far,
                subscribers,
                ..
            } = &mut *inner
            {
                lines_so_far.push(line.clone());
                subscribers.clone()
            } else {
                vec![]
            }
        };
        for sub in subs {
            let _ = sub.send(HelperEvent::Line(line.clone())).await;
        }
    }

    /// Settle Running → Failed, wake settlement waiters, and send `Error` to subscribers.
    async fn settle_failed(&self, exit_code: Option<i32>, stderr: String) {
        let subs = {
            let mut inner = self.inner.lock().await;
            Self::drain_subscribers(
                &mut inner,
                HelperInner::Failed {
                    exit_code,
                    stderr: stderr.clone(),
                },
            )
        };
        self.settled.notify_waiters();
        for sub in subs {
            let _ = sub
                .send(HelperEvent::Error {
                    exit_code,
                    stderr: stderr.clone(),
                })
                .await;
        }
    }

    fn spawn_helper_task(this: Arc<Self>) {
        tokio::spawn(async move {
            use tokio::io::{AsyncBufReadExt, BufReader};

            let mut shell = tokio::process::Command::new("sh");
            shell
                .args(["-c", &this.command])
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::piped())
                .kill_on_drop(true);
            crate::process_group::isolate(&mut shell);
            let mut child = match shell.spawn() {
                Ok(c) => c,
                Err(e) => {
                    tracing::warn!(error = %e, "credential helper failed to spawn");
                    this.settle_failed(None, e.to_string()).await;
                    return;
                }
            };

            let stdout = child.stdout.take().expect("stdout piped");
            let stderr_handle = child.stderr.take().expect("stderr piped");

            // Stream stderr lines as HelperEvent::Line (instruction/progress output).
            // Many credential helpers write interactive instructions
            // (OIDC device URLs, codes) to stderr and reserve stdout for the token.
            let this_for_stderr = Arc::clone(&this);
            let mut stderr_task = tokio::spawn(async move {
                let mut stderr_lines = BufReader::new(stderr_handle).lines();
                let mut collected = Vec::<String>::new();
                while let Ok(Some(line)) = stderr_lines.next_line().await {
                    if line.trim().is_empty() {
                        continue;
                    }
                    collected.push(line.clone());
                    this_for_stderr.broadcast_line(line).await;
                }
                collected.join("\n")
            });

            let run = async {
                // Read stdout lines — the last non-empty line is the credential.
                let mut stdout_lines = BufReader::new(stdout).lines();
                let mut pending: Option<String> = None;
                while let Ok(Some(line)) = stdout_lines.next_line().await {
                    if line.trim().is_empty() {
                        continue;
                    }
                    if let Some(prev) = pending.replace(line) {
                        this.broadcast_line(prev).await;
                    }
                }
                let stderr_str = (&mut stderr_task).await.unwrap_or_default();
                let exit_code = child.wait().await.ok().and_then(|s| s.code());
                (pending, stderr_str, exit_code)
            };

            let Ok((pending, stderr_str, exit_code)) =
                tokio::time::timeout(this.run_deadline, run).await
            else {
                // The stderr reader can outlive the child when a grandchild
                // inherited the pipe, so it is aborted rather than awaited.
                stderr_task.abort();
                // The helper is unreaped here, so its group ID is still its own.
                drop(crate::process_group::GroupKillOnDrop::new(&child));
                if let Err(error) = child.kill().await {
                    tracing::warn!(%error, "failed to kill timed-out credential helper");
                }
                let message = format!(
                    "credential helper did not finish within {}",
                    describe_deadline(this.run_deadline)
                );
                tracing::warn!("{message}");
                this.settle_failed(None, message).await;
                return;
            };

            let (true, Some(credential)) = (exit_code == Some(0), pending) else {
                this.settle_failed(exit_code, stderr_str).await;
                return;
            };
            let subs = {
                let mut inner = this.inner.lock().await;
                let origin = match &*inner {
                    HelperInner::Running { origin, .. } => *origin,
                    other @ (HelperInner::Idle
                    | HelperInner::Valid { .. }
                    | HelperInner::Failed { .. }) => {
                        tracing::warn!(
                            state = ?std::mem::discriminant(other),
                            "credential helper settled outside Running; treating credential as refreshed after rejection"
                        );
                        CredentialOrigin::AfterRejection
                    }
                };
                Self::drain_subscribers(
                    &mut inner,
                    HelperInner::Valid {
                        credential,
                        expires_at: Instant::now() + this.ttl,
                        origin,
                    },
                )
            };
            this.settled.notify_waiters();
            for sub in subs {
                let _ = sub.send(HelperEvent::Complete).await;
            }
        });
    }

    /// Replace inner state and return the subscriber list that was held in the Running variant.
    fn drain_subscribers(
        inner: &mut HelperInner,
        new_state: HelperInner,
    ) -> Vec<mpsc::Sender<HelperEvent>> {
        let old = std::mem::replace(inner, new_state);
        if let HelperInner::Running { subscribers, .. } = old {
            subscribers
        } else {
            vec![]
        }
    }
}

/// Render a run deadline for the timeout message ("15 minutes", "250 ms").
fn describe_deadline(deadline: Duration) -> String {
    let secs = deadline.as_secs();
    if deadline.subsec_nanos() == 0 && secs >= 60 && secs.is_multiple_of(60) {
        let minutes = secs / 60;
        if minutes == 1 {
            "1 minute".to_string()
        } else {
            format!("{minutes} minutes")
        }
    } else {
        format!("{} ms", deadline.as_millis())
    }
}

#[async_trait::async_trait]
impl CredentialSource for CredentialHelper {
    /// Returns the cached credential if valid, or `None` immediately.
    /// Auto-triggers the helper subprocess if idle/failed (fire-and-forget).
    /// Never blocks -- the state machine handles waiting via `AwaitingRecovery`.
    async fn get(&self) -> Option<String> {
        let mut inner = self.inner.lock().await;
        match &*inner {
            HelperInner::Valid {
                credential,
                expires_at,
                ..
            } if Instant::now() < *expires_at => Some(credential.clone()),
            // Already running -- caller checks is_recovering().
            HelperInner::Running { .. } => None,
            HelperInner::Valid { .. } | HelperInner::Idle | HelperInner::Failed { .. } => {
                self.start_run_from_ref(&mut inner, CredentialOrigin::Ordinary);
                None
            }
        }
    }

    /// Returns true when the helper subprocess is actively running.
    async fn is_recovering(&self) -> bool {
        matches!(&*self.inner.lock().await, HelperInner::Running { .. })
    }

    async fn invalidate(&self) -> bool {
        let mut inner = self.inner.lock().await;
        if matches!(&*inner, HelperInner::Valid { expires_at, .. } if Instant::now() < *expires_at)
        {
            *inner = HelperInner::Idle;
            true
        } else {
            false
        }
    }

    async fn on_rejected(&self, rejected: &str) -> RejectionRecovery {
        let mut inner = self.inner.lock().await;
        match &*inner {
            HelperInner::Valid {
                credential,
                expires_at,
                origin,
            } if Instant::now() < *expires_at => {
                if credential != rejected {
                    return RejectionRecovery::AwaitSettlement;
                }
                match origin {
                    CredentialOrigin::Ordinary => {
                        self.start_run_from_ref(&mut inner, CredentialOrigin::AfterRejection);
                        RejectionRecovery::AwaitSettlement
                    }
                    CredentialOrigin::AfterRejection => {
                        tracing::warn!(
                            "credential helper's refreshed credential was also rejected"
                        );
                        *inner = HelperInner::Failed {
                            exit_code: None,
                            stderr: REFRESHED_CREDENTIAL_REJECTED.to_string(),
                        };
                        RejectionRecovery::Terminal(RejectionTerminal::RefreshedCredentialRejected)
                    }
                }
            }
            HelperInner::Running { .. } => RejectionRecovery::AwaitSettlement,
            HelperInner::Valid {
                credential,
                origin: CredentialOrigin::AfterRejection,
                ..
            } if credential == rejected => {
                tracing::warn!(
                    "credential helper's refreshed credential was rejected after it expired"
                );
                *inner = HelperInner::Failed {
                    exit_code: None,
                    stderr: REFRESHED_CREDENTIAL_REJECTED.to_string(),
                };
                RejectionRecovery::Terminal(RejectionTerminal::RefreshedCredentialRejected)
            }
            HelperInner::Valid { .. } | HelperInner::Idle => {
                self.start_run_from_ref(&mut inner, CredentialOrigin::AfterRejection);
                RejectionRecovery::AwaitSettlement
            }
            HelperInner::Failed { .. } => {
                RejectionRecovery::Terminal(RejectionTerminal::NotRefreshable)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::CredentialSource;
    use futures::StreamExt;
    use tokio::time::timeout;

    const TICK: Duration = Duration::from_secs(5);
    const LONG_TTL: Duration = Duration::from_hours(1);

    fn helper(cmd: &str, ttl: Duration) -> Arc<CredentialHelper> {
        CredentialHelper::new(cmd.to_string(), ttl)
    }

    /// Drain a stream up to and including its first terminal event
    /// (`Complete` or `Error`), then wait for the helper to settle out of
    /// `Running`. This composes the production primitives — `run_and_stream`
    /// for event delivery and `wait_for_settlement` for the state transition —
    /// so that post-drain assertions on `credential_status()` / `get()` are
    /// deterministic: the helper is guaranteed to have reached `Valid` or
    /// `Failed` before this returns.
    ///
    /// Tests that need to observe the intermediate `Running` state should
    /// call `run_and_stream()` directly and poll the stream, without `drain`.
    async fn drain(
        h: &CredentialHelper,
        mut s: tokio_stream::wrappers::ReceiverStream<HelperEvent>,
    ) -> Vec<HelperEvent> {
        let mut out = Vec::new();
        while let Ok(Some(ev)) = timeout(TICK, s.next()).await {
            let terminal = matches!(ev, HelperEvent::Complete | HelperEvent::Error { .. });
            out.push(ev);
            if terminal {
                break;
            }
        }
        timeout(TICK, h.wait_for_settlement())
            .await
            .expect("helper should settle within the timeout");
        out
    }

    fn lines(events: &[HelperEvent]) -> Vec<String> {
        events
            .iter()
            .filter_map(|e| match e {
                HelperEvent::Line(s) => Some(s.clone()),
                HelperEvent::Complete | HelperEvent::Error { .. } => None,
            })
            .collect()
    }

    #[tokio::test]
    async fn new_helper_starts_idle() {
        let h = helper("printf 'tok\\n'", LONG_TTL);
        assert_eq!(h.credential_status().await, CredentialStatus::Idle);
        assert!(!h.is_recovering().await);
    }

    #[tokio::test]
    async fn successful_run_streams_complete_and_caches_last_line() {
        let h = helper("printf 'tok\\n'", LONG_TTL);
        let events = drain(&h, Arc::clone(&h).run_and_stream().await).await;

        assert!(
            matches!(events.last(), Some(HelperEvent::Complete)),
            "expected terminal Complete, got {events:?}"
        );
        assert_eq!(h.credential_status().await, CredentialStatus::Valid);
        assert_eq!(h.get().await.as_deref(), Some("tok"));
    }

    #[tokio::test]
    async fn non_final_stdout_lines_become_line_events() {
        let h = helper("printf 'a\\nb\\nTOK\\n'", LONG_TTL);
        let events = drain(&h, Arc::clone(&h).run_and_stream().await).await;

        assert_eq!(lines(&events), vec!["a", "b"]);
        assert!(matches!(events.last(), Some(HelperEvent::Complete)));
        // The final non-empty stdout line is the credential, not a Line event.
        assert_eq!(h.get().await.as_deref(), Some("TOK"));
    }

    #[tokio::test]
    async fn stderr_lines_become_line_events_before_complete() {
        // Helpers commonly write instructions (device URLs, codes) to stderr
        // and reserve stdout for the token.
        let h = helper(
            "printf 'visit https://x\\n' 1>&2; printf 'TOK\\n'",
            LONG_TTL,
        );
        let events = drain(&h, Arc::clone(&h).run_and_stream().await).await;

        assert_eq!(lines(&events), vec!["visit https://x"]);
        assert!(matches!(events.last(), Some(HelperEvent::Complete)));
        assert_eq!(h.get().await.as_deref(), Some("TOK"));
    }

    #[tokio::test]
    async fn blank_lines_are_skipped() {
        let h = helper("printf '\\n\\nTOK\\n'", LONG_TTL);
        let events = drain(&h, Arc::clone(&h).run_and_stream().await).await;

        assert!(lines(&events).is_empty(), "blank lines must not stream");
        assert_eq!(h.get().await.as_deref(), Some("TOK"));
    }

    #[tokio::test]
    async fn nonzero_exit_streams_error_and_sets_failed() {
        let h = helper("printf 'boom\\n' 1>&2; exit 3", LONG_TTL);
        let events = drain(&h, Arc::clone(&h).run_and_stream().await).await;

        match events.last() {
            Some(HelperEvent::Error { exit_code, stderr }) => {
                assert_eq!(*exit_code, Some(3));
                assert!(stderr.contains("boom"), "stderr was {stderr:?}");
            }
            other => panic!("expected terminal Error, got {other:?}"),
        }
        assert_eq!(h.credential_status().await, CredentialStatus::Failed);
        assert_eq!(h.get().await, None);
    }

    #[tokio::test]
    async fn stdout_token_with_nonzero_exit_is_a_failure() {
        // A printed token does not count if the helper itself exits non-zero.
        let h = helper("printf 'tok\\n'; exit 1", LONG_TTL);
        let events = drain(&h, Arc::clone(&h).run_and_stream().await).await;

        assert!(
            matches!(
                events.last(),
                Some(HelperEvent::Error {
                    exit_code: Some(1),
                    ..
                })
            ),
            "got {events:?}"
        );
        assert_eq!(h.credential_status().await, CredentialStatus::Failed);
    }

    #[tokio::test]
    async fn cached_valid_credential_replays_complete_without_respawn() {
        let h = helper("printf 'first\\nTOK\\n'", LONG_TTL);
        let first = drain(&h, Arc::clone(&h).run_and_stream().await).await;
        assert_eq!(lines(&first), vec!["first"]);

        // Second call must short-circuit on the cached Valid state: only a
        // single Complete, no re-run (which would re-emit the "first" line).
        let second = drain(&h, Arc::clone(&h).run_and_stream().await).await;
        assert!(
            matches!(second.as_slice(), [HelperEvent::Complete]),
            "got {second:?}"
        );
    }

    #[tokio::test]
    async fn ttl_zero_expires_valid_to_idle() {
        let h = helper("printf 'TOK\\n'", Duration::ZERO);
        drain(&h, Arc::clone(&h).run_and_stream().await).await;

        // expires_at == issue instant, so any later observation is expired.
        assert_eq!(h.credential_status().await, CredentialStatus::Idle);
        assert_eq!(h.get().await, None);
    }

    #[tokio::test]
    async fn invalidate_clears_valid_then_reports_already_idle() {
        let h = helper("printf 'TOK\\n'", LONG_TTL);
        drain(&h, Arc::clone(&h).run_and_stream().await).await;

        assert!(h.invalidate().await, "first invalidate should clear Valid");
        assert_eq!(h.credential_status().await, CredentialStatus::Idle);
        assert!(!h.invalidate().await, "second invalidate is a no-op");
    }

    #[tokio::test]
    async fn wait_for_settlement_returns_immediately_when_not_running() {
        let h = helper("printf 'TOK\\n'", LONG_TTL);
        // Idle: must not block.
        timeout(TICK, h.wait_for_settlement())
            .await
            .expect("wait_for_settlement must return promptly when idle");
    }

    #[tokio::test]
    async fn wait_for_settlement_unblocks_after_run_completes() {
        let h = helper("sleep 0.2; printf 'TOK\\n'", LONG_TTL);
        // Kick off the run (fire-and-forget stream); the task keeps running.
        let _stream = Arc::clone(&h).run_and_stream().await;

        timeout(TICK, h.wait_for_settlement())
            .await
            .expect("settlement should fire within the timeout");
        assert_eq!(h.credential_status().await, CredentialStatus::Valid);
    }

    #[tokio::test]
    async fn get_auto_triggers_when_idle_and_returns_none_while_running() {
        let h = helper("sleep 0.2; printf 'TOK\\n'", LONG_TTL);

        // Idle get(): fire-and-forget spawn, immediate None.
        assert_eq!(h.get().await, None);
        assert!(h.is_recovering().await, "get() on idle must start a run");
        // While running, get() still returns None and does not double-spawn.
        assert_eq!(h.get().await, None);

        timeout(TICK, h.wait_for_settlement()).await.unwrap();
        assert_eq!(h.get().await.as_deref(), Some("TOK"));
    }

    #[tokio::test]
    async fn second_subscriber_joins_running_helper_and_replays_buffer() {
        // The helper emits an instruction, then sleeps long enough for a
        // second subscriber to attach before the token is produced.
        let h = helper(
            "printf 'instr-1\\n' 1>&2; sleep 1; printf 'TOK\\n'",
            LONG_TTL,
        );

        let mut s1 = Arc::clone(&h).run_and_stream().await;
        // Once subscriber 1 has observed the instruction line, it is provably
        // in the shared replay buffer (the buffer push and the send share the
        // same lock), so a late subscriber must replay it.
        let first = timeout(TICK, s1.next()).await.unwrap();
        assert!(matches!(first, Some(HelperEvent::Line(ref l)) if l == "instr-1"));
        assert_eq!(h.credential_status().await, CredentialStatus::Running);

        let mut s2 = Arc::clone(&h).run_and_stream().await;
        let replayed = timeout(TICK, s2.next()).await.unwrap();
        assert!(
            matches!(replayed, Some(HelperEvent::Line(ref l)) if l == "instr-1"),
            "late subscriber should replay buffered line, got {replayed:?}"
        );

        // Both subscribers converge on Complete.
        timeout(TICK, h.wait_for_settlement()).await.unwrap();
        assert_eq!(h.get().await.as_deref(), Some("TOK"));
    }

    /// A helper that prints `tok-N`, where N counts its runs, using a file in `dir`.
    fn counting_helper(dir: &std::path::Path, ttl: Duration) -> Arc<CredentialHelper> {
        let counter = dir.join("runs");
        helper(
            &format!(
                "n=$(cat '{0}' 2>/dev/null || echo 0); n=$((n+1)); echo $n > '{0}'; printf 'tok-%s\\n' $n",
                counter.display()
            ),
            ttl,
        )
    }

    fn runs(dir: &std::path::Path) -> u32 {
        std::fs::read_to_string(dir.join("runs"))
            .map_or(0, |s| s.trim().parse().expect("run counter is a number"))
    }

    async fn settle(h: &CredentialHelper) {
        timeout(TICK, h.wait_for_settlement())
            .await
            .expect("helper should settle within the timeout");
    }

    async fn origin(h: &CredentialHelper) -> Option<CredentialOrigin> {
        match &*h.inner.lock().await {
            HelperInner::Valid { origin, .. } | HelperInner::Running { origin, .. } => {
                Some(*origin)
            }
            HelperInner::Idle | HelperInner::Failed { .. } => None,
        }
    }

    const TERMINAL: RejectionRecovery =
        RejectionRecovery::Terminal(RejectionTerminal::NotRefreshable);
    const REFRESHED_REJECTED: RejectionRecovery =
        RejectionRecovery::Terminal(RejectionTerminal::RefreshedCredentialRejected);

    #[tokio::test]
    async fn rejecting_ordinary_valid_token_starts_refresh_after_rejection() {
        let dir = tempfile::tempdir().unwrap();
        let h = counting_helper(dir.path(), LONG_TTL);
        drain(&h, Arc::clone(&h).run_and_stream().await).await;
        assert_eq!(origin(&h).await, Some(CredentialOrigin::Ordinary));

        assert_eq!(
            h.on_rejected("tok-1").await,
            RejectionRecovery::AwaitSettlement
        );
        assert!(
            h.is_recovering().await,
            "rejection must start a refresh now"
        );
        assert_eq!(origin(&h).await, Some(CredentialOrigin::AfterRejection));
        settle(&h).await;

        assert_eq!(h.get().await.as_deref(), Some("tok-2"));
        assert_eq!(origin(&h).await, Some(CredentialOrigin::AfterRejection));
        assert_eq!(runs(dir.path()), 2);
    }

    #[tokio::test]
    async fn rejecting_refreshed_token_fails_terminally_without_another_run() {
        let dir = tempfile::tempdir().unwrap();
        let h = counting_helper(dir.path(), LONG_TTL);
        drain(&h, Arc::clone(&h).run_and_stream().await).await;
        h.on_rejected("tok-1").await;
        settle(&h).await;

        assert_eq!(h.on_rejected("tok-2").await, REFRESHED_REJECTED);
        assert_eq!(h.credential_status().await, CredentialStatus::Failed);
        assert!(!h.is_recovering().await);
        assert_eq!(runs(dir.path()), 2, "the loop bound must not start a run");
        let inner = h.inner.lock().await;
        match &*inner {
            HelperInner::Failed { stderr, .. } => {
                assert!(stderr.contains("also rejected"), "stderr was {stderr:?}");
            }
            other @ (HelperInner::Idle
            | HelperInner::Running { .. }
            | HelperInner::Valid { .. }) => panic!("expected Failed, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn rejecting_refreshed_token_after_it_expired_is_still_terminal() {
        let dir = tempfile::tempdir().unwrap();
        let h = counting_helper(dir.path(), Duration::ZERO);
        drain(&h, Arc::clone(&h).run_and_stream().await).await;
        h.on_rejected("tok-1").await;
        settle(&h).await;
        // tok-2 expired on arrival; status polling must not erase its origin.
        assert_eq!(h.credential_status().await, CredentialStatus::Idle);

        assert_eq!(h.on_rejected("tok-2").await, REFRESHED_REJECTED);
        assert_eq!(h.credential_status().await, CredentialStatus::Failed);
        assert_eq!(runs(dir.path()), 2, "the loop bound must not start a run");
    }

    #[tokio::test]
    async fn stale_rejection_keeps_newer_token() {
        let dir = tempfile::tempdir().unwrap();
        let h = counting_helper(dir.path(), LONG_TTL);
        drain(&h, Arc::clone(&h).run_and_stream().await).await;
        h.on_rejected("tok-1").await;
        settle(&h).await;

        // A late 401 for tok-1 arrives after tok-2 was cached.
        assert_eq!(
            h.on_rejected("tok-1").await,
            RejectionRecovery::AwaitSettlement
        );
        assert!(!h.is_recovering().await);
        assert_eq!(h.get().await.as_deref(), Some("tok-2"));
        assert_eq!(runs(dir.path()), 2);
    }

    #[tokio::test]
    async fn rejection_while_running_joins_the_run() {
        let dir = tempfile::tempdir().unwrap();
        let counter = dir.path().join("runs");
        let h = helper(
            &format!(
                "echo run >> '{}'; sleep 0.3; printf 'TOK\\n'",
                counter.display()
            ),
            LONG_TTL,
        );
        assert_eq!(h.get().await, None);
        assert!(h.is_recovering().await);

        assert_eq!(
            h.on_rejected("old").await,
            RejectionRecovery::AwaitSettlement
        );
        assert_eq!(origin(&h).await, Some(CredentialOrigin::Ordinary));
        settle(&h).await;

        assert_eq!(h.get().await.as_deref(), Some("TOK"));
        let lines = std::fs::read_to_string(&counter).unwrap();
        assert_eq!(
            lines.lines().count(),
            1,
            "rejection must not start a second run"
        );
    }

    #[tokio::test]
    async fn rejection_while_idle_starts_refresh_after_rejection() {
        let dir = tempfile::tempdir().unwrap();
        let h = counting_helper(dir.path(), LONG_TTL);

        assert_eq!(
            h.on_rejected("cleared").await,
            RejectionRecovery::AwaitSettlement
        );
        assert!(h.is_recovering().await);
        settle(&h).await;
        assert_eq!(h.get().await.as_deref(), Some("tok-1"));
        assert_eq!(origin(&h).await, Some(CredentialOrigin::AfterRejection));

        // The token obtained after the rejection is the loop bound.
        assert_eq!(h.on_rejected("tok-1").await, REFRESHED_REJECTED);
    }

    #[tokio::test]
    async fn rejection_of_expired_valid_token_counts_as_idle() {
        let dir = tempfile::tempdir().unwrap();
        let h = counting_helper(dir.path(), Duration::ZERO);
        drain(&h, Arc::clone(&h).run_and_stream().await).await;

        assert_eq!(
            h.on_rejected("tok-1").await,
            RejectionRecovery::AwaitSettlement
        );
        assert_eq!(origin(&h).await, Some(CredentialOrigin::AfterRejection));
        settle(&h).await;
        assert_eq!(runs(dir.path()), 2);
    }

    #[tokio::test]
    async fn rejection_while_failed_is_terminal() {
        let dir = tempfile::tempdir().unwrap();
        let counter = dir.path().join("runs");
        let h = helper(
            &format!("echo run >> '{}'; exit 1", counter.display()),
            LONG_TTL,
        );
        drain(&h, Arc::clone(&h).run_and_stream().await).await;
        assert_eq!(h.credential_status().await, CredentialStatus::Failed);

        assert_eq!(h.on_rejected("any").await, TERMINAL);
        assert_eq!(h.credential_status().await, CredentialStatus::Failed);
        assert!(!h.is_recovering().await);
        let lines = std::fs::read_to_string(&counter).unwrap();
        assert_eq!(lines.lines().count(), 1);
    }

    #[tokio::test]
    async fn ordinary_run_after_loop_bound_allows_one_more_refresh() {
        let dir = tempfile::tempdir().unwrap();
        let h = counting_helper(dir.path(), LONG_TTL);
        drain(&h, Arc::clone(&h).run_and_stream().await).await;
        h.on_rejected("tok-1").await;
        settle(&h).await;
        assert_eq!(h.on_rejected("tok-2").await, REFRESHED_REJECTED);

        // A user action (Retry → get()) starts an Ordinary run.
        assert_eq!(h.get().await, None);
        settle(&h).await;
        assert_eq!(h.get().await.as_deref(), Some("tok-3"));
        assert_eq!(origin(&h).await, Some(CredentialOrigin::Ordinary));
        assert_eq!(
            h.on_rejected("tok-3").await,
            RejectionRecovery::AwaitSettlement
        );
        settle(&h).await;
        assert_eq!(h.get().await.as_deref(), Some("tok-4"));
    }

    #[tokio::test]
    async fn hung_helper_is_killed_at_run_deadline_and_settles_failed() {
        let dir = tempfile::tempdir().unwrap();
        let pid_file = dir.path().join("pid");
        let h = CredentialHelper::new_with_run_deadline(
            format!(
                "echo $$ > '{}'; printf 'visit https://x\\n' 1>&2; exec sleep 30",
                pid_file.display()
            ),
            LONG_TTL,
            Duration::from_millis(300),
        );
        let events = drain(&h, Arc::clone(&h).run_and_stream().await).await;

        assert_eq!(lines(&events), vec!["visit https://x"]);
        match events.last() {
            Some(HelperEvent::Error { exit_code, stderr }) => {
                assert_eq!(*exit_code, None);
                assert_eq!(stderr, "credential helper did not finish within 300 ms");
            }
            other => panic!("expected terminal Error, got {other:?}"),
        }
        assert_eq!(h.credential_status().await, CredentialStatus::Failed);
        assert!(!h.is_recovering().await);

        let pid = std::fs::read_to_string(&pid_file).unwrap();
        let alive = std::process::Command::new("kill")
            .args(["-0", pid.trim()])
            .stderr(std::process::Stdio::null())
            .status()
            .unwrap()
            .success();
        assert!(!alive, "the timed-out helper process must be killed");
    }

    #[tokio::test]
    async fn run_deadline_does_not_wait_for_grandchild_holding_stderr() {
        // `sleep` runs as a grandchild that inherits stderr; killing `sh`
        // leaves the pipe open, so the reader must not be awaited.
        let h = CredentialHelper::new_with_run_deadline(
            "sleep 30; true".to_string(),
            LONG_TTL,
            Duration::from_millis(200),
        );
        let _stream = Arc::clone(&h).run_and_stream().await;
        settle(&h).await;
        assert_eq!(h.credential_status().await, CredentialStatus::Failed);
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn run_deadline_kills_processes_the_helper_started() {
        let dir = tempfile::tempdir().unwrap();
        let pid_file = dir.path().join("pid");
        let h = CredentialHelper::new_with_run_deadline(
            format!("sleep 30 & echo $! > '{}'; wait", pid_file.display()),
            LONG_TTL,
            Duration::from_millis(300),
        );
        let _stream = Arc::clone(&h).run_and_stream().await;
        settle(&h).await;
        let pid = std::fs::read_to_string(&pid_file).unwrap();
        assert!(
            crate::process_group::tests::exits_soon(pid.trim()).await,
            "grandchild {pid} survived the run deadline"
        );
    }

    #[test]
    fn deadline_message_names_minutes() {
        assert_eq!(describe_deadline(HELPER_RUN_DEADLINE), "15 minutes");
        assert_eq!(describe_deadline(Duration::from_mins(1)), "1 minute");
        assert_eq!(describe_deadline(Duration::from_millis(250)), "250 ms");
    }
}
