//! Multi-file structured patch tool (`ApplyPatch`) — REQ-047 phase 1.
//!
//! Supports `add` / `update` / `delete` / `move` operations in one call with a
//! two-phase design:
//!   1. Validate and compute every operation in memory (path policy,
//!      existence, Read-first cache + mtime, exact-match edits, payload caps).
//!      Any failure returns an error with zero disk changes.
//!   2. Commit: write temp files for adds/updates, then apply operations in
//!      order. On failure, stop and best-effort roll back already-applied
//!      operations from backups, reporting per-operation status.
//!
//! Cross-file atomicity is best effort (same limitation as other edit tools);
//! within one file multiple edits are computed atomically in memory.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};

use async_trait::async_trait;
use serde_json::{Value, json};

use aion_protocol::events::ToolCategory;
use aion_types::tool::{JsonSchema, ToolResult};

use crate::Tool;
use crate::edit::{EditApplyError, apply_edit_text};
use crate::file_cache::{FileStateCache, file_mtime_ms, update_cache_after_write};

pub const APPLY_PATCH_TOOL_NAME: &str = "ApplyPatch";
/// Maximum number of operations in one patch.
pub(crate) const MAX_PATCH_OPERATIONS: usize = 20;
/// Maximum total payload bytes (content + old_string/new_string) in one patch.
pub(crate) const MAX_PATCH_PAYLOAD_BYTES: usize = 200 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PatchOpKind {
    Add,
    Update,
    Delete,
    Move,
}

impl PatchOpKind {
    fn parse(value: &str) -> Option<Self> {
        match value {
            "add" => Some(Self::Add),
            "update" => Some(Self::Update),
            "delete" => Some(Self::Delete),
            "move" => Some(Self::Move),
            _ => None,
        }
    }

    fn as_str(self) -> &'static str {
        match self {
            Self::Add => "add",
            Self::Update => "update",
            Self::Delete => "delete",
            Self::Move => "move",
        }
    }
}

struct EditSpec {
    old_string: String,
    new_string: String,
    replace_all: bool,
}

struct PlannedOp {
    index: usize,
    kind: PatchOpKind,
    display_path: String,
    display_new_path: Option<String>,
    src: PathBuf,
    dst: Option<PathBuf>,
    /// New file bytes for `add` / `update`.
    write_bytes: Option<Vec<u8>>,
    /// Original bytes for `update` / `delete` / `move` (rollback + cache).
    backup: Option<Vec<u8>>,
}

pub struct ApplyPatchTool {
    file_cache: Option<Arc<RwLock<FileStateCache>>>,
    /// When set, every source/destination target is confined to this root
    /// (plus `write_allow_paths`).
    workspace: Option<PathBuf>,
    /// Extra roots the user explicitly allowed for writes.
    write_allow_paths: Vec<PathBuf>,
    /// Optional LSP diagnostics appended for modified files after a successful patch.
    edit_diagnostics: Option<Arc<dyn crate::lsp::EditDiagnosticsProvider>>,
}

impl ApplyPatchTool {
    /// Create an ApplyPatchTool without a workspace boundary (tests / legacy).
    pub fn new(file_cache: Option<Arc<RwLock<FileStateCache>>>) -> Self {
        Self {
            file_cache,
            workspace: None,
            write_allow_paths: Vec::new(),
            edit_diagnostics: None,
        }
    }

    /// Create an ApplyPatchTool confined to `workspace` (plus `write_allow_paths`).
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

    /// Attach an LSP diagnostics provider; a successful patch appends its
    /// summary for each added/updated/moved file (no-op without a configured language).
    pub fn with_edit_diagnostics(mut self, provider: Arc<dyn crate::lsp::EditDiagnosticsProvider>) -> Self {
        self.edit_diagnostics = Some(provider);
        self
    }

    fn resolve_target(&self, raw: &str, op_desc: &str) -> Result<PathBuf, String> {
        match &self.workspace {
            Some(workspace) => {
                crate::path_policy::resolve_write_target(workspace, &self.write_allow_paths, Path::new(raw))
                    .map_err(|message| format!("{op_desc}: {message}"))
            }
            None => Ok(PathBuf::from(raw)),
        }
    }

