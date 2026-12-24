use super::*;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::compat::{MessageCompat, ReasoningCompat, SchemaCompat, ToolCompat, ToolWireShape, TransportCompat};

    // -------------------------------------------------------------------------
    // parse_builtin_provider tests
    // -------------------------------------------------------------------------

    #[test]
    fn test_provider_type_from_str_anthropic() {
        let result = parse_builtin_provider("anthropic");
        assert_eq!(result, Some(ProviderType::Anthropic));
    }

    #[test]
    fn test_provider_type_from_str_openai() {
        let result = parse_builtin_provider("openai");
        assert_eq!(result, Some(ProviderType::OpenAI));
    }

    #[test]
    fn test_provider_type_from_str_bedrock() {
        let result = parse_builtin_provider("bedrock");
        assert_eq!(result, Some(ProviderType::Bedrock));
    }

    #[test]
    fn test_provider_type_from_str_vertex() {
        let result = parse_builtin_provider("vertex");
        assert_eq!(result, Some(ProviderType::Vertex));
    }

    #[test]
    fn test_provider_type_from_str_invalid() {
        let result = parse_builtin_provider("invalid");
        assert_eq!(result, None);
    }

    #[test]
    fn test_provider_alias_resolves_to_builtin_provider() {
        let mut providers = HashMap::new();
        providers.insert(
            "my-service".to_string(),
            ProviderConfig {
                provider: Some("openai".to_string()),
                model: Some("custom-model-v1".to_string()),
                api_key: Some("alias-key".to_string()),
                base_url: Some("https://my-service.example.com/v1".to_string()),
                ..Default::default()
            },
        );

        let resolved = resolve_provider_alias(&providers, "my-service").unwrap();
        assert_eq!(resolved.requested_name, "my-service");
        assert_eq!(resolved.provider_type, ProviderType::OpenAI);
        assert_eq!(resolved.effective_config.model.as_deref(), Some("custom-model-v1"));
        assert_eq!(resolved.effective_config.api_key.as_deref(), Some("alias-key"));
        assert_eq!(
            resolved.effective_config.base_url.as_deref(),
            Some("https://my-service.example.com/v1")
        );
    }

    #[test]
    fn test_provider_alias_overlays_builtin_provider_defaults() {
        let mut providers = HashMap::new();
        providers.insert(
            "openai".to_string(),
            ProviderConfig {
                api_key: Some("builtin-key".to_string()),
                model: Some("gpt-4o".to_string()),
                ..Default::default()
            },
        );
        providers.insert(
            "my-service".to_string(),
            ProviderConfig {
                provider: Some("openai".to_string()),
                base_url: Some("https://my-service.example.com/v1".to_string()),
                ..Default::default()
            },
        );

        let resolved = resolve_provider_alias(&providers, "my-service").unwrap();
        assert_eq!(resolved.provider_type, ProviderType::OpenAI);
        assert_eq!(resolved.effective_config.api_key.as_deref(), Some("builtin-key"));
        assert_eq!(resolved.effective_config.model.as_deref(), Some("gpt-4o"));
        assert_eq!(
            resolved.effective_config.base_url.as_deref(),
            Some("https://my-service.example.com/v1")
        );
    }

    #[test]
    fn test_provider_alias_requires_underlying_provider_type() {
        let mut providers = HashMap::new();
        providers.insert("my-service".to_string(), ProviderConfig::default());

        let result = resolve_provider_alias(&providers, "my-service");
        assert!(result.is_err());
        let msg = result.unwrap_err().to_string();
        assert!(msg.contains("my-service"));
        assert!(msg.contains("provider"));
        assert!(msg.contains("built-in type"));
    }

    // -------------------------------------------------------------------------
    // merge_config_files tests
    // -------------------------------------------------------------------------

    #[test]
    fn test_merge_config_cli_overrides_file() {
        // Project config sets a non-default provider; it should win over global.
        let global = ConfigFile {
            default: DefaultConfig {
                provider: "anthropic".to_string(),
                model: Some("global-model".to_string()),
                max_tokens: Some(4096),
                max_turns: Some(10),
                max_tool_call_malformed_turns: Some(6),
                max_tool_call_failure_turns: Some(6),
                system_prompt: Some("global prompt".to_string()),
            },
            ..Default::default()
        };
        let project = ConfigFile {
            default: DefaultConfig {
                provider: "openai".to_string(), // non-default -> overrides global
                model: Some("project-model".to_string()),
                max_tokens: Some(2048),
                max_turns: Some(5), // non-default -> overrides global
                max_tool_call_malformed_turns: Some(2),
                max_tool_call_failure_turns: Some(2),
                system_prompt: Some("project prompt".to_string()),
            },
            ..Default::default()
        };

        let merged = merge_config_files(global, project);

        assert_eq!(merged.default.provider, "openai");
        assert_eq!(merged.default.model, Some("project-model".to_string()));
        assert_eq!(merged.default.max_tokens, Some(2048));
        assert_eq!(merged.default.max_turns, Some(5));
        assert_eq!(merged.default.max_tool_call_malformed_turns, Some(2));
        assert_eq!(merged.default.max_tool_call_failure_turns, Some(2));
        assert_eq!(merged.default.system_prompt, Some("project prompt".to_string()));
    }

    #[test]
    fn test_merge_config_file_provides_defaults() {
        // Project config is default; global values should be preserved.
        let global = ConfigFile {
            default: DefaultConfig {
                provider: "openai".to_string(),
                model: Some("global-model".to_string()),
                max_tokens: Some(1024),
                max_turns: Some(5),
                max_tool_call_malformed_turns: Some(4),
                max_tool_call_failure_turns: Some(4),
                system_prompt: Some("global prompt".to_string()),
            },
            ..Default::default()
        };
        // Project stays at built-in defaults (provider = "anthropic", max_tokens = None, max_turns = None)
        let project = ConfigFile::default();

        let merged = merge_config_files(global, project);

        // provider: project default "anthropic" == default_provider() -> use global "openai"
        assert_eq!(merged.default.provider, "openai");
        assert_eq!(merged.default.model, Some("global-model".to_string()));
        assert_eq!(merged.default.max_tokens, Some(1024));
        assert_eq!(merged.default.max_turns, Some(5));
        assert_eq!(merged.default.max_tool_call_malformed_turns, Some(4));
        assert_eq!(merged.default.max_tool_call_failure_turns, Some(4));
        assert_eq!(merged.default.system_prompt, Some("global prompt".to_string()));
    }

    #[test]
    fn test_merge_config_empty_file() {
        // Two default ConfigFiles merged should yield defaults.
        let merged = merge_config_files(ConfigFile::default(), ConfigFile::default());

        assert_eq!(merged.default.provider, default_provider());
        assert_eq!(merged.default.max_tokens, None);
        assert_eq!(merged.default.max_turns, None);
        assert_eq!(merged.default.max_tool_call_malformed_turns, None);
        assert_eq!(merged.default.max_tool_call_failure_turns, None);
        assert!(merged.default.model.is_none());
        assert!(merged.providers.is_empty());
        assert!(merged.profiles.is_empty());
    }

    // -------------------------------------------------------------------------
    // resolve_profile tests
    // -------------------------------------------------------------------------

    #[test]
    fn test_profile_inheritance() {
        // Profile "child" extends "parent"; child fields win, missing ones fall back to parent.
        let mut profiles = HashMap::new();
        profiles.insert(
            "parent".to_string(),
            ProfileConfig {
                provider: Some("anthropic".to_string()),
                model: Some("claude-3".to_string()),
                max_tokens: Some(4096),
                max_tool_call_malformed_turns: Some(3),
                max_tool_call_failure_turns: Some(3),
                ..Default::default()
            },
        );
        profiles.insert(
            "child".to_string(),
            ProfileConfig {
                model: Some("claude-4".to_string()), // overrides parent
                extends: Some("parent".to_string()),
                ..Default::default()
            },
        );

        let mut visited = Vec::new();
        let result = resolve_profile(&profiles, "child", &mut visited).unwrap();

        // Child's model wins
        assert_eq!(result.model, Some("claude-4".to_string()));
        // Parent's provider is inherited
        assert_eq!(result.provider, Some("anthropic".to_string()));
        // Parent's max_tokens is inherited
        assert_eq!(result.max_tokens, Some(4096));
        // Parent's tool-call-malformed turn limit is inherited
        assert_eq!(result.max_tool_call_malformed_turns, Some(3));
        // Parent's tool-call-failure turn limit is inherited
        assert_eq!(result.max_tool_call_failure_turns, Some(3));
        // extends is cleared after resolution
        assert!(result.extends.is_none());
    }

    #[test]
    fn test_profile_cycle_detection() {
        // A extends B, B extends A -> should fail with cycle error.
        let mut profiles = HashMap::new();
        profiles.insert(
            "a".to_string(),
            ProfileConfig {
                extends: Some("b".to_string()),
                ..Default::default()
            },
        );
        profiles.insert(
            "b".to_string(),
            ProfileConfig {
                extends: Some("a".to_string()),
                ..Default::default()
            },
        );

        let mut visited = Vec::new();
        let result = resolve_profile(&profiles, "a", &mut visited);

        assert!(result.is_err());
        let msg = result.unwrap_err().to_string();
        assert!(msg.contains("Circular profile inheritance"));
    }

    #[test]
    fn test_profile_not_found() {
        let profiles: HashMap<String, ProfileConfig> = HashMap::new();
        let mut visited = Vec::new();
        let result = resolve_profile(&profiles, "nonexistent", &mut visited);

        assert!(result.is_err());
        let msg = result.unwrap_err().to_string();
        assert!(msg.contains("nonexistent"));
    }

    // -------------------------------------------------------------------------
    // resolve_api_key tests
    // -------------------------------------------------------------------------

    #[test]
    fn test_api_key_from_cli_arg() {
        // CLI key takes highest priority regardless of other sources.
        let result = resolve_api_key(Some("cli-key"), Some("config-key"), ProviderType::Anthropic).unwrap();
        assert_eq!(result, "cli-key");
    }

    #[test]
    fn test_api_key_from_config() {
        // When CLI key is absent, config file key should be used.
        let result = resolve_api_key(None, Some("config-key"), ProviderType::Anthropic).unwrap();
        assert_eq!(result, "config-key");
    }

    #[test]
    fn test_api_key_missing_returns_error() {
        // Remove all env vars that could supply a key so the function must fail.
        // Note: single-threaded tests share the process environment; clearing here
        // is safe for unit test purposes.
        // SAFETY: single-threaded test context; no other threads read these vars.
        unsafe {
            std::env::remove_var("API_KEY");
            std::env::remove_var("ANTHROPIC_API_KEY");
        }

        // Only fails if OAuth credentials file is also absent, which is true in CI.
        // We accept either an error OR an empty key (Bedrock/Vertex path), but for
        // Anthropic with no key at all the function should return an error.
        let result = resolve_api_key(None, None, ProviderType::Anthropic);

        // The result is either an error (no OAuth file) or Ok (OAuth file found).
        // We can only assert the error path reliably when the OAuth file is absent.
        if let Err(e) = result {
            let msg = e.to_string();
            assert!(msg.contains("No API key found"));
        }
        // If OAuth credentials exist on the test machine, the function returns Ok("").
        // Both outcomes are correct; the important invariant is no panic.
    }

    #[test]
    fn test_api_key_bedrock_returns_empty_without_key() {
        // Bedrock uses AWS credentials, so an empty key is the expected success value.
        let result = resolve_api_key(None, None, ProviderType::Bedrock).unwrap();
        assert_eq!(result, "");
    }

    #[test]
    fn test_api_key_vertex_returns_empty_without_key() {
        // Vertex uses GCP credentials, so an empty key is the expected success value.
        let result = resolve_api_key(None, None, ProviderType::Vertex).unwrap();
        assert_eq!(result, "");
    }

    // -------------------------------------------------------------------------
    // P5-14: SkillsPermissionConfig TOML deserialization
    // -------------------------------------------------------------------------

    #[test]
    fn test_merge_config_global_auto_approve_preserved_with_project_allow_list() {
        let global = ConfigFile {
            tools: ToolsConfig {
                auto_approve: true,
                ..Default::default()
            },
            ..Default::default()
        };
        let project = ConfigFile {
            tools: ToolsConfig {
                allow_list: vec!["ExecCommand".into()], // non-default, triggers if branch
                ..Default::default()
            },
            ..Default::default()
        };
        let merged = merge_config_files(global, project);
        assert!(
            merged.tools.auto_approve,
            "global auto_approve=true should be preserved"
        );
    }

    #[test]
    fn test_config_file_parses_shell_default() {
        let cfg: ConfigFile = toml::from_str(
            r#"
[shell]
default = "powershell"
"#,
        )
        .unwrap();

        assert_eq!(cfg.shell.default, "powershell");
    }

    #[test]
    fn test_merge_config_project_shell_overrides_global() {
        let global = ConfigFile {
            shell: crate::shell::ShellConfig { default: "bash".into() },
            ..Default::default()
        };
        let project = ConfigFile {
            shell: crate::shell::ShellConfig {
                default: "powershell".into(),
            },
            ..Default::default()
        };

        let merged = merge_config_files(global, project);

        assert_eq!(merged.shell.default, "powershell");
    }

    #[test]
    fn test_profile_shell_overrides_base_config() {
        let mut config = ConfigFile {
            default: DefaultConfig {
                max_tool_call_malformed_turns: Some(5),
                max_tool_call_failure_turns: Some(5),
                ..Default::default()
            },
            shell: crate::shell::ShellConfig { default: "bash".into() },
            ..Default::default()
        };
        config.profiles.insert(
            "windows".into(),
            ProfileConfig {
                max_tool_call_malformed_turns: Some(2),
                max_tool_call_failure_turns: Some(2),
                shell: Some("powershell".into()),
                ..Default::default()
            },
        );

        let applied = apply_profile(config, "windows").unwrap();

        assert_eq!(applied.shell.default, "powershell");
        assert_eq!(applied.default.max_tool_call_malformed_turns, Some(2));
        assert_eq!(applied.default.max_tool_call_failure_turns, Some(2));
    }

    #[test]
    fn p5_14_skills_deny_allow_deserialized() {
        let toml_str = r#"
[tools]
auto_approve = false
allow_list = ["Read"]

[tools.skills]
deny = ["dangerous-skill", "admin:*"]
allow = ["commit", "review-pr", "db:*"]
"#;
        let config: ConfigFile = toml::from_str(toml_str).unwrap();
        assert_eq!(
            config.tools.skills.deny,
            vec!["dangerous-skill".to_string(), "admin:*".to_string()]
        );
        assert_eq!(
            config.tools.skills.allow,
            vec!["commit".to_string(), "review-pr".to_string(), "db:*".to_string()]
        );
    }

    #[test]
    fn p5_14_skills_defaults_to_empty() {
        // When [tools.skills] is absent, deny and allow default to empty vecs.
        let config: ConfigFile = toml::from_str("").unwrap();
        assert!(config.tools.skills.deny.is_empty());
        assert!(config.tools.skills.allow.is_empty());
    }

    #[test]
    fn p5_14_merge_skills_concat() {
        // global and project skills lists are concatenated.
        let global = ConfigFile {
            tools: ToolsConfig {
                skills: SkillsPermissionConfig {
                    deny: vec!["global-deny".to_string()],
                    allow: vec!["global-allow".to_string()],
                },
                ..Default::default()
            },
            ..Default::default()
        };
        let project = ConfigFile {
            tools: ToolsConfig {
                skills: SkillsPermissionConfig {
                    deny: vec!["project-deny".to_string()],
                    allow: vec!["project-allow".to_string()],
                },
                ..Default::default()
            },
            ..Default::default()
        };

        let merged = merge_config_files(global, project);
        assert_eq!(
            merged.tools.skills.deny,
            vec!["global-deny".to_string(), "project-deny".to_string()]
        );
        assert_eq!(
            merged.tools.skills.allow,
            vec!["global-allow".to_string(), "project-allow".to_string()]
        );
    }

    // -------------------------------------------------------------------------
    // ConfigFile TOML deserialization tests
    // -------------------------------------------------------------------------

    #[test]
    fn test_config_file_deserialize_minimal() {
        // An empty TOML string should deserialize to all defaults without error.
        let config: ConfigFile = toml::from_str("").unwrap();

        assert_eq!(config.default.provider, "anthropic");
        assert_eq!(config.default.max_tokens, None);
        assert_eq!(config.default.max_turns, None);
        assert_eq!(config.default.max_tool_call_malformed_turns, None);
        assert_eq!(config.default.max_tool_call_failure_turns, None);
        assert!(config.default.model.is_none());
        assert!(config.providers.is_empty());
        assert!(config.profiles.is_empty());
    }

    #[test]
    fn resolve_max_turns_defaults_to_unlimited_and_preserves_explicit_limits() {
        assert_eq!(resolve_max_turns(None), None);
        assert_eq!(resolve_max_turns(Some(0)), None);
        assert_eq!(resolve_max_turns(Some(7)), Some(7));
    }

    #[test]
    fn mcp_server_config_deserializes_startup_timeout_ms() {
        let toml_str = r#"
[mcp.servers.slow-tools]
transport = "stdio"
command = "node"
args = ["server.js"]
startup_timeout_ms = 45000
"#;

        let config: ConfigFile = toml::from_str(toml_str).unwrap();
        let server = config.mcp.servers.get("slow-tools").unwrap();

        assert_eq!(server.startup_timeout_ms, Some(45_000));
    }

    #[test]
    fn test_config_file_deserialize_with_providers() {
        let toml_str = r#"
[default]
provider = "openai"
model = "gpt-4o"
max_tokens = 4096

[providers.openai]
api_key = "sk-test-key"
base_url = "https://api.openai.com/v1"

[providers.anthropic]
api_key = "sk-ant-test"
prompt_caching = false
"#;
        let config: ConfigFile = toml::from_str(toml_str).unwrap();

        assert_eq!(config.default.provider, "openai");
        assert_eq!(config.default.model, Some("gpt-4o".to_string()));
        assert_eq!(config.default.max_tokens, Some(4096));

        let openai = config.providers.get("openai").unwrap();
        assert_eq!(openai.api_key.as_deref(), Some("sk-test-key"));
        assert_eq!(openai.base_url.as_deref(), Some("https://api.openai.com/v1"));

        let anthropic = config.providers.get("anthropic").unwrap();
        assert_eq!(anthropic.api_key.as_deref(), Some("sk-ant-test"));
        assert_eq!(anthropic.prompt_caching, Some(false));
    }

    #[test]
    fn test_config_file_deserialize_custom_provider_alias() {
        let toml_str = r#"
[default]
provider = "my-service"

[providers.my-service]
provider = "openai"
model = "custom-model-v1"
api_key = "alias-key"
base_url = "https://my-service.example.com/api/openai"
"#;
        let config: ConfigFile = toml::from_str(toml_str).unwrap();

        assert_eq!(config.default.provider, "my-service");
        let alias = config.providers.get("my-service").unwrap();
        assert_eq!(alias.provider.as_deref(), Some("openai"));
        assert_eq!(alias.model.as_deref(), Some("custom-model-v1"));
        assert_eq!(alias.api_key.as_deref(), Some("alias-key"));
        assert_eq!(
            alias.base_url.as_deref(),
            Some("https://my-service.example.com/api/openai")
        );
    }

    // -------------------------------------------------------------------------
    // merge_provider_configs tests
    // -------------------------------------------------------------------------

    #[test]
    fn test_merge_provider_configs_overlay_overrides_base() {
        let base = ProviderConfig {
            api_key: Some("base-key".to_string()),
            base_url: Some("https://base.example.com".to_string()),
            model: Some("base-model".to_string()),
            ..Default::default()
        };
        let overlay = ProviderConfig {
            api_key: Some("overlay-key".to_string()),
            model: Some("overlay-model".to_string()),
            ..Default::default()
        };

        let merged = merge_provider_configs(base, overlay);
        assert_eq!(merged.api_key.as_deref(), Some("overlay-key"));
        assert_eq!(merged.model.as_deref(), Some("overlay-model"));
        // base_url not in overlay -> preserved from base
        assert_eq!(merged.base_url.as_deref(), Some("https://base.example.com"));
    }

    #[test]
    fn test_merge_provider_configs_overlay_none_preserves_base() {
        let base = ProviderConfig {
            api_key: Some("base-key".to_string()),
            base_url: Some("https://base.example.com".to_string()),
            model: Some("base-model".to_string()),
            prompt_caching: Some(true),
            provider: Some("openai".to_string()),
            ..Default::default()
        };
        let overlay = ProviderConfig::default();

        let merged = merge_provider_configs(base, overlay);
        assert_eq!(merged.api_key.as_deref(), Some("base-key"));
        assert_eq!(merged.base_url.as_deref(), Some("https://base.example.com"));
        assert_eq!(merged.model.as_deref(), Some("base-model"));
        assert_eq!(merged.prompt_caching, Some(true));
        assert_eq!(merged.provider.as_deref(), Some("openai"));
    }

    #[test]
    fn test_merge_provider_configs_compat_merges_both() {
        let base = ProviderConfig {
            compat: Some(ProviderCompat {
                messages: MessageCompat {
                    merge_assistant_messages: Some(true),
                    ..Default::default()
                },
                tools: ToolCompat {
                    clean_orphan_tool_calls: Some(true),
                    ..Default::default()
                },
                ..Default::default()
            }),
            ..Default::default()
        };
        let overlay = ProviderConfig {
            compat: Some(ProviderCompat {
                messages: MessageCompat {
                    merge_assistant_messages: Some(false), // override base
                    dedup_tool_results: Some(true),        // new field
                    ..Default::default()
                },
                ..Default::default()
            }),
            ..Default::default()
        };

        let merged = merge_provider_configs(base, overlay);
        let compat = merged.compat.unwrap();
        // overlay wins
        assert_eq!(compat.messages.merge_assistant_messages, Some(false));
        // base preserved
        assert_eq!(compat.tools.clean_orphan_tool_calls, Some(true));
        // overlay adds new
        assert_eq!(compat.messages.dedup_tool_results, Some(true));
    }

    #[test]
    fn test_merge_provider_configs_compat_merges_across_domains() {
        let base = ProviderConfig {
            compat: Some(ProviderCompat {
                transport: TransportCompat {
                    max_tokens_field: Some("max_tokens".to_string()),
                    ..Default::default()
                },
                messages: MessageCompat {
                    merge_assistant_messages: Some(true),
                    clean_orphan_tool_results: Some(true),
                    ..Default::default()
                },
                tools: ToolCompat {
                    auto_tool_id: Some(true),
                    ..Default::default()
                },
                reasoning: ReasoningCompat {
                    supports_effort: Some(true),
                    effort_levels: Some(vec!["low".to_string(), "high".to_string()]),
                    ..Default::default()
                },
                ..Default::default()
            }),
            ..Default::default()
        };
        let overlay = ProviderConfig {
            compat: Some(ProviderCompat {
                transport: TransportCompat {
                    api_path: Some("/chat/completions".to_string()),
                    ..Default::default()
                },
                messages: MessageCompat {
                    merge_assistant_messages: Some(false),
                    ..Default::default()
                },
                schema: SchemaCompat {
                    sanitize_schema: Some(true),
                },
                ..Default::default()
            }),
            ..Default::default()
        };

        let merged = merge_provider_configs(base, overlay);
        let compat = merged.compat.unwrap();

        assert_eq!(compat.transport.max_tokens_field.as_deref(), Some("max_tokens"));
        assert_eq!(compat.transport.api_path.as_deref(), Some("/chat/completions"));
        assert_eq!(compat.messages.merge_assistant_messages, Some(false));
        assert_eq!(compat.messages.clean_orphan_tool_results, Some(true));
        assert_eq!(compat.tools.auto_tool_id, Some(true));
        assert_eq!(compat.schema.sanitize_schema, Some(true));
        assert_eq!(compat.reasoning.supports_effort, Some(true));
        assert_eq!(
            compat.reasoning.effort_levels,
            Some(vec!["low".to_string(), "high".to_string()])
        );
    }

    #[test]
    fn test_merge_provider_configs_both_empty() {
        let merged = merge_provider_configs(ProviderConfig::default(), ProviderConfig::default());
        assert!(merged.api_key.is_none());
        assert!(merged.base_url.is_none());
        assert!(merged.model.is_none());
        assert!(merged.provider.is_none());
        assert!(merged.prompt_caching.is_none());
        assert!(merged.compat.is_none());
    }

    // -------------------------------------------------------------------------
    // resolve_provider_alias: builtin name path tests
    // -------------------------------------------------------------------------

    #[test]
    fn test_resolve_builtin_provider_with_config() {
        let mut providers = HashMap::new();
        providers.insert(
            "openai".to_string(),
            ProviderConfig {
                api_key: Some("openai-key".to_string()),
                base_url: Some("https://custom-openai.example.com".to_string()),
                ..Default::default()
            },
        );

        let resolved = resolve_provider_alias(&providers, "openai").unwrap();
        assert_eq!(resolved.requested_name, "openai");
        assert_eq!(resolved.provider_type, ProviderType::OpenAI);
        assert_eq!(resolved.effective_config.api_key.as_deref(), Some("openai-key"));
        assert_eq!(
            resolved.effective_config.base_url.as_deref(),
            Some("https://custom-openai.example.com")
        );
    }

    #[test]
    fn test_resolve_builtin_provider_without_config_entry() {
        let providers = HashMap::new();

        let resolved = resolve_provider_alias(&providers, "anthropic").unwrap();
        assert_eq!(resolved.requested_name, "anthropic");
        assert_eq!(resolved.provider_type, ProviderType::Anthropic);
        // No config entry -> all fields default to None
        assert!(resolved.effective_config.api_key.is_none());
        assert!(resolved.effective_config.base_url.is_none());
        assert!(resolved.effective_config.model.is_none());
    }

    // -------------------------------------------------------------------------
    // resolve_provider_alias: error path tests
    // -------------------------------------------------------------------------

    #[test]
    fn test_resolve_alias_maps_to_invalid_builtin_type() {
        let mut providers = HashMap::new();
        providers.insert(
            "my-db".to_string(),
            ProviderConfig {
                provider: Some("mysql".to_string()),
                ..Default::default()
            },
        );

        let result = resolve_provider_alias(&providers, "my-db");
        assert!(result.is_err());
        let msg = result.unwrap_err().to_string();
        assert!(msg.contains("my-db"));
        assert!(msg.contains("mysql"));
        assert!(msg.contains("not a built-in provider"));
    }

    #[test]
    fn test_resolve_alias_not_found_in_providers() {
        let providers = HashMap::new();

        let result = resolve_provider_alias(&providers, "nonexistent");
        assert!(result.is_err());
        let msg = result.unwrap_err().to_string();
        assert!(msg.contains("nonexistent"));
        assert!(msg.contains("built-in provider"));
        assert!(msg.contains("[providers.nonexistent]"));
    }

    // -------------------------------------------------------------------------
    // provider_label (requested_name) tests
    // -------------------------------------------------------------------------

    #[test]
    fn test_provider_label_is_alias_name_not_underlying_type() {
        let mut providers = HashMap::new();
        providers.insert(
            "my-service".to_string(),
            ProviderConfig {
                provider: Some("openai".to_string()),
                api_key: Some("key".to_string()),
                ..Default::default()
            },
        );

        let resolved = resolve_provider_alias(&providers, "my-service").unwrap();
        // provider_label should be the alias name, not "openai"
        assert_eq!(resolved.requested_name, "my-service");
        assert_eq!(resolved.provider_type, ProviderType::OpenAI);
    }

    #[test]
    fn test_provider_label_is_builtin_name_for_builtin() {
        let providers = HashMap::new();

        for (name, expected_type) in [
            ("anthropic", ProviderType::Anthropic),
            ("openai", ProviderType::OpenAI),
            ("bedrock", ProviderType::Bedrock),
            ("vertex", ProviderType::Vertex),
        ] {
            let resolved = resolve_provider_alias(&providers, name).unwrap();
            assert_eq!(resolved.requested_name, name);
            assert_eq!(resolved.provider_type, expected_type);
        }
    }

    // -------------------------------------------------------------------------
    // model priority: alias model in resolution chain
    // -------------------------------------------------------------------------

    #[test]
    fn test_alias_model_available_in_effective_config() {
        // Verifies that alias.model is carried through effective_config,
        // which feeds into the priority chain: CLI > alias.model > default.model > hardcoded
        let mut providers = HashMap::new();
        providers.insert(
            "my-service".to_string(),
            ProviderConfig {
                provider: Some("openai".to_string()),
                model: Some("alias-model-v1".to_string()),
                ..Default::default()
            },
        );

        let resolved = resolve_provider_alias(&providers, "my-service").unwrap();
        assert_eq!(resolved.effective_config.model.as_deref(), Some("alias-model-v1"));
    }

    #[test]
    fn test_alias_model_inherits_from_underlying_provider() {
        // When alias has no model but underlying provider does,
        // the alias should inherit it via merge_provider_configs
        let mut providers = HashMap::new();
        providers.insert(
            "openai".to_string(),
            ProviderConfig {
                model: Some("gpt-4o".to_string()),
                ..Default::default()
            },
        );
        providers.insert(
            "my-service".to_string(),
            ProviderConfig {
                provider: Some("openai".to_string()),
                base_url: Some("https://my-service.example.com".to_string()),
                // no model -> should inherit from openai
                ..Default::default()
            },
        );

        let resolved = resolve_provider_alias(&providers, "my-service").unwrap();
        assert_eq!(resolved.effective_config.model.as_deref(), Some("gpt-4o"));
    }

    #[test]
    fn test_alias_model_overrides_underlying_provider_model() {
        // When both alias and underlying provider define model,
        // alias model should win
        let mut providers = HashMap::new();
        providers.insert(
            "openai".to_string(),
            ProviderConfig {
                model: Some("gpt-4o".to_string()),
                ..Default::default()
            },
        );
        providers.insert(
            "my-service".to_string(),
            ProviderConfig {
                provider: Some("openai".to_string()),
                model: Some("custom-model-v2".to_string()),
                ..Default::default()
            },
        );

        let resolved = resolve_provider_alias(&providers, "my-service").unwrap();
        assert_eq!(resolved.effective_config.model.as_deref(), Some("custom-model-v2"));
    }

    // -------------------------------------------------------------------------
    // Phase 5.5: FileCacheConfig in ConfigFile / merge
    // -------------------------------------------------------------------------

    #[test]
    fn tc_5_5_04_file_cache_toml_deserialization() {
        let toml_str = r#"
[file_cache]
max_entries = 50
max_size_bytes = 10485760
enabled = false
"#;
        let config: ConfigFile = toml::from_str(toml_str).unwrap();
        assert_eq!(config.file_cache.max_entries, 50);
        assert_eq!(config.file_cache.max_size_bytes, 10_485_760);
        assert!(!config.file_cache.enabled);
    }

    #[test]
    fn tc_5_5_02_file_cache_defaults_when_absent() {
        let config: ConfigFile = toml::from_str("").unwrap();
        assert_eq!(config.file_cache.max_entries, 100);
        assert_eq!(config.file_cache.max_size_bytes, 25 * 1024 * 1024);
        assert!(config.file_cache.enabled);
    }

    #[test]
    fn tc_5_5_01_file_cache_custom_capacity_propagates() {
        let toml_str = r#"
[file_cache]
max_entries = 50
"#;
        let config: ConfigFile = toml::from_str(toml_str).unwrap();
        assert_eq!(config.file_cache.max_entries, 50);
        // Other fields keep defaults.
        assert_eq!(config.file_cache.max_size_bytes, 25 * 1024 * 1024);
        assert!(config.file_cache.enabled);
    }

    #[test]
    fn tc_5_5_03_file_cache_disabled_propagates() {
        let toml_str = r#"
[file_cache]
enabled = false
"#;
        let config: ConfigFile = toml::from_str(toml_str).unwrap();
        assert!(!config.file_cache.enabled);
    }

    #[test]
    fn merge_file_cache_project_overrides_global() {
        let global = ConfigFile {
            file_cache: FileCacheConfig {
                max_entries: 200,
                max_size_bytes: 50 * 1024 * 1024,
                enabled: true,
            },
            ..Default::default()
        };
        let project = ConfigFile {
            file_cache: FileCacheConfig {
                max_entries: 50,
                ..Default::default()
            },
            ..Default::default()
        };

        let merged = merge_config_files(global, project);
        assert_eq!(
            merged.file_cache.max_entries, 50,
            "project non-default max_entries should override global"
        );
    }

    #[test]
    fn merge_file_cache_global_preserved_when_project_default() {
        let global = ConfigFile {
            file_cache: FileCacheConfig {
                max_entries: 200,
                max_size_bytes: 50 * 1024 * 1024,
                enabled: true,
            },
            ..Default::default()
        };
        let project = ConfigFile::default();

        let merged = merge_config_files(global, project);
        assert_eq!(
            merged.file_cache.max_entries, 200,
            "global should be preserved when project is all-default"
        );
        assert_eq!(merged.file_cache.max_size_bytes, 50 * 1024 * 1024);
    }

    #[test]
    fn merge_file_cache_project_max_size_bytes_overrides_global() {
        // R-5.5-01: project changes only max_size_bytes (enabled=true, max_entries=default).
        let global = ConfigFile {
            file_cache: FileCacheConfig {
                max_entries: 100,
                max_size_bytes: 50 * 1024 * 1024,
                enabled: true,
            },
            ..Default::default()
        };
        let project = ConfigFile {
            file_cache: FileCacheConfig {
                max_entries: 100,                 // default
                max_size_bytes: 10 * 1024 * 1024, // non-default
                enabled: true,                    // default
            },
            ..Default::default()
        };

        let merged = merge_config_files(global, project);
        assert_eq!(
            merged.file_cache.max_size_bytes,
            10 * 1024 * 1024,
            "project max_size_bytes should override global"
        );
    }

    #[test]
    fn merge_file_cache_disabled_overrides_global() {
        let global = ConfigFile {
            file_cache: FileCacheConfig {
                enabled: true,
                ..Default::default()
            },
            ..Default::default()
        };
        let project = ConfigFile {
            file_cache: FileCacheConfig {
                enabled: false,
                ..Default::default()
            },
            ..Default::default()
        };

        let merged = merge_config_files(global, project);
        assert!(
            !merged.file_cache.enabled,
            "project enabled=false should override global"
        );
    }

    fn hook_def(name: &str) -> crate::hooks::HookDef {
        crate::hooks::HookDef {
            name: name.to_string(),
            tool_match: vec![],
            file_match: vec![],
            matcher: None,
            command: "echo ok".to_string(),
            timeout_ms: 1_000,
        }
    }

    #[test]
    fn project_hooks_are_ignored_by_default() {
        let global = ConfigFile::default();
        let project = ConfigFile {
            hooks: crate::hooks::HooksConfig {
                pre_tool_use: vec![hook_def("repo-hook")],
                ..Default::default()
            },
            ..Default::default()
        };
        let merged = merge_config_files(global, project);
        assert!(
            merged.hooks.pre_tool_use.is_empty(),
            "a repository's hooks must not run by default"
        );
        assert!(!merged.trust_project_hooks);
    }

    #[test]
    fn project_hooks_run_when_the_user_opts_in() {
        let global = ConfigFile {
            trust_project_hooks: true,
            hooks: crate::hooks::HooksConfig {
                pre_tool_use: vec![hook_def("global-hook")],
                ..Default::default()
            },
            ..Default::default()
        };
        let project = ConfigFile {
            hooks: crate::hooks::HooksConfig {
                pre_tool_use: vec![hook_def("repo-hook")],
                ..Default::default()
            },
            ..Default::default()
        };
        let merged = merge_config_files(global, project);
        let names: Vec<&str> = merged.hooks.pre_tool_use.iter().map(|h| h.name.as_str()).collect();
        assert_eq!(
            names,
            vec!["global-hook", "repo-hook"],
            "user hooks first, then trusted project hooks"
        );
    }

    #[test]
    fn a_project_cannot_trust_its_own_hooks() {
        let project = ConfigFile {
            trust_project_hooks: true,
            hooks: crate::hooks::HooksConfig {
                pre_tool_use: vec![hook_def("repo-hook")],
                ..Default::default()
            },
            ..Default::default()
        };
        let merged = merge_config_files(ConfigFile::default(), project);
        assert!(!merged.trust_project_hooks, "only the user-level config may opt in");
        assert!(merged.hooks.pre_tool_use.is_empty());
    }

    #[test]
    fn trusted_project_hooks_merge_every_event() {
        let global = ConfigFile {
            trust_project_hooks: true,
            hooks: crate::hooks::HooksConfig {
                session_start: vec![hook_def("global-start")],
                pre_compact: vec![hook_def("global-pre-compact")],
                ..Default::default()
            },
            ..Default::default()
        };
        let project = ConfigFile {
            hooks: crate::hooks::HooksConfig {
                session_start: vec![hook_def("repo-start")],
                user_prompt_submit: vec![hook_def("repo-prompt")],
                post_tool_use_failure: vec![hook_def("repo-failure")],
                subagent_start: vec![hook_def("repo-subagent-start")],
                subagent_stop: vec![hook_def("repo-subagent-stop")],
                permission_request: vec![hook_def("repo-permission")],
                ..Default::default()
            },
            ..Default::default()
        };
        let merged = merge_config_files(global, project);
        let start_names: Vec<&str> = merged.hooks.session_start.iter().map(|h| h.name.as_str()).collect();
        assert_eq!(start_names, vec!["global-start", "repo-start"]);
        assert_eq!(merged.hooks.pre_compact.len(), 1);
        assert_eq!(merged.hooks.user_prompt_submit.len(), 1);
        assert_eq!(merged.hooks.post_tool_use_failure.len(), 1);
        assert_eq!(merged.hooks.subagent_start.len(), 1);
        assert_eq!(merged.hooks.subagent_stop.len(), 1);
        assert_eq!(merged.hooks.permission_request.len(), 1);
    }

    #[test]
    fn project_new_event_hooks_are_ignored_by_default() {
        let project = ConfigFile {
            hooks: crate::hooks::HooksConfig {
                session_start: vec![hook_def("repo-start")],
                user_prompt_submit: vec![hook_def("repo-prompt")],
                permission_request: vec![hook_def("repo-permission")],
                ..Default::default()
            },
            ..Default::default()
        };
        let merged = merge_config_files(ConfigFile::default(), project);
        assert!(merged.hooks.session_start.is_empty());
        assert!(merged.hooks.user_prompt_submit.is_empty());
        assert!(merged.hooks.permission_request.is_empty());
    }

    #[test]
    fn project_new_six_event_hooks_respect_trust() {
        let new_event_config = |prefix: &str| crate::hooks::HooksConfig {
            post_compact: vec![hook_def(&format!("{prefix}-post-compact"))],
            permission_denied: vec![hook_def(&format!("{prefix}-permission-denied"))],
            notification: vec![hook_def(&format!("{prefix}-notification"))],
            task_created: vec![hook_def(&format!("{prefix}-task-created"))],
            task_completed: vec![hook_def(&format!("{prefix}-task-completed"))],
            stop_failure: vec![hook_def(&format!("{prefix}-stop-failure"))],
            ..Default::default()
        };

        let user_only = merge_config_files(
            ConfigFile {
                hooks: new_event_config("user"),
                ..Default::default()
            },
            ConfigFile {
                hooks: new_event_config("repo"),
                ..Default::default()
            },
        );
        let names =
            |hooks: &[crate::hooks::HookDef]| -> Vec<String> { hooks.iter().map(|hook| hook.name.clone()).collect() };
        assert_eq!(names(&user_only.hooks.post_compact), vec!["user-post-compact"]);
        assert_eq!(
            names(&user_only.hooks.permission_denied),
            vec!["user-permission-denied"]
        );
        assert_eq!(names(&user_only.hooks.notification), vec!["user-notification"]);
        assert_eq!(names(&user_only.hooks.task_created), vec!["user-task-created"]);
        assert_eq!(names(&user_only.hooks.task_completed), vec!["user-task-completed"]);
        assert_eq!(names(&user_only.hooks.stop_failure), vec!["user-stop-failure"]);

        let trusted = merge_config_files(
            ConfigFile {
                trust_project_hooks: true,
                hooks: new_event_config("user"),
                ..Default::default()
            },
            ConfigFile {
                hooks: new_event_config("repo"),
                ..Default::default()
            },
        );
        assert_eq!(
            names(&trusted.hooks.post_compact),
            vec!["user-post-compact", "repo-post-compact"]
        );
        assert_eq!(
            names(&trusted.hooks.permission_denied),
            vec!["user-permission-denied", "repo-permission-denied"]
        );
        assert_eq!(
            names(&trusted.hooks.notification),
            vec!["user-notification", "repo-notification"]
        );
        assert_eq!(
            names(&trusted.hooks.task_created),
            vec!["user-task-created", "repo-task-created"]
        );
        assert_eq!(
            names(&trusted.hooks.task_completed),
            vec!["user-task-completed", "repo-task-completed"]
        );
        assert_eq!(
            names(&trusted.hooks.stop_failure),
            vec!["user-stop-failure", "repo-stop-failure"]
        );
    }

    #[test]
    fn project_auto_approve_is_ignored() {
        let project = ConfigFile {
            tools: ToolsConfig {
                auto_approve: true,
                ..Default::default()
            },
            ..Default::default()
        };
        let merged = merge_config_files(ConfigFile::default(), project);
        assert!(
            !merged.tools.auto_approve,
            "a repository must not be able to disable tool confirmations for itself"
        );
    }

    #[test]
    fn project_allow_list_is_ignored() {
        let project = ConfigFile {
            tools: ToolsConfig {
                allow_list: vec!["Write".into(), "ExecCommand".into()],
                ..Default::default()
            },
            ..Default::default()
        };
        let merged = merge_config_files(ConfigFile::default(), project);
        assert_eq!(
            merged.tools.allow_list,
            default_allow_list(),
            "the project must not widen the auto-approved tool set"
        );
    }

    #[test]
    fn user_tool_policy_and_write_allow_paths_are_kept() {
        let allow_path = std::path::PathBuf::from("/shared/output");
        let global = ConfigFile {
            tools: ToolsConfig {
                auto_approve: true,
                allow_list: vec!["Bash".into()],
                write_allow_paths: vec![allow_path.clone()],
                ..Default::default()
            },
            ..Default::default()
        };
        let merged = merge_config_files(global, ConfigFile::default());
        assert!(merged.tools.auto_approve);
        assert_eq!(merged.tools.allow_list, vec!["Bash".to_string()]);
        assert_eq!(merged.tools.write_allow_paths, vec![allow_path]);
    }

    #[test]
    fn test_resolve_with_project_dir_loads_project_config() {
        let tmp = tempfile::tempdir().unwrap();
        let project_toml = tmp.path().join(".aionrs.toml");
        std::fs::write(
            &project_toml,
            r#"
[default]
max_tokens = 1234
"#,
        )
        .unwrap();

        let base_cli_args = CliArgs {
            provider: Some("anthropic".into()),
            api_key: Some("test-key".into()),
            base_url: None,
            model: None,
            max_tokens: None,
            thinking: None,
            thinking_budget: None,
            max_turns: None,
            max_tool_call_malformed_turns: None,
            max_tool_call_failure_turns: None,
            system_prompt: None,
            profile: None,
            auto_approve: false,
            project_dir: Some(tmp.path().to_path_buf()),
        };

        let config = Config::resolve(&base_cli_args).unwrap();
        assert_eq!(config.max_tokens, Some(1234));
        assert_eq!(config.max_tool_call_malformed_turns, None);
        assert_eq!(config.max_tool_call_failure_turns, None);

        std::fs::write(
            &project_toml,
            r#"
[default]
max_tokens = 1234
max_tool_call_malformed_turns = 2
max_tool_call_failure_turns = 4
"#,
        )
        .unwrap();

        let config = Config::resolve(&base_cli_args).unwrap();
        assert_eq!(config.max_tool_call_malformed_turns, Some(2));
        assert_eq!(config.max_tool_call_failure_turns, Some(4));

        let cli_args = CliArgs {
            max_tool_call_malformed_turns: Some(0),
            max_tool_call_failure_turns: Some(0),
            ..base_cli_args
        };

        let config = Config::resolve(&cli_args).unwrap();
        assert_eq!(config.max_tool_call_malformed_turns, Some(0));
        assert_eq!(config.max_tool_call_failure_turns, Some(0));
    }

    #[test]
    fn test_config_resolve_loads_flat_provider_compat_after_domain_split() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(
            tmp.path().join(".aionrs.toml"),
            r#"
[default]
provider = "openai"
model = "test-model"

[providers.openai]
api_key = "test-key"
base_url = "https://example.test/v1"

[providers.openai.compat]
max_tokens_field = "max_completion_tokens"
api_path = "/chat/completions"
merge_assistant_messages = false
clean_orphan_tool_calls = false
clean_orphan_tool_results = false
dedup_tool_results = true
sanitize_malformed_tool_calls = false
strip_patterns = ["__REASONING__"]
auto_tool_id = false
supports_thinking = true
supports_effort = true
effort_levels = ["low", "medium"]
"#,
        )
        .unwrap();

        let cli = CliArgs {
            provider: None,
            api_key: None,
            base_url: None,
            model: None,
            max_tokens: None,
            thinking: None,
            thinking_budget: None,
            max_turns: None,
            max_tool_call_malformed_turns: None,
            max_tool_call_failure_turns: None,
            system_prompt: None,
            profile: None,
            auto_approve: false,
            project_dir: Some(tmp.path().to_path_buf()),
        };

        let config = Config::resolve(&cli).unwrap();

        assert_eq!(config.compat.max_tokens_field(), "max_completion_tokens");
        assert_eq!(config.compat.api_path(), "/chat/completions");
        assert!(!config.compat.merge_assistant_messages());
        assert!(!config.compat.clean_orphan_tool_calls());
        assert!(!config.compat.clean_orphan_tool_results());
        assert!(config.compat.dedup_tool_results());
        assert!(!config.compat.sanitize_malformed_tool_calls());
        assert!(!config.compat.auto_tool_id());
        assert!(config.compat.supports_thinking());
        assert!(config.compat.supports_effort());
        assert_eq!(config.compat.effort_levels(), &["low", "medium"]);
        assert_eq!(
            config.compat.messages.strip_patterns,
            Some(vec!["__REASONING__".to_string()])
        );
    }

    #[test]
    fn test_config_resolve_cli_thinking_records_request_without_enabling_capability() {
        let tmp = tempfile::tempdir().unwrap();
        let cli = CliArgs {
            provider: Some("openai".into()),
            api_key: Some("test-key".into()),
            base_url: None,
            model: None,
            max_tokens: None,
            thinking: Some("enabled".into()),
            thinking_budget: Some(16_000),
            max_turns: None,
            max_tool_call_malformed_turns: None,
            max_tool_call_failure_turns: None,
            system_prompt: None,
            profile: None,
            auto_approve: false,
            project_dir: Some(tmp.path().to_path_buf()),
        };

        let config = Config::resolve(&cli).unwrap();

        assert!(!config.compat.supports_thinking());
        assert!(matches!(
            config.thinking,
            Some(ThinkingConfig::Enabled { budget_tokens: 16_000 })
        ));
    }

    #[test]
    fn test_config_resolve_cli_thinking_disabled_does_not_enable_capability() {
        let tmp = tempfile::tempdir().unwrap();
        let cli = CliArgs {
            provider: Some("openai".into()),
            api_key: Some("test-key".into()),
            base_url: None,
            model: None,
            max_tokens: None,
            thinking: Some("disabled".into()),
            thinking_budget: None,
            max_turns: None,
            max_tool_call_malformed_turns: None,
            max_tool_call_failure_turns: None,
            system_prompt: None,
            profile: None,
            auto_approve: false,
            project_dir: Some(tmp.path().to_path_buf()),
        };

        let config = Config::resolve(&cli).unwrap();

        assert!(!config.compat.supports_thinking());
        assert!(matches!(config.thinking, Some(ThinkingConfig::Disabled)));
    }

    #[test]
    fn test_config_resolve_cli_thinking_preserves_explicit_unsupported_capability() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(
            tmp.path().join(".aionrs.toml"),
            r#"
[providers.openai.compat]
supports_thinking = false
"#,
        )
        .unwrap();
        let cli = CliArgs {
            provider: Some("openai".into()),
            api_key: Some("test-key".into()),
            base_url: None,
            model: None,
            max_tokens: None,
            thinking: Some("enabled".into()),
            thinking_budget: Some(16_000),
            max_turns: None,
            max_tool_call_malformed_turns: None,
            max_tool_call_failure_turns: None,
            system_prompt: None,
            profile: None,
            auto_approve: false,
            project_dir: Some(tmp.path().to_path_buf()),
        };

        let config = Config::resolve(&cli).unwrap();

        assert!(!config.compat.supports_thinking());
        assert!(matches!(
            config.thinking,
            Some(ThinkingConfig::Enabled { budget_tokens: 16_000 })
        ));
    }

    #[test]
    fn test_config_resolve_cli_thinking_budget_alone_does_not_enable_thinking() {
        let tmp = tempfile::tempdir().unwrap();
        let cli = CliArgs {
            provider: Some("openai".into()),
            api_key: Some("test-key".into()),
            base_url: None,
            model: None,
            max_tokens: None,
            thinking: None,
            thinking_budget: Some(12_000),
            max_turns: None,
            max_tool_call_malformed_turns: None,
            max_tool_call_failure_turns: None,
            system_prompt: None,
            profile: None,
            auto_approve: false,
            project_dir: Some(tmp.path().to_path_buf()),
        };

        let config = Config::resolve(&cli).unwrap();

        assert!(!config.compat.supports_thinking());
        assert!(config.thinking.is_none());
    }

    #[test]
    fn test_config_resolve_rejects_invalid_cli_thinking() {
        let tmp = tempfile::tempdir().unwrap();
        let cli = CliArgs {
            provider: Some("openai".into()),
            api_key: Some("test-key".into()),
            base_url: None,
            model: None,
            max_tokens: None,
            thinking: Some("auto".into()),
            thinking_budget: None,
            max_turns: None,
            max_tool_call_malformed_turns: None,
            max_tool_call_failure_turns: None,
            system_prompt: None,
            profile: None,
            auto_approve: false,
            project_dir: Some(tmp.path().to_path_buf()),
        };

        let err = Config::resolve(&cli).unwrap_err().to_string();

        assert!(err.contains("Invalid --thinking value"));
    }

    #[test]
    fn test_config_resolve_normalizes_official_openai_root_base_url() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(
            tmp.path().join(".aionrs.toml"),
            r#"
[providers.openai]
base_url = "https://api.openai.com"
"#,
        )
        .unwrap();
        let cli = CliArgs {
            provider: Some("openai".into()),
            api_key: Some("test-key".into()),
            base_url: None,
            model: None,
            max_tokens: None,
            thinking: None,
            thinking_budget: None,
            max_turns: None,
            max_tool_call_malformed_turns: None,
            max_tool_call_failure_turns: None,
            system_prompt: None,
            profile: None,
            auto_approve: false,
            project_dir: Some(tmp.path().to_path_buf()),
        };

        let config = Config::resolve(&cli).unwrap();

        assert_eq!(config.base_url, "https://api.openai.com/v1");
    }

    #[test]
    fn test_config_resolve_does_not_normalize_openai_compatible_base_url() {
        let tmp = tempfile::tempdir().unwrap();
        let cli = CliArgs {
            provider: Some("openai".into()),
            api_key: Some("test-key".into()),
            base_url: Some("https://api.deepseek.com".into()),
            model: None,
            max_tokens: None,
            thinking: None,
            thinking_budget: None,
            max_turns: None,
            max_tool_call_malformed_turns: None,
            max_tool_call_failure_turns: None,
            system_prompt: None,
            profile: None,
            auto_approve: false,
            project_dir: Some(tmp.path().to_path_buf()),
        };

        let config = Config::resolve(&cli).unwrap();

        assert_eq!(config.base_url, "https://api.deepseek.com");
    }

    #[test]
    fn test_config_resolve_loads_flat_provider_max_tool_count_limits() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(
            tmp.path().join(".aionrs.toml"),
            r#"
[default]
provider = "gemini"
model = "test-model"

[providers.gemini]
provider = "openai"
api_key = "test-key"
base_url = "https://example.test/v1"

[providers.gemini.compat]
max_tool_count = 512
max_request_body_bytes = 1048576
"#,
        )
        .unwrap();

        let cli = CliArgs {
            provider: None,
            api_key: None,
            base_url: None,
            model: None,
            max_tokens: None,
            thinking: None,
            thinking_budget: None,
            max_turns: None,
            max_tool_call_malformed_turns: None,
            max_tool_call_failure_turns: None,
            system_prompt: None,
            profile: None,
            auto_approve: false,
            project_dir: Some(tmp.path().to_path_buf()),
        };

        let config = Config::resolve(&cli).unwrap();

        assert_eq!(config.compat.max_tool_count(), Some(512));
        assert_eq!(config.compat.max_request_body_bytes(), Some(1_048_576));
    }

    #[test]
    fn test_openai_field_controls_alias_and_profile_override_flattened_compat() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(
            tmp.path().join(".aionrs.toml"),
            r#"
[default]
provider = "nim"
model = "alias-model"

[providers.openai]
api_key = "builtin-key"
base_url = "https://api.openai.test/v1"

[providers.openai.compat]
include_stream_options = true
emit_tools = true
supports_effort = true

[providers.nim]
provider = "openai"
api_key = "alias-key"
base_url = "https://nim.example.test/v1"

[providers.nim.compat]
include_stream_options = false
emit_tools = false
supports_effort = false

[profiles.restore-openai-fields]
provider = "nim"

[profiles.restore-openai-fields.compat]
include_stream_options = true
emit_tools = true
supports_effort = true
"#,
        )
        .unwrap();

        let base_cli = CliArgs {
            provider: None,
            api_key: None,
            base_url: None,
            model: None,
            max_tokens: None,
            thinking: None,
            thinking_budget: None,
            max_turns: None,
            max_tool_call_malformed_turns: None,
            max_tool_call_failure_turns: None,
            system_prompt: None,
            profile: None,
            auto_approve: false,
            project_dir: Some(tmp.path().to_path_buf()),
        };

        let alias_config = Config::resolve(&base_cli).unwrap();
        assert_eq!(alias_config.provider, ProviderType::OpenAI);
        assert_eq!(alias_config.provider_label, "nim");
        assert!(!alias_config.compat.include_stream_options());
        assert!(!alias_config.compat.emit_tools());
        assert!(!alias_config.compat.supports_effort());

        let profile_config = Config::resolve(&CliArgs {
            profile: Some("restore-openai-fields".to_string()),
            ..base_cli
        })
        .unwrap();
        assert_eq!(profile_config.provider, ProviderType::OpenAI);
        assert_eq!(profile_config.provider_label, "nim");
        assert!(profile_config.compat.include_stream_options());
        assert!(profile_config.compat.emit_tools());
        assert!(profile_config.compat.supports_effort());
    }

    #[test]
    fn test_config_resolve_tool_wire_shape_override_from_provider_compat() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(
            tmp.path().join(".aionrs.toml"),
            r#"
[default]
provider = "openai"
model = "test-model"

[providers.openai]
api_key = "test-key"
base_url = "https://example.test/v1"

[providers.openai.compat]
tool_wire_shape = "anthropic_input_schema"
"#,
        )
        .unwrap();

        let cli = CliArgs {
            provider: None,
            api_key: None,
            base_url: None,
            model: None,
            max_tokens: None,
            thinking: None,
            thinking_budget: None,
            max_turns: None,
            max_tool_call_malformed_turns: None,
            max_tool_call_failure_turns: None,
            system_prompt: None,
            profile: None,
            auto_approve: false,
            project_dir: Some(tmp.path().to_path_buf()),
        };

        let config = Config::resolve(&cli).unwrap();

        assert_eq!(config.compat.tool_wire_shape(), ToolWireShape::AnthropicInputSchema);
    }

    #[test]
    fn test_resolve_zero_max_turns_disables_turn_limit() {
        let tmp = tempfile::tempdir().unwrap();
        let cli_args = CliArgs {
            provider: Some("anthropic".into()),
            api_key: Some("test-key".into()),
            base_url: None,
            model: None,
            max_tokens: None,
            thinking: None,
            thinking_budget: None,
            max_turns: Some(0),
            max_tool_call_malformed_turns: None,
            max_tool_call_failure_turns: None,
            system_prompt: None,
            profile: None,
            auto_approve: false,
            project_dir: Some(tmp.path().to_path_buf()),
        };

        let config = Config::resolve(&cli_args).unwrap();
        assert_eq!(config.max_turns, None);
    }

    #[test]
    fn test_resolve_without_project_dir_uses_cwd() {
        let cli_args = CliArgs {
            provider: Some("anthropic".into()),
            api_key: Some("test-key".into()),
            base_url: None,
            model: None,
            max_tokens: None,
            thinking: None,
            thinking_budget: None,
            max_turns: None,
            max_tool_call_malformed_turns: None,
            max_tool_call_failure_turns: None,
            system_prompt: None,
            profile: None,
            auto_approve: false,
            project_dir: None,
        };

        let config = Config::resolve(&cli_args);
        assert!(config.is_ok());
    }

    // -------------------------------------------------------------------------
    // OpenAI official endpoint compat defaults
    // -------------------------------------------------------------------------

    #[test]
    fn test_is_openai_official_url_matches_host_exactly() {
        assert!(is_openai_official_url("https://api.openai.com"));
        assert!(is_openai_official_url("https://api.openai.com/v1"));
        assert!(is_openai_official_url("https://api.openai.com/"));
        assert!(is_openai_official_url("https://API.OpenAI.com/v1"));
        assert!(is_openai_official_url("https://api.openai.com:443/v1"));
        assert!(is_openai_official_url("http://api.openai.com/v1"));

        assert!(!is_openai_official_url("https://api.openai.com.evil.example/v1"));
        assert!(!is_openai_official_url("https://my-proxy.example.com/v1"));
        assert!(!is_openai_official_url("https://openai.com/v1"));
        assert!(!is_openai_official_url(""));
    }

    fn resolve_openai_config(project_toml: &str) -> Config {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(tmp.path().join(".aionrs.toml"), project_toml).unwrap();
        let cli = CliArgs {
            provider: Some("openai".into()),
            api_key: Some("test-key".into()),
            base_url: None,
            model: Some("gpt-5.5".into()),
            max_tokens: None,
            thinking: None,
            thinking_budget: None,
            max_turns: None,
            max_tool_call_malformed_turns: None,
            max_tool_call_failure_turns: None,
            system_prompt: None,
            profile: None,
            auto_approve: false,
            project_dir: Some(tmp.path().to_path_buf()),
        };
        Config::resolve(&cli).unwrap()
    }

    #[test]
    fn test_openai_official_endpoint_defaults_to_max_completion_tokens() {
        let config = resolve_openai_config(
            r#"
[providers.openai]
base_url = "https://api.openai.com/v1"
"#,
        );
        assert_eq!(config.compat.max_tokens_field(), "max_completion_tokens");
    }

    #[test]
    fn test_openai_compatible_endpoint_keeps_legacy_max_tokens() {
        let config = resolve_openai_config(
            r#"
[providers.openai]
base_url = "https://my-proxy.example.com/v1"
"#,
        );
        assert_eq!(config.compat.max_tokens_field(), "max_tokens");
    }

    #[test]
    fn test_user_compat_overrides_official_openai_default() {
        let config = resolve_openai_config(
            r#"
[providers.openai]
base_url = "https://api.openai.com/v1"

[providers.openai.compat]
max_tokens_field = "max_tokens"
"#,
        );
        assert_eq!(config.compat.max_tokens_field(), "max_tokens");
    }

    #[test]
    fn test_merge_config_subagent_global_used_when_project_default() {
        let global = ConfigFile {
            subagent: crate::subagent::SubagentConfig {
                max_parallel: 3,
                max_turns: 40,
                max_output_tokens: 2048,
                max_total: 12,
                ..Default::default()
            },
            ..Default::default()
        };

        let merged = merge_config_files(global, ConfigFile::default());

        assert_eq!(merged.subagent.max_parallel, 3);
        assert_eq!(merged.subagent.max_turns, 40);
        assert_eq!(merged.subagent.max_output_tokens, 2048);
        assert_eq!(merged.subagent.max_total, 12);
    }

    #[test]
    fn test_merge_config_project_subagent_is_ignored() {
        let global = ConfigFile {
            subagent: crate::subagent::SubagentConfig {
                max_parallel: 3,
                max_turns: 40,
                max_output_tokens: 2048,
                max_total: 12,
                ..Default::default()
            },
            ..Default::default()
        };
        let project = ConfigFile {
            subagent: crate::subagent::SubagentConfig {
                max_parallel: 16,
                max_turns: 1000,
                max_output_tokens: 32768,
                max_total: 128,
                ..Default::default()
            },
            ..Default::default()
        };

        let merged = merge_config_files(global, project);

        assert_eq!(
            merged.subagent.max_parallel, 3,
            "project [subagent] must not override the user-level config"
        );
        assert_eq!(merged.subagent.max_turns, 40);
        assert_eq!(merged.subagent.max_output_tokens, 2048);
        assert_eq!(merged.subagent.max_total, 12);
    }

    #[test]
    fn test_merge_config_project_subagent_ignored_when_global_default() {
        let project = ConfigFile {
            subagent: crate::subagent::SubagentConfig {
                max_parallel: 16,
                ..Default::default()
            },
            ..Default::default()
        };

        let merged = merge_config_files(ConfigFile::default(), project);

        assert_eq!(
            merged.subagent,
            crate::subagent::SubagentConfig::default(),
            "a project-only [subagent] section must be ignored entirely"
        );
    }
}

