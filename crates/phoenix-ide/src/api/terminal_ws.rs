//! WebSocket endpoint handler for the terminal (REQ-TERM-004 through REQ-TERM-009).
//!
//! Binary frame protocol:
//!   byte 0 = 0x00 → PTY data (bidirectional)
//!   byte 0 = 0x01 → resize: u16be cols, u16be rows (client → server only)
//!
//! The relay logic (byte forwarding, command tracking) lives in `relay.rs` as
//! `run_relay`.  This module handles only the axum/WebSocket wiring: auth, 409
//! guard, PTY spawn, frame type filtering, and process lifecycle.

use crate::api::AppState;
use crate::runtime::{RuntimeManager, SseEvent};
use axum::extract::ws::{Message, WebSocket};
use axum::{
    extract::{Path, State, WebSocketUpgrade},
    response::IntoResponse,
};
use futures::{SinkExt, StreamExt};
use nix::sys::wait::waitpid;
use phoenix_core::work_scope::ResourceScopeKey;
use phoenix_terminal::relay::{run_relay, PtyMasterIo, RelayConfig, RelayExit};
use phoenix_terminal::session::{
    ActiveTerminals, Dims, RelayTeardownOwnership, StopReason, TerminalHandle,
};
use phoenix_terminal::spawn::{set_nonblocking, set_winsize_raw, spawn_pty, PtyExecPlan};
use std::{os::fd::BorrowedFd, sync::Arc, time::Duration};
use tokio::sync::OwnedSemaphorePermit;

/// How long to wait for the sitting relay to release the `attach_permit`
/// before bailing out. The permit is the authoritative single-occupancy
/// mechanism; this timeout is a safety net against a pathologically stuck
/// relay (e.g. blocked in a `poll_ready` we can't cancel from outside).
/// If it fires, the reclaimer returns `None` rather than proceeding without
/// the permit — that would create concurrent attached relays, which is the
/// exact bug this permit exists to prevent.
const ATTACH_PERMIT_TIMEOUT: Duration = Duration::from_secs(5);

/// Axum handler: `GET /api/conversations/:id/terminal` (WebSocket upgrade).
///
/// Auth is handled by the surrounding middleware before this function is called.
pub async fn terminal_ws_handler(
    ws: WebSocketUpgrade,
    Path(conversation_id): Path<String>,
    State(state): State<AppState>,
) -> impl IntoResponse {
    match state
        .db
        .conversation_has_project_mapping(&conversation_id)
        .await
    {
        Ok(true) => return axum::http::StatusCode::FORBIDDEN.into_response(),
        Ok(false) => {}
        Err(error) => {
            tracing::warn!(conv_id = %conversation_id, %error, "Terminal: WorkScope admission failed");
            return axum::http::StatusCode::INTERNAL_SERVER_ERROR.into_response();
        }
    }
    let terminals = state.terminals.clone();
    let db = state.db.clone();
    let runtime = Arc::clone(&state.runtime);
    ws.on_upgrade(move |socket| async move {
        let (cwd, scope, legacy_worktree_path) =
            match db.get_conversation(&conversation_id).await {
            Ok(conv) => {
                if conv.runtime_role == crate::work_scope::RuntimeRole::Coordinator {
                    tracing::warn!(
                        conv_id = %conversation_id,
                        "Terminal: Coordinator has no filesystem environment"
                    );
                    return;
                }
                if conv.runtime_role == crate::work_scope::RuntimeRole::SubAgent {
                    tracing::warn!(
                        conv_id = %conversation_id,
                        "Terminal: sub-agent denied conversation terminal access"
                    );
                    return;
                }
                // Scope comes from the conversation's persisted durable identity.
                let scope = ResourceScopeKey::Work(
                    conv.attached_work_scope_id
                        .expect("persisted conversation has work scope"),
                );
                let legacy_worktree_path = conv
                    .conv_mode
                    .worktree_path()
                    .map(std::path::PathBuf::from);
                (
                    std::path::PathBuf::from(&conv.cwd),
                    scope,
                    legacy_worktree_path,
                )
            }
            Err(e) => {
                tracing::warn!(conv_id = %conversation_id, error = %e, "Terminal: conversation not found");
                return;
            }
        };
        handle_socket(
            socket,
            scope,
            cwd,
            conversation_id,
            legacy_worktree_path,
            terminals,
            runtime,
        )
        .await;
    })
    .into_response()
}

/// Axum handler: `GET /api/terminal/global` (WebSocket upgrade).
///
/// Singleton global terminal (REQ-TERM-WS-001). Not bound to any
/// conversation; survives every individual conversation; lives for the
/// lifetime of the Phoenix process. Used by `/new` (and any other surface
/// that wants a terminal unbound from a single transcript).
pub async fn terminal_ws_global_handler(
    ws: WebSocketUpgrade,
    State(state): State<AppState>,
) -> impl IntoResponse {
    let terminals = state.terminals.clone();
    let runtime = Arc::clone(&state.runtime);
    // The global terminal starts in the home directory.
    let cwd = state.runtime_env.home().to_path_buf();
    ws.on_upgrade(move |socket| {
        handle_socket(
            socket,
            ResourceScopeKey::GlobalTerminal,
            cwd,
            "global".to_string(),
            None,
            terminals,
            runtime,
        )
    })
}

async fn watch_terminal_owner(
    scope: &ResourceScopeKey,
    runtime: &Arc<RuntimeManager>,
    teardown_stop: tokio::sync::watch::Sender<StopReason>,
) -> Option<tokio::task::JoinHandle<()>> {
    let ResourceScopeKey::Unattached(conversation_id) = scope else {
        return None;
    };
    let teardown_conv_id = conversation_id.clone();
    let mut bcast_rx = runtime.subscribe(conversation_id).await.ok()?;
    Some(tokio::spawn(async move {
        loop {
            match bcast_rx.recv().await {
                Ok(SseEvent::ConversationBecameTerminal { .. }) => {
                    tracing::debug!(conv_id = %teardown_conv_id, "Terminal: unattached conversation ended, tearing down PTY");
                    let _ = teardown_stop.send(StopReason::TearDown);
                    break;
                }
                Ok(_) => {}
                Err(_) => break,
            }
        }
    }))
}

