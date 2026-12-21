use aion_protocol::events::{BackgroundTaskStatus, HookEventAction, HookEventLevel, SubagentStatus};

/// Lifecycle update for a session-scoped sub-agent (background `Spawn`,
/// `ListAgents`, `WaitAgent`, `InterruptAgent`, `ResumeAgent`,
/// `SendMessage`, `CloseAgent`).
#[derive(Debug, Clone)]
pub struct SubagentUpdateEvent {
    pub subagent_id: String,
    pub name: String,
    pub status: SubagentStatus,
    pub parent_call_id: Option<String>,
    pub description: Option<String>,
    pub turns: Option<usize>,
    pub tokens_in: Option<u64>,
    pub tokens_out: Option<u64>,
    pub elapsed_ms: Option<u64>,
}

/// Terminal update for a background shell task (`ExecCommand` with
/// `run_in_background`). Emitted once per task when it stops running — by
/// natural exit (completed/failed) or by `KillShell` (killed). The task's
/// output body is not carried; read it with `BashOutput` / the output file.
#[derive(Debug, Clone)]
pub struct BackgroundTaskUpdateEvent {
    pub task_id: String,
    pub status: BackgroundTaskStatus,
    pub exit_code: Option<i32>,
    pub output_path: String,
    pub elapsed_ms: u64,
}

/// Metadata-only observability notice for one hook invocation. Never carries
/// prompts, tool input/output, hook commands or hook output text.
#[derive(Debug, Clone)]
pub struct HookEventInfo {
    pub event: String,
    pub hook: String,
    pub action: HookEventAction,
    pub level: HookEventLevel,
    pub tool: Option<String>,
}

/// Abstraction over output channels (terminal vs JSON stream protocol)
pub trait OutputSink: Send + Sync {
    /// Stream text delta from LLM
    fn emit_text_delta(&self, text: &str, msg_id: &str);

    /// Stream thinking content from LLM
    fn emit_thinking(&self, text: &str, msg_id: &str);

    /// Announce a tool call.
    fn emit_tool_call(&self, tool_use_id: &str, name: &str, input: &str);

    /// Display tool result.
    fn emit_tool_result(&self, tool_use_id: &str, name: &str, is_error: bool, content: &str);

    /// Signal start of a new message stream
    fn emit_stream_start(&self, msg_id: &str);

    /// Signal end of a message stream with usage stats
    fn emit_stream_end(
        &self,
        msg_id: &str,
        turns: usize,
        input_tokens: u64,
        output_tokens: u64,
        cache_creation_tokens: u64,
        cache_read_tokens: u64,
    );

    /// Display error
    fn emit_error(&self, msg: &str);

    /// Display informational message
    fn emit_info(&self, msg: &str);

    /// Report a sub-agent lifecycle status change.
    ///
    /// Default implementation is a no-op so existing sinks (terminal, null,
    /// host adapters) keep working; protocol/host sinks override it.
    fn emit_subagent_update(&self, _event: &SubagentUpdateEvent) {}

    /// Report a background task terminal state change.
    ///
    /// Default implementation is a no-op so existing sinks (terminal, null,
    /// host adapters) keep working; protocol/host sinks override it.
    fn emit_background_task_update(&self, _event: &BackgroundTaskUpdateEvent) {}

    /// Report one hook invocation (observability; metadata only).
    ///
    /// Default implementation is a no-op so existing sinks (terminal, null,
    /// host adapters) keep working; protocol/host sinks override it.
    fn emit_hook_event(&self, _event: &HookEventInfo) {}
}
