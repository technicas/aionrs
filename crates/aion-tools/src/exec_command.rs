use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use serde_json::{Value, json};

use aion_config::shell::{resolve_shell, shell_command_builder};
use aion_process::CommandRunner;
use aion_protocol::events::ToolCategory;
use aion_types::tool::{JsonSchema, ToolResult};

use crate::Tool;
use crate::background::{BackgroundTaskManager, BackgroundTaskSnapshot, GraceError, GraceOutcome};
use crate::background_tools::render_background_start;
use crate::sleep_guard;
use crate::tool::{CancelWait, ToolExecutionOutput};

const DEFAULT_TIMEOUT_MS: u64 = 120_000;
const MAX_TIMEOUT_MS: u64 = 600_000;

pub struct ExecCommandTool {
    cwd: PathBuf,
    runtime_env: HashMap<String, String>,
    tasks: Option<Arc<BackgroundTaskManager>>,
    /// When true, `ExecCommand` (foreground and background) always requires an
    /// explicit per-call approval (see `Tool::requires_explicit_approval`).
    explicit_approval_required: bool,
    /// Foreground auto-background threshold in milliseconds (`0` disables).
    auto_background_ms: u64,
    /// Foreground sleep-guard threshold in milliseconds (`0` disables).
    sleep_guard_ms: u64,
}

impl ExecCommandTool {
    pub fn new(cwd: PathBuf) -> Self {
        Self {
            cwd,
            runtime_env: HashMap::new(),
            tasks: None,
            explicit_approval_required: false,
            auto_background_ms: 0,
            sleep_guard_ms: 0,
        }
    }

    /// Require explicit per-call approval for every ExecCommand invocation
    /// (foreground and `run_in_background`). Wired from
    /// `[tools] exec_command_requires_explicit_approval`.
    pub fn with_explicit_approval(mut self, required: bool) -> Self {
        self.explicit_approval_required = required;
        self
    }

    /// Move a foreground invocation without an explicit timeout to the
    /// background after `ms` milliseconds (`0` disables).
    pub fn with_auto_background_ms(mut self, ms: u64) -> Self {
        self.auto_background_ms = ms;
        self
    }

    /// Reject foreground sleep/wait commands at or above `ms` milliseconds
    /// (`0` disables).
    pub fn with_sleep_guard_ms(mut self, ms: u64) -> Self {
        self.sleep_guard_ms = ms;
        self
    }

    pub fn new_with_env(cwd: PathBuf, runtime_env: Vec<(String, String)>) -> Self {
        Self {
            cwd,
            runtime_env: runtime_env.into_iter().collect(),
            tasks: None,
            explicit_approval_required: false,
            auto_background_ms: 0,
            sleep_guard_ms: 0,
        }
    }

    /// ExecCommand with background-task support (`run_in_background=true`).
    pub fn new_with_background_tasks(
        cwd: PathBuf,
        runtime_env: Vec<(String, String)>,
        tasks: Arc<BackgroundTaskManager>,
    ) -> Self {
        Self {
            cwd,
            runtime_env: runtime_env.into_iter().collect(),
            tasks: Some(tasks),
            explicit_approval_required: false,
            auto_background_ms: 0,
            sleep_guard_ms: 0,
        }
    }

