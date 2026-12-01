//! Config loading, paths, glossary types, protocol types and errors.
#![cfg_attr(test, allow(clippy::unwrap_used))]

pub mod account;
pub mod buildinfo;
pub mod child_env;
pub mod config;
pub mod duration;
pub mod env;
pub mod error;
pub mod fsutil;
pub mod paths;
pub mod procinfo;
pub mod proto;
pub mod redact;
pub mod report;
pub mod types;

pub use account::{AccountFile, validate_account_name};
pub use config::{Config, TaskFamily};
pub use duration::HumanDuration;
pub use error::{CoreError, Result};
pub use paths::{Paths, Platform, expand_tilde};
pub use report::{
    Checkpoint, CheckpointResult, ReportSource, ReportStatus, RunReport, TestCounts,
    validate_checkpoints,
};
pub use types::*;

/// Maximum time a single agent wait may block; the run continues after this limit.
pub const MAX_WAIT: std::time::Duration = std::time::Duration::from_secs(30 * 60);
/// Codex MCP startup timeout in seconds.
pub const CODEX_STARTUP_TIMEOUT_SECS: u64 = 30;
/// Environment variables Codex must pass through to the MCP server (it scrubs the rest).
pub const CODEX_MCP_ENV_VARS: &[&str] = &["XDG_RUNTIME_DIR"];
/// Additional time for an MCP response after the longest wait completes.
pub const CODEX_TOOL_TIMEOUT_MARGIN_SECS: u64 = 60;
