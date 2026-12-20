//! Built-in `Memory` tool: read, list, write, and delete persistent memory
//! files inside the agent's configured memory directory.
//!
//! Every file operation is confined to the memory directory. The tool keeps
//! the `MEMORY.md` index in sync so new and updated memories are injected into
//! future sessions. `Write`/`Edit` keep their workspace boundary unchanged.

use std::fs;
use std::path::{Component, Path, PathBuf};

use async_trait::async_trait;
use serde_json::{Value, json};

use aion_memory::index::{append_index_entry, read_index, remove_index_entry, truncate_index};
use aion_memory::paths::{ENTRYPOINT_NAME, ensure_memory_dir, is_memory_path, memory_entrypoint, validate_memory_path};
use aion_memory::store::{
    delete_memory, format_memory_manifest, memory_filename, read_memory, scan_memory_files, write_memory,
};
use aion_memory::types::{MemoryEntry, MemoryType};
use aion_protocol::events::ToolCategory;
use aion_tools::Tool;
use aion_types::tool::{JsonSchema, ToolResult};

/// Tool name advertised to models and hosts.
pub const MEMORY_TOOL_NAME: &str = "Memory";

/// Actions accepted by the tool.
pub const MEMORY_ACTIONS: [&str; 4] = ["list", "read", "write", "delete"];

/// Maximum characters accepted for a memory title (`name`).
pub const MAX_MEMORY_NAME_CHARS: usize = 200;
/// Maximum characters accepted for a memory one-line description.
pub const MAX_MEMORY_DESCRIPTION_CHARS: usize = 500;
/// Maximum characters accepted for a memory body.
pub const MAX_MEMORY_CONTENT_CHARS: usize = 50_000;

/// Built-in tool bound to one memory directory.
pub struct MemoryTool {
    memory_dir: PathBuf,
}

impl MemoryTool {
    pub fn new(memory_dir: PathBuf) -> Self {
        Self { memory_dir }
    }

    pub fn memory_dir(&self) -> &Path {
        &self.memory_dir
    }

    fn execute_inner(&self, input: &Value) -> Result<String, String> {
        let action = input
            .get("action")
            .and_then(Value::as_str)
            .ok_or_else(|| "Missing required parameter: action".to_owned())?;
        match action {
            "list" => self.list(),
            "read" => {
                let filename = required_filename(input)?;
                self.read(&filename)
            }
            "delete" => {
                let filename = required_filename(input)?;
                self.delete(&filename)
            }
            "write" => self.write(input),
            other => Err(format!(
                "Invalid action '{other}'; expected one of: {}",
                MEMORY_ACTIONS.join(", ")
            )),
        }
    }

    fn ensure_dir(&self) -> Result<PathBuf, String> {
        ensure_memory_dir(&self.memory_dir)
            .map_err(|err| format!("failed to create memory directory {}: {err}", self.memory_dir.display()))?;
        fs::canonicalize(&self.memory_dir).map_err(|err| {
            format!(
                "failed to resolve memory directory {}: {err}",
                self.memory_dir.display()
            )
        })
    }

    fn existing_dir(&self) -> Result<PathBuf, String> {
        fs::canonicalize(&self.memory_dir).map_err(|err| {
            format!(
                "memory directory {} is not accessible: {err}",
                self.memory_dir.display()
            )
        })
    }

