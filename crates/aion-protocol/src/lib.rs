mod approval;
mod ask;
pub mod commands;
pub mod elicitation;
pub mod events;
mod plan_approval;
pub mod reader;
pub mod writer;

pub use approval::{DuplicateApproval, ToolApprovalManager, ToolApprovalResult};
pub use ask::{AskOutcome, QuestionAnswer, QuestionManager};
pub use elicitation::{ElicitationAction, ElicitationManager, ElicitationOutcome, ElicitationRequest};
pub use plan_approval::{MAX_PLAN_FEEDBACK_CHARS, PlanApprovalManager, PlanDecision};

/// Version of the JSON stream wire protocol documented in
/// `docs/json-stream-protocol.md`.
///
/// Minor bumps add optional events or fields; clients that ignore unknown
/// event types and optional fields remain compatible.
pub const JSON_STREAM_PROTOCOL_VERSION: &str = "0.3.0";