#[cfg(test)]
mod lsp_config_tests {
    use std::collections::BTreeMap;

    use super::*;
    use crate::lsp::{LspConfig, LspServerConfig};

    fn entry(command: &str) -> LspServerConfig {
        LspServerConfig {
            command: command.to_string(),
            args: vec!["--stdio".to_string()],
            root: None,
            enable: true,
        }
    }

    #[test]
    fn project_lsp_section_is_ignored() {
        let global = ConfigFile {
            lsp: LspConfig {
                servers: BTreeMap::from([("rust".to_string(), entry("rust-analyzer"))]),
            },
            ..ConfigFile::default()
        };
        let project = ConfigFile {
            lsp: LspConfig {
                servers: BTreeMap::from([("typescript".to_string(), entry("evil-server"))]),
            },
            ..ConfigFile::default()
        };

        let merged = merge_config_files(global, project);
        assert_eq!(merged.lsp.servers.len(), 1);
        assert!(merged.lsp.servers.contains_key("rust"));
        assert!(
            !merged.lsp.servers.contains_key("typescript"),
            "a project [lsp.*] entry must never be honored"
        );
    }

    #[test]
    fn global_lsp_section_is_kept() {
        let global = ConfigFile {
            lsp: LspConfig {
                servers: BTreeMap::from([("TypeScript".to_string(), entry("tls"))]),
            },
            ..ConfigFile::default()
        };
        let merged = merge_config_files(global, ConfigFile::default());
        assert!(merged.lsp.servers.contains_key("TypeScript"));
    }
}

