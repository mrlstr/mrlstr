//! MCP server for Mr. Lister: the loopback HTTP transport, the tool
//! registry, and the dispatch boundary between rmcp and `mrlstr-core`.

pub mod dispatch;
pub mod error;
pub mod http;
pub mod registry;

pub use dispatch::Context;
pub use error::ToolError;
pub use http::{Limits, ServerHandle, serve_http, serve_http_with};

use std::{
    future::{Future, ready},
    sync::Arc,
};

use mrlstr_core::AgentSession;
use rmcp::{
    ErrorData, RoleServer, ServerHandler,
    model::{
        CallToolRequestParams, CallToolResponse, CallToolResult, Implementation,
        ListResourcesResult, ListToolsResult, PaginatedRequestParams, ReadResourceRequestParams,
        ReadResourceResponse, ServerCapabilities, ServerConfig,
    },
    service::RequestContext,
};

/// The rmcp handler. With no [`Context`] (the bare stdio scaffold) every
/// tool call fails closed; with one, calls go through the dispatcher under
/// the session the HTTP guard placed in the request extensions.
#[derive(Clone, Default)]
pub struct Server {
    context: Option<Arc<Context>>,
}

impl std::fmt::Debug for Server {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("Server")
            .field("dispatching", &self.context.is_some())
            .finish()
    }
}

impl Server {
    /// A server that dispatches through `context`.
    pub fn new(context: Arc<Context>) -> Self {
        Self {
            context: Some(context),
        }
    }

    /// The verified session the HTTP guard attached, if any.
    fn session(context: &RequestContext<RoleServer>) -> Option<Arc<AgentSession>> {
        context
            .extensions
            .get::<axum::http::request::Parts>()
            .and_then(|parts| parts.extensions.get::<Arc<AgentSession>>())
            .cloned()
    }
}

impl ServerHandler for Server {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(
            ServerCapabilities::builder()
                .enable_tools()
                .enable_resources()
                .build(),
        )
        .with_server_info(Implementation::new("mrlstr-mcp", env!("CARGO_PKG_VERSION")))
        .with_instructions(
            "Mr. Lister keeps the user's Lists. Call whoami first; pair_request and \
             pair_complete when you hold no token. Every Space is reached through a Grant.",
        )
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
        request: CallToolRequestParams,
        context: RequestContext<RoleServer>,
    ) -> impl Future<Output = Result<CallToolResponse, ErrorData>> + Send + '_ {
        let session = Self::session(&context);
        let dispatcher = self.context.clone();
        async move {
            if registry::find(&request.name).is_none() {
                return Err(ErrorData::invalid_params("unknown tool", None));
            }
            let Some(dispatcher) = dispatcher else {
                return Err(ErrorData::internal_error(
                    "this server has no Profile to dispatch into",
                    None,
                ));
            };
            let name = request.name.to_string();
            let arguments = request.arguments.unwrap_or_default();
            // Core reads and writes block; keep them off the runtime threads.
            // The job owns a clone of mcp.lock: cancelling this future does
            // not stop a running job, and the lock must outlive it.
            let lock = dispatcher.lock.clone();
            let result = tokio::task::spawn_blocking(move || {
                let result = dispatcher.call(&name, session.as_deref(), &arguments);
                drop(lock);
                result
            })
            .await
            .map_err(|_| ErrorData::internal_error(error::INTERNAL_MESSAGE, None))?;
            Ok(match result {
                Ok(value) => CallToolResult::structured(value),
                Err(error) => CallToolResult::structured_error(error.to_value()),
            }
            .into())
        }
    }

    fn read_resource(
        &self,
        _request: ReadResourceRequestParams,
        _context: RequestContext<RoleServer>,
    ) -> impl Future<Output = Result<ReadResourceResponse, ErrorData>> + Send + '_ {
        ready(Err(ErrorData::resource_not_found(
            "resources arrive with the read tools",
            None,
        )))
    }
}

/// Serve the fail-closed scaffold over MCP stdio; the bridge replaces this.
///
/// # Errors
/// Returns transport or protocol errors during initialization or serving.
pub async fn serve_stdio() -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    use rmcp::ServiceExt;
    let service = Server::default().serve(rmcp::transport::stdio()).await?;
    service.waiting().await?;
    Ok(())
}
