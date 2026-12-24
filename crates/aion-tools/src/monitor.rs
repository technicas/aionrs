//! `Monitor`: incremental pattern/line wait on a background command's log.
//!
//! Unlike `BashOutput` (which returns on any new output), `Monitor` waits until
//! a substring appears on a complete line, a number of new lines have arrived,
//! the task finishes, the timeout elapses, or the turn is cancelled. It shares
//! the task's single read cursor with `BashOutput` / `TaskOutput`.

use std::sync::Arc;

use async_trait::async_trait;
use serde_json::{Value, json};

use aion_protocol::events::ToolCategory;
use aion_types::tool::{JsonSchema, ToolResult};

use crate::Tool;
use crate::background::{BackgroundTaskManager, MAX_WAIT_MS, MonitorOptions, MonitorOutput, MonitorStop};
use crate::tool::{CancelWait, ToolExecutionOutput};
use crate::truncate_utf8;

pub const MONITOR_TOOL_NAME: &str = "Monitor";

const DEFAULT_TIMEOUT_MS: u64 = 60_000;
const MAX_LINES: usize = 500;
const DESCRIPTION_MAX_CHARS: usize = 80;
const NOT_FOUND_HINT: &str = "Use ListBackgroundTasks to list active tasks";
const TRUNCATED_HINT: &str = "\n[Output truncated; more output remains — call Monitor again to continue]";

pub struct MonitorTool {
    tasks: Arc<BackgroundTaskManager>,
}

impl MonitorTool {
    pub fn new(tasks: Arc<BackgroundTaskManager>) -> Self {
        Self { tasks }
    }

    async fn execute_inner(&self, input: Value, cancel: Option<&dyn CancelWait>) -> ToolResult {
        let task_id = match parse_task_id(&input) {
            Ok(id) => id,
            Err(message) => return error_result(message),
        };
        if let Err(message) = classify_task_id(&task_id) {
            return error_result(message);
        }
        let until = match parse_until(&input) {
            Ok(until) => until,
            Err(message) => return error_result(message),
        };
        let lines = match parse_lines(&input, until.is_some()) {
            Ok(lines) => lines,
            Err(message) => return error_result(message),
        };
        let timeout_ms = match parse_timeout_ms(&input) {
            Ok(timeout_ms) => timeout_ms,
            Err(message) => return error_result(message),
        };

        let options = MonitorOptions {
            until: until.as_deref(),
            lines,
            timeout_ms,
            cancel,
        };
        match self.tasks.monitor_with_cancel(&task_id, options).await {
            Ok(result) => ok_result(render_monitor_output(&result)),
            Err(message) => error_result(with_not_found_hint(message)),
        }
    }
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

fn classify_task_id(id: &str) -> Result<(), String> {
    if id.starts_with("sa_") {
        Err(format!(
            "Task id '{id}' is a sub-agent; Monitor only reads background commands (ids starting with 'b'). \
             Background sub-agents notify you automatically when they finish; use TaskOutput (task_id, wait_ms) \
             or WaitAgent."
        ))
    } else if id.starts_with('t') {
        Err(format!(
            "Task id '{id}' belongs to the task board; use TaskList/TaskUpdate. Monitor operates on background \
             commands (command ids start with 'b')"
        ))
    } else if id.starts_with('b') {
        Ok(())
    } else {
        Err(format!(
            "Unknown task id '{id}': Monitor operates on background commands (command ids start with 'b')"
        ))
    }
}

fn parse_until(input: &Value) -> Result<Option<String>, String> {
    match input.get("until") {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(value)) => Ok((!value.is_empty()).then(|| value.clone())),
        Some(_) => Err("Invalid parameter: until must be a string".to_string()),
    }
}

fn parse_lines(input: &Value, has_until: bool) -> Result<Option<usize>, String> {
    match input.get("lines") {
        None | Some(Value::Null) => Ok(if has_until { None } else { Some(1) }),
        Some(value) => match value.as_u64() {
            Some(lines) if (1..=MAX_LINES as u64).contains(&lines) => Ok(Some(lines as usize)),
            _ => Err(format!("'lines' must be an integer between 1 and {MAX_LINES}")),
        },
    }
}

fn parse_timeout_ms(input: &Value) -> Result<u64, String> {
    match input.get("timeout_ms") {
        None | Some(Value::Null) => Ok(DEFAULT_TIMEOUT_MS),
        Some(value) => match value.as_u64() {
            Some(ms) if ms <= MAX_WAIT_MS => Ok(ms),
            _ => Err(format!("'timeout_ms' must be an integer between 0 and {MAX_WAIT_MS}")),
        },
    }
}

