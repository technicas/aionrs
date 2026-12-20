use std::path::PathBuf;

use async_trait::async_trait;
use serde_json::{Value, json};
use tokio::process::Command;

use aion_protocol::events::ToolCategory;
use aion_types::tool::{JsonSchema, ToolResult};

use crate::Tool;

/// Default maximum output lines/results when `head_limit` is omitted.
pub const GREP_DEFAULT_HEAD_LIMIT: usize = 250;
/// Maximum accepted positive `head_limit` value.
pub const GREP_MAX_HEAD_LIMIT: usize = 1000;
/// Maximum accepted `context` value (lines before/after each match).
pub const GREP_MAX_CONTEXT_LINES: usize = 20;
/// Hard character cap for Grep output.
pub const GREP_MAX_OUTPUT_CHARS: usize = 20_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum GrepOutputMode {
    Content,
    FilesWithMatches,
    Count,
}

impl GrepOutputMode {
    fn parse(value: &str) -> Option<Self> {
        match value {
            "content" => Some(Self::Content),
            "files_with_matches" => Some(Self::FilesWithMatches),
            "count" => Some(Self::Count),
            _ => None,
        }
    }
}

#[derive(Debug, Clone)]
struct GrepOptions {
    glob_pattern: Option<String>,
    case_insensitive: bool,
    output_mode: GrepOutputMode,
    context: usize,
    context_clamped: bool,
    multiline: bool,
    /// `None` = unlimited (`head_limit: 0`).
    head_limit: Option<usize>,
    head_limit_clamped: bool,
    type_filter: Option<String>,
}

impl GrepOptions {
    fn notes(&self) -> Vec<String> {
        let mut notes = Vec::new();
        if self.context_clamped {
            notes.push(format!(
                "[note: context clamped to {GREP_MAX_CONTEXT_LINES} (allowed 0..={GREP_MAX_CONTEXT_LINES})]"
            ));
        }
        if self.head_limit_clamped {
            notes.push(format!(
                "[note: head_limit clamped to {GREP_MAX_HEAD_LIMIT} (allowed 1..={GREP_MAX_HEAD_LIMIT}, 0 = unlimited)]"
            ));
        }
        notes
    }

    fn fallback_notes(&self) -> Vec<String> {
        let mut notes = self.notes();
        if self.glob_pattern.is_some() {
            notes.push("[note: glob filter is ignored without ripgrep]".to_owned());
        }
        if self.context > 0 {
            notes.push("[note: context is ignored without ripgrep]".to_owned());
        }
        notes
    }
}

fn parse_options(input: &Value) -> Result<GrepOptions, String> {
    let glob_pattern = input.get("glob").and_then(Value::as_str).map(str::to_owned);
    let case_insensitive = input.get("case_insensitive").and_then(Value::as_bool).unwrap_or(false);

    let output_mode = match input.get("output_mode") {
        None | Some(Value::Null) => GrepOutputMode::Content,
        Some(Value::String(value)) => GrepOutputMode::parse(value).ok_or_else(|| {
            format!("Invalid output_mode '{value}'; expected one of: content, files_with_matches, count")
        })?,
        Some(_) => return Err("`output_mode` must be a string".to_owned()),
    };

    let (context, context_clamped) = match input.get("context") {
        None | Some(Value::Null) => (0, false),
        Some(value) => {
            let Some(raw) = value.as_i64() else {
                return Err("`context` must be an integer".to_owned());
            };
            let clamped = raw.clamp(0, GREP_MAX_CONTEXT_LINES as i64);
            (clamped as usize, clamped != raw)
        }
    };

    let multiline = match input.get("multiline") {
        None | Some(Value::Null) => false,
        Some(Value::Bool(value)) => *value,
        Some(_) => return Err("`multiline` must be a boolean".to_owned()),
    };

    let (head_limit, head_limit_clamped) = match input.get("head_limit") {
        None | Some(Value::Null) => (Some(GREP_DEFAULT_HEAD_LIMIT), false),
        Some(value) => {
            let Some(raw) = value.as_i64() else {
                return Err("`head_limit` must be an integer (0 = unlimited)".to_owned());
            };
            if raw < 0 {
                return Err("`head_limit` must be 0 (unlimited) or a positive integer".to_owned());
            }
            if raw == 0 {
                (None, false)
            } else {
                let clamped = raw.min(GREP_MAX_HEAD_LIMIT as i64);
                (Some(clamped as usize), clamped != raw)
            }
        }
    };

    let type_filter = match input.get("type") {
        None | Some(Value::Null) => None,
        Some(Value::String(value)) => {
            let trimmed = value.trim();
            if trimmed.is_empty() {
                None
            } else {
                let valid = trimmed.len() <= 64
                    && trimmed
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'+' | b'.' | b'-'));
                if !valid {
                    return Err(format!(
                        "Invalid type '{trimmed}': use a ripgrep file type name (letters, digits, _, +, ., -)"
                    ));
                }
                Some(trimmed.to_owned())
            }
        }
        Some(_) => return Err("`type` must be a string".to_owned()),
    };

    Ok(GrepOptions {
        glob_pattern,
        case_insensitive,
        output_mode,
        context,
        context_clamped,
        multiline,
        head_limit,
        head_limit_clamped,
        type_filter,
    })
}

