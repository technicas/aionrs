use std::fs;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use serde_json::json;
use tempfile::TempDir;

use super::*;

fn make_ctx(workspace: &std::path::Path, session_id: Option<&str>, active: bool) -> PlanSubmitContext {
    PlanSubmitContext {
        manager: Arc::new(PlanApprovalManager::new()),
        workspace: workspace.to_path_buf(),
        plan_directory: workspace.join(".aionrs").join("plans"),
        session_id: session_id.map(str::to_owned),
        plan_active: Arc::new(AtomicBool::new(active)),
    }
}

#[test]
fn prefers_plan_text_over_plan_path() {
    let dir = TempDir::new().unwrap();
    let plan_dir = dir.path().join(".aionrs").join("plans");
    fs::create_dir_all(&plan_dir).unwrap();
    fs::write(plan_dir.join("p.md"), "file plan").unwrap();
    let ctx = make_ctx(dir.path(), None, true);

    let resolved = resolve_plan(
        &json!({"plan": "  inline plan  ", "plan_path": ".aionrs/plans/p.md"}),
        &ctx,
    )
    .unwrap();
    assert_eq!(resolved.plan, "inline plan");
    assert_eq!(resolved.plan_path, None);
}

#[test]
fn resolves_plan_path_relative_to_workspace_and_plan_dir() {
    let dir = TempDir::new().unwrap();
    let plan_dir = dir.path().join(".aionrs").join("plans");
    fs::create_dir_all(&plan_dir).unwrap();
    fs::write(plan_dir.join("ws.md"), "workspace-relative plan").unwrap();
    fs::write(plan_dir.join("plain.md"), "plan-dir-relative plan").unwrap();
    let ctx = make_ctx(dir.path(), None, true);

    let ws = resolve_plan(&json!({"plan_path": ".aionrs/plans/ws.md"}), &ctx).unwrap();
    assert_eq!(ws.plan, "workspace-relative plan");
    assert!(ws.plan_path.unwrap().ends_with("ws.md"));

    let plain = resolve_plan(&json!({"plan_path": "plain.md"}), &ctx).unwrap();
    assert_eq!(plain.plan, "plan-dir-relative plan");

    let absolute = resolve_plan(&json!({"plan_path": plan_dir.join("ws.md").to_string_lossy()}), &ctx).unwrap();
    assert_eq!(absolute.plan, "workspace-relative plan");
}

#[test]
fn rejects_plan_path_outside_plan_directory() {
    let dir = TempDir::new().unwrap();
    let plan_dir = dir.path().join(".aionrs").join("plans");
    fs::create_dir_all(&plan_dir).unwrap();
    fs::write(dir.path().join("secret.md"), "secret").unwrap();
    let ctx = make_ctx(dir.path(), None, true);

    let outside_ws = resolve_plan(&json!({"plan_path": "secret.md"}), &ctx).unwrap_err();
    assert!(outside_ws.contains("inside the plan directory"), "{outside_ws}");

    let absolute = resolve_plan(
        &json!({"plan_path": dir.path().join("secret.md").to_string_lossy()}),
        &ctx,
    );
    assert!(absolute.is_err());

    let traversal = resolve_plan(&json!({"plan_path": ".aionrs/plans/../../secret.md"}), &ctx).unwrap_err();
    assert!(traversal.contains(".."), "{traversal}");
}

#[test]
fn resolves_session_plan_file_fallback() {
    let dir = TempDir::new().unwrap();
    let plan_dir = dir.path().join(".aionrs").join("plans");
    fs::create_dir_all(&plan_dir).unwrap();
    fs::write(plan_dir.join("session-1.md"), "session plan body").unwrap();
    let ctx = make_ctx(dir.path(), Some("session-1"), true);

    let resolved = resolve_plan(&json!({}), &ctx).unwrap();
    assert_eq!(resolved.plan, "session plan body");
    assert!(resolved.plan_path.unwrap().ends_with("session-1.md"));
}

#[test]
fn missing_or_empty_plan_fails() {
    let dir = TempDir::new().unwrap();
    let ctx = make_ctx(dir.path(), None, true);

    let missing = resolve_plan(&json!({}), &ctx).unwrap_err();
    assert!(missing.contains("requires the plan text"), "{missing}");

    let empty = resolve_plan(&json!({"plan": "   "}), &ctx).unwrap_err();
    assert!(empty.contains("requires the plan text"), "{empty}");

    let bad_type = resolve_plan(&json!({"plan": 5}), &ctx).unwrap_err();
    assert!(bad_type.contains("must be a string"), "{bad_type}");

    let bad_path_type = resolve_plan(&json!({"plan_path": 5}), &ctx).unwrap_err();
    assert!(bad_path_type.contains("must be a string"), "{bad_path_type}");

    let missing_path = resolve_plan(&json!({"plan_path": "missing.md"}), &ctx).unwrap_err();
    assert!(missing_path.contains("plan_path not found"), "{missing_path}");

    let plan_dir = dir.path().join(".aionrs").join("plans");
    fs::create_dir_all(&plan_dir).unwrap();
    fs::write(plan_dir.join("empty.md"), "   ").unwrap();
    let empty_file = resolve_plan(&json!({"plan_path": "empty.md"}), &ctx).unwrap_err();
    assert!(empty_file.contains("empty"), "{empty_file}");
}

#[test]
fn rejects_plan_over_character_limit() {
    let dir = TempDir::new().unwrap();
    let ctx = make_ctx(dir.path(), None, true);
    let too_long = "x".repeat(MAX_PLAN_CHARS + 1);

    let err = resolve_plan(&json!({"plan": too_long}), &ctx).unwrap_err();
    assert!(err.contains("exceeds"), "{err}");
    assert!(err.contains(&MAX_PLAN_CHARS.to_string()), "{err}");
}

#[test]
fn normalizes_and_truncates_feedback() {
    assert_eq!(normalize_feedback(None), "");
    assert_eq!(normalize_feedback(Some("  keep  ".into())), "keep");
    let long = "f".repeat(MAX_PLAN_FEEDBACK_CHARS + 50);
    let normalized = normalize_feedback(Some(long));
    assert_eq!(normalized.chars().count(), MAX_PLAN_FEEDBACK_CHARS);
}

#[test]
fn plan_directory_outside_workspace_is_rejected() {
    let workspace = TempDir::new().unwrap();
    let outside = TempDir::new().unwrap();
    fs::write(outside.path().join("p.md"), "outside").unwrap();
    let mut ctx = make_ctx(workspace.path(), None, true);
    ctx.plan_directory = outside.path().to_path_buf();

    let err = resolve_plan(&json!({"plan_path": "p.md"}), &ctx).unwrap_err();
    assert!(err.contains("outside the workspace"), "{err}");
}
