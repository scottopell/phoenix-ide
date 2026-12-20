//! Operator-activated MCP servers and skills for the Global Coordinator.
//!
//! Sources are two operator-owned scopes (system and user). Definitions are
//! inert until an activation in the same scope names them for a Coordinator
//! product identity; one [`EffectiveExtensionPolicy`] then governs both what
//! is advertised and what dispatch admits. See
//! `specs/coordinator-extensions/`.

mod binding;
mod config;
mod policy;
mod trust;

#[cfg(test)]
pub(crate) mod tests;

pub use binding::{CoordinatorExtensions, ExtensionRuntime};
pub use config::NativeOAuthServer;
pub use policy::{EffectiveExtensionPolicy, ExtensionRoots, ExtensionSnapshot, SYSTEM_ROOT};
pub use trust::{PathTrust, TrustError};