#[allow(clippy::too_many_lines)] // inherently dense PTY lifecycle; see relay.rs for the testable core
#[allow(clippy::too_many_arguments)]
async fn handle_socket(
    socket: WebSocket,
    scope: ResourceScopeKey,
    cwd: std::path::PathBuf,
    id_label: String,
    legacy_worktree_path: Option<std::path::PathBuf>,
    terminals: ActiveTerminals,
    runtime: Arc<RuntimeManager>,
) {
    let conversation_id = id_label;

    let (mut ws_sender, mut ws_receiver) = socket.split();

    // Wait for the initial resize frame from xterm.js FitAddon (REQ-TERM-005).
    // We need the dims before either spawning a new PTY (fresh path) or
    // resizing an existing one (reclaim path).
    let Some(initial_dims) = wait_for_resize(&mut ws_receiver).await else {
        tracing::warn!(conv_id = %conversation_id, "Terminal: no initial resize frame");
        return;
    };

    // Acquire a handle AND the single attach_permit: reclaim an existing
    // session, or spawn a new one. The permit is the structural guarantee
    // that only one relay is attached to this handle at a time; we hold it
    // for the entire lifetime of this relay and drop it in the cleanup
    // branch (full_teardown / detach_only).
    let Some((arc_handle, attach_permit)) = acquire_handle(
        &conversation_id,
        &scope,
        &terminals,
        &cwd,
        legacy_worktree_path.as_deref(),
        initial_dims,
        &mut ws_sender,
        &runtime,
    )
    .await
    else {
        return;
    };

    let child_pid = arc_handle.child_pid;
    tracing::info!(conv_id = %conversation_id, pid = %child_pid, "Terminal session attached");

    let Some(master_fd_raw) = arc_handle.master_fd_raw() else {
        tracing::warn!(conv_id = %conversation_id, "Terminal session retired before relay setup");
        return;
    };

    // Apply the new client's dims to the existing PTY (reclaim path) or confirm
    // the freshly-spawned PTY matches them (fresh path — spawn already used these).
    // Either way, the reclaim case needs this so the new browser tab's viewport
    // matches the PTY's winsize.
    if let Err(e) = set_winsize_raw(master_fd_raw, initial_dims) {
        tracing::warn!(conv_id = %conversation_id, error = %e, "Terminal: initial TIOCSWINSZ failed");
    }

    // Wrap master_fd in PtyMasterIo (AsyncRead + AsyncWrite).
    // SAFETY: we take an owning copy of the raw fd here via `dup()`.  arc_handle
    // keeps the original OwnedFd alive; PtyMasterIo owns its own dup for the
    // relay lifetime, so a fd drop here doesn't affect the master (and lets
    // successive reclaimers each build a fresh PtyMasterIo without racing).
    let pty_io = match build_pty_io(master_fd_raw) {
        Ok(io) => io,
        Err(reason) => {
            tracing::error!(conv_id = %conversation_id, error = %reason, "Terminal: fd setup failed");
            // Full teardown — we failed before the relay started.
            finish_destructive_relay_exit(
                &terminals,
                &conversation_id,
                &scope,
                arc_handle,
                attach_permit,
            )
            .await;
            return;
        }
    };

    // Reset only through the registry's attach gate. A Close fence may have
    // issued TearDown after permit acquisition; never overwrite that signal.
    if !terminals.prepare_relay(&scope, &arc_handle) {
        drop(arc_handle);
        drop(attach_permit);
        tracing::debug!(conv_id = %conversation_id, scope = %scope, "Terminal relay setup yielded to retirement");
        return;
    }
    let stop_rx = arc_handle.stop_tx.subscribe();

    let _ = watch_terminal_owner(&scope, &runtime, arc_handle.stop_tx.clone()).await;

    // Adapt WS sender: Sink<Message> → Sink<Vec<u8>> by wrapping in Message::Binary.
    // Pin the With adaptor so it implements Unpin.
    let ws_out = Box::pin(
        ws_sender.with(|v: Vec<u8>| async { Ok::<_, axum::Error>(Message::Binary(v.into())) }),
    );

    // Adapt WS receiver: filter to binary frames only, unwrap payloads.
    // Non-binary frames (Close, Text, Ping/Pong, errors) terminate the stream.
    // Box to give the combined stream a concrete Unpin type.
    let ws_in = ws_receiver
        .take_while(|msg| std::future::ready(!matches!(msg, Ok(Message::Close(_)) | Err(_))))
        .filter_map(|msg| async {
            match msg {
                Ok(Message::Binary(data)) => Some(Vec::from(data)),
                _ => None,
            }
        })
        .boxed();

    // The resize callback: calls TIOCSWINSZ on the real PTY master fd.
    let tracker = Arc::clone(&arc_handle.tracker);
    let on_resize = move |dims: Dims| {
        set_winsize_raw(master_fd_raw, dims)
            .unwrap_or_else(|e| tracing::warn!(error = %e, "Terminal: TIOCSWINSZ failed"));
    };

    let exit = run_relay(
        pty_io,
        ws_out,
        ws_in,
        RelayConfig {
            tracker,
            on_resize,
            stop_rx,
            retirement_requested: arc_handle.retirement_requested.clone(),
            conv_id: conversation_id.clone(),
        },
    )
    .await;

    // One greppable line distinguishing the three banner causes: a real
    // session death (PtyEof / TearDown → full teardown, scrollback gone) from a
    // detach that keeps the session reclaimable (browser drop vs another
    // connection stealing the single attach slot).
    let outcome = match exit {
        RelayExit::PtyEof => "shell/tmux-attach exited — full teardown",
        RelayExit::Stopped(StopReason::TearDown) => "conversation ended — full teardown",
        RelayExit::Stopped(StopReason::Detach) => "reclaimed by another connection — detach only",
        RelayExit::Stopped(StopReason::Running) => "writer stopped (Running) — treated as detach",
        RelayExit::WsClosed => "browser disconnected — detach only (reclaimable)",
    };
    tracing::info!(conv_id = %conversation_id, scope = %scope, ?exit, outcome, "Terminal relay exited");

    // Branch cleanup on the exit reason:
    //   PtyEof                  → shell is already gone, full teardown (reap + remove).
    //   Stopped(TearDown)       → REQ-TERM-012 fired, full teardown.
    //   Stopped(Detach)         → reclaimer wants the session, detach only.
    //   Stopped(Running)        → unreachable: the writer only returns Stopped for
    //                             non-Running reasons (see relay.rs). Treat as detach
    //                             to err on the side of keeping the shell alive.
    //   WsClosed                → browser disconnected, detach only so a reclaim
    //                             can recover the session.
    match exit {
        RelayExit::PtyEof | RelayExit::Stopped(StopReason::TearDown) => {
            finish_destructive_relay_exit(
                &terminals,
                &conversation_id,
                &scope,
                arc_handle,
                attach_permit,
            )
            .await;
        }
        RelayExit::Stopped(StopReason::Detach | StopReason::Running) | RelayExit::WsClosed => {
            detach_only(&conversation_id, arc_handle);
            drop(attach_permit);
        }
    }
}

