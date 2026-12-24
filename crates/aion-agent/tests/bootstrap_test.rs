use std::sync::Arc;

use aion_agent::bootstrap::AgentBootstrap;
use aion_agent::output::null_sink::NullSink;
use aion_config::compat::ProviderCompat;
use aion_config::config::{Config, ProviderType};

fn minimal_config() -> Config {
    Config {
        provider_label: "openai".into(),
        memory_dir: None,
        provider: ProviderType::OpenAI,
        api_key: "sk-test".into(),
        base_url: "http://localhost:0".into(),
        model: "gpt-test-model".into(),
        max_tokens: Some(1024),
        max_turns: Some(5),
        max_tool_call_malformed_turns: Some(3),
        max_tool_call_failure_turns: Some(3),
        system_prompt: None,
        thinking: None,
        prompt_caching: false,
        compat: ProviderCompat::openai_defaults(),
        tools: Default::default(),
        session: Default::default(),
        compact: Default::default(),
        memory: Default::default(),
        session_memory: Default::default(),
        plan: Default::default(),
        subagent: Default::default(),
        agents: Default::default(),
        lsp: Default::default(),
        shell: Default::default(),
        file_cache: Default::default(),
        hooks: Default::default(),
        trust_project_hooks: false,
        bedrock: None,
        vertex: None,
        mcp: Default::default(),
        logging: Default::default(),
    }
}

fn null_output() -> Arc<dyn aion_agent::output::OutputSink> {
    Arc::new(NullSink)
}

#[tokio::test]
async fn bootstrap_builds_engine_with_model_in_prompt() {
    let config = minimal_config();
    let result = AgentBootstrap::new(config, "/tmp/test-workspace", null_output())
        .build()
        .await
        .expect("bootstrap should succeed");

    assert!(!result.engine.tool_names().is_empty());
    assert!(!result.has_mcp);
    assert!(result.mcp_managers.is_empty());
}

#[tokio::test]
async fn bootstrap_registers_all_expected_tools() {
    let config = minimal_config();
    let result = AgentBootstrap::new(config, "/tmp/test-workspace", null_output())
        .build()
        .await
        .unwrap();

    let names = result.engine.tool_names();

    for expected in &[
        "Read",
        "Write",
        "Edit",
        "ExecCommand",
        "Grep",
        "Glob",
        "TodoWrite",
        "BashOutput",
        "KillShell",
        "ListBackgroundTasks",
    ] {
        assert!(names.iter().any(|n| n == expected), "missing built-in tool: {expected}");
    }

    assert!(names.iter().any(|n| n == "Skill"), "SkillTool should be registered");
    assert!(names.iter().any(|n| n == "Spawn"), "SpawnTool should be registered");
    assert!(
        names.iter().any(|n| n == "ToolSearch"),
        "ToolSearchTool should be registered"
    );
}

#[tokio::test]
async fn bootstrap_plan_tools_when_enabled() {
    let mut config = minimal_config();
    config.plan.enabled = true;

    let result = AgentBootstrap::new(config, "/tmp/test-workspace", null_output())
        .build()
        .await
        .unwrap();

    let names = result.engine.tool_names();
    assert!(
        names.iter().any(|n| n == "EnterPlanMode"),
        "EnterPlanMode should be registered when plan.enabled"
    );
    assert!(
        names.iter().any(|n| n == "ExitPlanMode"),
        "ExitPlanMode should be registered when plan.enabled"
    );
}

#[tokio::test]
async fn bootstrap_no_plan_tools_when_disabled() {
    let mut config = minimal_config();
    config.plan.enabled = false;

    let result = AgentBootstrap::new(config, "/tmp/test-workspace", null_output())
        .build()
        .await
        .unwrap();

    let names = result.engine.tool_names();
    assert!(
        !names.iter().any(|n| n == "EnterPlanMode"),
        "EnterPlanMode should NOT be registered when plan.disabled"
    );
}

#[tokio::test]
async fn bootstrap_no_mcp_when_no_servers() {
    let config = minimal_config();
    let result = AgentBootstrap::new(config, "/tmp/test-workspace", null_output())
        .build()
        .await
        .unwrap();

    assert!(!result.has_mcp);
    assert!(result.mcp_managers.is_empty());
}

#[tokio::test]
async fn bootstrap_with_custom_system_prompt() {
    let mut config = minimal_config();
    config.system_prompt = Some("You are a pirate assistant.".into());

    let _result = AgentBootstrap::new(config, "/tmp/test-workspace", null_output())
        .build()
        .await
        .unwrap();
}

#[tokio::test]
async fn bootstrap_with_agents_md_in_workspace() {
    let tmp = tempfile::TempDir::new().unwrap();
    let workspace = tmp.path();
    std::fs::write(workspace.join("AGENTS.md"), "PROJECT_RULES_MARKER").unwrap();

    let config = minimal_config();
    let _result = AgentBootstrap::new(config, workspace.to_string_lossy().as_ref(), null_output())
        .build()
        .await
        .unwrap();
}

