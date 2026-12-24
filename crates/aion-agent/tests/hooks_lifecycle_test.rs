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
use aion_tools::task_board::{TaskBoard, TaskCreateTool, TaskListTool, TaskUpdateTool};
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
        // Shell startup and large-output hooks can exceed a few seconds on a
        // loaded Windows host; success is immediate so a generous bound does
        // not slow passing runs.
        timeout_ms: 30_000,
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

fn write_env_list_marker(path: &Path, vars: &[&str]) -> String {
    let p = path.display();
    match default_shell().kind {
        ShellKind::PowerShell => {
            let joined = vars
                .iter()
                .map(|var| format!("$env:{var}"))
                .collect::<Vec<_>>()
                .join("|");
            format!("Set-Content -Path '{p}' -Value \"{joined}\"")
        }
        ShellKind::Cmd => {
            let joined = vars.iter().map(|var| format!("%{var}%")).collect::<Vec<_>>().join("|");
            format!("echo {joined}>\"{p}\"")
        }
        _ => {
            let joined = vars.iter().map(|var| format!("${var}")).collect::<Vec<_>>().join("|");
            format!("printf '%s' \"{joined}\" > '{p}'")
        }
    }
}

fn append_literal_command(path: &Path, text: &str) -> String {
    let p = path.display();
    match default_shell().kind {
        ShellKind::PowerShell => format!("Add-Content -Path '{p}' -Value '{text}'"),
        ShellKind::Cmd => format!("echo {text}>>\"{p}\""),
        _ => format!("printf '%s\\n' '{text}' >> '{p}'"),
    }
}

fn marker_or_panic(path: &Path, label: &str) -> String {
    read_marker(path).unwrap_or_else(|| panic!("{label}: marker {} was not written", path.display()))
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
        ..hook("slow", "sleep 2")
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

#[tokio::test]
async fn pre_tool_use_hook_receives_exec_command_cmd_variable() {
    let dir = tempfile::tempdir().unwrap();
    let marker = dir.path().join("exec-cmd.txt");
    let mut config = test_config();
    config.hooks.pre_tool_use = vec![hook_for_tools(
        "audit-exec",
        &["ExecCommand"],
        &write_env_marker(&marker, "TOOL_INPUT_COMMAND"),
    )];
    let provider = Arc::new(RecordingProvider::new(vec![
        vec![
            tool_use_event("call-exec", "ExecCommand", json!({ "cmd": "echo p1069-probe" })),
            done_event(StopReason::ToolUse, 80, 30),
        ],
        final_text_turn("done"),
    ]));
    let mut registry = ToolRegistry::new();
    registry.register(Box::new(MockTool::new("ExecCommand", "exec-ok", false)));
    let mut engine = make_engine_with_config(provider, config, registry, dir.path());

    engine.run("run it", "m1").await.expect("run should complete");

    assert_eq!(read_marker(&marker).as_deref(), Some("echo p1069-probe"));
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
            agent_type: None,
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
            agent_type: None,
        })
        .await;
    assert!(!result.is_error, "unexpected error: {}", result.text);
    assert_eq!(read_marker(&post_marker).as_deref(), Some("formatted"));
}

// ---------------------------------------------------------------------------
// turn_end / session_end
// ---------------------------------------------------------------------------

#[tokio::test]
async fn turn_end_runs_on_natural_completion_with_status_and_turns() {
    let dir = tempfile::tempdir().unwrap();
    let completed_marker = dir.path().join("turn-completed.txt");
    let failed_marker = dir.path().join("turn-failed.txt");
    let mut config = test_config();
    config.hooks.turn_end = vec![
        hook_with_matcher(
            "on-completed",
            "completed",
            &write_env_pair_marker(&completed_marker, "TURN_STATUS", "TURN_TURNS"),
        ),
        hook_with_matcher("on-failed", "failed", &write_env_marker(&failed_marker, "TURN_STATUS")),
    ];
    let provider = Arc::new(RecordingProvider::new(vec![final_text_turn("ok")]));
    let mut engine = make_engine_with_config(provider, config, ToolRegistry::new(), dir.path());

    let result = engine.run("hello", "m1").await.expect("run should complete");
    assert_eq!(result.text, "ok");

    assert_eq!(read_marker(&completed_marker).as_deref(), Some("completed 1"));
    assert!(
        read_marker(&failed_marker).is_none(),
        "matcher=failed hook must not run for a completed turn"
    );
}

#[tokio::test]
async fn turn_end_not_fired_when_user_prompt_is_blocked() {
    let dir = tempfile::tempdir().unwrap();
    let marker = dir.path().join("turn-end.txt");
    let mut config = test_config();
    config.hooks.user_prompt_submit = vec![hook("guard", "exit 1")];
    config.hooks.turn_end = vec![hook("end", &write_env_marker(&marker, "TURN_STATUS"))];
    let provider = Arc::new(RecordingProvider::new(vec![]));
    let mut engine = make_engine_with_config(provider, config, ToolRegistry::new(), dir.path());

    let err = engine.run("hello", "m1").await.expect_err("blocked prompt must fail");
    assert!(matches!(err, AgentError::UserPromptBlocked { .. }));
    assert!(
        read_marker(&marker).is_none(),
        "a blocked prompt never starts a turn and must not fire turn_end"
    );
}

