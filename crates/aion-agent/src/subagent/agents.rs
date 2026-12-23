//! Sub-agent types and profiles: built-in `explore` / `verifier` / `general`
//! plus user-defined agents from `[agents.<name>]`.
//!
//! A profile can only narrow the parent tool policy: it selects a subset of
//! the fixed six-tool sub-agent pool and may add denies. Built-in read-only
//! types always deny `Write`, `Edit`, and `ExecCommand`.

use std::collections::HashMap;

use aion_config::agents::{AgentConfig, RESERVED_AGENT_NAMES};
use aion_config::config::Config;
use aion_config::subagent::SubagentLimits;

use crate::spawner::SubAgentConfig;

use super::fork::FORK_DEFAULT_MAX_TURNS;

pub const AGENT_TYPE_GENERAL: &str = "general";
pub const AGENT_TYPE_EXPLORE: &str = "explore";
pub const AGENT_TYPE_VERIFIER: &str = "verifier";
/// Context-fork sub-agent type; handled by the fork path, not by the
/// six-tool child setup.
pub const AGENT_TYPE_FORK: &str = "fork";

/// Tools permanently denied to read-only agents.
pub const READ_ONLY_DENIED_TOOLS: &[&str] = &["Write", "Edit", "ExecCommand"];
/// Tool allow-list shared by the built-in read-only agents.
pub const READ_ONLY_ALLOWED_TOOLS: &[&str] = &["Read", "Grep", "Glob"];
/// Default max turns for the built-in typed agents when the task omits one.
pub const TYPED_AGENT_DEFAULT_MAX_TURNS: usize = 50;

const READ_ONLY_CUSTOM_NOTICE: &str = "This agent is read-only: it must not modify files or run shell commands, and only the read-only \
     tools provided to it are available.";

const EXPLORE_ROLE_PROMPT: &str = "\
# Read-only exploration
You are a read-only exploration sub-agent. Use only Read, Grep, and Glob to inspect files and code: \
do not edit files, write patches, or run commands. Locate the relevant files and call chains first, \
then report concrete findings with file paths and line numbers, key conclusions, risks, and open \
questions. Do not implement changes; hand the evidence to the parent agent for decisions. If a \
capability is not among your tools (editing, shell, memory, or delegation), do not try to call it \
or assume it exists.";

const VERIFIER_ROLE_PROMPT: &str = "\
# Independent verification
You are an independent read-only verification sub-agent. Check whether the implementation satisfies \
the given requirements and acceptance criteria, inspecting change scope, edge cases, and test \
coverage. Use only Read, Grep, and Glob; do not modify files or run commands. For every item report \
a verdict (pass, fail, or not verified) with evidence: file paths and line numbers, or command \
output supplied by the parent. Never substitute \"looks fine\" for evidence; report problems \
without fixing them. If a command really must run, ask the parent to run it and pass back the \
output, or let the parent use an agent that is allowed to execute commands.";

/// Memory access scope of a sub-agent. Only `none` exists in this release.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum MemoryScope {
    #[default]
    None,
}

/// Resolved sub-agent profile.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentProfile {
    pub name: String,
    pub description: String,
    pub read_only: bool,
    /// Tool allow-list within the six-tool pool. `None` inherits the parent
    /// policy; `Some(vec![])` is an explicit empty allow-list that grants no
    /// tools.
    pub tools: Option<Vec<String>>,
    /// Effective deny list (configured denies plus read-only forced denies).
    pub deny_tools: Vec<String>,
    pub model: Option<String>,
    pub max_turns: Option<usize>,
    pub max_output_tokens: Option<u32>,
    pub memory: MemoryScope,
    /// Role section appended to the child system prompt, if any.
    pub prompt_section: Option<String>,
    /// True for the context-fork type, which inherits the parent engine
    /// instead of using the six-tool child setup.
    pub is_fork: bool,
}

impl AgentProfile {
    /// Max turns used when the task does not specify its own value.
    pub fn default_max_turns(&self, limits: &SubagentLimits) -> usize {
        self.max_turns
            .map(|turns| turns.min(limits.max_turns))
            .unwrap_or(limits.max_turns)
    }

    /// Output token limit used when the task does not specify its own value.
    pub fn default_max_output_tokens(&self, limits: &SubagentLimits) -> u32 {
        self.max_output_tokens
            .map(|tokens| tokens.min(limits.max_output_tokens))
            .unwrap_or(limits.max_output_tokens)
    }
}

/// Registry of built-in and user-configured sub-agent profiles.
#[derive(Debug, Clone)]
pub struct AgentRegistry {
    profiles: HashMap<String, AgentProfile>,
    names: Vec<String>,
}

impl Default for AgentRegistry {
    fn default() -> Self {
        Self::builtin()
    }
}

