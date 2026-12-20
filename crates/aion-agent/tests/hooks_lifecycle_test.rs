mod common;

use std::io;
use std::path::Path;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use serde_json::{Value, json};
use tokio::sync::mpsc;

use aion_agent::engine::AgentEngine;
use aion_agent::error::AgentError;
use aion_agent::output::OutputSink;
use aion_agent::output::null_sink::NullSink;
use aion_agent::spawner::{AgentSpawner, SubAgentConfig};
use aion_agent::tool_policy::ToolPolicy;
use aion_config::hooks::HookDef;
use aion_config::shell::{ShellKind, default_shell};
use aion_protocol::events::ProtocolEvent;
use aion_protocol::writer::ProtocolEmitter;
use aion_protocol::{ToolApprovalManager, ToolApprovalResult};
use aion_providers::error::ProviderError;
use aion_providers::provider::LlmProvider;
use aion_tools::registry::ToolRegistry;
use aion_types::llm::{LlmEvent, LlmRequest};
use aion_types::message::{ContentBlock, Role, StopReason, TokenUsage};

use common::{ExecMockTool, MockTool, test_config};

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn silent_output() -> Arc<dyn OutputSink> {
    Arc::new(NullSink)
}

fn token_usage(input: u64, output: u64) -> TokenUsage {
    TokenUsage {
        input_tokens: input,
        output_tokens: output,
        cache_creation_tokens: 0,
        cache_read_tokens: 0,
    }
}

fn hook(name: &str, command: &str) -> HookDef {
    HookDef {
        name: name.to_string(),
        tool_match: vec![],
        file_match: vec![],
        matcher: None,
        command: command.to_string(),
        timeout_ms: 5_000,
    }
}

fn hook_for_tools(name: &str, tools: &[&str], command: &str) -> HookDef {
    HookDef {
        tool_match: tools.iter().map(|t| t.to_string()).collect(),
        ..hook(name, command)
    }
}

fn hook_with_matcher(name: &str, matcher: &str, command: &str) -> HookDef {
    HookDef {
        matcher: Some(matcher.to_string()),
        ..hook(name, command)
    }
}

fn write_env_marker(path: &Path, var: &str) -> String {
    let p = path.display();
    match default_shell().kind {
        ShellKind::PowerShell => format!("Set-Content -Path '{p}' -Value $env:{var}"),
        ShellKind::Cmd => format!("echo %{var}%>\"{p}\""),
        _ => format!("printf '%s' \"${var}\" > '{p}'"),
    }
}

fn write_env_pair_marker(path: &Path, first: &str, second: &str) -> String {
    let p = path.display();
    match default_shell().kind {
        ShellKind::PowerShell => format!("Set-Content -Path '{p}' -Value \"$env:{first} $env:{second}\""),
        ShellKind::Cmd => format!("echo %{first}% %{second}%>\"{p}\""),
        _ => format!("printf '%s %s' \"${first}\" \"${second}\" > '{p}'"),
    }
}

fn write_literal_marker(path: &Path, text: &str) -> String {
    let p = path.display();
    match default_shell().kind {
        ShellKind::PowerShell => format!("Set-Content -Path '{p}' -Value '{text}'"),
        ShellKind::Cmd => format!("echo {text}>\"{p}\""),
        _ => format!("printf '%s' '{text}' > '{p}'"),
    }
}

fn echo_command(text: &str) -> String {
    match default_shell().kind {
        ShellKind::PowerShell => format!("Write-Output '{text}'"),
        ShellKind::Cmd => format!("echo {text}"),
        _ => format!("printf '{text}\\n'"),
    }
}

fn read_marker(path: &Path) -> Option<String> {
    std::fs::read_to_string(path).ok().map(|text| text.trim().to_string())
}

fn tool_use_event(id: &str, name: &str, input: Value) -> LlmEvent {
    LlmEvent::ToolUse {
        id: id.to_string(),
        name: name.to_string(),
        input,
        extra: None,
    }
}

fn done_event(stop_reason: StopReason, input: u64, output: u64) -> LlmEvent {
    LlmEvent::Done {
        stop_reason,
        usage: token_usage(input, output),
    }
}

fn final_text_turn(text: &str) -> Vec<LlmEvent> {
    vec![
        LlmEvent::TextDelta(text.to_string()),
        done_event(StopReason::EndTurn, 100, 20),
    ]
}

/// Scripted provider that records every request it receives.
struct RecordingProvider {
    turns: Mutex<Vec<Vec<LlmEvent>>>,
    requests: Mutex<Vec<LlmRequest>>,
}

