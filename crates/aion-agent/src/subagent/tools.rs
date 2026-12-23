use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use serde_json::{Value, json};

use aion_protocol::events::{SubagentStatus, ToolCategory};
use aion_tools::Tool;
use aion_types::tool::{JsonSchema, ToolResult};

use super::manager::{CloseOutcome, InterruptOutcome, ResumeOutcome, SendOutcome, SubagentManager};
use super::state::SubagentSnapshot;

pub const LIST_AGENTS_TOOL_NAME: &str = "ListAgents";
pub const SEND_MESSAGE_TOOL_NAME: &str = "SendMessage";
pub const WAIT_AGENT_TOOL_NAME: &str = "WaitAgent";
pub const INTERRUPT_AGENT_TOOL_NAME: &str = "InterruptAgent";
pub const RESUME_AGENT_TOOL_NAME: &str = "ResumeAgent";
pub const CLOSE_AGENT_TOOL_NAME: &str = "CloseAgent";

/// Tool names registered alongside `Spawn` by the agent bootstrap. Used to
/// reserve names against MCP tool collisions.
pub const SUBAGENT_TOOL_NAMES: &[&str] = &[
    LIST_AGENTS_TOOL_NAME,
    SEND_MESSAGE_TOOL_NAME,
    WAIT_AGENT_TOOL_NAME,
    INTERRUPT_AGENT_TOOL_NAME,
    RESUME_AGENT_TOOL_NAME,
    CLOSE_AGENT_TOOL_NAME,
];

pub const WAIT_DEFAULT_TIMEOUT_MS: u64 = 30_000;
pub const WAIT_MAX_TIMEOUT_MS: u64 = 30_000;
pub const WAIT_RESULT_MAX_CHARS: usize = 16_000;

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

fn require_string<'a>(input: &'a Value, key: &str) -> Result<&'a str, String> {
    match input.get(key) {
        Some(Value::String(value)) if !value.trim().is_empty() => Ok(value),
        Some(Value::String(_)) => Err(format!("'{key}' must not be empty")),
        _ => Err(format!("'{key}' must be a non-empty string")),
    }
}

fn optional_bool(input: &Value, key: &str, default: bool) -> Result<bool, String> {
    match input.get(key) {
        None | Some(Value::Null) => Ok(default),
        Some(Value::Bool(value)) => Ok(*value),
        Some(_) => Err(format!("'{key}' must be a boolean")),
    }
}

fn truncate_chars(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        return text.to_string();
    }
    let mut truncated: String = text.chars().take(max_chars).collect();
    truncated.push_str("\n[truncated]");
    truncated
}

fn describe_with_id(name: &str, input: &Value) -> String {
    match input.get("id").and_then(|value| value.as_str()) {
        Some(id) if !id.is_empty() => format!("{name}: {}", aion_tools::truncate_utf8(id, 80)),
        _ => name.to_string(),
    }
}

// ---------------------------------------------------------------------------
// ListAgents
// ---------------------------------------------------------------------------

pub struct ListAgentsTool {
    manager: Arc<SubagentManager>,
}

impl ListAgentsTool {
    pub fn new(manager: Arc<SubagentManager>) -> Self {
        Self { manager }
    }
}

#[async_trait]
impl Tool for ListAgentsTool {
    fn name(&self) -> &str {
        LIST_AGENTS_TOOL_NAME
    }

    fn description(&self) -> &str {
        "List sub-agents spawned in this session with their status, turns, token usage, elapsed time, and prompt preview. Closed sub-agents are hidden unless include_closed is true. To read one sub-agent's status and result, use TaskOutput with its sa_ id."
    }

    fn input_schema(&self) -> JsonSchema {
        json!({
            "type": "object",
            "properties": {
                "include_closed": {
                    "type": "boolean",
                    "description": "Include closed sub-agents (default false)"
                }
            }
        })
    }

    fn is_concurrency_safe(&self, _input: &Value) -> bool {
        true
    }

    fn is_deferred(&self) -> bool {
        true
    }

    fn category(&self) -> ToolCategory {
        ToolCategory::Info
    }

    fn describe(&self, _input: &Value) -> String {
        LIST_AGENTS_TOOL_NAME.to_string()
    }

    async fn execute(&self, input: Value) -> ToolResult {
        let include_closed = match optional_bool(&input, "include_closed", false) {
            Ok(value) => value,
            Err(error) => return error_result(error),
        };
        let snapshots = self.manager.list(include_closed);
        if snapshots.is_empty() {
            return ok_result("No subagents".to_string());
        }
        let lines: Vec<String> = snapshots.iter().map(format_list_line).collect();
        ok_result(lines.join("\n"))
    }
}

