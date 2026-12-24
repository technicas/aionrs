use crate::types::SkillSource;
use aion_config::hooks::{HookDef, HooksConfig};

/// A single hook command extracted from skill frontmatter.
/// Only command-type hooks are supported; prompt/http/agent are silently skipped.
pub struct SkillHookCommand {
    pub command: String,
    /// Tool name glob pattern; None means match all tools.
    pub matcher: Option<String>,
    /// Timeout in seconds (converted to ms when building HookDef).
    pub timeout_secs: Option<u64>,
}

/// Parsed hooks from a skill's frontmatter, grouped by event.
#[derive(Default)]
pub struct SkillHooksConfig {
    pub pre_tool_use: Vec<SkillHookCommand>,
    pub post_tool_use: Vec<SkillHookCommand>,
    pub post_tool_use_failure: Vec<SkillHookCommand>,
    pub stop: Vec<SkillHookCommand>,
    pub session_start: Vec<SkillHookCommand>,
    pub user_prompt_submit: Vec<SkillHookCommand>,
    pub pre_compact: Vec<SkillHookCommand>,
    pub subagent_start: Vec<SkillHookCommand>,
    pub subagent_stop: Vec<SkillHookCommand>,
    pub permission_request: Vec<SkillHookCommand>,
}

impl SkillHooksConfig {
    fn is_empty(&self) -> bool {
        let groups = [
            &self.pre_tool_use,
            &self.post_tool_use,
            &self.post_tool_use_failure,
            &self.stop,
            &self.session_start,
            &self.user_prompt_submit,
            &self.pre_compact,
            &self.subagent_start,
            &self.subagent_stop,
            &self.permission_request,
        ];
        groups.iter().all(|g| g.is_empty())
    }
}

/// Parse `hooks_raw` (serde_json::Value) into a `SkillHooksConfig`.
///
/// Returns None when:
/// - `hooks_raw` is None
/// - skill source is MCP (security boundary)
/// - the JSON is not an object (logs warning)
/// - after parsing all events, every vec is empty (D-5)
pub fn parse_skill_hooks(
    hooks_raw: Option<&serde_json::Value>,
    skill_name: &str,
    source: SkillSource,
) -> Option<SkillHooksConfig> {
    // MCP skills may not register hooks (security boundary).
    if source == SkillSource::Mcp {
        tracing::warn!(target: "aion_skills", skill = %skill_name, "hooks ignored for MCP source");
        return None;
    }

    let raw = hooks_raw?;

    let obj = match raw.as_object() {
        Some(o) => o,
        None => {
            tracing::warn!(target: "aion_skills", skill = %skill_name, "hooks_raw is not a JSON object, ignoring");
            return None;
        }
    };

    let mut config = SkillHooksConfig::default();

    for (event_key, matchers_val) in obj {
        let target = match event_key.as_str() {
            "PreToolUse" => &mut config.pre_tool_use,
            "PostToolUse" => &mut config.post_tool_use,
            "PostToolUseFailure" => &mut config.post_tool_use_failure,
            "Stop" => &mut config.stop,
            "SessionStart" => &mut config.session_start,
            "UserPromptSubmit" => &mut config.user_prompt_submit,
            "PreCompact" => &mut config.pre_compact,
            "SubagentStart" => &mut config.subagent_start,
            "SubagentStop" => &mut config.subagent_stop,
            "PermissionRequest" => &mut config.permission_request,
            other => {
                tracing::warn!(target: "aion_skills", skill = %skill_name, event = %other, "unknown hook event, skipping");
                continue;
            }
        };

        let matchers = match matchers_val.as_array() {
            Some(a) => a,
            None => {
                tracing::warn!(target: "aion_skills", skill = %skill_name, event = %event_key, "hook event value is not an array, skipping");
                continue;
            }
        };

        for matcher_entry in matchers {
            let matcher_str = matcher_entry["matcher"].as_str().map(|s| s.to_string());

            let hooks_arr = match matcher_entry["hooks"].as_array() {
                Some(a) => a,
                None => continue,
            };

            for hook in hooks_arr {
                // Only command-type hooks are supported.
                match hook["type"].as_str() {
                    Some("command") => {}
                    Some(other) => {
                        tracing::warn!(target: "aion_skills", skill = %skill_name, hook_type = %other, "unsupported hook type, skipping");
                        continue;
                    }
                    None => {
                        tracing::warn!(target: "aion_skills", skill = %skill_name, "hook missing type field, skipping");
                        continue;
                    }
                }

                let command = match hook["command"].as_str() {
                    Some(c) => c.to_string(),
                    None => {
                        tracing::warn!(target: "aion_skills", skill = %skill_name, "command-type hook missing command field, skipping");
                        continue;
                    }
                };

                let timeout_secs = hook["timeout"].as_u64();

                target.push(SkillHookCommand {
                    command,
                    matcher: matcher_str.clone(),
                    timeout_secs,
                });
            }
        }
    }

    // D-5: return None when all vecs are empty after parsing.
    if config.is_empty() {
        return None;
    }

    Some(config)
}

