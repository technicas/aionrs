//! Session-local solo task board: `TaskCreate`, `TaskUpdate`, `TaskList`.
//!
//! The board tracks planning entries (ids `t1`, `t2`, ...) with four states,
//! optional dependencies, owner labels and metadata. It is private to one solo
//! session and is not the shared team task board (`team_task_*` MCP tools);
//! `TaskOutput` / `TaskStop` operate on running background tasks, not on board
//! entries.

use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use aion_protocol::events::ToolCategory;
use aion_types::tool::{JsonSchema, ToolResult};

use crate::Tool;
use crate::truncate_utf8;

pub const TASK_CREATE_TOOL_NAME: &str = "TaskCreate";
pub const TASK_UPDATE_TOOL_NAME: &str = "TaskUpdate";
pub const TASK_LIST_TOOL_NAME: &str = "TaskList";

/// Tool names owned by the solo task board.
pub const TASK_BOARD_TOOL_NAMES: &[&str] = &[TASK_CREATE_TOOL_NAME, TASK_UPDATE_TOOL_NAME, TASK_LIST_TOOL_NAME];

/// Maximum number of active (non-deleted) tasks kept on one board.
pub const MAX_TASKS: usize = 64;
pub const MAX_SUBJECT_CHARS: usize = 200;
pub const MAX_DESCRIPTION_CHARS: usize = 2000;
pub const MAX_OWNER_CHARS: usize = 80;
/// Maximum serialized size of the optional `metadata` object.
pub const MAX_METADATA_BYTES: usize = 4096;
pub const TASK_STATUSES: &[&str] = &["pending", "in_progress", "completed", "deleted"];

const DESCRIPTION_MAX_CHARS: usize = 80;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskStatus {
    Pending,
    InProgress,
    Completed,
    Deleted,
}

impl TaskStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::InProgress => "in_progress",
            Self::Completed => "completed",
            Self::Deleted => "deleted",
        }
    }

    pub fn parse(value: &str) -> Result<Self, String> {
        match value {
            "pending" => Ok(Self::Pending),
            "in_progress" => Ok(Self::InProgress),
            "completed" => Ok(Self::Completed),
            "deleted" => Ok(Self::Deleted),
            other => Err(format!(
                "status '{other}' is invalid; expected one of: {}",
                TASK_STATUSES.join(", ")
            )),
        }
    }
}

impl std::fmt::Display for TaskStatus {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TaskItem {
    pub id: String,
    pub subject: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    pub status: TaskStatus,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub owner: Option<String>,
    pub blocked_by: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub metadata: Option<Value>,
    pub created_at: i64,
    pub updated_at: i64,
}

impl TaskItem {
    fn dependency_list(&self) -> String {
        if self.blocked_by.is_empty() {
            "-".to_string()
        } else {
            self.blocked_by.join(",")
        }
    }

    fn owner_label(&self) -> &str {
        self.owner.as_deref().unwrap_or("-")
    }
}

/// Field changes applied by `TaskBoard::update`.
///
/// `None` leaves a field unchanged; for nullable fields `Some(None)` clears it
/// and `Some(Some(value))` replaces it.
#[derive(Debug, Default, Clone)]
pub struct TaskPatch {
    pub status: Option<TaskStatus>,
    pub subject: Option<String>,
    pub description: Option<Option<String>>,
    pub owner: Option<Option<String>>,
    pub blocked_by: Option<Vec<String>>,
    pub metadata: Option<Option<Value>>,
}

impl TaskPatch {
    pub fn is_empty(&self) -> bool {
        self.status.is_none()
            && self.subject.is_none()
            && self.description.is_none()
            && self.owner.is_none()
            && self.blocked_by.is_none()
            && self.metadata.is_none()
    }
}

#[derive(Debug, Default, Clone)]
pub struct TaskListFilter {
    pub owner: Option<String>,
    /// Empty means no status filter.
    pub statuses: Vec<TaskStatus>,
    pub include_deleted: bool,
    pub limit: Option<usize>,
}

/// In-memory task board for one solo session.
pub struct TaskBoard {
    tasks: Vec<TaskItem>,
    next_seq: u64,
}

impl Default for TaskBoard {
    fn default() -> Self {
        Self::new()
    }
}

impl TaskBoard {
    pub fn new() -> Self {
        Self {
            tasks: Vec::new(),
            next_seq: 1,
        }
    }

