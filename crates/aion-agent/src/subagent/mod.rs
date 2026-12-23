// Session-scoped sub-agent lifecycle: manager, driver runtime, state records,
// and lifecycle tools (ListAgents / SendMessage / WaitAgent / InterruptAgent /
// ResumeAgent / CloseAgent).

pub mod agents;
pub(crate) mod approval;
pub mod fork;
mod manager;
pub(crate) mod notifier;
mod runtime;
mod state;
pub(crate) mod steps;
mod tools;

pub use agents::{
    AGENT_TYPE_EXPLORE, AGENT_TYPE_FORK, AGENT_TYPE_GENERAL, AGENT_TYPE_VERIFIER, AgentProfile, AgentRegistry,
};
pub use fork::{
    FORK_DEFAULT_MAX_TURNS, FORK_DENIED_TOOLS, FORK_PREAMBLE, ForkSnapshot, fork_denied_tools, history_for_fork,
};
pub use manager::{
    CloseOutcome, DEFAULT_RESUME_PROMPT, InterruptOutcome, MAX_MESSAGE_BYTES, ResumeOutcome, SendOutcome,
    SubagentManager,
};
pub(crate) use notifier::SubagentNotifier;
pub use state::SubagentSnapshot;
pub use tools::{
    CLOSE_AGENT_TOOL_NAME, CloseAgentTool, INTERRUPT_AGENT_TOOL_NAME, InterruptAgentTool, LIST_AGENTS_TOOL_NAME,
    ListAgentsTool, RESUME_AGENT_TOOL_NAME, ResumeAgentTool, SEND_MESSAGE_TOOL_NAME, SUBAGENT_TOOL_NAMES,
    SendMessageTool, WAIT_AGENT_TOOL_NAME, WAIT_DEFAULT_TIMEOUT_MS, WAIT_MAX_TIMEOUT_MS, WAIT_RESULT_MAX_CHARS,
    WaitAgentTool,
};

#[cfg(test)]
#[path = "test_support.rs"]
pub(crate) mod test_support;
