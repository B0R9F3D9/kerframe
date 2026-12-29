use crate::{McpError, McpHost};
use rmcp::{
    RoleServer, ServerHandler,
    model::{
        CallToolRequestParams, CallToolResponse, Implementation, ServerCapabilities, ServerConfig,
    },
    service::RequestContext,
};
use std::{
    sync::Arc,
    time::{Instant, SystemTime, UNIX_EPOCH},
};
use tokio::sync::mpsc;

pub struct McpCommandLogEntry {
    pub tool: String,
    pub status: &'static str,
    pub duration_ms: u128,
    pub timestamp_unix_s: u64,
}

#[derive(Clone)]
pub(crate) struct Server {
    pub host: Arc<dyn McpHost>,
    pub log: mpsc::Sender<McpCommandLogEntry>,
}

async fn dispatch(
    _host: &dyn McpHost,
    _request: CallToolRequestParams,
) -> Result<CallToolResponse, McpError> {
    Err(McpError::Unsupported("Unknown tool".into()))
}

impl ServerHandler for Server {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
            .with_server_info(Implementation::new("kerframe", env!("CARGO_PKG_VERSION")))
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        _context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, rmcp::ErrorData> {
        let start = Instant::now();
        let tool = request.name.chars().take(80).collect();
        let result = dispatch(self.host.as_ref(), request).await;
        let _ = self.log.try_send(McpCommandLogEntry {
            tool,
            status: if result.is_ok() { "ok" } else { "error" },
            duration_ms: start.elapsed().as_millis(),
            timestamp_unix_s: SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_secs(),
        });

        result.map_err(Into::into)
    }
}
