use super::*;

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::fs;
    use std::sync::{Arc, Mutex};

    use aion_config::config::{CliArgs, McpServerConfig, TransportType};
    use aion_mcp::manager::McpManager;
    use aion_mcp::protocol::{JsonRpcRequest, JsonRpcResponse};
    use aion_mcp::transport::{McpError, McpTransport};
    use aion_protocol::events::ToolCategory;
    use aion_providers::error::ProviderError;
    use aion_providers::provider::LlmProvider;
    use aion_skills::bundled::{BundledSkillDefinition, register_bundled_skill};
    use aion_skills::types::SkillSource;
    use aion_tools::Tool;
    use aion_types::llm::{LlmEvent, LlmRequest};
    use aion_types::tool::ToolResult;
    use async_trait::async_trait;
    use serde_json::{Value, json};

    use crate::output::OutputSink;
    use crate::output::null_sink::NullSink;
    use crate::subagent::SubagentNotifier;
    use crate::subagent::approval::SubagentApprovalHandle;
    use crate::tool_policy::ToolPolicy;

    fn test_notifier() -> Arc<SubagentNotifier> {
        Arc::new(SubagentNotifier::from_settings(
            &aion_config::subagent::SubagentConfig::default(),
        ))
    }

    use super::*;

    pub(super) const TEST_BUNDLED_SKILL: &str = "p5-513-bundled-probe";
    const TEST_BUNDLED_DESCRIPTION: &str = "bundled probe description";

    pub(super) fn register_test_bundled_skill() {
        static ONCE: std::sync::Once = std::sync::Once::new();
        ONCE.call_once(|| {
            register_bundled_skill(BundledSkillDefinition {
                name: TEST_BUNDLED_SKILL,
                description: TEST_BUNDLED_DESCRIPTION,
                when_to_use: None,
                argument_hint: None,
                allowed_tools: &[],
                model: None,
                disable_model_invocation: false,
                user_invocable: true,
                context: None,
                agent: None,
                files: &[],
                content: "bundled probe body\n",
            });
        });
    }

    struct DummyProvider;

    #[async_trait]
    impl LlmProvider for DummyProvider {
        async fn stream(&self, _: &LlmRequest) -> Result<tokio::sync::mpsc::Receiver<LlmEvent>, ProviderError> {
            let (_tx, rx) = tokio::sync::mpsc::channel(1);
            Ok(rx)
        }
    }

    pub(super) fn dummy_provider() -> Arc<dyn LlmProvider> {
        Arc::new(DummyProvider)
    }

    struct DeferredTestTool(&'static str);

    #[async_trait]
    impl Tool for DeferredTestTool {
        fn name(&self) -> &str {
            self.0
        }

        fn description(&self) -> &str {
            "deferred test tool"
        }

        fn input_schema(&self) -> Value {
            json!({"type": "object"})
        }

        fn is_concurrency_safe(&self, _input: &Value) -> bool {
            true
        }

        async fn execute(&self, _input: Value) -> ToolResult {
            ToolResult {
                content: "unused".to_string(),
                is_error: false,
            }
        }

        fn category(&self) -> ToolCategory {
            ToolCategory::Info
        }

        fn is_deferred(&self) -> bool {
            true
        }
    }

    pub(super) fn test_config() -> Config {
        Config::resolve(&CliArgs {
            provider: Some("anthropic".to_string()),
            api_key: Some("sk-test".to_string()),
            base_url: None,
            model: Some("claude-sonnet-4-20250514".to_string()),
            max_tokens: Some(4096),
            thinking: None,
            thinking_budget: None,
            max_turns: None,
            max_tool_call_malformed_turns: None,
            max_tool_call_failure_turns: None,
            system_prompt: None,
            profile: None,
            auto_approve: false,
            project_dir: None,
        })
        .unwrap()
    }

    pub(super) fn write_skill(project_root: &std::path::Path, name: &str) {
        let skill_dir = project_root.join(".aionrs").join("skills").join(name);
        fs::create_dir_all(&skill_dir).unwrap();
        fs::write(skill_dir.join("SKILL.md"), "---\ndescription: test skill\n---\n").unwrap();
    }

    fn write_skill_with_content(project_root: &std::path::Path, name: &str, description: &str, body: &str) {
        let skill_dir = project_root.join(".aionrs").join("skills").join(name);
        fs::create_dir_all(&skill_dir).unwrap();
        fs::write(
            skill_dir.join("SKILL.md"),
            format!("---\ndescription: {description}\n---\n\n{body}\n"),
        )
        .unwrap();
    }

    fn write_legacy_command(workspace: &std::path::Path, name: &str) {
        let command_dir = workspace.join(".aionrs").join("commands").join(name);
        fs::create_dir_all(&command_dir).unwrap();
        fs::write(
            command_dir.join("SKILL.md"),
            "---\ndescription: legacy test command\n---\n",
        )
        .unwrap();
    }

    struct MockMcpTransport {
        responses: Mutex<Vec<(&'static str, Value)>>,
    }

    impl MockMcpTransport {
        fn new(responses: Vec<(&'static str, Value)>) -> Self {
            Self {
                responses: Mutex::new(responses),
            }
        }
    }

    #[async_trait]
    impl McpTransport for MockMcpTransport {
        async fn request(&self, req: &JsonRpcRequest) -> Result<JsonRpcResponse, McpError> {
            let (expected_method, result) = {
                let mut responses = self.responses.lock().unwrap();
                if responses.is_empty() {
                    return Err(McpError::Transport("unexpected extra MCP request".to_string()));
                }
                responses.remove(0)
            };
            if req.method != expected_method {
                return Err(McpError::Transport(format!(
                    "unexpected MCP request method {} (expected {expected_method})",
                    req.method
                )));
            }
            Ok(JsonRpcResponse {
                jsonrpc: "2.0".to_string(),
                id: req.id,
                result: Some(result),
                error: None,
            })
        }

        async fn notify(&self, _req: &JsonRpcRequest) -> Result<(), McpError> {
            Ok(())
        }

        async fn close(&self) -> Result<(), McpError> {
            Ok(())
        }
    }

    fn mock_mcp_manager_with_skill(skill_name: &str) -> McpManager {
        let uri = format!("skill://{skill_name}");
        let list_response = json!({"resources": [{"uri": uri}]});
        let read_response = json!({
            "contents": [{
                "uri": uri,
                "mimeType": "text/plain",
                "text": format!("---\ndescription: mcp probe skill\n---\n# {skill_name}\n"),
            }]
        });
        McpManager::new_for_test(vec![(
            "mcp-probe",
            true,
            Box::new(MockMcpTransport::new(vec![
                ("resources/list", list_response),
                ("resources/read", read_response),
            ])),
        )])
    }

    #[tokio::test]
    async fn isolated_skill_dirs_excludes_workspace_skills() {
        let workspace = tempfile::TempDir::new().unwrap();
        let isolated_root = tempfile::TempDir::new().unwrap();
        write_skill(workspace.path(), "workspace-only");
        write_skill(isolated_root.path(), "isolated-only");

        let output: Arc<dyn OutputSink> = Arc::new(NullSink);
        let bootstrap = AgentBootstrap::new(test_config(), workspace.path().to_string_lossy(), output)
            .isolated_skill_dirs(vec![isolated_root.path().to_path_buf()]);

        let names = bootstrap
            .load_skills(workspace.path(), None)
            .await
            .into_iter()
            .map(|skill| skill.name)
            .collect::<Vec<_>>();

        assert!(names.iter().any(|name| name == "isolated-only"));
        assert!(!names.iter().any(|name| name == "workspace-only"));
    }

    #[tokio::test]
    async fn isolated_skill_dirs_excludes_project_legacy_and_mcp_skills() {
        register_test_bundled_skill();
        let workspace = tempfile::TempDir::new().unwrap();
        let isolated_root = tempfile::TempDir::new().unwrap();
        fs::create_dir_all(workspace.path().join(".git")).unwrap();
        write_skill(workspace.path(), "p5-513-workspace-skill");
        write_legacy_command(workspace.path(), "p5-513-legacy-command");
        write_skill(isolated_root.path(), "p5-513-isolated-skill");
        let mcp = mock_mcp_manager_with_skill("p5-513-mcp-skill");

        // Control: default discovery sees the workspace, legacy command and MCP skill.
        let control = AgentBootstrap::new(test_config(), workspace.path().to_string_lossy(), Arc::new(NullSink));
        let control_names: Vec<String> = control
            .load_skills(workspace.path(), Some(&mcp))
            .await
            .into_iter()
            .map(|skill| skill.name)
            .collect();
        for expected in [
            "p5-513-workspace-skill",
            "p5-513-legacy-command",
            "mcp-probe:p5-513-mcp-skill",
        ] {
            assert!(
                control_names.iter().any(|name| name == expected),
                "non-isolated discovery must include {expected}: {control_names:?}"
            );
        }

        // Isolated: only the explicit root and bundled skills remain. Use a
        // fresh MCP manager so a regression that still loads MCP skills in
        // isolated mode receives fresh responses and fails the assertion
        // instead of seeing an already-drained mock.
        let isolated_mcp = mock_mcp_manager_with_skill("p5-513-mcp-skill");
        let isolated = AgentBootstrap::new(test_config(), workspace.path().to_string_lossy(), Arc::new(NullSink))
            .isolated_skill_dirs(vec![isolated_root.path().to_path_buf()]);
        let isolated_names: Vec<String> = isolated
            .load_skills(workspace.path(), Some(&isolated_mcp))
            .await
            .into_iter()
            .map(|skill| skill.name)
            .collect();
        assert!(
            isolated_names.iter().any(|name| name == "p5-513-isolated-skill"),
            "explicit isolated skill must load: {isolated_names:?}"
        );
        assert!(
            isolated_names.iter().any(|name| name == TEST_BUNDLED_SKILL),
            "bundled skill must remain available in isolated mode: {isolated_names:?}"
        );
        for excluded in [
            "p5-513-workspace-skill",
            "p5-513-legacy-command",
            "mcp-probe:p5-513-mcp-skill",
        ] {
            assert!(
                !isolated_names.iter().any(|name| name == excluded),
                "isolated mode must exclude {excluded}: {isolated_names:?}"
            );
        }
    }

    #[tokio::test]
    async fn isolated_skill_dirs_keeps_bundled_priority_on_name_collision() {
        register_test_bundled_skill();
        let workspace = tempfile::TempDir::new().unwrap();
        let isolated_root = tempfile::TempDir::new().unwrap();
        write_skill_with_content(
            isolated_root.path(),
            TEST_BUNDLED_SKILL,
            "isolated shadow attempt",
            "isolated shadow body",
        );
        write_skill(isolated_root.path(), "p5-513-unique-skill");

        let bootstrap = AgentBootstrap::new(test_config(), workspace.path().to_string_lossy(), Arc::new(NullSink))
            .isolated_skill_dirs(vec![isolated_root.path().to_path_buf()]);
        let skills = bootstrap.load_skills(workspace.path(), None).await;
        let collisions: Vec<_> = skills.iter().filter(|skill| skill.name == TEST_BUNDLED_SKILL).collect();
        assert_eq!(collisions.len(), 1, "bundled collision must be deduplicated");
        assert_eq!(collisions[0].source, SkillSource::Bundled);
        assert_eq!(collisions[0].description, TEST_BUNDLED_DESCRIPTION);
        assert!(
            !collisions[0].content.contains("isolated shadow body"),
            "bundled skill must win over an isolated skill with the same name"
        );
        assert!(skills.iter().any(|skill| skill.name == "p5-513-unique-skill"));
    }

    #[tokio::test]
    async fn isolated_skill_dirs_without_aionrs_skills_layout_yields_only_bundled() {
        register_test_bundled_skill();
        let workspace = tempfile::TempDir::new().unwrap();
        let isolated_root = tempfile::TempDir::new().unwrap();
        // View-style layout ({root}/skills/{name}/SKILL.md) is not a project root
        // for isolated_skill_dirs, which expects {root}/.aionrs/skills.
        let view_skill_dir = isolated_root.path().join("skills").join("p5-513-view-skill");
        fs::create_dir_all(&view_skill_dir).unwrap();
        fs::write(view_skill_dir.join("SKILL.md"), "---\ndescription: view skill\n---\n").unwrap();

        let bootstrap = AgentBootstrap::new(test_config(), workspace.path().to_string_lossy(), Arc::new(NullSink))
            .isolated_skill_dirs(vec![
                isolated_root.path().to_path_buf(),
                isolated_root.path().join("missing-root"),
            ]);
        let skills = bootstrap.load_skills(workspace.path(), None).await;
        let names: Vec<_> = skills.iter().map(|skill| skill.name.as_str()).collect();
        assert!(
            names.contains(&TEST_BUNDLED_SKILL),
            "bundled skill must still be discovered: {names:?}"
        );
        assert!(
            !names.contains(&"p5-513-view-skill"),
            "a plain skills/ root is not interpreted as .aionrs/skills: {names:?}"
        );
        assert!(
            skills.iter().all(|skill| skill.source == SkillSource::Bundled),
            "missing .aionrs/skills must contribute no isolated skills: {names:?}"
        );
    }

    #[tokio::test]
    async fn isolated_skill_dirs_load_multiple_roots_and_first_root_wins_name_collision() {
        register_test_bundled_skill();
        let workspace = tempfile::TempDir::new().unwrap();
        let root_a = tempfile::TempDir::new().unwrap();
        let root_b = tempfile::TempDir::new().unwrap();
        write_skill(root_a.path(), "p5-513-root-a");
        write_skill(root_b.path(), "p5-513-root-b");
        write_skill_with_content(root_a.path(), "p5-513-shared", "from root a", "body root a");
        write_skill_with_content(root_b.path(), "p5-513-shared", "from root b", "body root b");

        let bootstrap = AgentBootstrap::new(test_config(), workspace.path().to_string_lossy(), Arc::new(NullSink))
            .isolated_skill_dirs(vec![root_a.path().to_path_buf(), root_b.path().to_path_buf()]);
        let skills = bootstrap.load_skills(workspace.path(), None).await;
        let names: Vec<_> = skills.iter().map(|skill| skill.name.as_str()).collect();
        assert!(names.contains(&"p5-513-root-a"), "{names:?}");
        assert!(names.contains(&"p5-513-root-b"), "{names:?}");
        let shared: Vec<_> = skills.iter().filter(|skill| skill.name == "p5-513-shared").collect();
        assert_eq!(shared.len(), 1, "same-named isolated skills must be deduplicated");
        assert_eq!(shared[0].description, "from root a");
        assert_eq!(shared[0].source, SkillSource::Project);
    }

    #[tokio::test]
    async fn isolated_skill_dirs_with_deny_policy_still_skips_skill_tool() {
        register_test_bundled_skill();
        let workspace = tempfile::TempDir::new().unwrap();
        let isolated_root = tempfile::TempDir::new().unwrap();
        write_skill(isolated_root.path(), "p5-513-deny-probe");

        let bootstrap = AgentBootstrap::new(test_config(), workspace.path().to_string_lossy(), Arc::new(NullSink))
            .provider(dummy_provider())
            .isolated_skill_dirs(vec![isolated_root.path().to_path_buf()])
            .tool_policy(ToolPolicy::deny(["Skill"]));
        let loaded = bootstrap.load_skills(workspace.path(), None).await;
        assert!(
            loaded.iter().any(|skill| skill.name == "p5-513-deny-probe"),
            "isolated skills should still load before registration filtering"
        );
        let built = bootstrap.build().await.expect("deny build should succeed");
        let names = built.engine.tool_names();
        assert!(
            !names.iter().any(|name| name == "Skill"),
            "Deny([\"Skill\"]) must skip Skill registration even with isolated skills: {names:?}"
        );
        assert!(names.iter().any(|name| name == "Spawn"), "{names:?}");
        assert!(names.iter().any(|name| name == "Read"), "{names:?}");

        // Control: the same isolated fixture without Deny registers Skill.
        let control = AgentBootstrap::new(test_config(), workspace.path().to_string_lossy(), Arc::new(NullSink))
            .provider(dummy_provider())
            .isolated_skill_dirs(vec![isolated_root.path().to_path_buf()])
            .build()
            .await
            .expect("control build should succeed");
        assert!(
            control.engine.tool_names().iter().any(|name| name == "Skill"),
            "control build must register Skill: {:?}",
            control.engine.tool_names()
        );
    }

    #[tokio::test]
    async fn default_and_extra_skill_dirs_keep_non_isolated_discovery() {
        register_test_bundled_skill();
        let workspace = tempfile::TempDir::new().unwrap();
        let extra_root = tempfile::TempDir::new().unwrap();
        fs::create_dir_all(workspace.path().join(".git")).unwrap();
        write_skill(workspace.path(), "p5-513-default-workspace");
        write_skill(extra_root.path(), "p5-513-default-extra");

        let with_extra = AgentBootstrap::new(test_config(), workspace.path().to_string_lossy(), Arc::new(NullSink))
            .extra_skill_dirs(vec![extra_root.path().to_path_buf()]);
        let names: Vec<_> = with_extra
            .load_skills(workspace.path(), None)
            .await
            .into_iter()
            .map(|skill| skill.name)
            .collect();
        assert!(names.iter().any(|name| name == "p5-513-default-workspace"), "{names:?}");
        assert!(names.iter().any(|name| name == "p5-513-default-extra"), "{names:?}");

        // Default constructor (isolate_skill_dirs = false) still discovers project skills.
        let default_bootstrap =
            AgentBootstrap::new(test_config(), workspace.path().to_string_lossy(), Arc::new(NullSink));
        let default_names: Vec<_> = default_bootstrap
            .load_skills(workspace.path(), None)
            .await
            .into_iter()
            .map(|skill| skill.name)
            .collect();
        assert!(
            default_names.iter().any(|name| name == "p5-513-default-workspace"),
            "{default_names:?}"
        );
        assert!(
            default_names.iter().any(|name| name == TEST_BUNDLED_SKILL),
            "{default_names:?}"
        );
    }

    #[tokio::test]
    async fn isolated_and_extra_skill_dirs_share_roots_and_last_call_wins_while_isolation_persists() {
        register_test_bundled_skill();
        let workspace = tempfile::TempDir::new().unwrap();
        fs::create_dir_all(workspace.path().join(".git")).unwrap();
        let root_a = tempfile::TempDir::new().unwrap();
        let root_b = tempfile::TempDir::new().unwrap();
        let root_c = tempfile::TempDir::new().unwrap();
        write_skill(workspace.path(), "p5-547-workspace");
        write_skill(root_a.path(), "p5-547-root-a");
        write_skill(root_b.path(), "p5-547-root-b");
        write_skill(root_c.path(), "p5-547-root-c");

        // isolated_skill_dirs then extra_skill_dirs: roots become b, isolation stays on.
        let extra_after_isolated =
            AgentBootstrap::new(test_config(), workspace.path().to_string_lossy(), Arc::new(NullSink))
                .isolated_skill_dirs(vec![root_a.path().to_path_buf()])
                .extra_skill_dirs(vec![root_b.path().to_path_buf()]);
        let names: Vec<String> = extra_after_isolated
            .load_skills(workspace.path(), None)
            .await
            .into_iter()
            .map(|skill| skill.name)
            .collect();
        assert!(names.iter().any(|name| name == "p5-547-root-b"), "{names:?}");
        assert!(names.iter().any(|name| name == TEST_BUNDLED_SKILL), "{names:?}");
        for excluded in ["p5-547-workspace", "p5-547-root-a"] {
            assert!(
                !names.iter().any(|name| name == excluded),
                "excluded {excluded}: {names:?}"
            );
        }

        // extra_skill_dirs then isolated_skill_dirs: roots become c, isolation turns on.
        let isolated_after_extra =
            AgentBootstrap::new(test_config(), workspace.path().to_string_lossy(), Arc::new(NullSink))
                .extra_skill_dirs(vec![root_b.path().to_path_buf()])
                .isolated_skill_dirs(vec![root_c.path().to_path_buf()]);
        let names: Vec<String> = isolated_after_extra
            .load_skills(workspace.path(), None)
            .await
            .into_iter()
            .map(|skill| skill.name)
            .collect();
        assert!(names.iter().any(|name| name == "p5-547-root-c"), "{names:?}");
        for excluded in ["p5-547-workspace", "p5-547-root-b"] {
            assert!(
                !names.iter().any(|name| name == excluded),
                "excluded {excluded}: {names:?}"
            );
        }
    }

    #[tokio::test]
    async fn isolated_skill_dirs_build_registers_skill_tool_that_resolves_isolated_body() {
        register_test_bundled_skill();
        let workspace = tempfile::TempDir::new().unwrap();
        let isolated_root = tempfile::TempDir::new().unwrap();
        write_skill_with_content(
            isolated_root.path(),
            "p5-547-isolated-body",
            "isolated body skill",
            "isolated body payload",
        );

        let mut built = AgentBootstrap::new(test_config(), workspace.path().to_string_lossy(), Arc::new(NullSink))
            .provider(dummy_provider())
            .isolated_skill_dirs(vec![isolated_root.path().to_path_buf()])
            .build()
            .await
            .expect("isolated build should succeed");
        let tool = built
            .engine
            .registry_mut()
            .get("Skill")
            .expect("Skill tool should be registered");
        let result = tool.execute(json!({"skill": "p5-547-isolated-body"})).await;
        assert!(
            !result.is_error,
            "Skill tool should resolve isolated skill: {}",
            result.content
        );
        assert!(
            result.content.contains("isolated body payload"),
            "Skill tool should return isolated skill body: {}",
            result.content
        );
    }

    #[test]
    fn mcp_servers_with_runtime_env_uses_server_env_as_override() {
        let mut config = test_config();
        config.mcp.servers.insert(
            "stdio".to_string(),
            McpServerConfig {
                transport: TransportType::Stdio,
                command: Some("server".to_string()),
                args: None,
                env: Some(HashMap::from([
                    ("OVERRIDE".to_string(), "server".to_string()),
                    ("SERVER_ONLY".to_string(), "1".to_string()),
                ])),
                url: None,
                headers: None,
                deferred: None,
                startup_timeout_ms: None,
            },
        );

        let output: Arc<dyn OutputSink> = Arc::new(NullSink);
        let bootstrap = AgentBootstrap::new(config, "/tmp", output).runtime_env(vec![
            ("OVERRIDE".to_string(), "runtime".to_string()),
            ("RUNTIME_ONLY".to_string(), "1".to_string()),
        ]);

        let servers = bootstrap.mcp_servers_with_runtime_env();
        let env = servers
            .get("stdio")
            .and_then(|server| server.env.as_ref())
            .expect("stdio server env should exist");

        assert_eq!(env.get("OVERRIDE").map(String::as_str), Some("server"));
        assert_eq!(env.get("SERVER_ONLY").map(String::as_str), Some("1"));
        assert_eq!(env.get("RUNTIME_ONLY").map(String::as_str), Some("1"));
    }

    #[tokio::test]
    async fn tool_search_snapshot_excludes_policy_denied_tools() {
        let output: Arc<dyn OutputSink> = Arc::new(NullSink);
        let bootstrap = AgentBootstrap::new(test_config(), "/tmp", output)
            .tool_policy(ToolPolicy::allow_only(["ToolSearch", "AllowedDeferred"]));
        let mut registry = ToolRegistry::new();
        registry.register(Box::new(DeferredTestTool("AllowedDeferred")));
        registry.register(Box::new(DeferredTestTool("DeniedDeferred")));

        bootstrap.register_tool_search(&mut registry);

        let tool_search = registry.get("ToolSearch").expect("ToolSearch should be registered");
        let allowed = tool_search.execute(json!({"query": "AllowedDeferred"})).await;
        let denied = tool_search.execute(json!({"query": "DeniedDeferred"})).await;

        assert!(allowed.content.contains("AllowedDeferred"));
        assert!(denied.content.starts_with("No deferred tools matching"));
        assert!(!denied.content.contains("\"name\": \"DeniedDeferred\""));
    }

    #[tokio::test]
    async fn deny_policy_skips_skill_tool_registration_and_keeps_other_agent_tools() {
        let output: Arc<dyn OutputSink> = Arc::new(NullSink);
        let bootstrap = AgentBootstrap::new(test_config(), "/tmp", output).tool_policy(ToolPolicy::deny(["Skill"]));
        let provider = dummy_provider();
        let mut registry = ToolRegistry::new();

        bootstrap.register_agent_tools(
            &mut registry,
            &provider,
            Path::new("/tmp"),
            Vec::new(),
            Arc::new(crate::subagent::SubagentNotifier::from_settings(
                &bootstrap.config().subagent,
            )),
            SubagentApprovalHandle::new(),
            Arc::new(crate::subagent::agents::AgentRegistry::builtin()),
            Arc::new(RwLock::new(None)),
        );

        let names = registry.tool_names();
        assert!(
            !names.iter().any(|name| name == "Skill"),
            "Skill must not be registered: {names:?}"
        );
        assert!(
            names.iter().any(|name| name == "Spawn"),
            "Spawn must stay registered: {names:?}"
        );
    }

    #[tokio::test]
    async fn unrestricted_policy_still_registers_skill_tool() {
        let output: Arc<dyn OutputSink> = Arc::new(NullSink);
        let bootstrap = AgentBootstrap::new(test_config(), "/tmp", output);
        let provider = dummy_provider();
        let mut registry = ToolRegistry::new();

        bootstrap.register_agent_tools(
            &mut registry,
            &provider,
            Path::new("/tmp"),
            Vec::new(),
            Arc::new(crate::subagent::SubagentNotifier::from_settings(
                &bootstrap.config().subagent,
            )),
            SubagentApprovalHandle::new(),
            Arc::new(crate::subagent::agents::AgentRegistry::builtin()),
            Arc::new(RwLock::new(None)),
        );

        let names = registry.tool_names();
        assert!(
            names.iter().any(|name| name == "Skill"),
            "Skill must be registered: {names:?}"
        );
    }

    #[tokio::test]
    async fn tool_search_snapshot_excludes_denied_tools_but_keeps_others() {
        let output: Arc<dyn OutputSink> = Arc::new(NullSink);
        let bootstrap = AgentBootstrap::new(test_config(), "/tmp", output).tool_policy(ToolPolicy::deny(["Skill"]));
        let mut registry = ToolRegistry::new();
        registry.register(Box::new(DeferredTestTool("Skill")));
        registry.register(Box::new(DeferredTestTool("AllowedDeferred")));

        bootstrap.register_tool_search(&mut registry);

        let tool_search = registry.get("ToolSearch").expect("ToolSearch should be registered");
        let allowed = tool_search.execute(json!({"query": "AllowedDeferred"})).await;
        let denied = tool_search.execute(json!({"query": "Skill"})).await;

        assert!(allowed.content.contains("AllowedDeferred"));
        assert!(
            denied.content.starts_with("No deferred tools matching"),
            "{}",
            denied.content
        );
        assert!(!denied.content.contains("\"name\": \"Skill\""));
    }

    #[tokio::test]
    async fn builtin_registry_registers_todo_write_and_policy_filters_it() {
        let bootstrap = AgentBootstrap::new(test_config(), "/tmp", Arc::new(NullSink));
        let (registry, _) = bootstrap.build_builtin_registry(Path::new("/tmp"), None, None, test_notifier());
        let names = registry.tool_names();
        assert!(
            names.iter().any(|name| name == "TodoWrite"),
            "TodoWrite must be a built-in tool: {names:?}"
        );
        assert!(
            names.iter().any(|name| name == "ApplyPatch"),
            "ApplyPatch must be a built-in tool: {names:?}"
        );

        let unrestricted = ToolPolicy::Unrestricted;
        let visible = registry.to_tool_defs_filtered(|tool| unrestricted.allows(tool.name()));
        assert!(
            visible.iter().any(|def| def.name == "TodoWrite"),
            "unrestricted policy must advertise TodoWrite"
        );

        let denied = ToolPolicy::deny(["TodoWrite"]);
        assert!(!denied.allows("TodoWrite"));
        let hidden = registry.to_tool_defs_filtered(|tool| denied.allows(tool.name()));
        assert!(
            !hidden.iter().any(|def| def.name == "TodoWrite"),
            "deny policy must hide TodoWrite"
        );
        assert!(
            hidden.iter().any(|def| def.name == "Read"),
            "deny policy must keep unrelated built-in tools"
        );
    }

    #[tokio::test]
    async fn memory_dir_override_is_resolved_and_created() {
        let ws = tempfile::tempdir().unwrap();
        let custom_root = tempfile::tempdir().unwrap();
        let custom = custom_root.path().join("custom-memory");
        assert!(!custom.exists());

        let bootstrap = AgentBootstrap::new(test_config(), ws.path().to_string_lossy(), Arc::new(NullSink))
            .memory_dir(Some(custom.clone()));
        let env = bootstrap.resolve_environment(ws.path().to_path_buf()).unwrap();
        assert_eq!(env.memory_dir.as_deref(), Some(custom.as_path()));
        assert!(custom.is_dir(), "bootstrap must create the memory directory");
    }

    #[tokio::test]
    async fn config_memory_dir_is_used_when_bootstrap_override_absent() {
        let ws = tempfile::tempdir().unwrap();
        let custom_root = tempfile::tempdir().unwrap();
        let from_config = custom_root.path().join("from-config");
        let mut config = test_config();
        config.memory_dir = Some(from_config.clone());
        let bootstrap = AgentBootstrap::new(config, ws.path().to_string_lossy(), Arc::new(NullSink));
        let env = bootstrap.resolve_environment(ws.path().to_path_buf()).unwrap();
        assert_eq!(env.memory_dir.as_deref(), Some(from_config.as_path()));
        assert!(from_config.is_dir());
    }

    #[tokio::test]
    async fn bootstrap_memory_dir_override_wins_over_config_memory_dir() {
        let ws = tempfile::tempdir().unwrap();
        let root = tempfile::tempdir().unwrap();
        let from_config = root.path().join("config-mem");
        let from_bootstrap = root.path().join("bootstrap-mem");
        let mut config = test_config();
        config.memory_dir = Some(from_config.clone());
        let bootstrap = AgentBootstrap::new(config, ws.path().to_string_lossy(), Arc::new(NullSink))
            .memory_dir(Some(from_bootstrap.clone()));
        let env = bootstrap.resolve_environment(ws.path().to_path_buf()).unwrap();
        assert_eq!(env.memory_dir.as_deref(), Some(from_bootstrap.as_path()));
        assert!(from_bootstrap.is_dir());
        assert!(!from_config.exists());
    }

    #[tokio::test]
    async fn memory_dir_falls_back_to_auto_memory_dir_for_workspace() {
        let ws = tempfile::tempdir().unwrap();
        let expected = auto_memory_dir(ws.path());
        let bootstrap = AgentBootstrap::new(test_config(), ws.path().to_string_lossy(), Arc::new(NullSink));
        let env = bootstrap.resolve_environment(ws.path().to_path_buf()).unwrap();
        assert_eq!(env.memory_dir, expected);
        if let Some(dir) = env.memory_dir {
            assert!(dir.is_dir(), "fallback memory directory must be created");
        }
    }

    #[tokio::test]
    async fn builtin_registry_registers_memory_tool_only_with_memory_dir() {
        let mem = tempfile::tempdir().unwrap();
        let bootstrap = AgentBootstrap::new(test_config(), "/tmp", Arc::new(NullSink));
        let (with_memory, _) =
            bootstrap.build_builtin_registry(Path::new("/tmp"), Some(mem.path()), None, test_notifier());
        let names = with_memory.tool_names();
        assert!(
            names.iter().any(|name| name == "Memory"),
            "Memory must be registered: {names:?}"
        );
        let def = with_memory
            .to_tool_defs_filtered(|_| true)
            .into_iter()
            .find(|d| d.name == "Memory")
            .expect("Memory definition");
        assert!(def.description.contains("MEMORY.md"));

        let (without_memory, _) = bootstrap.build_builtin_registry(Path::new("/tmp"), None, None, test_notifier());
        let names = without_memory.tool_names();
        assert!(
            !names.iter().any(|name| name == "Memory"),
            "Memory must be omitted without a memory directory: {names:?}"
        );
    }

    #[tokio::test]
    async fn ask_user_question_is_registered_only_when_ask_manager_is_injected() {
        let ask_manager = Arc::new(QuestionManager::new());
        let bootstrap = AgentBootstrap::new(test_config(), "/tmp", Arc::new(NullSink));

        let (with_ask, _) =
            bootstrap.build_builtin_registry(Path::new("/tmp"), None, Some(&ask_manager), test_notifier());
        let names = with_ask.tool_names();
        assert!(
            names.iter().any(|name| name == "AskUserQuestion"),
            "AskUserQuestion must be registered when a QuestionManager is attached: {names:?}"
        );

        let defs = with_ask.to_tool_defs_filtered(|tool| ToolPolicy::deny(["AskUserQuestion"]).allows(tool.name()));
        assert!(
            !defs.iter().any(|def| def.name == "AskUserQuestion"),
            "ToolPolicy deny must hide AskUserQuestion"
        );
        assert!(
            defs.iter().any(|def| def.name == "Read"),
            "deny policy must keep unrelated tools"
        );

        let (without_ask, _) = bootstrap.build_builtin_registry(Path::new("/tmp"), None, None, test_notifier());
        let names = without_ask.tool_names();
        assert!(
            !names.iter().any(|name| name == "AskUserQuestion"),
            "AskUserQuestion must not register without a QuestionManager: {names:?}"
        );
    }

    #[tokio::test]
    async fn ask_manager_builder_exposes_tool_on_built_engine() {
        let workspace = tempfile::tempdir().unwrap();
        let ask_manager = Arc::new(QuestionManager::new());
        let built = AgentBootstrap::new(test_config(), workspace.path().to_string_lossy(), Arc::new(NullSink))
            .provider(dummy_provider())
            .ask_manager(ask_manager)
            .build()
            .await
            .unwrap();
        assert!(
            built.engine.tool_names().iter().any(|name| name == "AskUserQuestion"),
            "built engine must advertise AskUserQuestion when ask_manager is injected"
        );

        let plain = AgentBootstrap::new(test_config(), workspace.path().to_string_lossy(), Arc::new(NullSink))
            .provider(dummy_provider())
            .build()
            .await
            .unwrap();
        assert!(
            !plain.engine.tool_names().iter().any(|name| name == "AskUserQuestion"),
            "built engine must omit AskUserQuestion without ask_manager"
        );
    }

    fn task_tool_registry() -> ToolRegistry {
        let bootstrap = AgentBootstrap::new(test_config(), "/tmp", Arc::new(NullSink));
        let (mut registry, background_tasks) =
            bootstrap.build_builtin_registry(Path::new("/tmp"), None, None, test_notifier());
        let provider = dummy_provider();
        let manager = bootstrap.register_agent_tools(
            &mut registry,
            &provider,
            Path::new("/tmp"),
            Vec::new(),
            test_notifier(),
            SubagentApprovalHandle::new(),
            Arc::new(crate::subagent::agents::AgentRegistry::builtin()),
            Arc::new(RwLock::new(None)),
        );
        bootstrap.register_task_tools(
            &mut registry,
            background_tasks,
            manager,
            Arc::new(Mutex::new(TaskBoard::new())),
        );
        registry
    }

    #[tokio::test]
    async fn task_tools_are_registered_as_builtins() {
        let workspace = tempfile::tempdir().unwrap();
        let built = AgentBootstrap::new(test_config(), workspace.path().to_string_lossy(), Arc::new(NullSink))
            .provider(dummy_provider())
            .build()
            .await
            .unwrap();
        let names = built.engine.tool_names();
        for expected in RESERVED_TASK_TOOL_NAMES {
            assert!(
                names.iter().any(|name| name == expected),
                "{expected} missing: {names:?}"
            );
        }
        let position = |target: &str| {
            names
                .iter()
                .position(|name| name == target)
                .unwrap_or_else(|| panic!("{target} missing: {names:?}"))
        };
        let close_agent = position("CloseAgent");
        let task_create = position("TaskCreate");
        let task_update = position("TaskUpdate");
        let task_list = position("TaskList");
        let task_output = position("TaskOutput");
        let task_stop = position("TaskStop");
        let tool_search = position("ToolSearch");
        assert!(close_agent < task_create, "task tools register after agent tools");
        assert!(task_create < task_update && task_update < task_list);
        assert!(task_list < task_output && task_output < task_stop);
        assert!(task_stop < tool_search, "task tools register before ToolSearch");
    }

    #[tokio::test]
    async fn task_tool_names_reserved_against_mcp_collisions() {
        assert_eq!(
            RESERVED_TASK_TOOL_NAMES,
            &[
                "TaskCreate",
                "TaskUpdate",
                "TaskList",
                "TaskOutput",
                "TaskStop",
                "Monitor"
            ]
        );
        let bootstrap = AgentBootstrap::new(test_config(), "/tmp", Arc::new(NullSink));
        let reserved = bootstrap.reserved_mcp_names(&["Read".to_string()]);
        assert!(reserved.iter().any(|name| name == "Read"));
        for expected in RESERVED_TASK_TOOL_NAMES {
            assert!(
                reserved.iter().any(|name| name == expected),
                "{expected} must be reserved against MCP collisions: {reserved:?}"
            );
        }
        assert!(reserved.iter().any(|name| name == "ListAgents"));
    }

    #[tokio::test]
    async fn policy_deny_hides_task_tools() {
        let registry = task_tool_registry();
        let denied_board = ToolPolicy::deny(["TaskCreate", "TaskUpdate", "TaskList"]);
        let visible = registry.to_tool_defs_filtered(|tool| denied_board.allows(tool.name()));
        for hidden in ["TaskCreate", "TaskUpdate", "TaskList"] {
            assert!(!visible.iter().any(|def| def.name == hidden), "{hidden} must be hidden");
        }
        for shown in ["TaskOutput", "TaskStop", "Read"] {
            assert!(visible.iter().any(|def| def.name == shown), "{shown} must stay visible");
        }

        let denied_background = ToolPolicy::deny(["TaskOutput", "TaskStop"]);
        let visible = registry.to_tool_defs_filtered(|tool| denied_background.allows(tool.name()));
        for hidden in ["TaskOutput", "TaskStop"] {
            assert!(!visible.iter().any(|def| def.name == hidden), "{hidden} must be hidden");
        }
        for shown in ["TaskCreate", "TaskUpdate", "TaskList"] {
            assert!(visible.iter().any(|def| def.name == shown), "{shown} must stay visible");
        }
    }

    #[tokio::test]
    async fn tool_search_catalog_excludes_non_deferred_task_tools() {
        let mut registry = task_tool_registry();
        let bootstrap = AgentBootstrap::new(test_config(), "/tmp", Arc::new(NullSink));
        bootstrap.register_tool_search(&mut registry);

        for name in RESERVED_TASK_TOOL_NAMES {
            let tool = registry.get(name).unwrap_or_else(|| panic!("{name} not registered"));
            assert!(!tool.is_deferred(), "{name} must be a non-deferred builtin");
        }
        let tool_search = registry.get("ToolSearch").expect("ToolSearch should be registered");
        let result = tool_search.execute(json!({"query": "TaskCreate"})).await;
        assert!(
            result.content.starts_with("No deferred tools matching"),
            "the non-deferred task board tool must not enter the deferred catalog: {}",
            result.content
        );
        assert!(
            !result.content.contains("\"name\""),
            "ToolSearch must not return any task tool definition: {}",
            result.content
        );
    }

    #[test]
    fn plan_mode_exposes_info_task_tools_and_hides_task_stop() {
        let registry = task_tool_registry();
        assert_eq!(
            registry.get("TaskStop").expect("TaskStop").category(),
            ToolCategory::Exec
        );
        for name in ["TaskCreate", "TaskUpdate", "TaskList", "TaskOutput"] {
            let tool = registry.get(name).unwrap_or_else(|| panic!("{name} not registered"));
            assert_eq!(tool.category(), ToolCategory::Info, "{name}");
        }

        // Same predicate the engine applies to plan-mode tool definitions.
        let plan_visible = registry
            .to_tool_defs_filtered(|tool| tool.category() == ToolCategory::Info && tool.name() != "EnterPlanMode");
        for name in ["TaskCreate", "TaskUpdate", "TaskList", "TaskOutput"] {
            assert!(
                plan_visible.iter().any(|def| def.name == name),
                "{name} must be exposed in plan mode"
            );
        }
        assert!(
            !plan_visible.iter().any(|def| def.name == "TaskStop"),
            "Exec-category TaskStop must be hidden in plan mode"
        );
    }
}

#[cfg(test)]
mod mcp_resource_tool_tests {
    use std::sync::Arc;

    use aion_mcp::manager::McpManager;
    use aion_tools::registry::ToolRegistry;

    use super::*;

    #[test]
    fn resource_tools_are_registered_deferred_info_and_policy_filterable() {
        let manager = Arc::new(McpManager::new_for_test(vec![]));
        let mut registry = ToolRegistry::new();
        register_mcp_resource_tools(&mut registry, &manager);

        let names = registry.tool_names();
        assert!(names.iter().any(|name| name == "ListMcpResources"), "{names:?}");
        assert!(names.iter().any(|name| name == "ReadMcpResource"), "{names:?}");

        let defs = registry.to_tool_defs_filtered(|_| true);
        for name in ["ListMcpResources", "ReadMcpResource"] {
            let def = defs.iter().find(|def| def.name == name).expect("registered");
            assert!(def.deferred, "{name} must be deferred");
        }

        let denied = ToolPolicy::deny(["ReadMcpResource"]);
        let visible = registry.to_tool_defs_filtered(|tool| denied.allows(tool.name()));
        assert!(!visible.iter().any(|def| def.name == "ReadMcpResource"));
        assert!(visible.iter().any(|def| def.name == "ListMcpResources"));
    }
}

// -----------------------------------------------------------------------
// skill_roots / skills_prompt (BUG-122 plan B, direct skills roots)
// -----------------------------------------------------------------------

#[cfg(test)]
mod direct_skill_roots_tests {
    use std::fs;
    use std::sync::Arc;

    use aion_config::shell::default_shell;
    use aion_skills::bundled::{BundledSkillDefinition, register_bundled_skill};
    use aion_skills::types::SkillSource;
    use serde_json::json;

    use crate::bootstrap::{AgentBootstrap, BootstrapEnvironment};
    use crate::output::null_sink::NullSink;
    use crate::tool_policy::ToolPolicy;

    use super::tests::{TEST_BUNDLED_SKILL, dummy_provider, register_test_bundled_skill, test_config, write_skill};

    const DIRECT_BUNDLED_PROBE: &str = "p5-1040-bundled-probe";

    fn register_direct_bundled_probe() {
        static ONCE: std::sync::Once = std::sync::Once::new();
        ONCE.call_once(|| {
            register_bundled_skill(BundledSkillDefinition {
                name: DIRECT_BUNDLED_PROBE,
                description: "bundled probe for direct roots",
                when_to_use: None,
                argument_hint: None,
                allowed_tools: &[],
                model: None,
                disable_model_invocation: false,
                user_invocable: true,
                context: None,
                agent: None,
                files: &[],
                content: "bundled body\n",
            });
        });
    }

    fn write_plain_skill(root: &std::path::Path, name: &str, description: &str, body: &str) {
        let skill_dir = root.join(name);
        fs::create_dir_all(&skill_dir).unwrap();
        fs::write(
            skill_dir.join("SKILL.md"),
            format!("---\ndescription: {description}\n---\n\n{body}\n"),
        )
        .unwrap();
    }

    #[tokio::test]
    async fn skill_roots_load_plain_root_and_exclude_workspace_and_bundled() {
        register_test_bundled_skill();
        register_direct_bundled_probe();
        let workspace = tempfile::TempDir::new().unwrap();
        let root = tempfile::TempDir::new().unwrap();
        write_plain_skill(root.path(), "p5-1040-plain", "plain root skill", "plain root payload");
        write_plain_skill(root.path(), "db/migrate", "nested plain skill", "nested payload");
        // A project-root skill in the workspace must not leak into direct-root mode.
        write_skill(workspace.path(), "p5-1040-workspace-only");

        let bootstrap = AgentBootstrap::new(test_config(), workspace.path().to_string_lossy(), Arc::new(NullSink))
            .skill_roots(vec![root.path().to_path_buf()]);
        let skills = bootstrap.load_skills(workspace.path(), None).await;
        let names: Vec<_> = skills.iter().map(|skill| skill.name.as_str()).collect();
        assert!(names.contains(&"p5-1040-plain"), "{names:?}");
        assert!(names.contains(&"db:migrate"), "{names:?}");
        assert!(
            !names.contains(&"p5-1040-workspace-only"),
            "workspace project skills must be excluded: {names:?}"
        );
        assert!(
            !names.contains(&TEST_BUNDLED_SKILL) && !names.contains(&DIRECT_BUNDLED_PROBE),
            "bundled skills must be excluded in direct-root mode: {names:?}"
        );
        assert!(
            skills.iter().all(|skill| skill.source == SkillSource::Project),
            "direct roots load as Project source: {skills:?}"
        );
    }

    #[tokio::test]
    async fn skill_roots_build_registers_skill_tool_that_resolves_plain_root_body() {
        register_test_bundled_skill();
        let workspace = tempfile::TempDir::new().unwrap();
        let root = tempfile::TempDir::new().unwrap();
        write_plain_skill(root.path(), "p5-1040-body", "body skill", "plain root payload");
        write_plain_skill(root.path(), "ns/nested", "nested skill", "nested payload");

        let mut built = AgentBootstrap::new(test_config(), workspace.path().to_string_lossy(), Arc::new(NullSink))
            .provider(dummy_provider())
            .skill_roots(vec![root.path().to_path_buf()])
            .build()
            .await
            .expect("skill_roots build should succeed");
        let tool = built
            .engine
            .registry_mut()
            .get("Skill")
            .expect("Skill tool should be registered when direct roots yield skills");
        let result = tool.execute(json!({"skill": "p5-1040-body"})).await;
        assert!(
            !result.is_error,
            "Skill tool should resolve direct-root skill: {}",
            result.content
        );
        assert!(
            result.content.contains("plain root payload"),
            "Skill tool should return direct-root body: {}",
            result.content
        );
        let nested = tool.execute(json!({"skill": "ns:nested"})).await;
        assert!(
            !nested.is_error,
            "nested direct-root skill should resolve: {}",
            nested.content
        );
        assert!(nested.content.contains("nested payload"), "{}", nested.content);
    }

    #[tokio::test]
    async fn skills_prompt_false_suppresses_reminder_but_keeps_skill_tool() {
        register_test_bundled_skill();
        let workspace = tempfile::TempDir::new().unwrap();
        let root = tempfile::TempDir::new().unwrap();
        write_plain_skill(root.path(), "p5-1040-prompt", "prompt skill", "prompt body");
        let env = BootstrapEnvironment {
            workspace: workspace.path().to_path_buf(),
            resolved_shell: default_shell(),
            memory_dir: None,
        };

        let mut suppressed = AgentBootstrap::new(test_config(), workspace.path().to_string_lossy(), Arc::new(NullSink))
            .skill_roots(vec![root.path().to_path_buf()])
            .skills_prompt(false);
        let skills = suppressed.load_skills(workspace.path(), None).await;
        let usage = suppressed.configure_system_prompt(&env, &skills);
        assert_eq!(
            usage.skills,
            vec!["p5-1040-prompt".to_string()],
            "loaded skills stay reported in prompt usage"
        );
        let prompt = suppressed.config.system_prompt.as_deref().expect("system prompt set");
        assert!(
            !prompt.contains("The following skills are available for use with the Skill tool"),
            "suppressed prompt must not advertise the Skill tool listing"
        );
        assert!(
            !prompt.contains("p5-1040-prompt"),
            "suppressed prompt must not duplicate the host-owned skill index"
        );

        let mut defaulted = AgentBootstrap::new(test_config(), workspace.path().to_string_lossy(), Arc::new(NullSink))
            .skill_roots(vec![root.path().to_path_buf()]);
        let skills = defaulted.load_skills(workspace.path(), None).await;
        defaulted.configure_system_prompt(&env, &skills);
        let prompt = defaulted.config.system_prompt.as_deref().expect("system prompt set");
        assert!(
            prompt.contains("The following skills are available for use with the Skill tool"),
            "default skills_prompt(true) must keep the aionrs skill reminder"
        );
        assert!(prompt.contains("p5-1040-prompt"), "{}", prompt);

        let mut built = AgentBootstrap::new(test_config(), workspace.path().to_string_lossy(), Arc::new(NullSink))
            .provider(dummy_provider())
            .skill_roots(vec![root.path().to_path_buf()])
            .skills_prompt(false)
            .build()
            .await
            .expect("suppressed-prompt build should succeed");
        let tool = built
            .engine
            .registry_mut()
            .get("Skill")
            .expect("Skill tool must stay registered when skills_prompt(false)");
        let result = tool.execute(json!({"skill": "p5-1040-prompt"})).await;
        assert!(!result.is_error, "{}", result.content);
        assert!(result.content.contains("prompt body"), "{}", result.content);
    }

    #[tokio::test]
    async fn skill_roots_with_no_loaded_skills_skips_skill_tool_registration() {
        register_test_bundled_skill();
        let workspace = tempfile::TempDir::new().unwrap();
        let root = tempfile::TempDir::new().unwrap();

        let mut built = AgentBootstrap::new(test_config(), workspace.path().to_string_lossy(), Arc::new(NullSink))
            .provider(dummy_provider())
            .skill_roots(vec![root.path().to_path_buf(), root.path().join("missing")])
            .build()
            .await
            .expect("empty direct-root build should succeed");
        assert!(
            built.engine.tool_names().iter().all(|name| name != "Skill"),
            "direct-root mode with zero skills must not advertise Skill: {:?}",
            built.engine.tool_names()
        );
        assert!(
            built.engine.registry_mut().get("Skill").is_none(),
            "direct-root mode with zero skills must not register Skill"
        );
    }

    #[tokio::test]
    async fn skill_roots_with_deny_policy_still_skips_skill_tool() {
        register_test_bundled_skill();
        let workspace = tempfile::TempDir::new().unwrap();
        let root = tempfile::TempDir::new().unwrap();
        write_plain_skill(root.path(), "p5-1040-denied", "denied skill", "denied body");

        let mut built = AgentBootstrap::new(test_config(), workspace.path().to_string_lossy(), Arc::new(NullSink))
            .provider(dummy_provider())
            .skill_roots(vec![root.path().to_path_buf()])
            .tool_policy(ToolPolicy::deny(["Skill"]))
            .build()
            .await
            .expect("deny-policy build should succeed");
        assert!(
            built.engine.registry_mut().get("Skill").is_none(),
            "tool policy deny must still suppress Skill even with direct roots"
        );
    }

    #[tokio::test]
    async fn skill_roots_and_project_root_builders_share_list_and_last_call_wins() {
        let workspace = tempfile::TempDir::new().unwrap();
        let plain = tempfile::TempDir::new().unwrap();
        write_plain_skill(plain.path(), "p5-1040-direct", "direct", "direct body");
        let project = tempfile::TempDir::new().unwrap();
        write_skill(project.path(), "p5-1040-project");

        let bootstrap = AgentBootstrap::new(test_config(), workspace.path().to_string_lossy(), Arc::new(NullSink))
            .skill_roots(vec![plain.path().to_path_buf()])
            .extra_skill_dirs(vec![project.path().to_path_buf()]);
        let skills = bootstrap.load_skills(workspace.path(), None).await;
        let names: Vec<_> = skills.iter().map(|skill| skill.name.as_str()).collect();
        assert!(names.contains(&"p5-1040-project"), "{names:?}");
        assert!(
            !names.contains(&"p5-1040-direct"),
            "extra_skill_dirs after skill_roots restores project-root layout: {names:?}"
        );

        let bootstrap = AgentBootstrap::new(test_config(), workspace.path().to_string_lossy(), Arc::new(NullSink))
            .skill_roots(vec![plain.path().to_path_buf()])
            .isolated_skill_dirs(vec![project.path().to_path_buf()]);
        let skills = bootstrap.load_skills(workspace.path(), None).await;
        let names: Vec<_> = skills.iter().map(|skill| skill.name.as_str()).collect();
        assert!(names.contains(&"p5-1040-project"), "{names:?}");
        assert!(
            !names.contains(&"p5-1040-direct"),
            "isolated_skill_dirs after skill_roots restores project-root layout: {names:?}"
        );

        let bootstrap = AgentBootstrap::new(test_config(), workspace.path().to_string_lossy(), Arc::new(NullSink))
            .extra_skill_dirs(vec![project.path().to_path_buf()])
            .skill_roots(vec![plain.path().to_path_buf()]);
        let skills = bootstrap.load_skills(workspace.path(), None).await;
        let names: Vec<_> = skills.iter().map(|skill| skill.name.as_str()).collect();
        assert!(names.contains(&"p5-1040-direct"), "{names:?}");
        assert!(
            !names.contains(&"p5-1040-project"),
            "skill_roots after extra_skill_dirs switches to direct-root layout: {names:?}"
        );
    }

    #[tokio::test]
    async fn bootstrap_shares_engine_approval_channel_with_spawner() {
        use std::sync::Mutex;
        use std::sync::atomic::{AtomicUsize, Ordering};

        use aion_protocol::ToolApprovalManager;
        use aion_protocol::commands::ApprovalScope;
        use aion_protocol::events::ProtocolEvent;
        use aion_protocol::writer::ProtocolEmitter;
        use aion_providers::error::ProviderError;
        use aion_providers::provider::LlmProvider;
        use aion_types::llm::{LlmEvent, LlmRequest};
        use aion_types::message::StopReason;
        use async_trait::async_trait;
        use tokio::sync::mpsc;

        use crate::spawner::SubAgentConfig;

        struct OneToolProvider {
            target: String,
            turn: AtomicUsize,
        }

        #[async_trait]
        impl LlmProvider for OneToolProvider {
            async fn stream(&self, _request: &LlmRequest) -> Result<mpsc::Receiver<LlmEvent>, ProviderError> {
                let (tx, rx) = mpsc::channel(8);
                if self.turn.fetch_add(1, Ordering::SeqCst) == 0 {
                    tx.try_send(LlmEvent::ToolUse {
                        id: "call_boot_write".to_string(),
                        name: "Write".to_string(),
                        input: json!({
                            "file_path": self.target,
                            "content": "from spawned child",
                        }),
                        extra: None,
                    })
                    .unwrap();
                    tx.try_send(LlmEvent::Done {
                        stop_reason: StopReason::ToolUse,
                        usage: Default::default(),
                    })
                    .unwrap();
                } else {
                    tx.try_send(LlmEvent::TextDelta("done".to_string())).unwrap();
                    tx.try_send(LlmEvent::Done {
                        stop_reason: StopReason::EndTurn,
                        usage: Default::default(),
                    })
                    .unwrap();
                }
                Ok(rx)
            }
        }

        #[derive(Default)]
        struct RecordingEmitter {
            events: Mutex<Vec<serde_json::Value>>,
        }

        impl ProtocolEmitter for RecordingEmitter {
            fn emit(&self, event: &ProtocolEvent) -> std::io::Result<()> {
                self.events.lock().unwrap().push(serde_json::to_value(event).unwrap());
                Ok(())
            }
        }

        let workspace = tempfile::TempDir::new().unwrap();
        let target = workspace.path().join("boot-approved.txt");
        let provider: Arc<dyn LlmProvider> = Arc::new(OneToolProvider {
            target: target.display().to_string(),
            turn: AtomicUsize::new(0),
        });
        let mut built = AgentBootstrap::new(test_config(), workspace.path().to_string_lossy(), Arc::new(NullSink))
            .provider(provider)
            .build()
            .await
            .expect("bootstrap build");

        // Hosts attach the approval manager + protocol writer after bootstrap.
        let approval_manager = Arc::new(ToolApprovalManager::new());
        let emitter = Arc::new(RecordingEmitter::default());
        built.engine.set_approval_manager(Arc::clone(&approval_manager));
        built
            .engine
            .set_protocol_writer(Arc::clone(&emitter) as Arc<dyn ProtocolEmitter>);

        let snapshot = built
            .subagent_manager
            .start_background(
                SubAgentConfig {
                    name: "boot-child".to_string(),
                    prompt: "write the file".to_string(),
                    max_turns: 4,
                    max_tokens: 1024,
                    system_prompt: None,
                    agent_type: None,
                },
                None,
            )
            .unwrap();

        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(10);
        let request = loop {
            let found = emitter.events.lock().unwrap().iter().find_map(|event| {
                (event.get("type").and_then(|value| value.as_str()) == Some("tool_request")).then(|| event.clone())
            });
            if let Some(found) = found {
                break found;
            }
            assert!(tokio::time::Instant::now() < deadline, "tool_request not emitted");
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        };
        let description = request["tool"]["description"].as_str().unwrap_or_default();
        assert!(
            description.starts_with("[subagent boot-child]"),
            "bootstrap-spawned sub-agent must label its approval request: {description}"
        );
        approval_manager.approve("call_boot_write", ApprovalScope::Once);

        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(10);
        loop {
            let listed = built.subagent_manager.list(true);
            if listed
                .iter()
                .any(|entry| entry.id == snapshot.id && entry.status.is_terminal())
            {
                break;
            }
            assert!(tokio::time::Instant::now() < deadline, "sub-agent did not finish");
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        assert_eq!(
            fs::read_to_string(&target).unwrap(),
            "from spawned child",
            "approved child tool must execute after bootstrap wiring"
        );
    }
}

#[cfg(test)]
mod agent_config_bootstrap_tests {
    use super::tests::test_config;
    use super::*;
    use aion_config::agents::AgentConfig;

    use crate::output::null_sink::NullSink;
    use crate::spawner::SubAgentConfig;

    fn build_with_agents(agents: Vec<(&str, AgentConfig)>) -> AgentBootstrap {
        let mut config = test_config();
        config.agents = agents
            .into_iter()
            .map(|(name, agent)| (name.to_string(), agent))
            .collect();
        AgentBootstrap::new(config, "/tmp", Arc::new(NullSink))
    }

    #[tokio::test]
    async fn spawn_tool_has_agent_registry() {
        let built = build_with_agents(vec![(
            "fixer",
            AgentConfig {
                description: Some("Custom fixer".to_string()),
                ..Default::default()
            },
        )])
        .provider(tests::dummy_provider())
        .build()
        .await
        .expect("build with custom agent should succeed");
        // The Spawn tool resolves the custom agent through the bootstrap registry.
        let names = built.engine.tool_names();
        assert!(names.iter().any(|name| name == "Spawn"), "{names:?}");

        let mut config = tests::test_config();
        config.agents.insert(
            "fixer".to_string(),
            AgentConfig {
                description: Some("Custom fixer".to_string()),
                ..Default::default()
            },
        );
        let built = AgentBootstrap::new(config, "/tmp", Arc::new(NullSink))
            .provider(tests::dummy_provider())
            .build()
            .await
            .unwrap();
        let snapshot = built
            .subagent_manager
            .start_background(
                SubAgentConfig {
                    name: "fixer-task".to_string(),
                    prompt: "fix it".to_string(),
                    max_turns: 4,
                    max_tokens: 1024,
                    system_prompt: None,
                    agent_type: Some("fixer".to_string()),
                },
                None,
            )
            .expect("custom agent should resolve in the bootstrap-spawned manager");
        assert_eq!(snapshot.agent_type.as_deref(), Some("fixer"));
        built.subagent_manager.close_all_and_wait().await;
    }

    #[tokio::test]
    async fn custom_agents_loaded_from_user_config() {
        let built = build_with_agents(vec![(
            "auditor",
            AgentConfig {
                description: Some("Read-only auditor".to_string()),
                read_only: Some(true),
                tools: Some(vec!["Read".to_string(), "Grep".to_string(), "Glob".to_string()]),
                ..Default::default()
            },
        )])
        .provider(tests::dummy_provider())
        .build()
        .await
        .expect("valid custom agent config should build");
        let snapshot = built
            .subagent_manager
            .start_background(
                SubAgentConfig {
                    name: "audit".to_string(),
                    prompt: "audit it".to_string(),
                    max_turns: 4,
                    max_tokens: 1024,
                    system_prompt: None,
                    agent_type: Some("auditor".to_string()),
                },
                None,
            )
            .expect("auditor profile should be registered");
        assert_eq!(snapshot.agent_type.as_deref(), Some("auditor"));
        built.subagent_manager.close_all_and_wait().await;
    }

    #[tokio::test]
    async fn invalid_custom_agent_config_fails_bootstrap() {
        let error = build_with_agents(vec![(
            "explore",
            AgentConfig {
                description: Some("redefines builtin".to_string()),
                ..Default::default()
            },
        )])
        .provider(tests::dummy_provider())
        .build()
        .await
        .err()
        .expect("reserved agent name must fail bootstrap");
        let message = error.to_string();
        assert!(
            message.contains("Invalid [agents] configuration") && message.contains("reserved built-in agent name"),
            "{message}"
        );

        let error = build_with_agents(vec![(
            "fixer",
            AgentConfig {
                tools: Some(vec!["Bash".to_string()]),
                ..Default::default()
            },
        )])
        .build()
        .await
        .err()
        .expect("unknown tool must fail bootstrap");
        assert!(error.to_string().contains("unknown tool 'Bash'"), "{error}");
    }

    #[tokio::test]
    async fn spawn_tool_description_mentions_agent_types() {
        let built = build_with_agents(vec![])
            .provider(tests::dummy_provider())
            .build()
            .await
            .unwrap();
        // Accessing the engine tells us the Spawn tool is registered; the
        // description itself is verified in spawn_tool_test. Here we ensure
        // the built engine still registers Spawn when no custom agents exist.
        assert!(built.engine.tool_names().iter().any(|name| name == "Spawn"));
        let _ = built.engine;
    }
}

#[cfg(test)]
mod fork_bootstrap_tests {
    use std::sync::Mutex;
    use std::time::Duration;

    use aion_protocol::events::SubagentStatus;
    use aion_providers::{LlmProvider, ProviderError};
    use aion_types::llm::{LlmEvent, LlmRequest};
    use aion_types::message::StopReason;
    use async_trait::async_trait;
    use serde_json::json;

    use super::tests::test_config;
    use super::*;
    use crate::output::null_sink::NullSink;

    /// Emits one `Spawn(subagent_type: "fork")` tool call, then plain text.
    struct ForkSpawnProvider {
        first: Mutex<bool>,
    }

    #[async_trait]
    impl LlmProvider for ForkSpawnProvider {
        async fn stream(&self, _request: &LlmRequest) -> Result<tokio::sync::mpsc::Receiver<LlmEvent>, ProviderError> {
            let first = {
                let mut flag = self.first.lock().unwrap();
                let was = *flag;
                *flag = false;
                was
            };
            let (tx, rx) = tokio::sync::mpsc::channel(8);
            if first {
                tx.try_send(LlmEvent::ToolUse {
                    id: "call_fork".to_string(),
                    name: "Spawn".to_string(),
                    input: json!({
                        "tasks": [
                            {"name": "forker", "prompt": "summarize the conversation", "subagent_type": "fork"}
                        ]
                    }),
                    extra: None,
                })
                .unwrap();
                tx.try_send(LlmEvent::Done {
                    stop_reason: StopReason::ToolUse,
                    usage: Default::default(),
                })
                .unwrap();
            } else {
                tx.try_send(LlmEvent::TextDelta("ok".to_string())).unwrap();
                tx.try_send(LlmEvent::Done {
                    stop_reason: StopReason::EndTurn,
                    usage: Default::default(),
                })
                .unwrap();
            }
            Ok(rx)
        }
    }

    #[tokio::test]
    async fn bootstrap_wires_fork_slot_from_engine_to_spawn_tool() {
        let workspace = tempfile::tempdir().unwrap();
        let provider = Arc::new(ForkSpawnProvider {
            first: Mutex::new(true),
        });
        let mut built = AgentBootstrap::new(test_config(), workspace.path().to_string_lossy(), Arc::new(NullSink))
            .provider(provider)
            .build()
            .await
            .expect("bootstrap should succeed");

        let result = built.engine.run("please fork", "msg-fork").await.unwrap();
        assert_eq!(result.text, "ok");

        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        let entry = loop {
            if let Some(entry) = built.subagent_manager.list(true).into_iter().next()
                && entry.status.is_terminal()
            {
                break entry;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "fork sub-agent did not complete: {:?}",
                built.subagent_manager.list(true)
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        };
        assert_eq!(entry.agent_type.as_deref(), Some("fork"));
        assert_eq!(entry.name, "forker");
        assert_eq!(entry.status, SubagentStatus::Completed);
        assert_eq!(entry.result_text.as_deref(), Some("ok"));
        built.subagent_manager.close_all_and_wait().await;
    }
}

#[cfg(test)]
mod p1316_bootstrap_tests {
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicBool, Ordering};

    use async_trait::async_trait;
    use serde_json::json;
    use tokio::sync::mpsc;

    use aion_providers::{LlmProvider, ProviderError};
    use aion_types::llm::{LlmEvent, LlmRequest};
    use aion_types::message::{ContentBlock, StopReason};

    use super::tests::{dummy_provider, test_config};
    use super::*;
    use crate::output::null_sink::NullSink;

    struct ExecProbeProvider {
        first: AtomicBool,
        input: serde_json::Value,
        requests: Mutex<Vec<LlmRequest>>,
    }

    impl ExecProbeProvider {
        fn new(input: serde_json::Value) -> Arc<Self> {
            Arc::new(Self {
                first: AtomicBool::new(true),
                input,
                requests: Mutex::new(Vec::new()),
            })
        }

        fn requests(&self) -> Vec<LlmRequest> {
            self.requests.lock().unwrap().clone()
        }
    }

    #[async_trait]
    impl LlmProvider for ExecProbeProvider {
        async fn stream(&self, request: &LlmRequest) -> Result<mpsc::Receiver<LlmEvent>, ProviderError> {
            self.requests.lock().unwrap().push(request.clone());
            let first = self.first.swap(false, Ordering::SeqCst);
            let (tx, rx) = mpsc::channel(8);
            if first {
                tx.try_send(LlmEvent::ToolUse {
                    id: "call_exec".to_string(),
                    name: "ExecCommand".to_string(),
                    input: self.input.clone(),
                    extra: None,
                })
                .unwrap();
                tx.try_send(LlmEvent::Done {
                    stop_reason: StopReason::ToolUse,
                    usage: Default::default(),
                })
                .unwrap();
            } else {
                tx.try_send(LlmEvent::TextDelta("ok".to_string())).unwrap();
                tx.try_send(LlmEvent::Done {
                    stop_reason: StopReason::EndTurn,
                    usage: Default::default(),
                })
                .unwrap();
            }
            Ok(rx)
        }
    }

    fn tool_result_texts(request: &LlmRequest) -> String {
        request
            .messages
            .iter()
            .flat_map(|message| message.content.iter())
            .filter_map(|block| match block {
                ContentBlock::ToolResult { content, .. } => Some(content.clone()),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    #[tokio::test]
    async fn bootstrap_registers_monitor_and_reserves_its_name() {
        let workspace = tempfile::tempdir().unwrap();
        let built = AgentBootstrap::new(test_config(), workspace.path().to_string_lossy(), Arc::new(NullSink))
            .provider(dummy_provider())
            .build()
            .await
            .expect("bootstrap");
        let names = built.engine.tool_names();
        assert!(
            names.iter().any(|name| name == "Monitor"),
            "Monitor must be registered: {names:?}"
        );
        assert!(RESERVED_TASK_TOOL_NAMES.contains(&"Monitor"));
        let probe = AgentBootstrap::new(test_config(), workspace.path().to_string_lossy(), Arc::new(NullSink));
        let reserved = probe.reserved_mcp_names(&names);
        assert!(reserved.iter().any(|name| name == "Monitor"));
    }

    #[tokio::test]
    async fn bootstrap_wires_sleep_guard_threshold_to_exec_command() {
        let workspace = tempfile::tempdir().unwrap();
        let mut config = test_config();
        config.tools.auto_approve = true;
        config.tools.exec_sleep_guard_ms = 5_000;
        let provider = ExecProbeProvider::new(json!({
            "cmd": "Start-Sleep -Seconds 30",
            "shell": "powershell"
        }));
        let mut built = AgentBootstrap::new(config, workspace.path().to_string_lossy(), Arc::new(NullSink))
            .provider(provider.clone())
            .build()
            .await
            .expect("bootstrap");
        let result = built.engine.run("go", "m-sleep-guard").await.unwrap();
        assert_eq!(result.text, "ok");
        let tool_text = tool_result_texts(&provider.requests()[1]);
        assert!(
            tool_text.contains("Command blocked by sleep guard"),
            "configured sleep guard must be applied by bootstrap: {tool_text}"
        );
        assert!(tool_text.contains("limit is 5s"), "{tool_text}");
    }

    #[tokio::test]
    async fn bootstrap_wires_auto_background_threshold_to_exec_command() {
        let workspace = tempfile::tempdir().unwrap();
        let mut config = test_config();
        config.tools.auto_approve = true;
        config.tools.exec_auto_background_ms = 300;
        let input = if cfg!(windows) {
            json!({ "cmd": "ping -n 6 127.0.0.1 > nul", "shell": "cmd" })
        } else {
            json!({ "cmd": "exec tail -f /dev/null" })
        };
        let provider = ExecProbeProvider::new(input);
        let mut built = AgentBootstrap::new(config, workspace.path().to_string_lossy(), Arc::new(NullSink))
            .provider(provider.clone())
            .build()
            .await
            .expect("bootstrap");
        let result = built.engine.run("go", "m-auto-bg").await.unwrap();
        assert_eq!(result.text, "ok");
        let tool_text = tool_result_texts(&provider.requests()[1]);
        assert!(
            tool_text.contains("moved to the background automatically")
                && tool_text.contains("Command running in background with ID: b"),
            "configured auto-background must be applied by bootstrap: {tool_text}"
        );
        drop(built);
    }
}
