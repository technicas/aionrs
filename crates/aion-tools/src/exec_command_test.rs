use super::*;

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn description_does_not_hardcode_auto_background_grace_default() {
        let tool = ExecCommandTool::new(std::env::temp_dir());
        let description = tool.description();
        assert!(description.contains("configurable grace period"), "{description}");
        assert!(!description.contains("default 30s"), "{description}");
    }

    #[tokio::test]
    async fn execute_echo_returns_stdout() {
        let tool = ExecCommandTool::new(std::env::temp_dir());
        let input = json!({"cmd": "echo hello_exec_command"});
        let result = tool.execute(input).await;
        assert!(!result.is_error, "unexpected error: {}", result.content);
        assert!(result.content.contains("hello_exec_command"));
    }

    #[tokio::test]
    async fn execute_invalid_command_returns_error() {
        let tool = ExecCommandTool::new(std::env::temp_dir());
        let input = json!({"cmd": "nonexistent_command_xyz_123"});
        let result = tool.execute(input).await;
        assert!(result.is_error);
    }

    #[tokio::test]
    async fn execute_respects_cwd() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("cwd_proof.txt"), "proof").unwrap();
        let tool = ExecCommandTool::new(dir.path().to_path_buf());
        let cmd = if cfg!(windows) {
            "type cwd_proof.txt"
        } else {
            "cat cwd_proof.txt"
        };
        let input = json!({"cmd": cmd});
        let result = tool.execute(input).await;
        assert!(!result.is_error, "unexpected error: {}", result.content);
        assert!(
            result.content.contains("proof"),
            "ExecCommandTool should execute in injected cwd, got: {}",
            result.content
        );
    }

    #[tokio::test]
    async fn execute_injects_runtime_env() {
        let tool = ExecCommandTool::new_with_env(
            std::env::temp_dir(),
            vec![("AION_RUNTIME_ENV_TEST".to_string(), "exec-env-value".to_string())],
        );
        #[cfg(windows)]
        let input = json!({"cmd": "Write-Output $env:AION_RUNTIME_ENV_TEST", "shell": "powershell"});
        #[cfg(not(windows))]
        let input = json!({"cmd": "printf '%s' \"$AION_RUNTIME_ENV_TEST\"", "shell": "sh"});

        let result = tool.execute(input).await;

        assert!(!result.is_error, "unexpected error: {}", result.content);
        assert!(result.content.contains("exec-env-value"));
    }

    #[tokio::test]
    async fn execute_timeout_preserves_stdout_emitted_before_timeout() {
        let tool = ExecCommandTool::new(std::env::temp_dir());
        // Use cmd on Windows: PowerShell cold start can exceed the 1500ms
        // timeout under load before this script even begins to run.
        #[cfg(windows)]
        let input = json!({
            "cmd": "echo aion_stdout_before_timeout & ping -n 6 127.0.0.1 > nul",
            "shell": "cmd",
            "timeout": 1500
        });
        #[cfg(not(windows))]
        let input = json!({
            "cmd": "printf 'aion_stdout_before_timeout\\n'; sleep 5",
            "timeout": 1500
        });

        let result = tool.execute(input).await;

        assert!(result.is_error, "timeout should be an error: {}", result.content);
        assert!(
            result.content.contains("Command timed out after 1500ms"),
            "timeout message missing: {}",
            result.content
        );
        assert!(
            result.content.contains("STDOUT:\n") && result.content.contains("aion_stdout_before_timeout"),
            "stdout emitted before timeout should be preserved, got: {}",
            result.content
        );
    }

    #[tokio::test]
    async fn execute_timeout_preserves_stderr_emitted_before_timeout() {
        let tool = ExecCommandTool::new(std::env::temp_dir());
        // Use cmd on Windows: PowerShell cold start can exceed the 1500ms
        // timeout under load before this script even begins to run.
        #[cfg(windows)]
        let input = json!({
            "cmd": "echo aion_stderr_before_timeout 1>&2 & ping -n 6 127.0.0.1 > nul",
            "shell": "cmd",
            "timeout": 1500
        });
        #[cfg(not(windows))]
        let input = json!({
            "cmd": "printf 'aion_stderr_before_timeout\\n' >&2; sleep 5",
            "timeout": 1500
        });

        let result = tool.execute(input).await;

        assert!(result.is_error, "timeout should be an error: {}", result.content);
        assert!(
            result.content.contains("Command timed out after 1500ms"),
            "timeout message missing: {}",
            result.content
        );
        assert!(
            result.content.contains("STDERR:\n") && result.content.contains("aion_stderr_before_timeout"),
            "stderr emitted before timeout should be preserved, got: {}",
            result.content
        );
    }

    #[tokio::test]
    async fn execute_timeout_omits_output_after_timeout() {
        let tool = ExecCommandTool::new(std::env::temp_dir());
        // Use cmd on Windows: PowerShell cold start can exceed the 1500ms
        // timeout under load before this script even begins to run.
        #[cfg(windows)]
        let input = json!({
            "cmd": "echo aion_before_timeout & ping -n 6 127.0.0.1 > nul & echo aion_after_timeout",
            "shell": "cmd",
            "timeout": 1500
        });
        #[cfg(not(windows))]
        let input = json!({
            "cmd": "printf 'aion_before_timeout\\n'; sleep 5; printf 'aion_after_timeout\\n'",
            "timeout": 1500
        });

        let result = tool.execute(input).await;

        assert!(result.is_error, "timeout should be an error: {}", result.content);
        assert!(
            result.content.contains("Command timed out after 1500ms"),
            "timeout message missing: {}",
            result.content
        );
        assert!(
            result.content.contains("aion_before_timeout"),
            "output emitted before timeout should be preserved, got: {}",
            result.content
        );
        assert!(
            !result.content.contains("aion_after_timeout"),
            "output after timeout should not be present, got: {}",
            result.content
        );
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn execute_powershell_write_output_returns_stdout() {
        let tool = ExecCommandTool::new(std::env::temp_dir());
        let input = json!({
            "cmd": "Write-Output aion_powershell_stdout_probe",
            "shell": "powershell"
        });

        let result = tool.execute(input).await;

        assert!(!result.is_error, "unexpected error: {}", result.content);
        assert!(
            result.content.contains("STDOUT:\n") && result.content.contains("aion_powershell_stdout_probe"),
            "PowerShell stdout should be preserved, got: {}",
            result.content
        );
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn execute_powershell_echo_quoted_message_returns_stdout() {
        let tool = ExecCommandTool::new(std::env::temp_dir());
        let input = json!({
            "cmd": "echo \"message\"",
            "shell": "powershell"
        });

        let result = tool.execute(input).await;

        assert!(!result.is_error, "unexpected error: {}", result.content);
        assert!(
            result.content.contains("STDOUT:\n") && result.content.contains("message"),
            "PowerShell quoted echo stdout should be preserved, got: {}",
            result.content
        );
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn execute_cmd_echo_returns_stdout() {
        let tool = ExecCommandTool::new(std::env::temp_dir());
        let input = json!({
            "cmd": "echo aion_cmd_stdout_probe",
            "shell": "cmd"
        });

        let result = tool.execute(input).await;

        assert!(!result.is_error, "unexpected error: {}", result.content);
        assert!(
            result.content.contains("STDOUT:\n") && result.content.contains("aion_cmd_stdout_probe"),
            "cmd stdout should be preserved, got: {}",
            result.content
        );
    }
}

#[tokio::test]
async fn explicit_approval_flag_defaults_off_and_is_settable() {
    let cwd = std::env::temp_dir();
    let default_tool = ExecCommandTool::new(cwd.clone());
    assert!(!default_tool.requires_explicit_approval());

    let forced = ExecCommandTool::new(cwd.clone()).with_explicit_approval(true);
    assert!(forced.requires_explicit_approval());

    let background_tasks = Arc::new(BackgroundTaskManager::with_temp_dir());
    let with_bg = ExecCommandTool::new_with_background_tasks(cwd.clone(), Vec::new(), background_tasks)
        .with_explicit_approval(true);
    assert!(with_explicit_approval_enabled(&with_bg));

    // The flag does not change execution behavior on its own.
    let result = ExecCommandTool::new(cwd)
        .with_explicit_approval(true)
        .execute(serde_json::json!({ "cmd": "echo p1070-flag-ok" }))
        .await;
    assert!(!result.is_error, "{}", result.content);
    assert!(result.content.contains("p1070-flag-ok"), "{}", result.content);
}

fn with_explicit_approval_enabled(tool: &ExecCommandTool) -> bool {
    use crate::Tool;
    tool.requires_explicit_approval()
}

// ---------------------------------------------------------------------------
// Auto-background + sleep guard
// ---------------------------------------------------------------------------

use crate::background::BackgroundTaskStatus;

fn fast_input(cmd: &str) -> serde_json::Value {
    if cfg!(windows) {
        serde_json::json!({ "cmd": cmd, "shell": "cmd" })
    } else {
        serde_json::json!({ "cmd": cmd })
    }
}

fn background_tool(dir: &std::path::Path, manager: Arc<BackgroundTaskManager>) -> ExecCommandTool {
    ExecCommandTool::new_with_background_tasks(dir.to_path_buf(), Vec::new(), manager)
}

#[tokio::test]
async fn auto_background_quick_command_returns_foreground_format_without_task() {
    let dir = tempfile::tempdir().unwrap();
    let manager = Arc::new(BackgroundTaskManager::with_temp_dir());
    let tool = background_tool(dir.path(), Arc::clone(&manager)).with_auto_background_ms(5_000);
    let cmd = if cfg!(windows) {
        "echo auto_bg_quick"
    } else {
        "printf 'auto_bg_quick\\n'"
    };

    let result = tool.execute(fast_input(cmd)).await;

    assert!(!result.is_error, "{}", result.content);
    assert!(
        result.content.starts_with("Exit code: 0\nSTDOUT:\n"),
        "{}",
        result.content
    );
    assert!(result.content.contains("auto_bg_quick"), "{}", result.content);
    assert!(result.content.contains("STDERR:\n"), "{}", result.content);
    assert!(
        !result.content.contains("moved to the background"),
        "{}",
        result.content
    );
    assert!(manager.list().is_empty(), "early exit must not leave a task");
    let leftover = std::fs::read_dir(manager.log_dir())
        .map(|iter| iter.count())
        .unwrap_or(0);
    assert_eq!(leftover, 0, "early exit must remove the temporary log");
}

#[tokio::test]
async fn auto_background_promotes_long_command_and_reports_start_prefix() {
    let dir = tempfile::tempdir().unwrap();
    let manager = Arc::new(BackgroundTaskManager::with_temp_dir());
    let tool = background_tool(dir.path(), Arc::clone(&manager)).with_auto_background_ms(300);
    let cmd = if cfg!(windows) {
        "echo auto_bg_early & ping -n 6 127.0.0.1 > nul"
    } else {
        "printf 'auto_bg_early\\n'; exec tail -f /dev/null"
    };

    let result = tool.execute(fast_input(cmd)).await;

    assert!(!result.is_error, "{}", result.content);
    let lines: Vec<&str> = result.content.lines().collect();
    assert!(
        lines[0].contains("Command still running after 300ms; moved to the background automatically"),
        "{:?}",
        lines[0]
    );
    let id = lines
        .iter()
        .find_map(|line| line.strip_prefix("Command running in background with ID: "))
        .unwrap_or_else(|| panic!("missing start prefix line: {}", result.content))
        .trim()
        .to_string();
    assert!(id.starts_with('b'), "{id}");
    assert!(result.content.contains("TaskOutput"), "{}", result.content);
    assert!(result.content.contains("Monitor"), "{}", result.content);
    let listed = manager.list();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].id, id);
    assert_eq!(listed[0].status, BackgroundTaskStatus::Running);

    // Output produced before/after promotion is readable from the shared cursor.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    let mut combined = String::new();
    loop {
        let read = manager.read(&id, None, 0).await.unwrap();
        combined.push_str(&read.output);
        if combined.contains("auto_bg_early") {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "early output missing: {combined:?}"
        );
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }

    let killed = manager.kill(&id).await.unwrap();
    assert_eq!(killed.status, BackgroundTaskStatus::Killed);
}

