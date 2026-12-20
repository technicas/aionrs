use async_trait::async_trait;
use serde_json::{Value, json};

use aion_protocol::events::ToolCategory;
use aion_types::tool::{JsonSchema, ToolResult};

use crate::Tool;

/// Tool name expected by hosts that map the snapshot into a plan/todo view.
pub const TODOWRITE_TOOL_NAME: &str = "TodoWrite";
/// Maximum entries accepted in one full-snapshot update.
pub const MAX_TODO_ENTRIES: usize = 64;
/// Maximum characters accepted for one todo's `content`.
pub const MAX_TODO_CONTENT_CHARS: usize = 2000;

const TODO_STATUSES: &[&str] = &["pending", "in_progress", "completed", "failed", "cancelled", "skipped"];
const TODO_PRIORITIES: &[&str] = &["low", "medium", "high"];

/// Built-in tool that records the agent's current task list.
///
/// Every call carries the complete list (full-snapshot semantics): replacing
/// the list is how items are added, reordered, completed or removed. The tool
/// itself is stateless — it validates the snapshot and returns a short summary;
/// hosts observe the tool call input (name `TodoWrite`, `todos` array) to render
/// progress.
pub struct TodoWriteTool;

impl TodoWriteTool {
    pub fn new() -> Self {
        Self
    }
}

impl Default for TodoWriteTool {
    fn default() -> Self {
        Self::new()
    }
}

#[derive(Default, Debug, PartialEq, Eq)]
struct TodoSummary {
    pending: usize,
    in_progress: usize,
    completed: usize,
    failed: usize,
    cancelled: usize,
    skipped: usize,
    total: usize,
}

impl TodoSummary {
    fn format(&self) -> String {
        let mut parts = Vec::new();
        for (status, count) in [
            ("completed", self.completed),
            ("in_progress", self.in_progress),
            ("pending", self.pending),
            ("failed", self.failed),
            ("cancelled", self.cancelled),
            ("skipped", self.skipped),
        ] {
            if count > 0 {
                parts.push(format!("{status}: {count}"));
            }
        }
        format!("Todo list updated: {} items ({})", self.total, parts.join(", "))
    }
}

fn validate_status(value: &Value, index: usize) -> Result<&'static str, String> {
    let Some(status) = value.as_str() else {
        return Err(format!("todos[{index}].status must be a string"));
    };
    TODO_STATUSES
        .iter()
        .copied()
        .find(|allowed| *allowed == status)
        .ok_or_else(|| {
            format!(
                "todos[{index}].status '{status}' is invalid; expected one of: {}",
                TODO_STATUSES.join(", ")
            )
        })
}

fn validate_optional_string(value: Option<&Value>, field: &str, index: usize) -> Result<(), String> {
    match value {
        None | Some(Value::Null) => Ok(()),
        Some(Value::String(_)) => Ok(()),
        Some(_) => Err(format!("todos[{index}].{field} must be a string")),
    }
}

fn validate_todos(input: &Value) -> Result<TodoSummary, String> {
    let Some(todos) = input.get("todos") else {
        return Err("Missing required parameter: todos".to_string());
    };
    let Some(items) = todos.as_array() else {
        return Err("`todos` must be an array".to_string());
    };
    if items.is_empty() {
        return Err("`todos` must not be empty".to_string());
    }
    if items.len() > MAX_TODO_ENTRIES {
        return Err(format!(
            "`todos` has {} entries; maximum is {MAX_TODO_ENTRIES}",
            items.len()
        ));
    }

    let mut summary = TodoSummary {
        total: items.len(),
        ..Default::default()
    };
    for (index, item) in items.iter().enumerate() {
        let Some(entry) = item.as_object() else {
            return Err(format!("todos[{index}] must be an object"));
        };
        let Some(content) = entry.get("content").and_then(Value::as_str) else {
            return Err(format!("todos[{index}].content must be a string"));
        };
        let trimmed = content.trim();
        if trimmed.is_empty() {
            return Err(format!("todos[{index}].content must not be empty"));
        }
        if trimmed.chars().count() > MAX_TODO_CONTENT_CHARS {
            return Err(format!(
                "todos[{index}].content exceeds {MAX_TODO_CONTENT_CHARS} characters"
            ));
        }
        let Some(status_value) = entry.get("status") else {
            return Err(format!("todos[{index}].status is required"));
        };
        let status = validate_status(status_value, index)?;
        validate_optional_string(entry.get("active_text"), "active_text", index)?;
        if let Some(priority) = entry.get("priority")
            && !priority.is_null()
        {
            let Some(priority) = priority.as_str() else {
                return Err(format!("todos[{index}].priority must be a string"));
            };
            if !TODO_PRIORITIES.contains(&priority) {
                return Err(format!(
                    "todos[{index}].priority '{priority}' is invalid; expected one of: {}",
                    TODO_PRIORITIES.join(", ")
                ));
            }
        }
        match status {
            "pending" => summary.pending += 1,
            "in_progress" => summary.in_progress += 1,
            "completed" => summary.completed += 1,
            "failed" => summary.failed += 1,
            "cancelled" => summary.cancelled += 1,
            "skipped" => summary.skipped += 1,
            _ => unreachable!("status was validated against TODO_STATUSES"),
        }
    }
    Ok(summary)
}

#[async_trait]
impl Tool for TodoWriteTool {
    fn name(&self) -> &str {
        TODOWRITE_TOOL_NAME
    }

    fn description(&self) -> &str {
        "Record and update the task list for the current work. Each call replaces the \
         entire list with the provided `todos` snapshot (full-snapshot semantics), so \
         always send every item, including ones that are already completed.\n\n\
         - Use it for multi-step work: break the task into concrete steps, keep one item \
           `in_progress` while working on it, and mark items `completed` as soon as they \
           are done.\n\
         - Keep items short and specific; use `active_text` to describe the current \
           activity for an `in_progress` item when it differs from `content`.\n\
         - Statuses: pending, in_progress, completed, failed, cancelled, skipped.\n\
         - Up to 64 items; each `content` at most 2000 characters.\n\
         - The list is user-visible progress; it does not change files or run commands."
    }

    fn input_schema(&self) -> JsonSchema {
        json!({
            "type": "object",
            "properties": {
                "todos": {
                    "type": "array",
                    "description": "Complete task list snapshot; replaces the previous list.",
                    "minItems": 1,
                    "maxItems": MAX_TODO_ENTRIES,
                    "items": {
                        "type": "object",
                        "properties": {
                            "content": {
                                "type": "string",
                                "description": "Short task description shown to the user."
                            },
                            "status": {
                                "type": "string",
                                "enum": TODO_STATUSES,
                                "description": "Current state of the item."
                            },
                            "active_text": {
                                "type": "string",
                                "description": "Optional wording shown while the item is in_progress."
                            },
                            "priority": {
                                "type": "string",
                                "enum": TODO_PRIORITIES,
                                "description": "Optional priority hint."
                            }
                        },
                        "required": ["content", "status"]
                    }
                }
            },
            "required": ["todos"]
        })
    }

    fn is_concurrency_safe(&self, _input: &Value) -> bool {
        true
    }

    async fn execute(&self, input: Value) -> ToolResult {
        match validate_todos(&input) {
            Ok(summary) => ToolResult {
                content: summary.format(),
                is_error: false,
            },
            Err(message) => ToolResult {
                content: format!("Invalid todo list: {message}"),
                is_error: true,
            },
        }
    }

    fn category(&self) -> ToolCategory {
        ToolCategory::Info
    }
}

#[cfg(test)]
#[path = "todo_write_test.rs"]
mod todo_write_test;