    fn check_read_first(&self, path: &Path, display_path: &str, op_desc: &str) -> Result<(), String> {
        let Some(cache_arc) = &self.file_cache else {
            return Ok(());
        };
        let Ok(mut cache) = cache_arc.write() else {
            return Err(format!("{op_desc}: file state cache is unavailable"));
        };
        let Some(cached) = cache.get(path) else {
            return Err(format!(
                "{op_desc}: you must Read {display_path} before modifying it. Use the Read tool first so the file content is loaded into context."
            ));
        };
        let cached_mtime = cached.mtime_ms;
        if let Some(disk_mtime) = file_mtime_ms(path)
            && cached_mtime != disk_mtime
        {
            return Err(format!(
                "{op_desc}: file {display_path} has been modified externally since last read. Read the file again before modifying it."
            ));
        }
        Ok(())
    }

    fn register_path(
        seen: &mut Vec<(PathBuf, usize)>,
        path: &Path,
        index: usize,
        label: &str,
        raw: &str,
    ) -> Result<(), String> {
        if let Some((_, previous)) = seen.iter().find(|(existing, _)| existing == path) {
            let conflict = if *previous == index {
                format!("operation[{index}] {label} resolves to the same path as another target ({raw})")
            } else {
                format!(
                    "operation[{index}] {label} ({raw}) conflicts with operation[{previous}]: duplicate target path"
                )
            };
            return Err(conflict);
        }
        seen.push((path.to_path_buf(), index));
        Ok(())
    }