/// Convert a `SkillHooksConfig` into a `HooksConfig` (Vec<HookDef> per event).
///
/// Hook name format: `skill:{skill_name}:{event}:{index}` for idempotent merging.
pub fn to_hook_defs(config: &SkillHooksConfig, skill_name: &str) -> HooksConfig {
    HooksConfig {
        pre_tool_use: build_defs(&config.pre_tool_use, skill_name, "pre_tool_use", true),
        post_tool_use: build_defs(&config.post_tool_use, skill_name, "post_tool_use", true),
        post_tool_use_failure: build_defs(&config.post_tool_use_failure, skill_name, "post_tool_use_failure", true),
        stop: build_defs(&config.stop, skill_name, "stop", false),
        session_start: build_defs(&config.session_start, skill_name, "session_start", false),
        user_prompt_submit: build_defs(&config.user_prompt_submit, skill_name, "user_prompt_submit", false),
        pre_compact: build_defs(&config.pre_compact, skill_name, "pre_compact", false),
        subagent_start: build_defs(&config.subagent_start, skill_name, "subagent_start", false),
        subagent_stop: build_defs(&config.subagent_stop, skill_name, "subagent_stop", false),
        permission_request: build_defs(&config.permission_request, skill_name, "permission_request", true),
        turn_end: Vec::new(),
        session_end: Vec::new(),
        // New lifecycle events are config-only; skill frontmatter does not
        // declare them yet.
        post_compact: Vec::new(),
        permission_denied: Vec::new(),
        notification: Vec::new(),
        task_created: Vec::new(),
        task_completed: Vec::new(),
        stop_failure: Vec::new(),
    }
}

/// Tool-matching events carry the frontmatter `matcher` in `tool_match`;
/// lifecycle events carry it in `matcher` (matched against the event subject).
fn build_defs(cmds: &[SkillHookCommand], skill_name: &str, event: &str, tool_event: bool) -> Vec<HookDef> {
    cmds.iter()
        .enumerate()
        .map(|(idx, cmd)| {
            let timeout_ms = cmd.timeout_secs.map(|s| s.saturating_mul(1_000)).unwrap_or(30_000);
            let (tool_match, matcher) = if tool_event {
                (
                    cmd.matcher.as_deref().map(|m| vec![m.to_string()]).unwrap_or_default(),
                    None,
                )
            } else {
                (Vec::new(), cmd.matcher.clone())
            };

            HookDef {
                name: format!("skill:{}:{}:{}", skill_name, event, idx),
                tool_match,
                file_match: Vec::new(),
                matcher,
                command: cmd.command.clone(),
                timeout_ms,
            }
        })
        .collect()
}

#[cfg(test)]
#[path = "hooks_test.rs"]
mod hooks_test;
