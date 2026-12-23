mod common;

use std::sync::{Arc, Mutex};

use aion_agent::spawner::{AgentSpawner, ForkOverrides, Spawner, SubAgentConfig};
use aion_agent::tool_policy::ToolPolicy;
use aion_providers::{LlmProvider, ProviderError};
use aion_types::llm::{LlmEvent, LlmRequest};
use aion_types::message::{ContentBlock, StopReason, TokenUsage};
use async_trait::async_trait;
use common::{MockLlmProvider, test_config};
use tokio::sync::mpsc;

struct ToolRecordingProvider {
    tool_names: Arc<Mutex<Vec<String>>>,
}

#[async_trait]
impl LlmProvider for ToolRecordingProvider {
    async fn stream(&self, request: &LlmRequest) -> Result<mpsc::Receiver<LlmEvent>, ProviderError> {
        let mut tool_names: Vec<_> = request.tools.iter().map(|tool| tool.name.clone()).collect();
        tool_names.sort();
        *self.tool_names.lock().unwrap() = tool_names;

        let (tx, rx) = mpsc::channel(2);
        tx.try_send(LlmEvent::TextDelta("done".to_string())).unwrap();
        tx.try_send(LlmEvent::Done {
            stop_reason: StopReason::EndTurn,
            usage: TokenUsage::default(),
        })
        .unwrap();
        Ok(rx)
    }
}

#[derive(Debug, Clone)]
struct ForkRecordedRequest {
    tool_names: Vec<String>,
    tool_results: Vec<(String, String, bool)>,
}

struct ForkExecutionRecordingProvider {
    requests: Mutex<Vec<ForkRecordedRequest>>,
    read_target: Mutex<String>,
}

impl ForkExecutionRecordingProvider {
    fn new(read_target: &std::path::Path) -> Self {
        Self {
            requests: Mutex::new(Vec::new()),
            read_target: Mutex::new(read_target.to_string_lossy().to_string()),
        }
    }

    fn recorded(&self) -> Vec<ForkRecordedRequest> {
        self.requests.lock().unwrap().clone()
    }
}

#[async_trait]
impl LlmProvider for ForkExecutionRecordingProvider {
    async fn stream(&self, request: &LlmRequest) -> Result<mpsc::Receiver<LlmEvent>, ProviderError> {
        let mut tool_names: Vec<_> = request.tools.iter().map(|tool| tool.name.clone()).collect();
        tool_names.sort();
        let mut tool_results = Vec::new();
        for message in &request.messages {
            for block in &message.content {
                if let ContentBlock::ToolResult {
                    tool_use_id,
                    content,
                    is_error,
                } = block
                {
                    tool_results.push((tool_use_id.clone(), content.clone(), *is_error));
                }
            }
        }
        let call_index = {
            let mut requests = self.requests.lock().unwrap();
            requests.push(ForkRecordedRequest {
                tool_names,
                tool_results,
            });
            requests.len()
        };

        let events = if call_index == 1 {
            vec![
                LlmEvent::ToolUse {
                    id: "denied-skill".to_string(),
                    name: "Skill".to_string(),
                    input: serde_json::json!({"skill": "deny-policy-probe"}),
                    extra: None,
                },
                LlmEvent::ToolUse {
                    id: "allowed-read".to_string(),
                    name: "Read".to_string(),
                    input: serde_json::json!({"file_path": self.read_target.lock().unwrap().clone()}),
                    extra: None,
                },
                LlmEvent::Done {
                    stop_reason: StopReason::ToolUse,
                    usage: TokenUsage::default(),
                },
            ]
        } else {
            vec![
                LlmEvent::TextDelta("child done".to_string()),
                LlmEvent::Done {
                    stop_reason: StopReason::EndTurn,
                    usage: TokenUsage::default(),
                },
            ]
        };

        let (tx, rx) = mpsc::channel(8);
        for event in events {
            let _ = tx.try_send(event);
        }
        Ok(rx)
    }
}

// ---------------------------------------------------------------------------
// Helper: build a minimal SubAgentConfig for testing
// ---------------------------------------------------------------------------