    fn plan(&self, input: &Value) -> Result<Vec<PlannedOp>, String> {
        let Some(operations) = input.get("operations").and_then(Value::as_array) else {
            return Err("Missing required parameter: operations (array)".to_owned());
        };
        if operations.is_empty() {
            return Err("`operations` must contain at least 1 operation".to_owned());
        }
        if operations.len() > MAX_PATCH_OPERATIONS {
            return Err(format!(
                "`operations` has {} entries; maximum is {MAX_PATCH_OPERATIONS}",
                operations.len()
            ));
        }

        let mut seen_paths: Vec<(PathBuf, usize)> = Vec::new();
        let mut planned: Vec<PlannedOp> = Vec::with_capacity(operations.len());
        let mut payload_bytes: usize = 0;

        for (index, raw_op) in operations.iter().enumerate() {
            let Some(entry) = raw_op.as_object() else {
                return Err(format!("operation[{index}] must be an object"));
            };
            let Some(op_name) = entry.get("op").and_then(Value::as_str) else {
                return Err(format!("operation[{index}].op is required (add, update, delete, move)"));
            };
            let Some(kind) = PatchOpKind::parse(op_name) else {
                return Err(format!(
                    "operation[{index}].op '{op_name}' is invalid; expected one of: add, update, delete, move"
                ));
            };
            let Some(raw_path) = entry
                .get("path")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|p| !p.is_empty())
            else {
                return Err(format!("operation[{index}].path is required"));
            };
            let op_desc = format!("operation[{index}] ({})", kind.as_str());

            match kind {
                PatchOpKind::Add => {
                    let Some(content) = entry.get("content").and_then(Value::as_str) else {
                        return Err(format!("{op_desc}: `content` is required for add"));
                    };
                    payload_bytes = add_payload(payload_bytes, content.len(), index)?;
                    let target = self.resolve_target(raw_path, &op_desc)?;
                    Self::register_path(&mut seen_paths, &target, index, "path", raw_path)?;
                    if fs::symlink_metadata(&target).is_ok() {
                        return Err(format!(
                            "{op_desc}: {} already exists; use update or Write to modify an existing file",
                            target.display()
                        ));
                    }
                    planned.push(PlannedOp {
                        index,
                        kind,
                        display_path: raw_path.to_owned(),
                        display_new_path: None,
                        src: target,
                        dst: None,
                        write_bytes: Some(content.as_bytes().to_vec()),
                        backup: None,
                    });
                }
                PatchOpKind::Update => {
                    let edits = parse_edits(entry, index, &op_desc, &mut payload_bytes)?;
                    let target = self.resolve_target(raw_path, &op_desc)?;
                    Self::register_path(&mut seen_paths, &target, index, "path", raw_path)?;
                    let meta =
                        fs::metadata(&target).map_err(|e| format!("{op_desc}: failed to stat {raw_path}: {e}"))?;
                    if !meta.is_file() {
                        return Err(format!("{op_desc}: {raw_path} is not a regular file"));
                    }
                    self.check_read_first(&target, raw_path, &op_desc)?;
                    let original = fs::read_to_string(&target)
                        .map_err(|e| format!("{op_desc}: failed to read {raw_path} as UTF-8 text: {e}"))?;
                    let mut current = original.clone();
                    for (edit_index, edit) in edits.iter().enumerate() {
                        current = apply_edit_text(&current, &edit.old_string, &edit.new_string, edit.replace_all)
                            .map_err(|error| match error {
                                EditApplyError::NotFound => {
                                    format!("{op_desc}: edit[{edit_index}]: old_string not found in file")
                                }
                                EditApplyError::AmbiguousLineEndings => format!(
                                    "{op_desc}: edit[{edit_index}]: ambiguous line-ending match; provide more surrounding context"
                                ),
                                EditApplyError::MultipleMatches(count) => format!(
                                    "{op_desc}: edit[{edit_index}]: multiple matches found ({count}); use replace_all or provide more context"
                                ),
                            })?
                            .0;
                    }
                    planned.push(PlannedOp {
                        index,
                        kind,
                        display_path: raw_path.to_owned(),
                        display_new_path: None,
                        src: target,
                        dst: None,
                        write_bytes: Some(current.into_bytes()),
                        backup: Some(original.into_bytes()),
                    });
                }
                PatchOpKind::Delete => {
                    let target = self.resolve_target(raw_path, &op_desc)?;
                    Self::register_path(&mut seen_paths, &target, index, "path", raw_path)?;
                    let meta =
                        fs::metadata(&target).map_err(|e| format!("{op_desc}: failed to stat {raw_path}: {e}"))?;
                    if !meta.is_file() {
                        return Err(format!("{op_desc}: {raw_path} is not a regular file"));
                    }
                    self.check_read_first(&target, raw_path, &op_desc)?;
                    let backup = fs::read(&target).map_err(|e| format!("{op_desc}: failed to read {raw_path}: {e}"))?;
                    planned.push(PlannedOp {
                        index,
                        kind,
                        display_path: raw_path.to_owned(),
                        display_new_path: None,
                        src: target,
                        dst: None,
                        write_bytes: None,
                        backup: Some(backup),
                    });
                }
                PatchOpKind::Move => {
                    let Some(raw_new_path) = entry
                        .get("new_path")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|p| !p.is_empty())
                    else {
                        return Err(format!("{op_desc}: `new_path` is required for move"));
                    };
                    let src = self.resolve_target(raw_path, &op_desc)?;
                    let dst = self.resolve_target(raw_new_path, &op_desc)?;
                    if src == dst {
                        return Err(format!(
                            "{op_desc}: source and destination resolve to the same path ({})",
                            src.display()
                        ));
                    }
                    Self::register_path(&mut seen_paths, &src, index, "path", raw_path)?;
                    Self::register_path(&mut seen_paths, &dst, index, "new_path", raw_new_path)?;
                    let meta = fs::metadata(&src).map_err(|e| format!("{op_desc}: failed to stat {raw_path}: {e}"))?;
                    if !meta.is_file() {
                        return Err(format!("{op_desc}: {raw_path} is not a regular file"));
                    }
                    self.check_read_first(&src, raw_path, &op_desc)?;
                    if fs::symlink_metadata(&dst).is_ok() {
                        return Err(format!(
                            "{op_desc}: destination {raw_new_path} already exists; move never overwrites"
                        ));
                    }
                    let backup = fs::read(&src).map_err(|e| format!("{op_desc}: failed to read {raw_path}: {e}"))?;
                    planned.push(PlannedOp {
                        index,
                        kind,
                        display_path: raw_path.to_owned(),
                        display_new_path: Some(raw_new_path.to_owned()),
                        src,
                        dst: Some(dst),
                        write_bytes: None,
                        backup: Some(backup),
                    });
                }
            }
        }
        Ok(planned)
    }

    fn execute_plan(&self, planned: &[PlannedOp]) -> Result<String, String> {
        // Parent directories for add/update/move destinations.
        for op in planned {
            let target = match op.kind {
                PatchOpKind::Add | PatchOpKind::Update => Some(&op.src),
                PatchOpKind::Move => op.dst.as_ref(),
                PatchOpKind::Delete => None,
            };
            if let Some(target) = target
                && let Some(parent) = target.parent().filter(|parent| !parent.exists())
            {
                fs::create_dir_all(parent).map_err(|e| {
                    format!(
                        "failed to create directory {} before commit (no target files were modified): {e}",
                        parent.display()
                    )
                })?;
            }
        }

        // Phase 2a: write all temp files for add/update. No target changes yet.
        let mut temps: Vec<Option<PathBuf>> = vec![None; planned.len()];
        for (slot, op) in planned.iter().enumerate() {
            if matches!(op.kind, PatchOpKind::Add | PatchOpKind::Update) {
                let tmp = temp_path_for(&op.src, op.index);
                let bytes = op.write_bytes.as_deref().unwrap_or_default();
                if let Err(error) = fs::write(&tmp, bytes) {
                    cleanup_temps(&temps);
                    return Err(format!(
                        "operation[{}] ({}): failed to write temp file for {} (no target files were modified): {error}",
                        op.index,
                        op.kind.as_str(),
                        op.display_path
                    ));
                }
                temps[slot] = Some(tmp);
            }
        }

        // Phase 2b: commit in order. Track what we changed for rollback.
        let mut applied: Vec<usize> = Vec::new();
        let mut failure: Option<(usize, String)> = None;
        for (slot, op) in planned.iter().enumerate() {
            let result: Result<(), String> = match op.kind {
                PatchOpKind::Add => {
                    let tmp = temps[slot].as_ref().expect("temp path prepared for add");
                    if fs::symlink_metadata(&op.src).is_ok() {
                        Err(format!("target {} appeared before commit", op.src.display()))
                    } else {
                        fs::rename(tmp, &op.src).map_err(|e| format!("failed to commit {}: {e}", op.src.display()))
                    }
                }
                PatchOpKind::Update => {
                    let tmp = temps[slot].as_ref().expect("temp path prepared for update");
                    match fs::rename(tmp, &op.src) {
                        Ok(()) => Ok(()),
                        Err(rename_error) => {
                            // Fallback when rename cannot replace (e.g. cross-device or locked target).
                            let bytes = op.write_bytes.as_deref().unwrap_or_default();
                            fs::write(&op.src, bytes).map_err(|write_error| {
                                format!(
                                    "failed to commit {}: rename error: {rename_error}; write error: {write_error}",
                                    op.src.display()
                                )
                            })
                        }
                    }
                }
                PatchOpKind::Delete => {
                    fs::remove_file(&op.src).map_err(|e| format!("failed to delete {}: {e}", op.src.display()))
                }
                PatchOpKind::Move => {
                    let dst = op.dst.as_ref().expect("dst prepared for move");
                    if fs::symlink_metadata(dst).is_ok() {
                        Err(format!("destination {} appeared before commit", dst.display()))
                    } else if fs::rename(&op.src, dst).is_ok() {
                        Ok(())
                    } else {
                        // Cross-device fallback: write destination from backup, then remove source.
                        let backup = op.backup.as_deref().unwrap_or_default();
                        if let Err(write_error) = fs::write(dst, backup) {
                            Err(format!(
                                "failed to move {} -> {}: {write_error}",
                                op.src.display(),
                                dst.display()
                            ))
                        } else if let Err(remove_error) = fs::remove_file(&op.src) {
                            let _ = fs::remove_file(dst);
                            Err(format!(
                                "failed to move {} -> {}: source removal failed: {remove_error}",
                                op.src.display(),
                                dst.display()
                            ))
                        } else {
                            Ok(())
                        }
                    }
                }
            };
            if let Err(error) = result {
                if temps[slot].as_ref().is_some_and(|tmp| tmp.exists()) {
                    let _ = fs::remove_file(temps[slot].as_ref().expect("checked"));
                    temps[slot] = None;
                }
                failure = Some((slot, error));
                break;
            }
            temps[slot] = None;
            applied.push(slot);
        }

        if let Some((failed_slot, error)) = failure {
            cleanup_temps(&temps);
            let rollback = rollback_applied(planned, &applied);
            let mut lines = vec![format!(
                "operation[{}] ({}): {error}",
                planned[failed_slot].index,
                planned[failed_slot].kind.as_str()
            )];
            for (slot, outcome) in rollback {
                let op = &planned[slot];
                lines.push(format!(
                    "operation[{}] ({}): rolled_back={}",
                    op.index,
                    op.kind.as_str(),
                    outcome.as_str()
                ));
            }
            for op in planned.iter().skip(failed_slot + 1) {
                lines.push(format!("operation[{}] ({}): not_applied", op.index, op.kind.as_str()));
            }
            return Err(format!(
                "commit failed and was rolled back where possible:\n{}",
                lines.join("\n")
            ));
        }

        // Cache sync.
        if let Some(cache_arc) = &self.file_cache {
            for op in planned {
                match op.kind {
                    PatchOpKind::Add | PatchOpKind::Update => {
                        let text = String::from_utf8_lossy(op.write_bytes.as_deref().unwrap_or_default());
                        update_cache_after_write(cache_arc, &op.src, &text);
                    }
                    PatchOpKind::Delete => {
                        if let Ok(mut cache) = cache_arc.write() {
                            cache.remove(&op.src);
                        }
                    }
                    PatchOpKind::Move => {
                        if let Ok(mut cache) = cache_arc.write() {
                            cache.remove(&op.src);
                        }
                        if let Some(dst) = &op.dst {
                            let text = String::from_utf8_lossy(op.backup.as_deref().unwrap_or_default());
                            update_cache_after_write(cache_arc, dst, &text);
                        }
                    }
                }
            }
        }

        let mut summary = vec![format!("Patch applied: {} operation(s)", planned.len())];
        for op in planned {
            match op.kind {
                PatchOpKind::Add => {
                    let lines = String::from_utf8_lossy(op.write_bytes.as_deref().unwrap_or_default())
                        .lines()
                        .count();
                    summary.push(format!("added {} (+{lines} lines)", op.display_path));
                }
                PatchOpKind::Update => {
                    let old = String::from_utf8_lossy(op.backup.as_deref().unwrap_or_default());
                    let new = String::from_utf8_lossy(op.write_bytes.as_deref().unwrap_or_default());
                    let (added, removed) = line_diff_counts(&old, &new);
                    summary.push(format!("updated {} (+{added}/-{removed} lines)", op.display_path));
                }
                PatchOpKind::Delete => {
                    let lines = String::from_utf8_lossy(op.backup.as_deref().unwrap_or_default())
                        .lines()
                        .count();
                    summary.push(format!("deleted {} (-{lines} lines)", op.display_path));
                }
                PatchOpKind::Move => {
                    summary.push(format!(
                        "moved {} -> {}",
                        op.display_path,
                        op.display_new_path.as_deref().unwrap_or("?")
                    ));
                }
            }
        }
        Ok(summary.join("\n"))
    }
}