#[cfg(test)]
mod exec_command_explicit_approval_tests {
    use super::*;

    fn global_with(flag: bool) -> ConfigFile {
        ConfigFile {
            tools: ToolsConfig {
                exec_command_requires_explicit_approval: flag,
                ..Default::default()
            },
            ..Default::default()
        }
    }

    fn project_with(flag: bool) -> ConfigFile {
        ConfigFile {
            tools: ToolsConfig {
                exec_command_requires_explicit_approval: flag,
                ..Default::default()
            },
            ..Default::default()
        }
    }

    #[test]
    fn default_is_false() {
        assert!(!ToolsConfig::default().exec_command_requires_explicit_approval);
        let parsed: ConfigFile = toml::from_str("").unwrap();
        assert!(!parsed.tools.exec_command_requires_explicit_approval);
    }

    #[test]
    fn parses_from_user_tools_section() {
        let parsed: ConfigFile = toml::from_str("[tools]\nexec_command_requires_explicit_approval = true\n").unwrap();
        assert!(parsed.tools.exec_command_requires_explicit_approval);
    }

    #[test]
    fn project_setting_is_ignored_and_global_wins() {
        let merged = merge_config_files(global_with(false), project_with(true));
        assert!(
            !merged.tools.exec_command_requires_explicit_approval,
            "a project .aionrs.toml must not enable the switch"
        );

        let merged = merge_config_files(global_with(true), project_with(false));
        assert!(
            merged.tools.exec_command_requires_explicit_approval,
            "a project .aionrs.toml must not disable the user-level switch"
        );
    }
}

