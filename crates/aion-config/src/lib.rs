// Configuration layer: runtime Config, ProviderCompat, auth, hooks, provider-specific configs.

pub mod agents;
pub mod auth;
pub mod compact;
pub mod compat;
pub mod config;
pub mod file_cache;
pub mod hooks;
pub mod logging;
pub mod lsp;
pub mod memory;
pub mod plan;
pub mod schema;
mod secure_fs;
pub mod session_memory;
pub mod shell;
pub mod subagent;
