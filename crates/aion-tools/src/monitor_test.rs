use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::json;

use aion_config::shell::resolve_shell;
use aion_protocol::events::{BackgroundTaskStatus, ToolCategory};

use super::*;
use crate::background::{BackgroundTaskObserver, BackgroundTaskSnapshot, BackgroundTaskUpdate, MAX_READ_BYTES};

fn test_shell() -> &'static str {
    if cfg!(windows) { "powershell" } else { "sh" }
}

fn resolved_test_shell() -> aion_config::shell::ResolvedShell {
    resolve_shell(Some(test_shell())).expect("test shell")
}

/// Build a script that emits `items` (`text`, `delay_before_ms`) in order and
/// then sleeps for `tail_ms` so the task stays running while Monitor reads.
fn delayed_lines_cmd(items: &[(&str, u64)], tail_ms: u64) -> String {
    if cfg!(windows) {
        let mut parts = Vec::new();
        for (text, delay) in items {
            if *delay > 0 {
                parts.push(format!("Start-Sleep -Milliseconds {delay}"));
            }
            parts.push(format!("Write-Output '{text}'"));
        }
        if tail_ms > 0 {
            parts.push(format!("Start-Sleep -Milliseconds {tail_ms}"));
        }
        parts.join("; ")
    } else {
        let mut parts = Vec::new();
        for (text, delay) in items {
            if *delay > 0 {
                parts.push(format!("sleep {}", *delay as f64 / 1000.0));
            }
            parts.push(format!("printf '{text}\\n'"));
        }
        if tail_ms > 0 {
            parts.push(format!("sleep {}", tail_ms as f64 / 1000.0));
        }
        parts.join("; ")
    }
}

fn long_sleep_cmd(ms: u64) -> String {
    if cfg!(windows) {
        format!("Start-Sleep -Milliseconds {ms}")
    } else {
        format!("sleep {}", ms as f64 / 1000.0)
    }
}

fn big_output_cmd(bytes: usize) -> String {
    if cfg!(windows) {
        format!("Write-Output ('x' * {bytes}); Start-Sleep -Seconds 10")
    } else {
        format!("head -c {bytes} /dev/zero | tr '\\0' 'x'; sleep 10")
    }
}

#[derive(Default)]
struct RecordingObserver {
    updates: Mutex<Vec<BackgroundTaskUpdate>>,
    acked: Mutex<Vec<String>>,
}

impl RecordingObserver {
    fn updates(&self) -> Vec<BackgroundTaskUpdate> {
        self.updates.lock().unwrap().clone()
    }

    fn acked(&self) -> Vec<String> {
        self.acked.lock().unwrap().clone()
    }
}

impl BackgroundTaskObserver for RecordingObserver {
    fn on_background_task_update(&self, update: &BackgroundTaskUpdate) {
        self.updates.lock().unwrap().push(update.clone());
    }

    fn on_background_task_observed(&self, task_id: &str) {
        self.acked.lock().unwrap().push(task_id.to_string());
    }
}

fn manager_with_observer() -> (Arc<BackgroundTaskManager>, Arc<RecordingObserver>) {
    let observer = Arc::new(RecordingObserver::default());
    let manager = Arc::new(
        BackgroundTaskManager::with_temp_dir().with_observer(Arc::clone(&observer) as Arc<dyn BackgroundTaskObserver>),
    );
    (manager, observer)
}

fn spawn(manager: &Arc<BackgroundTaskManager>, dir: &std::path::Path, command: &str) -> String {
    spawn_task(manager, dir, command).id
}

fn spawn_task(
    manager: &Arc<BackgroundTaskManager>,
    dir: &std::path::Path,
    command: &str,
) -> crate::background::BackgroundTaskSnapshot {
    let shell = resolved_test_shell();
    let env: HashMap<String, String> = HashMap::new();
    manager.spawn(command, &shell, dir, &env).unwrap()
}

