use super::*;

fn workspace() -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path().join("workspace");
    std::fs::create_dir_all(&ws).unwrap();
    (dir, ws)
}

#[test]
fn relative_target_inside_workspace_is_allowed() {
    let (_tmp, ws) = workspace();
    let root = std::fs::canonicalize(&ws).unwrap();
    let resolved = resolve_write_target(&ws, &[], Path::new("src/main.rs")).unwrap();
    assert_eq!(resolved, root.join("src/main.rs"));
}

#[test]
fn parent_traversal_that_stays_inside_is_allowed() {
    let (_tmp, ws) = workspace();
    std::fs::create_dir_all(ws.join("src")).unwrap();
    let root = std::fs::canonicalize(&ws).unwrap();
    let resolved = resolve_write_target(&ws, &[], Path::new("src/../lib.rs")).unwrap();
    assert_eq!(resolved, root.join("lib.rs"));
}

#[test]
fn parent_traversal_outside_is_rejected() {
    let (_tmp, ws) = workspace();
    let err = resolve_write_target(&ws, &[], Path::new("../outside.txt")).unwrap_err();
    assert!(err.contains("outside the workspace"), "got: {err}");
}

#[test]
fn absolute_path_outside_is_rejected() {
    let (tmp, ws) = workspace();
    let outside = tmp.path().join("outside.txt");
    let err = resolve_write_target(&ws, &[], &outside).unwrap_err();
    assert!(err.contains("outside the workspace"), "got: {err}");
}

#[test]
fn explicitly_allowed_root_permits_an_outside_write() {
    let (tmp, ws) = workspace();
    let allowed = tmp.path().join("shared");
    std::fs::create_dir_all(&allowed).unwrap();
    let allowed_root = std::fs::canonicalize(&allowed).unwrap();
    let target = allowed.join("report.txt");
    let resolved = resolve_write_target(&ws, std::slice::from_ref(&allowed), &target).unwrap();
    assert_eq!(resolved, allowed_root.join("report.txt"));
}

#[test]
fn nonexistent_tail_cannot_smuggle_parent_components() {
    let (_tmp, ws) = workspace();
    let err = resolve_write_target(&ws, &[], Path::new("missing/../../outside.txt")).unwrap_err();
    assert!(err.contains("outside the workspace"), "got: {err}");
}

#[cfg(unix)]
#[test]
fn symlink_out_of_the_workspace_is_rejected() {
    let (tmp, ws) = workspace();
    let outside = tmp.path().join("outside");
    std::fs::create_dir_all(&outside).unwrap();
    std::os::unix::fs::symlink(&outside, ws.join("escape")).unwrap();

    let err = resolve_write_target(&ws, &[], Path::new("escape/pwned.txt")).unwrap_err();
    assert!(err.contains("outside the workspace"), "got: {err}");
}