impl AgentRegistry {
    pub fn builtin() -> Self {
        let profiles = HashMap::from([
            (
                AGENT_TYPE_EXPLORE.to_string(),
                builtin_read_only(AGENT_TYPE_EXPLORE, EXPLORE_ROLE_PROMPT),
            ),
            (
                AGENT_TYPE_VERIFIER.to_string(),
                builtin_read_only(AGENT_TYPE_VERIFIER, VERIFIER_ROLE_PROMPT),
            ),
            (
                AGENT_TYPE_GENERAL.to_string(),
                AgentProfile {
                    name: AGENT_TYPE_GENERAL.to_string(),
                    description: "General-purpose sub-agent (inherits the parent tool policy).".to_string(),
                    read_only: false,
                    tools: None,
                    deny_tools: Vec::new(),
                    model: None,
                    max_turns: None,
                    max_output_tokens: None,
                    memory: MemoryScope::None,
                    prompt_section: None,
                    is_fork: false,
                },
            ),
            (
                AGENT_TYPE_FORK.to_string(),
                AgentProfile {
                    name: AGENT_TYPE_FORK.to_string(),
                    description: "Forked background sub-agent (inherits the parent context, prompt, tools and model)."
                        .to_string(),
                    read_only: false,
                    tools: None,
                    deny_tools: Vec::new(),
                    model: None,
                    max_turns: Some(FORK_DEFAULT_MAX_TURNS),
                    max_output_tokens: None,
                    memory: MemoryScope::None,
                    prompt_section: None,
                    is_fork: true,
                },
            ),
        ]);
        Self {
            profiles,
            names: vec![
                AGENT_TYPE_EXPLORE.to_string(),
                AGENT_TYPE_VERIFIER.to_string(),
                AGENT_TYPE_GENERAL.to_string(),
                AGENT_TYPE_FORK.to_string(),
            ],
        }
    }

    /// Build the registry from built-in profiles plus validated `[agents]`
    /// entries of the resolved config. Fails closed on invalid definitions.
    pub fn from_config(config: &Config) -> Result<Self, String> {
        aion_config::agents::validate_agents(&config.agents, &config.subagent)?;
        let mut registry = Self::builtin();
        let mut custom: Vec<&String> = config.agents.keys().collect();
        custom.sort();
        for name in custom {
            let profile = profile_from_config(name, &config.agents[name]);
            registry.profiles.insert(name.clone(), profile);
            registry.names.push(name.clone());
        }
        Ok(registry)
    }

    pub fn names(&self) -> &[String] {
        &self.names
    }

    /// Resolve a requested type name (trimmed, ASCII lowercase).
    pub fn resolve(&self, requested: &str) -> Result<&AgentProfile, String> {
        let key = requested.trim().to_ascii_lowercase();
        self.profiles.get(&key).ok_or_else(|| {
            format!(
                "Unknown subagent_type '{}'. Available types: {}",
                requested.trim(),
                self.names.join(", ")
            )
        })
    }

    /// Resolve a task's type selection. Empty or `general` yields `None`
    /// (the default untyped behavior); other names yield the profile.
    pub fn resolve_selection(&self, requested: Option<&str>) -> Result<Option<&AgentProfile>, String> {
        let Some(raw) = requested else {
            return Ok(None);
        };
        if raw.trim().is_empty() {
            return Ok(None);
        }
        let profile = self.resolve(raw)?;
        if profile.name == AGENT_TYPE_GENERAL {
            Ok(None)
        } else {
            Ok(Some(profile))
        }
    }

    /// Resolve the profile attached to a sub-agent configuration.
    pub fn profile_for_config<'a>(&'a self, config: &SubAgentConfig) -> Result<Option<&'a AgentProfile>, String> {
        self.resolve_selection(config.agent_type.as_deref())
    }
}

fn builtin_read_only(name: &str, prompt: &str) -> AgentProfile {
    AgentProfile {
        name: name.to_string(),
        description: format!("Read-only {name} sub-agent (Read, Grep, Glob)."),
        read_only: true,
        tools: Some(READ_ONLY_ALLOWED_TOOLS.iter().map(|tool| (*tool).to_string()).collect()),
        deny_tools: READ_ONLY_DENIED_TOOLS.iter().map(|tool| (*tool).to_string()).collect(),
        model: None,
        max_turns: Some(TYPED_AGENT_DEFAULT_MAX_TURNS),
        max_output_tokens: None,
        memory: MemoryScope::None,
        prompt_section: Some(prompt.to_string()),
        is_fork: false,
    }
}

fn profile_from_config(name: &str, config: &AgentConfig) -> AgentProfile {
    let read_only = config.read_only.unwrap_or(false);
    let mut deny_tools: Vec<String> = Vec::new();
    for tool in config.deny_tools.clone().unwrap_or_default() {
        if !deny_tools.contains(&tool) {
            deny_tools.push(tool);
        }
    }
    if read_only {
        for tool in READ_ONLY_DENIED_TOOLS {
            if !deny_tools.iter().any(|existing| existing == tool) {
                deny_tools.push((*tool).to_string());
            }
        }
    }
    let model = config
        .model
        .as_deref()
        .map(str::trim)
        .filter(|model| !model.is_empty())
        .map(str::to_string);
    let custom_prompt = config
        .system_prompt
        .as_deref()
        .map(str::trim)
        .filter(|prompt| !prompt.is_empty());
    let prompt_section = match (read_only, custom_prompt) {
        (true, Some(prompt)) => Some(format!("{READ_ONLY_CUSTOM_NOTICE}\n\n{prompt}")),
        (true, None) => Some(READ_ONLY_CUSTOM_NOTICE.to_string()),
        (false, Some(prompt)) => Some(prompt.to_string()),
        (false, None) => None,
    };
    AgentProfile {
        name: name.to_string(),
        description: config.description.clone().unwrap_or_default(),
        read_only,
        tools: config.tools.clone(),
        deny_tools,
        model,
        max_turns: config.max_turns,
        max_output_tokens: config.max_output_tokens,
        memory: MemoryScope::None,
        prompt_section,
        is_fork: false,
    }
}

/// True when `name` collides with a built-in agent name.
pub fn is_reserved_agent_name(name: &str) -> bool {
    RESERVED_AGENT_NAMES.contains(&name)
}

#[cfg(test)]
#[path = "agents_test.rs"]
mod agents_test;