pub struct GrepTool {
    cwd: PathBuf,
}

impl GrepTool {
    pub fn new(cwd: PathBuf) -> Self {
        Self { cwd }
    }
}

#[async_trait]
impl Tool for GrepTool {
    fn name(&self) -> &str {
        "Grep"
    }

    fn description(&self) -> &str {
        "Searches file contents using regex patterns (powered by ripgrep).\n\n\
         IMPORTANT: ALWAYS use this Grep tool for content search. \
         NEVER run grep or rg as a ExecCommand command.\n\n\
         - Supports full regex syntax (e.g., \"log.*Error\", \"fn\\\\s+\\\\w+\").\n\
         - Use the glob parameter to filter by file pattern (e.g., \"*.rs\") and type for ripgrep file types (e.g., \"rust\").\n\
         - Output is truncated to 250 lines by default; set head_limit (1-1000) or 0 for unlimited (still capped at 20,000 characters).\n\
         - output_mode: \"content\" (default, path:line:text), \"files_with_matches\" (file paths), or \"count\" (path:count per file).\n\
         - context adds 0-20 lines of context around matches; multiline enables multi-line matching (with rg -U, use (?s) for . to cross lines).\n\
         - Set case_insensitive to true for case-insensitive search."
    }

    fn input_schema(&self) -> JsonSchema {
        json!({
            "type": "object",
            "properties": {
                "pattern": {
                    "type": "string",
                    "description": "The regex pattern to search for"
                },
                "path": {
                    "type": "string",
                    "description": "Directory to search in (default: cwd)"
                },
                "glob": {
                    "type": "string",
                    "description": "File filter pattern, e.g. \"*.rs\""
                },
                "case_insensitive": {
                    "type": "boolean",
                    "description": "Case insensitive search"
                },
                "output_mode": {
                    "type": "string",
                    "enum": ["content", "files_with_matches", "count"],
                    "description": "Output format: content (path:line:text, default), files_with_matches (file paths), count (path:count per file)"
                },
                "context": {
                    "type": "integer",
                    "description": "Lines of context before and after each match (0-20, default 0; content mode only)"
                },
                "multiline": {
                    "type": "boolean",
                    "description": "Enable multi-line matching (rg -U); use (?s) for . to match newlines"
                },
                "head_limit": {
                    "type": "integer",
                    "description": "Maximum result lines to return (default 250, max 1000; 0 = unlimited subject to the 20,000-character cap)"
                },
                "type": {
                    "type": "string",
                    "description": "ripgrep file type filter, e.g. \"rust\" (requires ripgrep)"
                }
            },
            "required": ["pattern"]
        })
    }

    fn is_concurrency_safe(&self, _input: &Value) -> bool {
        true
    }

