//! Local capability admission; the owner of credentials and the MCP transport
//! do not participate in choosing a client's permissions.

mod inspection;
pub(crate) use inspection::inspect;

#[cfg(any(target_os = "linux", target_os = "macos"))]
mod grants;
#[cfg(any(target_os = "linux", target_os = "macos"))]
mod local;
#[cfg(any(target_os = "linux", target_os = "macos"))]
mod policy;
#[cfg(any(target_os = "linux", target_os = "macos"))]
mod service;

use phoenix_db::Database;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

use phoenix_mcp::{oauth::canonical_resource, McpClientManager};
use std::sync::Arc;

pub(crate) struct Host {
    stop: CancellationToken,
    running: Option<Running>,
}

struct Running {
    task: JoinHandle<()>,
    unlink: Option<Box<dyn FnOnce() + Send>>,
}

impl Running {
    fn unlink(&mut self) {
        if let Some(unlink) = self.unlink.take() {
            unlink();
        }
    }
}

impl Host {
    pub(crate) fn start(
        db: Database,
        manager: Arc<McpClientManager>,
        shutdown: &CancellationToken,
    ) -> Self {
        let stop = shutdown.child_token();
        let running = start_listener(db, manager, stop.clone());
        Self { stop, running }
    }

    pub(crate) async fn stop(&mut self) {
        self.stop.cancel();
        if let Some(running) = &mut self.running {
            running.unlink();
            if let Err(error) = (&mut running.task).await {
                tracing::warn!(panicked = error.is_panic(), "local MCP broker task stopped");
            }
        }
        self.running = None;
    }
}

impl Drop for Host {
    fn drop(&mut self) {
        self.stop.cancel();
        if let Some(running) = &mut self.running {
            running.unlink();
            running.task.abort();
        }
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn start_listener(
    db: Database,
    manager: Arc<McpClientManager>,
    stop: CancellationToken,
) -> Option<Running> {
    let policy = match policy::Policy::load() {
        Ok(policy) => policy?,
        Err(reason) => {
            tracing::warn!(%reason, "local MCP broker policy refused");
            return None;
        }
    };
    let listener = match local::Listener::bind(policy.socket_path()) {
        Ok(listener) => listener,
        Err(error) => {
            tracing::warn!(kind = ?error.kind(), "local MCP broker socket unavailable");
            return None;
        }
    };
    let service = service::Service::new(policy, grants::SavedGrants::new(db))
        .with_renewal(manager, stop.clone());
    let unlink = Box::new(listener.unlink_on_stop());
    let task = tokio::spawn(async move {
        if let Err(error) = listener
            .serve(stop, |frame, at| service.handle(frame, at))
            .await
        {
            tracing::warn!(kind = ?error.kind(), "local MCP broker listener stopped");
        }
    });
    Some(Running {
        task,
        unlink: Some(unlink),
    })
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn start_listener(
    _db: Database,
    _manager: Arc<McpClientManager>,
    _stop: CancellationToken,
) -> Option<Running> {
    None
}

#[derive(Clone, Copy)]
enum Eligibility {
    ResourceMismatch,
    Expired,
}

fn check_metadata(
    grant: &phoenix_db::McpBrokerGrantFields,
    endpoint: &reqwest::Url,
) -> Result<(), Eligibility> {
    if grant.resource_uri != canonical_resource(endpoint.as_str()) {
        return Err(Eligibility::ResourceMismatch);
    }
    if grant.expires_at <= phoenix_time::utc_now().timestamp() {
        return Err(Eligibility::Expired);
    }
    Ok(())
}

#[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
mod tests {
    #[tokio::test]
    async fn expired_host_drain_unlinks_socket_without_polling_the_listener() {
        use super::{local::Listener, Host, Running};
        use std::os::unix::fs::PermissionsExt as _;
        use tokio_util::sync::CancellationToken;
        let dir = tempfile::TempDir::new().unwrap();
        let anchor = dir.path().canonicalize().unwrap();
        std::fs::set_permissions(&anchor, std::fs::Permissions::from_mode(0o700)).unwrap();
        let socket = anchor.join("broker.sock");
        let listener = Listener::bind_for_tests(&socket, &anchor).unwrap();
        let unlink = Box::new(listener.unlink_on_stop());
        let stop = CancellationToken::new();
        let task = tokio::spawn(std::future::pending());
        let host = Host {
            stop: stop.clone(),
            running: Some(Running {
                task,
                unlink: Some(unlink),
            }),
        };
        assert!(socket.exists());
        // The listener and its lock are still alive: the assertion cannot depend
        // on an abort being scheduled before a fatal process exit.
        drop(host);
        assert!(stop.is_cancelled());
        assert!(!socket.exists());
        drop(listener);
    }
}