fn parse_edits(
    entry: &serde_json::Map<String, Value>,
    index: usize,
    op_desc: &str,
    payload_bytes: &mut usize,
) -> Result<Vec<EditSpec>, String> {
    let Some(raw_edits) = entry.get("edits").and_then(Value::as_array) else {
        return Err(format!("{op_desc}: `edits` array is required for update"));
    };
    if raw_edits.is_empty() {
        return Err(format!("{op_desc}: `edits` must contain at least one edit"));
    }
    let mut edits = Vec::with_capacity(raw_edits.len());
    for (edit_index, raw_edit) in raw_edits.iter().enumerate() {
        let Some(edit) = raw_edit.as_object() else {
            return Err(format!("{op_desc}: edits[{edit_index}] must be an object"));
        };
        let Some(old_string) = edit.get("old_string").and_then(Value::as_str) else {
            return Err(format!("{op_desc}: edits[{edit_index}].old_string is required"));
        };
        let Some(new_string) = edit.get("new_string").and_then(Value::as_str) else {
            return Err(format!("{op_desc}: edits[{edit_index}].new_string is required"));
        };
        let replace_all = match edit.get("replace_all") {
            None | Some(Value::Null) => false,
            Some(Value::Bool(value)) => *value,
            Some(_) => return Err(format!("{op_desc}: edits[{edit_index}].replace_all must be a boolean")),
        };
        *payload_bytes = add_payload(*payload_bytes, old_string.len() + new_string.len(), index)?;
        edits.push(EditSpec {
            old_string: old_string.to_owned(),
            new_string: new_string.to_owned(),
            replace_all,
        });
    }
    Ok(edits)
}

