use std::path::{Path, PathBuf};
use std::sync::Arc;

use async_trait::async_trait;
use serde_json::{Value, json};

use aion_protocol::events::ToolCategory;
use aion_types::tool::{JsonSchema, ToolResult};

use super::{LspService, MAX_TOOL_DIAGNOSTICS, format_diagnostics_report, format_locations, to_lsp_position};
use crate::Tool;

/// Deferred Info tool exposing `[lsp.<language>]` servers as `diagnostics`,
/// `definition` and `references` actions. Registered only when at least one
/// enabled language server is configured.
pub struct LspTool {
    service: Arc<LspService>,
}

impl LspTool {
    pub fn new(service: Arc<LspService>) -> Self {
        Self { service }
    }
}

fn error(message: String) -> ToolResult {
    ToolResult {
        content: message,
        is_error: true,
    }
}

#[async_trait]
impl Tool for LspTool {
    fn name(&self) -> &str {
        "LSP"
    }

    fn description(&self) -> &str {
        "Query configured language servers for code intelligence. Requires [lsp.<language>] entries in the user-level aionrs config; files whose language has no configured server return an error. Actions: `diagnostics` (errors/warnings for a file, synced from disk), `definition` (where the symbol at a position is defined), `references` (all references to the symbol at a position). `line` and `character` are 1-based; `character` counts UTF-16 code units (LSP convention). Paths are relative to the workspace unless absolute."
    }

    fn input_schema(&self) -> JsonSchema {
        json!({
            "type": "object",
            "properties": {
                "action": {
                    "type": "string",
                    "enum": ["diagnostics", "definition", "references"],
                    "description": "Operation to perform"
                },
                "file": {
                    "type": "string",
                    "description": "Path to the source file (workspace-relative or absolute)"
                },
                "line": {
                    "type": "integer",
                    "minimum": 1,
                    "description": "1-based line number (required for definition and references)"
                },
                "character": {
                    "type": "integer",
                    "minimum": 1,
                    "description": "1-based UTF-16 character offset on the line (required for definition and references)"
                }
            },
            "required": ["action", "file"]
        })
    }

    fn is_concurrency_safe(&self, _input: &Value) -> bool {
        false
    }

    fn is_deferred(&self) -> bool {
        true
    }

    fn category(&self) -> ToolCategory {
        ToolCategory::Info
    }

    fn max_result_size(&self) -> usize {
        20_000
    }

    fn describe(&self, input: &Value) -> String {
        let action = input.get("action").and_then(Value::as_str).unwrap_or("?");
        let file = input.get("file").and_then(Value::as_str).unwrap_or("unknown");
        format!("LSP {action} {file}")
    }

    async fn execute(&self, input: Value) -> ToolResult {
        let Some(action) = input.get("action").and_then(Value::as_str) else {
            return error("Missing required parameter: action".to_string());
        };
        let Some(file) = input.get("file").and_then(Value::as_str) else {
            return error("Missing required parameter: file".to_string());
        };
        let path = resolve_file(&self.service, file);
        if !path.is_file() {
            return error(format!("LSP file not found: {}", path.display()));
        }

        match action {
            "diagnostics" => match self.service.diagnostics(&path).await {
                Ok(report) => ToolResult {
                    content: format_diagnostics_report(
                        &self.service.display_path(&path),
                        &report,
                        MAX_TOOL_DIAGNOSTICS,
                    ),
                    is_error: false,
                },
                Err(message) => error(format!("LSP diagnostics failed: {message}")),
            },
            "definition" | "references" => {
                let Some(line) = input.get("line").and_then(Value::as_u64) else {
                    return error(format!(
                        "Missing or invalid parameter 'line': 1-based line number is required for LSP {action}"
                    ));
                };
                let Some(character) = input.get("character").and_then(Value::as_u64) else {
                    return error(format!(
                        "Missing or invalid parameter 'character': 1-based UTF-16 character offset is required for LSP {action}"
                    ));
                };
                let Some((line0, character0)) = to_lsp_position(line, character) else {
                    return error("line and character must be >= 1 (1-based)".to_string());
                };
                let display = self.service.display_path(&path);
                let heading = if action == "definition" {
                    format!("Definition of {display}:{line}:{character}")
                } else {
                    format!("References of {display}:{line}:{character}")
                };
                let result = if action == "definition" {
                    self.service.definition(&path, line0, character0).await
                } else {
                    self.service.references(&path, line0, character0).await
                };
                match result {
                    Ok(locations) => ToolResult {
                        content: format_locations(&self.service, &heading, &locations),
                        is_error: false,
                    },
                    Err(message) => error(format!("LSP {action} failed: {message}")),
                }
            }
            other => error(format!(
                "Invalid LSP action '{other}': expected diagnostics, definition, or references"
            )),
        }
    }
}

fn resolve_file(service: &LspService, file: &str) -> PathBuf {
    let path = Path::new(file);
    if path.is_absolute() {
        path.to_path_buf()
    } else {
        service.workspace().join(path)
    }
}