    async fn execute_inner(&self, input: Value, cancel: Option<&dyn CancelWait>) -> ToolResult {
        let Some(command) = input["cmd"].as_str() else {
            return ToolResult {
                content: "Missing required parameter: cmd".to_string(),
                is_error: true,
            };
        };

        let shell = match resolve_shell(input["shell"].as_str()) {
            Ok(shell) => shell,
            Err(err) => {
                return ToolResult {
                    content: format!("Invalid shell: {}", err),
                    is_error: true,
                };
            }
        };
        let run_in_background = match input.get("run_in_background") {
            None | Some(Value::Null) => false,
            Some(Value::Bool(value)) => *value,
            Some(_) => {
                return ToolResult {
                    content: "Invalid parameter: run_in_background must be a boolean".to_string(),
                    is_error: true,
                };
            }
        };
        if run_in_background {
            let Some(tasks) = self.tasks.as_ref() else {
                return ToolResult {
                    content: "Background execution is not available in this session".to_string(),
                    is_error: true,
                };
            };
            return match tasks.spawn(command, &shell, &self.cwd, &self.runtime_env) {
                Ok(snapshot) => ToolResult {
                    content: render_background_start(&snapshot),
                    is_error: false,
                },
                Err(message) => ToolResult {
                    content: message,
                    is_error: true,
                },
            };
        }

        let analysis = sleep_guard::analyze(command, shell.kind);
        if let Some(message) = sleep_guard_message(&analysis, self.sleep_guard_ms) {
            return ToolResult {
                content: message,
                is_error: true,
            };
        }

        tracing::info!(
            cwd = %self.cwd.display(),
            shell_kind = shell.kind.name(),
            shell_path = %shell.path.display(),
            "ExecCommandTool executing"
        );

        let explicit_timeout = input["timeout"].as_u64();
        let timeout_ms = explicit_timeout.unwrap_or(DEFAULT_TIMEOUT_MS).min(MAX_TIMEOUT_MS);

        if explicit_timeout.is_none()
            && self.auto_background_ms > 0
            && !analysis.has_sleep()
            && let Some(tasks) = self.tasks.as_ref()
            && tasks.has_capacity()
        {
            let grace_ms = self.auto_background_ms.min(timeout_ms);
            match tasks
                .spawn_with_grace(
                    command,
                    &shell,
                    &self.cwd,
                    &self.runtime_env,
                    Duration::from_millis(grace_ms),
                    cancel,
                )
                .await
            {
                Ok(GraceOutcome::Exited {
                    exit_code,
                    stdout,
                    stderr,
                }) => {
                    let exit_code = exit_code.unwrap_or(-1);
                    return ToolResult {
                        content: render_exit_result(exit_code, &stdout, &stderr),
                        is_error: exit_code != 0,
                    };
                }
                Ok(GraceOutcome::Promoted(snapshot)) => {
                    return ToolResult {
                        content: render_promoted_result(&snapshot, grace_ms),
                        is_error: false,
                    };
                }
                Ok(GraceOutcome::Cancelled { .. }) => {
                    return ToolResult {
                        content: "Command cancelled before completion".to_string(),
                        is_error: true,
                    };
                }
                Err(GraceError::Setup(_)) => {
                    // Log setup failed before the process started; fall back
                    // to the legacy foreground runner so the command still runs.
                }
                Err(GraceError::Execution(message)) => {
                    return ToolResult {
                        content: message,
                        is_error: true,
                    };
                }
            }
        }

        let timeout = Duration::from_millis(timeout_ms);

        let cwd = self.cwd.clone();
        let mut command_builder = shell_command_builder(&shell, command, false);
        command_builder.envs(&self.runtime_env).current_dir(&cwd);

        let result = CommandRunner::new(command_builder).timeout(timeout).run().await;

        match result {
            Ok(result) if result.timed_out => ToolResult {
                content: render_timeout_result(timeout_ms, &result.stdout, &result.stderr),
                is_error: true,
            },
            Ok(result) => {
                let exit_code = result.exit_code.unwrap_or(-1);
                ToolResult {
                    content: render_exit_result(exit_code, &result.stdout, &result.stderr),
                    is_error: exit_code != 0,
                }
            }
            Err(err) => ToolResult {
                content: format!("Failed to execute command: {}", err),
                is_error: true,
            },
        }
    }
}

fn format_seconds(ms: u64) -> String {
    if ms.is_multiple_of(1000) {
        format!("{}", ms / 1000)
    } else {
        let seconds = ms as f64 / 1000.0;
        format!("{seconds:.1}")
    }
}

/// Guidance returned when the foreground sleep guard rejects a command.
fn sleep_guard_message(analysis: &sleep_guard::SleepAnalysis, limit_ms: u64) -> Option<String> {
    if !analysis.exceeds(limit_ms) {
        return None;
    }
    let limit = format_seconds(limit_ms);
    let sample = analysis.samples.first().map(String::as_str).unwrap_or("sleep");
    let detection = if analysis.unbounded {
        format!("foreground wait (loop or dynamic duration: `{sample}`) detected")
    } else {
        format!(
            "foreground wait of about {}s detected (`{sample}`)",
            analysis.total_ms.map(format_seconds).unwrap_or_else(|| "?".to_string())
        )
    };
    Some(format!(
        "Command blocked by sleep guard: {detection}, limit is {limit}s.\n\
         Do not block the turn with sleep. Instead:\n\
         - start long-running work with run_in_background=true and rely on the completion notice or TaskOutput (task_id, wait_ms=...);\n\
         - wait for a pattern in a background task with Monitor (task_id, until=\"...\");\n\
         - keep short delays under {limit}s when truly needed.\n\
         If the delay belongs to a longer background script, run that script with run_in_background=true."
    ))
}

fn render_promoted_result(snapshot: &BackgroundTaskSnapshot, grace_ms: u64) -> String {
    format!(
        "Command still running after {grace_ms}ms; moved to the background automatically (foreground auto-background).\n\
         Command running in background with ID: {}\n\
         Status: {}\n\
         Output file: {}\n\
         Use TaskOutput (task_id=\"{}\", wait_ms) to read or wait for output, TaskStop (task_id=\"{}\") to stop it, \
         or Monitor (task_id=\"{}\", until=\"...\") to wait for a pattern. The task notifies you automatically when it finishes.",
        snapshot.id,
        snapshot.status.as_str(),
        snapshot.output_path.display(),
        snapshot.id,
        snapshot.id,
        snapshot.id
    )
}

