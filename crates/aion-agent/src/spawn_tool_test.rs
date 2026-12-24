use super::*;

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    use crate::subagent::ListAgentsTool;
    use crate::subagent::test_support::{Fixture, fixture, test_config};

    fn default_limits() -> SubagentLimits {
        SubagentLimits {
            max_parallel: 5,
            max_turns: 200,
            max_output_tokens: 4096,
            max_total: 32,
        }
    }

    #[test]
    fn spawn_description_includes_delegation_judgement() {
        let description = build_description(&default_limits());
        assert!(description.contains("self-contained briefing"), "{description}");
        assert!(description.contains("file paths and line references"), "{description}");
        assert!(description.contains("do not delegate the thinking"), "{description}");
        assert!(description.contains("foreground"), "{description}");
        assert!(description.contains("run_in_background=true"), "{description}");
        assert!(description.contains("do not poll"), "{description}");
        assert!(description.contains("SendMessage"), "{description}");
        assert!(description.contains("ResumeAgent"), "{description}");
        assert!(description.contains("synthesize"), "{description}");
    }

    #[test]
    fn spawn_description_keeps_limits_and_exclusions() {
        let description = build_description(&default_limits());
        assert!(description.contains("Maximum 5 sub-agents per call"));
        assert!(description.contains("up to 200 model turns"));
        assert!(description.contains("4096 token output limit"));
        assert!(description.contains("Do NOT use for tasks that need shared state"));
    }

    #[test]
    fn spawn_description_mentions_unified_background_entry() {
        let description = build_description(&default_limits());
        assert!(description.contains("TaskOutput"), "{description}");
        assert!(description.contains("TaskStop"), "{description}");
        assert!(description.contains("permanent=true"), "{description}");
        // Legacy lifecycle tools stay documented.
        assert!(description.contains("ListAgents"), "{description}");
        assert!(description.contains("WaitAgent"), "{description}");
        assert!(description.contains("CloseAgent"), "{description}");
    }

    #[test]
    fn spawn_description_lists_builtin_types() {
        let description = build_description(&default_limits());
        assert!(description.contains("subagent_type"), "{description}");
        assert!(description.contains("alias: agent"), "{description}");
        for expected in ["\"explore\"", "\"verifier\"", "\"general\"", "Read/Grep/Glob"] {
            assert!(description.contains(expected), "missing {expected}: {description}");
        }
        assert!(
            description.contains("fails the whole call without starting any"),
            "{description}"
        );
    }

    #[test]
    fn spawn_parses_per_task_subagent_type_and_top_level_default() {
        let registry = AgentRegistry::builtin();
        let limits = default_limits();
        let input = json!({
            "subagent_type": "explore",
            "tasks": [
                {"name": "a", "prompt": "p"},
                {"name": "b", "prompt": "p", "subagent_type": "general"},
                {"name": "c", "prompt": "p", "agent": "verifier", "max_turns": 20, "max_output_tokens": 512}
            ]
        });
        let configs = parse_tasks(&input, &limits, &registry).unwrap();
        assert_eq!(configs.len(), 3);

        assert_eq!(configs[0].agent_type.as_deref(), Some("explore"));
        assert_eq!(
            configs[0].max_turns, 50,
            "explore default max_turns applies when omitted"
        );
        assert_eq!(configs[0].max_tokens, limits.max_output_tokens);

        assert_eq!(
            configs[1].agent_type, None,
            "explicit general overrides the top-level explore default"
        );
        assert_eq!(configs[1].max_turns, limits.max_turns);

        assert_eq!(configs[2].agent_type.as_deref(), Some("verifier"));
        assert_eq!(configs[2].max_turns, 20);
        assert_eq!(configs[2].max_tokens, 512);
    }

    #[test]
    fn spawn_accepts_agent_alias() {
        let registry = AgentRegistry::builtin();
        let limits = default_limits();
        let input = json!({
            "agent": "  EXPLORE ",
            "tasks": [
                {"name": "a", "prompt": "p"},
                {"name": "b", "prompt": "p", "agent": "general"},
                {"name": "c", "prompt": "p", "subagent_type": "Explore", "agent": "explore"}
            ]
        });
        let configs = parse_tasks(&input, &limits, &registry).unwrap();
        assert_eq!(configs[0].agent_type.as_deref(), Some("explore"));
        assert_eq!(configs[1].agent_type, None);
        assert_eq!(configs[2].agent_type.as_deref(), Some("explore"));

        let empty = json!({
            "subagent_type": "   ",
            "tasks": [{"name": "a", "prompt": "p", "agent": ""}]
        });
        let configs = parse_tasks(&empty, &limits, &registry).unwrap();
        assert_eq!(configs[0].agent_type, None, "empty strings count as unspecified");
        assert_eq!(configs[0].max_turns, limits.max_turns);
    }

    #[test]
    fn spawn_rejects_conflicting_type_and_agent() {
        let registry = AgentRegistry::builtin();
        let limits = default_limits();

        let top_conflict = json!({
            "subagent_type": "explore",
            "agent": "verifier",
            "tasks": [{"name": "a", "prompt": "p"}]
        });
        let error = parse_tasks(&top_conflict, &limits, &registry).unwrap_err();
        assert_eq!(error, "'subagent_type' and 'agent' disagree");

        let task_conflict = json!({
            "tasks": [{"name": "a", "prompt": "p", "subagent_type": "explore", "agent": "general"}]
        });
        assert_eq!(
            parse_tasks(&task_conflict, &limits, &registry).unwrap_err(),
            "'subagent_type' and 'agent' disagree"
        );

        let bad_type = json!({
            "tasks": [{"name": "a", "prompt": "p", "subagent_type": 5}]
        });
        assert!(
            parse_tasks(&bad_type, &limits, &registry)
                .unwrap_err()
                .contains("'subagent_type' must be a string")
        );
    }

    #[tokio::test]
    async fn spawn_rejects_unknown_type_without_starting_any_task() {
        let registry = AgentRegistry::builtin();
        let limits = default_limits();
        let bad = json!({
            "tasks": [
                {"name": "ok", "prompt": "p", "subagent_type": "explore"},
                {"name": "bad", "prompt": "p", "subagent_type": "researcher"}
            ]
        });
        let error = parse_tasks(&bad, &limits, &registry).unwrap_err();
        assert_eq!(
            error,
            "Unknown subagent_type 'researcher'. Available types: explore, verifier, general, fork"
        );

        let fx = fixture(vec![], test_config());
        let tool = SpawnTool::new(Arc::clone(&fx.spawner)).with_manager(Arc::clone(&fx.manager));

        let foreground = tool
            .execute(json!({"tasks": [{"name": "bad", "prompt": "p", "subagent_type": "researcher"}]}))
            .await;
        assert!(foreground.is_error);
        assert!(
            foreground.content.starts_with("Unknown subagent_type 'researcher'."),
            "{}",
            foreground.content
        );
        assert_eq!(fx.provider.request_count(), 0, "no child engine may run");
        assert!(fx.manager.list(true).is_empty(), "no foreground entry created");

        let background = tool
            .execute(json!({
                "run_in_background": true,
                "tasks": [{"name": "bad", "prompt": "p", "agent": "researcher"}]
            }))
            .await;
        assert!(background.is_error);
        assert!(
            background.content.contains("Unknown subagent_type 'researcher'"),
            "{}",
            background.content
        );
        assert_eq!(fx.provider.request_count(), 0);
        assert!(fx.manager.list(true).is_empty(), "no background entry started");
    }

    #[tokio::test]
    async fn spawn_parallel_mixes_explore_and_general() {
        let fx = fixture(vec![], test_config());
        let tool = SpawnTool::new(Arc::clone(&fx.spawner));
        let result = tool
            .execute(json!({
                "tasks": [
                    {"name": "explorer", "prompt": "find things", "subagent_type": "explore"},
                    {"name": "worker", "prompt": "do things"}
                ]
            }))
            .await;
        assert!(!result.is_error, "{}", result.content);
        assert!(
            result.content.contains("## explorer [explore] [OK]"),
            "{}",
            result.content
        );
        assert!(result.content.contains("## worker [OK]"), "{}", result.content);
        assert!(
            !result.content.contains("## worker [general]"),
            "untyped tasks keep the legacy result header: {}",
            result.content
        );
        assert_eq!(fx.provider.request_count(), 2);
    }

    #[tokio::test]
    async fn spawn_background_starts_typed_subagents() {
        let fx = fixture(vec![], test_config());
        let tool = SpawnTool::new(Arc::clone(&fx.spawner)).with_manager(Arc::clone(&fx.manager));
        let result = tool
            .execute(json!({
                "run_in_background": true,
                "tasks": [
                    {"name": "explorer", "prompt": "find things", "subagent_type": "explore"},
                    {"name": "checker", "prompt": "check things", "subagent_type": "verifier"},
                    {"name": "worker", "prompt": "do things"}
                ]
            }))
            .await;
        assert!(!result.is_error, "{}", result.content);
        let lines: Vec<&str> = result.content.lines().collect();
        assert_eq!(lines.len(), 3, "{}", result.content);
        assert!(
            lines[0].starts_with("Started subagent sa_") && lines[0].ends_with("(explorer) [explore]"),
            "{}",
            lines[0]
        );
        assert!(lines[1].ends_with("(checker) [verifier]"), "{}", lines[1]);
        assert!(
            lines[2].ends_with("(worker)") && !lines[2].contains('['),
            "untyped background start keeps the legacy line: {}",
            lines[2]
        );

        let list = ListAgentsTool::new(Arc::clone(&fx.manager));
        let listed = list.execute(json!({})).await;
        assert!(!listed.is_error, "{}", listed.content);
        assert!(listed.content.contains(" | explore | "), "{}", listed.content);
        assert!(listed.content.contains(" | verifier | "), "{}", listed.content);
        assert!(listed.content.contains(" | general | "), "{}", listed.content);

        fx.manager.close_all_and_wait().await;
    }

    #[test]
    fn task_max_turns_overrides_type_default_within_limits() {
        let registry = AgentRegistry::builtin();
        let limits = default_limits();

        let omitted = json!({"tasks": [{"name": "a", "prompt": "p", "subagent_type": "explore"}]});
        let configs = parse_tasks(&omitted, &limits, &registry).unwrap();
        assert_eq!(configs[0].max_turns, 50);

        let explicit = json!({"tasks": [
            {"name": "a", "prompt": "p", "subagent_type": "explore", "max_turns": 120}
        ]});
        let configs = parse_tasks(&explicit, &limits, &registry).unwrap();
        assert_eq!(configs[0].max_turns, 120, "explicit per-task max_turns wins");

        let too_large = json!({"tasks": [
            {"name": "a", "prompt": "p", "subagent_type": "explore", "max_turns": 201}
        ]});
        let error = parse_tasks(&too_large, &limits, &registry).unwrap_err();
        assert!(error.contains("between 1 and 200"), "{error}");

        let explicit_tokens = json!({"tasks": [
            {"name": "a", "prompt": "p", "subagent_type": "explore", "max_output_tokens": 512}
        ]});
        let configs = parse_tasks(&explicit_tokens, &limits, &registry).unwrap();
        assert_eq!(configs[0].max_tokens, 512);
    }

    fn fork_snapshot() -> crate::subagent::fork::ForkSnapshot {
        use aion_config::compat::ProviderCompat;
        use aion_tools::registry::ToolRegistry;
        use aion_types::message::{ContentBlock, Message, Role};
        crate::subagent::fork::ForkSnapshot {
            system_prompt: "PARENT SYSTEM PROMPT".to_string(),
            messages: vec![Message::new(
                Role::User,
                vec![ContentBlock::Text {
                    text: "inherited history".to_string(),
                }],
            )],
            model: "parent-model".to_string(),
            tool_policy: crate::tool_policy::ToolPolicy::Unrestricted,
            tools: ToolRegistry::new(),
            max_tokens: Some(1024),
            thinking: None,
            compat: ProviderCompat::anthropic_defaults(),
            parent_context_usage: 10,
        }
    }

    fn fork_tool(
        fx: &Fixture,
        snapshot: Option<crate::subagent::fork::ForkSnapshot>,
    ) -> (
        SpawnTool,
        std::sync::Arc<std::sync::RwLock<Option<crate::subagent::fork::ForkSnapshot>>>,
    ) {
        let slot = std::sync::Arc::new(std::sync::RwLock::new(snapshot));
        let tool = SpawnTool::new(Arc::clone(&fx.spawner))
            .with_manager(Arc::clone(&fx.manager))
            .with_fork_slot(std::sync::Arc::clone(&slot));
        (tool, slot)
    }

    fn close_all(fx: &Fixture) -> impl std::future::Future<Output = ()> + '_ {
        fx.manager.close_all_and_wait()
    }

    #[tokio::test]
    async fn spawn_fork_defaults_to_background() {
        let fx = fixture(vec![], test_config());
        let (tool, _slot) = fork_tool(&fx, Some(fork_snapshot()));
        let result = tool
            .execute(json!({"tasks": [{"name": "forker", "prompt": "do fork work", "subagent_type": "fork"}]}))
            .await;
        assert!(!result.is_error, "{}", result.content);
        assert!(
            result.content.starts_with("Started subagent sa_") && result.content.ends_with("(forker) [fork]"),
            "{}",
            result.content
        );
        let entries = fx.manager.list(false);
        assert_eq!(entries.len(), 1, "fork runs as a background sub-agent");
        assert_eq!(entries[0].agent_type.as_deref(), Some("fork"));
        close_all(&fx).await;
    }

    #[tokio::test]
    async fn spawn_fork_explicit_foreground_errors() {
        let fx = fixture(vec![], test_config());
        let (tool, _slot) = fork_tool(&fx, Some(fork_snapshot()));
        let result = tool
            .execute(json!({
                "run_in_background": false,
                "tasks": [{"name": "forker", "prompt": "do fork work", "subagent_type": "fork"}]
            }))
            .await;
        assert!(result.is_error);
        assert_eq!(
            result.content,
            "fork sub-agents must run in the background (run_in_background=true)"
        );
        assert!(fx.manager.list(true).is_empty());
        assert_eq!(fx.provider.request_count(), 0);
    }

    #[tokio::test]
    async fn spawn_mixed_fork_and_general_runs_all_background() {
        let fx = fixture(vec![], test_config());
        let (tool, _slot) = fork_tool(&fx, Some(fork_snapshot()));
        let result = tool
            .execute(json!({
                "tasks": [
                    {"name": "forker", "prompt": "p", "subagent_type": "fork"},
                    {"name": "worker", "prompt": "p"}
                ]
            }))
            .await;
        assert!(!result.is_error, "{}", result.content);
        let lines: Vec<&str> = result.content.lines().collect();
        assert_eq!(lines.len(), 2, "{}", result.content);
        assert!(lines[0].starts_with("Started subagent sa_") && lines[0].ends_with("(forker) [fork]"));
        assert!(lines[1].starts_with("Started subagent sa_") && lines[1].ends_with("(worker)"));

        let entries = fx.manager.list(false);
        assert_eq!(entries.len(), 2, "the whole batch runs in the background");
        let mut types: Vec<Option<&str>> = entries.iter().map(|entry| entry.agent_type.as_deref()).collect();
        types.sort();
        assert_eq!(types, vec![None, Some("fork")]);
        close_all(&fx).await;
    }

    #[tokio::test]
    async fn spawn_fork_without_snapshot_errors() {
        let fx = fixture(vec![], test_config());
        let (no_snapshot, _slot) = fork_tool(&fx, None);
        let result = no_snapshot
            .execute(json!({"tasks": [{"name": "forker", "prompt": "p", "subagent_type": "fork"}]}))
            .await;
        assert!(result.is_error);
        assert_eq!(result.content, "fork is only available from a live parent context");
        assert!(fx.manager.list(true).is_empty());

        let slot = std::sync::Arc::new(std::sync::RwLock::new(Some(fork_snapshot())));
        let no_manager = SpawnTool::new(Arc::clone(&fx.spawner)).with_fork_slot(slot);
        let result = no_manager
            .execute(json!({"tasks": [{"name": "forker", "prompt": "p", "subagent_type": "fork"}]}))
            .await;
        assert!(result.is_error);
        assert_eq!(result.content, "Fork sub-agents require background support");
        assert_eq!(fx.provider.request_count(), 0);
    }

    #[tokio::test]
    async fn spawn_fork_dropped_slot_errors_like_missing_snapshot() {
        let fx = fixture(vec![], test_config());
        let slot = std::sync::Arc::new(std::sync::RwLock::new(Some(fork_snapshot())));
        let tool = SpawnTool::new(Arc::clone(&fx.spawner))
            .with_manager(Arc::clone(&fx.manager))
            .with_fork_slot(std::sync::Arc::clone(&slot));
        drop(slot);

        let result = tool
            .execute(json!({"tasks": [{"name": "forker", "prompt": "p", "subagent_type": "fork"}]}))
            .await;
        assert!(result.is_error);
        assert_eq!(result.content, "fork is only available from a live parent context");
        assert!(fx.manager.list(true).is_empty());
        assert_eq!(fx.provider.request_count(), 0);
    }

    #[tokio::test]
    async fn spawn_fork_result_includes_type() {
        let fx = fixture(vec![], test_config());
        let (tool, _slot) = fork_tool(&fx, Some(fork_snapshot()));
        // Top-level type default and the `agent` alias both select fork.
        let result = tool
            .execute(json!({
                "subagent_type": " FOrk ",
                "tasks": [
                    {"name": "alpha", "prompt": "p"},
                    {"name": "beta", "prompt": "p", "agent": "fork"}
                ]
            }))
            .await;
        assert!(!result.is_error, "{}", result.content);
        let lines: Vec<&str> = result.content.lines().collect();
        assert_eq!(lines.len(), 2);
        assert!(lines[0].ends_with("(alpha) [fork]"), "{}", lines[0]);
        assert!(lines[1].ends_with("(beta) [fork]"), "{}", lines[1]);
        close_all(&fx).await;
    }

    #[test]
    fn spawn_description_mentions_fork_and_no_nesting() {
        let description = build_description(&default_limits());
        assert!(description.contains("\"fork\""), "{description}");
        assert!(
            description.contains("inherits the parent conversation context"),
            "{description}"
        );
        assert!(
            description.contains("cannot spawn or manage other sub-agents or background tasks"),
            "{description}"
        );
        assert!(description.contains("always runs in the background"), "{description}");
        let schema = SpawnTool::new(Arc::new(AgentSpawner::new(
            dummy_provider_for_schema(),
            aion_config::config::Config::resolve(&aion_config::config::CliArgs {
                provider: Some("anthropic".to_string()),
                api_key: Some("sk-test".to_string()),
                base_url: None,
                model: Some("test-model".to_string()),
                max_tokens: Some(1024),
                thinking: None,
                thinking_budget: None,
                max_turns: Some(10),
                max_tool_call_malformed_turns: None,
                max_tool_call_failure_turns: None,
                system_prompt: None,
                profile: None,
                auto_approve: true,
                project_dir: None,
            })
            .expect("config"),
            std::env::temp_dir(),
            crate::tool_policy::ToolPolicy::Unrestricted,
        )))
        .input_schema();
        let description = schema["properties"]["tasks"]["items"]["properties"]["subagent_type"]["description"]
            .as_str()
            .unwrap_or_default();
        assert!(description.contains("'fork'"), "{description}");
    }

    fn dummy_provider_for_schema() -> Arc<dyn aion_providers::provider::LlmProvider> {
        use aion_providers::error::ProviderError;
        use aion_types::llm::{LlmEvent, LlmRequest};

        struct EmptyProvider;
        #[async_trait::async_trait]
        impl aion_providers::provider::LlmProvider for EmptyProvider {
            async fn stream(&self, _: &LlmRequest) -> Result<tokio::sync::mpsc::Receiver<LlmEvent>, ProviderError> {
                let (_tx, rx) = tokio::sync::mpsc::channel(1);
                Ok(rx)
            }
        }
        Arc::new(EmptyProvider)
    }
}
