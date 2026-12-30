//! Live editor MCP protocol and local transports.
#![forbid(unsafe_code)]

mod error;
mod host;
mod server;
mod tools;
mod transport;

pub use error::McpError;
pub use host::{HostProjectSnapshot, McpHost, PeaksRequest, SilenceRequest};
pub use server::McpCommandLogEntry;
pub use transport::{McpServerHandle, McpServerStatus, start_server};
