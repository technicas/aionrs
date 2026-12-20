use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use aion_protocol::events::ToolCategory;
use aion_types::tool::{JsonSchema, ToolResult};

use crate::Tool;

/// Tool name shared with Claw/Claude-style hosts and AionCore.
pub const ASK_USER_QUESTION_TOOL_NAME: &str = "AskUserQuestion";

/// Maximum number of questions in one card.
pub const MAX_QUESTIONS: usize = 4;
/// Maximum characters per question text.
pub const MAX_QUESTION_CHARS: usize = 500;
/// Maximum characters for the optional short header.
pub const MAX_HEADER_CHARS: usize = 24;
/// Maximum choices per question (0 = free-text mode, otherwise 2..=6).
pub const MAX_OPTIONS: usize = 6;
/// Minimum choices when a question offers any options at all.
pub const MIN_OPTIONS: usize = 2;
/// Maximum characters per option label.
pub const MAX_LABEL_CHARS: usize = 80;
/// Maximum characters per option description.
pub const MAX_DESCRIPTION_CHARS: usize = 300;

/// One option offered for a question.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AskQuestionOption {
    pub label: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

/// One normalized question from an `AskUserQuestion` call.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AskQuestion {
    pub question: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub header: Option<String>,
    pub options: Vec<AskQuestionOption>,
    #[serde(rename = "multiSelect")]
    pub multi_select: bool,
}

/// Validate and normalize the `questions` input of `AskUserQuestion`.
///
/// Shared by the tool's own metadata/fallback execution and by the engine
/// interception so malformed input never reaches the host as an empty card.
pub fn validate_questions(input: &Value) -> Result<Vec<AskQuestion>, String> {
    let Some(object) = input.as_object() else {
        return Err("input must be an object".to_string());
    };
    let Some(raw_questions) = object.get("questions") else {
        return Err("Missing required parameter: questions".to_string());
    };
    let Some(items) = raw_questions.as_array() else {
        return Err("`questions` must be an array".to_string());
    };
    if items.is_empty() {
        return Err("`questions` must contain at least 1 question".to_string());
    }
    if items.len() > MAX_QUESTIONS {
        return Err(format!(
            "`questions` has {} entries; maximum is {MAX_QUESTIONS}",
            items.len()
        ));
    }

    let mut questions = Vec::with_capacity(items.len());
    for (index, item) in items.iter().enumerate() {
        questions.push(validate_question(item, index)?);
    }
    Ok(questions)
}

fn validate_question(item: &Value, index: usize) -> Result<AskQuestion, String> {
    let Some(entry) = item.as_object() else {
        return Err(format!("questions[{index}] must be an object"));
    };

    let Some(question_value) = entry.get("question") else {
        return Err(format!("questions[{index}].question is required"));
    };
    let Some(question_raw) = question_value.as_str() else {
        return Err(format!("questions[{index}].question must be a string"));
    };
    let question = question_raw.trim();
    if question.is_empty() {
        return Err(format!("questions[{index}].question must not be empty"));
    }
    if question.chars().count() > MAX_QUESTION_CHARS {
        return Err(format!(
            "questions[{index}].question exceeds {MAX_QUESTION_CHARS} characters"
        ));
    }

    let header = match entry.get("header") {
        None | Some(Value::Null) => None,
        Some(Value::String(raw)) => {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                None
            } else if trimmed.chars().count() > MAX_HEADER_CHARS {
                return Err(format!(
                    "questions[{index}].header exceeds {MAX_HEADER_CHARS} characters"
                ));
            } else {
                Some(trimmed.to_string())
            }
        }
        Some(_) => return Err(format!("questions[{index}].header must be a string")),
    };

    let multi_select = match entry.get("multiSelect") {
        None | Some(Value::Null) => false,
        Some(Value::Bool(value)) => *value,
        Some(_) => return Err(format!("questions[{index}].multiSelect must be a boolean")),
    };

    let options = match entry.get("options") {
        None | Some(Value::Null) => Vec::new(),
        Some(Value::Array(raw_options)) => {
            if raw_options.len() == 1 {
                return Err(format!(
                    "questions[{index}].options must be empty (free text) or contain {MIN_OPTIONS}-{MAX_OPTIONS} choices"
                ));
            }
            if raw_options.len() > MAX_OPTIONS {
                return Err(format!(
                    "questions[{index}].options has {} entries; maximum is {MAX_OPTIONS}",
                    raw_options.len()
                ));
            }
            let mut options = Vec::with_capacity(raw_options.len());
            let mut seen_labels: Vec<String> = Vec::with_capacity(raw_options.len());
            for (option_index, raw_option) in raw_options.iter().enumerate() {
                let option = validate_option(raw_option, index, option_index)?;
                let normalized = option.label.to_lowercase();
                if normalized == "other" {
                    return Err(format!(
                        "questions[{index}].options[{option_index}].label must not be \"Other\"; the host appends an Other choice"
                    ));
                }
                if seen_labels.iter().any(|label| label == &normalized) {
                    return Err(format!(
                        "questions[{index}].options has duplicate label '{}'",
                        option.label
                    ));
                }
                seen_labels.push(normalized);
                options.push(option);
            }
            options
        }
        Some(_) => return Err(format!("questions[{index}].options must be an array")),
    };

    Ok(AskQuestion {
        question: question.to_string(),
        header,
        options,
        multi_select,
    })
}