    pub fn tasks(&self) -> &[TaskItem] {
        &self.tasks
    }

    pub fn create(
        &mut self,
        subject: &str,
        description: Option<&str>,
        owner: Option<&str>,
        blocked_by: &[String],
        metadata: Option<Value>,
    ) -> Result<TaskItem, String> {
        let subject = validate_subject(subject)?;
        let description = normalize_description(description)?;
        let owner = normalize_owner(owner)?;
        let metadata = normalize_metadata(metadata)?;
        let active = self
            .tasks
            .iter()
            .filter(|task| task.status != TaskStatus::Deleted)
            .count();
        if active >= MAX_TASKS {
            return Err(format!("Task board is full (max {MAX_TASKS}); delete finished tasks"));
        }
        // The next id is known before creation, so a caller that guesses it in
        // `blocked_by` is rejected as a self-dependency.
        let id = format!("t{}", self.next_seq);
        let dependencies = self.validate_dependencies(Some(&id), blocked_by)?;
        self.next_seq += 1;
        let now = now_millis();
        let task = TaskItem {
            id,
            subject,
            description,
            status: TaskStatus::Pending,
            owner,
            blocked_by: dependencies,
            metadata,
            created_at: now,
            updated_at: now,
        };
        self.tasks.push(task.clone());
        Ok(task)
    }

    pub fn update(&mut self, task_id: &str, patch: TaskPatch) -> Result<TaskItem, String> {
        let index = self
            .tasks
            .iter()
            .position(|task| task.id == task_id)
            .ok_or_else(|| format!("Task {task_id} not found"))?;
        if self.tasks[index].status == TaskStatus::Deleted {
            return Err(format!("Task {task_id} is deleted; create a new task instead"));
        }
        if patch.is_empty() {
            return Err("No fields to update".to_string());
        }

        let subject = match patch.subject.as_deref() {
            Some(subject) => Some(validate_subject(subject)?),
            None => None,
        };
        let description = match &patch.description {
            Some(value) => Some(normalize_description(value.as_deref())?),
            None => None,
        };
        let owner = match &patch.owner {
            Some(value) => Some(normalize_owner(value.as_deref())?),
            None => None,
        };
        let metadata = match &patch.metadata {
            Some(value) => Some(normalize_metadata(value.clone())?),
            None => None,
        };
        let blocked_by = match &patch.blocked_by {
            Some(deps) => Some(self.validate_dependencies(Some(task_id), deps)?),
            None => None,
        };

        let task = &mut self.tasks[index];
        if let Some(status) = patch.status {
            task.status = status;
        }
        if let Some(subject) = subject {
            task.subject = subject;
        }
        if let Some(description) = description {
            task.description = description;
        }
        if let Some(owner) = owner {
            task.owner = owner;
        }
        if let Some(blocked_by) = blocked_by {
            task.blocked_by = blocked_by;
        }
        if let Some(metadata) = metadata {
            task.metadata = metadata;
        }
        task.updated_at = now_millis();
        Ok(task.clone())
    }

    /// Return tasks in numeric id order after applying the filter.
    pub fn list(&self, filter: &TaskListFilter) -> Vec<TaskItem> {
        let mut matched: Vec<&TaskItem> = self
            .tasks
            .iter()
            .filter(|task| {
                if !filter.include_deleted && task.status == TaskStatus::Deleted {
                    return false;
                }
                if let Some(owner) = filter.owner.as_deref()
                    && task.owner.as_deref() != Some(owner)
                {
                    return false;
                }
                if !filter.statuses.is_empty() && !filter.statuses.contains(&task.status) {
                    return false;
                }
                true
            })
            .collect();
        matched.sort_by_key(|task| task_numeric_id(task));
        if let Some(limit) = filter.limit {
            matched.truncate(limit);
        }
        matched.into_iter().cloned().collect()
    }

