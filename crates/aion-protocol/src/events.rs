use aion_types::message::ImageInputCapability;
use serde::Serialize;
use serde_json::Value;

/// Events emitted by the agent to the client (Agent -> Client)
#[derive(Debug, Serialize)]
#[serde(tag = "type")]
#[serde(rename_all = "snake_case")]
pub enum ProtocolEvent {
    Ready {
        version: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        session_id: Option<String>,
        capabilities: Capabilities,
    },
    StreamStart {
        msg_id: String,
    },
    TextDelta {
        text: String,
        msg_id: String,
    },
    Thinking {
        text: String,
        msg_id: String,
    },
    ToolRequest {
        msg_id: String,
        call_id: String,
        tool: ToolInfo,
    },
    ToolRunning {
        msg_id: String,
        call_id: String,
        tool_name: String,
    },
    ToolResult {
        msg_id: String,
        call_id: String,
        tool_name: String,
        status: ToolStatus,
        output: String,
        output_type: OutputType,
        #[serde(skip_serializing_if = "Option::is_none")]
        metadata: Option<Value>,
    },
    ToolCancelled {
        msg_id: String,
        call_id: String,
        reason: String,
    },
    AskUserQuestion {
        msg_id: String,
        call_id: String,
        questions: Value,
    },
    /// MCP server `elicitation/create` request awaiting a host answer
    /// (`ProtocolCommand::AnswerElicitation`).
    ElicitationRequest {
        request_id: String,
        server: String,
        message: String,
        requested_schema: Value,
    },
    /// Background task reached a terminal state (natural exit or kill).
    /// The task's output body is not included; read it with `BashOutput`.
    BackgroundTaskUpdate {
        task_id: String,
        status: BackgroundTaskStatus,
        #[serde(skip_serializing_if = "Option::is_none")]
        exit_code: Option<i32>,
        output_path: String,
        elapsed_ms: u64,
    },
    /// Observability notice for one hook invocation (`[hooks.<event>]`).
    /// Carries metadata only — never prompts, tool input/output, hook
    /// commands or hook output text.
    HookEvent {
        /// Hook event name, e.g. `post_tool_use`, `turn_end`, `session_end`.
        event: String,
        /// Hook name from config (`[[hooks.<event>]] name`).
        hook: String,
        action: HookEventAction,
        level: HookEventLevel,
        /// Tool name for tool-scoped hook events; omitted otherwise.
        #[serde(skip_serializing_if = "Option::is_none")]
        tool: Option<String>,
    },
    PlanSubmitted {
        msg_id: String,
        call_id: String,
        plan: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        plan_path: Option<String>,
    },
    SubagentUpdate {
        subagent_id: String,
        name: String,
        status: SubagentStatus,
        #[serde(skip_serializing_if = "Option::is_none")]
        parent_call_id: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        description: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        turns: Option<usize>,
        #[serde(skip_serializing_if = "Option::is_none")]
        tokens_in: Option<u64>,
        #[serde(skip_serializing_if = "Option::is_none")]
        tokens_out: Option<u64>,
        #[serde(skip_serializing_if = "Option::is_none")]
        elapsed_ms: Option<u64>,
        /// Total tool steps executed by this sub-agent across all runs,
        /// including steps beyond the emitted cap.
        #[serde(skip_serializing_if = "Option::is_none")]
        steps_total: Option<u64>,
        /// Plain-text result excerpt for a `completed` sub-agent (≤ 1000
        /// characters; over-long text is truncated to 999 + `…`). Omitted for
        /// other states and when empty.
        #[serde(skip_serializing_if = "Option::is_none")]
        result_excerpt: Option<String>,
        /// Plain-text error excerpt for a `failed` sub-agent (≤ 1000
        /// characters; over-long text is truncated to 999 + `…`). Omitted for
        /// other states and when empty.
        #[serde(skip_serializing_if = "Option::is_none")]
        error_excerpt: Option<String>,
        /// Resolved sub-agent type (e.g. `explore`, `verifier`, `fork`,
        /// `general`, or a configured agent name). Omitted when unavailable
        /// (older emitters).
        #[serde(skip_serializing_if = "Option::is_none")]
        agent_type: Option<String>,
    },
    /// One tool-call lifecycle step inside a background sub-agent.
    ///
    /// Carries metadata only: sub-agent id, run version, step index, tool-call
    /// id, tool name, status and optional elapsed time. Tool input/output and
    /// model text/thinking are never included.
    SubagentStep {
        subagent_id: String,
        run_seq: u64,
        step_index: u32,
        call_id: String,
        tool_name: String,
        status: StepStatus,
        #[serde(skip_serializing_if = "Option::is_none")]
        elapsed_ms: Option<u64>,
    },
    StreamEnd {
        msg_id: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        usage: Option<Usage>,
    },
    Error {
        #[serde(skip_serializing_if = "Option::is_none")]
        msg_id: Option<String>,
        error: ErrorInfo,
    },
    Info {
        msg_id: String,
        message: String,
        /// Optional severity. Omitted on the wire by legacy emitters; hosts
        /// should treat an absent level as `success` (historical behaviour).
        #[serde(skip_serializing_if = "Option::is_none")]
        level: Option<InfoLevel>,
    },
    ConfigChanged {
        capabilities: Capabilities,
    },
    McpReady {
        name: String,
        tools: Vec<String>,
    },
    Pong,
}