async fn wait_for_file_contains(path: &std::path::Path, needle: &str, timeout: Duration) {
    let deadline = Instant::now() + timeout;
    loop {
        if let Ok(text) = std::fs::read_to_string(path)
            && text.contains(needle)
        {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for {needle:?} in {}",
            path.display()
        );
        tokio::time::sleep(Duration::from_millis(15)).await;
    }
}

async fn wait_for_file_len(path: &std::path::Path, min_len: u64, timeout: Duration) {
    let deadline = Instant::now() + timeout;
    loop {
        let len = std::fs::metadata(path).map(|meta| meta.len()).unwrap_or(0);
        if len >= min_len {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for {min_len} bytes in {} (have {len})",
            path.display()
        );
        tokio::time::sleep(Duration::from_millis(15)).await;
    }
}

fn normalize_newlines(text: &str) -> String {
    text.replace("\r\n", "\n")
}

fn tool(manager: &Arc<BackgroundTaskManager>) -> MonitorTool {
    MonitorTool::new(Arc::clone(manager))
}

#[tokio::test]
async fn monitor_until_returns_through_match_and_leaves_remaining_bytes_unread() {
    let dir = tempfile::tempdir().unwrap();
    let (manager, observer) = manager_with_observer();
    let cmd = if cfg!(windows) {
        "Write-Output \"line1`nREADY`nafter1`nafter2\"; Start-Sleep -Milliseconds 5000".to_string()
    } else {
        "printf 'line1\\nREADY\\nafter1\\nafter2\\n'; sleep 5".to_string()
    };
    let snapshot = spawn_task(&manager, dir.path(), &cmd);
    wait_for_file_contains(&snapshot.output_path, "after2", Duration::from_secs(10)).await;
    let id = snapshot.id;

    let result = tool(&manager)
        .execute(json!({"task_id": id, "until": "READY", "timeout_ms": 8_000}))
        .await;
    assert!(!result.is_error, "{}", result.content);
    let content = normalize_newlines(&result.content);
    assert!(content.contains("line1\nREADY\n"), "{content}");
    assert!(
        !content.contains("after1"),
        "bytes after the matched line must stay unread: {content}"
    );
    assert!(content.contains("Status: running"), "{content}");
    assert!(content.contains("[Monitor: matched \"READY\" after"), "{content}");
    assert_eq!(content.matches("line1").count(), 1, "{content}");
    assert!(
        observer.acked().is_empty(),
        "until match while running must not acknowledge the task"
    );

    // Shared cursor: the remaining buffered lines are still readable.
    let remainder = manager.read(&id, None, 0).await.unwrap();
    assert_eq!(
        normalize_newlines(&remainder.output),
        "after1\nafter2\n",
        "{}",
        remainder.output
    );
    let second = manager.read(&id, None, 0).await.unwrap();
    assert!(second.output.is_empty(), "no duplicate delivery: {}", second.output);

    let _ = manager.kill(&id).await;
}

#[tokio::test]
async fn monitor_lines_returns_batch_and_leaves_the_rest_for_the_next_call() {
    let dir = tempfile::tempdir().unwrap();
    let (manager, observer) = manager_with_observer();
    let cmd = delayed_lines_cmd(&[("l1", 0), ("l2", 0), ("l3", 0), ("l4", 0), ("l5", 0)], 5_000);
    let snapshot = spawn_task(&manager, dir.path(), &cmd);
    wait_for_file_contains(&snapshot.output_path, "l5", Duration::from_secs(10)).await;
    let id = snapshot.id;

    let result = tool(&manager)
        .execute(json!({"task_id": id, "lines": 3, "timeout_ms": 8_000}))
        .await;
    assert!(!result.is_error, "{}", result.content);
    let content = normalize_newlines(&result.content);
    assert!(content.contains("l1\nl2\nl3\n"), "{content}");
    assert!(!content.contains("l4"), "{content}");
    assert!(content.contains("[Monitor: 3 new lines after"), "{content}");
    assert!(observer.acked().is_empty(), "line batch must not acknowledge");

    let rest = manager
        .monitor_with_cancel(
            &id,
            MonitorOptions {
                until: None,
                lines: Some(2),
                timeout_ms: 5_000,
                cancel: None,
            },
        )
        .await
        .unwrap();
    assert_eq!(normalize_newlines(&rest.output), "l4\nl5\n");
    assert!(matches!(rest.stop, MonitorStop::LinesReached { lines: 2 }));
    let _ = manager.kill(&id).await;
}

