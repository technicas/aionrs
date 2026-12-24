use super::*;

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;
    use std::path::Path;
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    use aion_config::shell::resolve_shell;
    use aion_protocol::events::ToolCategory;
    use serde_json::json;

    use crate::Tool;
    use crate::background_tools::{BashOutputTool, KillShellTool, ListBackgroundTasksTool};
    use crate::exec_command::ExecCommandTool;

    fn test_shell() -> &'static str {
        if cfg!(windows) { "powershell" } else { "sh" }
    }

    fn echo_cmd(text: &str) -> String {
        if cfg!(windows) {
            format!("Write-Output '{text}'")
        } else {
            format!("printf '{text}\\n'")
        }
    }

    fn sleep_ms_cmd(ms: u64) -> String {
        if cfg!(windows) {
            format!("Start-Sleep -Milliseconds {ms}")
        } else {
            format!("sleep {}", ms as f64 / 1000.0)
        }
    }

    fn heartbeat_cmd(path: &Path) -> String {
        let path = path.to_string_lossy().replace('\\', "/");
        if cfg!(windows) {
            format!("while ($true) {{ Add-Content -Path '{path}' -Value 'tick'; Start-Sleep -Milliseconds 60 }}")
        } else {
            format!("while true; do echo tick >> '{path}'; sleep 0.06; done")
        }
    }

    fn exec_tool(
        dir: &Path,
        manager: Arc<BackgroundTaskManager>,
    ) -> (ExecCommandTool, BashOutputTool, KillShellTool, ListBackgroundTasksTool) {
        (
            ExecCommandTool::new_with_background_tasks(dir.to_path_buf(), Vec::new(), Arc::clone(&manager)),
            BashOutputTool::new(Arc::clone(&manager)),
            KillShellTool::new(Arc::clone(&manager)),
            ListBackgroundTasksTool::new(manager),
        )
    }

    fn extract_task_id(content: &str) -> String {
        content
            .lines()
            .next()
            .and_then(|line| line.strip_prefix("Command running in background with ID: "))
            .unwrap_or_else(|| panic!("missing task id line in: {content}"))
            .trim()
            .to_owned()
    }

    fn is_terminal(content: &str) -> bool {
        content.contains("Status: completed (exit code")
            || content.contains("Status: failed (exit code")
            || content.contains("Status: failed")
            || content.contains("Status: killed")
    }

    async fn read_until_terminal(output: &BashOutputTool, id: &str) -> String {
        let mut combined = String::new();
        for _ in 0..40 {
            let result = output.execute(json!({"bash_id": id, "wait": 5000})).await;
            assert!(!result.is_error, "{}", result.content);
            combined.push_str(&result.content);
            combined.push('\n');
            if is_terminal(&result.content) {
                return combined;
            }
        }
        panic!("background task {id} did not finish; last read: {combined}");
    }

    async fn read_until_contains(output: &BashOutputTool, id: &str, needle: &str) -> String {
        let mut combined = String::new();
        for _ in 0..40 {
            let result = output.execute(json!({"bash_id": id, "wait": 5000})).await;
            assert!(!result.is_error, "{}", result.content);
            combined.push_str(&result.content);
            combined.push('\n');
            if combined.contains(needle) {
                return combined;
            }
        }
        panic!("background task {id} output never contained {needle:?}; last read: {combined}");
    }

    async fn read_filtered_until_terminal(output: &BashOutputTool, id: &str, filter: &str) -> String {
        let mut combined = String::new();
        for _ in 0..40 {
            let result = output
                .execute(json!({"bash_id": id, "wait": 5000, "filter": filter}))
                .await;
            assert!(!result.is_error, "{}", result.content);
            for line in result.content.lines() {
                if line != "(no new output)" && !line.starts_with("Task ID:") && !line.starts_with("Status:") {
                    combined.push_str(line);
                    combined.push('\n');
                }
            }
            if is_terminal(&result.content) {
                return combined;
            }
        }
        panic!("background task {id} did not finish; last read: {combined}");
    }

    async fn wait_until<F>(timeout: Duration, mut condition: F)
    where
        F: FnMut() -> bool,
    {
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            if condition() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        panic!("condition not met within {timeout:?}");
    }

    #[tokio::test]
    async fn background_command_returns_task_id_and_bash_output_reads_incrementally() {
        let dir = tempfile::tempdir().unwrap();
        let manager = Arc::new(BackgroundTaskManager::with_temp_dir());
        let (exec, output, _kill, _list) = exec_tool(dir.path(), Arc::clone(&manager));

        let started = exec
            .execute(json!({"cmd": echo_cmd("bg_probe_ok"), "shell": test_shell(), "run_in_background": true}))
            .await;
        assert!(!started.is_error, "{}", started.content);
        assert!(started.content.starts_with("Command running in background with ID: "));
        assert!(started.content.contains("Status: running"));
        assert!(started.content.contains("Output file:"));
        let id = extract_task_id(&started.content);

        let first = read_until_terminal(&output, &id).await;
        assert!(first.contains("bg_probe_ok"), "{first}");
        assert!(first.contains("Status: completed (exit code 0)"), "{first}");
        assert!(!first.contains("more output remains"), "{first}");

        let second = output.execute(json!({"bash_id": id})).await;
        assert!(!second.is_error, "{}", second.content);
        assert!(second.content.contains("(no new output)"), "{}", second.content);
        assert!(
            second.content.contains("Status: completed (exit code 0)"),
            "{}",
            second.content
        );

        let snapshot = manager.list().into_iter().find(|task| task.id == id).unwrap();
        let logged = std::fs::read_to_string(&snapshot.output_path).unwrap();
        assert!(logged.contains("bg_probe_ok"), "log file: {logged}");
    }

    #[tokio::test]
    async fn background_command_ignores_foreground_timeout() {
        let dir = tempfile::tempdir().unwrap();
        let manager = Arc::new(BackgroundTaskManager::with_temp_dir());
        let (exec, output, _kill, _list) = exec_tool(dir.path(), Arc::clone(&manager));

        let cmd = format!("{}; {}", sleep_ms_cmd(350), echo_cmd("bg_after_sleep"));
        let started = exec
            .execute(json!({
                "cmd": cmd,
                "shell": test_shell(),
                "timeout": 60,
                "run_in_background": true
            }))
            .await;
        assert!(!started.is_error, "{}", started.content);
        let id = extract_task_id(&started.content);

        let read = read_until_terminal(&output, &id).await;
        assert!(read.contains("bg_after_sleep"), "{read}");
        assert!(
            read.contains("Status: completed (exit code 0)"),
            "a background command must not be cut by the foreground timeout: {read}"
        );
    }

    #[tokio::test]
    async fn bash_output_wait_blocks_until_output_arrives() {
        let dir = tempfile::tempdir().unwrap();
        let manager = Arc::new(BackgroundTaskManager::with_temp_dir());
        let (exec, output, _kill, _list) = exec_tool(dir.path(), Arc::clone(&manager));

        let cmd = format!("{}; {}", sleep_ms_cmd(250), echo_cmd("delayed_bg"));
        let started = exec
            .execute(json!({"cmd": cmd, "shell": test_shell(), "run_in_background": true}))
            .await;
        let id = extract_task_id(&started.content);

        let started_at = Instant::now();
        let read = output.execute(json!({"bash_id": id, "wait": 5000})).await;
        assert!(!read.is_error, "{}", read.content);
        assert!(
            started_at.elapsed() >= Duration::from_millis(150),
            "wait must actually wait for the delayed output"
        );
        let combined = format!("{}{}", read.content, read_until_terminal(&output, &id).await);
        assert!(combined.contains("delayed_bg"), "{combined}");
        assert!(combined.contains("Status: completed (exit code 0)"), "{combined}");
    }

    #[tokio::test]
    async fn bash_output_filter_returns_only_matching_lines() {
        let dir = tempfile::tempdir().unwrap();
        let manager = Arc::new(BackgroundTaskManager::with_temp_dir());
        let (exec, output, _kill, _list) = exec_tool(dir.path(), Arc::clone(&manager));

        let cmd = if cfg!(windows) {
            "Write-Output 'alpha'; Write-Output 'beta'; Write-Output 'gamma'".to_string()
        } else {
            "printf 'alpha\\nbeta\\ngamma\\n'".to_string()
        };
        let started = exec
            .execute(json!({"cmd": cmd, "shell": test_shell(), "run_in_background": true}))
            .await;
        let id = extract_task_id(&started.content);

        let read = read_filtered_until_terminal(&output, &id, "beta").await;
        assert!(read.contains("beta"), "{read}");
        assert!(!read.contains("alpha"), "{read}");
        assert!(!read.contains("gamma"), "{read}");
    }

    #[tokio::test]
    async fn kill_shell_terminates_background_process_tree() {
        let dir = tempfile::tempdir().unwrap();
        let heartbeat = dir.path().join("heartbeat.txt");
        let manager = Arc::new(BackgroundTaskManager::with_temp_dir());
        let (exec, output, kill, _list) = exec_tool(dir.path(), Arc::clone(&manager));

        let started = exec
            .execute(json!({
                "cmd": heartbeat_cmd(&heartbeat),
                "shell": test_shell(),
                "run_in_background": true
            }))
            .await;
        assert!(!started.is_error, "{}", started.content);
        let id = extract_task_id(&started.content);

        wait_until(Duration::from_secs(30), || {
            std::fs::metadata(&heartbeat)
                .map(|meta| meta.len() > 0)
                .unwrap_or(false)
        })
        .await;

        let killed = kill.execute(json!({"shell_id": id})).await;
        assert!(!killed.is_error, "{}", killed.content);
        assert!(
            killed.content.contains(&format!("Killed background task {id}")),
            "{}",
            killed.content
        );
        assert!(killed.content.contains("Status: killed"), "{}", killed.content);

        // Give any in-flight write time to settle, then confirm the heartbeat
        // stopped growing (the process tree is actually dead, not just the shell).
        tokio::time::sleep(Duration::from_millis(150)).await;
        let size_after_kill = std::fs::metadata(&heartbeat).unwrap().len();
        tokio::time::sleep(Duration::from_millis(350)).await;
        let size_later = std::fs::metadata(&heartbeat).unwrap().len();
        assert_eq!(
            size_after_kill, size_later,
            "heartbeat kept growing after KillShell: {size_after_kill} -> {size_later}"
        );

        let read = output.execute(json!({"bash_id": id})).await;
        assert!(!read.is_error, "{}", read.content);
        assert!(read.content.contains("Status: killed"), "{}", read.content);

        // Killing an already-finished task is an informative no-op.
        let finished = exec
            .execute(json!({"cmd": echo_cmd("kill_noop"), "shell": test_shell(), "run_in_background": true}))
            .await;
        let finished_id = extract_task_id(&finished.content);
        let _ = read_until_terminal(&output, &finished_id).await;
        let again = kill.execute(json!({"shell_id": finished_id})).await;
        assert!(!again.is_error, "{}", again.content);
        assert!(again.content.contains("is not running"), "{}", again.content);
    }

    #[tokio::test]
    async fn manager_drop_terminates_live_tasks_and_removes_owned_dir() {
        let dir = tempfile::tempdir().unwrap();
        let heartbeat = dir.path().join("drop-heartbeat.txt");
        let log_dir = {
            let manager = BackgroundTaskManager::with_temp_dir();
            let log_dir = manager.log_dir().to_path_buf();
            let shell = resolve_shell(Some(test_shell())).unwrap();
            manager
                .spawn(&heartbeat_cmd(&heartbeat), &shell, dir.path(), &HashMap::new())
                .unwrap();
            // PowerShell cold start can take several seconds on a loaded host;
            // once running, the heartbeat ticks every 60ms.
            wait_until(Duration::from_secs(30), || {
                std::fs::metadata(&heartbeat)
                    .map(|meta| meta.len() > 0)
                    .unwrap_or(false)
            })
            .await;
            log_dir
        };
        assert!(!log_dir.exists(), "owned log dir must be removed on manager drop");
        tokio::time::sleep(Duration::from_millis(150)).await;
        let size_after_drop = std::fs::metadata(&heartbeat).unwrap().len();
        tokio::time::sleep(Duration::from_millis(350)).await;
        let size_later = std::fs::metadata(&heartbeat).unwrap().len();
        assert_eq!(
            size_after_drop, size_later,
            "background process kept running after manager drop: {size_after_drop} -> {size_later}"
        );
    }

    #[tokio::test]
    async fn list_background_tasks_reports_running_and_finished_tasks() {
        let dir = tempfile::tempdir().unwrap();
        let manager = Arc::new(BackgroundTaskManager::with_temp_dir());
        let (exec, output, kill, list) = exec_tool(dir.path(), Arc::clone(&manager));

        let empty = list.execute(json!({})).await;
        assert!(!empty.is_error);
        assert_eq!(empty.content, "No background tasks.");

        let quick = exec
            .execute(json!({"cmd": echo_cmd("list_done"), "shell": test_shell(), "run_in_background": true}))
            .await;
        let quick_id = extract_task_id(&quick.content);
        let _ = read_until_terminal(&output, &quick_id).await;

        let sleeper = exec
            .execute(json!({"cmd": sleep_ms_cmd(30_000), "shell": test_shell(), "run_in_background": true}))
            .await;
        let sleep_id = extract_task_id(&sleeper.content);

        let listed = list.execute(json!({})).await;
        assert!(!listed.is_error, "{}", listed.content);
        assert!(listed.content.contains(&quick_id), "{}", listed.content);
        assert!(listed.content.contains(&sleep_id), "{}", listed.content);
        let quick_line = listed.content.lines().find(|line| line.contains(&quick_id)).unwrap();
        assert!(quick_line.contains("completed"), "{quick_line}");
        assert!(quick_line.contains("exit=0"), "{quick_line}");
        let sleep_line = listed.content.lines().find(|line| line.contains(&sleep_id)).unwrap();
        assert!(sleep_line.contains("running"), "{sleep_line}");

        let killed = kill.execute(json!({"shell_id": sleep_id})).await;
        assert!(!killed.is_error, "{}", killed.content);
    }

    #[tokio::test]
    async fn concurrent_background_tasks_have_independent_ids_and_output() {
        let dir = tempfile::tempdir().unwrap();
        let manager = Arc::new(BackgroundTaskManager::with_temp_dir());
        let (exec, output, _kill, list) = exec_tool(dir.path(), Arc::clone(&manager));

        let first = exec
            .execute(json!({"cmd": echo_cmd("bg_alpha"), "shell": test_shell(), "run_in_background": true}))
            .await;
        let second = exec
            .execute(json!({"cmd": echo_cmd("bg_beta"), "shell": test_shell(), "run_in_background": true}))
            .await;
        let alpha_id = extract_task_id(&first.content);
        let beta_id = extract_task_id(&second.content);
        assert_ne!(alpha_id, beta_id);

        let alpha = read_until_contains(&output, &alpha_id, "bg_alpha").await;
        let beta = read_until_contains(&output, &beta_id, "bg_beta").await;
        assert!(alpha.contains("bg_alpha") && !alpha.contains("bg_beta"), "{alpha}");
        assert!(beta.contains("bg_beta") && !beta.contains("bg_alpha"), "{beta}");
        assert_eq!(
            list.execute(json!({})).await.content.lines().count(),
            3,
            "header + 2 tasks"
        );
    }

    #[tokio::test]
    async fn invalid_parameters_and_unknown_ids_return_errors() {
        let dir = tempfile::tempdir().unwrap();
        let manager = Arc::new(BackgroundTaskManager::with_temp_dir());
        let (exec, output, kill, _list) = exec_tool(dir.path(), Arc::clone(&manager));

        let bad_flag = exec
            .execute(json!({"cmd": "echo hi", "run_in_background": "yes"}))
            .await;
        assert!(bad_flag.is_error);
        assert!(
            bad_flag.content.contains("run_in_background must be a boolean"),
            "{}",
            bad_flag.content
        );

        let no_manager = ExecCommandTool::new(dir.path().to_path_buf())
            .execute(json!({"cmd": "echo hi", "run_in_background": true}))
            .await;
        assert!(no_manager.is_error);
        assert!(no_manager.content.contains("not available"), "{}", no_manager.content);

        for (input, expected) in [
            (json!({}), "Missing required parameter: bash_id"),
            (json!({"bash_id": "  "}), "Missing required parameter: bash_id"),
            (json!({"bash_id": "bmissing"}), "Background task not found"),
            (
                json!({"bash_id": "bmissing", "wait": "soon"}),
                "wait must be a non-negative integer",
            ),
            (json!({"bash_id": "bmissing", "filter": 3}), "filter must be a string"),
        ] {
            let result = output.execute(input.clone()).await;
            assert!(result.is_error, "input {input} should fail");
            assert!(result.content.contains(expected), "input {input}: {}", result.content);
        }

        for (input, expected) in [
            (json!({}), "Missing required parameter: shell_id"),
            (json!({"shell_id": "bmissing"}), "Background task not found"),
        ] {
            let result = kill.execute(input.clone()).await;
            assert!(result.is_error, "input {input} should fail");
            assert!(result.content.contains(expected), "input {input}: {}", result.content);
        }
    }

    #[tokio::test]
    async fn large_output_is_truncated_with_more_available() {
        let dir = tempfile::tempdir().unwrap();
        let manager = Arc::new(BackgroundTaskManager::with_temp_dir());
        let (exec, output, _kill, _list) = exec_tool(dir.path(), Arc::clone(&manager));

        let cmd = if cfg!(windows) {
            format!("{}; Write-Output ('x' * 60000)", sleep_ms_cmd(300))
        } else {
            format!(
                "{}; i=0; while [ $i -lt 3000 ]; do printf 'xxxxxxxxxxxxxxxxxxxx\\n'; i=$((i+1)); done",
                sleep_ms_cmd(300)
            )
        };
        let started = exec
            .execute(json!({"cmd": cmd, "shell": test_shell(), "run_in_background": true}))
            .await;
        let id = extract_task_id(&started.content);

        // Wait for the task to really finish writing before reading: the first
        // read is then capped at MAX_READ_BYTES and must report that more
        // remains. Poll the task table instead of sleeping a fixed window so
        // slow shells under parallel test load cannot race the assertion.
        wait_until(Duration::from_secs(60), || {
            manager
                .list()
                .iter()
                .any(|task| task.id == id && task.status != BackgroundTaskStatus::Running)
        })
        .await;
        let first = output.execute(json!({"bash_id": id, "wait": 5000})).await;
        assert!(!first.is_error, "{}", first.content);
        assert!(
            first.content.contains("more output remains"),
            "first read should report remaining output ({} bytes)",
            first.content.len()
        );
        assert!(
            first.content.contains("Status: completed (exit code 0)"),
            "{}",
            first.content
        );
        let second = output.execute(json!({"bash_id": id, "wait": 5000})).await;
        assert!(!second.is_error, "{}", second.content);
        assert!(
            !second.content.contains("(no new output)"),
            "second read should return the remaining bytes: {}",
            second.content
        );
    }

    #[test]
    fn tool_metadata_and_exec_schema_document_background_support() {
        let manager = Arc::new(BackgroundTaskManager::with_temp_dir());
        let output = BashOutputTool::new(Arc::clone(&manager));
        let kill = KillShellTool::new(Arc::clone(&manager));
        let list = ListBackgroundTasksTool::new(manager);

        assert_eq!(output.name(), "BashOutput");
        assert!(matches!(output.category(), ToolCategory::Info));
        assert_eq!(output.input_schema()["required"], json!(["bash_id"]));
        assert_eq!(kill.name(), "KillShell");
        assert!(matches!(kill.category(), ToolCategory::Exec));
        assert_eq!(kill.input_schema()["required"], json!(["shell_id"]));
        assert_eq!(list.name(), "ListBackgroundTasks");
        assert!(matches!(list.category(), ToolCategory::Info));
        assert!(list.is_concurrency_safe(&json!({})));
        // Legacy tools point at the unified TaskOutput / TaskStop entry points
        // while keeping their own schemas and behavior.
        assert!(output.description().contains("TaskOutput"), "{}", output.description());
        assert!(kill.description().contains("TaskStop"), "{}", kill.description());
        assert!(list.description().contains("TaskList"), "{}", list.description());

        let exec = ExecCommandTool::new(std::env::temp_dir());
        let schema = exec.input_schema();
        assert_eq!(schema["properties"]["run_in_background"]["type"], "boolean");
        assert!(exec.description().contains("run_in_background"));
        assert!(exec.description().contains("BashOutput"));
        assert!(exec.description().contains("KillShell"));
        assert!(exec.description().contains("TaskOutput"), "{}", exec.description());
        assert!(exec.description().contains("TaskStop"), "{}", exec.description());
        assert!(exec.description().contains("do not poll"), "{}", exec.description());
    }
}

