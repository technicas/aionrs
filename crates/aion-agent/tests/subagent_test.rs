mod common;

use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use tokio::sync::mpsc;

use aion_agent::bootstrap::AgentBootstrap;
use aion_agent::output::null_sink::NullSink;
use aion_agent::spawner::{AgentSpawner, SubAgentConfig};
use aion_agent::tool_policy::ToolPolicy;
use aion_providers::{LlmProvider, ProviderError};
use aion_types::llm::{LlmEvent, LlmRequest};
use aion_types::message::{StopReason, TokenUsage};
use common::test_config;

struct ToolRecordingProvider {
    tool_names: Arc<Mutex<Vec<String>>>,
}

impl ToolRecordingProvider {
    fn new() -> (Self, Arc<Mutex<Vec<String>>>) {
        let tool_names = Arc::new(Mutex::new(Vec::new()));
        (
            Self {
                tool_names: Arc::clone(&tool_names),
            },
            tool_names,
        )
    }
}

#[async_trait]
impl LlmProvider for ToolRecordingProvider {
    async fn stream(&self, request: &LlmRequest) -> Result<mpsc::Receiver<LlmEvent>, ProviderError> {
        let mut names: Vec<String> = request.tools.iter().map(|tool| tool.name.clone()).collect();
        names.sort();
        *self.tool_names.lock().unwrap() = names;

        let (tx, rx) = mpsc::channel(8);
        tx.try_send(LlmEvent::TextDelta("ok".to_string())).unwrap();
        tx.try_send(LlmEvent::Done {
            stop_reason: StopReason::EndTurn,
            usage: TokenUsage::default(),
        })
        .unwrap();
        Ok(rx)
    }
}

#[tokio::test]
async fn bootstrap_registers_subagent_lifecycle_tools_and_manager() {
    let workspace = tempfile::tempdir().unwrap();
    let mut config = test_config();
    config.memory_dir = Some(workspace.path().join("memory"));

    let result = AgentBootstrap::new(config, workspace.path().to_string_lossy(), Arc::new(NullSink))
        .build()
        .await
        .unwrap();

    let names = result.engine.tool_names();
    for expected in [
        "Spawn",
        "ListAgents",
        "SendMessage",
        "WaitAgent",
        "InterruptAgent",
        "ResumeAgent",
        "CloseAgent",
    ] {
        assert!(names.iter().any(|name| name == expected), "missing tool: {expected}");
    }
    assert!(result.subagent_manager.list(true).is_empty());
    result.subagent_manager.close_all_and_wait().await;
}

#[tokio::test]
async fn tool_policy_filters_lifecycle_tools() {
    let workspace = tempfile::tempdir().unwrap();
    let mut config = test_config();
    config.memory_dir = Some(workspace.path().join("memory"));
    let (provider, requested) = ToolRecordingProvider::new();

    let result = AgentBootstrap::new(config, workspace.path().to_string_lossy(), Arc::new(NullSink))
        .provider(Arc::new(provider))
        .tool_policy(ToolPolicy::allow_only(["ListAgents"]))
        .build()
        .await
        .unwrap();
    let mut engine = result.engine;
    engine.run("hello", "m1").await.unwrap();

    assert_eq!(
        *requested.lock().unwrap(),
        vec!["ListAgents".to_string()],
        "only the policy-allowed lifecycle tool may be advertised"
    );
    result.subagent_manager.close_all_and_wait().await;
}

#[tokio::test]
async fn subagent_child_registry_excludes_spawn_and_lifecycle_tools() {
    let workspace = tempfile::tempdir().unwrap();
    let (provider, requested) = ToolRecordingProvider::new();
    let spawner = AgentSpawner::new(
        Arc::new(provider),
        test_config(),
        workspace.path().to_path_buf(),
        ToolPolicy::Unrestricted,
    );

    let result = spawner
        .spawn_one(SubAgentConfig {
            name: "child".to_string(),
            prompt: "do the task".to_string(),
            max_turns: 5,
            max_tokens: 1024,
            system_prompt: None,
            agent_type: None,
        })
        .await;

    assert!(!result.is_error, "child failed: {}", result.text);
    assert_eq!(
        *requested.lock().unwrap(),
        vec![
            "Edit".to_string(),
            "ExecCommand".to_string(),
            "Glob".to_string(),
            "Grep".to_string(),
            "Read".to_string(),
            "Write".to_string()
        ],
        "sub-agents must not be able to spawn or manage other sub-agents"
    );
}
