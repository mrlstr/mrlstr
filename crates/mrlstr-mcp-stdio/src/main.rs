//! `mrlstr-mcp-stdio`: a pure forwarder from a stdio MCP client to the
//! desktop app's loopback HTTP server. It holds no auth, Grant, or tool
//! logic; see `docs/spec/m3-mcp.md` "stdio bridge".

use std::process::ExitCode;

use mrlstr_mcp_stdio::{Bridge, Options, Outcome};

#[tokio::main(flavor = "current_thread")]
async fn main() -> ExitCode {
    let options = match Options::from_args(std::env::args().skip(1)) {
        Ok(options) => options,
        Err(message) => {
            eprintln!("mrlstr-mcp-stdio: {message}");
            return ExitCode::from(2);
        }
    };
    let bridge = match Bridge::start(&options, std::env::var_os("MRLSTR_TOKEN")) {
        Ok(bridge) => bridge,
        Err(message) => {
            eprintln!("mrlstr-mcp-stdio: {message}");
            return ExitCode::from(1);
        }
    };
    let stdin = tokio::io::stdin();
    let stdout = tokio::io::stdout();
    match bridge.run(stdin, stdout).await {
        Outcome::Closed => ExitCode::SUCCESS,
        Outcome::NotRunning => {
            eprintln!("mrlstr-mcp-stdio: Mr. Lister is not running");
            ExitCode::from(1)
        }
        Outcome::Io => ExitCode::from(1),
    }
}
