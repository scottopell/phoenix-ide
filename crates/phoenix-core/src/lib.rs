//! Shared domain vocabulary for Phoenix IDE.
//!
//! This crate is the acyclic base of the workspace: it holds serializable
//! domain *types* (the nouns) and deliberately no business logic (the verbs).
//! Every other phoenix-ide crate depends on it; it depends on nothing in the
//! workspace. See `specs/` for the layering rationale.

pub mod builtin_models;
pub mod child_env;
pub mod domain;
pub mod file_viewer;
pub mod git;
pub mod git_repository;
pub mod llm_language;
pub mod llm_service;
pub mod mcp_oauth_grant;
pub mod platform;
pub mod process_identity;
pub mod runtime_env;
pub mod sse_lines;
pub mod startup_phases;
pub mod subagent_qualification;
pub mod task_handoff;
pub mod task_source;
pub mod text_bounds;
pub mod work_scope;
