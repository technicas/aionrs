// Core agent infrastructure: engine, session, orchestration, output sinks.

pub mod agents_md;
pub mod bootstrap;
pub mod cache_diagnostics;
pub mod cancel;
pub mod commands;
pub mod compact;
pub mod confirm;
pub mod context;
pub mod context_usage;
pub mod elicitation;
pub mod engine;
pub mod error;
pub mod memory_recall;
pub mod memory_tool;
pub mod orchestration;
pub mod output;
pub mod plan;
pub mod session;
pub(crate) mod session_memory;
pub(crate) mod side_query;
pub mod skill_tool;
pub mod spawn_tool;
pub mod spawner;
mod stream;
pub mod subagent;
pub mod task_tools;
mod tool_call;
pub mod tool_policy;
mod turn;
pub mod vcr;

// Re-export the skills crate so existing callers (aion-cli, tests) can use
// `aion_agent::skills::` without changing their import paths.
pub use aion_skills as skills;
