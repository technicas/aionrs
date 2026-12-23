mod common;

use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{Value, json};

use aion_agent::bootstrap::AgentBootstrap;
use aion_agent::cancel::CancelFlag;
use aion_agent::output::OutputSink;
use aion_agent::output::null_sink::NullSink;
use aion_agent::spawner::{AgentSpawner, SubAgentConfig};
use aion_agent::tool_policy::ToolPolicy;
use aion_protocol::ToolApprovalManager;
use aion_protocol::commands::ApprovalScope;
use aion_protocol::events::ProtocolEvent;
use aion_protocol::writer::ProtocolEmitter;
use aion_types::llm::LlmEvent;
use aion_types::message::StopReason;

use common::{MockLlmProvider, test_config};

#[derive(Default)]
struct RecordingEmitter {
    events: Mutex<Vec<Value>>,
}

impl RecordingEmitter {
    fn events(&self) -> Vec<Value> {
        self.events.lock().unwrap().clone()
    }
}

impl ProtocolEmitter for RecordingEmitter {
    fn emit(&self, event: &ProtocolEvent) -> std::io::Result<()> {
        self.events.lock().unwrap().push(serde_json::to_value(event).unwrap());
        Ok(())
    }
}

fn exec_then_text(cmd: &str) -> Vec<Vec<LlmEvent>> {
    vec![
        vec![
            LlmEvent::ToolUse {
                id: "call_exec".to_string(),
                name: "ExecCommand".to_string(),
                input: json!({ "cmd": cmd }),
                extra: None,
            },
            LlmEvent::Done {
                stop_reason: StopReason::ToolUse,
                usage: Default::default(),
            },
        ],
        vec![
            LlmEvent::TextDelta("done".to_string()),
            LlmEvent::Done {
                stop_reason: StopReason::EndTurn,
                usage: Default::default(),
            },
        ],
    ]
}

async fn build_engine(
    config: aion_config::config::Config,
    provider: Arc<MockLlmProvider>,
    cwd: &std::path::Path,
) -> (
    aion_agent::engine::AgentEngine,
    Arc<ToolApprovalManager>,
    Arc<RecordingEmitter>,
) {
    let output: Arc<dyn OutputSink> = Arc::new(NullSink);
    let provider_dyn: Arc<dyn aion_providers::LlmProvider> = provider;
    let mut engine = AgentBootstrap::new(config, cwd.to_string_lossy().to_string(), output)
        .provider(provider_dyn)
        .build()
        .await
        .expect("bootstrap should succeed")
        .engine;
    let approval_manager = Arc::new(ToolApprovalManager::new());
    let emitter = Arc::new(RecordingEmitter::default());
    engine.set_approval_manager(approval_manager.clone());
    engine.set_protocol_writer(emitter.clone());
    (engine, approval_manager, emitter)
}

#[tokio::test]
async fn switch_on_forces_approval_even_under_yolo_auto_approve_and_allow_list() {
    let dir = tempfile::tempdir().unwrap();
    let mut config = test_config();
    config.tools.auto_approve = true;
    config.tools.allow_list = vec!["ExecCommand".to_string()];
    config.tools.exec_command_requires_explicit_approval = true;
    let provider = Arc::new(MockLlmProvider::with_turns(exec_then_text("echo p1070-switch-on")));
    let (mut engine, approval_manager, emitter) = build_engine(config, Arc::clone(&provider), dir.path()).await;
    approval_manager.set_mode(aion_protocol::commands::SessionMode::Yolo);

    let cancel = CancelFlag::new();
    cancel.reset();
    engine.set_cancel_flag(Arc::new(cancel));

    let run = engine.run("run it", "m1");
    tokio::pin!(run);
    let pending = tokio::select! {
        _ = &mut run => false,
        _ = tokio::time::sleep(Duration::from_millis(200)) => true,
    };
    assert!(pending, "switch-on ExecCommand must wait for approval");

    let requests: Vec<Value> = emitter
        .events()
        .into_iter()
        .filter(|event| event["type"] == "tool_request")
        .collect();
    assert_eq!(requests.len(), 1, "expected one tool_request: {requests:?}");
    assert_eq!(requests[0]["tool"]["name"], "ExecCommand");
    assert_eq!(requests[0]["tool"]["category"], "exec");

    approval_manager.approve("call_exec", ApprovalScope::Always);
    let result = run.await.expect("run should complete after approval");
    assert_eq!(result.text, "done");
    approval_manager.set_mode(aion_protocol::commands::SessionMode::Default);
    assert!(
        !approval_manager.is_auto_approved("exec"),
        "Always-on forced ExecCommand must not persist exec auto-approval"
    );
}

#[tokio::test]
async fn switch_off_keeps_auto_approve_behavior_unchanged() {
    let dir = tempfile::tempdir().unwrap();
    let mut config = test_config();
    config.tools.auto_approve = true;
    assert!(
        !config.tools.exec_command_requires_explicit_approval,
        "default must be off"
    );
    let provider = Arc::new(MockLlmProvider::with_turns(exec_then_text("echo p1070-switch-off")));
    let (mut engine, approval_manager, emitter) = build_engine(config, Arc::clone(&provider), dir.path()).await;
    approval_manager.set_mode(aion_protocol::commands::SessionMode::Yolo);

    let result = engine
        .run("run it", "m1")
        .await
        .expect("run should complete without approval");
    assert_eq!(result.text, "done");
    assert!(
        emitter.events().iter().all(|event| event["type"] != "tool_request"),
        "default (off) ExecCommand must not request approval under YOLO + auto_approve"
    );
}

#[tokio::test]
async fn subagents_cannot_bypass_the_switch_via_spawn() {
    let dir = tempfile::tempdir().unwrap();
    let marker = dir.path().join("subagent-exec-marker.txt");
    let mut config = test_config();
    config.tools.exec_command_requires_explicit_approval = true;
    let cmd = format!("echo p1070 > \"{}\"", marker.display());
    let provider = Arc::new(MockLlmProvider::with_turns(exec_then_text(&cmd)));
    let provider_dyn: Arc<dyn aion_providers::LlmProvider> = provider;

    let spawner = AgentSpawner::new(provider_dyn, config, dir.path().to_path_buf(), ToolPolicy::Unrestricted);
    let outcome = spawner
        .spawn_one(SubAgentConfig {
            name: "worker".to_string(),
            prompt: "run it".to_string(),
            max_turns: 5,
            max_tokens: 512,
            system_prompt: None,
            agent_type: None,
        })
        .await;

    assert!(
        !marker.exists(),
        "sub-agent ExecCommand must not run when the switch is on"
    );
    assert!(
        !outcome.is_error,
        "sub-agent run itself should complete: {}",
        outcome.text
    );
}