fn validate_option(raw: &Value, question_index: usize, option_index: usize) -> Result<AskQuestionOption, String> {
    let Some(entry) = raw.as_object() else {
        return Err(format!(
            "questions[{question_index}].options[{option_index}] must be an object"
        ));
    };
    let Some(label_value) = entry.get("label") else {
        return Err(format!(
            "questions[{question_index}].options[{option_index}].label is required"
        ));
    };
    let Some(label_raw) = label_value.as_str() else {
        return Err(format!(
            "questions[{question_index}].options[{option_index}].label must be a string"
        ));
    };
    let label = label_raw.trim();
    if label.is_empty() {
        return Err(format!(
            "questions[{question_index}].options[{option_index}].label must not be empty"
        ));
    }
    if label.chars().count() > MAX_LABEL_CHARS {
        return Err(format!(
            "questions[{question_index}].options[{option_index}].label exceeds {MAX_LABEL_CHARS} characters"
        ));
    }

    let description = match entry.get("description") {
        None | Some(Value::Null) => None,
        Some(Value::String(raw)) => {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                None
            } else if trimmed.chars().count() > MAX_DESCRIPTION_CHARS {
                return Err(format!(
                    "questions[{question_index}].options[{option_index}].description exceeds {MAX_DESCRIPTION_CHARS} characters"
                ));
            } else {
                Some(trimmed.to_string())
            }
        }
        Some(_) => {
            return Err(format!(
                "questions[{question_index}].options[{option_index}].description must be a string"
            ));
        }
    };

    Ok(AskQuestionOption {
        label: label.to_string(),
        description,
    })
}

/// Built-in structured question tool.
///
/// Execution itself is intercepted by the agent engine / orchestration layer
/// (which owns the host `QuestionManager`). This struct only carries the
/// model-facing metadata and the shared input validation.
pub struct AskUserQuestionTool;

impl AskUserQuestionTool {
    pub fn new() -> Self {
        Self
    }
}

impl Default for AskUserQuestionTool {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait]
impl Tool for AskUserQuestionTool {
    fn name(&self) -> &str {
        ASK_USER_QUESTION_TOOL_NAME
    }

    fn description(&self) -> &str {
        "Ask the user one or more structured questions when a decision genuinely needs their input. \
         Use it only when fixed choices make the question easier to answer; for open-ended \
         clarification ask in plain text instead.\n\n\
         - Send 1-4 questions in one card; the user answers all of them before submitting.\n\
         - Each question has `question` (text), an optional short `header`, `multiSelect` \
         (boolean, default false), and `options`.\n\
         - `options` is either empty (free-text answer) or 2-6 choices `{label, description?}`. \
         Labels must be unique and at most 80 characters; do not add an `Other` choice - the host \
         appends one.\n\
         - The result is JSON `{\"answers\":[{\"question\",\"labels\":[...]}]}`. If the user \
         declines, the result is JSON `{\"declined\":true,\"reason\":\"user_declined\"}`; continue \
         with your best judgment or ask in plain text.\n\
         - Requires an interactive host; the call blocks until the user answers, declines, or \
         cancels."
    }

    fn input_schema(&self) -> JsonSchema {
        json!({
            "type": "object",
            "properties": {
                "questions": {
                    "type": "array",
                    "description": "Questions to present on one card (1-4).",
                    "minItems": 1,
                    "maxItems": MAX_QUESTIONS,
                    "items": {
                        "type": "object",
                        "properties": {
                            "question": {
                                "type": "string",
                                "description": "Question text shown to the user.",
                                "minLength": 1,
                                "maxLength": MAX_QUESTION_CHARS
                            },
                            "header": {
                                "type": "string",
                                "description": "Optional short header (max 24 characters).",
                                "maxLength": MAX_HEADER_CHARS
                            },
                            "multiSelect": {
                                "type": "boolean",
                                "description": "Allow selecting more than one option (default false)."
                            },
                            "options": {
                                "type": "array",
                                "description": "Empty for a free-text answer, otherwise 2-6 choices. Do not include an Other choice.",
                                "maxItems": MAX_OPTIONS,
                                "items": {
                                    "type": "object",
                                    "properties": {
                                        "label": {
                                            "type": "string",
                                            "description": "Short option label.",
                                            "minLength": 1,
                                            "maxLength": MAX_LABEL_CHARS
                                        },
                                        "description": {
                                            "type": "string",
                                            "description": "Optional explanation of the option.",
                                            "maxLength": MAX_DESCRIPTION_CHARS
                                        }
                                    },
                                    "required": ["label"]
                                }
                            }
                        },
                        "required": ["question"]
                    }
                }
            },
            "required": ["questions"]
        })
    }

    fn is_concurrency_safe(&self, _input: &Value) -> bool {
        false
    }

    fn describe(&self, input: &Value) -> String {
        let count = input
            .get("questions")
            .and_then(Value::as_array)
            .map(|items| items.len())
            .unwrap_or(0);
        format!("AskUserQuestion: {count} question(s)")
    }

    async fn execute(&self, input: Value) -> ToolResult {
        match validate_questions(&input) {
            Ok(_) => ToolResult {
                content: "AskUserQuestion must be handled by the host engine; no interactive host is attached."
                    .to_string(),
                is_error: true,
            },
            Err(message) => ToolResult {
                content: format!("Invalid AskUserQuestion input: {message}"),
                is_error: true,
            },
        }
    }

    fn category(&self) -> ToolCategory {
        ToolCategory::Info
    }
}

#[cfg(test)]
#[path = "ask_user_question_test.rs"]
mod ask_user_question_test;