#[cfg(test)]
mod observer_tests {
    use super::*;
    use std::sync::Mutex;

    use aion_config::shell::resolve_shell;

    #[derive(Default)]
    struct RecordingObserver {
        updates: Mutex<Vec<BackgroundTaskUpdate>>,
        observed: Mutex<Vec<String>>,
    }

    impl RecordingObserver {
        fn updates(&self) -> Vec<BackgroundTaskUpdate> {
            self.updates.lock().unwrap().clone()
        }

        fn observed(&self) -> Vec<String> {
            self.observed.lock().unwrap().clone()
        }
    }

    impl BackgroundTaskObserver for RecordingObserver {
        fn on_background_task_update(&self, update: &BackgroundTaskUpdate) {
            self.updates.lock().unwrap().push(update.clone());
        }

        fn on_background_task_observed(&self, task_id: &str) {
            self.observed.lock().unwrap().push(task_id.to_string());
        }
    }

    fn test_shell() -> &'static str {
        if cfg!(windows) { "powershell" } else { "sh" }
    }

    fn ok_cmd() -> String {
        if cfg!(windows) {
            "Write-Output done".to_string()
        } else {
            "printf 'done\\n'".to_string()
        }
    }

    fn failed_cmd() -> String {
        if cfg!(windows) {
            "Write-Output boom; exit 3".to_string()
        } else {
            "printf 'boom\\n'; exit 3".to_string()
        }
    }

    fn long_cmd() -> String {
        if cfg!(windows) {
            "Start-Sleep -Seconds 30".to_string()
        } else {
            "sleep 30".to_string()
        }
    }

    async fn wait_for_updates(observer: &RecordingObserver, count: usize) -> Vec<BackgroundTaskUpdate> {
        let deadline = Instant::now() + Duration::from_secs(10);
        while Instant::now() < deadline {
            let updates = observer.updates();
            if updates.len() >= count {
                return updates;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        panic!("expected {count} background task updates, got {:?}", observer.updates());
    }

    fn manager_with(observer: Arc<RecordingObserver>) -> BackgroundTaskManager {
        BackgroundTaskManager::with_temp_dir().with_observer(observer)
    }

    #[tokio::test]
    async fn natural_exit_emits_one_terminal_update_without_tool_refresh() {
        let dir = tempfile::tempdir().unwrap();
        let observer = Arc::new(RecordingObserver::default());
        let manager = Arc::new(manager_with(observer.clone()));
        let shell = resolve_shell(Some(test_shell())).unwrap();
        let snapshot = manager.spawn(&ok_cmd(), &shell, dir.path(), &HashMap::new()).unwrap();

        let updates = wait_for_updates(&observer, 1).await;
        let update = &updates[0];
        assert_eq!(update.task_id, snapshot.id);
        assert_eq!(update.status, BackgroundTaskStatus::Completed);
        assert_eq!(update.exit_code, Some(0));
        assert_eq!(update.output_path, snapshot.output_path);
        assert!(update.output_path.exists());

        // Later lazy refresh paths must not emit the same terminal update again.
        let _ = manager.list();
        let _ = manager.read(&snapshot.id, None, 0).await.unwrap();
        let _ = manager.kill(&snapshot.id).await.unwrap();
        tokio::time::sleep(Duration::from_millis(150)).await;
        assert_eq!(
            observer.updates().len(),
            1,
            "terminal update must be emitted exactly once"
        );
    }

    #[tokio::test]
    async fn nonzero_exit_emits_failed_update_with_exit_code() {
        let dir = tempfile::tempdir().unwrap();
        let observer = Arc::new(RecordingObserver::default());
        let manager = Arc::new(manager_with(observer.clone()));
        let shell = resolve_shell(Some(test_shell())).unwrap();
        let snapshot = manager
            .spawn(&failed_cmd(), &shell, dir.path(), &HashMap::new())
            .unwrap();

        let updates = wait_for_updates(&observer, 1).await;
        assert_eq!(updates[0].task_id, snapshot.id);
        assert_eq!(updates[0].status, BackgroundTaskStatus::Failed);
        assert_eq!(updates[0].exit_code, Some(3));
    }

    #[tokio::test]
    async fn kill_emits_single_killed_update_and_watcher_does_not_duplicate() {
        let dir = tempfile::tempdir().unwrap();
        let observer = Arc::new(RecordingObserver::default());
        let manager = Arc::new(manager_with(observer.clone()));
        let shell = resolve_shell(Some(test_shell())).unwrap();
        let snapshot = manager.spawn(&long_cmd(), &shell, dir.path(), &HashMap::new()).unwrap();

        let killed = manager.kill(&snapshot.id).await.unwrap();
        assert_eq!(killed.status, BackgroundTaskStatus::Killed);
        let updates = wait_for_updates(&observer, 1).await;
        assert_eq!(updates[0].task_id, snapshot.id);
        assert_eq!(updates[0].status, BackgroundTaskStatus::Killed);
        assert_eq!(updates[0].exit_code, None);

        // Let several watcher ticks run: no duplicate update.
        tokio::time::sleep(Duration::from_millis(250)).await;
        assert_eq!(
            observer.updates().len(),
            1,
            "kill must not double-emit with the watcher"
        );
    }

    #[tokio::test]
    async fn manager_without_observer_still_refreshes_lazily() {
        let dir = tempfile::tempdir().unwrap();
        let manager = Arc::new(BackgroundTaskManager::with_temp_dir());
        let shell = resolve_shell(Some(test_shell())).unwrap();
        let snapshot = manager.spawn(&ok_cmd(), &shell, dir.path(), &HashMap::new()).unwrap();

        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let listed = manager.list();
            if listed[0].status == BackgroundTaskStatus::Completed {
                assert_eq!(listed[0].id, snapshot.id);
                break;
            }
            assert!(Instant::now() < deadline, "task did not complete");
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    }

    #[tokio::test]
    async fn manager_drop_emits_no_terminal_update() {
        let dir = tempfile::tempdir().unwrap();
        let observer = Arc::new(RecordingObserver::default());
        {
            let manager = manager_with(observer.clone());
            let shell = resolve_shell(Some(test_shell())).unwrap();
            manager.spawn(&long_cmd(), &shell, dir.path(), &HashMap::new()).unwrap();
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
        assert!(
            observer.updates().is_empty(),
            "dropping the manager must not emit terminal updates"
        );
    }

    #[tokio::test]
    async fn read_reports_terminal_state_as_observed() {
        let dir = tempfile::tempdir().unwrap();
        let observer = Arc::new(RecordingObserver::default());
        let manager = Arc::new(manager_with(observer.clone()));
        let shell = resolve_shell(Some(test_shell())).unwrap();
        let snapshot = manager.spawn(&ok_cmd(), &shell, dir.path(), &HashMap::new()).unwrap();

        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let read = manager.read(&snapshot.id, None, 0).await.unwrap();
            assert!(
                read.snapshot.status != BackgroundTaskStatus::Running || Instant::now() < deadline,
                "task did not finish"
            );
            if read.snapshot.status != BackgroundTaskStatus::Running {
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }

        assert!(
            observer.observed().contains(&snapshot.id),
            "read of a terminal task must report it as observed: {:?}",
            observer.observed()
        );
    }

    #[tokio::test]
    async fn kill_reports_terminal_state_as_observed() {
        let dir = tempfile::tempdir().unwrap();
        let observer = Arc::new(RecordingObserver::default());
        let manager = Arc::new(manager_with(observer.clone()));
        let shell = resolve_shell(Some(test_shell())).unwrap();
        let snapshot = manager.spawn(&long_cmd(), &shell, dir.path(), &HashMap::new()).unwrap();

        let killed = manager.kill(&snapshot.id).await.unwrap();
        assert_eq!(killed.status, BackgroundTaskStatus::Killed);
        assert!(
            observer.observed().contains(&snapshot.id),
            "kill must report the task as observed: {:?}",
            observer.observed()
        );

        // Killing an already-terminal task also reports observation.
        let again = manager.kill(&snapshot.id).await.unwrap();
        assert_eq!(again.status, BackgroundTaskStatus::Killed);
        assert_eq!(
            observer.observed().iter().filter(|id| *id == &snapshot.id).count(),
            2,
            "each terminal kill result reports observation"
        );
    }

    #[tokio::test]
    async fn list_reports_only_terminal_tasks_as_observed() {
        let dir = tempfile::tempdir().unwrap();
        let observer = Arc::new(RecordingObserver::default());
        let manager = Arc::new(manager_with(observer.clone()));
        let shell = resolve_shell(Some(test_shell())).unwrap();
        let done = manager.spawn(&ok_cmd(), &shell, dir.path(), &HashMap::new()).unwrap();
        let running = manager.spawn(&long_cmd(), &shell, dir.path(), &HashMap::new()).unwrap();

        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let listed = manager.list();
            let done_finished = listed
                .iter()
                .find(|task| task.id == done.id)
                .is_some_and(|task| task.status == BackgroundTaskStatus::Completed);
            if done_finished {
                break;
            }
            assert!(Instant::now() < deadline, "task did not finish");
            tokio::time::sleep(Duration::from_millis(25)).await;
        }

        let observed = observer.observed();
        assert!(
            observed.contains(&done.id),
            "terminal task must be observed: {observed:?}"
        );
        assert!(
            !observed.contains(&running.id),
            "running task must not be observed: {observed:?}"
        );
        let _ = manager.kill(&running.id).await;
    }
}

#[cfg(test)]
mod cancel_wait_tests {
    use std::collections::HashMap;
    use std::time::{Duration, Instant};

    use async_trait::async_trait;
    use serde_json::json;
    use tokio::sync::watch;

    use aion_config::shell::resolve_shell;

    use super::*;
    use crate::Tool;
    use crate::background_tools::BashOutputTool;
    use crate::tool::CancelWait;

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

    fn test_shell() -> &'static str {
        if cfg!(windows) { "powershell" } else { "sh" }
    }

    fn long_cmd() -> &'static str {
        if cfg!(windows) {
            "Start-Sleep -Seconds 30"
        } else {
            "sleep 30"
        }
    }

    fn quiet_exit_cmd() -> &'static str {
        if cfg!(windows) {
            "Start-Sleep -Milliseconds 300"
        } else {
            "sleep 0.3"
        }
    }

    #[test]
    fn bash_output_wait_limit_is_ten_minutes() {
        assert_eq!(MAX_WAIT_MS, 600_000);
        let manager = Arc::new(BackgroundTaskManager::with_temp_dir());
        let tool = BashOutputTool::new(manager);
        assert!(tool.description().contains("0-600000"), "{}", tool.description());
        let schema = tool.input_schema();
        let wait_description = schema["properties"]["wait"]["description"].as_str().unwrap_or_default();
        assert!(wait_description.contains("0-600000"), "{wait_description}");
    }

    #[tokio::test]
    async fn cancellable_wait_returns_promptly_with_running_snapshot() {
        let dir = tempfile::tempdir().unwrap();
        let manager = Arc::new(BackgroundTaskManager::with_temp_dir());
        let shell = resolve_shell(Some(test_shell())).unwrap();
        let snapshot = manager.spawn(long_cmd(), &shell, dir.path(), &HashMap::new()).unwrap();
        let cancel = Arc::new(TestCancel::new());

        let reader = {
            let manager = Arc::clone(&manager);
            let cancel = Arc::clone(&cancel);
            let id = snapshot.id.clone();
            tokio::spawn(async move {
                let started = Instant::now();
                let read = manager
                    .read_with_cancel(&id, None, 600_000, Some(cancel.as_ref() as &dyn CancelWait))
                    .await
                    .unwrap();
                (read, started.elapsed())
            })
        };
        tokio::time::sleep(Duration::from_millis(50)).await;
        cancel.cancel();
        let (read, elapsed) = tokio::time::timeout(Duration::from_secs(2), reader)
            .await
            .expect("cancelled wait must return promptly")
            .unwrap();
        assert_eq!(read.snapshot.status, BackgroundTaskStatus::Running);
        assert!(elapsed < Duration::from_secs(2), "wait took {elapsed:?}");
        let _ = manager.kill(&snapshot.id).await;
    }

    #[tokio::test]
    async fn already_cancelled_wait_returns_immediately() {
        let dir = tempfile::tempdir().unwrap();
        let manager = BackgroundTaskManager::with_temp_dir();
        let shell = resolve_shell(Some(test_shell())).unwrap();
        let snapshot = manager.spawn(long_cmd(), &shell, dir.path(), &HashMap::new()).unwrap();
        let cancel = TestCancel::new();
        cancel.cancel();

        let started = Instant::now();
        let read = manager
            .read_with_cancel(&snapshot.id, None, 600_000, Some(&cancel))
            .await
            .unwrap();
        let elapsed = started.elapsed();
        assert_eq!(read.snapshot.status, BackgroundTaskStatus::Running);
        assert!(elapsed < Duration::from_millis(500), "wait took {elapsed:?}");
        let _ = manager.kill(&snapshot.id).await;
    }

    #[tokio::test]
    async fn wait_still_returns_on_timeout_without_cancel() {
        let dir = tempfile::tempdir().unwrap();
        let manager = BackgroundTaskManager::with_temp_dir();
        let shell = resolve_shell(Some(test_shell())).unwrap();
        let snapshot = manager.spawn(long_cmd(), &shell, dir.path(), &HashMap::new()).unwrap();

        let started = Instant::now();
        let read = manager.read_with_cancel(&snapshot.id, None, 150, None).await.unwrap();
        let elapsed = started.elapsed();
        assert_eq!(read.snapshot.status, BackgroundTaskStatus::Running);
        assert!(
            elapsed >= Duration::from_millis(100),
            "returned before timeout: {elapsed:?}"
        );
        assert!(elapsed < Duration::from_secs(2), "timeout wait took {elapsed:?}");
        let _ = manager.kill(&snapshot.id).await;
    }

    #[tokio::test]
    async fn long_wait_returns_early_when_task_completes() {
        let dir = tempfile::tempdir().unwrap();
        let manager = BackgroundTaskManager::with_temp_dir();
        let shell = resolve_shell(Some(test_shell())).unwrap();
        // Quiet command: no output arrives, so only the exit ends the wait.
        let snapshot = manager
            .spawn(quiet_exit_cmd(), &shell, dir.path(), &HashMap::new())
            .unwrap();

        let started = Instant::now();
        let read = manager
            .read_with_cancel(&snapshot.id, None, 600_000, None)
            .await
            .unwrap();
        let elapsed = started.elapsed();
        assert_eq!(read.snapshot.status, BackgroundTaskStatus::Completed);
        assert!(
            elapsed < Duration::from_secs(10),
            "wait did not end on completion: {elapsed:?}"
        );
    }

    #[tokio::test]
    async fn bash_output_tool_stops_waiting_when_cancelled() {
        let dir = tempfile::tempdir().unwrap();
        let manager = Arc::new(BackgroundTaskManager::with_temp_dir());
        let shell = resolve_shell(Some(test_shell())).unwrap();
        let snapshot = manager.spawn(long_cmd(), &shell, dir.path(), &HashMap::new()).unwrap();
        let tool = Arc::new(BashOutputTool::new(Arc::clone(&manager)));
        let cancel = Arc::new(TestCancel::new());

        let reader = {
            let tool = Arc::clone(&tool);
            let cancel = Arc::clone(&cancel);
            let id = snapshot.id.clone();
            tokio::spawn(async move {
                let started = Instant::now();
                let output = tool
                    .execute_with_call_id_and_cancel(
                        json!({"bash_id": id, "wait": 9_999_999}),
                        "call_cancel",
                        Some(cancel.as_ref() as &dyn CancelWait),
                    )
                    .await;
                (output, started.elapsed())
            })
        };
        tokio::time::sleep(Duration::from_millis(50)).await;
        cancel.cancel();
        let (output, elapsed) = tokio::time::timeout(Duration::from_secs(2), reader)
            .await
            .expect("BashOutput must return promptly on cancel")
            .unwrap();
        assert!(!output.result.is_error, "{}", output.result.content);
        assert!(
            output.result.content.contains("Status: running"),
            "{}",
            output.result.content
        );
        assert!(elapsed < Duration::from_secs(2), "wait took {elapsed:?}");
        let _ = manager.kill(&snapshot.id).await;
    }
}

