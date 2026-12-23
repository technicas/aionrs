//! Companion tools for `ExecCommand`'s `run_in_background` tasks:
//! `BashOutput` (read/wait), `KillShell` (terminate), `ListBackgroundTasks`
//! (status overview).

use std::sync::Arc;

use async_trait::async_trait;
use serde_json::{Value, json};

use aion_protocol::events::ToolCategory;
use aion_types::tool::{JsonSchema, ToolResult};

use crate::Tool;
use crate::background::{BackgroundTaskManager, BackgroundTaskSnapshot, BackgroundTaskStatus, MAX_WAIT_MS, ReadOutput};
use crate::tool::{CancelWait, ToolExecutionOutput};
use crate::truncate_utf8;

const DESCRIPTION_MAX_CHARS: usize = 80;

pub(crate) fn render_background_start(snapshot: &BackgroundTaskSnapshot) -> String {
    format!(
        "Command running in background with ID: {}\nStatus: {}\nOutput file: {}\n\
         Use BashOutput with bash_id=\"{}\" to read output or wait; kill it with KillShell shell_id=\"{}\".",
        snapshot.id,
        snapshot.status.as_str(),
        snapshot.output_path.display(),
        snapshot.id,
        snapshot.id
    )
}

pub fn render_read_output(result: &ReadOutput) -> String {
    let snapshot = &result.snapshot;
    let mut content = format!(
        "Task ID: {}\nStatus: {}\nOutput file: {}\nOutput:\n",
        snapshot.id,
        snapshot.status_line(),
        snapshot.output_path.display()
    );
    if result.output.is_empty() {
        content.push_str("(no new output)");
    } else {
        content.push_str(&result.output);
    }
    if result.has_more {
        content.push_str("\n[Output truncated; more output remains — call BashOutput again to continue]");
    }
    content
}

/// Render the result of stopping a background command. Shared by `KillShell`
/// and `TaskStop` so both produce identical text.
pub fn render_kill_output(snapshot: &BackgroundTaskSnapshot) -> String {
    match snapshot.status {
        BackgroundTaskStatus::Killed => format!(
            "Killed background task {}.\nStatus: {}\nOutput file: {}",
            snapshot.id,
            snapshot.status_line(),
            snapshot.output_path.display()
        ),
        _ => format!(
            "Background task {} is not running: {}.\nOutput file: {}",
            snapshot.id,
            snapshot.status_line(),
            snapshot.output_path.display()
        ),
    }
}

pub struct BashOutputTool {
    tasks: Arc<BackgroundTaskManager>,
}

impl BashOutputTool {
    pub fn new(tasks: Arc<BackgroundTaskManager>) -> Self {
        Self { tasks }
    }

    async fn execute_inner(&self, input: Value, cancel: Option<&dyn CancelWait>) -> ToolResult {
        let Some(id) = input
            .get("bash_id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|id| !id.is_empty())
        else {
            return ToolResult {
                content: "Missing required parameter: bash_id".to_string(),
                is_error: true,
            };
        };
        let filter = match input.get("filter") {
            None | Some(Value::Null) => None,
            Some(Value::String(value)) => Some(value.as_str()),
            Some(_) => {
                return ToolResult {
                    content: "Invalid parameter: filter must be a string".to_string(),
                    is_error: true,
                };
            }
        };
        let wait_ms = match input.get("wait") {
            None | Some(Value::Null) => 0,
            Some(value) => match value.as_u64() {
                Some(wait) => wait.min(MAX_WAIT_MS),
                None => {
                    return ToolResult {
                        content: "Invalid parameter: wait must be a non-negative integer (milliseconds)".to_string(),
                        is_error: true,
                    };
                }
            },
        };
        match self.tasks.read_with_cancel(id, filter, wait_ms, cancel).await {
            Ok(result) => ToolResult {
                content: render_read_output(&result),
                is_error: false,
            },
            Err(message) => ToolResult {
                content: message,
                is_error: true,
            },
        }
    }
}

#[async_trait]
impl Tool for BashOutputTool {
    fn name(&self) -> &str {
        "BashOutput"
    }

    fn description(&self) -> &str {
        "Read new output from a background command started by ExecCommand with run_in_background=true.\n\
         Prefer the unified entry TaskOutput (task_id=<background id>, wait_ms, filter); BashOutput \
         remains available with the same output format.\n\n\
         - Each call returns the output produced since the previous BashOutput call for that task.\n\
         - Set wait to a millisecond timeout (0-600000) to wait for new output or for the task to exit; \
         without wait the call returns immediately. The wait ends early when the task finishes, new output \
         arrives, or the turn is cancelled.\n\
         - Set filter to return only lines containing that substring.\n\
         - The result also reports the task status and exit code once finished.\n\
         - Terminal states are reported automatically in the conversation; do not poll in a loop. \
         Reading a terminal state here acknowledges it and suppresses that automatic notification."
    }

