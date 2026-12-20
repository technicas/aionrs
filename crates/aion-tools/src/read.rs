use std::path::Path;
use std::sync::{Arc, RwLock};

use async_trait::async_trait;
use serde_json::{Value, json};

use aion_protocol::events::ToolCategory;
use aion_types::file_state::FileState;
use aion_types::message::ContentBlock;
use aion_types::tool::{JsonSchema, ToolResult};

use crate::file_cache::{FileStateCache, file_mtime_ms};
use crate::image_loader::{is_supported_image_extension, load_image_data_url};
use crate::pdf::{extract_pdf_text, is_pdf_path};
use crate::{Tool, ToolExecutionOutput};

/// Stub returned when a file has not changed since the model last read it.
/// Saves tokens by avoiding re-sending identical content.
const FILE_UNCHANGED_STUB: &str = "File unchanged since last read. The content from the earlier Read \
     tool_result in this conversation is still current — refer to that \
     instead of re-reading.";

pub struct ReadTool {
    file_cache: Option<Arc<RwLock<FileStateCache>>>,
}

impl ReadTool {
    /// Create a ReadTool with optional file state cache for dedup.
    ///
    /// Pass `None` to disable caching (all reads return full content).
    pub fn new(file_cache: Option<Arc<RwLock<FileStateCache>>>) -> Self {
        Self { file_cache }
    }

    /// Read a local file: images are attached as image blocks, `.pdf` files are
    /// extracted to text, and everything else is read as numbered text lines.
    async fn read_input(&self, input: Value) -> ToolExecutionOutput {
        let Some(file_path) = input["file_path"].as_str() else {
            return ToolResult {
                content: "Missing required parameter: file_path".to_string(),
                is_error: true,
            }
            .into();
        };
        let path = Path::new(file_path);

        if is_supported_image_extension(path) {
            return match load_image_data_url(path).await {
                Ok((image_url, bytes)) => ToolExecutionOutput {
                    result: ToolResult {
                        content: format!(
                            "Image loaded from {file_path} ({bytes} bytes) and attached to the next model turn."
                        ),
                        is_error: false,
                    },
                    follow_up_blocks: vec![ContentBlock::Image { image_url }],
                },
                Err(error) => ToolResult {
                    content: error,
                    is_error: true,
                }
                .into(),
            };
        }

        if is_pdf_path(path) {
            let pages = match input.get("pages") {
                None | Some(Value::Null) => None,
                Some(Value::String(value)) => Some(value.as_str()),
                Some(_) => {
                    return ToolResult {
                        content: "`pages` must be a string such as \"1-3\" or \"1,4\"".to_string(),
                        is_error: true,
                    }
                    .into();
                }
            };
            return match extract_pdf_text(file_path, pages) {
                Ok(text) => ToolResult {
                    content: text,
                    is_error: false,
                }
                .into(),
                Err(error) => ToolResult {
                    content: error,
                    is_error: true,
                }
                .into(),
            };
        }

        self.read_text(&input, file_path).await.into()
    }