    /// A task is blocked while any listed dependency is still pending or in
    /// progress; completed, deleted and missing dependencies do not block.
    pub fn is_blocked(&self, task: &TaskItem) -> bool {
        task.blocked_by.iter().any(|dep_id| {
            self.tasks
                .iter()
                .any(|task| task.id == *dep_id && matches!(task.status, TaskStatus::Pending | TaskStatus::InProgress))
        })
    }

    pub fn render_task_line(&self, task: &TaskItem) -> String {
        format!(
            "- {} | {} | owner={} | blocked_by=[{}] | blocked={} | {}",
            task.id,
            task.status,
            task.owner_label(),
            task.dependency_list(),
            self.is_blocked(task),
            task.subject
        )
    }

    /// One-line summary returned by create/update tools.
    pub fn render_summary_line(&self, verb: &str, task: &TaskItem) -> String {
        format!(
            "{verb} {} | {} | owner={} | blocked_by=[{}] | blocked={} | {}",
            task.id,
            task.status,
            task.owner_label(),
            task.dependency_list(),
            self.is_blocked(task),
            task.subject
        )
    }

    fn validate_dependencies(&self, self_id: Option<&str>, requested: &[String]) -> Result<Vec<String>, String> {
        let mut dependencies = Vec::with_capacity(requested.len());
        for raw in requested {
            let id = raw.trim();
            if id.is_empty() {
                return Err("blocked_by entries must be non-empty task ids".to_string());
            }
            if Some(id) == self_id {
                return Err(format!("Task {id} cannot depend on itself"));
            }
            if !self.tasks.iter().any(|task| task.id == id) {
                return Err(format!("blocked_by references unknown task: {id}"));
            }
            if !dependencies.iter().any(|existing| existing == id) {
                dependencies.push(id.to_string());
            }
        }
        if let Some(self_id) = self_id {
            self.reject_cycles(self_id, &dependencies)?;
        }
        Ok(dependencies)
    }

    fn reject_cycles(&self, self_id: &str, dependencies: &[String]) -> Result<(), String> {
        for dep in dependencies {
            let mut path = Vec::new();
            let mut visited = Vec::new();
            if self.path_to(dep, self_id, &mut visited, &mut path) {
                let mut cycle = Vec::with_capacity(path.len() + 1);
                cycle.push(self_id.to_string());
                cycle.extend(path);
                return Err(format!("blocked_by would create a cycle: {}", cycle.join(" -> ")));
            }
        }
        Ok(())
    }

    fn path_to(&self, current: &str, target: &str, visited: &mut Vec<String>, path: &mut Vec<String>) -> bool {
        if current == target {
            path.push(current.to_string());
            return true;
        }
        if visited.iter().any(|seen| seen == current) {
            return false;
        }
        visited.push(current.to_string());
        path.push(current.to_string());
        let Some(task) = self.tasks.iter().find(|task| task.id == current) else {
            path.pop();
            return false;
        };
        for dep in &task.blocked_by {
            if self.path_to(dep, target, visited, path) {
                return true;
            }
        }
        path.pop();
        false
    }
}

fn now_millis() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| i64::try_from(duration.as_millis()).unwrap_or(i64::MAX))
        .unwrap_or(0)
}

fn task_numeric_id(task: &TaskItem) -> u64 {
    task.id
        .strip_prefix('t')
        .and_then(|digits| digits.parse::<u64>().ok())
        .unwrap_or(u64::MAX)
}

fn validate_subject(subject: &str) -> Result<String, String> {
    let trimmed = subject.trim();
    if trimmed.is_empty() {
        return Err("subject must not be empty".to_string());
    }
    if trimmed.chars().count() > MAX_SUBJECT_CHARS {
        return Err(format!("subject exceeds {MAX_SUBJECT_CHARS} characters"));
    }
    Ok(trimmed.to_string())
}

fn normalize_description(description: Option<&str>) -> Result<Option<String>, String> {
    match description {
        None => Ok(None),
        Some(text) => {
            let trimmed = text.trim();
            if trimmed.is_empty() {
                return Ok(None);
            }
            if trimmed.chars().count() > MAX_DESCRIPTION_CHARS {
                return Err(format!("description exceeds {MAX_DESCRIPTION_CHARS} characters"));
            }
            Ok(Some(trimmed.to_string()))
        }
    }
}

