//! Installed-state-preserving restart of the macOS production `LaunchAgent`.
//!
//! The crate owns the restart handoff (initiator), the one-shot helper state
//! machine, the host-operation fence shared with deployment, durable status,
//! and read-only inspection. Everything that touches the host (`launchctl`,
//! signals, HTTP, clocks, subprocesses) sits behind a trait so the state
//! machines run against fakes on any platform; the real `launchctl` runs only
//! on macOS.
#![allow(clippy::missing_errors_doc, clippy::missing_panics_doc)]

pub mod cli;
pub mod clock;
pub mod deps;
pub mod error;
pub mod fence;
pub mod fsutil;
pub mod host;
pub mod identity;
pub mod ids;
pub mod inspect;
pub mod installed;
pub mod launchctl;
pub mod manifest;
pub mod prepare;
pub mod query;
pub mod restart;
pub mod status;
pub mod target;

#[cfg(test)]
mod testing;

/// Handoff protocol spoken between the initiator and the one-shot helper.
pub const HANDOFF_PROTOCOL_VERSION: u32 = 3;

/// Version of the JSON documents the CLI prints.
pub const OUTPUT_SCHEMA_VERSION: u32 = 1;