fn format_list_line(snapshot: &SubagentSnapshot) -> String {
    format!(
        "{} | {} | {} | {} | {} | {}/{} | {}ms | {}",
        snapshot.id,
        snapshot.name,
        snapshot.agent_type.as_deref().unwrap_or("general"),
        snapshot.status,
        snapshot.turns,
        snapshot.input_tokens,
        snapshot.output_tokens,
        snapshot.elapsed_ms,
        snapshot.prompt_preview
    )
}

// ---------------------------------------------------------------------------
// SendMessage
// ---------------------------------------------------------------------------

pub struct SendMessageTool {
    manager: Arc<SubagentManager>,
}

impl SendMessageTool {
    pub fn new(manager: Arc<SubagentManager>) -> Self {
        Self { manager }
    }
}

#[async_trait]
impl Tool for SendMessageTool {
    fn name(&self) -> &str {
        SEND_MESSAGE_TOOL_NAME
    }

    fn description(&self) -> &str {
        "Send a message to a sub-agent by id. A running sub-agent queues the message as its next turn (without interrupting the current turn); queued messages are discarded if the sub-agent is interrupted, fails, or is closed before they run. A completed, failed, or interrupted sub-agent starts a new turn reusing its conversation history. Closed sub-agents reject messages."
    }

    fn input_schema(&self) -> JsonSchema {
        json!({
            "type": "object",
            "properties": {
                "id": {
                    "type": "string",
                    "description": "Sub-agent id (e.g. sa_1a2b3c4d)"
                },
                "message": {
                    "type": "string",
                    "description": "Message for the sub-agent (non-empty, up to 32 KiB)"
                }
            },
            "required": ["id", "message"]
        })
    }

    fn is_concurrency_safe(&self, _input: &Value) -> bool {
        false
    }

    fn is_deferred(&self) -> bool {
        true
    }

    fn category(&self) -> ToolCategory {
        ToolCategory::Exec
    }

    fn describe(&self, input: &Value) -> String {
        describe_with_id(SEND_MESSAGE_TOOL_NAME, input)
    }

    async fn execute(&self, input: Value) -> ToolResult {
        let id = match require_string(&input, "id") {
            Ok(id) => id,
            Err(error) => return error_result(error),
        };
        let message = match input.get("message") {
            Some(Value::String(message)) => message.as_str(),
            _ => return error_result("'message' must be a string".to_string()),
        };
        match self.manager.send_message(id, message) {
            Ok(SendOutcome::Queued) => ok_result("accepted: queued for the next turn".to_string()),
            Ok(SendOutcome::Resumed) => ok_result("resumed: new turn started".to_string()),
            Err(error) => error_result(error),
        }
    }
}

// ---------------------------------------------------------------------------
// WaitAgent
// ---------------------------------------------------------------------------

pub struct WaitAgentTool {
    manager: Arc<SubagentManager>,
}

impl WaitAgentTool {
    pub fn new(manager: Arc<SubagentManager>) -> Self {
        Self { manager }
    }
}

#[async_trait]
impl Tool for WaitAgentTool {
    fn name(&self) -> &str {
        WAIT_AGENT_TOOL_NAME
    }

    fn description(&self) -> &str {
        "Wait until the given sub-agents (or all running sub-agents when neither ids nor all is given) reach a terminal state (completed, failed, interrupted, closed) or the timeout elapses. Returns each target's status, turns, token usage, and — for completed or failed targets — its result or error text. Unified entry for one sub-agent: TaskOutput with task_id and wait_ms (up to 600000)."
    }

    fn input_schema(&self) -> JsonSchema {
        json!({
            "type": "object",
            "properties": {
                "ids": {
                    "type": "array",
                    "items": { "type": "string" },
                    "description": "Sub-agent ids to wait for; mutually exclusive with all=true"
                },
                "all": {
                    "type": "boolean",
                    "description": "Wait for all running sub-agents"
                },
                "timeout_ms": {
                    "type": "integer",
                    "minimum": 0,
                    "maximum": WAIT_MAX_TIMEOUT_MS,
                    "description": "Maximum wait in milliseconds (default 30000; 0 returns the current state)"
                }
            }
        })
    }

    fn is_concurrency_safe(&self, _input: &Value) -> bool {
        false
    }

    fn is_deferred(&self) -> bool {
        true
    }

    fn category(&self) -> ToolCategory {
        ToolCategory::Exec
    }

    fn describe(&self, _input: &Value) -> String {
        WAIT_AGENT_TOOL_NAME.to_string()
    }

