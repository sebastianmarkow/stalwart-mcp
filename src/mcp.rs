//! MCP handler: tool list and dispatch.

use std::sync::Arc;

use rmcp::handler::server::ServerHandler;
use rmcp::model::{
    CallToolRequestParams, CallToolResponse, CallToolResult, ContentBlock, Implementation,
    ListToolsResult, PaginatedRequestParams, ServerCapabilities, ServerConfig, Tool,
};
use rmcp::service::{RequestContext, RoleServer};
use rmcp::transport::streamable_http_server::session::local::LocalSessionManager;
use rmcp::transport::streamable_http_server::{StreamableHttpServerConfig, StreamableHttpService};
use serde_json::Value;

use crate::config::Config;
use crate::error::ToolError;
use crate::http::ClientName;
use crate::tools::{self, Ctx};

/// Maximum request body accepted on `/mcp`.
pub const BODY_LIMIT: usize = 256 * 1024;

#[derive(Clone)]
pub struct McpHandler {
    ctx: Arc<Ctx>,
}

fn client_name(context: &RequestContext<RoleServer>) -> String {
    context
        .extensions
        .get::<axum::http::request::Parts>()
        .and_then(|parts| parts.extensions.get::<ClientName>())
        .map(|c| c.0.clone())
        .unwrap_or_default()
}

pub fn result(r: Result<Value, ToolError>) -> CallToolResponse {
    match r {
        Ok(v) => CallToolResult::success(vec![ContentBlock::text(v.to_string())]).into(),
        Err(e) => CallToolResult::error(vec![ContentBlock::text(e.to_json().to_string())]).into(),
    }
}

impl ServerHandler for McpHandler {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build()).with_server_info(
            Implementation::new("stalwart-mcp", env!("CARGO_PKG_VERSION")),
        )
    }

    async fn list_tools(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, rmcp::ErrorData> {
        let tools: Vec<Tool> = tools::specs()
            .into_iter()
            .map(|t| Tool::new(t.name, t.description, Arc::new(t.input_schema)))
            .collect();
        Ok(ListToolsResult::with_all_items(tools))
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, rmcp::ErrorData> {
        let client = client_name(&context);
        let args = Value::Object(request.arguments.unwrap_or_default());
        let out: Result<Value, ToolError> = tools::call(&self.ctx, &request.name, args).await;
        tracing::info!(client, tool = %request.name, ok = out.is_ok(), "tool call");
        Ok(result(out))
    }
}

pub fn service(cfg: Arc<Config>) -> StreamableHttpService<McpHandler, LocalSessionManager> {
    let config = StreamableHttpServerConfig::default()
        .with_legacy_session_mode(false)
        .with_json_response(true)
        .with_allowed_hosts(cfg.allowed_hosts.clone())
        .with_allowed_origins(cfg.allowed_origins.clone())
        .enforce_origin_validation()
        .with_max_request_body_bytes(BODY_LIMIT);
    let ctx = Arc::new(Ctx::new(cfg));
    StreamableHttpService::new(
        move || Ok(McpHandler { ctx: ctx.clone() }),
        Arc::new(LocalSessionManager::default()),
        config,
    )
}