#[tokio::test]
async fn monitor_timeout_returns_partial_output_and_running_status() {
    let dir = tempfile::tempdir().unwrap();
    let (manager, observer) = manager_with_observer();
    let cmd = delayed_lines_cmd(&[("partial", 0)], 8_000);
    let snapshot = spawn_task(&manager, dir.path(), &cmd);
    wait_for_file_contains(&snapshot.output_path, "partial", Duration::from_secs(10)).await;
    let id = snapshot.id;

    let started = Instant::now();
    let result = tool(&manager)
        .execute(json!({"task_id": id, "until": "NEVER", "timeout_ms": 300}))
        .await;
    assert!(!result.is_error, "{}", result.content);
    assert!(
        started.elapsed() < Duration::from_secs(4),
        "took {:?}",
        started.elapsed()
    );
    assert!(result.content.contains("partial"), "{}", result.content);
    assert!(result.content.contains("Status: running"), "{}", result.content);
    assert!(
        result
            .content
            .contains("[Monitor: timeout after 300ms; task still running]"),
        "{}",
        result.content
    );
    assert!(observer.acked().is_empty(), "timeout must not acknowledge");
    let _ = manager.kill(&id).await;
}

#[tokio::test]
async fn monitor_terminal_state_returns_remaining_output_and_acknowledges() {
    let dir = tempfile::tempdir().unwrap();
    let (manager, observer) = manager_with_observer();
    let id = spawn(&manager, dir.path(), "echo monitor_done");

    let result = tool(&manager)
        .execute(json!({"task_id": id, "timeout_ms": 10_000, "lines": 500}))
        .await;
    assert!(!result.is_error, "{}", result.content);
    assert!(result.content.contains("monitor_done"), "{}", result.content);
    assert!(
        result.content.contains("Status: completed (exit code 0)"),
        "{}",
        result.content
    );
    assert!(
        result.content.contains("[Monitor: task finished]"),
        "{}",
        result.content
    );
    assert!(
        !result.content.contains("Output truncated"),
        "finished read without remaining output must not hint at continuation: {}",
        result.content
    );
    assert!(
        observer.acked().iter().any(|acked| acked == &id),
        "terminal return must acknowledge the task: {:?}",
        observer.acked()
    );
    assert!(
        observer
            .updates()
            .iter()
            .any(|update| update.task_id == id && update.status == BackgroundTaskStatus::Completed),
        "terminal update must still be emitted: {:?}",
        observer.updates()
    );
}

#[test]
fn monitor_terminal_and_cancelled_render_continue_hint_only_when_more_output_remains() {
    const HINT: &str = "[Output truncated; more output remains — call Monitor again to continue]";
    fn rendered(stop: MonitorStop, has_more: bool) -> String {
        render_monitor_output(&MonitorOutput {
            snapshot: BackgroundTaskSnapshot {
                id: "b0000001".to_string(),
                command: "cmd".to_string(),
                status: BackgroundTaskStatus::Completed,
                exit_code: Some(0),
                output_path: std::path::PathBuf::from("output.log"),
                elapsed_ms: 10,
            },
            output: "tail\n".to_string(),
            has_more,
            stop,
            elapsed_ms: 10,
        })
    }

    for stop in [MonitorStop::TaskFinished, MonitorStop::Cancelled] {
        let label = format!("{stop:?}");
        let with_more = rendered(stop.clone(), true);
        assert!(with_more.contains(HINT), "{label}: {with_more}");
        assert_eq!(with_more.matches(HINT).count(), 1, "{label}: {with_more}");
        let without_more = rendered(stop, false);
        assert!(!without_more.contains(HINT), "{label}: {without_more}");
    }
}