fn normalize_owner(owner: Option<&str>) -> Result<Option<String>, String> {
    match owner {
        None => Ok(None),
        Some(text) => {
            let trimmed = text.trim();
            if trimmed.is_empty() {
                return Ok(None);
            }
            if trimmed.chars().count() > MAX_OWNER_CHARS {
                return Err(format!("owner exceeds {MAX_OWNER_CHARS} characters"));
            }
            Ok(Some(trimmed.to_string()))
        }
    }
}

fn normalize_metadata(metadata: Option<Value>) -> Result<Option<Value>, String> {
    match metadata {
        None | Some(Value::Null) => Ok(None),
        Some(value) if !value.is_object() => Err("metadata must be a JSON object".to_string()),
        Some(value) => {
            let serialized =
                serde_json::to_string(&value).map_err(|error| format!("metadata is not serializable: {error}"))?;
            if serialized.len() > MAX_METADATA_BYTES {
                return Err(format!("metadata exceeds {MAX_METADATA_BYTES} bytes when serialized"));
            }
            Ok(Some(value))
        }
    }
}

fn lock_board(board: &Mutex<TaskBoard>) -> MutexGuard<'_, TaskBoard> {
    board.lock().unwrap_or_else(PoisonError::into_inner)
}

fn optional_string_field(input: &Value, key: &str) -> Result<Option<String>, String> {
    match input.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(value)) => Ok(Some(value.clone())),
        Some(_) => Err(format!("'{key}' must be a string")),
    }
}

fn parse_string_array(value: &Value, key: &str) -> Result<Vec<String>, String> {
    let Some(items) = value.as_array() else {
        return Err(format!("'{key}' must be an array of strings"));
    };
    let mut parsed = Vec::with_capacity(items.len());
    for item in items {
        match item {
            Value::String(id) => parsed.push(id.clone()),
            _ => return Err(format!("'{key}' must be an array of strings")),
        }
    }
    Ok(parsed)
}

// ---------------------------------------------------------------------------
// TaskCreate
// ---------------------------------------------------------------------------

pub struct TaskCreateTool {
    board: Arc<Mutex<TaskBoard>>,
}

impl TaskCreateTool {
    pub fn new(board: Arc<Mutex<TaskBoard>>) -> Self {
        Self { board }
    }
}

#[async_trait]
impl Tool for TaskCreateTool {
    fn name(&self) -> &str {
        TASK_CREATE_TOOL_NAME
    }

    fn description(&self) -> &str {
        "Create a task on the session-local solo task board — a planning list for multi-step work, \
         not an execution entity.\n\n\
         - Session-local and solo-private. This is NOT the shared team board: in a team conversation use \
         team_task_create/team_task_update/team_task_list instead, and do not maintain both boards.\n\
         - Do not keep both TodoWrite and the task board for the same list; prefer the task board for \
         multi-step work.\n\
         - New tasks start as pending and receive ids t1, t2, ...; valid statuses are pending, \
         in_progress, completed, deleted.\n\
         - subject is required (max 200 chars); description max 2000; owner is an optional free label \
         (max 80); blocked_by lists existing task ids (no self-dependency or cycles); metadata must be \
         a JSON object (max 4 KiB serialized).\n\
         - Up to 64 active (non-deleted) tasks. The board does not edit files or run commands; use \
         TaskUpdate to advance status and TaskList to inspect the board."
    }

    fn input_schema(&self) -> JsonSchema {
        json!({
            "type": "object",
            "additionalProperties": false,
            "properties": {
                "subject": {
                    "type": "string",
                    "description": "Short imperative task title (max 200 chars)"
                },
                "description": {
                    "type": "string",
                    "description": "Optional details/acceptance criteria (max 2000 chars)"
                },
                "owner": {
                    "type": "string",
                    "description": "Optional free-form label; e.g. main, a sub-agent name"
                },
                "blocked_by": {
                    "type": "array",
                    "items": { "type": "string" },
                    "description": "Existing task ids this task depends on"
                },
                "metadata": {
                    "type": "object",
                    "description": "Optional JSON object for extension fields"
                }
            },
            "required": ["subject"]
        })
    }