    async fn execute(&self, input: Value) -> ToolResult {
        let Some(pattern) = input["pattern"].as_str() else {
            return ToolResult {
                content: "Missing required parameter: pattern".to_string(),
                is_error: true,
            };
        };

        let options = match parse_options(&input) {
            Ok(options) => options,
            Err(message) => {
                return ToolResult {
                    content: format!("Grep error: {message}"),
                    is_error: true,
                };
            }
        };

        let raw_path = input["path"].as_str().unwrap_or(".");
        let path = if std::path::Path::new(raw_path).is_relative() {
            self.cwd.join(raw_path).to_string_lossy().into_owned()
        } else {
            raw_path.to_owned()
        };

        tracing::debug!(
            cwd = %self.cwd.display(),
            resolved_path = %path,
            pattern = %pattern,
            output_mode = ?options.output_mode,
            "GrepTool searching"
        );

        // Try ripgrep first, fall back to grep/findstr.
        let result = try_ripgrep(pattern, &path, &options).await;

        match result {
            Ok(output) => output,
            Err(_) => {
                if let Some(message) = fallback_support_error(&options) {
                    return ToolResult {
                        content: message,
                        is_error: true,
                    };
                }
                try_grep(pattern, &path, &options).await
            }
        }
    }

    fn max_result_size(&self) -> usize {
        GREP_MAX_OUTPUT_CHARS
    }

    fn category(&self) -> ToolCategory {
        ToolCategory::Info
    }

    fn describe(&self, input: &Value) -> String {
        let pattern = input.get("pattern").and_then(|v| v.as_str()).unwrap_or("");
        let raw_path = input.get("path").and_then(|v| v.as_str()).unwrap_or(".");
        format!("Grep '{}' in {}", pattern, raw_path)
    }
}

/// Build the bounded output: take up to `head_limit` lines, enforce the
/// character cap, then append truncation/clamp notes.
fn format_output(stdout: &str, head_limit: Option<usize>, notes: &[String]) -> String {
    let lines: Vec<&str> = stdout.lines().collect();
    let total = lines.len();
    let cap = head_limit.unwrap_or(total);
    let mut out = String::new();
    let mut shown = 0usize;
    let mut char_truncated = false;
    let mut chars_used = 0usize;

    for line in lines.iter().take(cap) {
        let line_chars = line.chars().count();
        let needed = line_chars + usize::from(shown > 0);
        if chars_used + needed > GREP_MAX_OUTPUT_CHARS {
            char_truncated = true;
            break;
        }
        if shown > 0 {
            out.push('\n');
        }
        out.push_str(line);
        chars_used += needed;
        shown += 1;
    }

    let mut all_notes = notes.to_vec();
    if char_truncated {
        all_notes.push(format!(
            "[truncated: output exceeded {GREP_MAX_OUTPUT_CHARS} characters; showing {shown} of {total} lines; narrow the pattern or reduce context]"
        ));
    } else if total > shown {
        all_notes.push(format!(
            "[truncated: showing {shown} of {total} lines; raise head_limit or narrow the pattern]"
        ));
    }
    if !all_notes.is_empty() {
        if !out.is_empty() {
            out.push('\n');
        }
        out.push_str(&all_notes.join("\n"));
    }
    out
}

async fn try_ripgrep(pattern: &str, path: &str, options: &GrepOptions) -> Result<ToolResult, std::io::Error> {
    let mut cmd = Command::new("rg");
    cmd.arg(pattern).arg(path);

    match options.output_mode {
        GrepOutputMode::Content => {
            cmd.arg("-n");
            if options.context > 0 {
                cmd.arg("-C").arg(options.context.to_string());
            }
        }
        GrepOutputMode::FilesWithMatches => {
            cmd.arg("-l");
        }
        GrepOutputMode::Count => {
            cmd.arg("-c");
        }
    }
    if options.multiline {
        cmd.arg("-U");
    }
    if let Some(type_filter) = &options.type_filter {
        cmd.arg("--type").arg(type_filter);
    }
    if let Some(g) = &options.glob_pattern {
        cmd.arg("--glob").arg(g);
    }
    if options.case_insensitive {
        cmd.arg("-i");
    }

    let output = cmd.output().await?;
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);

    if output.status.code() == Some(1) && stdout.is_empty() {
        return Ok(ToolResult {
            content: "No matches found".to_string(),
            is_error: false,
        });
    }

    if !output.status.success() && output.status.code() != Some(1) {
        return Ok(ToolResult {
            content: format!("rg error: {}", stderr),
            is_error: true,
        });
    }

    Ok(ToolResult {
        content: format_output(&stdout, options.head_limit, &options.notes()),
        is_error: false,
    })
}

