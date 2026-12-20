//! Plan submission resolution and approval context (REQ-048 phase A).
//!
//! `ExitPlanMode` submits a plan for user approval. The plan text comes from
//! (in priority order):
//!   1. the tool input `plan` string;
//!   2. a file named by `plan_path`, confined to the configured plan directory;
//!   3. the session plan file `{plan_directory}/{session_id}.md`.

use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use serde_json::Value;

use aion_protocol::PlanApprovalManager;

use crate::plan::file::{plan_file_path, read_plan};

/// Maximum accepted plan length in characters.
pub(crate) const MAX_PLAN_CHARS: usize = 100_000;
/// Maximum accepted rejection feedback length in characters.
pub(crate) use aion_protocol::MAX_PLAN_FEEDBACK_CHARS;

/// Engine-side context needed to resolve and await a plan submission.
pub(crate) struct PlanSubmitContext {
    pub manager: Arc<PlanApprovalManager>,
    pub workspace: PathBuf,
    pub plan_directory: PathBuf,
    pub session_id: Option<String>,
    pub plan_active: Arc<AtomicBool>,
}

/// Resolved plan text plus the file it came from (when file-backed).
#[derive(Debug)]
pub(crate) struct ResolvedPlan {
    pub plan: String,
    pub plan_path: Option<String>,
}

/// Resolve the plan text for an `ExitPlanMode` call.
pub(crate) fn resolve_plan(input: &Value, ctx: &PlanSubmitContext) -> Result<ResolvedPlan, String> {
    if let Some(raw_plan) = input.get("plan") {
        match raw_plan {
            Value::Null => {}
            Value::String(text) => {
                let trimmed = text.trim();
                if !trimmed.is_empty() {
                    ensure_plan_len(trimmed, "plan")?;
                    return Ok(ResolvedPlan {
                        plan: trimmed.to_owned(),
                        plan_path: None,
                    });
                }
            }
            _ => return Err("`plan` must be a string".to_owned()),
        }
    }

    if let Some(raw_path) = input.get("plan_path") {
        match raw_path {
            Value::Null => {}
            Value::String(path_text) => {
                let trimmed = path_text.trim();
                if !trimmed.is_empty() {
                    let resolved = resolve_plan_path(ctx, trimmed)?;
                    let display = resolved.display().to_string();
                    let content = read_plan(&resolved)
                        .map_err(|e| format!("failed to read plan_path {display}: {e}"))?
                        .ok_or_else(|| format!("plan_path not found: {display}"))?;
                    let plan = content.trim();
                    if plan.is_empty() {
                        return Err(format!("plan file is empty: {display}"));
                    }
                    ensure_plan_len(plan, "plan file")?;
                    return Ok(ResolvedPlan {
                        plan: plan.to_owned(),
                        plan_path: Some(display),
                    });
                }
            }
            _ => return Err("`plan_path` must be a string".to_owned()),
        }
    }

    if let Some(session_id) = ctx.session_id.as_deref().map(str::trim).filter(|id| !id.is_empty()) {
        let path = plan_file_path(&ctx.plan_directory, session_id);
        if let Some(content) =
            read_plan(&path).map_err(|e| format!("failed to read plan file {}: {e}", path.display()))?
        {
            let plan = content.trim();
            if !plan.is_empty() {
                ensure_plan_len(plan, "plan file")?;
                return Ok(ResolvedPlan {
                    plan: plan.to_owned(),
                    plan_path: Some(path.display().to_string()),
                });
            }
        }
    }

    Err("ExitPlanMode requires the plan text in `plan` (or a readable plan file via `plan_path`).".to_owned())
}

fn ensure_plan_len(plan: &str, label: &str) -> Result<(), String> {
    let chars = plan.chars().count();
    if chars > MAX_PLAN_CHARS {
        return Err(format!(
            "{label} exceeds the {MAX_PLAN_CHARS}-character limit ({chars} characters)"
        ));
    }
    Ok(())
}

/// Resolve `plan_path` confined to the configured plan directory.
///
/// Accepts an absolute path, a workspace-relative path (e.g.
/// `.aionrs/plans/plan.md`), or a path relative to the plan directory.
fn resolve_plan_path(ctx: &PlanSubmitContext, raw: &str) -> Result<PathBuf, String> {
    let raw_path = Path::new(raw);
    if raw_path
        .components()
        .any(|component| matches!(component, Component::ParentDir))
    {
        return Err(format!("plan_path must not contain '..' segments: {raw}"));
    }

    let workspace = canonical(ctx.workspace.as_path())?;
    let plan_root = canonical(ctx.plan_directory.as_path())?;
    if !plan_root.starts_with(&workspace) {
        return Err(format!(
            "configured plan directory {} is outside the workspace {}",
            plan_root.display(),
            workspace.display()
        ));
    }

    let mut candidates: Vec<PathBuf> = Vec::new();
    if raw_path.is_absolute() {
        candidates.push(raw_path.to_path_buf());
    } else {
        candidates.push(workspace.join(raw_path));
        candidates.push(plan_root.join(raw_path));
    }

    let mut existing_outside = false;
    for candidate in candidates {
        let resolved = canonical(&candidate)?;
        if resolved.starts_with(&plan_root) {
            if resolved.is_file() {
                return Ok(resolved);
            }
            continue;
        }
        if resolved.exists() {
            existing_outside = true;
        }
    }

    if existing_outside {
        return Err(format!(
            "plan_path must resolve inside the plan directory {}: {raw}",
            plan_root.display()
        ));
    }
    Err(format!(
        "plan_path not found: {raw} (must be a file inside the plan directory {})",
        plan_root.display()
    ))
}

fn canonical(path: &Path) -> Result<PathBuf, String> {
    canonical_existing_prefix(path).map_err(|e| format!("Failed to resolve {}: {e}", path.display()))
}

/// Canonicalise the deepest existing ancestor and append the non-existing tail.
fn canonical_existing_prefix(path: &Path) -> std::io::Result<PathBuf> {
    let mut existing = path;
    let mut tail: Vec<&std::ffi::OsStr> = Vec::new();
    while !existing.exists() {
        let Some(name) = existing.file_name() else {
            break;
        };
        tail.push(name);
        match existing.parent() {
            Some(parent) => existing = parent,
            None => break,
        }
    }
    let mut resolved = std::fs::canonicalize(existing)?;
    for name in tail.into_iter().rev() {
        resolved.push(name);
    }
    Ok(resolved)
}

/// Trim and bound rejection feedback to `MAX_PLAN_FEEDBACK_CHARS` characters.
pub(crate) fn normalize_feedback(feedback: Option<String>) -> String {
    let Some(raw) = feedback else {
        return String::new();
    };
    let trimmed = raw.trim();
    if trimmed.chars().count() <= MAX_PLAN_FEEDBACK_CHARS {
        return trimmed.to_owned();
    }
    trimmed.chars().take(MAX_PLAN_FEEDBACK_CHARS).collect()
}

#[cfg(test)]
#[path = "approval_test.rs"]
mod approval_test;