/// Acquire an `Arc<TerminalHandle>` AND the single `attach_permit` for the
/// relay: reclaim an existing session or spawn a new one.
///
/// The permit is the structural single-occupancy mechanism: whoever holds it
/// is the sole attached relay. Two concurrent reclaimers cannot both acquire
/// it — the semaphore serializes them, so the second reclaimer's
/// `acquire_owned()` blocks until the first relay releases the permit (on
/// detach or teardown).
///
/// Reclaim path (session already registered):
///   1. Clone the existing Arc (drops the registry mutex immediately).
///   2. Signal the sitting relay to detach via `stop_tx.send(Detach)`.
///   3. `acquire_owned()` on the permit — blocks until the sitting relay
///      drops its permit. Bounded by `ATTACH_PERMIT_TIMEOUT` as a safety net.
///   4. Return `(handle, permit)` to the caller.
///
/// Fresh path (no session):
///   1. Spawn a new PTY via `spawn_blocking`.
///   2. `try_insert` into the registry. If that loses a race (another
///      connection inserted first), reap the losing child and reclaim the
///      winner so the caller still gets an attached session.
///   3. `acquire_owned()` the permit — available immediately since the
///      handle is fresh and nobody holds it yet.
#[allow(clippy::too_many_arguments)]
async fn acquire_handle(
    conversation_id: &str,
    scope: &ResourceScopeKey,
    terminals: &ActiveTerminals,
    cwd: &std::path::Path,
    legacy_worktree_path: Option<&std::path::Path>,
    initial_dims: Dims,
    ws_sender: &mut futures::stream::SplitSink<WebSocket, Message>,
    runtime: &Arc<RuntimeManager>,
) -> Option<(Arc<TerminalHandle>, OwnedSemaphorePermit)> {
    // Fast path: reclaim if a handle already exists for this scope. The
    // reclaim path does not consult the tmux registry because the existing
    // PTY is already running whatever it was originally given (tmux attach
    // or $SHELL); switching mid-session would require killing the child.
    if let Some(existing) = terminals.get_for_attach(scope) {
        return reclaim(conversation_id, existing).await;
    }

    // Reserve admission before tmux planning or PTY spawn. Retirement revokes
    // this reservation atomically with fencing, so no untracked child can be
    // created after the WorkScope gate is sealed.
    if terminals.reserve_spawn(scope).is_err() {
        let _ = ws_sender
            .send(Message::Text("error: terminal unavailable".into()))
            .await;
        return None;
    }

    // Slow path: spawn a new PTY. Resolve the exec plan first
    // (REQ-TMUX-004 / design.md §"Terminal Attach Path"). `cwd` is
    // forwarded so a fresh tmux server starts its pane in the
    // conversation's project directory rather than Phoenix's own CWD.
    let plan =
        match resolve_exec_plan(conversation_id, scope, cwd, legacy_worktree_path, runtime).await {
            Ok(plan) => plan,
            Err(error) => {
                terminals.release_spawn(scope);
                tracing::warn!(%error, "Terminal tmux owner resolution failed");
                let _ = ws_sender
                    .send(Message::Text("error: terminal unavailable".into()))
                    .await;
                return None;
            }
        };

    let cwd_owned = cwd.to_path_buf();
    let handle = match tokio::task::spawn_blocking(move || {
        spawn_pty(&cwd_owned, initial_dims, plan)
    })
    .await
    {
        Ok(Ok(h)) => h,
        Ok(Err(e)) => {
            terminals.release_spawn(scope);
            tracing::error!(conv_id = %conversation_id, error = %e, "Terminal: PTY spawn failed");
            return None;
        }
        Err(e) => {
            terminals.release_spawn(scope);
            tracing::error!(conv_id = %conversation_id, error = %e, "Terminal: spawn_blocking panicked");
            return None;
        }
    };

    let child_pid = handle.child_pid;

    // Publish only through the pre-spawn reservation. A concurrent retirement
    // can revoke it; dropping the rejected handle closes the PTY master.
    if let Ok(arc_handle) = terminals.insert_reserved(scope.clone(), handle) {
        acquire_permit(conversation_id, arc_handle).await
    } else {
        tracing::warn!(conv_id = %conversation_id, scope = %scope, "Terminal: spawn reservation revoked before publish");
        // Never wait unboundedly for a child that may ignore PTY hangup.
        let _ = nix::sys::signal::kill(child_pid, nix::sys::signal::Signal::SIGKILL);
        let _ = tokio::task::spawn_blocking(move || waitpid(child_pid, None)).await;
        let _ = ws_sender
            .send(Message::Text("error: terminal unavailable".into()))
            .await;
        None
    }
}

/// Decide whether the freshly-spawned PTY should run `tmux attach`
/// against the scope's dedicated socket or fall back to `$SHELL -i`
/// (REQ-TMUX-004). Lazy-spawns the scope's tmux server on first call
/// (REQ-TMUX-002), reuses it after Phoenix restart (REQ-TMUX-005), and
/// recreates over a stale socket (REQ-TMUX-006).
///
/// The caller's persisted `scope` is passed in directly so tmux socket
/// selection matches terminal ownership (REQ-TERM-WS-001). The global terminal
/// remains structurally separate from durable conversation work scopes.
async fn resolve_exec_plan(
    conversation_id: &str,
    scope: &ResourceScopeKey,
    cwd: &std::path::Path,
    legacy_worktree_path: Option<&std::path::Path>,
    runtime: &Arc<RuntimeManager>,
) -> Result<PtyExecPlan, String> {
    let registry = runtime.tmux_registry();
    if !registry.binary_available() {
        return Ok(PtyExecPlan::Shell);
    }
    let legacy_conversation_id = match scope {
        ResourceScopeKey::Work(id) => runtime
            .db()
            .get_work_scope_legacy_conversation_id(id)
            .await
            .map_err(|error| error.to_string())?,
        ResourceScopeKey::Unattached(id) => Some(id.clone()),
        ResourceScopeKey::Coordinator | ResourceScopeKey::GlobalTerminal => None,
    };
    match registry
        .ensure_live(
            scope,
            cwd,
            legacy_worktree_path,
            legacy_conversation_id.as_deref(),
        )
        .await
    {
        Ok(server_arc) => {
            let server = server_arc.read().await;
            Ok(PtyExecPlan::Tmux {
                socket_path: server.socket_path.clone(),
                config_path: registry.config_path(),
            })
        }
        Err(e) => {
            tracing::warn!(
                conv_id = %conversation_id,
                error = %e,
                "Terminal: tmux ensure_live failed, falling back to direct shell"
            );
            Ok(PtyExecPlan::Shell)
        }
    }
}