    fn write(&self, input: &Value) -> Result<String, String> {
        let dir = self.ensure_dir()?;

        let raw_name = required_string(input, "name")?;
        let raw_description = required_string(input, "description")?;
        let content = required_string(input, "content")?;
        let raw_type = required_string(input, "type")?;

        let memory_type = MemoryType::parse(raw_type).ok_or_else(|| {
            format!("Invalid memory type '{raw_type}'; expected one of: user, feedback, project, reference")
        })?;

        let name = sanitize_inline(raw_name);
        if name.is_empty() {
            return Err("`name` must not be empty".to_owned());
        }
        if name.chars().count() > MAX_MEMORY_NAME_CHARS {
            return Err(format!("`name` exceeds {MAX_MEMORY_NAME_CHARS} characters"));
        }
        let description = sanitize_inline(raw_description);
        if description.is_empty() {
            return Err("`description` must not be empty".to_owned());
        }
        if description.chars().count() > MAX_MEMORY_DESCRIPTION_CHARS {
            return Err(format!(
                "`description` exceeds {MAX_MEMORY_DESCRIPTION_CHARS} characters"
            ));
        }
        if content.trim().is_empty() {
            return Err("`content` must not be empty".to_owned());
        }
        if content.chars().count() > MAX_MEMORY_CONTENT_CHARS {
            return Err(format!("`content` exceeds {MAX_MEMORY_CONTENT_CHARS} characters"));
        }

        let entry = MemoryEntry::build(name.clone(), description.clone(), memory_type, content);
        let filename = memory_filename(&entry.frontmatter);
        validate_filename(&filename)?;

        let target = dir.join(&filename);
        validate_memory_path(&target).map_err(|err| format!("invalid memory path: {err}"))?;
        match fs::symlink_metadata(&target) {
            Ok(meta) => {
                if meta.file_type().is_symlink() {
                    return Err(format!("refusing to write `{filename}`: target is a symlink"));
                }
                if meta.is_dir() {
                    return Err(format!("refusing to write `{filename}`: target is a directory"));
                }
                if !is_memory_path(&target, &dir) {
                    return Err(format!(
                        "refusing to write `{filename}`: target resolves outside the memory directory"
                    ));
                }
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            Err(err) => return Err(format!("failed to inspect `{filename}`: {err}")),
        }

        let written = write_memory(&dir, &entry).map_err(|err| format!("failed to write memory: {err}"))?;
        if !is_memory_path(&written, &dir) {
            return Err(format!(
                "refusing to keep memory `{filename}`: written path resolves outside the memory directory"
            ));
        }

        let index_path = memory_entrypoint(&dir);
        remove_index_entry(&index_path, &filename)
            .map_err(|err| format!("failed to update {ENTRYPOINT_NAME}: {err}"))?;
        append_index_entry(&index_path, &name, &filename, &description)
            .map_err(|err| format!("failed to update {ENTRYPOINT_NAME}: {err}"))?;

        tracing::info!(
            target: "aion_agent",
            memory_file = %filename,
            memory_type = %memory_type,
            "memory tool: wrote memory file and updated index"
        );
        Ok(format!(
            "Saved memory `{filename}` (type: {memory_type}) and updated {ENTRYPOINT_NAME}."
        ))
    }

    fn read(&self, filename: &str) -> Result<String, String> {
        let dir = self.existing_dir()?;
        let target = self.resolve_existing(&dir, filename)?;
        let entry = read_memory(&target).map_err(|err| format!("failed to read `{filename}`: {err}"))?;

        let mut out = String::new();
        out.push_str(&format!("File: {filename}\n"));
        if let Some(name) = entry.frontmatter.name.as_deref() {
            out.push_str(&format!("Name: {name}\n"));
        }
        if let Some(description) = entry.frontmatter.description.as_deref() {
            out.push_str(&format!("Description: {description}\n"));
        }
        if let Some(memory_type) = entry.frontmatter.memory_type {
            out.push_str(&format!("Type: {memory_type}\n"));
        }
        out.push_str("\n---\n\n");
        out.push_str(&entry.content);
        Ok(out)
    }

    fn delete(&self, filename: &str) -> Result<String, String> {
        if filename.eq_ignore_ascii_case(ENTRYPOINT_NAME) {
            return Err(format!(
                "{ENTRYPOINT_NAME} is the memory index and cannot be deleted; delete individual memory files instead"
            ));
        }
        let dir = self.existing_dir()?;
        let target = self.resolve_existing(&dir, filename)?;
        let meta = fs::symlink_metadata(&target).map_err(|err| format!("failed to inspect `{filename}`: {err}"))?;
        if meta.is_dir() {
            return Err(format!("`{filename}` is a directory, not a memory file"));
        }
        if meta.file_type().is_symlink() && !is_memory_path(&target, &dir) {
            return Err(format!(
                "refusing to delete `{filename}`: target resolves outside the memory directory"
            ));
        }

        delete_memory(&target).map_err(|err| format!("failed to delete `{filename}`: {err}"))?;
        let index_path = memory_entrypoint(&dir);
        remove_index_entry(&index_path, filename)
            .map_err(|err| format!("failed to update {ENTRYPOINT_NAME}: {err}"))?;

        tracing::info!(
            target: "aion_agent",
            memory_file = %filename,
            "memory tool: deleted memory file and updated index"
        );
        Ok(format!(
            "Deleted memory `{filename}` and removed its {ENTRYPOINT_NAME} entry."
        ))
    }

    fn list(&self) -> Result<String, String> {
        if !self.memory_dir.is_dir() {
            return Ok("No memories saved yet: the memory directory does not exist.".to_owned());
        }
        let dir = self.existing_dir()?;
        let index_path = memory_entrypoint(&dir);
        let raw_index = read_index(&index_path);
        let index_content = truncate_index(&raw_index).content;

        let headers = scan_memory_files(&dir).map_err(|err| format!("failed to scan memory directory: {err}"))?;

        let mut out = String::new();
        out.push_str(&format!("Memory directory: {}\n\n", self.memory_dir.display()));
        out.push_str(&format!("## {ENTRYPOINT_NAME}\n\n"));
        if index_content.trim().is_empty() {
            out.push_str("(empty)\n");
        } else {
            out.push_str(&index_content);
            out.push('\n');
        }
        out.push_str(&format!("\nMemory files ({}):\n", headers.len()));
        if headers.is_empty() {
            out.push_str("(none)\n");
        } else {
            out.push_str(&format_memory_manifest(&headers));
            out.push('\n');
        }
        Ok(out)
    }

    fn resolve_existing(&self, dir: &Path, filename: &str) -> Result<PathBuf, String> {
        validate_filename(filename)?;
        let target = dir.join(filename);
        validate_memory_path(&target).map_err(|err| format!("invalid memory path: {err}"))?;
        let meta = match fs::symlink_metadata(&target) {
            Ok(meta) => meta,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                return Err(format!("memory file not found: {filename}"));
            }
            Err(err) => return Err(format!("failed to inspect `{filename}`: {err}")),
        };
        if meta.is_dir() {
            return Err(format!("`{filename}` is a directory, not a memory file"));
        }
        if !is_memory_path(&target, dir) {
            return Err(format!(
                "refusing to access `{filename}`: target resolves outside the memory directory"
            ));
        }
        Ok(target)
    }
}