#[tokio::test]
async fn auto_background_explicit_timeout_is_never_promoted() {
    let dir = tempfile::tempdir().unwrap();
    let manager = Arc::new(BackgroundTaskManager::with_temp_dir());
    let tool = background_tool(dir.path(), Arc::clone(&manager)).with_auto_background_ms(200);
    let cmd = if cfg!(windows) {
        "ping -n 6 127.0.0.1 > nul"
    } else {
        "sleep 4"
    };
    let mut input = fast_input(cmd);
    input["timeout"] = serde_json::json!(400);

    let result = tool.execute(input).await;

    assert!(result.is_error, "{}", result.content);
    assert!(
        result.content.contains("Command timed out after 400ms"),
        "{}",
        result.content
    );
    assert!(
        !result.content.contains("moved to the background"),
        "{}",
        result.content
    );
    assert!(manager.list().is_empty(), "explicit timeout must not promote");
}

#[tokio::test]
async fn auto_background_zero_disables_promotion() {
    let dir = tempfile::tempdir().unwrap();
    let manager = Arc::new(BackgroundTaskManager::with_temp_dir());
    let tool = background_tool(dir.path(), Arc::clone(&manager));
    let cmd = if cfg!(windows) {
        "ping -n 2 127.0.0.1 > nul & echo auto_bg_zero_done"
    } else {
        "sleep 0.8; printf 'auto_bg_zero_done\\n'"
    };

    let result = tool.execute(fast_input(cmd)).await;

    assert!(!result.is_error, "{}", result.content);
    assert!(result.content.starts_with("Exit code: 0"), "{}", result.content);
    assert!(result.content.contains("auto_bg_zero_done"), "{}", result.content);
    assert!(manager.list().is_empty(), "auto_background_ms=0 must not promote");
}