#[tokio::test]
async fn bootstrap_config_accessor_returns_config() {
    let config = minimal_config();
    let bootstrap = AgentBootstrap::new(config, "/tmp/ws", null_output());
    assert_eq!(bootstrap.config().model, "gpt-test-model");
    assert_eq!(bootstrap.config().max_tokens, Some(1024));
}

#[tokio::test]
async fn bootstrap_with_external_provider() {
    let config = minimal_config();
    let provider = aion_providers::create_provider(&config);

    let result = AgentBootstrap::new(config, "/tmp/test-workspace", null_output())
        .provider(provider)
        .build()
        .await
        .unwrap();

    assert!(!result.engine.tool_names().is_empty());
}

#[tokio::test]
async fn bootstrap_does_not_register_lsp_tool_without_config() {
    let config = minimal_config();
    let result = AgentBootstrap::new(config, "/tmp/test-workspace", null_output())
        .build()
        .await
        .unwrap();
    let names = result.engine.tool_names();
    assert!(
        !names.iter().any(|n| n == "LSP"),
        "LSP tool must not be registered when [lsp.*] is unconfigured"
    );
}

#[tokio::test]
async fn bootstrap_registers_deferred_info_lsp_tool_when_configured() {
    use std::collections::BTreeMap;

    use aion_config::lsp::{LspConfig, LspServerConfig};

    let mut config = minimal_config();
    config.lsp = LspConfig {
        servers: BTreeMap::from([(
            "typescript".to_string(),
            LspServerConfig {
                command: "typescript-language-server".to_string(),
                args: vec!["--stdio".to_string()],
                root: None,
                enable: true,
            },
        )]),
    };
    let mut result = AgentBootstrap::new(config, "/tmp/test-workspace", null_output())
        .build()
        .await
        .unwrap();

    let names = result.engine.tool_names();
    assert!(
        names.iter().any(|n| n == "LSP"),
        "LSP tool should be registered: {names:?}"
    );
    let registry = result.engine.registry_mut();
    let tool = registry.get("LSP").expect("LSP tool present");
    assert!(tool.is_deferred(), "LSP tool must be deferred");
    assert_eq!(tool.category(), aion_protocol::events::ToolCategory::Info);
}

#[tokio::test]
async fn bootstrap_skips_lsp_tool_when_all_entries_disabled() {
    use std::collections::BTreeMap;

    use aion_config::lsp::{LspConfig, LspServerConfig};

    let mut config = minimal_config();
    config.lsp = LspConfig {
        servers: BTreeMap::from([(
            "typescript".to_string(),
            LspServerConfig {
                command: "typescript-language-server".to_string(),
                args: vec!["--stdio".to_string()],
                root: None,
                enable: false,
            },
        )]),
    };
    let result = AgentBootstrap::new(config, "/tmp/test-workspace", null_output())
        .build()
        .await
        .unwrap();
    let names = result.engine.tool_names();
    assert!(
        !names.iter().any(|n| n == "LSP"),
        "disabled [lsp.*] entries must not register the LSP tool"
    );
}

#[tokio::test]
async fn refresh_tool_search_defs_exposes_dynamically_registered_deferred_tools() {
    use async_trait::async_trait;
    use serde_json::{Value, json};

    use aion_protocol::events::ToolCategory;
    use aion_tools::Tool;
    use aion_types::tool::{JsonSchema, ToolResult};

    struct DeferredProbeTool;
    #[async_trait]
    impl Tool for DeferredProbeTool {
        fn name(&self) -> &str {
            "DynDeferredProbe"
        }
        fn description(&self) -> &str {
            "dynamically registered deferred probe tool"
        }
        fn input_schema(&self) -> JsonSchema {
            json!({"type": "object", "properties": {"x": {"type": "string"}}})
        }
        fn is_concurrency_safe(&self, _input: &Value) -> bool {
            false
        }
        async fn execute(&self, _input: Value) -> ToolResult {
            ToolResult {
                content: "ok".into(),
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

    let config = minimal_config();
    let mut result = AgentBootstrap::new(config, "/tmp/test-workspace", null_output())
        .build()
        .await
        .unwrap();

    result.engine.registry_mut().register(Box::new(DeferredProbeTool));
    result.engine.refresh_tool_search_defs();

    let search = result
        .engine
        .registry_mut()
        .get("ToolSearch")
        .expect("ToolSearch present");
    let output = search.execute(json!({"query": "DynDeferredProbe"})).await;
    assert!(!output.is_error, "{}", output.content);
    assert!(
        output.content.contains("DynDeferredProbe") && output.content.contains("\"x\""),
        "ToolSearch must expose the dynamically registered deferred tool schema: {}",
        output.content
    );
}
