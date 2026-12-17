//! Errors a tool returns to the client. Messages never contain Stalwart's
//! response bodies or credentials.

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ToolError {
    InvalidId,
    InvalidArgument(String),
    NotFound,
    UpstreamAuth,
    Upstream,
}

impl ToolError {
    pub fn code(&self) -> &'static str {
        match self {
            ToolError::InvalidId => "invalid_id",
            ToolError::InvalidArgument(_) => "invalid_argument",
            ToolError::NotFound => "not_found",
            ToolError::UpstreamAuth => "upstream_auth",
            ToolError::Upstream => "upstream_error",
        }
    }

    pub fn message(&self) -> String {
        match self {
            ToolError::InvalidId => "the id is not valid for this account".into(),
            ToolError::InvalidArgument(m) => m.clone(),
            ToolError::NotFound => "no such item".into(),
            ToolError::UpstreamAuth => {
                "Stalwart rejected the server's app password (wrong or expired)".into()
            }
            ToolError::Upstream => "Stalwart could not be reached or answered with an error".into(),
        }
    }

    pub fn to_json(&self) -> serde_json::Value {
        serde_json::json!({"error": self.code(), "message": self.message()})
    }
}
