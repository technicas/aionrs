use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use serde_json::json;
use tokio::sync::watch;

use aion_config::shell::resolve_shell;
use aion_protocol::events::ToolCategory;
use aion_tools::background::BackgroundTaskManager;
use aion_tools::background_tools::{BashOutputTool, KillShellTool};
use aion_tools::{CancelWait, Tool};
use aion_types::tool::ToolResult;

use super::*;
use crate::output::FanoutBackgroundObserver;
use crate::subagent::test_support::{Fixture, Script, fixture, task, test_config, wait_for_requests};
use crate::subagent::{ListAgentsTool, SendOutcome, SubagentNotifier, WaitAgentTool};

struct TestCancel {
    tx: watch::Sender<bool>,
}

impl TestCancel {
    fn new() -> Self {
        let (tx, _rx) = watch::channel(false);
        Self { tx }
    }

    fn cancel(&self) {
        self.tx.send_replace(true);
    }
}

#[async_trait]
impl CancelWait for TestCancel {
    fn is_cancelled(&self) -> bool {
        *self.tx.borrow()
    }

    async fn cancelled(&self) {
        let mut rx = self.tx.subscribe();
        if *rx.borrow() {
            return;
        }
        while rx.changed().await.is_ok() {
            if *rx.borrow() {
                return;
            }
        }
    }
}

struct ToolsFixture {
    fx: Fixture,
    bg: Arc<BackgroundTaskManager>,
    dir: tempfile::TempDir,
    output: TaskOutputTool,
    stop: TaskStopTool,
}

fn build_fixture(scripts: Vec<Script>, bg: Arc<BackgroundTaskManager>) -> ToolsFixture {
    let fx = fixture(scripts, test_config());
    let dir = tempfile::tempdir().unwrap();
    ToolsFixture {
        output: TaskOutputTool::new(Arc::clone(&bg), Arc::clone(&fx.manager)),
        stop: TaskStopTool::new(Arc::clone(&bg), Arc::clone(&fx.manager)),
        fx,
        bg,
        dir,
    }
}

fn plain_fixture(scripts: Vec<Script>) -> ToolsFixture {
    build_fixture(scripts, Arc::new(BackgroundTaskManager::with_temp_dir()))
}

fn observed_fixture(scripts: Vec<Script>) -> ToolsFixture {
    let fx = fixture(scripts, test_config());
    let bg = Arc::new(
        BackgroundTaskManager::with_temp_dir().with_observer(Arc::new(FanoutBackgroundObserver::new(
            fx.sink.clone(),
            fx.notifier.clone(),
        ))),
    );
    let dir = tempfile::tempdir().unwrap();
    ToolsFixture {
        output: TaskOutputTool::new(Arc::clone(&bg), Arc::clone(&fx.manager)),
        stop: TaskStopTool::new(Arc::clone(&bg), Arc::clone(&fx.manager)),
        fx,
        bg,
        dir,
    }
}

fn test_shell() -> &'static str {
    if cfg!(windows) { "cmd" } else { "sh" }
}

fn script(windows: &str, unix: &str) -> String {
    if cfg!(windows) {
        windows.to_string()
    } else {
        unix.to_string()
    }
}

fn quick_echo(marker: &str) -> String {
    script(&format!("echo {marker}"), &format!("printf '{marker}\\n'"))
}

fn multi_line_output() -> String {
    script(
        "echo alpha_line & echo beta_line & echo gamma_line",
        "printf 'alpha_line\\nbeta_line\\ngamma_line\\n'",
    )
}

fn delayed_echo(marker: &str) -> String {
    script(
        &format!("ping -n 2 127.0.0.1 > nul & echo {marker}"),
        &format!("sleep 1; printf '{marker}\\n'"),
    )
}

fn long_running() -> String {
    script("ping -n 30 127.0.0.1 > nul", "sleep 30")
}

fn spawn_command(f: &ToolsFixture, script: &str) -> String {
    let shell = resolve_shell(Some(test_shell())).unwrap();
    f.bg.spawn(script, &shell, f.dir.path(), &HashMap::new())
        .expect("background command should spawn")
        .id
}

fn start_agent(f: &ToolsFixture, name: &str, prompt: &str) -> String {
    f.fx.manager
        .start_background(task(name, prompt), None)
        .expect("subagent should start")
        .id
}

