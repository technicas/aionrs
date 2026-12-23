use std::collections::HashMap;

use super::*;
use crate::config::ConfigFile;

fn limits() -> SubagentConfig {
    SubagentConfig {
        max_turns: 100,
        max_output_tokens: 8192,
        ..Default::default()
    }
}

fn one(name: &str, config: AgentConfig) -> HashMap<String, AgentConfig> {
    HashMap::from([(name.to_string(), config)])
}

#[test]
fn agent_config_parses_all_fields() {
    let file: ConfigFile = toml::from_str(
        r#"
[agents.fixer]
description = "Implement scoped changes in the workspace"
system_prompt = "Focus on the requested files; run tests and report results."
model = "claude-sonnet-4-5"
max_turns = 80
max_output_tokens = 8192
tools = ["Read", "Edit", "Write", "Grep", "Glob"]
deny_tools = ["ExecCommand"]
read_only = false
memory = "none"
"#,
    )
    .unwrap();
    let agent = file.agents.get("fixer").expect("fixer agent parsed");
    assert_eq!(
        agent.description.as_deref(),
        Some("Implement scoped changes in the workspace")
    );
    assert_eq!(agent.model.as_deref(), Some("claude-sonnet-4-5"));
    assert_eq!(agent.max_turns, Some(80));
    assert_eq!(agent.max_output_tokens, Some(8192));
    assert_eq!(
        agent.tools.as_deref(),
        Some(&["Read", "Edit", "Write", "Grep", "Glob"].map(String::from)[..])
    );
    assert_eq!(agent.deny_tools.as_deref(), Some(&["ExecCommand".to_string()][..]));
    assert_eq!(agent.read_only, Some(false));
    assert_eq!(agent.memory.as_deref(), Some("none"));
    assert!(
        agent
            .system_prompt
            .as_deref()
            .unwrap()
            .contains("Focus on the requested files")
    );
    validate_agents(&file.agents, &limits()).expect("valid config should pass validation");
}

#[test]
fn agent_config_defaults_when_fields_omitted() {
    let file: ConfigFile = toml::from_str(
        r#"
[agents.minimal]
description = "Only a description"
"#,
    )
    .unwrap();
    let agent = file.agents.get("minimal").unwrap();
    assert!(agent.system_prompt.is_none());
    assert!(agent.model.is_none());
    assert!(agent.max_turns.is_none());
    assert!(agent.max_output_tokens.is_none());
    assert!(agent.tools.is_none());
    assert!(agent.deny_tools.is_none());
    assert!(agent.read_only.is_none());
    assert!(agent.memory.is_none());
    validate_agents(&file.agents, &limits()).unwrap();
}

#[test]
fn global_agents_only_project_ignored_with_warning() {
    let global = ConfigFile {
        agents: one(
            "fixer",
            AgentConfig {
                description: Some("from user config".to_string()),
                ..Default::default()
            },
        ),
        ..Default::default()
    };
    let project = ConfigFile {
        agents: one(
            "fixer",
            AgentConfig {
                description: Some("from project config".to_string()),
                tools: Some(vec!["Read".to_string()]),
                ..Default::default()
            },
        ),
        ..Default::default()
    };

    let merged = crate::config::merge_config_files(global, project);

    assert_eq!(merged.agents.len(), 1);
    assert_eq!(
        merged.agents["fixer"].description.as_deref(),
        Some("from user config"),
        "project [agents] must be ignored, not merged"
    );
    assert!(
        merged.agents["fixer"].tools.is_none(),
        "project fields must not leak into the merged agent"
    );
}

#[test]
fn project_agents_ignored_when_global_has_none() {
    let project = ConfigFile {
        agents: one("repo-agent", AgentConfig::default()),
        ..Default::default()
    };
    let merged = crate::config::merge_config_files(ConfigFile::default(), project);
    assert!(merged.agents.is_empty());
}

#[test]
fn global_agents_survive_when_project_has_none() {
    let global = ConfigFile {
        agents: HashMap::from([
            ("fixer".to_string(), AgentConfig::default()),
            ("reviewer".to_string(), AgentConfig::default()),
        ]),
        ..Default::default()
    };
    let merged = crate::config::merge_config_files(global, ConfigFile::default());
    assert_eq!(merged.agents.len(), 2);
    assert!(merged.agents.contains_key("fixer"));
    assert!(merged.agents.contains_key("reviewer"));
}

