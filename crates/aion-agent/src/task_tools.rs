//! Unified background task entry points: `TaskOutput` (read/wait) and
//! `TaskStop` (stop), dispatching by task id prefix to background commands
//! (`b…`) or background sub-agents (`sa_…`).
//!
//! The legacy tools (`BashOutput`, `KillShell`, `ListBackgroundTasks`,
//! `ListAgents`, `WaitAgent`, `InterruptAgent`, `CloseAgent`) remain available
//! and share the same managers and output templates.

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use serde_json::{Value, json};

use aion_protocol::events::{SubagentStatus, ToolCategory};
use aion_tools::background::{BackgroundTaskManager, MAX_WAIT_MS};
use aion_tools::background_tools::{render_kill_output, render_read_output};
use aion_tools::{CancelWait, Tool, ToolExecutionOutput, truncate_utf8};
use aion_types::tool::{JsonSchema, ToolResult};

use crate::subagent::{CloseOutcome, InterruptOutcome, SubagentManager, SubagentSnapshot, WAIT_RESULT_MAX_CHARS};

pub const TASK_OUTPUT_TOOL_NAME: &str = "TaskOutput";
pub const TASK_STOP_TOOL_NAME: &str = "TaskStop";

/// Tool names owned by the unified background entry points.
pub const TASK_BACKGROUND_TOOL_NAMES: &[&str] = &[TASK_OUTPUT_TOOL_NAME, TASK_STOP_TOOL_NAME];

const DESCRIPTION_MAX_CHARS: usize = 80;
const NOT_FOUND_HINT: &str = "Use ListBackgroundTasks or ListAgents to list active tasks";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TaskKind {
    Command,
    Subagent,
}

fn ok_result(content: String) -> ToolResult {
    ToolResult {
        content,
        is_error: false,
    }
}

fn error_result(content: String) -> ToolResult {
    ToolResult {
        content,
        is_error: true,
    }
}

fn parse_task_id(input: &Value) -> Result<String, String> {
    match input.get("task_id") {
        Some(Value::String(value)) => {
            let trimmed = value.trim();
            if trimmed.is_empty() {
                Err("Invalid parameter: task_id must not be empty".to_string())
            } else {
                Ok(trimmed.to_string())
            }
        }
        Some(_) => Err("Invalid parameter: task_id must be a string".to_string()),
        None => Err("Missing required parameter: task_id".to_string()),
    }
}

fn classify_task_id(id: &str) -> Result<TaskKind, String> {
    if id.starts_with("sa_") {
        Ok(TaskKind::Subagent)
    } else if id.starts_with('b') {
        Ok(TaskKind::Command)
    } else if id.starts_with('t') {
        Err(format!(
            "Task id '{id}' belongs to the task board; use TaskList/TaskUpdate. TaskOutput/TaskStop operate on \
             background tasks (command ids start with 'b', subagent ids start with 'sa_')"
        ))
    } else {
        Err(format!(
            "Unknown task id '{id}': TaskOutput/TaskStop operate on background tasks \
             (command ids start with 'b', subagent ids start with 'sa_')"
        ))
    }
}

fn with_not_found_hint(message: String) -> String {
    if message.starts_with("Background task not found") || message.starts_with("Unknown subagent") {
        format!("{message}\n{NOT_FOUND_HINT}")
    } else {
        message
    }
}

fn parse_wait_ms(input: &Value) -> Result<u64, String> {
    match input.get("wait_ms") {
        None | Some(Value::Null) => Ok(0),
        Some(value) => match value.as_u64() {
            Some(ms) if ms <= MAX_WAIT_MS => Ok(ms),
            _ => Err(format!("'wait_ms' must be an integer between 0 and {MAX_WAIT_MS}")),
        },
    }
}

fn parse_filter(input: &Value) -> Result<Option<&str>, String> {
    match input.get("filter") {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(value)) => Ok(Some(value.as_str())),
        Some(_) => Err("Invalid parameter: filter must be a string".to_string()),
    }
}

fn parse_permanent(input: &Value) -> Result<bool, String> {
    match input.get("permanent") {
        None | Some(Value::Null) => Ok(false),
        Some(Value::Bool(value)) => Ok(*value),
        Some(_) => Err("'permanent' must be a boolean".to_string()),
    }
}

fn truncate_result(text: &str) -> String {
    if text.chars().count() <= WAIT_RESULT_MAX_CHARS {
        return text.to_string();
    }
    let mut truncated: String = text.chars().take(WAIT_RESULT_MAX_CHARS).collect();
    truncated.push_str("\n[truncated]");
    truncated
}