    async fn execute(&self, input: Value) -> ToolResult {
        let ids = match parse_ids(&input) {
            Ok(ids) => ids,
            Err(error) => return error_result(error),
        };
        let all = match optional_bool(&input, "all", false) {
            Ok(all) => all,
            Err(error) => return error_result(error),
        };
        if ids.is_some() && all {
            return error_result("Provide either 'ids' or 'all', not both".to_string());
        }
        let timeout_ms = match parse_timeout_ms(&input) {
            Ok(timeout_ms) => timeout_ms,
            Err(error) => return error_result(error),
        };
        let snapshots = match self.manager.wait(ids, all, Duration::from_millis(timeout_ms)).await {
            Ok(snapshots) => snapshots,
            Err(error) => return error_result(error),
        };
        if snapshots.is_empty() {
            return ok_result("No subagents to wait for".to_string());
        }
        let blocks: Vec<String> = snapshots.iter().map(format_wait_block).collect();
        ok_result(blocks.join("\n\n"))
    }
}

fn parse_ids(input: &Value) -> Result<Option<Vec<String>>, String> {
    match input.get("ids") {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Array(items)) => {
            let mut ids = Vec::with_capacity(items.len());
            for item in items {
                match item {
                    Value::String(id) if !id.trim().is_empty() => ids.push(id.clone()),
                    _ => return Err("'ids' must be an array of non-empty strings".to_string()),
                }
            }
            Ok(Some(ids))
        }
        Some(_) => Err("'ids' must be an array of strings".to_string()),
    }
}

fn parse_timeout_ms(input: &Value) -> Result<u64, String> {
    match input.get("timeout_ms") {
        None | Some(Value::Null) => Ok(WAIT_DEFAULT_TIMEOUT_MS),
        Some(value) => match value.as_u64() {
            Some(ms) if ms <= WAIT_MAX_TIMEOUT_MS => Ok(ms),
            _ => Err(format!(
                "'timeout_ms' must be an integer between 0 and {WAIT_MAX_TIMEOUT_MS}"
            )),
        },
    }
}

fn format_wait_block(snapshot: &SubagentSnapshot) -> String {
    let mut block = format!(
        "{} | {} | {} | turns={} | tokens={}/{}",
        snapshot.id, snapshot.name, snapshot.status, snapshot.turns, snapshot.input_tokens, snapshot.output_tokens
    );
    match snapshot.status {
        SubagentStatus::Completed => {
            if let Some(text) = snapshot.result_text.as_deref() {
                block.push('\n');
                block.push_str(&truncate_chars(text, WAIT_RESULT_MAX_CHARS));
            }
        }
        SubagentStatus::Failed => {
            if let Some(error) = snapshot.error.as_deref() {
                block.push('\n');
                block.push_str("error: ");
                block.push_str(&truncate_chars(error, WAIT_RESULT_MAX_CHARS));
            }
        }
        SubagentStatus::Running | SubagentStatus::Interrupted | SubagentStatus::Closed => {}
    }
    block
}

// ---------------------------------------------------------------------------
// InterruptAgent
// ---------------------------------------------------------------------------

pub struct InterruptAgentTool {
    manager: Arc<SubagentManager>,
}

impl InterruptAgentTool {
    pub fn new(manager: Arc<SubagentManager>) -> Self {
        Self { manager }
    }
}

#[async_trait]
impl Tool for InterruptAgentTool {
    fn name(&self) -> &str {
        INTERRUPT_AGENT_TOOL_NAME
    }

    fn description(&self) -> &str {
        "Interrupt a running sub-agent. The current turn is cancelled immediately: the in-flight model request or tool call is dropped (running tool child processes are terminated) and the sub-agent becomes interrupted, keeping its conversation history for ResumeAgent or SendMessage. Messages queued via SendMessage before the interrupt are discarded; messages queued while a resumed run is still running keep running after its current turn. Non-running sub-agents are a no-op reporting their status. Unified entry: TaskStop with task_id (permanent=false)."
    }

    fn input_schema(&self) -> JsonSchema {
        json!({
            "type": "object",
            "properties": {
                "id": {
                    "type": "string",
                    "description": "Sub-agent id"
                }
            },
            "required": ["id"]
        })
    }

    fn is_concurrency_safe(&self, _input: &Value) -> bool {
        false
    }

    fn is_deferred(&self) -> bool {
        true
    }

    fn category(&self) -> ToolCategory {
        ToolCategory::Exec
    }

    fn describe(&self, input: &Value) -> String {
        describe_with_id(INTERRUPT_AGENT_TOOL_NAME, input)
    }