fn with_not_found_hint(message: String) -> String {
    if message.starts_with("Background task not found") {
        format!("{message}\n{NOT_FOUND_HINT}")
    } else {
        message
    }
}

fn format_elapsed(elapsed_ms: u64) -> String {
    format!("{:.1}s", elapsed_ms as f64 / 1000.0)
}

fn render_monitor_output(result: &MonitorOutput) -> String {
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
        if !result.output.ends_with('\n') {
            content.push('\n');
        }
    }
    match &result.stop {
        MonitorStop::UntilMatched { needle } => {
            let shown = truncate_utf8(needle, 80);
            content.push_str(&format!(
                "[Monitor: matched \"{shown}\" after {}]",
                format_elapsed(result.elapsed_ms)
            ));
        }
        MonitorStop::LinesReached { lines } => {
            content.push_str(&format!(
                "[Monitor: {lines} new lines after {}]",
                format_elapsed(result.elapsed_ms)
            ));
        }
        MonitorStop::TaskFinished => {
            content.push_str("[Monitor: task finished]");
            if result.has_more {
                content.push_str(TRUNCATED_HINT);
            }
        }
        MonitorStop::TimedOut { timeout_ms: requested } => {
            content.push_str(&format!("[Monitor: timeout after {requested}ms; task still running]"));
        }
        MonitorStop::Cancelled => {
            content.push_str("[Monitor: cancelled]");
            if result.has_more {
                content.push_str(TRUNCATED_HINT);
            }
        }
        MonitorStop::OutputLimit => {
            content.push_str("[Output truncated; more output remains — call Monitor again to continue]");
        }
    }
    content
}

#[async_trait]
impl Tool for MonitorTool {
    fn name(&self) -> &str {
        MONITOR_TOOL_NAME
    }

    fn description(&self) -> &str {
        "Wait for incremental output from a background command started by ExecCommand (run_in_background=true \
         or auto-backgrounded).\n\n\
         - task_id must be a background command id (starts with 'b'). Sub-agents notify automatically when \
         they finish; use TaskOutput (task_id, wait_ms) or WaitAgent for those. Task board ids (t...) belong \
         to TaskList/TaskUpdate.\n\
         - Reads new output from the same shared cursor as BashOutput/TaskOutput (anything read once is not \
         returned again). Stops on the first of: a complete line containing `until` (case-sensitive \
         substring; bytes after the matched line stay unread), `lines` new complete lines, the task reaching \
         a terminal state, timeout_ms elapsing, or the turn being cancelled.\n\
         - timeout_ms is 0-600000 milliseconds (default 60000; 0 returns the current snapshot immediately). \
         lines is 1-500 (default 1 when until is omitted; with until, no line limit applies unless lines is \
         set).\n\
         - Returning the task's terminal state acknowledges it and suppresses the automatic completion \
         notice, like TaskOutput/BashOutput. Returning because of until/lines/timeout leaves the completion \
         notice intact; do not poll in a loop — the task notifies you when it finishes.\n\
         - Output is capped at 50000 bytes per call; call Monitor again to continue reading."
    }

    fn input_schema(&self) -> JsonSchema {
        json!({
            "type": "object",
            "properties": {
                "task_id": {
                    "type": "string",
                    "description": "Background command id (starts with 'b')"
                },
                "until": {
                    "type": "string",
                    "description": "Optional case-sensitive substring; return when a new line contains it"
                },
                "lines": {
                    "type": "integer",
                    "minimum": 1,
                    "maximum": MAX_LINES,
                    "description": "Return after this many new complete lines (1-500; default 1 without until)"
                },
                "timeout_ms": {
                    "type": "integer",
                    "minimum": 0,
                    "maximum": MAX_WAIT_MS,
                    "description": "Maximum wait in milliseconds (default 60000; 0 = immediate snapshot)"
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
        let task_id = input.get("task_id").and_then(Value::as_str).unwrap_or("?");
        let until = input
            .get("until")
            .and_then(Value::as_str)
            .filter(|value| !value.is_empty());
        let raw = match until {
            Some(until) => format!("Monitor background task: {task_id} (until: {until})"),
            None => format!("Monitor background task: {task_id}"),
        };
        truncate_utf8(&raw, DESCRIPTION_MAX_CHARS).to_string()
    }
}

#[cfg(test)]
#[path = "monitor_test.rs"]
mod monitor_test;
