use std::collections::HashMap;

use aion_config::agents::AgentConfig;
use aion_config::config::Config;
use aion_config::subagent::SubagentConfig as SubagentSettings;
use aion_config::subagent::SubagentLimits;

use super::*;
use crate::spawner::SubAgentConfig;
use crate::subagent::test_support::test_config;

fn config_with_agents(agents: Vec<(&str, AgentConfig)>) -> Config {
    let mut config = test_config();
    config.agents = agents
        .into_iter()
        .map(|(name, agent)| (name.to_string(), agent))
        .collect::<HashMap<_, _>>();
    config
}

fn limits() -> SubagentLimits {
    let settings = SubagentSettings::default();
    SubagentLimits::from(&settings)
}

fn sub_config(agent_type: Option<&str>) -> SubAgentConfig {
    SubAgentConfig {
        name: "worker".to_string(),
        prompt: "do the task".to_string(),
        max_turns: 5,
        max_tokens: 1024,
        system_prompt: None,
        agent_type: agent_type.map(str::to_string),
    }
}

#[test]
fn builtin_registry_has_explore_verifier_general() {
    let registry = AgentRegistry::builtin();
    assert_eq!(registry.names(), &["explore", "verifier", "general"]);
    for name in ["explore", "verifier", "general"] {
        let profile = registry.resolve(name).unwrap_or_else(|error| panic!("{name}: {error}"));
        assert_eq!(profile.name, name);
        assert!(!profile.description.is_empty(), "{name}");
        assert_eq!(profile.memory, MemoryScope::None);
    }
    let explore = registry.resolve("explore").unwrap();
    assert!(
        explore
            .prompt_section
            .as_deref()
            .unwrap()
            .contains("Read, Grep, and Glob"),
        "explore role section should name its read-only tools"
    );
    let verifier = registry.resolve("verifier").unwrap();
    let verifier_prompt = verifier.prompt_section.as_deref().unwrap();
    assert!(verifier_prompt.contains("Independent verification"));
    assert!(verifier_prompt.contains("evidence"));
    assert!(verifier_prompt.contains("without fixing them"));
    assert!(registry.resolve("general").unwrap().prompt_section.is_none());
}

#[test]
fn explore_and_verifier_are_read_only_and_allow_only_read_grep_glob() {
    let registry = AgentRegistry::builtin();
    for name in ["explore", "verifier"] {
        let profile = registry.resolve(name).unwrap();
        assert!(profile.read_only, "{name}");
        assert_eq!(
            profile.tools.as_deref(),
            Some(&["Read".to_string(), "Grep".to_string(), "Glob".to_string()][..]),
            "{name}"
        );
        for denied in ["Write", "Edit", "ExecCommand"] {
            assert!(
                profile.deny_tools.iter().any(|tool| tool == denied),
                "{name} must deny {denied}"
            );
        }
        assert_eq!(profile.max_turns, Some(TYPED_AGENT_DEFAULT_MAX_TURNS));
        assert!(profile.model.is_none(), "{name} inherits the parent model");
    }
}

#[test]
fn general_has_no_profile_restrictions() {
    let registry = AgentRegistry::builtin();
    let general = registry.resolve("general").unwrap();
    assert!(!general.read_only);
    assert!(general.tools.is_none());
    assert!(general.deny_tools.is_empty());
    assert!(general.model.is_none());
    assert!(general.max_turns.is_none());
    assert!(general.max_output_tokens.is_none());
    assert!(general.prompt_section.is_none());
    assert!(
        registry.resolve_selection(Some("general")).unwrap().is_none(),
        "explicit general normalizes to the untyped default"
    );
}

#[test]
fn resolve_trims_and_lowercases_names() {
    let registry = AgentRegistry::builtin();
    assert_eq!(registry.resolve("  EXPLORE ").unwrap().name, "explore");
    assert_eq!(registry.resolve("Verifier").unwrap().name, "verifier");
    assert_eq!(registry.resolve("GeNeRaL").unwrap().name, "general");

    assert_eq!(
        registry.resolve_selection(Some(" EXPLORE ")).unwrap().unwrap().name,
        "explore"
    );
    assert!(registry.resolve_selection(Some(" GENERAL ")).unwrap().is_none());
    assert!(registry.resolve_selection(Some("   ")).unwrap().is_none());
    assert!(registry.resolve_selection(None).unwrap().is_none());
    assert!(
        registry
            .profile_for_config(&sub_config(Some(" Explore ")))
            .unwrap()
            .is_some()
    );
    assert!(registry.profile_for_config(&sub_config(None)).unwrap().is_none());
}

