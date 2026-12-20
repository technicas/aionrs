use std::path::{Path, PathBuf};

use async_trait::async_trait;
use serde_json::{Value, json};

use aion_protocol::events::ToolCategory;
use aion_types::tool::{JsonSchema, ToolResult};

use crate::Tool;

/// Default maximum number of files returned.
pub const GLOB_DEFAULT_LIMIT: usize = 100;
/// Maximum accepted `limit` value.
pub const GLOB_MAX_LIMIT: usize = 1000;
/// Maximum number of matching files collected before sorting.
const SCAN_CAP: usize = 20_000;

pub struct GlobTool {
    cwd: PathBuf,
}

impl GlobTool {
    pub fn new(cwd: PathBuf) -> Self {
        Self { cwd }
    }
}

struct GlobScan {
    files: Vec<(std::time::SystemTime, String)>,
    truncated_scan: bool,
}

fn is_ignored(display_path: &str, patterns: &[glob::Pattern], options: glob::MatchOptions) -> bool {
    if patterns.is_empty() {
        return false;
    }
    let normalized = display_path.replace('\\', "/");
    let file_name = Path::new(&normalized)
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or(&normalized);
    patterns.iter().any(|pattern| {
        let raw = pattern.as_str();
        pattern.matches_with(&normalized, options)
            || (!raw.contains('/') && !raw.contains('\\') && pattern.matches_with(file_name, options))
    })
}

fn scan_glob(
    root_path: &Path,
    pattern: &str,
    hidden: bool,
    ignore_patterns: &[glob::Pattern],
    scan_cap: usize,
) -> Result<GlobScan, String> {
    let full_pattern = if pattern.starts_with('/') || Path::new(pattern).is_absolute() {
        pattern.to_string()
    } else {
        format!("{}/{}", root_path.display(), pattern)
    };

    let match_options = glob::MatchOptions {
        require_literal_leading_dot: !hidden,
        ..Default::default()
    };
    let entries = glob::glob_with(&full_pattern, match_options).map_err(|e| format!("Invalid glob pattern: {e}"))?;

    let ignore_options = glob::MatchOptions {
        case_sensitive: true,
        require_literal_separator: true,
        require_literal_leading_dot: !hidden,
    };

    let mut files: Vec<(std::time::SystemTime, String)> = Vec::new();
    let mut truncated_scan = false;

    for entry in entries {
        let Ok(path) = entry else {
            continue;
        };
        if !path.is_file() {
            continue;
        }
        let display_path = path.strip_prefix(root_path).unwrap_or(&path).display().to_string();
        if is_ignored(&display_path, ignore_patterns, ignore_options) {
            continue;
        }
        if files.len() >= scan_cap {
            truncated_scan = true;
            break;
        }
        let mtime = path
            .metadata()
            .and_then(|m| m.modified())
            .unwrap_or(std::time::SystemTime::UNIX_EPOCH);
        files.push((mtime, display_path));
    }

    Ok(GlobScan { files, truncated_scan })
}

#[async_trait]
impl Tool for GlobTool {
    fn name(&self) -> &str {
        "Glob"
    }

    fn description(&self) -> &str {
        "Fast file pattern matching tool that works with any codebase size.\n\n\
         - Supports glob patterns like \"**/*.rs\" or \"src/**/*.ts\".\n\
         - Returns matching file paths sorted by modification time (newest first), globally within the scanned set before truncating.\n\
         - Returns at most 100 results by default; set limit (1-1000) to change.\n\
         - Hidden files (dot-prefixed path segments) are excluded unless hidden is true.\n\
         - Use ignore with glob patterns relative to the root (e.g. \"target/**\", \"node_modules/**\") to exclude paths.\n\
         - Only returns files, not directories. The path parameter defaults to the current working directory.\n\
         - Use this tool when you need to find files by name or extension patterns."
    }

