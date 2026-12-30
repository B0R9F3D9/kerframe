//! Headless MCP control-channel contracts shared by GUI and future headless hosts.

pub mod audio;
mod bridge;

pub use bridge::{
    Bridge, BridgeConfig, Delivery, McpBridgeStatus, McpView, UiControlError, UiEvent, UiMcpRequest,
};