impl RecordingProvider {
    fn new(turns: Vec<Vec<LlmEvent>>) -> Self {
        Self {
            turns: Mutex::new(turns),
            requests: Mutex::new(Vec::new()),
        }
    }

    fn request_count(&self) -> usize {
        self.requests.lock().unwrap().len()
    }

    fn requests(&self) -> Vec<LlmRequest> {
        self.requests.lock().unwrap().clone()
    }
}

#[async_trait]
impl LlmProvider for RecordingProvider {
    async fn stream(&self, request: &LlmRequest) -> Result<mpsc::Receiver<LlmEvent>, ProviderError> {
        self.requests.lock().unwrap().push(request.clone());
        let events = {
            let mut turns = self.turns.lock().unwrap();
            if turns.is_empty() {
                final_text_turn("fallback")
            } else {
                turns.remove(0)
            }
        };
        let (tx, rx) = mpsc::channel(64);
        tokio::spawn(async move {
            for event in events {
                let _ = tx.send(event).await;
            }
        });
        Ok(rx)
    }
}

/// Protocol emitter that serializes events for assertions.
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
    fn emit(&self, event: &ProtocolEvent) -> io::Result<()> {
        let value = serde_json::to_value(event).map_err(io::Error::other)?;
        self.events.lock().unwrap().push(value);
        Ok(())
    }
}

fn make_engine_with_config(
    provider: Arc<dyn LlmProvider>,
    config: aion_config::config::Config,
    registry: ToolRegistry,
    cwd: &Path,
) -> AgentEngine {
    AgentEngine::new_with_provider(provider, config, registry, silent_output(), cwd.to_path_buf())
}

fn request_contains_text(request: &LlmRequest, needle: &str) -> bool {
    request.messages.iter().any(|message| {
        message.content.iter().any(|block| match block {
            ContentBlock::Text { text } => text.contains(needle),
            ContentBlock::ToolResult { content, .. } => content.contains(needle),
            _ => false,
        })
    })
}

fn event_types(events: &[Value]) -> Vec<String> {
    events
        .iter()
        .filter_map(|event| event["type"].as_str().map(str::to_string))
        .collect()
}

// ---------------------------------------------------------------------------
// user_prompt_submit
// ---------------------------------------------------------------------------

#[tokio::test]
async fn user_prompt_submit_block_aborts_before_provider_call() {
    let mut config = test_config();
    config.hooks.user_prompt_submit = vec![hook("guard", "exit 1")];
    let provider = Arc::new(RecordingProvider::new(vec![final_text_turn("SHOULD NOT RUN")]));
    let mut engine = make_engine_with_config(provider.clone(), config, ToolRegistry::new(), &std::env::temp_dir());

    let err = engine.run("hello", "m1").await.expect_err("hook must block the turn");

    match err {
        AgentError::UserPromptBlocked { hook, .. } => assert_eq!(hook, "guard"),
        other => panic!("expected UserPromptBlocked, got {other:?}"),
    }
    assert_eq!(provider.request_count(), 0, "provider must not be called when blocked");
}