#[test]
fn unknown_type_error_lists_available() {
    let registry = AgentRegistry::builtin();
    let error = registry.resolve("researcher").unwrap_err();
    assert_eq!(
        error,
        "Unknown subagent_type 'researcher'. Available types: explore, verifier, general"
    );
    assert!(registry.resolve_selection(Some("researcher")).is_err());

    let config = config_with_agents(vec![
        ("fixer", AgentConfig::default()),
        ("auditor", AgentConfig::default()),
    ]);
    let registry = AgentRegistry::from_config(&config).unwrap();
    assert_eq!(
        registry.names(),
        &["explore", "verifier", "general", "auditor", "fixer"]
    );
    let error = registry.resolve("researcher").unwrap_err();
    assert!(
        error.ends_with("Available types: explore, verifier, general, auditor, fixer"),
        "{error}"
    );
}

#[test]
fn reserved_names_rejected_in_custom_config() {
    for reserved in ["general", "explore", "verifier"] {
        let config = config_with_agents(vec![(reserved, AgentConfig::default())]);
        let error = AgentRegistry::from_config(&config).unwrap_err();
        assert!(
            error.contains(&format!("agent '{reserved}': reserved built-in agent name")),
            "{error}"
        );
    }
}

#[test]
fn custom_agent_rejects_unknown_tool_names() {
    let config = config_with_agents(vec![(
        "fixer",
        AgentConfig {
            tools: Some(vec!["Read".to_string(), "Bash".to_string()]),
            ..Default::default()
        },
    )]);
    let error = AgentRegistry::from_config(&config).unwrap_err();
    assert!(error.contains("agent 'fixer': unknown tool 'Bash'"), "{error}");
    assert!(
        error.contains("(allowed: Read, Write, Edit, ExecCommand, Grep, Glob)"),
        "{error}"
    );

    let config = config_with_agents(vec![("bad name", AgentConfig::default())]);
    assert!(
        AgentRegistry::from_config(&config)
            .unwrap_err()
            .contains("invalid name")
    );
}

#[test]
fn read_only_forces_deny_write_edit_exec() {
    let config = config_with_agents(vec![(
        "auditor",
        AgentConfig {
            description: Some("Read-only auditor".to_string()),
            system_prompt: Some("Review the requested files.".to_string()),
            model: Some("  claude-test-model  ".to_string()),
            max_turns: Some(40),
            max_output_tokens: Some(2048),
            tools: Some(vec![
                "Read".to_string(),
                "Write".to_string(),
                "Edit".to_string(),
                "ExecCommand".to_string(),
                "Grep".to_string(),
                "Glob".to_string(),
            ]),
            deny_tools: Some(vec!["Grep".to_string()]),
            read_only: Some(true),
            memory: Some("none".to_string()),
        },
    )]);
    let registry = AgentRegistry::from_config(&config).unwrap();
    let profile = registry.resolve("auditor").unwrap();
    assert!(profile.read_only);
    assert_eq!(profile.description, "Read-only auditor");
    assert_eq!(profile.model.as_deref(), Some("claude-test-model"));
    assert_eq!(profile.max_turns, Some(40));
    assert_eq!(profile.max_output_tokens, Some(2048));
    for denied in ["Write", "Edit", "ExecCommand", "Grep"] {
        assert!(
            profile.deny_tools.iter().any(|tool| tool == denied),
            "read_only/deny_tools must include {denied}: {:?}",
            profile.deny_tools
        );
    }
    assert_eq!(
        profile.deny_tools.iter().filter(|tool| *tool == "Write").count(),
        1,
        "forced denies must not duplicate configured entries"
    );
    let prompt = profile.prompt_section.as_deref().unwrap();
    assert!(prompt.starts_with("This agent is read-only:"), "{prompt}");
    assert!(prompt.ends_with("Review the requested files."), "{prompt}");
    assert!(
        !prompt.contains("\n\nThis agent is read-only:"),
        "read-only notice is prepended once: {prompt}"
    );

    // Without read_only the configured deny list is used as-is.
    let config = config_with_agents(vec![(
        "reviewer",
        AgentConfig {
            tools: Some(vec!["Read".to_string(), "Grep".to_string()]),
            deny_tools: Some(vec!["Grep".to_string()]),
            ..Default::default()
        },
    )]);
    let registry = AgentRegistry::from_config(&config).unwrap();
    let profile = registry.resolve("reviewer").unwrap();
    assert!(!profile.read_only);
    assert_eq!(profile.deny_tools, vec!["Grep".to_string()]);
    assert!(profile.prompt_section.is_none());
}

