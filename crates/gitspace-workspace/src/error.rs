//! Error types for workspace configuration, Git operations, and safety guardrails.

use std::path::PathBuf;
use thiserror::Error;

/// Domain errors raised by `gitspace-workspace`.
#[derive(Debug, Error)]
pub enum WorkspaceError {
    /// Failed to read or parse a workspace manifest file.
    #[error("failed to load workspace config at {path}: {message}")]
    Config { path: PathBuf, message: String },

    /// Underlying git subprocess failed with non-zero exit code.
    #[error("git command failed in {repo_dir} ({args}): {stderr}")]
    GitCommand {
        repo_dir: PathBuf,
        args: String,
        stderr: String,
    },

    /// Operation refused by fail-closed safety guardrails (e.g. dirty worktree).
    #[error("safety guardrail blocked operation: {0}")]
    SafetyBlocked(String),

    /// Requested workspace, repository, or requirement was not found.
    #[error("not found: {0}")]
    NotFound(String),

    /// Standard filesystem I/O failure.
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
}

pub type Result<T> = std::result::Result<T, WorkspaceError>;