    async fn execute(&self, input: Value) -> ToolResult {
        let id = match require_string(&input, "id") {
            Ok(id) => id,
            Err(error) => return error_result(error),
        };
        match self.manager.interrupt(id).await {
            Ok(InterruptOutcome::Interrupted) => ok_result("interrupted".to_string()),
            Ok(InterruptOutcome::Was(status)) => ok_result(format!("was {status}")),
            Ok(InterruptOutcome::Requested) => {
                ok_result("interrupt requested; the subagent will stop after its current step".to_string())
            }
            Err(error) => error_result(error),
        }
    }
}

// ---------------------------------------------------------------------------
// ResumeAgent
// ---------------------------------------------------------------------------

pub struct ResumeAgentTool {
    manager: Arc<SubagentManager>,
}

impl ResumeAgentTool {
    pub fn new(manager: Arc<SubagentManager>) -> Self {
        Self { manager }
    }
}

#[async_trait]
impl Tool for ResumeAgentTool {
    fn name(&self) -> &str {
        RESUME_AGENT_TOOL_NAME
    }

    fn description(&self) -> &str {
        "Resume a completed, failed, or interrupted sub-agent as a new turn reusing its conversation history. An optional message overrides the default continuation prompt. Closed sub-agents cannot be resumed; running sub-agents should receive messages with SendMessage."
    }

    fn input_schema(&self) -> JsonSchema {
        json!({
            "type": "object",
            "properties": {
                "id": {
                    "type": "string",
                    "description": "Sub-agent id"
                },
                "message": {
                    "type": "string",
                    "description": "Optional continuation message (non-empty when provided, up to 32 KiB)"
                }
            },
            "required": ["id"]
        })
    }

    fn is_concurrency_safe(&self, _input: &Value) -> bool {
        false
    }

    fn is_deferred(&self) -> bool {
        true
    }

    fn category(&self) -> ToolCategory {
        ToolCategory::Exec
    }

    fn describe(&self, input: &Value) -> String {
        describe_with_id(RESUME_AGENT_TOOL_NAME, input)
    }

    async fn execute(&self, input: Value) -> ToolResult {
        let id = match require_string(&input, "id") {
            Ok(id) => id,
            Err(error) => return error_result(error),
        };
        let message = match input.get("message") {
            None | Some(Value::Null) => None,
            Some(Value::String(message)) => Some(message.as_str()),
            Some(_) => return error_result("'message' must be a string".to_string()),
        };
        match self.manager.resume(id, message) {
            Ok(ResumeOutcome::Resumed) => ok_result("resumed: new turn started".to_string()),
            Err(error) => error_result(error),
        }
    }
}

// ---------------------------------------------------------------------------
// CloseAgent
// ---------------------------------------------------------------------------

pub struct CloseAgentTool {
    manager: Arc<SubagentManager>,
}

impl CloseAgentTool {
    pub fn new(manager: Arc<SubagentManager>) -> Self {
        Self { manager }
    }
}

#[async_trait]
impl Tool for CloseAgentTool {
    fn name(&self) -> &str {
        CLOSE_AGENT_TOOL_NAME
    }

    fn description(&self) -> &str {
        "Close a sub-agent permanently: interrupts it if running, drops its engine and buffers, and releases its concurrency and retention slots. Closing an already closed sub-agent is a no-op success. Unified entry: TaskStop with task_id and permanent=true."
    }

    fn input_schema(&self) -> JsonSchema {
        json!({
            "type": "object",
            "properties": {
                "id": {
                    "type": "string",
                    "description": "Sub-agent id"
                }
            },
            "required": ["id"]
        })
    }

    fn is_concurrency_safe(&self, _input: &Value) -> bool {
        false
    }

    fn is_deferred(&self) -> bool {
        true
    }

    fn category(&self) -> ToolCategory {
        ToolCategory::Exec
    }

    fn describe(&self, input: &Value) -> String {
        describe_with_id(CLOSE_AGENT_TOOL_NAME, input)
    }

    async fn execute(&self, input: Value) -> ToolResult {
        let id = match require_string(&input, "id") {
            Ok(id) => id,
            Err(error) => return error_result(error),
        };
        match self.manager.close(id).await {
            Ok(CloseOutcome::Closed { .. }) => ok_result("closed".to_string()),
            Ok(CloseOutcome::AlreadyClosed) => ok_result("was closed".to_string()),
            Err(error) => error_result(error),
        }
    }
}

#[cfg(test)]
#[path = "tools_test.rs"]
mod tools_test;