/// Evict the relay currently attached to `existing` and take over the single
/// attach slot. The handle's `tracker`, `master_fd`, etc. are preserved.
///
/// Returns `None` if we fail to acquire the permit within
/// `ATTACH_PERMIT_TIMEOUT` — proceeding without it would break the
/// single-attached-relay invariant (the permit is the authoritative slot).
async fn reclaim(
    conversation_id: &str,
    existing: Arc<TerminalHandle>,
) -> Option<(Arc<TerminalHandle>, OwnedSemaphorePermit)> {
    tracing::info!(conv_id = %conversation_id, "Terminal: reclaiming existing session");

    // Signal the sitting relay to detach. `send` returns Err only if there
    // are no receivers; that means no relay is actually attached — the
    // permit should be available and `acquire_permit` will return
    // immediately. Either way we fall through to permit acquisition: the
    // permit is what authoritatively gates the attach slot.
    let _ = existing.stop_tx.send(StopReason::Detach);

    acquire_permit(conversation_id, existing).await
}

/// Acquire the `attach_permit` for `handle`, bounded by
/// `ATTACH_PERMIT_TIMEOUT`. Returns `None` on timeout — the caller MUST
/// NOT proceed to attach a relay without a permit, because that would
/// create concurrent attached relays reading from the same PTY master.
async fn acquire_permit(
    conversation_id: &str,
    handle: Arc<TerminalHandle>,
) -> Option<(Arc<TerminalHandle>, OwnedSemaphorePermit)> {
    let sem = Arc::clone(&handle.attach_permit);
    match phoenix_time::timer::timeout(ATTACH_PERMIT_TIMEOUT, sem.acquire_owned()).await {
        Ok(Ok(permit)) => Some((handle, permit)),
        Ok(Err(e)) => {
            // Semaphore closed — shouldn't happen (we never call `close()`).
            tracing::error!(conv_id = %conversation_id, error = %e,
                "Terminal: attach_permit semaphore closed unexpectedly");
            None
        }
        Err(_timeout) => {
            // Sitting relay is stuck. Bail rather than risk concurrent attach.
            tracing::warn!(conv_id = %conversation_id,
                "Terminal: timed out waiting for attach_permit; sitting relay appears stuck, aborting reclaim");
            None
        }
    }
}

/// Transfer destructive relay cleanup to the single typed retirement owner.
/// The relay never removes or reaps while holding the attach permit. Close can
/// therefore acquire the permit and prove its exact instance; an ordinary
/// shell exit creates its own bounded permit and completes it only after the
/// relay has released every PTY/attach capability.
async fn finish_destructive_relay_exit(
    terminals: &ActiveTerminals,
    conversation_id: &str,
    scope: &ResourceScopeKey,
    arc_handle: Arc<TerminalHandle>,
    attach_permit: OwnedSemaphorePermit,
) {
    let ownership = terminals.claim_relay_teardown(scope, &arc_handle);
    drop(arc_handle);
    drop(attach_permit);

    match ownership {
        RelayTeardownOwnership::RelayInitiated(permit) => {
            let completion = terminals.complete_relay_retirement(permit).await;
            let outcome = terminals.reopen_after_relay_completion(completion);
            tracing::info!(conv_id = %conversation_id, scope = %scope, ?outcome, "Terminal session ended");
        }
        RelayTeardownOwnership::ExistingRetirementOwner => {
            tracing::debug!(conv_id = %conversation_id, scope = %scope, "Terminal teardown released to Close retirement owner");
        }
        RelayTeardownOwnership::StaleRelay => {
            tracing::debug!(conv_id = %conversation_id, scope = %scope, "Stale terminal relay released without touching current instance");
        }
    }
}

/// Detach only: release our Arc clone but leave the registry entry intact so
/// the shell stays alive awaiting a future reclaim. The caller drops the
/// `attach_permit` after this returns — that permit release is what wakes
/// any pending reclaimer in `acquire_permit`.
fn detach_only(conversation_id: &str, arc_handle: Arc<TerminalHandle>) {
    // Dropping our clone is safe: the registry holds its own Arc, so the
    // refcount stays > 0 and master_fd remains open.
    drop(arc_handle);
    tracing::info!(conv_id = %conversation_id, "Terminal WS detached; shell preserved for reclaim");
}

/// Build a `PtyMasterIo` backed by an independently owned master descriptor.
/// Each relay holds its own dup so dropping the relay's fd doesn't close
/// the registry's master fd.
fn build_pty_io(master_fd_raw: std::os::unix::io::RawFd) -> Result<PtyMasterIo, String> {
    set_nonblocking(master_fd_raw).map_err(|e| format!("set_nonblocking: {e}"))?;
    // SAFETY: the caller retains the registry's master during this clone.
    let master = unsafe { BorrowedFd::borrow_raw(master_fd_raw) };
    let pty_fd = master
        .try_clone_to_owned()
        .map_err(|error| format!("clone PTY master: {error}"))?;
    PtyMasterIo::new(pty_fd).map_err(|e| format!("AsyncFd: {e}"))
}

/// Receive WS frames until a resize (0x01) frame arrives. Times out after 10 s.
async fn wait_for_resize(ws: &mut futures::stream::SplitStream<WebSocket>) -> Option<Dims> {
    phoenix_time::timer::timeout(Duration::from_secs(10), async {
        while let Some(msg) = ws.next().await {
            if let Ok(Message::Binary(data)) = msg {
                if data.len() >= 5 && data[0] == 0x01 {
                    let cols = u16::from_be_bytes([data[1], data[2]]);
                    let rows = u16::from_be_bytes([data[3], data[4]]);
                    // Reject zero-dimension initial resize (ResizeFrameRejected rule).
                    if let Some(dims) = Dims::try_new(cols, rows) {
                        return Some(dims);
                    }
                }
            }
        }
        None
    })
    .await
    .ok()
    .flatten()
}

// ─── Reclaim integration tests ───────────────────────────────────────────────
//
// Task 24691 acceptance: a second connection for an already-active session
// must reclaim it (not 409), and two concurrent reclaimers must not deadlock
// or double-teardown. These tests drive the reclaim primitives directly —
// `StopReason`, `stop_tx`, `detached`, the `tracker` on `TerminalHandle` —
// without the axum/WebSocket layer, which requires too much scaffolding.
// The `ws.rs` handler composes these primitives; the composition is
// exercised manually in the acceptance smoke test.