#[cfg(test)]
mod auto_background_grace_tests {
    use super::*;
    use std::collections::HashMap;
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    use aion_config::shell::resolve_shell;

    fn test_shell() -> &'static str {
        if cfg!(windows) { "cmd" } else { "sh" }
    }

    #[derive(Default)]
    struct GraceObserver {
        updates: Mutex<Vec<BackgroundTaskUpdate>>,
    }

    impl GraceObserver {
        fn updates(&self) -> Vec<BackgroundTaskUpdate> {
            self.updates.lock().unwrap().clone()
        }
    }

    impl BackgroundTaskObserver for GraceObserver {
        fn on_background_task_update(&self, update: &BackgroundTaskUpdate) {
            self.updates.lock().unwrap().push(update.clone());
        }
    }

    fn quick_cmd() -> String {
        if cfg!(windows) {
            "echo grace_quick".to_string()
        } else {
            "printf 'grace_quick\\n'".to_string()
        }
    }

    fn long_cmd() -> String {
        if cfg!(windows) {
            "echo grace_early & ping -n 3 127.0.0.1 > nul".to_string()
        } else {
            "printf 'grace_early\\n'; sleep 2".to_string()
        }
    }

    #[tokio::test]
    async fn spawn_with_grace_returns_exited_without_creating_a_task() {
        let dir = tempfile::tempdir().unwrap();
        let observer = Arc::new(GraceObserver::default());
        let manager = BackgroundTaskManager::with_temp_dir().with_observer(observer.clone());
        let shell = resolve_shell(Some(test_shell())).unwrap();

        let outcome = manager
            .spawn_with_grace(
                &quick_cmd(),
                &shell,
                dir.path(),
                &HashMap::new(),
                Duration::from_secs(5),
                None,
            )
            .await
            .expect("quick command must exit within grace");

        match outcome {
            GraceOutcome::Exited {
                exit_code,
                stdout,
                stderr,
            } => {
                assert_eq!(exit_code, Some(0));
                assert!(String::from_utf8_lossy(&stdout).contains("grace_quick"));
                assert!(stderr.is_empty());
            }
            other => panic!("expected Exited, got {other:?}"),
        }
        assert!(manager.list().is_empty(), "early exit must not create a task");
        let leftover = std::fs::read_dir(manager.log_dir())
            .map(|iter| iter.count())
            .unwrap_or(0);
        assert_eq!(leftover, 0, "early exit must remove the temporary task log");
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert!(
            observer.updates().is_empty(),
            "early exit must not emit terminal updates: {:?}",
            observer.updates()
        );
    }

    #[tokio::test]
    async fn spawn_with_grace_promotes_and_watcher_emits_one_terminal_update() {
        let dir = tempfile::tempdir().unwrap();
        let observer = Arc::new(GraceObserver::default());
        let manager = Arc::new(BackgroundTaskManager::with_temp_dir().with_observer(observer.clone()));
        let shell = resolve_shell(Some(test_shell())).unwrap();

        let outcome = manager
            .spawn_with_grace(
                &long_cmd(),
                &shell,
                dir.path(),
                &HashMap::new(),
                Duration::from_millis(250),
                None,
            )
            .await
            .expect("long command must promote");
        let snapshot = match outcome {
            GraceOutcome::Promoted(snapshot) => snapshot,
            other => panic!("expected Promoted, got {other:?}"),
        };
        assert_eq!(snapshot.status, BackgroundTaskStatus::Running);
        assert!(snapshot.id.starts_with('b'));
        assert!(snapshot.output_path.exists());
        let listed = manager.list();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].id, snapshot.id);

        // Early output is readable from offset 0 (includes pre-promotion bytes).
        let deadline = Instant::now() + Duration::from_secs(10);
        let mut combined = String::new();
        loop {
            let read = manager.read(&snapshot.id, None, 0).await.unwrap();
            combined.push_str(&read.output);
            if combined.contains("grace_early") {
                break;
            }
            assert!(Instant::now() < deadline, "early output missing: {combined:?}");
            tokio::time::sleep(Duration::from_millis(25)).await;
        }

        let deadline = Instant::now() + Duration::from_secs(15);
        loop {
            let updates = observer.updates();
            if !updates.is_empty() {
                assert_eq!(updates.len(), 1, "watcher must emit exactly one terminal update");
                assert_eq!(updates[0].task_id, snapshot.id);
                assert_eq!(updates[0].status, BackgroundTaskStatus::Completed);
                assert_eq!(updates[0].exit_code, Some(0));
                break;
            }
            assert!(
                Instant::now() < deadline,
                "promoted task watcher did not emit a terminal update"
            );
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    }
}