fn render_subagent_snapshot(snapshot: &SubagentSnapshot) -> String {
    let agent_line = snapshot
        .agent_type
        .as_deref()
        .map(|agent_type| format!("\nAgent: {agent_type}"))
        .unwrap_or_default();
    let mut content = format!(
        "Task ID: {}\nType: subagent\nName: {}{agent_line}\nStatus: {}\nTurns: {}\nTokens: {} in / {} out\nElapsed: {}ms\nPrompt: {}",
        snapshot.id,
        snapshot.name,
        snapshot.status,
        snapshot.turns,
        snapshot.input_tokens,
        snapshot.output_tokens,
        snapshot.elapsed_ms,
        snapshot.prompt_preview
    );
    match snapshot.status {
        SubagentStatus::Completed => {
            if let Some(text) = snapshot.result_text.as_deref() {
                content.push_str("\nResult:\n");
                content.push_str(&truncate_result(text));
            }
        }
        SubagentStatus::Failed => {
            if let Some(error) = snapshot.error.as_deref() {
                content.push_str("\nError:\n");
                content.push_str(&truncate_result(error));
            }
        }
        SubagentStatus::Running | SubagentStatus::Interrupted | SubagentStatus::Closed => {}
    }
    content
}

// ---------------------------------------------------------------------------
// TaskOutput
// ---------------------------------------------------------------------------

pub struct TaskOutputTool {
    tasks: Arc<BackgroundTaskManager>,
    agents: Arc<SubagentManager>,
}

impl TaskOutputTool {
    pub fn new(tasks: Arc<BackgroundTaskManager>, agents: Arc<SubagentManager>) -> Self {
        Self { tasks, agents }
    }

    async fn execute_inner(&self, input: Value, cancel: Option<&dyn CancelWait>) -> ToolResult {
        let id = match parse_task_id(&input) {
            Ok(id) => id,
            Err(message) => return error_result(message),
        };
        let kind = match classify_task_id(&id) {
            Ok(kind) => kind,
            Err(message) => return error_result(message),
        };
        let wait_ms = match parse_wait_ms(&input) {
            Ok(wait_ms) => wait_ms,
            Err(message) => return error_result(message),
        };
        let filter = match parse_filter(&input) {
            Ok(filter) => filter,
            Err(message) => return error_result(message),
        };
        if kind == TaskKind::Subagent && filter.is_some() {
            return error_result("Invalid parameter: filter is only supported for background commands".to_string());
        }
        match kind {
            TaskKind::Command => match self.tasks.read_with_cancel(&id, filter, wait_ms, cancel).await {
                Ok(result) => ok_result(render_read_output(&result)),
                Err(message) => error_result(with_not_found_hint(message)),
            },
            TaskKind::Subagent => {
                let snapshots = match self
                    .agents
                    .wait_with_cancel(Some(vec![id.clone()]), false, Duration::from_millis(wait_ms), cancel)
                    .await
                {
                    Ok(snapshots) => snapshots,
                    Err(message) => return error_result(with_not_found_hint(message)),
                };
                let Some(snapshot) = snapshots.first() else {
                    return error_result(format!("Unknown subagent: {id}\n{NOT_FOUND_HINT}"));
                };
                ok_result(render_subagent_snapshot(snapshot))
            }
        }
    }
}

#[async_trait]
impl Tool for TaskOutputTool {
    fn name(&self) -> &str {
        TASK_OUTPUT_TOOL_NAME
    }

    fn description(&self) -> &str {
        "Read the output or status of a background task started in this session, or wait for it to change.\n\n\
         - task_id selects the task: background commands use ids starting with 'b' (from ExecCommand with \
         run_in_background=true); background sub-agents use ids starting with 'sa_' (from Spawn with \
         run_in_background=true). Task board entries (t...) are not background tasks — use \
         TaskList/TaskUpdate for those.\n\
         - Background commands and sub-agents notify you automatically when they finish; do not poll in a \
         loop. Call TaskOutput when you need the output body or status, or pass wait_ms to wait until new \
         output arrives or the task reaches a terminal state.\n\
         - wait_ms is 0-600000 milliseconds (default 0 = return the current snapshot immediately). A \
         cancelled turn ends the wait early with the current snapshot.\n\
         - filter (background commands only) returns only lines containing that substring.\n\
         - Reading a terminal state acknowledges it and suppresses the automatic completion notice.\n\
         - Legacy equivalents: BashOutput for commands, WaitAgent for sub-agents."
    }