    fn input_schema(&self) -> JsonSchema {
        json!({
            "type": "object",
            "properties": {
                "pattern": {
                    "type": "string",
                    "description": "Glob pattern, e.g. \"**/*.rs\""
                },
                "path": {
                    "type": "string",
                    "description": "Root directory (default: cwd)"
                },
                "hidden": {
                    "type": "boolean",
                    "description": "Include files/directories whose path contains a dot-prefixed segment (default false)"
                },
                "ignore": {
                    "type": "array",
                    "items": { "type": "string" },
                    "description": "Glob patterns to exclude, relative to the root (e.g. [\"target/**\", \"node_modules/**\"]); exclude-only, no ! negation"
                },
                "limit": {
                    "type": "integer",
                    "description": "Maximum number of files to return (default 100, range 1-1000)"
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

        let hidden = match input.get("hidden") {
            None | Some(Value::Null) => false,
            Some(Value::Bool(value)) => *value,
            Some(_) => {
                return ToolResult {
                    content: "`hidden` must be a boolean".to_string(),
                    is_error: true,
                };
            }
        };

        let ignore_patterns: Vec<glob::Pattern> = match input.get("ignore") {
            None | Some(Value::Null) => Vec::new(),
            Some(Value::Array(items)) => {
                let mut patterns = Vec::with_capacity(items.len());
                for item in items {
                    let Some(raw) = item.as_str() else {
                        return ToolResult {
                            content: "`ignore` must be an array of glob pattern strings".to_string(),
                            is_error: true,
                        };
                    };
                    match glob::Pattern::new(raw) {
                        Ok(compiled) => patterns.push(compiled),
                        Err(e) => {
                            return ToolResult {
                                content: format!("Invalid ignore pattern '{raw}': {e}"),
                                is_error: true,
                            };
                        }
                    }
                }
                patterns
            }
            Some(_) => {
                return ToolResult {
                    content: "`ignore` must be an array of glob pattern strings".to_string(),
                    is_error: true,
                };
            }
        };

        let limit = match input.get("limit") {
            None | Some(Value::Null) => GLOB_DEFAULT_LIMIT,
            Some(value) => {
                let Some(raw) = value.as_i64() else {
                    return ToolResult {
                        content: format!("`limit` must be an integer between 1 and {GLOB_MAX_LIMIT}"),
                        is_error: true,
                    };
                };
                if !(1..=GLOB_MAX_LIMIT as i64).contains(&raw) {
                    return ToolResult {
                        content: format!("`limit` must be an integer between 1 and {GLOB_MAX_LIMIT}"),
                        is_error: true,
                    };
                }
                raw as usize
            }
        };

        let root = input["path"].as_str().unwrap_or(".");
        let root_path = if Path::new(root).is_relative() {
            self.cwd.join(root)
        } else {
            PathBuf::from(root)
        };

        tracing::debug!(
            cwd = %self.cwd.display(),
            resolved_root = %root_path.display(),
            pattern = %pattern,
            hidden,
            limit,
            "GlobTool scanning"
        );

        let mut scan = match scan_glob(&root_path, pattern, hidden, &ignore_patterns, SCAN_CAP) {
            Ok(scan) => scan,
            Err(message) => {
                return ToolResult {
                    content: message,
                    is_error: true,
                };
            }
        };

        if scan.files.is_empty() {
            return ToolResult {
                content: "No files matched the pattern".to_string(),
                is_error: false,
            };
        }

        // Sort globally by modification time (newest first), then truncate.
        scan.files.sort_by_key(|f| std::cmp::Reverse(f.0));
        let collected = scan.files.len();
        let shown = collected.min(limit);
        scan.files.truncate(limit);

        let mut lines: Vec<String> = scan.files.into_iter().map(|(_, path)| path).collect();
        if collected > shown {
            lines.push(format!(
                "[truncated: showing {shown} of {collected} files; raise limit or narrow the pattern]"
            ));
        }
        if scan.truncated_scan {
            lines.push(format!(
                "[truncated: scan stopped after {SCAN_CAP} matching files; results may be incomplete; narrow the pattern]"
            ));
        }

        ToolResult {
            content: lines.join("\n"),
            is_error: false,
        }
    }

    fn category(&self) -> ToolCategory {
        ToolCategory::Info
    }

    fn describe(&self, input: &Value) -> String {
        let pattern = input.get("pattern").and_then(|v| v.as_str()).unwrap_or("*");
        format!("Search for {}", pattern)
    }
}

#[cfg(test)]
#[path = "glob_test.rs"]
mod glob_test;