fn required_string<'a>(input: &'a Value, field: &str) -> Result<&'a str, String> {
    match input.get(field) {
        Some(Value::String(value)) => Ok(value.as_str()),
        Some(_) => Err(format!("`{field}` must be a string")),
        None => Err(format!("Missing required parameter: {field}")),
    }
}

fn required_filename(input: &Value) -> Result<String, String> {
    let raw = required_string(input, "filename")?;
    let filename = raw.trim().to_owned();
    validate_filename(&filename)?;
    Ok(filename)
}

/// Validate that `filename` is a single `.md` file name inside the memory
/// directory: no path separators, no `.`/`..`, no absolute or prefixed path.
fn validate_filename(filename: &str) -> Result<(), String> {
    if filename.is_empty() {
        return Err("`filename` must not be empty".to_owned());
    }
    if filename == "." || filename == ".." {
        return Err("`filename` must be a memory file name, not a directory reference".to_owned());
    }
    if filename.contains('\0') {
        return Err("`filename` must not contain null bytes".to_owned());
    }
    if filename.contains('/') || filename.contains('\\') {
        return Err("`filename` must be a single file name without path separators".to_owned());
    }
    let mut components = Path::new(filename).components();
    match (components.next(), components.next()) {
        (Some(Component::Normal(_)), None) => {}
        _ => return Err("`filename` must be a single relative file name".to_owned()),
    }
    if !filename.to_ascii_lowercase().ends_with(".md") {
        return Err("`filename` must end with .md".to_owned());
    }
    Ok(())
}

