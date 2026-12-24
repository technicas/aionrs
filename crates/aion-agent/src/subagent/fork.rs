//! Context-fork sub-agents (`subagent_type: "fork"`).
//!
//! A fork inherits the parent's rendered system prompt, conversation history,
//! current tool set, tool policy and model so its first provider request
//! shares the parent's prefix byte-for-byte. Tools are kept identical at the
//! definition level; a runtime denial set blocks recursive spawning,
//! sub-agent management, background task management, questions and plan mode.
//!
//! Distinct from the skill fork (`Spawner::spawn_fork`), which starts with a
//! fresh context and only a skill prompt.

use std::collections::BTreeSet;

use aion_config::compat::ProviderCompat;
use aion_tools::registry::ToolRegistry;
use aion_types::llm::ThinkingConfig;
use aion_types::message::{Message, Role};

use crate::tool_policy::ToolPolicy;

/// Default max turns for a fork when the task omits `max_turns`.
pub const FORK_DEFAULT_MAX_TURNS: usize = 50;

/// Tools that are advertised to a fork (identical definitions to the parent)
/// but rejected at execution time. `Spawn` and every sub-agent lifecycle tool
/// prevent recursion; background and question/plan tools are rejected because
/// a background fork has no interactive channel or manager of its own.
pub const FORK_DENIED_TOOLS: &[&str] = &[
    "Spawn",
    "ListAgents",
    "SendMessage",
    "WaitAgent",
    "InterruptAgent",
    "ResumeAgent",
    "CloseAgent",
    "AskUserQuestion",
    "EnterPlanMode",
    "ExitPlanMode",
    "TaskOutput",
    "TaskStop",
    "BashOutput",
    "KillShell",
    "ListBackgroundTasks",
    "Monitor",
];

/// Instruction prepended to the fork's first user message. Kept out of the
/// system prompt so the system bytes match the parent request.
pub const FORK_PREAMBLE: &str = "\
You are a forked background sub-agent. You inherit the parent conversation context, system \
prompt, tools, and model; your final reply is returned to the parent. You run in the background \
and must complete the requested task directly with the tools available to you. You cannot spawn \
or manage other sub-agents and cannot manage background tasks: calls to Spawn and the sub-agent \
or background tools are rejected, shell commands cannot be started in the background, and \
question/plan tools are unavailable. Work with the inherited context, avoid repeating work the \
parent already did, and return a concise, evidence-based result.";

/// Return the runtime denial set for a fork. When the parent requires explicit
/// approval for `ExecCommand`, sub-agents cannot gain that approval channel, so
/// `ExecCommand` is denied fail-closed just like other sub-agent types.
pub fn fork_denied_tools(exec_command_requires_explicit_approval: bool) -> BTreeSet<String> {
    let mut denied: BTreeSet<String> = FORK_DENIED_TOOLS.iter().map(|name| (*name).to_string()).collect();
    if exec_command_requires_explicit_approval {
        denied.insert("ExecCommand".to_string());
    }
    denied
}

/// Parent state captured at the moment a tool round runs, before the current
/// assistant tool-use batch is added back as an unpaired tail.
#[derive(Clone)]
pub struct ForkSnapshot {
    /// Parent rendered system prompt (base system prompt; the parent is never
    /// in plan mode while `Spawn` is callable).
    pub system_prompt: String,
    /// Parent conversation history with the trailing assistant tool-use
    /// message removed (see [`history_for_fork`]).
    pub messages: Vec<Message>,
    /// Parent runtime model.
    pub model: String,
    /// Parent runtime tool policy.
    pub tool_policy: ToolPolicy,
    /// Shared clone of the parent tool registry (instances are shared).
    pub tools: ToolRegistry,
    pub max_tokens: Option<u32>,
    pub thinking: Option<ThinkingConfig>,
    pub compat: ProviderCompat,
    /// Parent local context estimate at snapshot time.
    pub parent_context_usage: u64,
}

impl ForkSnapshot {
    /// Build the first user message for a fork task.
    pub fn first_user_message(&self, task_prompt: &str) -> String {
        format!("{FORK_PREAMBLE}\n\n{task_prompt}")
    }
}

/// Strip the trailing assistant message (the current tool-use batch) so the
/// forked history ends on a completed turn and remains valid for the provider.
pub fn history_for_fork(messages: &[Message]) -> Vec<Message> {
    let mut history = messages.to_vec();
    if matches!(history.last().map(|message| message.role), Some(Role::Assistant)) {
        history.pop();
    }
    history
}

#[cfg(test)]
#[path = "fork_test.rs"]
mod fork_test;