#[derive(Debug, Clone, Serialize)]
pub struct Capabilities {
    pub tool_approval: bool,
    pub image_input: ImageInputCapability,
    pub thinking: bool,
    pub effort: bool,
    pub effort_levels: Vec<String>,
    pub modes: Vec<String>,
    pub current_mode: String,
    pub mcp: bool,
}

#[derive(Debug, Serialize)]
pub struct ToolInfo {
    pub name: String,
    pub category: ToolCategory,
    pub args: Value,
    pub description: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolCategory {
    Info,
    Edit,
    Exec,
    Mcp,
}

impl std::fmt::Display for ToolCategory {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Info => write!(f, "info"),
            Self::Edit => write!(f, "edit"),
            Self::Exec => write!(f, "exec"),
            Self::Mcp => write!(f, "mcp"),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolStatus {
    Success,
    Error,
}

/// Severity of an informational (`info`) event.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum InfoLevel {
    Success,
    Info,
    Warning,
}

impl InfoLevel {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Success => "success",
            Self::Info => "info",
            Self::Warning => "warning",
        }
    }
}

impl std::fmt::Display for InfoLevel {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Lifecycle status of a session-scoped sub-agent.
/// What happened to one hook invocation (observability only).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum HookEventAction {
    /// Hook executed (zero or non-zero exit on a non-blocking event).
    Ran,
    /// A blocking hook exited non-zero and stopped the operation.
    Blocked,
    /// A blocking hook could not be executed.
    Failed,
    /// A hook exceeded its timeout.
    TimedOut,
}

impl HookEventAction {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Ran => "ran",
            Self::Blocked => "blocked",
            Self::Failed => "failed",
            Self::TimedOut => "timed_out",
        }
    }
}

impl std::fmt::Display for HookEventAction {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Severity of an observability hook notice.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum HookEventLevel {
    Info,
    Warn,
}

impl HookEventLevel {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Info => "info",
            Self::Warn => "warn",
        }
    }
}

impl std::fmt::Display for HookEventLevel {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Terminal/live status of a background shell task (`ExecCommand` with
/// `run_in_background`, `BashOutput`, `KillShell`, `ListBackgroundTasks`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum BackgroundTaskStatus {
    Running,
    Completed,
    Failed,
    Killed,
}

impl BackgroundTaskStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Running => "running",
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::Killed => "killed",
        }
    }
}

impl std::fmt::Display for BackgroundTaskStatus {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SubagentStatus {
    Running,
    Completed,
    Failed,
    Interrupted,
    Closed,
}

impl SubagentStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Running => "running",
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::Interrupted => "interrupted",
            Self::Closed => "closed",
        }
    }

    /// Whether the sub-agent has stopped and will not progress without an
    /// explicit `SendMessage` / `ResumeAgent` (or is permanently closed).
    pub fn is_terminal(self) -> bool {
        !matches!(self, Self::Running)
    }
}

impl std::fmt::Display for SubagentStatus {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Lifecycle status of one tool-call step inside a background sub-agent.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum StepStatus {
    Running,
    Done,
    Error,
}

impl StepStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Running => "running",
            Self::Done => "done",
            Self::Error => "error",
        }
    }
}

impl std::fmt::Display for StepStatus {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum OutputType {
    Text,
    Diff,
    Image,
}

#[derive(Debug, Serialize)]
pub struct Usage {
    pub input_tokens: u64,
    pub output_tokens: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cache_read_tokens: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cache_write_tokens: Option<u64>,
}

#[derive(Debug, Serialize)]
pub struct ErrorInfo {
    pub code: String,
    pub message: String,
    pub retryable: bool,
}

#[cfg(test)]
#[path = "events_test.rs"]
mod events_test;
