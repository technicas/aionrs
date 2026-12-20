use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use async_trait::async_trait;
use serde_json::{Value, json};

use aion_protocol::events::ToolCategory;
use aion_tools::Tool;
use aion_types::skill_types::{ContextModifier, PlanModeTransition};
use aion_types::tool::{JsonSchema, ToolResult};

pub const ENTER_PLAN_MODE_TOOL_NAME: &str = "EnterPlanMode";
pub const EXIT_PLAN_MODE_TOOL_NAME: &str = "ExitPlanMode";

// ---------------------------------------------------------------------------
// EnterPlanModeTool
// ---------------------------------------------------------------------------

/// Transitions the agent into Plan Mode.
///
/// While in plan mode the engine restricts the available tool set to
/// read-only (`Info`-category) tools so the LLM can focus on understanding
/// the codebase and composing an implementation plan.
pub struct EnterPlanModeTool {
    /// Shared flag indicating whether plan mode is currently active.
    /// Read by `execute()` to prevent double-entry.
    plan_active: Arc<AtomicBool>,
}

impl EnterPlanModeTool {
    pub fn new(plan_active: Arc<AtomicBool>) -> Self {
        Self { plan_active }
    }
}

#[async_trait]
impl Tool for EnterPlanModeTool {
    fn name(&self) -> &str {
        ENTER_PLAN_MODE_TOOL_NAME
    }

    fn description(&self) -> &str {
        "Enter plan mode to focus on reading code and creating an implementation plan. \
         While in plan mode, only read-only tools are available. \
         Use ExitPlanMode when your plan is ready."
    }

    fn input_schema(&self) -> JsonSchema {
        json!({
            "type": "object",
            "properties": {},
            "required": []
        })
    }

    fn is_concurrency_safe(&self, _input: &Value) -> bool {
        true
    }

    fn is_deferred(&self) -> bool {
        true
    }

    async fn execute(&self, _input: Value) -> ToolResult {
        if self.plan_active.load(Ordering::Acquire) {
            return ToolResult {
                content: "Already in plan mode. Use ExitPlanMode to exit first.".to_string(),
                is_error: true,
            };
        }

        ToolResult {
            content: "Entered plan mode. You can now only use read-only tools to explore \
                      the codebase and create your implementation plan. When your plan is \
                      ready, use ExitPlanMode to exit plan mode and begin implementation."
                .to_string(),
            is_error: false,
        }
    }

    fn context_modifier_for(&self, _input: &Value) -> Option<ContextModifier> {
        Some(ContextModifier {
            plan_mode_transition: Some(PlanModeTransition::Enter),
            ..Default::default()
        })
    }

    fn category(&self) -> ToolCategory {
        ToolCategory::Info
    }

    fn describe(&self, _input: &Value) -> String {
        "Enter plan mode".to_string()
    }
}

// ---------------------------------------------------------------------------
// ExitPlanModeTool
// ---------------------------------------------------------------------------

/// Transitions the agent out of Plan Mode.
///
/// On exit the engine restores the full tool set and the allow-list
/// that was in effect before plan mode was entered.
pub struct ExitPlanModeTool {
    /// Shared flag indicating whether plan mode is currently active.
    /// Read by `execute()` to reject exit when not in plan mode.
    plan_active: Arc<AtomicBool>,
}

impl ExitPlanModeTool {
    pub fn new(plan_active: Arc<AtomicBool>) -> Self {
        Self { plan_active }
    }
}

#[async_trait]
impl Tool for ExitPlanModeTool {
    fn name(&self) -> &str {
        EXIT_PLAN_MODE_TOOL_NAME
    }

    fn description(&self) -> &str {
        "Submit your implementation plan for user approval and exit plan mode. \
         Provide the complete plan as Markdown in `plan` (preferred) or point `plan_path` at a file inside the \
         plan directory. The call waits for the user's decision: on approval you exit plan mode and regain \
         full tool access; on rejection you receive feedback and stay in plan mode to revise the plan, then \
         call ExitPlanMode again."
    }

    fn input_schema(&self) -> JsonSchema {
        json!({
            "type": "object",
            "properties": {
                "plan": {
                    "type": "string",
                    "description": "The complete implementation plan in Markdown. Preferred."
                },
                "plan_path": {
                    "type": "string",
                    "description": "Optional path to a plan file inside the configured plan directory (e.g. .aionrs/plans/plan.md). Ignored when plan is provided."
                }
            },
            "required": []
        })
    }

    fn is_concurrency_safe(&self, _input: &Value) -> bool {
        true
    }

    fn is_deferred(&self) -> bool {
        true
    }

    async fn execute(&self, _input: Value) -> ToolResult {
        if !self.plan_active.load(Ordering::Acquire) {
            return ToolResult {
                content: "Not in plan mode. Use EnterPlanMode to enter plan mode first.".to_string(),
                is_error: true,
            };
        }

        ToolResult {
            content: "Exited plan mode. Full tool access has been restored. \
                      You can now proceed with implementing the plan."
                .to_string(),
            is_error: false,
        }
    }

    fn context_modifier_for(&self, _input: &Value) -> Option<ContextModifier> {
        Some(ContextModifier {
            plan_mode_transition: Some(PlanModeTransition::Exit { plan_content: None }),
            ..Default::default()
        })
    }

    fn category(&self) -> ToolCategory {
        ToolCategory::Info
    }

    fn describe(&self, _input: &Value) -> String {
        "Exit plan mode".to_string()
    }
}

#[cfg(test)]
#[path = "tools_test.rs"]
mod tools_test;
