use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};

use async_trait::async_trait;
use serde_json::{Value, json};

use aion_protocol::events::ToolCategory;
use aion_types::tool::{JsonSchema, ToolResult};

use crate::Tool;
use crate::file_cache::{FileStateCache, update_cache_after_write};
use crate::lsp::{EditDiagnosticsProvider, append_edit_diagnostics};

pub struct WriteTool {
    file_cache: Option<Arc<RwLock<FileStateCache>>>,
    /// When set, writes are confined to this root (plus `write_allow_paths`).
    workspace: Option<PathBuf>,
    /// Extra roots the user explicitly allowed for writes.
    write_allow_paths: Vec<PathBuf>,
    /// Optional LSP diagnostics appended after a successful write.
    edit_diagnostics: Option<Arc<dyn EditDiagnosticsProvider>>,
}

impl WriteTool {
    /// Create a WriteTool with optional file state cache.
    ///
    /// When cache is `Some`, the tool updates the cache after each successful
    /// write so that subsequent Edit/Read calls see the latest content and mtime.
    ///
    /// No "must Read first" guard: Write is intended for creating new files
    /// or complete rewrites.
    ///
    /// Pass `None` to disable cache integration (legacy behavior).
    ///
    /// This constructor does not enforce a workspace boundary; embedders
    /// should use [`WriteTool::new_with_policy`].
    pub fn new(file_cache: Option<Arc<RwLock<FileStateCache>>>) -> Self {
        Self {
            file_cache,
            workspace: None,
            write_allow_paths: Vec::new(),
            edit_diagnostics: None,
        }
    }

    /// Create a WriteTool that only writes inside `workspace` (or one of
    /// `write_allow_paths`).
    pub fn new_with_policy(
        file_cache: Option<Arc<RwLock<FileStateCache>>>,
        workspace: PathBuf,
        write_allow_paths: Vec<PathBuf>,
    ) -> Self {
        Self {
            file_cache,
            workspace: Some(workspace),
            write_allow_paths,
            edit_diagnostics: None,
        }
    }

    /// Attach an LSP diagnostics provider; successful writes append its
    /// summary for the written file (no-op when no language is configured).
    pub fn with_edit_diagnostics(mut self, provider: Arc<dyn EditDiagnosticsProvider>) -> Self {
        self.edit_diagnostics = Some(provider);
        self
    }
}

#[async_trait]
impl Tool for WriteTool {
    fn name(&self) -> &str {
        "Write"
    }

    fn description(&self) -> &str {
        "Writes content to a file, creating parent directories if needed.\n\n\
         Usage:\n\
         - This tool overwrites the existing file completely (not append).\n\
         - If the file already exists, you must use Read first to see its current content.\n\
         - Prefer Edit over Write for modifying existing files — Edit only sends the diff.\n\
         - Use Write only for creating new files or complete rewrites."
    }

    fn input_schema(&self) -> JsonSchema {
        json!({
            "type": "object",
            "properties": {
                "file_path": {
                    "type": "string",
                    "description": "The absolute path to the file to write"
                },
                "content": {
                    "type": "string",
                    "description": "The content to write to the file"
                }
            },
            "required": ["file_path", "content"]
        })
    }

    fn is_concurrency_safe(&self, _input: &Value) -> bool {
        false
    }

    async fn execute(&self, input: Value) -> ToolResult {
        let Some(file_path) = input["file_path"].as_str() else {
            return ToolResult {
                content: "Missing required parameter: file_path".to_string(),
                is_error: true,
            };
        };
        let Some(content) = input["content"].as_str() else {
            return ToolResult {
                content: "Missing required parameter: content".to_string(),
                is_error: true,
            };
        };

        let path = match &self.workspace {
            Some(workspace) => {
                match crate::path_policy::resolve_write_target(workspace, &self.write_allow_paths, Path::new(file_path))
                {
                    Ok(path) => path,
                    Err(message) => {
                        return ToolResult {
                            content: message,
                            is_error: true,
                        };
                    }
                }
            }
            None => PathBuf::from(file_path),
        };
        let existed = path.exists();

        // Create parent directories
        if let Some(parent) = path.parent().filter(|p| !p.exists()) {
            match std::fs::create_dir_all(parent) {
                Ok(()) => {}
                Err(e) => {
                    return ToolResult {
                        content: format!("Failed to create directories: {}", e),
                        is_error: true,
                    };
                }
            }
        }

        // Write atomically: write to temp file, then rename
        let mut tmp_name = path.clone().into_os_string();
        tmp_name.push(format!(".tmp.{}", std::process::id()));
        let tmp_path = PathBuf::from(tmp_name);
        if let Err(e) = std::fs::write(&tmp_path, content) {
            return ToolResult {
                content: format!("Failed to write file: {}", e),
                is_error: true,
            };
        }

        if let Err(e) = std::fs::rename(&tmp_path, &path) {
            // Fallback: direct write if rename fails (cross-device)
            let _ = std::fs::remove_file(&tmp_path);
            if let Err(e) = std::fs::write(&path, content) {
                return ToolResult {
                    content: format!("Failed to write file: {}", e),
                    is_error: true,
                };
            }
            if let Some(cache_arc) = &self.file_cache {
                update_cache_after_write(cache_arc, &path, content);
            }

            let result = format!("Updated {} (rename failed: {}, used direct write)", file_path, e);
            return ToolResult {
                content: append_edit_diagnostics(&self.edit_diagnostics, &path, result).await,
                is_error: false,
            };
        }

        if let Some(cache_arc) = &self.file_cache {
            update_cache_after_write(cache_arc, &path, content);
        }

        let line_count = content.lines().count();
        let action = if existed { "Updated" } else { "Created" };
        let result = format!("{} {} ({} lines)", action, file_path, line_count);
        ToolResult {
            content: append_edit_diagnostics(&self.edit_diagnostics, &path, result).await,
            is_error: false,
        }
    }

    fn max_result_size(&self) -> usize {
        10_000
    }

    fn category(&self) -> ToolCategory {
        ToolCategory::Edit
    }

    fn describe(&self, input: &Value) -> String {
        let path = input.get("file_path").and_then(|v| v.as_str()).unwrap_or("unknown");
        format!("Write to {}", path)
    }
}

#[cfg(test)]
#[path = "write_test.rs"]
mod write_test;