#[tokio::test]
async fn monitor_terminal_with_remaining_output_hints_continue_and_continues_from_the_cursor() {
    const HINT: &str = "[Output truncated; more output remains — call Monitor again to continue]";
    let dir = tempfile::tempdir().unwrap();
    let (manager, _observer) = manager_with_observer();
    let cmd = if cfg!(windows) {
        "Write-Output ('x' * 70000)".to_string()
    } else {
        "head -c 70000 /dev/zero | tr '\\0' 'x'".to_string()
    };
    let snapshot = spawn_task(&manager, dir.path(), &cmd);
    wait_for_file_len(&snapshot.output_path, 70_000, Duration::from_secs(10)).await;
    let deadline = Instant::now() + Duration::from_secs(10);
    while manager
        .list()
        .iter()
        .any(|task| task.id == snapshot.id && task.status == BackgroundTaskStatus::Running)
    {
        assert!(Instant::now() < deadline, "timed out waiting for task to finish");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let id = snapshot.id;

    let first = tool(&manager)
        .execute(json!({"task_id": id, "timeout_ms": 0, "lines": 500}))
        .await;
    assert!(!first.is_error, "{}", first.content);
    assert!(first.content.contains("[Monitor: task finished]"), "{}", first.content);
    assert!(first.content.contains(HINT), "{}", first.content);
    let first_body = first
        .content
        .split("Output:\n")
        .nth(1)
        .expect("output body")
        .split("\n[Output truncated")
        .next()
        .expect("output body end");
    assert_eq!(first_body.matches('x').count(), MAX_READ_BYTES, "{}", first.content);

    let second = tool(&manager)
        .execute(json!({"task_id": id, "timeout_ms": 0, "lines": 500}))
        .await;
    assert!(!second.is_error, "{}", second.content);
    assert!(
        second.content.contains("[Monitor: task finished]"),
        "{}",
        second.content
    );
    assert!(
        !second.content.contains(HINT),
        "last batch must not hint at continuation: {}",
        second.content
    );
    let second_body = second
        .content
        .split("Output:\n")
        .nth(1)
        .expect("second output body")
        .split("\n[Monitor:")
        .next()
        .expect("second output body end");
    assert_eq!(
        second_body.matches('x').count(),
        70_000 - MAX_READ_BYTES,
        "remaining output must be readable: {}",
        second.content
    );
}

#[tokio::test]
async fn monitor_cancel_returns_promptly() {
    struct TimedCancel {
        cancelled: AtomicBool,
    }

    #[async_trait::async_trait]
    impl CancelWait for TimedCancel {
        fn is_cancelled(&self) -> bool {
            self.cancelled.load(Ordering::Acquire)
        }

        async fn cancelled(&self) {
            while !self.is_cancelled() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        }
    }

    let dir = tempfile::tempdir().unwrap();
    let (manager, observer) = manager_with_observer();
    let id = spawn(&manager, dir.path(), &long_sleep_cmd(5_000));
    let cancel = Arc::new(TimedCancel {
        cancelled: AtomicBool::new(false),
    });
    let flag = Arc::clone(&cancel);
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(250)).await;
        flag.cancelled.store(true, Ordering::Release);
    });

    let started = Instant::now();
    let result = tool(&manager)
        .execute_with_call_id_and_cancel(
            json!({"task_id": id, "until": "NEVER", "timeout_ms": 10_000}),
            "call-monitor",
            Some(cancel.as_ref()),
        )
        .await
        .result;
    assert!(!result.is_error, "{}", result.content);
    assert!(
        started.elapsed() < Duration::from_secs(4),
        "took {:?}",
        started.elapsed()
    );
    assert!(result.content.contains("[Monitor: cancelled]"), "{}", result.content);
    assert!(observer.acked().is_empty(), "cancelled wait must not acknowledge");
    let _ = manager.kill(&id).await;
}