#[test]
fn max_turns_and_output_tokens_bounds_enforced() {
    let base = test_config();
    assert_eq!(base.subagent.max_turns, 200);
    assert_eq!(base.subagent.max_output_tokens, 4096);

    let invalid_turns = config_with_agents(vec![(
        "fixer",
        AgentConfig {
            max_turns: Some(0),
            ..Default::default()
        },
    )]);
    assert!(
        AgentRegistry::from_config(&invalid_turns)
            .unwrap_err()
            .contains("max_turns must be between 1 and 200")
    );
    let too_many_turns = config_with_agents(vec![(
        "fixer",
        AgentConfig {
            max_turns: Some(201),
            ..Default::default()
        },
    )]);
    assert!(AgentRegistry::from_config(&too_many_turns).is_err());

    let too_many_tokens = config_with_agents(vec![(
        "fixer",
        AgentConfig {
            max_output_tokens: Some(4097),
            ..Default::default()
        },
    )]);
    assert!(
        AgentRegistry::from_config(&too_many_tokens)
            .unwrap_err()
            .contains("max_output_tokens must be between 256 and 4096")
    );
    let too_few_tokens = config_with_agents(vec![(
        "fixer",
        AgentConfig {
            max_output_tokens: Some(255),
            ..Default::default()
        },
    )]);
    assert!(AgentRegistry::from_config(&too_few_tokens).is_err());

    let valid = config_with_agents(vec![(
        "fixer",
        AgentConfig {
            max_turns: Some(80),
            max_output_tokens: Some(2048),
            ..Default::default()
        },
    )]);
    let registry = AgentRegistry::from_config(&valid).unwrap();
    let profile = registry.resolve("fixer").unwrap();
    assert_eq!(profile.default_max_turns(&limits()), 80);
    assert_eq!(profile.default_max_output_tokens(&limits()), 2048);
}

#[test]
fn profile_defaults_are_clamped_to_subagent_limits() {
    let registry = AgentRegistry::builtin();
    let explore = registry.resolve("explore").unwrap();
    let generous_settings = SubagentSettings {
        max_turns: 200,
        max_output_tokens: 4096,
        ..Default::default()
    };
    let generous = SubagentLimits::from(&generous_settings);
    assert_eq!(explore.default_max_turns(&generous), TYPED_AGENT_DEFAULT_MAX_TURNS);
    assert_eq!(explore.default_max_output_tokens(&generous), 4096);

    let tight_settings = SubagentSettings {
        max_turns: 30,
        max_output_tokens: 1024,
        ..Default::default()
    };
    let tight = SubagentLimits::from(&tight_settings);
    assert_eq!(explore.default_max_turns(&tight), 30, "clamped to the global limit");
    assert_eq!(explore.default_max_output_tokens(&tight), 1024);

    let general = registry.resolve("general").unwrap();
    assert_eq!(general.default_max_turns(&generous), 200);
    assert_eq!(general.default_max_output_tokens(&generous), 4096);
}

#[test]
fn is_reserved_agent_name_matches_builtins() {
    assert!(is_reserved_agent_name("general"));
    assert!(is_reserved_agent_name("explore"));
    assert!(is_reserved_agent_name("verifier"));
    assert!(!is_reserved_agent_name("fixer"));
}