    fn is_concurrency_safe(&self, _input: &Value) -> bool {
        false
    }

    async fn execute(&self, input: Value) -> ToolResult {
        let subject = match input.get("subject") {
            Some(Value::String(subject)) => subject.clone(),
            Some(_) => {
                return ToolResult {
                    content: "'subject' must be a string".to_string(),
                    is_error: true,
                };
            }
            None => {
                return ToolResult {
                    content: "Missing required parameter: subject".to_string(),
                    is_error: true,
                };
            }
        };
        let description = match optional_string_field(&input, "description") {
            Ok(value) => value,
            Err(message) => {
                return ToolResult {
                    content: message,
                    is_error: true,
                };
            }
        };
        let owner = match optional_string_field(&input, "owner") {
            Ok(value) => value,
            Err(message) => {
                return ToolResult {
                    content: message,
                    is_error: true,
                };
            }
        };
        let blocked_by = match input.get("blocked_by") {
            None | Some(Value::Null) => Vec::new(),
            Some(value) => match parse_string_array(value, "blocked_by") {
                Ok(ids) => ids,
                Err(message) => {
                    return ToolResult {
                        content: message,
                        is_error: true,
                    };
                }
            },
        };
        let metadata = match input.get("metadata") {
            None | Some(Value::Null) => None,
            Some(value) if value.is_object() => Some(value.clone()),
            Some(_) => {
                return ToolResult {
                    content: "'metadata' must be a JSON object".to_string(),
                    is_error: true,
                };
            }
        };

        let mut board = lock_board(&self.board);
        match board.create(
            &subject,
            description.as_deref(),
            owner.as_deref(),
            &blocked_by,
            metadata,
        ) {
            Ok(task) => ToolResult {
                content: board.render_summary_line("Created", &task),
                is_error: false,
            },
            Err(message) => ToolResult {
                content: message,
                is_error: true,
            },
        }
    }

    fn category(&self) -> ToolCategory {
        ToolCategory::Info
    }

    fn describe(&self, input: &Value) -> String {
        let subject = input.get("subject").and_then(Value::as_str).unwrap_or("");
        format!("TaskCreate: {}", truncate_utf8(subject, DESCRIPTION_MAX_CHARS))
    }
}

// ---------------------------------------------------------------------------
// TaskUpdate
// ---------------------------------------------------------------------------

pub struct TaskUpdateTool {
    board: Arc<Mutex<TaskBoard>>,
}

impl TaskUpdateTool {
    pub fn new(board: Arc<Mutex<TaskBoard>>) -> Self {
        Self { board }
    }
}

#[async_trait]
impl Tool for TaskUpdateTool {
    fn name(&self) -> &str {
        TASK_UPDATE_TOOL_NAME
    }

    fn description(&self) -> &str {
        "Update one task on the session-local solo task board (not the shared team board; in a team \
         conversation use team_task_update instead).\n\n\
         - task_id is required. Provide at least one of: status, subject, description, owner, blocked_by, \
         metadata.\n\
         - status is one of pending, in_progress, completed, deleted. Mark a task completed only when the \
         work is truly done and verified; reopened tasks may return to in_progress.\n\
         - description, owner and metadata are replaced wholesale; pass null (or an empty string for \
         description/owner) to clear them.\n\
         - blocked_by replaces the dependency list; every id must exist, cannot be the task itself, and \
         must not create a cycle.\n\
         - A deleted task cannot be updated or revived; create a new task instead. Completing a task \
         does not rewrite downstream blocked_by lists: dependents unblock automatically while their \
         dependencies are completed or deleted."
    }

    fn input_schema(&self) -> JsonSchema {
        json!({
            "type": "object",
            "additionalProperties": false,
            "properties": {
                "task_id": {
                    "type": "string",
                    "description": "Task id, e.g. t1"
                },
                "status": {
                    "type": "string",
                    "enum": TASK_STATUSES
                },
                "subject": {
                    "type": "string"
                },
                "description": {
                    "type": ["string", "null"]
                },
                "owner": {
                    "type": ["string", "null"],
                    "description": "null/empty clears the owner"
                },
                "blocked_by": {
                    "type": "array",
                    "items": { "type": "string" }
                },
                "metadata": {
                    "type": ["object", "null"]
                }
            },
            "required": ["task_id"]
        })
    }