#[tokio::test]
async fn auto_background_skips_sleep_class_commands() {
    let dir = tempfile::tempdir().unwrap();
    let manager = Arc::new(BackgroundTaskManager::with_temp_dir());
    let tool = background_tool(dir.path(), Arc::clone(&manager))
        .with_auto_background_ms(100)
        .with_sleep_guard_ms(0);
    let input = if cfg!(windows) {
        serde_json::json!({
            "cmd": "Start-Sleep -Milliseconds 700; Write-Output auto_bg_slept",
            "shell": "powershell"
        })
    } else {
        serde_json::json!({ "cmd": "sleep 0.7; printf 'auto_bg_slept\\n'" })
    };

    let result = tool.execute(input).await;

    assert!(!result.is_error, "{}", result.content);
    assert!(result.content.starts_with("Exit code: 0"), "{}", result.content);
    assert!(result.content.contains("auto_bg_slept"), "{}", result.content);
    assert!(manager.list().is_empty(), "sleep-class commands must not be promoted");
}

#[tokio::test]
async fn auto_background_without_task_manager_runs_foreground() {
    let dir = tempfile::tempdir().unwrap();
    let tool = ExecCommandTool::new_with_env(dir.path().to_path_buf(), Vec::new()).with_auto_background_ms(100);
    let cmd = if cfg!(windows) {
        "ping -n 2 127.0.0.1 > nul & echo no_tasks_done"
    } else {
        "sleep 0.8; printf 'no_tasks_done\\n'"
    };

    let result = tool.execute(fast_input(cmd)).await;

    assert!(!result.is_error, "{}", result.content);
    assert!(result.content.contains("no_tasks_done"), "{}", result.content);
    assert!(
        !result.content.contains("moved to the background"),
        "{}",
        result.content
    );
}

