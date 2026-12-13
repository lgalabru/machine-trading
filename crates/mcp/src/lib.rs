//! mtx's tools for coding agents, over the Model Context Protocol.
//!
//! One server binary (`mtx mcp`) carries two toolsets, chosen when it starts:
//!
//! - [`bot`]: what an agent developing a strategy may read about its task's
//!   practice set and its own practice runs. Read-only, unattended.
//! - [`author`] (feature `author`): an interview and a checklist for making
//!   a benchmark task, over the CLI's authoring logic through the
//!   [`author::TaskAuthoring`] port.
//!
//! This crate is the protocol layer only. Each tool re-exposes code from a
//! library crate (`mtx-grader`, `mtx-core`) or from the port, so a rule lives
//! in one place for every consumer. Conventions every tool follows (typed
//! arguments and results, doc comments as the schema, the two kinds of
//! failure, elicitation only with a person present, a limit on everything)
//! are in docs/adr/0013-agent-tools-over-mcp.md.

#[cfg(feature = "author")]
pub mod author;
pub mod bot;
mod error;
pub mod limits;

pub use error::{ErrorKind, Failure, ToolError};
use rmcp::{ServerHandler, ServiceExt};

/// Why serving stopped other than the client hanging up.
#[derive(Debug, thiserror::Error)]
pub enum ServeError {
    /// The client and server never agreed on a session.
    #[error("starting the MCP session: {0}")]
    Initialize(String),
    /// The session's task ended abnormally.
    #[error("serving the MCP session: {0}")]
    Session(#[from] tokio::task::JoinError),
}

/// Serve `server`'s tools on stdin and stdout until the client disconnects.
/// Logs belong on stderr: stdout carries the protocol.
pub async fn serve_stdio<S: ServerHandler>(server: S) -> Result<(), ServeError> {
    let running = server
        .serve(rmcp::transport::stdio())
        .await
        .map_err(|e| ServeError::Initialize(e.to_string()))?;
    running.waiting().await?;
    Ok(())
}