#[cfg(test)]
mod reclaim_tests {
    #![allow(clippy::unwrap_used)]
    use super::{acquire_permit, ATTACH_PERMIT_TIMEOUT};
    use futures::channel::mpsc;
    use futures::StreamExt;
    use phoenix_core::process_identity::ProcessIdentity;
    use phoenix_terminal::command_tracker::CommandTracker;
    use phoenix_terminal::relay::{run_relay, RelayConfig, RelayExit};
    use phoenix_terminal::session::TerminalLaunchIdentity;
    use phoenix_terminal::session::{ShellIntegrationStatus, StopReason, TerminalHandle};
    use phoenix_terminal::test_helpers::full_command;
    use std::sync::{Arc, Mutex};
    use tokio::io::{duplex, AsyncWriteExt};
    use tokio::sync::{watch, Semaphore};

    #[tokio::test]
    async fn relay_descriptor_is_close_on_exec_and_independently_owned() {
        use std::os::fd::AsRawFd;
        let (source, _peer) = std::os::unix::net::UnixStream::pair().unwrap();
        let relay = super::build_pty_io(source.as_raw_fd()).unwrap();
        let clone = relay.0.get_ref().as_raw_fd();
        assert_ne!(clone, source.as_raw_fd());
        // SAFETY: source and relay own their respective descriptors.
        let flags = unsafe { libc::fcntl(clone, libc::F_GETFD) };
        assert!(flags >= 0);
        assert_ne!(
            flags & libc::FD_CLOEXEC,
            0,
            "relay descriptor is inheritable"
        );
        drop(relay);
        assert!(unsafe { libc::fcntl(source.as_raw_fd(), libc::F_GETFD) } >= 0);
    }

    /// Build a `TerminalHandle`-shaped value suitable for reclaim tests.
    /// We reuse the real struct but back `master_fd` with `/dev/null` since
    /// these tests drive the relay via `DuplexStream` rather than a real PTY.
    fn build_handle() -> Arc<TerminalHandle> {
        use std::fs::OpenOptions;
        use std::os::unix::io::{FromRawFd, IntoRawFd};

        let f = OpenOptions::new()
            .read(true)
            .write(true)
            .open("/dev/null")
            .unwrap();
        let raw = f.into_raw_fd();
        // SAFETY: we own the fd, transferring to OwnedFd.
        let owned_fd = unsafe { std::os::unix::io::OwnedFd::from_raw_fd(raw) };

        let (stop_tx, _stop_rx) = watch::channel(StopReason::Running);

        Arc::new(TerminalHandle {
            master_fd: std::sync::Mutex::new(Some(owned_fd)),
            child_pid: nix::unistd::Pid::from_raw(1),
            child_lifecycle: phoenix_terminal::child_lifecycle::TerminalChildLifecycle::passive(),
            launch_identity: TerminalLaunchIdentity {
                process: ProcessIdentity {
                    pid: 1,
                    start_time: 1,
                },
                launch_uuid: "reclaim-test-launch".to_string(),
            },
            child_kind: phoenix_terminal::TerminalChildKind::Shell,
            tracker: Arc::new(Mutex::new(CommandTracker::new("reclaim-test".to_string()))),
            shell_integration_status: Arc::new(Mutex::new(ShellIntegrationStatus::Unknown)),
            stop_tx,
            attach_permit: Arc::new(Semaphore::new(1)),
            retirement_requested: phoenix_terminal::session::TerminalRetirementRequest::default(),
        })
    }

    struct DirectPtyFixture {
        manager: Arc<crate::runtime::RuntimeManager>,
        root: crate::db::Conversation,
        scope: phoenix_core::work_scope::ResourceScopeKey,
        handle: Arc<TerminalHandle>,
        _cwd: tempfile::TempDir,
    }

    impl Drop for DirectPtyFixture {
        fn drop(&mut self) {
            if phoenix_core::process_identity::process_identity_matches(
                self.handle.launch_identity.process,
            ) {
                let _ = nix::sys::signal::kill(
                    self.handle.child_pid,
                    nix::sys::signal::Signal::SIGKILL,
                );
                // The registered monitor remains the only waitpid owner.
            }
        }
    }

    async fn direct_pty_fixture() -> DirectPtyFixture {
        use crate::db::{ConvMode, Database};
        use phoenix_core::work_scope::ResourceScopeKey;
        use phoenix_terminal::session::Dims;
        use phoenix_terminal::spawn::{spawn_pty, PtyExecPlan};
        use tokio::io::AsyncReadExt;

        let db = Database::open_in_memory().await.unwrap();
        let cwd = tempfile::tempdir().unwrap();
        let root = db
            .create_conversation_with_project(
                "direct-pty-handoff",
                "direct-pty-handoff",
                cwd.path().to_str().unwrap(),
                false,
                None,
                None,
                None,
                &ConvMode::Direct,
                None,
                None,
                None,
                phoenix_core::llm_language::LlmLanguage::default(),
                None,
            )
            .await
            .unwrap();
        let scope = ResourceScopeKey::Work(root.attached_work_scope_id.clone().unwrap());
        let manager = Arc::new(crate::runtime::RuntimeManager::new(
            db,
            Arc::new(phoenix_llm::ModelRegistry::new_empty()),
            crate::platform::PlatformCapability::None {
                details: "direct PTY handoff regression".to_string(),
            },
            Arc::new(crate::tools::mcp::McpClientManager::new()),
            None,
        ));
        manager.terminals.reserve_spawn(&scope).unwrap();
        let pty_cwd = cwd.path().to_path_buf();
        let handle = tokio::task::spawn_blocking(move || {
            spawn_pty(&pty_cwd, Dims::try_new(80, 24).unwrap(), PtyExecPlan::Shell)
        })
        .await
        .unwrap()
        .unwrap();
        let handle = manager
            .terminals
            .insert_reserved(scope.clone(), handle)
            .unwrap();
        let fixture = DirectPtyFixture {
            manager,
            root,
            scope,
            handle,
            _cwd: cwd,
        };

        // The octal escapes prevent the terminal's input echo satisfying readiness.
        let mut io = super::build_pty_io(fixture.handle.master_fd_raw().unwrap()).unwrap();
        io.write_all(b"printf '\\137_PHOENIX_PTY_READY_\\137\\n'\n")
            .await
            .unwrap();
        phoenix_time::timer::timeout(std::time::Duration::from_secs(30), async {
            let mut output = Vec::new();
            let mut buf = [0; 1024];
            loop {
                let read = io.read(&mut buf).await.unwrap();
                assert_ne!(read, 0, "shell exited before readiness");
                output.extend_from_slice(&buf[..read]);
                if output
                    .windows(b"__PHOENIX_PTY_READY__".len())
                    .any(|window| window == b"__PHOENIX_PTY_READY__")
                {
                    break;
                }
            }
        })
        .await
        .expect("real shell readiness");
        fixture.handle.tracker.lock().unwrap().ingest(&full_command(
            "before-handoff",
            "preserved\n",
            Some(0),
        ));
        fixture
    }

