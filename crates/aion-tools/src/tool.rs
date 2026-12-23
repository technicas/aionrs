use async_trait::async_trait;
use serde_json::Value;

use aion_config::hooks::HooksConfig;
use aion_protocol::events::ToolCategory;
use aion_types::message::ContentBlock;
use aion_types::skill_types::ContextModifier;
use aion_types::tool::{JsonSchema, ToolResult};

/// Complete output from one tool execution.
///
/// Most tools only return a textual [`ToolResult`]. Tools that load provider
/// input, such as `ViewImage`, can additionally supply content blocks that the
/// engine appends as a separate user message after the tool result.
#[derive(Debug, Clone)]
pub struct ToolExecutionOutput {
    pub result: ToolResult,
    pub follow_up_blocks: Vec<ContentBlock>,
}

impl From<ToolResult> for ToolExecutionOutput {
    fn from(result: ToolResult) -> Self {
        Self {
            result,
            follow_up_blocks: Vec::new(),
        }
    }
}

/// Truncate a string to at most `max_bytes`, snapping to a char boundary.
pub fn truncate_utf8(s: &str, max_bytes: usize) -> &str {
    if s.len() <= max_bytes {
        return s;
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

/// Cooperative cancellation view passed to tools that can wait for a long time.
///
/// Implemented by the agent engine's cancel flag; tools such as `BashOutput`
/// race their wait loop against [`CancelWait::cancelled`] so a cancelled turn
/// does not stay blocked until the requested wait elapses.
#[async_trait]
pub trait CancelWait: Send + Sync {
    fn is_cancelled(&self) -> bool;
    async fn cancelled(&self);
}

/// A tool that the agent can invoke
#[async_trait]
pub trait Tool: Send + Sync {
    /// Tool name (must match API schema)
    fn name(&self) -> &str;

    /// Human-readable description for the LLM
    fn description(&self) -> &str;

    /// JSON Schema for input parameters
    fn input_schema(&self) -> JsonSchema;

    /// Whether this tool is safe to run concurrently
    fn is_concurrency_safe(&self, input: &Value) -> bool;

    /// Execute the tool
    async fn execute(&self, input: Value) -> ToolResult;

    /// Execute the tool and optionally provide content for the next model turn.
    ///
    /// The default preserves the existing text-only tool contract. Multimodal
    /// loaders override this method so their binary payload never travels in
    /// the textual tool-result channel.
    async fn execute_with_follow_up(&self, input: Value) -> ToolExecutionOutput {
        self.execute(input).await.into()
    }

    /// Execute the tool with the originating tool-call id.
    ///
    /// Only tools that need the call id (for example `Spawn` recording the
    /// parent call on background sub-agents) override this; the default
    /// delegates to [`Tool::execute_with_follow_up`].
    async fn execute_with_call_id(&self, input: Value, _call_id: &str) -> ToolExecutionOutput {
        self.execute_with_follow_up(input).await
    }

    /// Execute the tool with the call id and an optional cooperative
    /// cancellation view. Tools with long waits override this so they can stop
    /// waiting promptly when the turn is cancelled; the default delegates to
    /// [`Tool::execute_with_call_id`].
    async fn execute_with_call_id_and_cancel(
        &self,
        input: Value,
        call_id: &str,
        _cancel: Option<&dyn CancelWait>,
    ) -> ToolExecutionOutput {
        self.execute_with_call_id(input, call_id).await
    }

    /// Whether advertising and executing this tool requires image-input
    /// support from the currently selected model.
    fn requires_image_input(&self) -> bool {
        false
    }

    /// Whether executing this tool with the given input requires image-input
    /// support from the model.
    ///
    /// Defaults to the tool-level [`Tool::requires_image_input`]. Tools that
    /// mix text and image inputs (such as `Read`) override this so text calls
    /// stay available on non-vision models while image calls are rejected with
    /// an explicit capability error.
    fn requires_image_input_for(&self, _input: &Value) -> bool {
        self.requires_image_input()
    }

    /// Return an optional context modifier based on the tool input.
    /// Called after execute() to collect any engine-level overrides.
    /// Only SkillTool overrides this; all other tools return None.
    fn context_modifier_for(&self, _input: &Value) -> Option<ContextModifier> {
        None
    }

    /// Return any hooks declared in the skill's frontmatter for dynamic registration.
    /// Called after a successful execute() so the orchestration layer can merge
    /// the returned hooks into the active HookEngine.
    /// Only SkillTool overrides this; all other tools return None.
    fn skill_hooks_for(&self, _input: &Value) -> Option<HooksConfig> {
        None
    }

    /// Max result size in chars before truncation
    fn max_result_size(&self) -> usize {
        50_000
    }

    /// Tool category for protocol classification
    fn category(&self) -> ToolCategory;

    /// Whether this tool must always go through an explicit user approval.
    ///
    /// When true, auto-approve, the allow list, session-mode auto-approval
    /// (including YOLO) and per-category "always" grants are all bypassed.
    /// Used for tools that drive shared external resources (for example the
    /// CUA MCP server), where a blanket approval must never cover them.
    fn requires_explicit_approval(&self) -> bool {
        false
    }

    /// Whether this tool's schema should be deferred (sent as name-only stub).
    /// Override to `true` for tools with large schemas or infrequent use.
    fn is_deferred(&self) -> bool {
        false
    }

    /// Human-readable description of what the tool will do with the given input
    fn describe(&self, input: &Value) -> String {
        format!("{}: {}", self.name(), serde_json::to_string(input).unwrap_or_default())
    }
}

#[cfg(test)]
#[path = "tool_test.rs"]
mod tool_test;
