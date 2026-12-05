//! MCP 的语义部分（docs/specs/rust-cli/ext.md §3）：连接管理、握手、工具包装、结果转换、instructions、
//! resources。传输经 kernel-api 的 `McpTransport`（本地实现在 env-local）。

mod app_provided;
mod config;
mod connection;
mod display;
mod manager;
mod node_config;
mod notices;
pub mod oauth;
mod oauth_hooks;
mod parse;
mod resources;
mod result;
mod retired;
mod rpc;
mod shared;
mod startup;
mod tool;
mod wait_tool;
pub(crate) mod workspaces;

pub use app_provided::{app_provided_tool, app_provided_tools};
pub use config::{
    McpIsolation, McpScope, McpServer, McpServerOptions, McpServers, McpSettings, normalize_name,
    tool_name,
};
pub use manager::{McpManager, Reconciled};
pub use node_config::{NodeMcpServer, normalize_node_server, parse_node_servers};
pub(crate) use parse::raw_isolation;
pub use parse::{EnvLookups, expand_vars, merge_scopes, parse_servers, parse_servers_keeping};
pub use retired::{is_retired_cua_server, is_retired_cua_stdio};
pub use rpc::helper_elicitation_answer;
pub use startup::{
    DEFAULT_CONNECT_WAIT_MS, DEFAULT_PREWAIT_MS, McpStartup, prewait_ms, required_servers,
    wait_for_deferrable,
};
pub use tool::app_tool;
pub(crate) use wait_tool::WaitForMcpServers;