#[tokio::test]
async fn user_prompt_submit_stdout_is_injected_into_turn_context() {
    let mut config = test_config();
    config.hooks.user_prompt_submit = vec![hook("ctx", &echo_command("note-from-hook"))];
    let provider = Arc::new(RecordingProvider::new(vec![final_text_turn("ok")]));
    let mut engine = make_engine_with_config(provider.clone(), config, ToolRegistry::new(), &std::env::temp_dir());

    let result = engine.run("hello", "m1").await.expect("hook should allow the turn");
    assert_eq!(result.text, "ok");

    let requests = provider.requests();
    assert_eq!(requests.len(), 1);
    let user_message = &requests[0].messages[0];
    assert_eq!(user_message.role, Role::User);
    assert!(request_contains_text(&requests[0], "hello"));
    assert!(request_contains_text(&requests[0], "[hook:ctx] note-from-hook"));
    let text_blocks: Vec<&str> = user_message
        .content
        .iter()
        .filter_map(|block| match block {
            ContentBlock::Text { text } => Some(text.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(text_blocks.len(), 2, "original prompt + injected block");
    assert_eq!(text_blocks[1], "[hook:ctx] note-from-hook");
}

#[tokio::test]
async fn user_prompt_submit_timeout_aborts_turn() {
    let mut config = test_config();
    config.hooks.user_prompt_submit = vec![HookDef {
        timeout_ms: 100,
        ..hook("slow", "sleep 10")
    }];
    let provider = Arc::new(RecordingProvider::new(vec![final_text_turn("nope")]));
    let mut engine = make_engine_with_config(provider.clone(), config, ToolRegistry::new(), &std::env::temp_dir());

    let err = engine
        .run("hello", "m1")
        .await
        .expect_err("timeout must abort the turn");
    assert!(matches!(err, AgentError::UserPromptBlocked { ref hook, .. } if hook == "slow"));
    assert_eq!(provider.request_count(), 0);
}

// ---------------------------------------------------------------------------
// session_start
// ---------------------------------------------------------------------------

#[tokio::test]
async fn session_start_hooks_run_with_source_and_respect_matcher() {
    let dir = tempfile::tempdir().unwrap();
    let startup_marker = dir.path().join("startup.txt");
    let resume_marker = dir.path().join("resume.txt");
    let mut config = test_config();
    config.hooks.session_start = vec![
        hook_with_matcher(
            "only-startup",
            "startup",
            &write_env_marker(&startup_marker, "SESSION_SOURCE"),
        ),
        hook_with_matcher(
            "only-resume",
            "resume",
            &write_env_marker(&resume_marker, "SESSION_SOURCE"),
        ),
    ];
    let provider = Arc::new(RecordingProvider::new(vec![]));
    let engine = make_engine_with_config(provider, config, ToolRegistry::new(), dir.path());

    engine.run_session_start_hooks("startup").await;
    assert_eq!(read_marker(&startup_marker).as_deref(), Some("startup"));
    assert!(
        read_marker(&resume_marker).is_none(),
        "resume hook must not run for startup"
    );

    engine.run_session_start_hooks("resume").await;
    assert_eq!(read_marker(&resume_marker).as_deref(), Some("resume"));
}

#[tokio::test]
async fn session_start_hook_nonzero_exit_does_not_fail() {
    let mut config = test_config();
    config.hooks.session_start = vec![hook("fails", "exit 1")];
    let provider = Arc::new(RecordingProvider::new(vec![]));
    let engine = make_engine_with_config(provider, config, ToolRegistry::new(), &std::env::temp_dir());

    // Non-blocking: must simply return without panicking or propagating.
    engine.run_session_start_hooks("startup").await;
}

// ---------------------------------------------------------------------------
// post_tool_use / post_tool_use_failure dispatch
// ---------------------------------------------------------------------------

fn tool_turn_then_text(tool_name: &str) -> Vec<Vec<LlmEvent>> {
    vec![
        vec![
            tool_use_event("call-1", tool_name, json!({})),
            done_event(StopReason::ToolUse, 80, 30),
        ],
        final_text_turn("done"),
    ]
}

#[tokio::test]
async fn failed_tool_runs_only_post_tool_use_failure() {
    let dir = tempfile::tempdir().unwrap();
    let failure_marker = dir.path().join("failure.txt");
    let post_marker = dir.path().join("post.txt");
    let mut config = test_config();
    config.hooks.post_tool_use = vec![hook_for_tools(
        "post",
        &["fail_tool"],
        &write_literal_marker(&post_marker, "post"),
    )];
    config.hooks.post_tool_use_failure = vec![hook_for_tools(
        "failure",
        &["fail_tool"],
        &write_literal_marker(&failure_marker, "failure"),
    )];
    let provider = Arc::new(RecordingProvider::new(tool_turn_then_text("fail_tool")));
    let mut registry = ToolRegistry::new();
    registry.register(Box::new(MockTool::new("fail_tool", "boom", true)));
    let mut engine = make_engine_with_config(provider, config, registry, dir.path());

    engine.run("run it", "m1").await.expect("run should complete");

    assert_eq!(read_marker(&failure_marker).as_deref(), Some("failure"));
    assert!(
        read_marker(&post_marker).is_none(),
        "post_tool_use must not run for a failed tool"
    );
}

#[tokio::test]
async fn successful_tool_runs_only_post_tool_use() {
    let dir = tempfile::tempdir().unwrap();
    let failure_marker = dir.path().join("failure.txt");
    let post_marker = dir.path().join("post.txt");
    let mut config = test_config();
    config.hooks.post_tool_use = vec![hook_for_tools(
        "post",
        &["ok_tool"],
        &write_literal_marker(&post_marker, "post"),
    )];
    config.hooks.post_tool_use_failure = vec![hook_for_tools(
        "failure",
        &["ok_tool"],
        &write_literal_marker(&failure_marker, "failure"),
    )];
    let provider = Arc::new(RecordingProvider::new(tool_turn_then_text("ok_tool")));
    let mut registry = ToolRegistry::new();
    registry.register(Box::new(MockTool::new("ok_tool", "fine", false)));
    let mut engine = make_engine_with_config(provider, config, registry, dir.path());

    engine.run("run it", "m1").await.expect("run should complete");

    assert_eq!(read_marker(&post_marker).as_deref(), Some("post"));
    assert!(
        read_marker(&failure_marker).is_none(),
        "post_tool_use_failure must not run for a successful tool"
    );
}

// ---------------------------------------------------------------------------
// permission_request (protocol approval path)
// ---------------------------------------------------------------------------

fn exec_tool_engine(
    provider: Arc<RecordingProvider>,
    config: aion_config::config::Config,
) -> (AgentEngine, Arc<RecordingEmitter>, Arc<ToolApprovalManager>) {
    let mut registry = ToolRegistry::new();
    registry.register(Box::new(ExecMockTool::new("exec_tool", "exec-output")));
    let emitter = Arc::new(RecordingEmitter::default());
    let approval_manager = Arc::new(ToolApprovalManager::new());
    let mut engine = make_engine_with_config(provider, config, registry, &std::env::temp_dir());
    engine.set_approval_manager(approval_manager.clone());
    engine.set_protocol_writer(emitter.clone());
    (engine, emitter, approval_manager)
}

#[tokio::test]
async fn permission_request_hook_denies_before_approval_request() {
    let mut config = test_config();
    config.tools.auto_approve = false;
    config.hooks.permission_request = vec![hook_for_tools("deny-exec", &["exec_tool"], "exit 1")];
    let provider = Arc::new(RecordingProvider::new(tool_turn_then_text("exec_tool")));
    let (mut engine, emitter, _approval) = exec_tool_engine(provider.clone(), config);

    let result = engine.run("go", "m1").await.expect("run should complete after denial");
    assert_eq!(result.text, "done");

    let events = emitter.events();
    let types = event_types(&events);
    assert!(
        !types.iter().any(|t| t == "tool_request"),
        "hook denial must happen before ToolRequest, got: {types:?}"
    );
    assert!(
        !types.iter().any(|t| t == "tool_running"),
        "tool must not run after hook denial, got: {types:?}"
    );
    let cancelled = events
        .iter()
        .find(|e| e["type"] == "tool_cancelled")
        .expect("ToolCancelled must be emitted");
    assert_eq!(cancelled["call_id"], "call-1");
    let reason = cancelled["reason"].as_str().unwrap_or_default();
    assert!(
        reason.contains("Blocked by hook 'deny-exec'"),
        "reason should carry hook output, got: {reason}"
    );

    let requests = provider.requests();
    assert_eq!(requests.len(), 2);
    let denied_result = requests[1]
        .messages
        .iter()
        .flat_map(|m| m.content.iter())
        .find_map(|block| match block {
            ContentBlock::ToolResult { content, is_error, .. } if *is_error => Some(content.clone()),
            _ => None,
        })
        .expect("error tool result must be sent back to the model");
    assert!(denied_result.starts_with("Tool denied: Blocked by hook 'deny-exec'"));
}

#[tokio::test]
async fn permission_request_hook_skipped_when_auto_approved() {
    let mut config = test_config();
    config.tools.auto_approve = true;
    config.hooks.permission_request = vec![hook_for_tools("deny-exec", &["exec_tool"], "exit 1")];
    let provider = Arc::new(RecordingProvider::new(tool_turn_then_text("exec_tool")));
    let (mut engine, emitter, _approval) = exec_tool_engine(provider.clone(), config);

    let result = engine.run("go", "m1").await.expect("run should complete");
    assert_eq!(result.text, "done");

    let events = emitter.events();
    let types = event_types(&events);
    assert!(
        !types.iter().any(|t| t == "tool_cancelled"),
        "auto-approve must skip permission hooks: {types:?}"
    );
    assert!(
        types.iter().any(|t| t == "tool_running"),
        "tool should run under auto-approve: {types:?}"
    );
    assert!(request_contains_text(&provider.requests()[1], "exec-output"));
}

#[tokio::test]
async fn permission_request_hook_skipped_for_allow_listed_tool() {
    let mut config = test_config();
    config.tools.auto_approve = false;
    config.tools.allow_list = vec!["exec_tool".to_string()];
    config.hooks.permission_request = vec![hook_for_tools("deny-exec", &["exec_tool"], "exit 1")];
    let provider = Arc::new(RecordingProvider::new(tool_turn_then_text("exec_tool")));
    let (mut engine, emitter, _approval) = exec_tool_engine(provider.clone(), config);

    let result = engine.run("go", "m1").await.expect("run should complete");
    assert_eq!(result.text, "done");

    let types = event_types(&emitter.events());
    assert!(
        !types.iter().any(|t| t == "tool_cancelled"),
        "allow-listed tool must skip permission hooks: {types:?}"
    );
    assert!(types.iter().any(|t| t == "tool_running"));
}

#[tokio::test]
async fn permission_request_hook_allowing_proceeds_to_approval_request() {
    let mut config = test_config();
    config.tools.auto_approve = false;
    config.hooks.permission_request = vec![hook_for_tools("allow-exec", &["exec_tool"], "exit 0")];
    let provider = Arc::new(RecordingProvider::new(tool_turn_then_text("exec_tool")));
    let (mut engine, emitter, approval_manager) = exec_tool_engine(provider.clone(), config);

    // The hook allows, so the normal approval request must be emitted; a
    // background task keeps resolving the pending call id until the run ends
    // (resolving before the entry exists is a harmless no-op).
    let done = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let am = approval_manager.clone();
    let done_flag = done.clone();
    tokio::spawn(async move {
        while !done_flag.load(std::sync::atomic::Ordering::Relaxed) {
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
            am.resolve("call-1", ToolApprovalResult::Approved);
        }
    });

    let result = engine.run("go", "m1").await.expect("run should complete");
    done.store(true, std::sync::atomic::Ordering::Relaxed);
    assert_eq!(result.text, "done");
    let types = event_types(&emitter.events());
    assert!(
        types.iter().any(|t| t == "tool_request"),
        "approval must still be requested: {types:?}"
    );
    assert!(!types.iter().any(|t| t == "tool_cancelled"));
}

// ---------------------------------------------------------------------------
// subagent_start / subagent_stop (foreground spawner + inherited tool hooks)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn foreground_subagent_emits_start_and_stop_hooks_with_env() {
    let dir = tempfile::tempdir().unwrap();
    let start_marker = dir.path().join("subagent-start.txt");
    let stop_marker = dir.path().join("subagent-stop.txt");
    let mut config = test_config();
    config.hooks.subagent_start = vec![hook(
        "sub-start",
        &write_env_pair_marker(&start_marker, "SUBAGENT_NAME", "SUBAGENT_MODE"),
    )];
    config.hooks.subagent_stop = vec![hook(
        "sub-stop",
        &write_env_pair_marker(&stop_marker, "SUBAGENT_STATUS", "SUBAGENT_TURNS"),
    )];
    let provider = Arc::new(RecordingProvider::new(vec![final_text_turn("sub done")]));
    let spawner = AgentSpawner::new(provider, config, dir.path().to_path_buf(), ToolPolicy::Unrestricted);

    let result = spawner
        .spawn_one(SubAgentConfig {
            name: "worker".to_string(),
            prompt: "do work".to_string(),
            max_turns: 5,
            max_tokens: 512,
            system_prompt: None,
        })
        .await;
    assert!(!result.is_error, "unexpected error: {}", result.text);
    assert_eq!(result.text, "sub done");

    assert_eq!(read_marker(&start_marker).as_deref(), Some("worker foreground"));
    assert_eq!(read_marker(&stop_marker).as_deref(), Some("completed 1"));
}

#[tokio::test]
async fn subagent_inherits_parent_tool_hooks() {
    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().join("read-me.txt");
    std::fs::write(&target, "file content").unwrap();
    let post_marker = dir.path().join("child-post.txt");

    let mut config = test_config();
    config.hooks.post_tool_use = vec![hook_for_tools(
        "fmt",
        &["Read"],
        &write_literal_marker(&post_marker, "formatted"),
    )];
    let provider = Arc::new(RecordingProvider::new(vec![
        vec![
            tool_use_event("call-read", "Read", json!({ "file_path": target.to_string_lossy() })),
            done_event(StopReason::ToolUse, 50, 20),
        ],
        final_text_turn("read ok"),
    ]));
    let spawner = AgentSpawner::new(provider, config, dir.path().to_path_buf(), ToolPolicy::Unrestricted);

    let result = spawner
        .spawn_one(SubAgentConfig {
            name: "reader".to_string(),
            prompt: "read file".to_string(),
            max_turns: 5,
            max_tokens: 512,
            system_prompt: None,
        })
        .await;
    assert!(!result.is_error, "unexpected error: {}", result.text);
    assert_eq!(read_marker(&post_marker).as_deref(), Some("formatted"));
}