    #[tokio::test]
    #[allow(clippy::too_many_lines)]
    async fn actual_direct_handoff_terminal_events_preserve_pty_for_successor_reclaim() {
        use crate::db::{ContinueOutcome, ConvState};
        use phoenix_core::work_scope::ResourceScopeKey;

        let fixture = direct_pty_fixture().await;
        let manager = &fixture.manager;
        let handle = &fixture.handle;
        let fd = handle.master_fd_raw().unwrap();
        let pid = handle.child_pid;
        let tracker = Arc::clone(&handle.tracker);
        let stop_rx = handle.stop_tx.subscribe();
        let (attached, permit) = super::acquire_permit(&fixture.root.id, Arc::clone(handle))
            .await
            .unwrap();
        assert!(manager.terminals.prepare_relay(&fixture.scope, &attached));
        assert!(
            super::watch_terminal_owner(&fixture.scope, manager, handle.stop_tx.clone())
                .await
                .is_none()
        );
        let broadcaster = manager.conversation_broadcaster(&fixture.root.id).await;
        let mut events = broadcaster.subscribe();

        manager
            .db()
            .update_conversation_state(
                &fixture.root.id,
                &ConvState::ContextExhausted {
                    summary: "continue direct work".into(),
                },
            )
            .await
            .unwrap();
        broadcaster
            .send_seq(|sequence_id| super::SseEvent::ConversationBecameTerminal { sequence_id })
            .unwrap();
        assert!(matches!(
            events.try_recv().unwrap(),
            super::SseEvent::ConversationBecameTerminal { .. }
        ));
        assert_eq!(*stop_rx.borrow(), StopReason::Running);
        assert_eq!(handle.master_fd_raw(), Some(fd));
        assert!(manager.terminals.get_for_attach(&fixture.scope).is_some());
        assert!(manager.try_get_handle(&fixture.root.id).await.is_none());

        let ContinueOutcome::Created(successor) = manager
            .db()
            .continue_conversation(&fixture.root.id)
            .await
            .unwrap()
        else {
            panic!("expected an actual Direct continuation");
        };
        assert_eq!(successor.conv_mode, crate::db::ConvMode::Direct);
        assert_eq!(
            successor.product_conversation_id,
            fixture.root.product_conversation_id
        );
        let successor_scope = ResourceScopeKey::Work(successor.attached_work_scope_id.unwrap());
        assert_eq!(successor_scope, fixture.scope);
        manager
            .db()
            .update_conversation_state(
                &fixture.root.id,
                &ConvState::HandedOff {
                    successor_conv_id: successor.id.clone(),
                },
            )
            .await
            .unwrap();
        broadcaster
            .send_seq(|sequence_id| super::SseEvent::ConversationBecameTerminal { sequence_id })
            .unwrap();
        assert!(matches!(
            events.try_recv().unwrap(),
            super::SseEvent::ConversationBecameTerminal { .. }
        ));
        assert_eq!(*stop_rx.borrow(), StopReason::Running);
        assert_eq!(handle.master_fd_raw(), Some(fd));
        assert_eq!(handle.attach_permit.available_permits(), 0);
        drop(permit);
        drop(attached);

        let existing = manager.terminals.get_for_attach(&successor_scope).unwrap();
        let (reclaimed, permit) = super::reclaim(&successor.id, existing).await.unwrap();
        assert!(manager
            .terminals
            .prepare_relay(&successor_scope, &reclaimed));
        assert!(
            super::watch_terminal_owner(&successor_scope, manager, reclaimed.stop_tx.clone())
                .await
                .is_none()
        );
        assert!(Arc::ptr_eq(&reclaimed, handle));
        assert_eq!(reclaimed.master_fd_raw(), Some(fd));
        assert_eq!(reclaimed.child_pid, pid);
        assert!(Arc::ptr_eq(&reclaimed.tracker, &tracker));
        assert_eq!(
            tracker.lock().unwrap().last_command().unwrap().command_text,
            "before-handoff"
        );
        assert_eq!(*stop_rx.borrow(), StopReason::Running);
        assert!(manager.try_get_handle(&successor.id).await.is_none());
        drop(permit);
        drop(reclaimed);

        let retirement = manager.terminals.begin_retirement(&successor_scope);
        assert_eq!(
            manager.terminals.complete_retirement(&retirement).await,
            phoenix_terminal::session::TerminalRetirementOutcome::Retired
        );
        assert!(manager.terminals.get(&successor_scope).is_none());
        assert_eq!(handle.master_fd_raw(), None);
    }

    #[tokio::test]
    async fn direct_work_pty_without_attachment_is_still_retired_explicitly() {
        let fixture = direct_pty_fixture().await;
        let manager = &fixture.manager;
        let stop_rx = fixture.handle.stop_tx.subscribe();
        assert!(super::watch_terminal_owner(
            &fixture.scope,
            manager,
            fixture.handle.stop_tx.clone(),
        )
        .await
        .is_none());
        assert_eq!(fixture.handle.attach_permit.available_permits(), 1);

        let retirement = manager.terminals.begin_retirement(&fixture.scope);
        assert!(manager.terminals.get_for_attach(&fixture.scope).is_none());
        assert!(manager.terminals.reserve_spawn(&fixture.scope).is_err());
        assert_eq!(
            manager.terminals.complete_retirement(&retirement).await,
            phoenix_terminal::session::TerminalRetirementOutcome::Retired,
        );
        assert!(manager.terminals.get(&fixture.scope).is_none());
        assert_eq!(*stop_rx.borrow(), StopReason::TearDown);
        assert_eq!(fixture.handle.master_fd_raw(), None);
        assert!(manager.terminals.get_for_attach(&fixture.scope).is_none());
        assert!(manager.terminals.reserve_spawn(&fixture.scope).is_err());
        assert_eq!(
            nix::sys::wait::waitpid(
                fixture.handle.child_pid,
                Some(nix::sys::wait::WaitPidFlag::WNOHANG)
            ),
            Err(nix::errno::Errno::ECHILD),
        );
    }

