use super::*;

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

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
