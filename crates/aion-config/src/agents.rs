//! User-level custom sub-agent definitions: `[agents.<name>]`.
//!
//! Only the user-level config file may define agents; project-level
//! `.aionrs.toml` entries are ignored (same trust model as `[subagent]`).
//! Validation is fail-closed and runs before any sub-agent can be spawned.

use std::collections::HashMap;

use serde::{Deserialize, Serialize};

use crate::subagent::SubagentConfig;

/// The fixed tool pool available to sub-agents. Custom agent `tools` and
/// `deny_tools` entries must be chosen from this list; `Spawn` is never part
/// of it (sub-agents cannot spawn nested sub-agents).
pub const BASE_SUBAGENT_TOOLS: &[&str] = &["Read", "Write", "Edit", "ExecCommand", "Grep", "Glob"];

/// Built-in agent names that cannot be redefined through `[agents]`.
pub const RESERVED_AGENT_NAMES: &[&str] = &["general", "explore", "verifier", "fork"];

/// Maximum accepted size of a custom agent `system_prompt` in bytes.
pub const MAX_AGENT_SYSTEM_PROMPT_BYTES: usize = 8 * 1024;

const MAX_AGENT_NAME_CHARS: usize = 32;

/// One `[agents.<name>]` table in the user-level config file.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentConfig {
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub system_prompt: Option<String>,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub max_turns: Option<usize>,
    #[serde(default)]
    pub max_output_tokens: Option<u32>,
    /// Optional allow-list within the six-tool sub-agent pool. Omit it to
    /// inherit the parent policy; an explicit empty list grants no tools.
    #[serde(default)]
    pub tools: Option<Vec<String>>,
    #[serde(default)]
    pub deny_tools: Option<Vec<String>>,
    #[serde(default)]
    pub read_only: Option<bool>,
    #[serde(default)]
    pub memory: Option<String>,
}

/// Validate every custom agent definition against the resolved `[subagent]`
/// limits. Returns the first error with the offending agent and field named.
pub fn validate_agents(agents: &HashMap<String, AgentConfig>, limits: &SubagentConfig) -> Result<(), String> {
    let mut names: Vec<&String> = agents.keys().collect();
    names.sort();
    for name in names {
        let config = &agents[name];
        validate_agent_name(name)?;
        validate_tool_list(name, "tools", config.tools.as_deref())?;
        validate_tool_list(name, "deny_tools", config.deny_tools.as_deref())?;
        if let Some(max_turns) = config.max_turns
            && !(1..=limits.max_turns).contains(&max_turns)
        {
            return Err(format!(
                "agent '{name}': max_turns must be between 1 and {}",
                limits.max_turns
            ));
        }
        if let Some(max_tokens) = config.max_output_tokens
            && !(SubagentConfig::MIN_MAX_OUTPUT_TOKENS..=limits.max_output_tokens).contains(&max_tokens)
        {
            return Err(format!(
                "agent '{name}': max_output_tokens must be between {} and {}",
                SubagentConfig::MIN_MAX_OUTPUT_TOKENS,
                limits.max_output_tokens
            ));
        }
        if let Some(prompt) = config.system_prompt.as_deref()
            && prompt.len() > MAX_AGENT_SYSTEM_PROMPT_BYTES
        {
            return Err(format!(
                "agent '{name}': system_prompt exceeds {MAX_AGENT_SYSTEM_PROMPT_BYTES} bytes"
            ));
        }
        if let Some(memory) = config.memory.as_deref() {
            let normalized = memory.trim().to_ascii_lowercase();
            if !normalized.is_empty() && normalized != "none" {
                return Err(format!(
                    "agent '{name}': memory scopes are not supported yet; only 'none' is accepted"
                ));
            }
        }
    }
    Ok(())
}

fn validate_agent_name(name: &str) -> Result<(), String> {
    if RESERVED_AGENT_NAMES.contains(&name) {
        return Err(format!(
            "agent '{name}': reserved built-in agent name; choose a different name"
        ));
    }
    let valid = !name.is_empty()
        && name.chars().count() <= MAX_AGENT_NAME_CHARS
        && name
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
        && name
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-');
    if !valid {
        return Err(format!(
            "agent '{name}': invalid name; expected [a-z0-9][a-z0-9_-]{{0,{}}} (max {MAX_AGENT_NAME_CHARS} characters)",
            MAX_AGENT_NAME_CHARS - 1
        ));
    }
    Ok(())
}

fn validate_tool_list(name: &str, field: &str, tools: Option<&[String]>) -> Result<(), String> {
    let Some(tools) = tools else {
        return Ok(());
    };
    for tool in tools {
        if !BASE_SUBAGENT_TOOLS.contains(&tool.as_str()) {
            return Err(format!(
                "agent '{name}': unknown tool '{tool}' in {field} (allowed: {})",
                BASE_SUBAGENT_TOOLS.join(", ")
            ));
        }
    }
    Ok(())
}

#[cfg(test)]
#[path = "agents_test.rs"]
mod agents_test;