fn add_payload(current: usize, additional: usize, index: usize) -> Result<usize, String> {
    let total = current.saturating_add(additional);
    if total > MAX_PATCH_PAYLOAD_BYTES {
        return Err(format!(
            "operation[{index}]: patch payload exceeds the {MAX_PATCH_PAYLOAD_BYTES}-byte limit"
        ));
    }
    Ok(total)
}

fn temp_path_for(target: &Path, index: usize) -> PathBuf {
    let file_name = target
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| "file".to_owned());
    target.with_file_name(format!(".{file_name}.tmp.{}.{index}", std::process::id()))
}

fn cleanup_temps(temps: &[Option<PathBuf>]) {
    for tmp in temps.iter().flatten() {
        if tmp.exists() {
            let _ = fs::remove_file(tmp);
        }
    }
}

fn rollback_applied(planned: &[PlannedOp], applied: &[usize]) -> Vec<(usize, RollbackOutcome)> {
    let mut outcomes = Vec::new();
    for &slot in applied.iter().rev() {
        let op = &planned[slot];
        let result = match op.kind {
            PatchOpKind::Add => fs::remove_file(&op.src),
            PatchOpKind::Update | PatchOpKind::Delete => {
                if let Some(parent) = op.src.parent().filter(|parent| !parent.exists()) {
                    let _ = fs::create_dir_all(parent);
                }
                fs::write(&op.src, op.backup.as_deref().unwrap_or_default())
            }
            PatchOpKind::Move => {
                let dst = op.dst.as_ref().expect("move destination present");
                match fs::rename(dst, &op.src) {
                    Ok(()) => Ok(()),
                    Err(_) => {
                        let restore = fs::write(&op.src, op.backup.as_deref().unwrap_or_default());
                        if restore.is_ok() {
                            let _ = fs::remove_file(dst);
                        }
                        restore
                    }
                }
            }
        };
        outcomes.push((
            slot,
            match result {
                Ok(()) => RollbackOutcome::Ok,
                Err(_) => RollbackOutcome::Failed,
            },
        ));
    }
    outcomes
}