    /// Emulate the handler's relay step for a single connection.
    ///
    /// Follows the same acquire → run → release sequence as
    /// `handle_socket`: acquire the `attach_permit`, run the relay, drop the
    /// permit on exit. This way concurrency tests exercise the full
    /// single-occupancy path, not just the signal level.
    async fn run_connection(
        handle: Arc<TerminalHandle>,
        shell_writes: Vec<u8>,
    ) -> (RelayExit, tokio::sync::mpsc::UnboundedReceiver<Vec<u8>>) {
        // Acquire the permit via the same path the handler uses. This blocks
        // until any previous relay releases its permit, matching production
        // behaviour exactly.
        let (handle, permit) = acquire_permit("reclaim", handle)
            .await
            .expect("test acquire must succeed");

        let (mut shell_end, pty_end) = duplex(4096);
        let (ws_tx, mut ws_rx) = mpsc::channel::<Vec<u8>>(32);

        // Reset the channel to Running (handler guarantee) before subscribing.
        let _ = handle.stop_tx.send(StopReason::Running);
        let stop_rx = handle.stop_tx.subscribe();

        let ws_in = futures::stream::pending::<Vec<u8>>().boxed();

        let (frames_tx, frames_rx) = tokio::sync::mpsc::unbounded_channel::<Vec<u8>>();

        // Drain ws frames into the unbounded channel the test asserts against.
        let drain = tokio::spawn(async move {
            while let Some(frame) = ws_rx.next().await {
                let _ = frames_tx.send(frame);
            }
        });

        let tracker = Arc::clone(&handle.tracker);
        let handle_clone = Arc::clone(&handle);
        let relay = tokio::spawn(async move {
            let exit = run_relay(
                pty_end,
                ws_tx,
                ws_in,
                RelayConfig {
                    tracker,
                    on_resize: |_| {},
                    stop_rx,
                    retirement_requested:
                        phoenix_terminal::session::TerminalRetirementRequest::default(),
                    conv_id: "reclaim".to_string(),
                },
            )
            .await;

            drop(handle_clone);
            // Release the permit AFTER the relay has exited (mirrors the
            // `drop(attach_permit)` at the end of `handle_socket`). This is
            // the authoritative signal that the attach slot is free.
            drop(permit);
            exit
        });

        if !shell_writes.is_empty() {
            shell_end.write_all(&shell_writes).await.unwrap();
        }
        // Let the reader ingest.
        phoenix_time::timer::sleep(std::time::Duration::from_millis(50)).await;

        let exit = relay.await.unwrap();
        drop(drain);
        drop(shell_end);
        (exit, frames_rx)
    }

    /// Acceptance: two sequential connections for the same `conv_id` — the
    /// second reclaims. Both commands end up in the same tracker.
    #[tokio::test]
    async fn two_sequential_connections_reclaim_same_handle() {
        let handle = build_handle();

        // Connection 1: capture "cmd1", then signal Detach to evict.
        let h1 = Arc::clone(&handle);
        let writes_1 = full_command("cmd1", "out1\n", Some(0));
        let conn_1 = tokio::spawn(async move { run_connection(h1, writes_1).await });

        // Give conn_1 time to acquire the permit and start its relay.
        phoenix_time::timer::sleep(std::time::Duration::from_millis(30)).await;
        handle.stop_tx.send(StopReason::Detach).unwrap();

        let (exit_1, _) = conn_1.await.unwrap();
        assert_eq!(
            exit_1,
            RelayExit::Stopped(StopReason::Detach),
            "first connection must exit via Detach"
        );

        // Connection 2: runs on the same handle, captures "cmd2". Its
        // `acquire_permit` succeeds immediately because conn_1 released the
        // permit on exit.
        let h2 = Arc::clone(&handle);
        let writes_2 = full_command("cmd2", "out2\n", Some(0));
        let conn_2 = tokio::spawn(async move { run_connection(h2, writes_2).await });

        phoenix_time::timer::sleep(std::time::Duration::from_millis(80)).await;
        handle.stop_tx.send(StopReason::Detach).unwrap();

        let (exit_2, _) = conn_2.await.unwrap();
        assert!(
            matches!(
                exit_2,
                RelayExit::Stopped(StopReason::Detach) | RelayExit::PtyEof
            ),
            "second connection must exit cleanly; got {exit_2:?}"
        );

        // Both commands in the same tracker — reclaim preserved state.
        let tracker = handle.tracker.lock().unwrap();
        let texts: Vec<String> = tracker
            .recent_commands(10)
            .iter()
            .map(|r| r.command_text.clone())
            .collect();
        assert!(
            texts.contains(&"cmd1".to_string()) && texts.contains(&"cmd2".to_string()),
            "tracker must contain commands from both connections, got {texts:?}"
        );
    }

    /// The `tracker` Arc survives reclaim — a third Arc holder outside the
    /// relay sees both commands.
    #[tokio::test]
    async fn tracker_arc_survives_reclaim() {
        let handle = build_handle();
        let external_tracker = Arc::clone(&handle.tracker);

        // Run + detach relay 1.
        let h1 = Arc::clone(&handle);
        let writes_1 = full_command("a", "1\n", Some(0));
        let conn_1 = tokio::spawn(async move { run_connection(h1, writes_1).await });
        phoenix_time::timer::sleep(std::time::Duration::from_millis(30)).await;
        handle.stop_tx.send(StopReason::Detach).unwrap();
        let (_, _) = conn_1.await.unwrap();

        // Tracker already has "a".
        assert_eq!(
            external_tracker
                .lock()
                .unwrap()
                .last_command()
                .map(|r| r.command_text.clone()),
            Some("a".to_string()),
        );

        // Run + detach relay 2.
        let h2 = Arc::clone(&handle);
        let writes_2 = full_command("b", "2\n", Some(0));
        let conn_2 = tokio::spawn(async move { run_connection(h2, writes_2).await });
        phoenix_time::timer::sleep(std::time::Duration::from_millis(30)).await;
        handle.stop_tx.send(StopReason::Detach).unwrap();
        let (_, _) = conn_2.await.unwrap();

        // Same external tracker now has "b" (reclaim preserved the Arc).
        let texts: Vec<String> = external_tracker
            .lock()
            .unwrap()
            .recent_commands(10)
            .iter()
            .map(|r| r.command_text.clone())
            .collect();
        assert!(
            texts.contains(&"a".to_string()) && texts.contains(&"b".to_string()),
            "external tracker Arc must see all commands; got {texts:?}"
        );
    }