    async fn read_text(&self, input: &Value, file_path: &str) -> ToolResult {
        let offset = input["offset"].as_u64().map(|v| v as usize);
        let limit = input["limit"].as_u64().map(|v| v as usize);

        // Get file mtime for dedup and cache.
        let mtime_ms = file_mtime_ms(Path::new(file_path));

        // Dedup check: if cache has the same file with matching offset/limit and mtime,
        // return a short stub instead of full content.
        if let (Some(cache_arc), Some(current_mtime)) = (&self.file_cache, mtime_ms)
            && let Ok(mut cache) = cache_arc.write()
            && let Some(cached) = cache.get(Path::new(file_path))
            && cached.offset == offset
            && cached.limit == limit
            && cached.mtime_ms == current_mtime
        {
            return ToolResult {
                content: FILE_UNCHANGED_STUB.to_string(),
                is_error: false,
            };
        }

        // Read file from disk.
        let content = match std::fs::read(file_path) {
            Ok(bytes) => bytes,
            Err(e) => {
                return ToolResult {
                    content: format!("Failed to read file {}: {}", file_path, e),
                    is_error: true,
                };
            }
        };

        // Check if binary.
        if content.iter().take(8192).any(|&b| b == 0) {
            return ToolResult {
                content: format!("(binary file, {} bytes)", content.len()),
                is_error: false,
            };
        }

        let text = String::from_utf8_lossy(&content);
        let lines: Vec<&str> = text.lines().collect();

        let effective_offset = offset.unwrap_or(0);
        let effective_limit = limit.unwrap_or(lines.len());

        let end = (effective_offset + effective_limit).min(lines.len());
        let slice = &lines[effective_offset.min(lines.len())..end];

        let numbered: Vec<String> = slice
            .iter()
            .enumerate()
            .map(|(i, line)| format!("{:>6}\t{}", effective_offset + i + 1, line))
            .collect();

        let result_content = numbered.join("\n");

        // Update cache after successful read.
        if let Some(cache_arc) = &self.file_cache
            && let (Ok(mut cache), Some(mtime)) = (cache_arc.write(), mtime_ms)
        {
            cache.insert(
                file_path.into(),
                FileState {
                    content: result_content.clone(),
                    mtime_ms: mtime,
                    offset,
                    limit,
                },
            );
        }

        ToolResult {
            content: result_content,
            is_error: false,
        }
    }
}

#[async_trait]
impl Tool for ReadTool {
    fn name(&self) -> &str {
        "Read"
    }

    fn description(&self) -> &str {
        "Reads a file from the local filesystem.\n\n\
         Usage:\n\
         - The file_path parameter must be an absolute path, not a relative path.\n\
         - Text files return content with line numbers (1-based) followed by a tab.\n\
         - By default, it reads the entire text file. Use offset and limit for partial reads on large files.\n\
         - Images (jpg/jpeg/png/gif/webp) are attached to the next model turn (requires a vision-capable model).\n\
         - PDF files are extracted to text by page. Use `pages` (1-based, e.g. \"1-3\" or \"1,4\") to choose pages; defaults to the first 5 pages.\n\
         - Other binary files return \"(binary file, N bytes)\" instead of content.\n\
         - This tool can only read files, not directories. To list a directory, use ExecCommand with ls."
    }

    fn input_schema(&self) -> JsonSchema {
        json!({
            "type": "object",
            "properties": {
                "file_path": {
                    "type": "string",
                    "description": "The absolute path to the file to read"
                },
                "offset": {
                    "type": "integer",
                    "description": "Line number to start reading from (0-based, text files only)"
                },
                "limit": {
                    "type": "integer",
                    "description": "Maximum number of lines to read (text files only)"
                },
                "pages": {
                    "type": "string",
                    "description": "PDF only: 1-based page selection, e.g. \"1-3\" or \"1,4,7-9\" (default first 5 pages, max 50 pages)"
                }
            },
            "required": ["file_path"]
        })
    }

    fn is_concurrency_safe(&self, _input: &Value) -> bool {
        true
    }

    async fn execute(&self, input: Value) -> ToolResult {
        self.read_input(input).await.result
    }

    async fn execute_with_follow_up(&self, input: Value) -> ToolExecutionOutput {
        self.read_input(input).await
    }

    fn requires_image_input_for(&self, input: &Value) -> bool {
        input
            .get("file_path")
            .and_then(Value::as_str)
            .map(|file_path| is_supported_image_extension(Path::new(file_path)))
            .unwrap_or(false)
    }

    fn max_result_size(&self) -> usize {
        100_000
    }

    fn category(&self) -> ToolCategory {
        ToolCategory::Info
    }

    fn describe(&self, input: &Value) -> String {
        let path = input.get("file_path").and_then(|v| v.as_str()).unwrap_or("unknown");
        format!("Read {}", path)
    }
}

#[cfg(test)]
#[path = "read_test.rs"]
mod read_test;