enum RollbackOutcome {
    Ok,
    Failed,
}

impl RollbackOutcome {
    fn as_str(&self) -> &'static str {
        match self {
            Self::Ok => "true",
            Self::Failed => "false (manual cleanup may be needed)",
        }
    }
}

fn line_diff_counts(old: &str, new: &str) -> (usize, usize) {
    let old_lines: Vec<&str> = old.lines().collect();
    let new_lines: Vec<&str> = new.lines().collect();
    let mut prefix = 0;
    while prefix < old_lines.len() && prefix < new_lines.len() && old_lines[prefix] == new_lines[prefix] {
        prefix += 1;
    }
    let mut suffix = 0;
    while suffix < old_lines.len() - prefix
        && suffix < new_lines.len() - prefix
        && old_lines[old_lines.len() - 1 - suffix] == new_lines[new_lines.len() - 1 - suffix]
    {
        suffix += 1;
    }
    (new_lines.len() - prefix - suffix, old_lines.len() - prefix - suffix)
}

#[async_trait]
impl Tool for ApplyPatchTool {
    fn name(&self) -> &str {
        APPLY_PATCH_TOOL_NAME
    }

    fn description(&self) -> &str {
        "Apply a structured multi-file patch in one call: add, update, delete, or move files.\n\n\
         Usage:\n\
         - `operations` is an ordered list (1-20 items); every operation has `op` and `path` \
         (absolute or workspace-relative).\n\
         - add: requires `content`; fails if the target already exists.\n\
         - update: requires `edits` ([{old_string, new_string, replace_all?}]); each edit is an \
         exact-match replacement with EOL normalization, applied in order. You must Read the file first.\n\
         - delete: removes a regular file; you must Read the file first.\n\
         - move: requires `new_path`; destination must not exist; you must Read the source first.\n\
         - Validation is all-or-nothing: any invalid operation rejects the whole patch with no files changed.\n\
         - Commit writes temp files then applies operations in order; on a failure it rolls back already-applied \
         operations where possible and reports each operation's status (cross-file atomicity is best effort).\n\
         - All paths are confined to the workspace plus the configured write allow-list; total payload limit is 200 KB.\n\
         - Prefer Edit for a single-file change; use ApplyPatch for multi-file or add/delete/move batches."
    }

