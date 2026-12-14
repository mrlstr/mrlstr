//! MCP protocol scaffold. All domain handlers fail closed until M3 grants exist.

pub mod http;
pub mod registry;

pub use http::{Limits, ServerHandle, serve_http, serve_http_with};

use std::future::{Future, ready};

use rmcp::{
    ErrorData, RoleServer, ServerHandler,
    model::{
        CallToolRequestParams, CallToolResponse, Implementation, ListResourcesResult,
        ListToolsResult, PaginatedRequestParams, ReadResourceRequestParams, ReadResourceResponse,
        ServerCapabilities, ServerConfig,
    },
    service::RequestContext,
};

/// An M0 server with no profile handle and no access to user data.
#[derive(Debug, Clone, Default)]
pub struct Server;

impl ServerHandler for Server {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(
            ServerCapabilities::builder()
                .enable_tools()
                .enable_resources()
                .build(),
        )
        .with_server_info(Implementation::new("mrlstr-mcp", env!("CARGO_PKG_VERSION")))
        .with_instructions("M0 scaffold only. Tools and resources are not implemented.")
    }

    fn list_tools(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> impl Future<Output = Result<ListToolsResult, ErrorData>> + Send + '_ {
        ready(Ok(ListToolsResult::with_all_items(registry::tools())))
    }

    fn list_resources(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> impl Future<Output = Result<ListResourcesResult, ErrorData>> + Send + '_ {
        ready(Ok(ListResourcesResult::with_all_items(
            registry::resources(),
        )))
    }

    fn call_tool(
        &self,
        _request: CallToolRequestParams,
        _context: RequestContext<RoleServer>,
    ) -> impl Future<Output = Result<CallToolResponse, ErrorData>> + Send + '_ {
        // TODO(M3-HANDLERS): dispatch only through a granted mrlstr-core profile handle.
        ready(Err(ErrorData::internal_error(
            "M3-HANDLERS: domain tools are not implemented",
            None,
        )))
    }

    fn read_resource(
        &self,
        _request: ReadResourceRequestParams,
        _context: RequestContext<RoleServer>,
    ) -> impl Future<Output = Result<ReadResourceResponse, ErrorData>> + Send + '_ {
        // TODO(M3-RESOURCES): resolve resources inside the active granted profile.
        ready(Err(ErrorData::internal_error(
            "M3-RESOURCES: domain resources are not implemented",
            None,
        )))
    }
}

/// Serve the same fail-closed scaffold over MCP stdio.
///
/// # Errors
/// Returns transport or protocol errors during initialization or serving.
pub async fn serve_stdio() -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    use rmcp::ServiceExt;
    // TODO(M3-BRIDGE): replace direct serving with forwarding to authenticated loopback HTTP.
    let service = Server.serve(rmcp::transport::stdio()).await?;
    service.waiting().await?;
    Ok(())
}
