//! The MCP server for AI agents.

mod errors;
mod output;
mod tools;
mod upload;

use std::sync::Arc;

use rmcp::transport::streamable_http_server::{
    StreamableHttpServerConfig, StreamableHttpService, session::never::NeverSessionManager,
};

use crate::server::AppState;

pub(crate) use upload::upload;

pub(crate) fn service(state: AppState) -> StreamableHttpService<tools::Tools, NeverSessionManager> {
    let mut config = StreamableHttpServerConfig::default();
    config.legacy_session_mode = false;
    // No stream stays open, which would delay the shutdown.
    config.json_response = true;
    // `guard::mcp` checks the host.
    let config = config.disable_allowed_hosts();
    let tools = tools::Tools::new(state);
    StreamableHttpService::new(
        move || Ok(tools.clone()),
        Arc::new(NeverSessionManager::default()),
        config,
    )
}