fn render_exit_result(exit_code: i32, stdout: &[u8], stderr: &[u8]) -> String {
    let stdout = String::from_utf8_lossy(stdout);
    let stderr = String::from_utf8_lossy(stderr);
    format!("Exit code: {exit_code}\nSTDOUT:\n{stdout}\nSTDERR:\n{stderr}")
}

fn render_timeout_result(timeout_ms: u64, stdout: &[u8], stderr: &[u8]) -> String {
    let stdout = String::from_utf8_lossy(stdout);
    let stderr = String::from_utf8_lossy(stderr);
    format!("Command timed out after {timeout_ms}ms\nSTDOUT:\n{stdout}\nSTDERR:\n{stderr}")
}

#[async_trait]
impl Tool for ExecCommandTool {
    fn name(&self) -> &str {
        "ExecCommand"
    }

    fn description(&self) -> &str {
        "Executes a shell command and returns its output.\n\n\
         IMPORTANT: Do NOT use ExecCommand when a dedicated tool is available:\n\
         - File search: use Glob (not find or ls)\n\
         - Content search: use Grep (not grep or rg)\n\
         - Read files: use Read (not cat, head, or tail)\n\
         - Edit files: use Edit (not sed or awk)\n\
         - Write files: use Write (not echo or cat with heredoc)\n\n\
         # Instructions\n\
         - Use absolute paths to avoid working directory confusion.\n\
         - When issuing multiple independent commands, make parallel tool calls \
         instead of chaining them. Use `&&` only when commands depend on each other.\n\
         - You may specify an optional timeout in milliseconds (default 120000, max 600000).\n\
         - Set run_in_background to true for long-running commands (dev servers, watchers, \
         large builds): it returns a task ID immediately and ignores timeout. Use \
         TaskOutput (task_id) to read/wait for output, TaskStop (task_id) to stop the \
         process tree, ListBackgroundTasks to list tasks, and BashOutput/KillShell as the \
         legacy equivalents. Background tasks notify automatically when they finish; do not \
         poll, sleep, or refresh in a loop — call TaskOutput when you need the output body.\n\
         - Foreground commands without an explicit timeout are moved to the background \
         automatically after a short grace period (default 30s); an explicit timeout is enforced \
         strictly and never promoted. Do not wait with sleep/Start-Sleep/timeout /t in the \
         foreground: long foreground sleeps are rejected with guidance. To wait for a\n\
         pattern or a batch of lines in a background command, use Monitor (task_id, until, \
         lines, timeout_ms).\n\n\
         # Git safety\n\
         - Never force push, reset --hard, or use --no-verify unless explicitly asked.\n\
         - Prefer creating new commits over amending existing ones."
    }

    fn input_schema(&self) -> JsonSchema {
        json!({
            "type": "object",
            "properties": {
                "cmd": {
                    "type": "string",
                    "description": "The command to execute"
                },
                "shell": {
                    "type": "string",
                    "description": "Optional shell override: auto, powershell, pwsh, cmd, bash, zsh, sh, or an executable path"
                },
                "timeout": {
                    "type": "integer",
                    "description": "Timeout in milliseconds (default 120000, max 600000; ignored when run_in_background is true)"
                },
                "run_in_background": {
                    "type": "boolean",
                    "description": "Run the command in the background and return a task ID immediately (default false)"
                }
            },
            "required": ["cmd"]
        })
    }

    fn is_concurrency_safe(&self, _input: &Value) -> bool {
        false
    }

    async fn execute(&self, input: Value) -> ToolResult {
        self.execute_inner(input, None).await
    }

    async fn execute_with_call_id_and_cancel(
        &self,
        input: Value,
        _call_id: &str,
        cancel: Option<&dyn CancelWait>,
    ) -> ToolExecutionOutput {
        self.execute_inner(input, cancel).await.into()
    }

    fn category(&self) -> ToolCategory {
        ToolCategory::Exec
    }

    fn requires_explicit_approval(&self) -> bool {
        self.explicit_approval_required
    }

    fn describe(&self, input: &Value) -> String {
        let cmd = input.get("cmd").and_then(|v| v.as_str()).unwrap_or("");
        format!("Execute: {}", crate::truncate_utf8(cmd, 80))
    }
}

#[cfg(test)]
#[path = "exec_command_test.rs"]
mod exec_command_test;