/// Parameters the grep/findstr fallback cannot honour.
fn fallback_support_error(options: &GrepOptions) -> Option<String> {
    if options.multiline {
        return Some(
            "Grep with `multiline: true` requires ripgrep (rg), which is not available in this environment.".to_owned(),
        );
    }
    if let Some(type_filter) = &options.type_filter {
        return Some(format!(
            "Grep with `type: \"{type_filter}\"` requires ripgrep (rg), which is not available in this environment."
        ));
    }
    None
}

async fn try_grep(pattern: &str, path: &str, options: &GrepOptions) -> ToolResult {
    let mut cmd = if cfg!(windows) {
        let mut c = Command::new("findstr");
        c.arg("/S")
            .arg("/N")
            .arg("/R")
            .arg(pattern)
            .arg(format!("{}\\*", path.trim_end_matches(['\\', '/'])));
        if options.case_insensitive {
            c.arg("/I");
        }
        c
    } else {
        let mut c = Command::new("grep");
        c.arg("-rn").arg(pattern).arg(path);
        if options.case_insensitive {
            c.arg("-i");
        }
        c
    };

    match cmd.output().await {
        Ok(output) => {
            let stdout = String::from_utf8_lossy(&output.stdout);
            if stdout.is_empty() {
                return ToolResult {
                    content: "No matches found".to_string(),
                    is_error: false,
                };
            }
            let rendered = match options.output_mode {
                GrepOutputMode::Content => stdout.into_owned(),
                GrepOutputMode::FilesWithMatches => {
                    let mut files: Vec<&str> = Vec::new();
                    for line in stdout.lines() {
                        let file = line_file_prefix(line).unwrap_or(line);
                        if !files.contains(&file) {
                            files.push(file);
                        }
                    }
                    files.join("\n")
                }
                GrepOutputMode::Count => {
                    let mut counts: Vec<(&str, usize)> = Vec::new();
                    for line in stdout.lines() {
                        let file = line_file_prefix(line).unwrap_or(line);
                        match counts.iter_mut().find(|(existing, _)| *existing == file) {
                            Some((_, count)) => *count += 1,
                            None => counts.push((file, 1)),
                        }
                    }
                    counts
                        .into_iter()
                        .map(|(file, count)| format!("{file}:{count}"))
                        .collect::<Vec<_>>()
                        .join("\n")
                }
            };
            ToolResult {
                content: format_output(&rendered, options.head_limit, &options.fallback_notes()),
                is_error: false,
            }
        }
        Err(e) => ToolResult {
            content: format!("grep failed: {}", e),
            is_error: true,
        },
    }
}

/// Extract the file path prefix from a `path:line:text` result line.
///
/// Handles Windows drive letters (`C:\...`) by looking for a `:<digits>:`
/// sequence rather than the first colon.
fn line_file_prefix(line: &str) -> Option<&str> {
    let bytes = line.as_bytes();
    for (i, byte) in bytes.iter().enumerate() {
        if *byte != b':' {
            continue;
        }
        let mut j = i + 1;
        while j < bytes.len() && bytes[j].is_ascii_digit() {
            j += 1;
        }
        if j > i + 1 && j < bytes.len() && bytes[j] == b':' {
            return Some(&line[..i]);
        }
    }
    None
}

#[cfg(test)]
#[path = "grep_test.rs"]
mod grep_test;