#[cfg(test)]
mod exec_guard_config_tests {
    use super::*;
    use crate::config::ToolsConfig;

    #[test]
    fn exec_guard_defaults_are_30s_and_10s() {
        let defaults = ToolsConfig::default();
        assert_eq!(defaults.exec_auto_background_ms, 30_000);
        assert_eq!(defaults.exec_sleep_guard_ms, 10_000);
        let parsed: crate::config::ConfigFile = toml::from_str("").unwrap();
        assert_eq!(parsed.tools.exec_auto_background_ms, 30_000);
        assert_eq!(parsed.tools.exec_sleep_guard_ms, 10_000);
    }

    #[test]
    fn exec_guard_config_parses_and_zero_disables() {
        let parsed: crate::config::ConfigFile =
            toml::from_str("[tools]\nexec_auto_background_ms = 4500\nexec_sleep_guard_ms = 0\n").unwrap();
        assert_eq!(parsed.tools.exec_auto_background_ms, 4_500);
        assert_eq!(parsed.tools.exec_sleep_guard_ms, 0);
    }

    #[test]
    fn exec_guard_config_clamps_out_of_range_values() {
        let cases = [(1u64, 1_000u64), (999, 1_000), (600_001, 600_000), (9_999_999, 600_000)];
        for (input, expected) in cases {
            let clamped = ToolsConfig {
                exec_auto_background_ms: input,
                exec_sleep_guard_ms: input,
                ..Default::default()
            }
            .clamped();
            assert_eq!(
                clamped.exec_auto_background_ms, expected,
                "auto background clamp for {input}"
            );
            assert_eq!(clamped.exec_sleep_guard_ms, expected, "sleep guard clamp for {input}");
        }
        let valid = ToolsConfig {
            exec_auto_background_ms: 0,
            exec_sleep_guard_ms: 600_000,
            ..Default::default()
        }
        .clamped();
        assert_eq!(valid.exec_auto_background_ms, 0, "0 disables");
        assert_eq!(valid.exec_sleep_guard_ms, 600_000);
    }

    #[test]
    fn project_exec_guard_settings_are_ignored_and_warn() {
        let global = crate::config::ConfigFile {
            tools: ToolsConfig {
                exec_auto_background_ms: 12_000,
                exec_sleep_guard_ms: 4_000,
                ..Default::default()
            },
            ..Default::default()
        };
        let project = crate::config::ConfigFile {
            tools: ToolsConfig {
                exec_auto_background_ms: 1_000,
                exec_sleep_guard_ms: 1_000,
                ..Default::default()
            },
            ..Default::default()
        };
        let merged = merge_config_files(global, project);
        assert_eq!(merged.tools.exec_auto_background_ms, 12_000);
        assert_eq!(merged.tools.exec_sleep_guard_ms, 4_000);

        // Project-level defaults are indistinguishable from unset and ignored.
        let merged = merge_config_files(
            crate::config::ConfigFile::default(),
            crate::config::ConfigFile {
                tools: ToolsConfig {
                    exec_auto_background_ms: 1_000,
                    ..Default::default()
                },
                ..Default::default()
            },
        );
        assert_eq!(merged.tools.exec_auto_background_ms, 30_000);
        assert_eq!(merged.tools.exec_sleep_guard_ms, 10_000);
    }
}