    fn is_concurrency_safe(&self, _input: &Value) -> bool {
        false
    }

    async fn execute(&self, input: Value) -> ToolResult {
        let task_id = match input.get("task_id") {
            Some(Value::String(id)) if !id.trim().is_empty() => id.trim().to_string(),
            Some(Value::String(_)) => {
                return ToolResult {
                    content: "'task_id' must not be empty".to_string(),
                    is_error: true,
                };
            }
            Some(_) => {
                return ToolResult {
                    content: "'task_id' must be a string".to_string(),
                    is_error: true,
                };
            }
            None => {
                return ToolResult {
                    content: "Missing required parameter: task_id".to_string(),
                    is_error: true,
                };
            }
        };

        let mut patch = TaskPatch::default();
        match input.get("status") {
            None => {}
            Some(Value::String(value)) => match TaskStatus::parse(value) {
                Ok(status) => patch.status = Some(status),
                Err(message) => {
                    return ToolResult {
                        content: message,
                        is_error: true,
                    };
                }
            },
            Some(_) => {
                return ToolResult {
                    content: "'status' must be a string".to_string(),
                    is_error: true,
                };
            }
        }
        match input.get("subject") {
            None => {}
            Some(Value::String(value)) => patch.subject = Some(value.clone()),
            Some(_) => {
                return ToolResult {
                    content: "'subject' must be a string".to_string(),
                    is_error: true,
                };
            }
        }
        match input.get("description") {
            None => {}
            Some(Value::Null) => patch.description = Some(None),
            Some(Value::String(value)) => patch.description = Some(Some(value.clone())),
            Some(_) => {
                return ToolResult {
                    content: "'description' must be a string or null".to_string(),
                    is_error: true,
                };
            }
        }
        match input.get("owner") {
            None => {}
            Some(Value::Null) => patch.owner = Some(None),
            Some(Value::String(value)) => patch.owner = Some(Some(value.clone())),
            Some(_) => {
                return ToolResult {
                    content: "'owner' must be a string or null".to_string(),
                    is_error: true,
                };
            }
        }
        match input.get("blocked_by") {
            None => {}
            Some(value) => match parse_string_array(value, "blocked_by") {
                Ok(ids) => patch.blocked_by = Some(ids),
                Err(message) => {
                    return ToolResult {
                        content: message,
                        is_error: true,
                    };
                }
            },
        }
        match input.get("metadata") {
            None => {}
            Some(Value::Null) => patch.metadata = Some(None),
            Some(value) if value.is_object() => patch.metadata = Some(Some(value.clone())),
            Some(_) => {
                return ToolResult {
                    content: "'metadata' must be a JSON object or null".to_string(),
                    is_error: true,
                };
            }
        }

        let mut board = lock_board(&self.board);
        match board.update(&task_id, patch) {
            Ok(task) => ToolResult {
                content: board.render_summary_line("Updated", &task),
                is_error: false,
            },
            Err(message) => ToolResult {
                content: message,
                is_error: true,
            },
        }
    }

    fn category(&self) -> ToolCategory {
        ToolCategory::Info
    }

    fn describe(&self, input: &Value) -> String {
        let id = input.get("task_id").and_then(Value::as_str).unwrap_or("");
        format!("TaskUpdate: {}", truncate_utf8(id, DESCRIPTION_MAX_CHARS))
    }
}

// ---------------------------------------------------------------------------
// TaskList
// ---------------------------------------------------------------------------

pub struct TaskListTool {
    board: Arc<Mutex<TaskBoard>>,
}

impl TaskListTool {
    pub fn new(board: Arc<Mutex<TaskBoard>>) -> Self {
        Self { board }
    }
}

#[async_trait]
impl Tool for TaskListTool {
    fn name(&self) -> &str {
        TASK_LIST_TOOL_NAME
    }

