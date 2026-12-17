//! Local capability admission; the owner of credentials and the MCP transport
//! do not participate in choosing a client's permissions.

mod inspection;
pub(crate) use inspection::inspect;

#[cfg(any(target_os = "linux", target_os = "macos"))]
mod local;
#[cfg(any(target_os = "linux", target_os = "macos"))]
mod policy;
#[cfg(any(target_os = "linux", target_os = "macos"))]
mod service;

use phoenix_db::Database;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

use phoenix_mcp::oauth::canonical_resource;

pub(crate) struct Host {
    stop: CancellationToken,
    task: Option<JoinHandle<()>>,
}

impl Host {
    pub(crate) fn start(db: Database, shutdown: CancellationToken) -> Self {
        let stop = shutdown.child_token();
        let task = start_listener(db, stop.clone());
        Self { stop, task }
    }

    pub(crate) async fn stop(&mut self) {
        self.stop.cancel();
        if let Some(task) = &mut self.task {
            if let Err(error) = task.await {
                tracing::warn!(panicked = error.is_panic(), "local MCP broker task stopped");
            }
        }
        self.task = None;
    }
}

impl Drop for Host {
    fn drop(&mut self) {
        self.stop.cancel();
        if let Some(task) = &self.task {
            task.abort();
        }
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn start_listener(db: Database, stop: CancellationToken) -> Option<JoinHandle<()>> {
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
    let service = service::Service::new(policy, db);
    Some(tokio::spawn(async move {
        if let Err(error) = listener
            .serve(stop, |frame, at| service.handle(frame, at))
            .await
        {
            tracing::warn!(kind = ?error.kind(), "local MCP broker listener stopped");
        }
    }))
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn start_listener(_db: Database, _stop: CancellationToken) -> Option<JoinHandle<()>> {
    None
}

#[derive(Clone, Copy)]
enum Eligibility {
    ResourceMismatch,
    ScopesMissing,
    Expired,
}

fn check_metadata(
    grant: &phoenix_db::McpBrokerGrantFields,
    endpoint: &reqwest::Url,
) -> Result<(), Eligibility> {
    if grant.resource_uri != canonical_resource(endpoint.as_str()) {
        return Err(Eligibility::ResourceMismatch);
    }
    if grant.scopes.is_empty() {
        return Err(Eligibility::ScopesMissing);
    }
    if grant.expires_at <= phoenix_time::utc_now().timestamp() {
        return Err(Eligibility::Expired);
    }
    Ok(())
}