    fn input_schema(&self) -> JsonSchema {
        json!({
            "type": "object",
            "additionalProperties": false,
            "properties": {
                "task_id": {
                    "type": "string",
                    "description": "Background task id: 'b...' for a background command, 'sa_...' for a background sub-agent"
                },
                "wait_ms": {
                    "type": "integer",
                    "minimum": 0,
                    "maximum": MAX_WAIT_MS,
                    "description": "Milliseconds to wait for output or terminal state (0-600000, default 0)"
                },
                "filter": {
                    "type": "string",
                    "description": "Background commands only: return only lines containing this substring"
                }
            },
            "required": ["task_id"]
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
        let id = input.get("task_id").and_then(Value::as_str).unwrap_or("");
        format!("Read background task: {}", truncate_utf8(id, DESCRIPTION_MAX_CHARS))
    }
}

// ---------------------------------------------------------------------------
// TaskStop
// ---------------------------------------------------------------------------

pub struct TaskStopTool {
    tasks: Arc<BackgroundTaskManager>,
    agents: Arc<SubagentManager>,
}

impl TaskStopTool {
    pub fn new(tasks: Arc<BackgroundTaskManager>, agents: Arc<SubagentManager>) -> Self {
        Self { tasks, agents }
    }
}

#[async_trait]
impl Tool for TaskStopTool {
    fn name(&self) -> &str {
        TASK_STOP_TOOL_NAME
    }

    fn description(&self) -> &str {
        "Stop a running background task started in this session.\n\n\
         - task_id selects the task: background commands use ids starting with 'b' (from ExecCommand with \
         run_in_background=true); background sub-agents use ids starting with 'sa_' (from Spawn with \
         run_in_background=true). Task board entries (t...) are not background tasks — use TaskUpdate \
         with status=deleted to abandon those.\n\
         - For a background command, kills the whole process tree and returns the final status; read any \
         remaining output afterwards with TaskOutput.\n\
         - For a background sub-agent, the default (permanent=false) interrupts it, keeping its history so \
         SendMessage or ResumeAgent can continue it; permanent=true closes it and releases its slot.\n\
         - permanent is only supported for sub-agents.\n\
         - Stopping acknowledges the task and suppresses its automatic completion notice.\n\
         - Legacy equivalents: KillShell for commands, InterruptAgent / CloseAgent for sub-agents."
    }

    fn input_schema(&self) -> JsonSchema {
        json!({
            "type": "object",
            "additionalProperties": false,
            "properties": {
                "task_id": {
                    "type": "string",
                    "description": "Background task id: 'b...' for a background command, 'sa_...' for a background sub-agent"
                },
                "permanent": {
                    "type": "boolean",
                    "description": "Sub-agents only: close permanently instead of interrupting (default false)"
                }
            },
            "required": ["task_id"]
        })
    }

    fn is_concurrency_safe(&self, _input: &Value) -> bool {
        false
    }

    async fn execute(&self, input: Value) -> ToolResult {
        let id = match parse_task_id(&input) {
            Ok(id) => id,
            Err(message) => return error_result(message),
        };
        let kind = match classify_task_id(&id) {
            Ok(kind) => kind,
            Err(message) => return error_result(message),
        };
        let permanent = match parse_permanent(&input) {
            Ok(permanent) => permanent,
            Err(message) => return error_result(message),
        };
        match kind {
            TaskKind::Command => {
                if permanent {
                    return error_result("Invalid parameter: permanent is only supported for subagents".to_string());
                }
                match self.tasks.kill(&id).await {
                    Ok(snapshot) => ok_result(render_kill_output(&snapshot)),
                    Err(message) => error_result(with_not_found_hint(message)),
                }
            }
            TaskKind::Subagent => {
                if permanent {
                    match self.agents.close(&id).await {
                        Ok(CloseOutcome::Closed { .. }) => ok_result("closed".to_string()),
                        Ok(CloseOutcome::AlreadyClosed) => ok_result("was closed".to_string()),
                        Err(message) => error_result(with_not_found_hint(message)),
                    }
                } else {
                    match self.agents.interrupt(&id).await {
                        Ok(InterruptOutcome::Interrupted) => ok_result("interrupted".to_string()),
                        Ok(InterruptOutcome::Was(status)) => ok_result(format!("was {status}")),
                        Ok(InterruptOutcome::Requested) => {
                            ok_result("interrupt requested; the subagent will stop after its current step".to_string())
                        }
                        Err(message) => error_result(with_not_found_hint(message)),
                    }
                }
            }
        }
    }

    fn category(&self) -> ToolCategory {
        ToolCategory::Exec
    }

    fn describe(&self, input: &Value) -> String {
        let id = input.get("task_id").and_then(Value::as_str).unwrap_or("");
        format!("Stop background task: {}", truncate_utf8(id, DESCRIPTION_MAX_CHARS))
    }
}

#[cfg(test)]
#[path = "task_tools_test.rs"]
mod task_tools_test;