    fn input_schema(&self) -> JsonSchema {
        json!({
            "type": "object",
            "properties": {
                "bash_id": {
                    "type": "string",
                    "description": "Background task ID returned by ExecCommand"
                },
                "filter": {
                    "type": "string",
                    "description": "Optional substring; only lines containing it are returned"
                },
                "wait": {
                    "type": "integer",
                    "description": "Milliseconds to wait for new output or exit (0-600000, default 0)"
                }
            },
            "required": ["bash_id"]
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
        ToolCategory::Info
    }

    fn describe(&self, input: &Value) -> String {
        let id = input.get("bash_id").and_then(Value::as_str).unwrap_or("");
        format!("Read background output: {}", truncate_utf8(id, DESCRIPTION_MAX_CHARS))
    }
}

pub struct KillShellTool {
    tasks: Arc<BackgroundTaskManager>,
}

impl KillShellTool {
    pub fn new(tasks: Arc<BackgroundTaskManager>) -> Self {
        Self { tasks }
    }
}

#[async_trait]
impl Tool for KillShellTool {
    fn name(&self) -> &str {
        "KillShell"
    }

    fn description(&self) -> &str {
        "Terminate a background command started by ExecCommand with run_in_background=true.\n\
         Prefer the unified entry TaskStop (task_id=<background id>); KillShell remains available.\n\n\
         Kills the whole process tree and returns the final status; call BashOutput afterwards \
         to read any output the command produced before exiting. Returning a terminal state \
         acknowledges the task and suppresses its automatic completion notification."
    }

    fn input_schema(&self) -> JsonSchema {
        json!({
            "type": "object",
            "properties": {
                "shell_id": {
                    "type": "string",
                    "description": "Background task ID returned by ExecCommand"
                }
            },
            "required": ["shell_id"]
        })
    }

    fn is_concurrency_safe(&self, _input: &Value) -> bool {
        false
    }

    async fn execute(&self, input: Value) -> ToolResult {
        let Some(id) = input
            .get("shell_id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|id| !id.is_empty())
        else {
            return ToolResult {
                content: "Missing required parameter: shell_id".to_string(),
                is_error: true,
            };
        };
        match self.tasks.kill(id).await {
            Ok(snapshot) => ToolResult {
                content: render_kill_output(&snapshot),
                is_error: false,
            },
            Err(message) => ToolResult {
                content: message,
                is_error: true,
            },
        }
    }

    fn category(&self) -> ToolCategory {
        ToolCategory::Exec
    }

    fn describe(&self, input: &Value) -> String {
        let id = input.get("shell_id").and_then(Value::as_str).unwrap_or("");
        format!("Kill background task: {}", truncate_utf8(id, DESCRIPTION_MAX_CHARS))
    }
}

pub struct ListBackgroundTasksTool {
    tasks: Arc<BackgroundTaskManager>,
}

impl ListBackgroundTasksTool {
    pub fn new(tasks: Arc<BackgroundTaskManager>) -> Self {
        Self { tasks }
    }
}

#[async_trait]
impl Tool for ListBackgroundTasksTool {
    fn name(&self) -> &str {
        "ListBackgroundTasks"
    }

    fn description(&self) -> &str {
        "List background commands started by ExecCommand with run_in_background=true, \
         including their status, exit code and output file path. Lists background commands only; \
         for the solo task board use TaskList. Listing terminal tasks acknowledges them and \
         suppresses their automatic completion notifications."
    }

    fn input_schema(&self) -> JsonSchema {
        json!({
            "type": "object",
            "properties": {}
        })
    }

    fn is_concurrency_safe(&self, _input: &Value) -> bool {
        true
    }

    async fn execute(&self, _input: Value) -> ToolResult {
        let tasks = self.tasks.list();
        if tasks.is_empty() {
            return ToolResult {
                content: "No background tasks.".to_string(),
                is_error: false,
            };
        }
        let mut lines = vec![format!("Background tasks ({}):", tasks.len())];
        for task in &tasks {
            let exit = task
                .exit_code
                .map(|code| code.to_string())
                .unwrap_or_else(|| "-".to_string());
            lines.push(format!(
                "- {} | {} | exit={} | {}ms | {}",
                task.id,
                task.status.as_str(),
                exit,
                task.elapsed_ms,
                truncate_utf8(&task.command, DESCRIPTION_MAX_CHARS).replace('\n', " ")
            ));
        }
        ToolResult {
            content: lines.join("\n"),
            is_error: false,
        }
    }

    fn category(&self) -> ToolCategory {
        ToolCategory::Info
    }

    fn describe(&self, _input: &Value) -> String {
        "List background tasks".to_string()
    }
}