#[tokio::test]
async fn turn_end_reports_interrupted_status_for_cancelled_run() {
    let dir = tempfile::tempdir().unwrap();
    let marker = dir.path().join("turn-interrupted.txt");
    let mut config = test_config();
    config.hooks.turn_end = vec![hook_with_matcher(
        "on-interrupted",
        "interrupted",
        &write_env_marker(&marker, "TURN_STATUS"),
    )];
    let provider = Arc::new(RecordingProvider::new(vec![]));
    let mut engine = make_engine_with_config(provider, config, ToolRegistry::new(), dir.path());
    let cancel = Arc::new(aion_agent::cancel::CancelFlag::new());
    cancel.cancel();
    engine.set_cancel_flag(Arc::clone(&cancel));

    let err = engine.run("hello", "m1").await.expect_err("cancelled run must fail");
    assert!(matches!(err, AgentError::Interrupted));
    assert_eq!(read_marker(&marker).as_deref(), Some("interrupted"));
}

#[tokio::test]
async fn turn_end_reports_failed_status_on_provider_error() {
    use tokio::sync::mpsc;

    struct FailingProvider;
    #[async_trait]
    impl LlmProvider for FailingProvider {
        async fn stream(&self, _: &LlmRequest) -> Result<mpsc::Receiver<LlmEvent>, ProviderError> {
            Err(ProviderError::Connection("intentional test failure".to_owned()))
        }
    }

    let dir = tempfile::tempdir().unwrap();
    let marker = dir.path().join("turn-failed.txt");
    let mut config = test_config();
    config.hooks.turn_end = vec![hook_with_matcher(
        "on-failed",
        "failed",
        &write_env_marker(&marker, "TURN_STATUS"),
    )];
    let provider: Arc<dyn LlmProvider> = Arc::new(FailingProvider);
    let mut engine = make_engine_with_config(provider, config, ToolRegistry::new(), dir.path());

    let err = engine
        .run("hello", "m1")
        .await
        .expect_err("provider error must fail the run");
    assert!(!matches!(err, AgentError::Interrupted), "{err:?}");
    assert_eq!(read_marker(&marker).as_deref(), Some("failed"));
}

#[tokio::test]
async fn session_end_runs_with_reason_and_respects_matcher() {
    let dir = tempfile::tempdir().unwrap();
    let exit_marker = dir.path().join("exit.txt");
    let clear_marker = dir.path().join("clear.txt");
    let mut config = test_config();
    config.hooks.session_end = vec![
        hook_with_matcher("on-exit", "exit", &write_env_marker(&exit_marker, "SESSION_END_REASON")),
        hook_with_matcher(
            "on-clear",
            "clear",
            &write_env_marker(&clear_marker, "SESSION_END_REASON"),
        ),
    ];
    let provider = Arc::new(RecordingProvider::new(vec![]));
    let engine = make_engine_with_config(provider, config, ToolRegistry::new(), dir.path());

    engine.run_session_end_hooks("exit").await;
    assert_eq!(read_marker(&exit_marker).as_deref(), Some("exit"));
    assert!(read_marker(&clear_marker).is_none(), "matcher must filter session_end");
}

#[tokio::test]
async fn session_end_is_bounded_by_grace_window() {
    let dir = tempfile::tempdir().unwrap();
    let mut config = test_config();
    config.hooks.session_end = vec![HookDef {
        timeout_ms: 20_000,
        ..hook(
            "slow",
            if cfg!(windows) {
                "Start-Sleep -Seconds 20"
            } else {
                "sleep 20"
            },
        )
    }];
    let provider = Arc::new(RecordingProvider::new(vec![]));
    let engine = make_engine_with_config(provider, config, ToolRegistry::new(), dir.path());

    let started = std::time::Instant::now();
    tokio::time::timeout(std::time::Duration::from_secs(6), engine.run_session_end_hooks("exit"))
        .await
        .expect("session_end must return within the grace window");
    let elapsed = started.elapsed();
    assert!(
        elapsed >= std::time::Duration::from_millis(2500) && elapsed < std::time::Duration::from_secs(6),
        "expected bounded wait near the grace window, took {elapsed:?}"
    );
}

// ---------------------------------------------------------------------------
// post_tool_use stdout injection
// ---------------------------------------------------------------------------