#[tokio::test]
async fn auto_background_cancel_during_grace_terminates_and_returns_cancelled() {
    struct GraceCancel {
        cancelled: std::sync::atomic::AtomicBool,
    }

    #[async_trait::async_trait]
    impl CancelWait for GraceCancel {
        fn is_cancelled(&self) -> bool {
            self.cancelled.load(std::sync::atomic::Ordering::Acquire)
        }

        async fn cancelled(&self) {
            while !self.is_cancelled() {
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
        }
    }

    let dir = tempfile::tempdir().unwrap();
    let manager = Arc::new(BackgroundTaskManager::with_temp_dir());
    let tool = background_tool(dir.path(), Arc::clone(&manager)).with_auto_background_ms(5_000);
    let cancel = Arc::new(GraceCancel {
        cancelled: std::sync::atomic::AtomicBool::new(false),
    });
    let flag = Arc::clone(&cancel);
    tokio::spawn(async move {
        tokio::time::sleep(std::time::Duration::from_millis(250)).await;
        flag.cancelled.store(true, std::sync::atomic::Ordering::Release);
    });
    let cmd = if cfg!(windows) {
        "ping -n 30 127.0.0.1 > nul"
    } else {
        "exec tail -f /dev/null"
    };

    let started = std::time::Instant::now();
    let output = tool
        .execute_with_call_id_and_cancel(fast_input(cmd), "call-cancel-grace", Some(cancel.as_ref()))
        .await;

    assert!(output.result.is_error, "{}", output.result.content);
    assert_eq!(output.result.content, "Command cancelled before completion");
    assert!(
        started.elapsed() < std::time::Duration::from_secs(4),
        "took {:?}",
        started.elapsed()
    );
    assert!(
        manager.list().is_empty(),
        "cancelled grace command must not become a task"
    );
}

#[tokio::test]
async fn auto_background_promotes_powershell_command_after_output() {
    let dir = tempfile::tempdir().unwrap();
    let manager = Arc::new(BackgroundTaskManager::with_temp_dir());
    let tool = background_tool(dir.path(), Arc::clone(&manager)).with_auto_background_ms(400);
    let input = if cfg!(windows) {
        serde_json::json!({
            "cmd": "Write-Output 'ps_promoted_marker'; ping -n 8 127.0.0.1 | Out-Null",
            "shell": "powershell"
        })
    } else {
        serde_json::json!({ "cmd": "printf 'ps_promoted_marker\\n'; exec tail -f /dev/null" })
    };

    let result = tool.execute(input).await;

    assert!(!result.is_error, "{}", result.content);
    assert!(
        result.content.contains("moved to the background automatically"),
        "{}",
        result.content
    );
    let id = result
        .content
        .lines()
        .find_map(|line| line.strip_prefix("Command running in background with ID: "))
        .unwrap_or_else(|| panic!("missing id: {}", result.content))
        .trim()
        .to_string();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(15);
    let mut combined = String::new();
    loop {
        let read = manager.read(&id, None, 0).await.unwrap();
        combined.push_str(&read.output);
        if combined.contains("ps_promoted_marker") {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "promoted output missing: {combined:?}"
        );
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }
    let _ = manager.kill(&id).await;
}

#[tokio::test]
async fn auto_background_powershell_quick_command_exits_within_grace() {
    let dir = tempfile::tempdir().unwrap();
    let manager = Arc::new(BackgroundTaskManager::with_temp_dir());
    let tool = background_tool(dir.path(), Arc::clone(&manager)).with_auto_background_ms(10_000);
    let input = if cfg!(windows) {
        serde_json::json!({ "cmd": "Write-Output 'ps_quick_marker'", "shell": "powershell" })
    } else {
        serde_json::json!({ "cmd": "printf 'ps_quick_marker\\n'" })
    };

    let result = tool.execute(input).await;

    assert!(!result.is_error, "{}", result.content);
    assert!(
        result.content.starts_with("Exit code: 0\nSTDOUT:\n"),
        "{}",
        result.content
    );
    assert!(result.content.contains("ps_quick_marker"), "{}", result.content);
    assert!(manager.list().is_empty());
}

#[tokio::test]
async fn auto_background_task_table_full_falls_back_and_promotion_overflow_errors() {
    let dir = tempfile::tempdir().unwrap();
    let manager = Arc::new(BackgroundTaskManager::with_temp_dir());
    let shell = resolve_shell(Some(if cfg!(windows) { "cmd" } else { "sh" })).unwrap();
    let capped = crate::background::MAX_BACKGROUND_TASKS;

    for _ in 0..capped {
        manager
            .spawn("exit 0", &shell, dir.path(), &std::collections::HashMap::new())
            .unwrap();
    }
    assert_eq!(manager.list().len(), capped);
    assert!(!manager.has_capacity());

    // A grace path that reaches promotion while the table is full must stop
    // the spawned process and report an explicit error (no task inserted).
    let long_cmd = if cfg!(windows) {
        "ping -n 30 127.0.0.1 > nul"
    } else {
        "exec tail -f /dev/null"
    };
    let outcome = manager
        .spawn_with_grace(
            long_cmd,
            &shell,
            dir.path(),
            &std::collections::HashMap::new(),
            std::time::Duration::from_millis(250),
            None,
        )
        .await;
    let error = match outcome {
        Err(GraceError::Execution(message)) => message,
        other => panic!("expected promotion overflow error, got {other:?}"),
    };
    assert!(error.contains("Too many background tasks"), "{error}");
    assert!(error.contains("foreground grace period"), "{error}");
    assert_eq!(manager.list().len(), capped, "overflow must not add a task");

    // With the table full the tool falls back to the legacy foreground path.
    let tool = background_tool(dir.path(), Arc::clone(&manager)).with_auto_background_ms(100);
    let cmd = if cfg!(windows) {
        "ping -n 2 127.0.0.1 > nul & echo full_fallback"
    } else {
        "printf 'full_fallback\\n'"
    };
    let result = tool.execute(fast_input(cmd)).await;
    assert!(!result.is_error, "{}", result.content);
    assert!(result.content.contains("full_fallback"), "{}", result.content);
    assert!(
        !result.content.contains("moved to the background"),
        "{}",
        result.content
    );
}

#[tokio::test]
async fn sleep_guard_blocks_long_foreground_sleep_with_guidance() {
    let dir = tempfile::tempdir().unwrap();
    let tool = ExecCommandTool::new(dir.path().to_path_buf()).with_sleep_guard_ms(10_000);
    let input = if cfg!(windows) {
        serde_json::json!({ "cmd": "Start-Sleep -Seconds 30", "shell": "powershell" })
    } else {
        serde_json::json!({ "cmd": "sleep 30" })
    };

    let result = tool.execute(input).await;

    assert!(result.is_error, "{}", result.content);
    assert!(
        result.content.starts_with("Command blocked by sleep guard:"),
        "{}",
        result.content
    );
    assert!(result.content.contains("limit is 10s"), "{}", result.content);
    assert!(result.content.contains("run_in_background=true"), "{}", result.content);
    assert!(result.content.contains("Monitor"), "{}", result.content);
}

#[tokio::test]
async fn sleep_guard_allows_short_sleeps_and_background_sleeps_and_can_be_disabled() {
    let dir = tempfile::tempdir().unwrap();
    let manager = Arc::new(BackgroundTaskManager::with_temp_dir());
    let tool = background_tool(dir.path(), Arc::clone(&manager)).with_sleep_guard_ms(10_000);

    // Short foreground sleep is allowed.
    let short = if cfg!(windows) {
        serde_json::json!({ "cmd": "Start-Sleep -Milliseconds 800; Write-Output short_sleep_ok", "shell": "powershell" })
    } else {
        serde_json::json!({ "cmd": "sleep 0.8; printf 'short_sleep_ok\\n'" })
    };
    let result = tool.execute(short).await;
    assert!(!result.is_error, "{}", result.content);
    assert!(result.content.contains("short_sleep_ok"), "{}", result.content);

    // Background sleep is always allowed.
    let background = if cfg!(windows) {
        serde_json::json!({
            "cmd": "Start-Sleep -Seconds 30",
            "shell": "powershell",
            "run_in_background": true
        })
    } else {
        serde_json::json!({ "cmd": "sleep 30", "run_in_background": true })
    };
    let started = tool.execute(background).await;
    assert!(!started.is_error, "{}", started.content);
    assert!(
        started.content.starts_with("Command running in background with ID: "),
        "{}",
        started.content
    );
    let id = started
        .content
        .lines()
        .next()
        .and_then(|line| line.strip_prefix("Command running in background with ID: "))
        .unwrap()
        .trim()
        .to_string();
    let _ = manager.kill(&id).await;

    // Guard disabled (0): the command reaches the runner (explicit timeout proves it).
    let disabled = ExecCommandTool::new(dir.path().to_path_buf()).with_sleep_guard_ms(0);
    let input = if cfg!(windows) {
        serde_json::json!({ "cmd": "Start-Sleep -Seconds 30", "shell": "powershell", "timeout": 500 })
    } else {
        serde_json::json!({ "cmd": "sleep 30", "timeout": 500 })
    };
    let result = disabled.execute(input).await;
    assert!(result.is_error, "{}", result.content);
    assert!(
        result.content.contains("Command timed out after 500ms"),
        "{}",
        result.content
    );
    assert!(!result.content.contains("sleep guard"), "{}", result.content);
}