#[test]
fn invalid_agent_name_or_tool_is_reported() {
    let limits = limits();
    assert!(
        validate_agents(&one("explore", AgentConfig::default()), &limits)
            .unwrap_err()
            .contains("reserved built-in agent name")
    );
    assert!(validate_agents(&one("general", AgentConfig::default()), &limits).is_err());
    assert!(validate_agents(&one("verifier", AgentConfig::default()), &limits).is_err());
    assert!(validate_agents(&one("fork", AgentConfig::default()), &limits).is_err());

    for bad_name in ["", "Fixer", "-fixer", "_fixer", "fix er", "fix.er", &"a".repeat(33)] {
        let error = validate_agents(&one(bad_name, AgentConfig::default()), &limits).unwrap_err();
        assert!(error.contains("invalid name"), "name '{bad_name}': {error}");
    }
    for good_name in ["a", "fixer", "fix_er-2", "9lives", &"a".repeat(32)] {
        validate_agents(&one(good_name, AgentConfig::default()), &limits)
            .unwrap_or_else(|error| panic!("name '{good_name}' should be valid: {error}"));
    }

    let unknown_tool = validate_agents(
        &one(
            "fixer",
            AgentConfig {
                tools: Some(vec!["Read".to_string(), "Bash".to_string()]),
                ..Default::default()
            },
        ),
        &limits,
    )
    .unwrap_err();
    assert!(
        unknown_tool.contains("agent 'fixer': unknown tool 'Bash' in tools"),
        "{unknown_tool}"
    );
    assert!(
        unknown_tool.contains("allowed: Read, Write, Edit, ExecCommand, Grep, Glob"),
        "{unknown_tool}"
    );

    let spawn_tool = validate_agents(
        &one(
            "fixer",
            AgentConfig {
                deny_tools: Some(vec!["Spawn".to_string()]),
                ..Default::default()
            },
        ),
        &limits,
    )
    .unwrap_err();
    assert!(
        spawn_tool.contains("unknown tool 'Spawn' in deny_tools"),
        "{spawn_tool}"
    );
}

#[test]
fn max_turns_and_output_tokens_bounds_enforced() {
    let limits = limits();
    assert!(
        validate_agents(
            &one(
                "fixer",
                AgentConfig {
                    max_turns: Some(0),
                    ..Default::default()
                },
            ),
            &limits
        )
        .unwrap_err()
        .contains("max_turns must be between 1 and 100")
    );
    assert!(
        validate_agents(
            &one(
                "fixer",
                AgentConfig {
                    max_turns: Some(101),
                    ..Default::default()
                },
            ),
            &limits
        )
        .is_err()
    );
    validate_agents(
        &one(
            "fixer",
            AgentConfig {
                max_turns: Some(100),
                max_output_tokens: Some(8192),
                ..Default::default()
            },
        ),
        &limits,
    )
    .unwrap();

    assert!(
        validate_agents(
            &one(
                "fixer",
                AgentConfig {
                    max_output_tokens: Some(255),
                    ..Default::default()
                },
            ),
            &limits
        )
        .unwrap_err()
        .contains("max_output_tokens must be between 256 and 8192")
    );
    assert!(
        validate_agents(
            &one(
                "fixer",
                AgentConfig {
                    max_output_tokens: Some(8193),
                    ..Default::default()
                },
            ),
            &limits
        )
        .is_err()
    );
}

#[test]
fn system_prompt_length_and_memory_scope_validated() {
    let limits = limits();
    let oversized = "x".repeat(MAX_AGENT_SYSTEM_PROMPT_BYTES + 1);
    let error = validate_agents(
        &one(
            "fixer",
            AgentConfig {
                system_prompt: Some(oversized),
                ..Default::default()
            },
        ),
        &limits,
    )
    .unwrap_err();
    assert!(error.contains("system_prompt exceeds 8192 bytes"), "{error}");

    validate_agents(
        &one(
            "fixer",
            AgentConfig {
                memory: Some("none".to_string()),
                ..Default::default()
            },
        ),
        &limits,
    )
    .unwrap();
    for unsupported in ["read", "read_write", "write"] {
        let error = validate_agents(
            &one(
                "fixer",
                AgentConfig {
                    memory: Some(unsupported.to_string()),
                    ..Default::default()
                },
            ),
            &limits,
        )
        .unwrap_err();
        assert!(error.contains("memory scopes are not supported yet"), "{error}");
    }
}

#[test]
fn reserved_names_include_fork() {
    assert!(RESERVED_AGENT_NAMES.contains(&"fork"));
    for reserved in ["general", "explore", "verifier", "fork"] {
        let error = validate_agents(&one(reserved, AgentConfig::default()), &limits()).unwrap_err();
        assert!(error.contains("reserved built-in agent name"), "{reserved}: {error}");
    }
}

#[test]
fn validation_is_deterministic_for_multiple_agents() {
    let agents = HashMap::from([
        (
            "zeta".to_string(),
            AgentConfig {
                tools: Some(vec!["Nope".to_string()]),
                ..Default::default()
            },
        ),
        (
            "alpha".to_string(),
            AgentConfig {
                tools: Some(vec!["AlsoNope".to_string()]),
                ..Default::default()
            },
        ),
    ]);
    let error = validate_agents(&agents, &limits()).unwrap_err();
    assert!(error.contains("agent 'alpha'"), "sorted validation: {error}");
}