    fn input_schema(&self) -> JsonSchema {
        json!({
            "type": "object",
            "properties": {
                "operations": {
                    "type": "array",
                    "description": "Ordered patch operations (1-20).",
                    "minItems": 1,
                    "maxItems": MAX_PATCH_OPERATIONS,
                    "items": {
                        "type": "object",
                        "properties": {
                            "op": {
                                "type": "string",
                                "enum": ["add", "update", "delete", "move"],
                                "description": "Operation type."
                            },
                            "path": {
                                "type": "string",
                                "description": "Absolute path, or path relative to the workspace."
                            },
                            "new_path": {
                                "type": "string",
                                "description": "Destination path for op=move (must not exist)."
                            },
                            "content": {
                                "type": "string",
                                "description": "Full file content for op=add."
                            },
                            "edits": {
                                "type": "array",
                                "description": "Exact-match replacements for op=update, applied in order.",
                                "minItems": 1,
                                "items": {
                                    "type": "object",
                                    "properties": {
                                        "old_string": { "type": "string" },
                                        "new_string": { "type": "string" },
                                        "replace_all": { "type": "boolean" }
                                    },
                                    "required": ["old_string", "new_string"]
                                }
                            }
                        },
                        "required": ["op", "path"]
                    }
                }
            },
            "required": ["operations"]
        })
    }

    fn is_concurrency_safe(&self, _input: &Value) -> bool {
        false
    }

    async fn execute(&self, input: Value) -> ToolResult {
        let planned = match self.plan(&input) {
            Ok(planned) => planned,
            Err(error) => {
                return ToolResult {
                    content: format!("ApplyPatch failed (no files were changed): {error}"),
                    is_error: true,
                };
            }
        };
        match self.execute_plan(&planned) {
            Ok(mut summary) => {
                let targets: Vec<PathBuf> = planned
                    .iter()
                    .filter_map(|op| match op.kind {
                        PatchOpKind::Add | PatchOpKind::Update => Some(op.src.clone()),
                        PatchOpKind::Move => op.dst.clone(),
                        PatchOpKind::Delete => None,
                    })
                    .collect();
                for target in targets {
                    summary = crate::lsp::append_edit_diagnostics(&self.edit_diagnostics, &target, summary).await;
                }
                ToolResult {
                    content: summary,
                    is_error: false,
                }
            }
            Err(error) => ToolResult {
                content: format!("ApplyPatch failed: {error}"),
                is_error: true,
            },
        }
    }

    fn max_result_size(&self) -> usize {
        20_000
    }

    fn category(&self) -> ToolCategory {
        ToolCategory::Edit
    }

    fn describe(&self, input: &Value) -> String {
        let Some(operations) = input.get("operations").and_then(Value::as_array) else {
            return "Apply patch".to_owned();
        };
        let mut add = 0;
        let mut update = 0;
        let mut delete = 0;
        let mut move_count = 0;
        for operation in operations {
            match operation.get("op").and_then(Value::as_str) {
                Some("add") => add += 1,
                Some("update") => update += 1,
                Some("delete") => delete += 1,
                Some("move") => move_count += 1,
                _ => {}
            }
        }
        let mut parts = Vec::new();
        if add > 0 {
            parts.push(format!("add {add}"));
        }
        if update > 0 {
            parts.push(format!("update {update}"));
        }
        if delete > 0 {
            parts.push(format!("delete {delete}"));
        }
        if move_count > 0 {
            parts.push(format!("move {move_count}"));
        }
        if parts.is_empty() {
            format!("Apply patch: {} operation(s)", operations.len())
        } else {
            format!("Apply patch: {} file(s) ({})", operations.len(), parts.join(", "))
        }
    }
}

#[cfg(test)]
#[path = "apply_patch_test.rs"]
mod apply_patch_test;