    /// Concurrent reclaim — exactly-one-winner at the permit level.
    ///
    /// Two reclaimers race to acquire the `attach_permit` while a sitting
    /// relay holds it. The semaphore's single-permit semantics guarantee
    /// that at most ONE racer holds the permit at any moment; the other
    /// blocks in `acquire_owned()` until the first releases.
    ///
    /// This is the structural property that prevents two relays from
    /// concurrently reading the same PTY master — which is the actual bug
    /// the permit exists to prevent. The prior signal-level test
    /// (`detached.notified()`) could not catch that bug, because the bug
    /// manifests only after both racers reach the relay step.
    #[tokio::test]
    async fn concurrent_reclaim_exactly_one_winner() {
        let handle = build_handle();

        // Sitting relay holds the one permit. We'll evict it after both
        // reclaimers have started their acquire.
        let h_sit = Arc::clone(&handle);
        let sitting = tokio::spawn(async move { run_connection(h_sit, Vec::new()).await });

        // Give the sitting relay time to acquire the permit and subscribe
        // to stop_tx.
        phoenix_time::timer::sleep(std::time::Duration::from_millis(30)).await;
        assert_eq!(
            handle.attach_permit.available_permits(),
            0,
            "sitting relay must hold the one permit"
        );

        // Shared counter: how many racers are currently holding the permit.
        // Must never exceed 1.
        let inflight = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let max_seen = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let order = Arc::new(Mutex::new(Vec::<&'static str>::new()));

        // Each racer goes through the real `acquire_permit` path, holds the
        // permit briefly (simulating a relay lifetime), then releases. If
        // the semaphore were broken, both racers could be inside the
        // "holding" region simultaneously — we trip the max_seen > 1 check.
        let racer = |label: &'static str| {
            let h = Arc::clone(&handle);
            let inflight = Arc::clone(&inflight);
            let max_seen = Arc::clone(&max_seen);
            let order = Arc::clone(&order);
            tokio::spawn(async move {
                // Drive a detach on the sitting relay; idempotent if already
                // driven by a sibling racer.
                let _ = h.stop_tx.send(StopReason::Detach);
                let got = acquire_permit("race", Arc::clone(&h)).await;
                let (handle_back, permit) = got.expect("permit acquisition must succeed");

                // Record entry order and check single-occupancy.
                order.lock().unwrap().push(label);
                let now = inflight.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
                max_seen.fetch_max(now, std::sync::atomic::Ordering::SeqCst);

                // Simulate a relay lifetime. If another racer is holding the
                // permit concurrently, `max_seen` will observe > 1.
                phoenix_time::timer::sleep(std::time::Duration::from_millis(40)).await;

                inflight.fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
                drop(permit);
                drop(handle_back);
                label
            })
        };

        let r1 = racer("r1");
        let r2 = racer("r2");

        let (exit_sit, _) = sitting.await.unwrap();
        assert_eq!(
            exit_sit,
            RelayExit::Stopped(StopReason::Detach),
            "sitting relay must exit via Detach"
        );

        let l1 = r1.await.unwrap();
        let l2 = r2.await.unwrap();

        // The exactly-one-winner invariant: at no point were two racers
        // holding the permit simultaneously.
        let peak = max_seen.load(std::sync::atomic::Ordering::SeqCst);
        assert_eq!(
            peak, 1,
            "attach_permit must enforce single-occupancy; saw {peak} concurrent holders"
        );

        // Both racers eventually got the permit — first one immediately
        // after the sitting relay released, second one after the first
        // released. No deadlock, no double-teardown.
        let seen = order.lock().unwrap().clone();
        assert_eq!(seen.len(), 2, "both racers must eventually acquire");
        assert!(
            seen.contains(&l1) && seen.contains(&l2),
            "both labels present; got {seen:?}"
        );

        // Permit is released back to the semaphore when both racers drop.
        assert_eq!(
            handle.attach_permit.available_permits(),
            1,
            "permit must be released after all racers finish"
        );
    }

    /// Reclaim timeout bail-out: if the sitting permit holder never
    /// releases, a reclaimer must NOT proceed without the permit. Returning
    /// `None` is the correct failure mode — proceeding anyway would create
    /// concurrent relays reading from the same PTY master.
    #[tokio::test]
    async fn reclaim_times_out_rather_than_bypass_permit() {
        let handle = build_handle();

        // Take the permit permanently. Mirrors a pathologically stuck relay.
        let stuck = Arc::clone(&handle.attach_permit)
            .acquire_owned()
            .await
            .expect("initial acquire");

        // Reclaimer should time out (not proceed without the permit).
        let start = phoenix_time::Instant::now();
        let result = acquire_permit("stuck-test", Arc::clone(&handle)).await;
        let elapsed = start.elapsed();

        assert!(
            result.is_none(),
            "reclaimer must return None on permit timeout, not bypass and proceed"
        );
        // Bounded by ATTACH_PERMIT_TIMEOUT (with slack for CI scheduling).
        assert!(
            elapsed >= ATTACH_PERMIT_TIMEOUT,
            "must actually wait the full timeout before bailing; got {elapsed:?}"
        );

        drop(stuck);

        // After the stuck holder releases, a new reclaimer succeeds.
        let after = acquire_permit("recovery", Arc::clone(&handle)).await;
        assert!(
            after.is_some(),
            "after stuck holder releases, reclaim must succeed again"
        );
    }

    /// Teardown path must release the permit so the session isn't stuck.
    /// Simulates `full_teardown` (shell-exit) path: the permit is dropped
    /// by the handler after cleanup; the semaphore returns to 1 permit.
    #[tokio::test]
    async fn teardown_releases_permit() {
        let handle = build_handle();
        let sem = Arc::clone(&handle.attach_permit);

        // Attacher runs a connection to completion; `run_connection` releases
        // the permit on exit regardless of which teardown branch the handler
        // would take.
        let h = Arc::clone(&handle);
        let conn = tokio::spawn(async move { run_connection(h, Vec::new()).await });
        phoenix_time::timer::sleep(std::time::Duration::from_millis(30)).await;

        // TearDown path — models conversation-terminal cleanup (REQ-TERM-012).
        handle.stop_tx.send(StopReason::TearDown).unwrap();
        let (exit, _) = conn.await.unwrap();
        assert_eq!(exit, RelayExit::Stopped(StopReason::TearDown));

        // Permit returned to the semaphore → a future reclaimer can acquire.
        assert_eq!(
            sem.available_permits(),
            1,
            "permit must be released after teardown so the session isn't stuck"
        );
    }
}