/// Collapse newlines/tabs into single spaces so values stay one line in
/// frontmatter and in the `MEMORY.md` index.
fn sanitize_inline(value: &str) -> String {
    value.split_whitespace().collect::<Vec<_>>().join(" ")
}

#[async_trait]
impl Tool for MemoryTool {
    fn name(&self) -> &str {
        MEMORY_TOOL_NAME
    }

    fn description(&self) -> &str {
        "Manage persistent long-term memories stored outside the workspace. The tool \
         reads and writes memory files only inside the agent's memory directory and keeps \
         MEMORY.md (the index injected into future sessions) in sync. Do not use Write, \
         Edit, or shell commands on the memory directory.\n\n\
         Actions:\n\
         - `list`: show the MEMORY.md index and the available memory files.\n\
         - `read`: return one memory file (`filename`) with its frontmatter and body.\n\
         - `write`: create or update a memory (`type`, `name`, `description`, `content`). \
           The file is named `<type>_<name>.md`; writing again with the same type and name \
           overwrites the file and replaces its MEMORY.md entry.\n\
         - `delete`: remove one memory file (`filename`) and its MEMORY.md entry. \
           MEMORY.md itself cannot be deleted.\n\n\
         Types: user, feedback, project, reference."
    }

    fn input_schema(&self) -> JsonSchema {
        json!({
            "type": "object",
            "properties": {
                "action": {
                    "type": "string",
                    "enum": MEMORY_ACTIONS,
                    "description": "Operation to perform: list, read, write, or delete."
                },
                "filename": {
                    "type": "string",
                    "description": "Memory file name inside the memory directory (e.g. project_release.md). Required for read and delete."
                },
                "name": {
                    "type": "string",
                    "description": "Short memory title (required for write). Used to build the file name and the MEMORY.md link title."
                },
                "description": {
                    "type": "string",
                    "description": "One-line description used in MEMORY.md and to decide relevance in future conversations (required for write)."
                },
                "type": {
                    "type": "string",
                    "enum": ["user", "feedback", "project", "reference"],
                    "description": "Memory category (required for write)."
                },
                "content": {
                    "type": "string",
                    "description": "Markdown body of the memory (required for write)."
                }
            },
            "required": ["action"]
        })
    }

    fn is_concurrency_safe(&self, input: &Value) -> bool {
        matches!(input.get("action").and_then(Value::as_str), Some("read" | "list"))
    }

    fn describe(&self, input: &Value) -> String {
        let action = input.get("action").and_then(Value::as_str).unwrap_or("?");
        match action {
            "read" | "delete" => match input.get("filename").and_then(Value::as_str) {
                Some(filename) => format!("Memory: {action} {filename}"),
                None => format!("Memory: {action}"),
            },
            "write" => match input.get("name").and_then(Value::as_str) {
                Some(name) => format!("Memory: write {name}"),
                None => "Memory: write".to_owned(),
            },
            _ => format!("Memory: {action}"),
        }
    }

    async fn execute(&self, input: Value) -> ToolResult {
        match self.execute_inner(&input) {
            Ok(content) => ToolResult {
                content,
                is_error: false,
            },
            Err(message) => ToolResult {
                content: format!("Memory tool error: {message}"),
                is_error: true,
            },
        }
    }

    fn category(&self) -> ToolCategory {
        ToolCategory::Edit
    }
}

#[cfg(test)]
#[path = "memory_tool_test.rs"]
mod memory_tool_test;