#[tokio::test]
async fn monitor_rejects_unknown_subagent_and_task_board_ids() {
    let dir = tempfile::tempdir().unwrap();
    let (manager, _observer) = manager_with_observer();
    let monitor = tool(&manager);

    let missing = monitor.execute(json!({})).await;
    assert!(missing.is_error);
    assert_eq!(missing.content, "Missing required parameter: task_id");

    let not_found = monitor.execute(json!({"task_id": "b0000999"})).await;
    assert!(not_found.is_error);
    assert!(
        not_found.content.contains("Background task not found: b0000999"),
        "{}",
        not_found.content
    );
    assert!(
        not_found.content.contains("Use ListBackgroundTasks"),
        "{}",
        not_found.content
    );

    let subagent = monitor.execute(json!({"task_id": "sa_abc123"})).await;
    assert!(subagent.is_error);
    assert!(subagent.content.contains("is a sub-agent"), "{}", subagent.content);
    assert!(subagent.content.contains("TaskOutput"), "{}", subagent.content);

    let task_board = monitor.execute(json!({"task_id": "t1"})).await;
    assert!(task_board.is_error);
    assert!(
        task_board.content.contains("belongs to the task board"),
        "{}",
        task_board.content
    );

    let unknown = monitor.execute(json!({"task_id": "xyz"})).await;
    assert!(unknown.is_error);
    assert!(unknown.content.contains("Unknown task id 'xyz'"), "{}", unknown.content);

    // Validation errors for parameters.
    let id = spawn(&manager, dir.path(), &long_sleep_cmd(1_000));
    for (input, expected) in [
        (
            json!({"task_id": id, "lines": 0}),
            "'lines' must be an integer between 1 and 500",
        ),
        (
            json!({"task_id": id, "lines": 501}),
            "'lines' must be an integer between 1 and 500",
        ),
        (
            json!({"task_id": id, "timeout_ms": 600_001}),
            "'timeout_ms' must be an integer between 0 and 600000",
        ),
        (
            json!({"task_id": id, "until": 42}),
            "Invalid parameter: until must be a string",
        ),
    ] {
        let result = monitor.execute(input).await;
        assert!(result.is_error, "{result:?}");
        assert_eq!(result.content, expected);
    }
    let _ = manager.kill(&id).await;
}

#[tokio::test]
async fn monitor_timeout_zero_returns_immediate_snapshot() {
    let dir = tempfile::tempdir().unwrap();
    let (manager, _observer) = manager_with_observer();
    let id = spawn(&manager, dir.path(), &long_sleep_cmd(3_000));

    let started = Instant::now();
    let result = tool(&manager).execute(json!({"task_id": id, "timeout_ms": 0})).await;
    assert!(!result.is_error, "{}", result.content);
    assert!(started.elapsed() < Duration::from_secs(1));
    assert!(result.content.contains("Status: running"), "{}", result.content);
    assert!(result.content.contains("(no new output)"), "{}", result.content);
    assert!(
        result
            .content
            .contains("[Monitor: timeout after 0ms; task still running]"),
        "{}",
        result.content
    );
    let _ = manager.kill(&id).await;
}