#[tokio::test]
async fn post_tool_use_stdout_is_injected_into_next_request_without_changing_tool_result() {
    let dir = tempfile::tempdir().unwrap();
    let mut config = test_config();
    config.hooks.post_tool_use = vec![hook_for_tools("ctx", &["ok_tool"], &echo_command("post-note"))];
    let provider = Arc::new(RecordingProvider::new(tool_turn_then_text("ok_tool")));
    let mut registry = ToolRegistry::new();
    registry.register(Box::new(MockTool::new("ok_tool", "fine", false)));
    let mut engine = make_engine_with_config(provider.clone(), config, registry, dir.path());

    engine.run("run it", "m1").await.expect("run should complete");

    let requests = provider.requests();
    assert_eq!(requests.len(), 2);
    assert!(
        request_contains_text(&requests[1], "[hook:ctx] post-note"),
        "hook stdout must be injected as follow-up context"
    );
    let tool_results: Vec<&str> = requests[1]
        .messages
        .iter()
        .flat_map(|message| message.content.iter())
        .filter_map(|block| match block {
            ContentBlock::ToolResult { content, .. } => Some(content.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(tool_results, vec!["fine"], "tool result content must stay unchanged");
}

#[tokio::test]
async fn post_tool_use_failure_stdout_is_not_injected() {
    let dir = tempfile::tempdir().unwrap();
    let mut config = test_config();
    config.hooks.post_tool_use_failure = vec![hook_for_tools(
        "fail-ctx",
        &["fail_tool"],
        &echo_command("failure-note"),
    )];
    let provider = Arc::new(RecordingProvider::new(tool_turn_then_text("fail_tool")));
    let mut registry = ToolRegistry::new();
    registry.register(Box::new(MockTool::new("fail_tool", "boom", true)));
    let mut engine = make_engine_with_config(provider.clone(), config, registry, dir.path());

    engine.run("run it", "m1").await.expect("run should complete");

    let requests = provider.requests();
    assert_eq!(requests.len(), 2);
    assert!(
        !request_contains_text(&requests[1], "failure-note"),
        "post_tool_use_failure stdout must not be injected"
    );
}

#[tokio::test]
async fn post_tool_use_without_stdout_injects_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let marker = dir.path().join("post-marker.txt");
    let mut config = test_config();
    config.hooks.post_tool_use = vec![hook_for_tools(
        "quiet",
        &["ok_tool"],
        &write_literal_marker(&marker, "seen"),
    )];
    let provider = Arc::new(RecordingProvider::new(tool_turn_then_text("ok_tool")));
    let mut registry = ToolRegistry::new();
    registry.register(Box::new(MockTool::new("ok_tool", "fine", false)));
    let mut engine = make_engine_with_config(provider.clone(), config, registry, dir.path());

    engine.run("run it", "m1").await.expect("run should complete");

    assert_eq!(read_marker(&marker).as_deref(), Some("seen"));
    let requests = provider.requests();
    assert!(
        !request_contains_text(&requests[1], "[hook:quiet]"),
        "empty stdout must not inject an empty context block"
    );
}

#[tokio::test]
async fn post_tool_use_stdout_injection_is_truncated_to_64k() {
    let dir = tempfile::tempdir().unwrap();
    let big_command = match default_shell().kind {
        ShellKind::PowerShell => "Write-Output ('y' * 70000)".to_string(),
        ShellKind::Cmd => "powershell -NoProfile -Command \"Write-Output ('y' * 70000)\"".to_string(),
        _ => "head -c 70000 /dev/zero | tr '\\0' 'y'".to_string(),
    };
    let mut config = test_config();
    config.hooks.post_tool_use = vec![hook_for_tools("big", &["ok_tool"], &big_command)];
    let provider = Arc::new(RecordingProvider::new(tool_turn_then_text("ok_tool")));
    let mut registry = ToolRegistry::new();
    registry.register(Box::new(MockTool::new("ok_tool", "fine", false)));
    let mut engine = make_engine_with_config(provider.clone(), config, registry, dir.path());

    engine.run("run it", "m1").await.expect("run should complete");

    let requests = provider.requests();
    let injected = requests[1]
        .messages
        .iter()
        .flat_map(|message| message.content.iter())
        .filter_map(|block| match block {
            ContentBlock::Text { text } if text.starts_with("[hook:big]") => Some(text.clone()),
            _ => None,
        })
        .next()
        .expect("injected hook context block");
    assert!(
        injected.len() <= aion_config::hooks::MAX_HOOK_TEXT_BYTES,
        "injected length {}",
        injected.len()
    );
    assert!(injected.ends_with("...[truncated]"));
}

// ---------------------------------------------------------------------------
// hook observability through OutputSink
// ---------------------------------------------------------------------------

#[derive(Default)]
struct HookCapturingSink {
    hook_events: Mutex<Vec<aion_agent::output::HookEventInfo>>,
}

impl OutputSink for HookCapturingSink {
    fn emit_text_delta(&self, _: &str, _: &str) {}
    fn emit_thinking(&self, _: &str, _: &str) {}
    fn emit_tool_call(&self, _: &str, _: &str, _: &str) {}
    fn emit_tool_result(&self, _: &str, _: &str, _: bool, _: &str) {}
    fn emit_stream_start(&self, _: &str) {}
    fn emit_stream_end(&self, _: &str, _: usize, _: u64, _: u64, _: u64, _: u64) {}
    fn emit_error(&self, _: &str) {}
    fn emit_info(&self, _: &str) {}
    fn emit_hook_event(&self, event: &aion_agent::output::HookEventInfo) {
        self.hook_events.lock().unwrap().push(event.clone());
    }
}

#[tokio::test]
async fn hook_runs_emit_metadata_only_hook_events_to_output_sink() {
    use aion_protocol::events::{HookEventAction, HookEventLevel};

    let dir = tempfile::tempdir().unwrap();
    let mut config = test_config();
    config.hooks.turn_end = vec![hook("end", &echo_command("secret-hook-output"))];
    config.hooks.post_tool_use = vec![hook_for_tools("post", &["ok_tool"], &echo_command("secret-tool-hook"))];
    let provider = Arc::new(RecordingProvider::new(tool_turn_then_text("ok_tool")));
    let mut registry = ToolRegistry::new();
    registry.register(Box::new(MockTool::new("ok_tool", "fine", false)));
    let sink = Arc::new(HookCapturingSink::default());
    let mut engine = AgentEngine::new_with_provider(provider, config, registry, sink.clone(), dir.path().to_path_buf());

    engine.run("run it", "m1").await.expect("run should complete");

    let events = sink.hook_events.lock().unwrap().clone();
    assert_eq!(events.len(), 2, "{events:?}");
    assert_eq!(events[0].event, "post_tool_use");
    assert_eq!(events[0].hook, "post");
    assert_eq!(events[0].action, HookEventAction::Ran);
    assert_eq!(events[0].level, HookEventLevel::Info);
    assert_eq!(events[0].tool.as_deref(), Some("ok_tool"));
    assert_eq!(events[1].event, "turn_end");
    assert_eq!(events[1].hook, "end");
    assert_eq!(events[1].action, HookEventAction::Ran);
    assert!(events[1].tool.is_none());
    let debug = format!("{events:?}");
    assert!(!debug.contains("secret-hook-output"));
    assert!(!debug.contains("secret-tool-hook"));
}

// ---------------------------------------------------------------------------
// permission_denied (approval path, hook deny, pre_tool_use block)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn permission_denied_fires_for_approval_denied() {
    let dir = tempfile::tempdir().unwrap();
    let marker = dir.path().join("permission-denied-approval.txt");
    let mut config = test_config();
    config.tools.auto_approve = false;
    config.hooks.permission_denied = vec![hook(
        "pd",
        &write_env_list_marker(
            &marker,
            &[
                "TOOL_NAME",
                "PERMISSION_CATEGORY",
                "PERMISSION_DENIED_SOURCE",
                "PERMISSION_DENIED_REASON",
            ],
        ),
    )];
    let provider = Arc::new(RecordingProvider::new(tool_turn_then_text("exec_tool")));
    let (mut engine, emitter, approval_manager) = exec_tool_engine(provider.clone(), config);
    let done = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let am = approval_manager.clone();
    let flag = done.clone();
    tokio::spawn(async move {
        while !flag.load(std::sync::atomic::Ordering::Relaxed) {
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
            am.resolve(
                "call-1",
                ToolApprovalResult::Denied {
                    reason: "not today".to_string(),
                },
            );
        }
    });

    let result = engine.run("go", "m1").await.expect("run should complete after denial");
    done.store(true, std::sync::atomic::Ordering::Relaxed);
    assert_eq!(result.text, "done");
    let written = marker_or_panic(&marker, "permission_denied approval");
    assert_eq!(written, "exec_tool|exec|approval|not today");
    assert!(
        request_contains_text(&provider.requests()[1], "not today"),
        "denial result must still reach the model"
    );
    let types = event_types(&emitter.events());
    assert!(types.iter().any(|t| t == "tool_cancelled"));
    assert!(!types.iter().any(|t| t == "tool_running"));
}

#[tokio::test]
async fn permission_denied_fires_for_permission_request_hook_deny_on_approval_path() {
    let dir = tempfile::tempdir().unwrap();
    let marker = dir.path().join("permission-denied-hook.txt");
    let mut config = test_config();
    config.tools.auto_approve = false;
    config.hooks.permission_request = vec![hook_for_tools("deny-exec", &["exec_tool"], "exit 1")];
    config.hooks.permission_denied = vec![hook(
        "pd",
        &write_env_list_marker(
            &marker,
            &["TOOL_NAME", "PERMISSION_DENIED_SOURCE", "PERMISSION_DENIED_REASON"],
        ),
    )];
    let provider = Arc::new(RecordingProvider::new(tool_turn_then_text("exec_tool")));
    let (mut engine, _emitter, _approval) = exec_tool_engine(provider.clone(), config);

    let result = engine
        .run("go", "m1")
        .await
        .expect("run should complete after hook denial");
    assert_eq!(result.text, "done");
    let written = marker_or_panic(&marker, "permission_denied hook deny");
    let parts: Vec<&str> = written.split('|').collect();
    assert_eq!(parts[0], "exec_tool");
    assert_eq!(parts[1], "permission_request_hook");
    assert!(parts[2].contains("Blocked by hook 'deny-exec'"), "{written}");
    let model_text = provider.requests()[1]
        .messages
        .iter()
        .flat_map(|message| message.content.iter())
        .filter_map(|block| match block {
            ContentBlock::ToolResult { content, .. } => Some(content.clone()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n");
    assert!(model_text.contains("Blocked by hook 'deny-exec'"), "{model_text}");
}

#[tokio::test]
async fn permission_denied_fires_for_pre_tool_use_hook_block() {
    let dir = tempfile::tempdir().unwrap();
    let marker = dir.path().join("permission-denied-pre.txt");
    let mut config = test_config();
    config.hooks.pre_tool_use = vec![hook_for_tools("block-it", &["ok_tool"], "exit 1")];
    config.hooks.permission_denied = vec![
        hook(
            "pd",
            &write_env_list_marker(
                &marker,
                &["TOOL_NAME", "PERMISSION_DENIED_SOURCE", "PERMISSION_DENIED_REASON"],
            ),
        ),
        hook("noisy", &echo_command("permission-denied-stdout-leak")),
    ];
    let provider = Arc::new(RecordingProvider::new(tool_turn_then_text("ok_tool")));
    let mut registry = ToolRegistry::new();
    registry.register(Box::new(MockTool::new("ok_tool", "tool-should-not-run", false)));
    let mut engine = make_engine_with_config(provider.clone(), config, registry, dir.path());

    let result = engine.run("go", "m1").await.expect("run should complete after block");
    assert_eq!(result.text, "done");
    let written = marker_or_panic(&marker, "permission_denied pre_tool_use block");
    let parts: Vec<&str> = written.split('|').collect();
    assert_eq!(parts[0], "ok_tool");
    assert_eq!(parts[1], "pre_tool_use_hook");
    assert!(parts[2].contains("blocked execution"), "{written}");
    let request = &provider.requests()[1];
    assert!(request_contains_text(request, "Blocked by hook"));
    assert!(!request_contains_text(request, "tool-should-not-run"));
    assert!(
        !request_contains_text(request, "permission-denied-stdout-leak"),
        "permission_denied hook stdout must not be injected"
    );
}

#[tokio::test]
async fn permission_denied_not_fired_for_approved_or_auto_approve() {
    let dir = tempfile::tempdir().unwrap();
    let approved_marker = dir.path().join("pd-approved.txt");

    // Auto-approve path: no approval and no denial.
    let mut auto_config = test_config();
    auto_config.hooks.permission_denied = vec![hook("pd", &write_env_list_marker(&approved_marker, &["TOOL_NAME"]))];
    let provider = Arc::new(RecordingProvider::new(tool_turn_then_text("ok_tool")));
    let mut registry = ToolRegistry::new();
    registry.register(Box::new(MockTool::new("ok_tool", "fine", false)));
    let mut auto_engine = make_engine_with_config(provider, auto_config, registry, dir.path());
    auto_engine.run("go", "m-auto").await.unwrap();
    assert!(
        read_marker(&approved_marker).is_none(),
        "auto-approve must not fire permission_denied"
    );

    // Explicit approval granted: no denial.
    let mut config = test_config();
    config.tools.auto_approve = false;
    config.hooks.permission_denied = vec![hook("pd", &write_env_list_marker(&approved_marker, &["TOOL_NAME"]))];
    let provider = Arc::new(RecordingProvider::new(tool_turn_then_text("exec_tool")));
    let (mut engine, _emitter, approval_manager) = exec_tool_engine(provider, config);
    let done = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let am = approval_manager.clone();
    let flag = done.clone();
    tokio::spawn(async move {
        while !flag.load(std::sync::atomic::Ordering::Relaxed) {
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
            am.resolve("call-1", ToolApprovalResult::Approved);
        }
    });
    engine.run("go", "m-approved").await.unwrap();
    done.store(true, std::sync::atomic::Ordering::Relaxed);
    assert!(
        read_marker(&approved_marker).is_none(),
        "approved call must not fire permission_denied"
    );
}

#[tokio::test]
async fn permission_denied_hook_failure_does_not_change_denial() {
    let mut config = test_config();
    config.tools.auto_approve = false;
    config.hooks.permission_denied = vec![hook("fails", "exit 1")];
    let provider = Arc::new(RecordingProvider::new(tool_turn_then_text("exec_tool")));
    let (mut engine, emitter, approval_manager) = exec_tool_engine(provider.clone(), config);
    let done = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let am = approval_manager.clone();
    let flag = done.clone();
    tokio::spawn(async move {
        while !flag.load(std::sync::atomic::Ordering::Relaxed) {
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
            am.resolve(
                "call-1",
                ToolApprovalResult::Denied {
                    reason: "denied regardless".to_string(),
                },
            );
        }
    });

    let result = engine.run("go", "m-pd-fail").await.expect("run should still complete");
    done.store(true, std::sync::atomic::Ordering::Relaxed);
    assert_eq!(result.text, "done");
    assert!(request_contains_text(&provider.requests()[1], "denied regardless"));
    assert!(!event_types(&emitter.events()).iter().any(|t| t == "tool_running"));
}

// ---------------------------------------------------------------------------
// task_created / task_completed (solo task-board tools)
// ---------------------------------------------------------------------------

fn task_board_registry(board: Arc<Mutex<TaskBoard>>) -> ToolRegistry {
    let mut registry = ToolRegistry::new();
    registry.register(Box::new(TaskCreateTool::new(Arc::clone(&board))));
    registry.register(Box::new(TaskUpdateTool::new(Arc::clone(&board))));
    registry.register(Box::new(TaskListTool::new(board)));
    registry
}

fn task_turn_then_text(id: &str, name: &str, input: Value) -> Vec<Vec<LlmEvent>> {
    vec![
        vec![tool_use_event(id, name, input), done_event(StopReason::ToolUse, 80, 30)],
        final_text_turn("done"),
    ]
}

#[tokio::test]
async fn task_created_fires_after_task_create_success_and_after_post_tool_use() {
    let dir = tempfile::tempdir().unwrap();
    let marker = dir.path().join("task-created.txt");
    let order_marker = dir.path().join("task-order.txt");
    let board = Arc::new(Mutex::new(TaskBoard::new()));
    let mut config = test_config();
    config.hooks.post_tool_use = vec![hook_for_tools(
        "post",
        &["TaskCreate"],
        &append_literal_command(&order_marker, "post_tool_use"),
    )];
    config.hooks.task_created = vec![
        hook(
            "created",
            &write_env_list_marker(
                &marker,
                &[
                    "TASK_ID",
                    "TASK_STATUS",
                    "TASK_SUBJECT",
                    "TASK_OWNER",
                    "TASK_BLOCKED",
                    "TASK_BLOCKED_BY",
                ],
            ),
        ),
        hook("order", &append_literal_command(&order_marker, "task_created")),
    ];
    let provider = Arc::new(RecordingProvider::new(task_turn_then_text(
        "call-task",
        "TaskCreate",
        json!({ "subject": "ship docs", "owner": "alice" }),
    )));
    let mut engine = make_engine_with_config(provider, config, task_board_registry(Arc::clone(&board)), dir.path());

    let result = engine.run("create a task", "m-task-create").await.unwrap();
    assert_eq!(result.text, "done");
    let written = marker_or_panic(&marker, "task_created");
    let parts: Vec<&str> = written.split('|').collect();
    assert_eq!(parts.len(), 6, "{written}");
    assert_eq!(parts[0], "t1");
    assert_eq!(parts[1], "pending");
    assert_eq!(parts[2], "ship docs");
    assert_eq!(parts[3], "alice");
    assert_eq!(parts[4], "false");
    assert_eq!(parts[5], "", "empty blocked_by");
    let order = marker_or_panic(&order_marker, "task order");
    let lines: Vec<&str> = order.lines().map(str::trim).filter(|l| !l.is_empty()).collect();
    assert_eq!(lines, vec!["post_tool_use", "task_created"]);
    assert_eq!(board.lock().unwrap().tasks().len(), 1);
}

#[tokio::test]
async fn task_completed_fires_when_task_update_completed() {
    let dir = tempfile::tempdir().unwrap();
    let marker = dir.path().join("task-completed.txt");
    let board = Arc::new(Mutex::new(TaskBoard::new()));
    board
        .lock()
        .unwrap()
        .create("ship docs", None, Some("alice"), &[], None)
        .unwrap();
    let mut config = test_config();
    config.hooks.task_completed = vec![hook(
        "completed",
        &write_env_list_marker(&marker, &["TASK_ID", "TASK_STATUS", "TASK_SUBJECT", "TASK_OWNER"]),
    )];
    let provider = Arc::new(RecordingProvider::new(task_turn_then_text(
        "call-update",
        "TaskUpdate",
        json!({ "task_id": "t1", "status": "completed" }),
    )));
    let mut engine = make_engine_with_config(provider, config, task_board_registry(Arc::clone(&board)), dir.path());

    let result = engine.run("complete it", "m-task-complete").await.unwrap();
    assert_eq!(result.text, "done");
    let written = marker_or_panic(&marker, "task_completed");
    assert_eq!(written, "t1|completed|ship docs|alice");
}

#[tokio::test]
async fn task_completed_not_fired_for_pending_in_progress_deleted() {
    for status in ["pending", "in_progress", "deleted"] {
        let dir = tempfile::tempdir().unwrap();
        let marker = dir.path().join("task-completed-no.txt");
        let board = Arc::new(Mutex::new(TaskBoard::new()));
        board
            .lock()
            .unwrap()
            .create("ship docs", None, None, &[], None)
            .unwrap();
        let mut config = test_config();
        config.hooks.task_completed = vec![hook("completed", &write_env_list_marker(&marker, &["TASK_STATUS"]))];
        let provider = Arc::new(RecordingProvider::new(task_turn_then_text(
            "call-update",
            "TaskUpdate",
            json!({ "task_id": "t1", "status": status }),
        )));
        let mut engine = make_engine_with_config(provider, config, task_board_registry(Arc::clone(&board)), dir.path());
        engine.run("update it", "m-task-status").await.unwrap();
        assert!(
            read_marker(&marker).is_none(),
            "status {status} must not fire task_completed"
        );
    }
}

#[tokio::test]
async fn task_hooks_not_fired_on_tool_error_or_other_tools() {
    let dir = tempfile::tempdir().unwrap();
    let created_marker = dir.path().join("task-created-none.txt");
    let completed_marker = dir.path().join("task-completed-none.txt");
    let board = Arc::new(Mutex::new(TaskBoard::new()));
    let mut config = test_config();
    config.hooks.task_created = vec![hook("created", &write_env_list_marker(&created_marker, &["TASK_ID"]))];
    config.hooks.task_completed = vec![hook(
        "completed",
        &write_env_list_marker(&completed_marker, &["TASK_ID"]),
    )];

    // TaskCreate error (missing required subject).
    let provider = Arc::new(RecordingProvider::new(task_turn_then_text(
        "call-bad-create",
        "TaskCreate",
        json!({}),
    )));
    let mut registry = task_board_registry(Arc::clone(&board));
    registry.register(Box::new(MockTool::new("ok_tool", "fine", false)));
    let mut engine = make_engine_with_config(provider, config.clone(), registry, dir.path());
    engine.run("bad create", "m-err").await.unwrap();
    assert!(
        read_marker(&created_marker).is_none(),
        "failed TaskCreate must not fire"
    );

    // TaskUpdate error (unknown task id) with status=completed.
    let provider = Arc::new(RecordingProvider::new(task_turn_then_text(
        "call-bad-update",
        "TaskUpdate",
        json!({ "task_id": "t99", "status": "completed" }),
    )));
    let mut engine = make_engine_with_config(
        provider,
        config.clone(),
        task_board_registry(Arc::clone(&board)),
        dir.path(),
    );
    engine.run("bad update", "m-err2").await.unwrap();
    assert!(
        read_marker(&completed_marker).is_none(),
        "failed TaskUpdate must not fire task_completed"
    );

    // Other tools do not fire task hooks.
    let provider = Arc::new(RecordingProvider::new(tool_turn_then_text("ok_tool")));
    let mut registry = task_board_registry(Arc::clone(&board));
    registry.register(Box::new(MockTool::new("ok_tool", "fine", false)));
    let mut engine = make_engine_with_config(provider, config, registry, dir.path());
    engine.run("other tool", "m-other").await.unwrap();
    assert!(read_marker(&created_marker).is_none());
    assert!(read_marker(&completed_marker).is_none());
}

#[tokio::test]
async fn task_hook_failure_does_not_affect_result() {
    let dir = tempfile::tempdir().unwrap();
    let board = Arc::new(Mutex::new(TaskBoard::new()));
    let mut config = test_config();
    config.hooks.task_created = vec![hook("fails", "exit 1")];
    let provider = Arc::new(RecordingProvider::new(task_turn_then_text(
        "call-task-fail-hook",
        "TaskCreate",
        json!({ "subject": "still works" }),
    )));
    let mut engine = make_engine_with_config(
        provider.clone(),
        config,
        task_board_registry(Arc::clone(&board)),
        dir.path(),
    );

    let result = engine.run("create", "m-task-hook-fail").await.unwrap();
    assert_eq!(result.text, "done");
    assert_eq!(board.lock().unwrap().tasks().len(), 1, "task still created");
    assert!(request_contains_text(&provider.requests()[1], "Created t1"));
}

// ---------------------------------------------------------------------------
// stop_failure
// ---------------------------------------------------------------------------

struct StopFailureProvider;

#[async_trait]
impl LlmProvider for StopFailureProvider {
    async fn stream(&self, _: &LlmRequest) -> Result<mpsc::Receiver<LlmEvent>, ProviderError> {
        Err(ProviderError::Connection("stop failure probe".to_owned()))
    }
}

#[tokio::test]
async fn stop_failure_fires_for_failed_turn_end_without_turn_end_config() {
    let dir = tempfile::tempdir().unwrap();
    let marker = dir.path().join("stop-failure-failed.txt");
    let mut config = test_config();
    config.hooks.stop_failure = vec![hook_with_matcher(
        "on-failed",
        "failed",
        &write_env_list_marker(&marker, &["STOP_STATUS", "STOP_ERROR_KIND", "STOP_ERROR_MESSAGE"]),
    )];
    let provider: Arc<dyn LlmProvider> = Arc::new(StopFailureProvider);
    let mut engine = make_engine_with_config(provider, config, ToolRegistry::new(), dir.path());

    let err = engine
        .run("hello", "m-stop-fail")
        .await
        .expect_err("provider error must fail the run");
    assert!(!matches!(err, AgentError::Interrupted), "{err:?}");
    let written = marker_or_panic(&marker, "stop_failure failed");
    let parts: Vec<&str> = written.split('|').collect();
    assert_eq!(parts[0], "failed");
    assert_eq!(parts[1], "provider_error");
    assert!(parts[2].contains("stop failure probe"), "{written}");
}

#[tokio::test]
async fn stop_failure_fires_for_interrupted_turn() {
    let dir = tempfile::tempdir().unwrap();
    let marker = dir.path().join("stop-failure-interrupted.txt");
    let mut config = test_config();
    config.hooks.stop_failure = vec![hook_with_matcher(
        "on-interrupted",
        "interrupted",
        &write_env_list_marker(&marker, &["STOP_STATUS", "STOP_ERROR_KIND", "STOP_ERROR_MESSAGE"]),
    )];
    let provider = Arc::new(RecordingProvider::new(vec![]));
    let mut engine = make_engine_with_config(provider, config, ToolRegistry::new(), dir.path());
    let cancel = Arc::new(aion_agent::cancel::CancelFlag::new());
    cancel.cancel();
    engine.set_cancel_flag(Arc::clone(&cancel));

    let err = engine
        .run("hello", "m-stop-int")
        .await
        .expect_err("cancelled run must fail");
    assert!(matches!(err, AgentError::Interrupted));
    let written = marker_or_panic(&marker, "stop_failure interrupted");
    assert_eq!(written, "interrupted|interrupted|Agent execution interrupted");
}

#[tokio::test]
async fn stop_failure_not_fired_for_completed_or_user_prompt_blocked() {
    let dir = tempfile::tempdir().unwrap();
    let marker = dir.path().join("stop-failure-none.txt");
    let mut config = test_config();
    config.hooks.stop_failure = vec![hook("on-failure", &write_env_list_marker(&marker, &["STOP_STATUS"]))];
    let provider = Arc::new(RecordingProvider::new(vec![final_text_turn("ok")]));
    let mut engine = make_engine_with_config(provider, config.clone(), ToolRegistry::new(), dir.path());
    engine.run("hello", "m-ok").await.unwrap();
    assert!(
        read_marker(&marker).is_none(),
        "completed turn must not fire stop_failure"
    );

    config.hooks.user_prompt_submit = vec![hook("guard", "exit 1")];
    let provider = Arc::new(RecordingProvider::new(vec![]));
    let mut engine = make_engine_with_config(provider, config, ToolRegistry::new(), dir.path());
    let err = engine.run("hello", "m-blocked").await.expect_err("prompt blocked");
    assert!(matches!(err, AgentError::UserPromptBlocked { .. }));
    assert!(
        read_marker(&marker).is_none(),
        "UserPromptBlocked must not fire stop_failure"
    );
}

#[tokio::test]
async fn stop_failure_is_advisory_and_never_changes_result() {
    let dir = tempfile::tempdir().unwrap();
    let mut config = test_config();
    config.hooks.stop_failure = vec![hook("fails", "exit 1"), hook("slow", "exit 2")];
    let provider: Arc<dyn LlmProvider> = Arc::new(StopFailureProvider);
    let mut engine = make_engine_with_config(provider, config, ToolRegistry::new(), dir.path());
    let err = engine.run("hello", "m-advisory").await.expect_err("provider error");
    assert!(
        err.to_string().contains("stop failure probe"),
        "hook failure must not replace the original error: {err}"
    );
}

// ---------------------------------------------------------------------------
// Sub-agent inheritance and boundaries
// ---------------------------------------------------------------------------

#[tokio::test]
async fn subagent_inherits_new_hook_events() {
    // stop_failure in a foreground sub-agent.
    let dir = tempfile::tempdir().unwrap();
    let stop_marker = dir.path().join("sub-stop-failure.txt");
    let mut config = test_config();
    config.hooks.stop_failure = vec![hook(
        "child-stop-failure",
        &write_env_list_marker(&stop_marker, &["STOP_STATUS", "STOP_ERROR_KIND"]),
    )];
    let provider: Arc<dyn LlmProvider> = Arc::new(StopFailureProvider);
    let spawner = AgentSpawner::new(provider, config, dir.path().to_path_buf(), ToolPolicy::Unrestricted);
    let result = spawner
        .spawn_one(SubAgentConfig {
            name: "worker".to_string(),
            prompt: "do work".to_string(),
            max_turns: 5,
            max_tokens: 512,
            system_prompt: None,
            agent_type: None,
        })
        .await;
    assert!(result.is_error, "provider error must surface as sub-agent error");
    let written = marker_or_panic(&stop_marker, "subagent stop_failure");
    assert_eq!(written, "failed|provider_error");

    // permission_denied in a foreground sub-agent (pre_tool_use block).
    let perm_dir = tempfile::tempdir().unwrap();
    let perm_marker = perm_dir.path().join("sub-permission-denied.txt");
    let mut config = test_config();
    config.hooks.pre_tool_use = vec![hook_for_tools("block-read", &["Read"], "exit 1")];
    config.hooks.permission_denied = vec![hook(
        "child-pd",
        &write_env_list_marker(&perm_marker, &["TOOL_NAME", "PERMISSION_DENIED_SOURCE"]),
    )];
    let provider = Arc::new(RecordingProvider::new(vec![
        vec![
            tool_use_event("call-read", "Read", json!({ "file_path": "missing.txt" })),
            done_event(StopReason::ToolUse, 50, 20),
        ],
        final_text_turn("child done"),
    ]));
    let spawner = AgentSpawner::new(
        provider,
        config,
        perm_dir.path().to_path_buf(),
        ToolPolicy::Unrestricted,
    );
    let result = spawner
        .spawn_one(SubAgentConfig {
            name: "reader".to_string(),
            prompt: "read".to_string(),
            max_turns: 5,
            max_tokens: 512,
            system_prompt: None,
            agent_type: None,
        })
        .await;
    assert!(!result.is_error, "unexpected error: {}", result.text);
    assert_eq!(
        marker_or_panic(&perm_marker, "subagent permission_denied"),
        "Read|pre_tool_use_hook"
    );
}

#[tokio::test]
async fn task_hooks_not_triggered_in_subagent() {
    let dir = tempfile::tempdir().unwrap();
    let marker = dir.path().join("sub-task-hook.txt");
    let mut config = test_config();
    config.hooks.task_created = vec![hook("child-created", &write_env_list_marker(&marker, &["TASK_ID"]))];
    let provider = Arc::new(RecordingProvider::new(vec![
        vec![
            tool_use_event("call-task", "TaskCreate", json!({ "subject": "should not exist" })),
            done_event(StopReason::ToolUse, 50, 20),
        ],
        final_text_turn("child done"),
    ]));
    let spawner = AgentSpawner::new(provider, config, dir.path().to_path_buf(), ToolPolicy::Unrestricted);
    let result = spawner
        .spawn_one(SubAgentConfig {
            name: "worker".to_string(),
            prompt: "try task".to_string(),
            max_turns: 5,
            max_tokens: 512,
            system_prompt: None,
            agent_type: None,
        })
        .await;
    assert!(!result.is_error, "unexpected error: {}", result.text);
    assert!(
        read_marker(&marker).is_none(),
        "sub-agents have no task-board tools and must not fire task_created"
    );
}
