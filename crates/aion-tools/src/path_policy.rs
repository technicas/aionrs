//! Write-path boundary for the file-editing tools.
//!
//! `Write` and `Edit` may only touch paths inside the session workspace, plus
//! any extra roots the user explicitly allowed. Targets are lexically
//! normalised first (`..` cannot escape) and then resolved through the deepest
//! existing ancestor so symlinks are followed before the containment check.

use std::path::{Component, Path, PathBuf};

/// Resolve `target` against `workspace` and reject it when it lands outside
/// the workspace and outside every `allowed_root`.
///
/// Returns the absolute, symlink-resolved path to act on.
pub(crate) fn resolve_write_target(
    workspace: &Path,
    allowed_roots: &[PathBuf],
    target: &Path,
) -> Result<PathBuf, String> {
    let workspace_root = canonical_existing_prefix(workspace)
        .map_err(|e| format!("Failed to resolve workspace root {}: {e}", workspace.display()))?;
    let absolute = if target.is_absolute() {
        lexical_normalize(target)
    } else {
        lexical_normalize(&workspace_root.join(target))
    };
    let resolved = canonical_existing_prefix(&absolute)
        .map_err(|e| format!("Failed to resolve target path {}: {e}", absolute.display()))?;

    if resolved.starts_with(&workspace_root) {
        return Ok(resolved);
    }
    for allowed in allowed_roots {
        let Ok(allowed_root) = canonical_existing_prefix(allowed) else {
            continue;
        };
        if resolved.starts_with(&allowed_root) {
            return Ok(resolved);
        }
    }

    Err(format!(
        "Refusing to access {}: it is outside the workspace {} and not in the configured \
         write allow-list. Use a path inside the workspace, or add the root to \
         [tools] write_allow_paths in the user-level config.",
        resolved.display(),
        workspace_root.display()
    ))
}

/// Remove `.` and `..` components without touching the filesystem.
fn lexical_normalize(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => match out.components().next_back() {
                Some(Component::Normal(_)) => {
                    out.pop();
                }
                _ => out.push(component),
            },
            Component::Prefix(_) | Component::RootDir | Component::Normal(_) => out.push(component),
        }
    }
    out
}

/// Canonicalise the deepest existing ancestor, then append the non-existing
/// tail. This follows symlinks in the part that exists without requiring the
/// target itself to exist (Write creates new files).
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

#[cfg(test)]
#[path = "path_policy_test.rs"]
mod path_policy_test;