fn ok(result: ToolResult) -> String {
    assert!(!result.is_error, "unexpected tool error: {}", result.content);
    result.content
}

fn err(result: ToolResult) -> String {
    assert!(result.is_error, "expected tool error, got: {}", result.content);
    result.content
}

async fn wait_for_notice(notifier: &SubagentNotifier) {
    for _ in 0..400 {
        if notifier.pending_len() > 0 {
            return;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    panic!("completion notice was not queued");
}

fn is_command_terminal(content: &str) -> bool {
    content.lines().any(|line| {
        line == "Status: completed"
            || line.starts_with("Status: completed ")
            || line == "Status: failed"
            || line.starts_with("Status: failed ")
            || line == "Status: killed"
    })
}

/// Wait semantics return as soon as new output arrives, which can be before
/// the process exits; keep reading until the snapshot is terminal.
async fn task_output_until_terminal(f: &ToolsFixture, id: &str, filter: Option<&str>) -> String {
    let mut combined = String::new();
    for _ in 0..40 {
        let mut input = json!({"task_id": id, "wait_ms": 5000});
        if let Some(filter) = filter {
            input["filter"] = json!(filter);
        }
        let chunk = ok(f.output.execute(input).await);
        combined.push_str(&chunk);
        combined.push('\n');
        if is_command_terminal(&chunk) {
            return combined;
        }
    }
    panic!("command {id} did not reach terminal state: {combined}");
}

async fn bash_output_until_terminal(tool: &BashOutputTool, id: &str) -> String {
    let mut combined = String::new();
    for _ in 0..40 {
        let chunk = ok(tool.execute(json!({"bash_id": id, "wait": 5000})).await);
        combined.push_str(&chunk);
        combined.push('\n');
        if is_command_terminal(&chunk) {
            return combined;
        }
    }
    panic!("command {id} did not reach terminal state: {combined}");
}

// ---------------------------------------------------------------------------
// Metadata / contract
// ---------------------------------------------------------------------------

#[test]
fn tool_metadata_matches_contract() {
    let f = plain_fixture(vec![]);
    let output = &f.output;
    let stop = &f.stop;

    assert_eq!(output.name(), "TaskOutput");
    assert_eq!(output.category(), ToolCategory::Info);
    assert!(!output.is_deferred());
    assert!(!output.is_concurrency_safe(&json!({})));
    let schema = output.input_schema();
    assert_eq!(schema["required"], json!(["task_id"]));
    assert_eq!(schema["properties"]["wait_ms"]["maximum"], json!(MAX_WAIT_MS));
    assert_eq!(schema["properties"]["wait_ms"]["minimum"], json!(0));
    assert!(!output.description().is_empty());
    assert!(output.description().contains("Task board"), "{}", output.description());
    assert!(
        output.description().contains("TaskList/TaskUpdate"),
        "{}",
        output.description()
    );
    assert!(output.description().contains("BashOutput"), "{}", output.description());
    assert!(output.description().contains("WaitAgent"), "{}", output.description());
    assert!(output.description().contains("filter"), "{}", output.description());

    assert_eq!(stop.name(), "TaskStop");
    assert_eq!(stop.category(), ToolCategory::Exec);
    assert!(!stop.is_deferred());
    assert!(!stop.is_concurrency_safe(&json!({})));
    let schema = stop.input_schema();
    assert_eq!(schema["required"], json!(["task_id"]));
    assert!(schema["properties"]["permanent"]["type"] == "boolean");
    assert!(stop.description().contains("TaskUpdate"), "{}", stop.description());
    assert!(stop.description().contains("TaskOutput"), "{}", stop.description());
    assert!(stop.description().contains("permanent"), "{}", stop.description());
    assert!(stop.description().contains("KillShell"), "{}", stop.description());
    assert!(stop.description().contains("InterruptAgent"), "{}", stop.description());

    assert_eq!(TASK_BACKGROUND_TOOL_NAMES, &["TaskOutput", "TaskStop"]);
    assert_eq!(TASK_OUTPUT_TOOL_NAME, "TaskOutput");
    assert_eq!(TASK_STOP_TOOL_NAME, "TaskStop");
    assert_eq!(
        output.describe(&json!({"task_id": "b0000001"})),
        "Read background task: b0000001"
    );
    assert_eq!(
        stop.describe(&json!({"task_id": "sa_abc"})),
        "Stop background task: sa_abc"
    );
}

// ---------------------------------------------------------------------------
// TaskOutput: background commands
// ---------------------------------------------------------------------------

#[tokio::test]
async fn task_output_reads_incremental_output_and_exit_status() {
    let f = plain_fixture(vec![]);
    let id = spawn_command(&f, &quick_echo("cmd_output"));
    assert!(id.starts_with('b'), "unexpected command id: {id}");

    let first = ok(f.output.execute(json!({"task_id": id, "wait_ms": 5000})).await);
    assert!(first.starts_with(&format!("Task ID: {id}\nStatus: ")), "{first}");
    assert!(first.contains("Output:\n"), "{first}");
    assert!(first.contains("cmd_output"), "{first}");

    let until_terminal = if is_command_terminal(&first) {
        first
    } else {
        let mut combined = first;
        combined.push('\n');
        combined.push_str(&task_output_until_terminal(&f, &id, None).await);
        combined
    };
    assert!(until_terminal.contains("cmd_output"), "{until_terminal}");
    assert!(
        until_terminal.contains("Status: completed (exit code 0)"),
        "{until_terminal}"
    );

    let second = ok(f.output.execute(json!({"task_id": id})).await);
    assert!(second.contains("Status: completed (exit code 0)"), "{second}");
    assert!(second.contains("(no new output)"), "{second}");
}

#[tokio::test]
async fn task_output_wait_returns_when_output_arrives_or_task_exits() {
    let f = plain_fixture(vec![]);
    let delayed = spawn_command(&f, &delayed_echo("delayed_output"));
    let waited = ok(f.output.execute(json!({"task_id": delayed, "wait_ms": 5000})).await);
    assert!(waited.contains("delayed_output"), "{waited}");
    // The wait returns as soon as output arrives, which may be before exit.
    let finished = if waited.contains("Status: completed") {
        waited
    } else {
        ok(f.output.execute(json!({"task_id": delayed, "wait_ms": 5000})).await)
    };
    assert!(finished.contains("Status: completed (exit code 0)"), "{finished}");

    let long = spawn_command(&f, &long_running());
    let started = Instant::now();
    let snapshot = ok(f.output.execute(json!({"task_id": long, "wait_ms": 100})).await);
    let elapsed = started.elapsed();
    assert!(snapshot.contains("Status: running"), "{snapshot}");
    assert!(
        elapsed >= Duration::from_millis(80),
        "wait returned too early: {elapsed:?}"
    );
    assert!(elapsed < Duration::from_secs(3), "wait returned too late: {elapsed:?}");
    let _ = f.stop.execute(json!({"task_id": long})).await;
}

#[tokio::test]
async fn task_output_filter_matches_lines() {
    let f = plain_fixture(vec![]);
    let id = spawn_command(&f, &multi_line_output());
    let filtered = task_output_until_terminal(&f, &id, Some("beta")).await;
    assert!(filtered.contains("beta_line"), "{filtered}");
    assert!(!filtered.contains("alpha_line"), "{filtered}");
    assert!(!filtered.contains("gamma_line"), "{filtered}");
    assert!(filtered.contains("Status: completed (exit code 0)"), "{filtered}");
}

#[tokio::test]
async fn task_output_rejects_unknown_ids_and_bad_parameters() {
    let f = plain_fixture(vec![]);

    assert!(err(f.output.execute(json!({})).await).contains("Missing required parameter: task_id"));
    assert!(err(f.output.execute(json!({"task_id": "  "})).await).contains("must not be empty"));
    assert!(err(f.output.execute(json!({"task_id": 7})).await).contains("must be a string"));

    let unknown_command = err(f.output.execute(json!({"task_id": "b0000dead"})).await);
    assert!(
        unknown_command.contains("Background task not found: b0000dead"),
        "{unknown_command}"
    );
    assert!(
        unknown_command.contains("Use ListBackgroundTasks or ListAgents to list active tasks"),
        "{unknown_command}"
    );

    let unknown_agent = err(f.output.execute(json!({"task_id": "sa_deadbeef"})).await);
    assert!(
        unknown_agent.contains("Unknown subagent: sa_deadbeef"),
        "{unknown_agent}"
    );
    assert!(
        unknown_agent.contains("Use ListBackgroundTasks or ListAgents to list active tasks"),
        "{unknown_agent}"
    );

    let board_id = err(f.output.execute(json!({"task_id": "t1"})).await);
    assert!(board_id.contains("belongs to the task board"), "{board_id}");
    assert!(board_id.contains("TaskList/TaskUpdate"), "{board_id}");
    assert!(board_id.contains("'b'") && board_id.contains("'sa_'"), "{board_id}");

    let other = err(f.output.execute(json!({"task_id": "xyz"})).await);
    assert!(other.contains("Unknown task id 'xyz'"), "{other}");

    assert!(
        err(f
            .output
            .execute(json!({"task_id": "b0000001", "wait_ms": MAX_WAIT_MS + 1}))
            .await)
        .contains("between 0 and 600000")
    );
    assert!(err(f.output.execute(json!({"task_id": "b0000001", "wait_ms": -1})).await).contains("wait_ms"));
    assert!(
        err(f
            .output
            .execute(json!({"task_id": "b0000001", "wait_ms": "soon"}))
            .await)
        .contains("wait_ms")
    );
    assert!(
        err(f.output.execute(json!({"task_id": "b0000001", "filter": 5})).await)
            .contains("Invalid parameter: filter must be a string")
    );
}

#[tokio::test]
async fn task_output_rejects_filter_for_subagent() {
    let f = plain_fixture(vec![]);
    let rejected = err(f
        .output
        .execute(json!({"task_id": "sa_fake", "filter": "needle"}))
        .await);
    assert_eq!(
        rejected,
        "Invalid parameter: filter is only supported for background commands"
    );
}

#[tokio::test]
async fn task_output_acks_background_notice_on_terminal() {
    let f = observed_fixture(vec![]);
    let id = spawn_command(&f, &quick_echo("notify_marker"));
    wait_for_notice(&f.fx.notifier).await;
    assert_eq!(f.fx.notifier.pending_len(), 1, "terminal notice should be queued");

    let read = ok(f.output.execute(json!({"task_id": id, "wait_ms": 1000})).await);
    assert!(read.contains("notify_marker"), "{read}");
    assert_eq!(
        f.fx.notifier.pending_len(),
        0,
        "terminal read must acknowledge the background notice"
    );
    assert!(f.fx.notifier.drain_message().is_none());
}

#[tokio::test]
async fn task_output_cancel_aborts_wait() {
    let f = plain_fixture(vec![]);
    let id = spawn_command(&f, &long_running());
    let cancel = Arc::new(TestCancel::new());
    let output = Arc::new(TaskOutputTool::new(Arc::clone(&f.bg), Arc::clone(&f.fx.manager)));
    let reader = {
        let cancel = Arc::clone(&cancel);
        let id = id.clone();
        tokio::spawn(async move {
            let started = Instant::now();
            let result = output
                .execute_with_call_id_and_cancel(
                    json!({"task_id": id, "wait_ms": 600_000}),
                    "call-cancel",
                    Some(cancel.as_ref() as &dyn CancelWait),
                )
                .await
                .result;
            (result, started.elapsed())
        })
    };
    tokio::time::sleep(Duration::from_millis(80)).await;
    cancel.cancel();
    let (result, elapsed) = tokio::time::timeout(Duration::from_secs(2), reader)
        .await
        .expect("cancelled TaskOutput wait must return promptly")
        .unwrap();
    assert!(!result.is_error, "{}", result.content);
    assert!(result.content.contains("Status: running"), "{}", result.content);
    assert!(elapsed < Duration::from_secs(2), "wait took {elapsed:?}");
    let _ = f.stop.execute(json!({"task_id": id})).await;
}

// ---------------------------------------------------------------------------
// TaskOutput: background sub-agents
// ---------------------------------------------------------------------------

#[tokio::test]
async fn task_output_subagent_running_returns_snapshot() {
    let f = plain_fixture(vec![Script::Block]);
    let id = start_agent(&f, "worker-a", "summarize src/a");
    wait_for_requests(&f.fx.provider, 1).await;

    let read = ok(f.output.execute(json!({"task_id": id})).await);
    assert!(
        read.starts_with(&format!(
            "Task ID: {id}\nType: subagent\nName: worker-a\nStatus: running\n"
        )),
        "{read}"
    );
    assert!(read.contains("Turns: 0"), "{read}");
    assert!(read.contains("Tokens: 0 in / 0 out"), "{read}");
    assert!(read.contains("Elapsed: "), "{read}");
    assert!(read.contains("Prompt: summarize src/a"), "{read}");
    assert!(
        !read.contains("Agent:"),
        "untyped sub-agents omit the Agent line: {read}"
    );
    assert!(!read.contains("Result:"), "{read}");
    assert!(!read.contains("Error:"), "{read}");

    f.fx.manager.close_all_and_wait().await;
}

#[tokio::test]
async fn task_output_subagent_snapshot_shows_agent_type() {
    let f = plain_fixture(vec![Script::Text("typed result".to_string())]);
    let mut config = task("worker-a", "inspect code");
    config.agent_type = Some("explore".to_string());
    let id = f.fx.manager.start_background(config, None).unwrap().id;
    wait_for_requests(&f.fx.provider, 1).await;

    let read = ok(f.output.execute(json!({"task_id": id, "wait_ms": 3000})).await);
    assert!(
        read.starts_with(&format!(
            "Task ID: {id}\nType: subagent\nName: worker-a\nAgent: explore\nStatus: completed\n"
        )),
        "{read}"
    );
    assert!(read.contains("Result:\ntyped result"), "{read}");
    f.fx.manager.close_all_and_wait().await;
}

#[tokio::test]
async fn task_output_subagent_waits_until_completed_and_returns_result() {
    let f = plain_fixture(vec![
        Script::Text("short result".to_string()),
        Script::Text("z".repeat(WAIT_RESULT_MAX_CHARS + 500)),
    ]);

    let first = start_agent(&f, "worker", "p1");
    wait_for_requests(&f.fx.provider, 1).await;
    let read = ok(f.output.execute(json!({"task_id": first, "wait_ms": 3000})).await);
    assert!(read.contains("Type: subagent"), "{read}");
    assert!(read.contains("Name: worker"), "{read}");
    assert!(read.contains("Status: completed"), "{read}");
    assert!(read.contains("Turns: 1"), "{read}");
    assert!(read.contains("Tokens: 10 in / 5 out"), "{read}");
    assert!(read.contains("Prompt: p1"), "{read}");
    assert!(read.contains("Result:\nshort result"), "{read}");

    let second = start_agent(&f, "long", "p2");
    wait_for_requests(&f.fx.provider, 2).await;
    let read = ok(f.output.execute(json!({"task_id": second, "wait_ms": 3000})).await);
    assert!(read.contains("Status: completed"), "{read}");
    assert!(read.contains("[truncated]"), "{read}");
    assert!(!read.contains(&"z".repeat(WAIT_RESULT_MAX_CHARS + 10)), "{read}");

    f.fx.manager.close_all_and_wait().await;
}

#[tokio::test]
async fn task_output_subagent_failed_shows_error() {
    let f = plain_fixture(vec![Script::Error("boom failure".to_string())]);
    let id = start_agent(&f, "worker", "fail please");
    wait_for_requests(&f.fx.provider, 1).await;

    let read = ok(f.output.execute(json!({"task_id": id, "wait_ms": 3000})).await);
    assert!(read.contains("Status: failed"), "{read}");
    assert!(read.contains("Error:\n"), "{read}");
    assert!(read.contains("boom failure"), "{read}");
    assert!(!read.contains("Result:"), "{read}");

    f.fx.manager.close_all_and_wait().await;
}

#[tokio::test]
async fn task_output_subagent_interrupted_or_closed_status() {
    let f = plain_fixture(vec![Script::Block]);
    let id = start_agent(&f, "worker", "long");
    wait_for_requests(&f.fx.provider, 1).await;

    let stopped = ok(f.stop.execute(json!({"task_id": id})).await);
    assert_eq!(stopped, "interrupted");
    let interrupted = ok(f.output.execute(json!({"task_id": id})).await);
    assert!(interrupted.contains("Status: interrupted"), "{interrupted}");
    assert!(!interrupted.contains("Result:"), "{interrupted}");
    assert!(!interrupted.contains("Error:"), "{interrupted}");

    let closed = ok(f.stop.execute(json!({"task_id": id, "permanent": true})).await);
    assert_eq!(closed, "closed");
    let after_close = ok(f.output.execute(json!({"task_id": id})).await);
    assert!(after_close.contains("Status: closed"), "{after_close}");
    assert!(!after_close.contains("Result:"), "{after_close}");
}

#[tokio::test]
async fn task_output_acks_subagent_notice_on_terminal() {
    let f = plain_fixture(vec![Script::Text("done".to_string())]);
    let id = start_agent(&f, "worker", "do work");
    wait_for_notice(&f.fx.notifier).await;
    assert_eq!(f.fx.notifier.pending_len(), 1, "terminal notice should be queued");

    let read = ok(f.output.execute(json!({"task_id": id, "wait_ms": 1000})).await);
    assert!(read.contains("Status: completed"), "{read}");
    assert!(read.contains("Result:\ndone"), "{read}");
    assert_eq!(
        f.fx.notifier.pending_len(),
        0,
        "terminal read must acknowledge the sub-agent notice"
    );
    assert!(f.fx.notifier.drain_message().is_none());
    f.fx.manager.close_all_and_wait().await;
}

#[tokio::test]
async fn task_output_waits_with_cancel() {
    let f = plain_fixture(vec![Script::Block]);
    let id = start_agent(&f, "worker", "long");
    wait_for_requests(&f.fx.provider, 1).await;

    let cancel = Arc::new(TestCancel::new());
    let output = Arc::new(TaskOutputTool::new(Arc::clone(&f.bg), Arc::clone(&f.fx.manager)));
    let waiter = {
        let cancel = Arc::clone(&cancel);
        let id = id.clone();
        tokio::spawn(async move {
            let started = Instant::now();
            let result = output
                .execute_with_call_id_and_cancel(
                    json!({"task_id": id, "wait_ms": 600_000}),
                    "call-subagent-cancel",
                    Some(cancel.as_ref() as &dyn CancelWait),
                )
                .await
                .result;
            (result, started.elapsed())
        })
    };
    tokio::time::sleep(Duration::from_millis(80)).await;
    cancel.cancel();
    let (result, elapsed) = tokio::time::timeout(Duration::from_secs(2), waiter)
        .await
        .expect("cancelled sub-agent wait must return promptly")
        .unwrap();
    assert!(!result.is_error, "{}", result.content);
    assert!(result.content.contains("Status: running"), "{}", result.content);
    assert!(elapsed < Duration::from_secs(2), "wait took {elapsed:?}");

    f.fx.manager.close_all_and_wait().await;
}

// ---------------------------------------------------------------------------
// TaskStop
// ---------------------------------------------------------------------------

#[tokio::test]
async fn task_stop_kills_command_and_reports_killed() {
    let f = plain_fixture(vec![]);
    let id = spawn_command(&f, &long_running());

    let killed = ok(f.stop.execute(json!({"task_id": id})).await);
    assert!(
        killed.starts_with(&format!("Killed background task {id}.\nStatus: killed\nOutput file: ")),
        "{killed}"
    );

    // Repeating the kill mirrors KillShell: a killed snapshot still renders
    // through the killed branch.
    let again = ok(f.stop.execute(json!({"task_id": id})).await);
    assert!(
        again.starts_with(&format!("Killed background task {id}.\nStatus: killed\nOutput file: ")),
        "{again}"
    );

    let read = ok(f.output.execute(json!({"task_id": id})).await);
    assert!(read.contains("Status: killed"), "{read}");
}

#[tokio::test]
async fn task_stop_on_finished_command_is_noop() {
    let f = plain_fixture(vec![]);
    let id = spawn_command(&f, &quick_echo("finished_cmd"));
    let read = task_output_until_terminal(&f, &id, None).await;
    assert!(read.contains("Status: completed (exit code 0)"), "{read}");

    let stop = ok(f.stop.execute(json!({"task_id": id})).await);
    assert!(
        stop.starts_with(&format!(
            "Background task {id} is not running: completed (exit code 0).\nOutput file: "
        )),
        "{stop}"
    );
}

#[tokio::test]
async fn task_stop_interrupts_subagent_by_default_and_keeps_resumable() {
    let f = plain_fixture(vec![Script::Block, Script::Text("resumed done".to_string())]);
    let id = start_agent(&f, "worker", "long");
    wait_for_requests(&f.fx.provider, 1).await;

    let stopped = ok(f.stop.execute(json!({"task_id": id})).await);
    assert_eq!(stopped, "interrupted");

    assert_eq!(
        f.fx.manager.send_message(&id, "continue").unwrap(),
        SendOutcome::Resumed
    );
    wait_for_requests(&f.fx.provider, 2).await;
    let read = ok(f.output.execute(json!({"task_id": id, "wait_ms": 3000})).await);
    assert!(read.contains("Status: completed"), "{read}");
    assert!(read.contains("resumed done"), "{read}");

    f.fx.manager.close_all_and_wait().await;
}

#[tokio::test]
async fn task_stop_permanent_closes_subagent() {
    let f = plain_fixture(vec![Script::Block]);
    let id = start_agent(&f, "worker", "long");
    wait_for_requests(&f.fx.provider, 1).await;

    let closed = ok(f.stop.execute(json!({"task_id": id, "permanent": true})).await);
    assert_eq!(closed, "closed");
    assert!(
        f.fx.manager.list(false).is_empty(),
        "closed sub-agent hidden from ListAgents"
    );

    let list = ListAgentsTool::new(Arc::clone(&f.fx.manager));
    assert_eq!(ok(list.execute(json!({})).await), "No subagents");

    let again = ok(f.stop.execute(json!({"task_id": id, "permanent": true})).await);
    assert_eq!(again, "was closed");
}

#[tokio::test]
async fn task_stop_on_terminal_subagent_reports_status() {
    let f = plain_fixture(vec![Script::Text("done".to_string())]);
    let id = start_agent(&f, "worker", "quick");
    wait_for_requests(&f.fx.provider, 1).await;
    let read = ok(f.output.execute(json!({"task_id": id, "wait_ms": 3000})).await);
    assert!(read.contains("Status: completed"), "{read}");

    let stop = ok(f.stop.execute(json!({"task_id": id})).await);
    assert_eq!(stop, "was completed");
    f.fx.manager.close_all_and_wait().await;
}

#[tokio::test]
async fn task_stop_validates_parameters_and_ids() {
    let f = plain_fixture(vec![]);
    let stop = &f.stop;

    assert!(err(stop.execute(json!({})).await).contains("Missing required parameter: task_id"));
    assert!(err(stop.execute(json!({"task_id": " "})).await).contains("must not be empty"));
    assert!(err(stop.execute(json!({"task_id": 9})).await).contains("must be a string"));

    for board_id in ["t1", "t12"] {
        let rejected = err(stop.execute(json!({"task_id": board_id})).await);
        assert!(rejected.contains("belongs to the task board"), "{rejected}");
        assert!(rejected.contains("TaskList/TaskUpdate"), "{rejected}");
        assert!(rejected.contains("'b'") && rejected.contains("'sa_'"), "{rejected}");
    }
    let other = err(stop.execute(json!({"task_id": "xyz"})).await);
    assert!(other.contains("Unknown task id 'xyz'"), "{other}");

    let permanent_command = err(stop.execute(json!({"task_id": "b0000001", "permanent": true})).await);
    assert!(
        permanent_command.contains("permanent is only supported for subagents"),
        "{permanent_command}"
    );
    assert!(
        err(stop.execute(json!({"task_id": "sa_fake", "permanent": "yes"})).await)
            .contains("'permanent' must be a boolean")
    );

    let unknown_command = err(stop.execute(json!({"task_id": "b0000999"})).await);
    assert!(
        unknown_command.contains("Background task not found: b0000999"),
        "{unknown_command}"
    );
    assert!(
        unknown_command.contains("Use ListBackgroundTasks or ListAgents to list active tasks"),
        "{unknown_command}"
    );
    let unknown_agent = err(stop.execute(json!({"task_id": "sa_unknown"})).await);
    assert!(
        unknown_agent.contains("Unknown subagent: sa_unknown"),
        "{unknown_agent}"
    );
    assert!(
        unknown_agent.contains("Use ListBackgroundTasks or ListAgents to list active tasks"),
        "{unknown_agent}"
    );
}

#[tokio::test]
async fn task_stop_acks_background_notice_and_suppresses_duplicate() {
    let f = observed_fixture(vec![]);
    let id = spawn_command(&f, &long_running());
    tokio::time::sleep(Duration::from_millis(120)).await;

    let killed = ok(f.stop.execute(json!({"task_id": id})).await);
    assert!(killed.starts_with(&format!("Killed background task {id}.")), "{killed}");
    assert_eq!(f.fx.notifier.pending_len(), 0, "kill must acknowledge its notice");
    assert!(f.fx.notifier.drain_message().is_none());
}

#[tokio::test]
async fn task_stop_acks_subagent_notice() {
    let f = plain_fixture(vec![Script::Block]);
    let id = start_agent(&f, "worker", "long");
    wait_for_requests(&f.fx.provider, 1).await;

    let stopped = ok(f.stop.execute(json!({"task_id": id})).await);
    assert_eq!(stopped, "interrupted");
    assert_eq!(f.fx.notifier.pending_len(), 0, "interrupt must acknowledge the run");
    assert!(f.fx.notifier.drain_message().is_none());
}

// ---------------------------------------------------------------------------
// Legacy tool coexistence
// ---------------------------------------------------------------------------

#[tokio::test]
async fn legacy_bash_output_and_wait_agent_keep_working() {
    let f = plain_fixture(vec![Script::Text("legacy result".to_string())]);
    let command = spawn_command(&f, &quick_echo("legacy_echo_output"));
    let bash_output = BashOutputTool::new(Arc::clone(&f.bg));
    let read = bash_output_until_terminal(&bash_output, &command).await;
    assert!(read.contains("Status: completed (exit code 0)"), "{read}");
    assert!(read.contains("legacy_echo_output"), "{read}");

    let agent = start_agent(&f, "worker", "legacy work");
    wait_for_requests(&f.fx.provider, 1).await;
    let wait = WaitAgentTool::new(Arc::clone(&f.fx.manager));
    let waited = ok(wait.execute(json!({"ids": [agent], "timeout_ms": 3000})).await);
    assert!(waited.contains("completed"), "{waited}");
    assert!(waited.contains("legacy result"), "{waited}");

    f.fx.manager.close_all_and_wait().await;
}

#[tokio::test]
async fn task_output_and_legacy_tools_share_task_state() {
    let f = plain_fixture(vec![Script::Text("shared result".to_string())]);

    // Commands: TaskOutput and BashOutput share the same read offset.
    let command = spawn_command(&f, &quick_echo("shared_cmd"));
    let unified = task_output_until_terminal(&f, &command, None).await;
    assert!(unified.contains("shared_cmd"), "{unified}");
    let bash_output = BashOutputTool::new(Arc::clone(&f.bg));
    let legacy = ok(bash_output.execute(json!({"bash_id": command})).await);
    assert!(legacy.contains("(no new output)"), "{legacy}");
    assert!(legacy.contains("Status: completed (exit code 0)"), "{legacy}");

    // Sub-agents: TaskOutput and WaitAgent observe the same snapshot.
    let agent = start_agent(&f, "worker", "shared work");
    wait_for_requests(&f.fx.provider, 1).await;
    let unified = ok(f.output.execute(json!({"task_id": agent, "wait_ms": 3000})).await);
    assert!(unified.contains("shared result"), "{unified}");
    let wait = WaitAgentTool::new(Arc::clone(&f.fx.manager));
    let legacy = ok(wait.execute(json!({"ids": [agent], "timeout_ms": 1000})).await);
    assert!(legacy.contains("completed"), "{legacy}");
    assert!(legacy.contains("shared result"), "{legacy}");

    f.fx.manager.close_all_and_wait().await;
}

#[tokio::test]
async fn task_stop_and_kill_shell_share_command_state() {
    let f = plain_fixture(vec![]);
    let first = spawn_command(&f, &long_running());
    let killed = ok(f.stop.execute(json!({"task_id": first})).await);
    assert!(
        killed.starts_with(&format!("Killed background task {first}.")),
        "{killed}"
    );

    let second = spawn_command(&f, &long_running());
    let kill_shell = KillShellTool::new(Arc::clone(&f.bg));
    let legacy = ok(kill_shell.execute(json!({"shell_id": second})).await);
    assert!(
        legacy.starts_with(&format!("Killed background task {second}.")),
        "{legacy}"
    );
    let read = ok(f.output.execute(json!({"task_id": second})).await);
    assert!(read.contains("Status: killed"), "{read}");
}