    fn description(&self) -> &str {
        "List tasks on the session-local solo task board in id order (t1, t2, ...). For background \
         commands use ListBackgroundTasks; for background sub-agents use ListAgents; these are not task \
         board entries. In a team conversation the shared board is team_task_list instead.\n\n\
         - Optional filters: owner (exact match), status (one status or an array), include_deleted \
         (default false), limit (1-200).\n\
         - Each line shows id, status, owner, blocked_by, blocked, and subject. blocked=true means at \
         least one dependency is still pending or in_progress; completed, deleted and missing \
         dependencies do not block. metadata is not shown.\n\
         - Read-only: the board does not run or track background work."
    }

    fn input_schema(&self) -> JsonSchema {
        json!({
            "type": "object",
            "additionalProperties": false,
            "properties": {
                "owner": {
                    "type": "string"
                },
                "status": {
                    "anyOf": [
                        { "type": "string", "enum": TASK_STATUSES },
                        {
                            "type": "array",
                            "items": { "type": "string", "enum": TASK_STATUSES },
                            "minItems": 1
                        }
                    ]
                },
                "include_deleted": {
                    "type": "boolean",
                    "description": "Default false"
                },
                "limit": {
                    "type": "integer",
                    "minimum": 1,
                    "maximum": 200
                }
            }
        })
    }

    fn is_concurrency_safe(&self, _input: &Value) -> bool {
        true
    }

    async fn execute(&self, input: Value) -> ToolResult {
        let owner = match input.get("owner") {
            None | Some(Value::Null) => None,
            Some(Value::String(value)) => Some(value.clone()),
            Some(_) => {
                return ToolResult {
                    content: "'owner' must be a string".to_string(),
                    is_error: true,
                };
            }
        };

        let mut statuses = Vec::new();
        match input.get("status") {
            None | Some(Value::Null) => {}
            Some(Value::String(value)) => match TaskStatus::parse(value) {
                Ok(status) => statuses.push(status),
                Err(message) => {
                    return ToolResult {
                        content: message,
                        is_error: true,
                    };
                }
            },
            Some(Value::Array(items)) => {
                if items.is_empty() {
                    return ToolResult {
                        content: "'status' array must not be empty".to_string(),
                        is_error: true,
                    };
                }
                for item in items {
                    let Some(value) = item.as_str() else {
                        return ToolResult {
                            content: "'status' must be a status string or an array of status strings".to_string(),
                            is_error: true,
                        };
                    };
                    match TaskStatus::parse(value) {
                        Ok(status) => statuses.push(status),
                        Err(message) => {
                            return ToolResult {
                                content: message,
                                is_error: true,
                            };
                        }
                    }
                }
            }
            Some(_) => {
                return ToolResult {
                    content: "'status' must be a status string or an array of status strings".to_string(),
                    is_error: true,
                };
            }
        }

        let include_deleted = match input.get("include_deleted") {
            None | Some(Value::Null) => false,
            Some(Value::Bool(value)) => *value,
            Some(_) => {
                return ToolResult {
                    content: "'include_deleted' must be a boolean".to_string(),
                    is_error: true,
                };
            }
        };

        let limit = match input.get("limit") {
            None | Some(Value::Null) => None,
            Some(value) => match value.as_u64() {
                Some(limit) if (1..=200).contains(&limit) => Some(limit as usize),
                _ => {
                    return ToolResult {
                        content: "'limit' must be an integer between 1 and 200".to_string(),
                        is_error: true,
                    };
                }
            },
        };

        let board = lock_board(&self.board);
        let tasks = board.list(&TaskListFilter {
            owner,
            statuses,
            include_deleted,
            limit,
        });
        if tasks.is_empty() {
            return ToolResult {
                content: "No tasks.".to_string(),
                is_error: false,
            };
        }
        let mut lines = vec![format!("Tasks ({}):", tasks.len())];
        lines.extend(tasks.iter().map(|task| board.render_task_line(task)));
        ToolResult {
            content: lines.join("\n"),
            is_error: false,
        }
    }

    fn category(&self) -> ToolCategory {
        ToolCategory::Info
    }

    fn describe(&self, _input: &Value) -> String {
        "List tasks".to_string()
    }
}

#[cfg(test)]
#[path = "task_board_test.rs"]
mod task_board_test;