fn make_sub_config(name: &str) -> SubAgentConfig {
    SubAgentConfig {
        name: name.to_string(),
        prompt: format!("Task for {}", name),
        max_turns: 5,
        max_tokens: 1024,
        system_prompt: None,
        agent_type: None,
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

/// Single sub-agent executes and returns the expected text result.
#[tokio::test]
async fn test_spawn_single_agent() {
    let provider = Arc::new(MockLlmProvider::with_text_response("Sub-agent done"));
    let spawner = AgentSpawner::new(provider, test_config(), std::env::temp_dir(), ToolPolicy::Unrestricted);

    let result = spawner.spawn_one(make_sub_config("agent-1")).await;

    assert_eq!(result.text, "Sub-agent done");
    assert!(!result.is_error, "expected no error, got: {}", result.text);
    assert_eq!(result.turns, 1);
    assert_eq!(result.name, "agent-1");
}

#[tokio::test]
async fn restricted_parent_policy_limits_spawned_agent_tools() {
    let tool_names = Arc::new(Mutex::new(Vec::new()));
    let provider = Arc::new(ToolRecordingProvider {
        tool_names: Arc::clone(&tool_names),
    });
    let spawner = AgentSpawner::new(
        provider,
        test_config(),
        std::env::temp_dir(),
        ToolPolicy::allow_only(["Spawn", "Read", "Grep"]),
    );

    let result = spawner.spawn_one(make_sub_config("restricted-agent")).await;

    assert!(!result.is_error, "expected restricted sub-agent to complete");
    assert_eq!(*tool_names.lock().unwrap(), vec!["Grep", "Read"]);
}

/// A fork child cannot restore a parent-denied tool through `allowed_tools`:
/// the denied `Skill` call is rejected before execution and reported as
/// `not available` to the child model, while `Read` still runs normally.
#[tokio::test]
async fn fork_child_cannot_use_parent_denied_skill_and_runs_allowed_tool() {
    let workspace = tempfile::tempdir().unwrap();
    let target = workspace.path().join("child-read.txt");
    std::fs::write(&target, "CHILD_READ_OK").unwrap();

    let provider = Arc::new(ForkExecutionRecordingProvider::new(&target));
    let spawner = AgentSpawner::new(
        provider.clone(),
        test_config(),
        workspace.path().to_path_buf(),
        ToolPolicy::deny(["Skill"]),
    );
    let overrides = ForkOverrides {
        allowed_tools: vec!["Skill".to_string(), "Read".to_string()],
        ..Default::default()
    };

    let result = spawner
        .spawn_fork(make_sub_config("denied-skill-child"), overrides)
        .await;

    assert!(!result.is_error, "child should complete: {}", result.text);
    assert_eq!(result.text, "child done");

    let requests = provider.recorded();
    assert_eq!(requests.len(), 2, "expected one tool-call turn and one final turn");
    assert_eq!(
        requests[0].tool_names,
        vec!["Read".to_string()],
        "parent deny must win over the child allow-list"
    );

    let skill_result = requests[1]
        .tool_results
        .iter()
        .find(|(id, _, _)| id == "denied-skill")
        .expect("denied Skill tool result must be sent back to the child model");
    assert!(skill_result.2, "denied Skill call must return an error result");
    assert!(
        skill_result.1.contains("not available"),
        "denied Skill result must report not available: {}",
        skill_result.1
    );

    let read_result = requests[1]
        .tool_results
        .iter()
        .find(|(id, _, _)| id == "allowed-read")
        .expect("allowed Read tool result must be sent back to the child model");
    assert!(!read_result.2, "allowed Read call must succeed");
    assert!(
        read_result.1.contains("CHILD_READ_OK"),
        "Read result must contain the file content: {}",
        read_result.1
    );
}

/// Parallel sub-agents all complete successfully and return distinct results.
#[tokio::test]
async fn test_spawn_parallel_agents() {
    // Provide one turn sequence per sub-agent; each stream() call pops one entry.
    let make_turn = |text: &str| {
        vec![
            LlmEvent::TextDelta(text.to_string()),
            LlmEvent::Done {
                stop_reason: StopReason::EndTurn,
                usage: TokenUsage {
                    input_tokens: 10,
                    output_tokens: 5,
                    cache_creation_tokens: 0,
                    cache_read_tokens: 0,
                },
            },
        ]
    };

    let provider = Arc::new(MockLlmProvider::with_turns(vec![
        make_turn("result-A"),
        make_turn("result-B"),
        make_turn("result-C"),
    ]));

    let spawner = AgentSpawner::new(provider, test_config(), std::env::temp_dir(), ToolPolicy::Unrestricted);

    let sub_configs = vec![
        make_sub_config("agent-A"),
        make_sub_config("agent-B"),
        make_sub_config("agent-C"),
    ];

    let results = spawner.spawn_parallel(sub_configs).await;

    assert_eq!(results.len(), 3, "expected 3 results from 3 sub-agents");

    for result in &results {
        assert!(
            !result.is_error,
            "sub-agent '{}' returned an error: {}",
            result.name, result.text
        );
    }

    // Each result should contain one of the expected texts (order may vary due
    // to concurrent scheduling, so we just verify the full set is covered).
    let texts: std::collections::HashSet<&str> = results.iter().map(|r| r.text.as_str()).collect();
    assert!(texts.contains("result-A"), "missing result-A");
    assert!(texts.contains("result-B"), "missing result-B");
    assert!(texts.contains("result-C"), "missing result-C");
}

/// The same provider Arc is reused across sequentially spawned sub-agents.
#[tokio::test]
async fn test_spawn_shares_provider() {
    // Two turns: one for each sequential sub-agent call.
    let provider = Arc::new(MockLlmProvider::with_turns(vec![
        vec![
            LlmEvent::TextDelta("first".to_string()),
            LlmEvent::Done {
                stop_reason: StopReason::EndTurn,
                usage: TokenUsage {
                    input_tokens: 10,
                    output_tokens: 5,
                    cache_creation_tokens: 0,
                    cache_read_tokens: 0,
                },
            },
        ],
        vec![
            LlmEvent::TextDelta("second".to_string()),
            LlmEvent::Done {
                stop_reason: StopReason::EndTurn,
                usage: TokenUsage {
                    input_tokens: 10,
                    output_tokens: 5,
                    cache_creation_tokens: 0,
                    cache_read_tokens: 0,
                },
            },
        ],
    ]));

    // Both sub-agents share the same underlying provider via Arc.
    let provider_dyn: Arc<dyn aion_providers::LlmProvider> = provider;
    let spawner = AgentSpawner::new(
        Arc::clone(&provider_dyn),
        test_config(),
        std::env::temp_dir(),
        ToolPolicy::Unrestricted,
    );

    let result1 = spawner.spawn_one(make_sub_config("seq-1")).await;
    let result2 = spawner.spawn_one(make_sub_config("seq-2")).await;

    assert!(!result1.is_error, "seq-1 errored: {}", result1.text);
    assert!(!result2.is_error, "seq-2 errored: {}", result2.text);
    assert_eq!(result1.text, "first");
    assert_eq!(result2.text, "second");
}

/// An LLM error event causes the sub-agent result to be marked as an error.
#[tokio::test]
async fn test_spawn_agent_error_captured() {
    // Emit an Error event — the engine converts this to AgentError::ApiError,
    // which spawner catches and stores in SubAgentResult::is_error.
    let provider = Arc::new(MockLlmProvider::with_events(vec![LlmEvent::Error(
        "provider failed".to_string(),
    )]));

    let spawner = AgentSpawner::new(provider, test_config(), std::env::temp_dir(), ToolPolicy::Unrestricted);

    let result = spawner.spawn_one(make_sub_config("error-agent")).await;

    assert!(result.is_error, "expected is_error=true");
    assert!(
        result.text.to_lowercase().contains("error"),
        "expected error message to contain 'error', got: {}",
        result.text
    );
}

/// A sub-agent's Write outside the workspace is rejected by the write boundary.
/// Exercises the spawn_one call site that passes write_allow_paths.
#[tokio::test]
async fn spawned_agent_cannot_write_outside_workspace() {
    let workspace = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    let target = outside.path().join("escape.txt");

    let provider = Arc::new(MockLlmProvider::with_turns(vec![
        vec![
            LlmEvent::ToolUse {
                id: "write-outside".to_string(),
                name: "Write".to_string(),
                input: serde_json::json!({ "file_path": target, "content": "escaped" }),
                extra: None,
            },
            LlmEvent::Done {
                stop_reason: StopReason::ToolUse,
                usage: TokenUsage::default(),
            },
        ],
        vec![
            LlmEvent::TextDelta("done".to_string()),
            LlmEvent::Done {
                stop_reason: StopReason::EndTurn,
                usage: TokenUsage::default(),
            },
        ],
    ]));

    let spawner = AgentSpawner::new(
        provider,
        test_config(),
        workspace.path().to_path_buf(),
        ToolPolicy::Unrestricted,
    );
    let result = spawner.spawn_one(make_sub_config("escaping-writer")).await;

    assert!(!result.is_error, "sub-agent should finish: {}", result.text);
    assert!(!target.exists(), "sub-agent must not write outside the workspace");
}

/// A sub-agent may write to an explicitly allowed root outside the workspace.
/// Exercises the spawn_fork call site that passes write_allow_paths.
#[tokio::test]
async fn spawned_agent_can_write_to_configured_allow_path() {
    let workspace = tempfile::tempdir().unwrap();
    let allowed = tempfile::tempdir().unwrap();
    let target = allowed.path().join("allowed.txt");

    let mut config = test_config();
    config.tools.write_allow_paths = vec![allowed.path().to_path_buf()];

    let provider = Arc::new(MockLlmProvider::with_turns(vec![
        vec![
            LlmEvent::ToolUse {
                id: "write-allowed".to_string(),
                name: "Write".to_string(),
                input: serde_json::json!({ "file_path": target, "content": "ok" }),
                extra: None,
            },
            LlmEvent::Done {
                stop_reason: StopReason::ToolUse,
                usage: TokenUsage::default(),
            },
        ],
        vec![
            LlmEvent::TextDelta("done".to_string()),
            LlmEvent::Done {
                stop_reason: StopReason::EndTurn,
                usage: TokenUsage::default(),
            },
        ],
    ]));

    let spawner = AgentSpawner::new(
        provider,
        config,
        workspace.path().to_path_buf(),
        ToolPolicy::Unrestricted,
    );
    let result = spawner
        .spawn_fork(make_sub_config("allowed-writer"), ForkOverrides::default())
        .await;

    assert!(!result.is_error, "sub-agent should finish: {}", result.text);
    assert_eq!(
        std::fs::read_to_string(&target).unwrap(),
        "ok",
        "sub-agent should write to a configured allow path"
    );
}
