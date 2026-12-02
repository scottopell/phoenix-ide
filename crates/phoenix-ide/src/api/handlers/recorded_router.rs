//! A [`Router`] builder that records every registered path, so the route auth
//! inventory is derived from the same calls that register routes.

use axum::{routing::MethodRouter, Router};

pub(crate) struct RecordedRouter<S> {
    router: Router<S>,
    paths: Vec<&'static str>,
}

impl<S> RecordedRouter<S>
where
    S: Clone + Send + Sync + 'static,
{
    pub(crate) fn new() -> Self {
        Self {
            router: Router::new(),
            paths: Vec::new(),
        }
    }

    pub(crate) fn route(mut self, path: &'static str, method_router: MethodRouter<S>) -> Self {
        self.router = self.router.route(path, method_router);
        self.paths.push(path);
        self
    }

    pub(crate) fn merge(mut self, other: Self) -> Self {
        self.router = self.router.merge(other.router);
        self.paths.extend(other.paths);
        self
    }

    pub(crate) fn into_parts(self) -> (Router<S>, Vec<&'static str>) {
        (self.router, self.paths)
    }
}

/// Paths registered by [`super::create_router_with_inventory`], split by the authentication
/// layer they were registered under.
#[cfg_attr(
    not(test),
    expect(dead_code, reason = "read only by the route auth inventory test")
)]
pub(crate) struct RouteInventory {
    /// Registered on the main router, behind `auth_middleware`.
    pub(crate) owner_layer: Vec<&'static str>,
    /// Registered on the peer router, behind `peer_auth_middleware`.
    pub(crate) peer_layer: Vec<&'static str>,
}
