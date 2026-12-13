//! A failure the agent can act on, as a tool result.
//!
//! MCP has two channels for failure. A JSON-RPC error means the server or the
//! request is broken; clients often hide it from the model. A tool result with
//! `isError` set is shown to the model, which can correct itself. Everything a
//! caller can fix or wait out (an unknown name, no practice run yet, a file
//! over its limit) is a [`ToolError`] on the second channel, with a typed body:
//! what kind of failure, what happened, and what to call next.

use rmcp::{
    ErrorData,
    handler::server::tool::IntoCallToolResult,
    model::{CallToolResponse, CallToolResult},
};
use schemars::JsonSchema;
use serde::Serialize;

/// What went wrong, as a closed set a client can branch on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ErrorKind {
    /// The named scenario, session or task doesn't exist.
    NotFound,
    /// An argument is malformed or out of range.
    InvalidArgument,
    /// What the tool reads isn't there yet, such as a practice run's details
    /// before one has run.
    NotAvailable,
    /// A file or request is past one of the server's limits.
    TooLarge,
    /// A file exists but couldn't be read or parsed.
    Unreadable,
    /// The person the server asked (through a form) declined or cancelled.
    Declined,
    /// Nobody answered the form in time.
    TimedOut,
}

/// A failure the agent can act on.
#[derive(Debug, Clone, PartialEq, Serialize, JsonSchema, thiserror::Error)]
#[error("{message}")]
pub struct ToolError {
    /// What went wrong.
    pub kind: ErrorKind,
    /// What happened, in a sentence the agent can relay.
    pub message: String,
    /// What to do about it: usually the tool to call next.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hint: Option<String>,
}

impl ToolError {
    pub fn new(kind: ErrorKind, message: impl Into<String>) -> Self {
        let message = message.into();
        debug_assert!(!message.is_empty(), "a tool error says what happened");
        Self {
            kind,
            message,
            hint: None,
        }
    }

    /// The same failure, with what to do about it.
    pub fn hint(mut self, hint: impl Into<String>) -> Self {
        self.hint = Some(hint.into());
        self
    }

    pub fn not_found(message: impl Into<String>) -> Self {
        Self::new(ErrorKind::NotFound, message)
    }

    pub fn invalid(message: impl Into<String>) -> Self {
        Self::new(ErrorKind::InvalidArgument, message)
    }

    pub fn not_available(message: impl Into<String>) -> Self {
        Self::new(ErrorKind::NotAvailable, message)
    }

    pub fn too_large(message: impl Into<String>) -> Self {
        Self::new(ErrorKind::TooLarge, message)
    }

    pub fn unreadable(message: impl Into<String>) -> Self {
        Self::new(ErrorKind::Unreadable, message)
    }
}

/// How a tool fails: in a way the agent can act on, or because the server
/// itself broke. The first is a tool result the model sees; the second a
/// JSON-RPC error.
#[derive(Debug)]
pub enum Failure {
    Tool(ToolError),
    Server(ErrorData),
}

impl From<ToolError> for Failure {
    fn from(error: ToolError) -> Self {
        Self::Tool(error)
    }
}

impl From<ErrorData> for Failure {
    fn from(error: ErrorData) -> Self {
        Self::Server(error)
    }
}

impl IntoCallToolResult for Failure {
    fn into_call_tool_result(self) -> Result<CallToolResponse, ErrorData> {
        match self {
            Self::Tool(error) => error.into_call_tool_result(),
            Self::Server(error) => Err(error),
        }
    }
}

impl IntoCallToolResult for ToolError {
    fn into_call_tool_result(self) -> Result<CallToolResponse, ErrorData> {
        let body = serde_json::to_value(&self)
            .map_err(|e| ErrorData::internal_error(format!("tool error body: {e}"), None))?;
        Ok(CallToolResult::structured_error(body).into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_tool_error_is_a_visible_typed_result_not_a_protocol_error() {
        let error = ToolError::not_found("no scenario `x`").hint("Call `list_scenarios`.");
        let Ok(CallToolResponse::Complete(result)) = error.into_call_tool_result() else {
            panic!("a tool error is a complete tool result");
        };
        assert_eq!(result.is_error, Some(true));
        let body = result.structured_content.expect("a typed body");
        assert_eq!(body["kind"], "not_found");
        assert_eq!(body["message"], "no scenario `x`");
        assert_eq!(body["hint"], "Call `list_scenarios`.");
        // Clients without structured content read the same body as text.
        let text = &result.content[0].as_text().expect("text").text;
        assert!(text.contains("not_found"));
    }

    #[test]
    fn a_hint_is_left_out_when_there_is_none() {
        let body = serde_json::to_value(ToolError::too_large("over")).unwrap();
        assert!(body.get("hint").is_none());
        assert_eq!(body["kind"], "too_large");
    }
}
