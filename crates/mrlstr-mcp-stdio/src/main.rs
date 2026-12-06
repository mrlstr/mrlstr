//! Stdio wrapper for the fail-closed M0 MCP server.

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    mrlstr_mcp::serve_stdio().await
}
