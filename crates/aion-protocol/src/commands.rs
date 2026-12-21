use std::collections::HashMap;

use aion_types::message::ImageInputCapability;
use serde::Deserialize;

use crate::ask::QuestionAnswer;
use crate::elicitation::ElicitationAction;

/// Commands sent from the client to the agent (Client -> Agent)
#[derive(Debug, Deserialize, PartialEq)]
#[serde(tag = "type")]
#[serde(rename_all = "snake_case")]
pub enum ProtocolCommand {
    Message {
        msg_id: String,
        content: String,
        #[serde(default)]
        files: Vec<String>,
    },
    Stop,
    ToolApprove {
        call_id: String,
        #[serde(default)]
        scope: ApprovalScope,
    },
    ToolDeny {
        call_id: String,
        #[serde(default)]
        reason: String,
    },
    AnswerQuestion {
        call_id: String,
        #[serde(default)]
        answers: Option<Vec<QuestionAnswer>>,
        #[serde(default)]
        decline: bool,
    },
    /// Host answer for an MCP `elicitation/create` request.
    AnswerElicitation {
        request_id: String,
        action: ElicitationAction,
        #[serde(default)]
        content: Option<serde_json::Value>,
    },
    DecidePlan {
        call_id: String,
        approved: bool,
        #[serde(default)]
        feedback: Option<String>,
    },
    InitHistory {
        text: String,
    },
    SetMode {
        mode: SessionMode,
    },
    SetConfig {
        #[serde(default)]
        model: Option<String>,
        #[serde(default)]
        image_input: Option<ImageInputCapability>,
        #[serde(default)]
        thinking: Option<String>,
        #[serde(default)]
        thinking_budget: Option<u32>,
        #[serde(default)]
        effort: Option<String>,
        #[serde(default)]
        compaction: Option<String>,
    },
    AddMcpServer {
        name: String,
        transport: String,
        #[serde(default)]
        command: Option<String>,
        #[serde(default)]
        args: Option<Vec<String>>,
        #[serde(default)]
        env: Option<HashMap<String, String>>,
        #[serde(default)]
        url: Option<String>,
        #[serde(default)]
        headers: Option<HashMap<String, String>>,
    },
    Ping,
}

#[derive(Debug, Deserialize, Default, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ApprovalScope {
    #[default]
    Once,
    Always,
}

#[derive(Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum SessionMode {
    Default,
    AutoEdit,
    Yolo,
}

#[cfg(test)]
#[path = "commands_test.rs"]
mod commands_test;