#[tokio::test]
async fn monitor_truncates_at_50kb_and_continues_from_the_cursor() {
    let dir = tempfile::tempdir().unwrap();
    let (manager, observer) = manager_with_observer();
    let snapshot = spawn_task(&manager, dir.path(), &big_output_cmd(70_000));
    wait_for_file_len(&snapshot.output_path, 70_000, Duration::from_secs(10)).await;
    let id = snapshot.id;

    let first = tool(&manager)
        .execute(json!({"task_id": id, "timeout_ms": 10_000, "lines": 500}))
        .await;
    assert!(!first.is_error, "{}", first.content);
    assert!(
        first
            .content
            .contains("[Output truncated; more output remains — call Monitor again to continue]"),
        "{}",
        first.content
    );
    let first_body = first
        .content
        .split("Output:\n")
        .nth(1)
        .expect("output body")
        .split("\n[Output truncated")
        .next()
        .expect("output body end");
    assert_eq!(first_body.matches('x').count(), MAX_READ_BYTES, "{}", first.content);
    assert!(first.content.contains("Status: running"), "{}", first.content);
    assert!(
        observer.acked().is_empty(),
        "truncated running read must not acknowledge"
    );

    let second = tool(&manager)
        .execute(json!({"task_id": id, "timeout_ms": 0, "lines": 500}))
        .await;
    assert!(!second.is_error, "{}", second.content);
    let second_body = second
        .content
        .split("Output:\n")
        .nth(1)
        .expect("second output body")
        .split("\n[Monitor:")
        .next()
        .expect("second output body end");
    let second_x = second_body.matches('x').count();
    assert_eq!(
        second_x, 20_000,
        "remaining output must be readable: {}",
        second.content
    );
    let _ = manager.kill(&id).await;
}

#[tokio::test]
async fn monitor_waits_for_a_complete_line_across_partial_chunks() {
    let dir = tempfile::tempdir().unwrap();
    let (manager, _observer) = manager_with_observer();
    let cmd = if cfg!(windows) {
        "[Console]::Out.Write('REA'); [Console]::Out.Flush(); Start-Sleep -Milliseconds 900; [Console]::Out.WriteLine('DY'); [Console]::Out.Flush(); Start-Sleep -Milliseconds 4000"
            .to_string()
    } else {
        "printf 'REA'; sleep 0.9; printf 'DY\\n'; sleep 4".to_string()
    };
    let snapshot = spawn_task(&manager, dir.path(), &cmd);
    wait_for_file_contains(&snapshot.output_path, "REA", Duration::from_secs(10)).await;
    let id = snapshot.id;

    let result = tool(&manager)
        .execute(json!({"task_id": id, "until": "READY", "timeout_ms": 8_000}))
        .await;
    assert!(!result.is_error, "{}", result.content);
    assert!(result.content.contains("READY"), "{}", result.content);
    assert!(
        result.content.contains("[Monitor: matched \"READY\" after"),
        "{}",
        result.content
    );
    let _ = manager.kill(&id).await;
}

#[test]
fn monitor_metadata_describe_category_and_validation() {
    let manager = Arc::new(BackgroundTaskManager::with_temp_dir());
    let monitor = MonitorTool::new(manager);
    assert_eq!(monitor.name(), "Monitor");
    assert_eq!(monitor.category(), ToolCategory::Info);
    assert!(!monitor.is_concurrency_safe(&json!({})));
    assert!(!monitor.is_deferred());
    assert_eq!(monitor.max_result_size(), 50_000);

    assert_eq!(
        monitor.describe(&json!({"task_id": "b0000001", "until": "BUILD SUCCESSFUL"})),
        "Monitor background task: b0000001 (until: BUILD SUCCESSFUL)"
    );
    assert_eq!(
        monitor.describe(&json!({"task_id": "b0000002"})),
        "Monitor background task: b0000002"
    );
    let long_until = "z".repeat(120);
    let described = monitor.describe(&json!({"task_id": "b0000003", "until": long_until}));
    assert!(described.len() <= 80, "len={} {described}", described.len());

    let schema = monitor.input_schema();
    assert_eq!(schema["required"], json!(["task_id"]));
    assert_eq!(schema["properties"]["lines"]["minimum"], 1);
    assert_eq!(schema["properties"]["lines"]["maximum"], 500);
    assert_eq!(schema["properties"]["timeout_ms"]["maximum"], 600_000);
}
