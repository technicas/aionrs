use std::fs;
use std::path::Path;
use std::sync::{Arc, RwLock};

use serde_json::{Value, json};
use tempfile::TempDir;

use aion_config::file_cache::FileCacheConfig;
use aion_protocol::events::ToolCategory;
use aion_types::tool::ToolResult;

use super::*;
use crate::Tool;
use crate::file_cache::FileStateCache;
use crate::read::ReadTool;

fn make_cache() -> Arc<RwLock<FileStateCache>> {
    let config = FileCacheConfig {
        max_entries: 100,
        max_size_bytes: 25 * 1024 * 1024,
        enabled: true,
    };
    Arc::new(RwLock::new(FileStateCache::new(&config)))
}

fn make_tool(cache: &Arc<RwLock<FileStateCache>>, workspace: &Path) -> ApplyPatchTool {
    ApplyPatchTool::new_with_policy(Some(cache.clone()), workspace.to_path_buf(), Vec::new())
}

async fn read_into_cache(cache: &Arc<RwLock<FileStateCache>>, path: &Path) -> ToolResult {
    let reader = ReadTool::new(Some(cache.clone()));
    let result = reader.execute(json!({ "file_path": path.to_str().unwrap() })).await;
    assert!(!result.is_error, "read failed: {}", result.content);
    result
}

fn write_file(path: &Path, content: &[u8]) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(path, content).unwrap();
}

fn text(path: &Path) -> String {
    fs::read_to_string(path).unwrap()
}

async fn run(tool: &ApplyPatchTool, patch: Value) -> ToolResult {
    tool.execute(patch).await
}

#[tokio::test]
async fn applies_add_update_delete_move_in_one_patch_and_syncs_cache() {
    let workspace = TempDir::new().unwrap();
    let cache = make_cache();
    let a = workspace.path().join("a.txt");
    let delete_path = workspace.path().join("delete.txt");
    let move_src = workspace.path().join("move_src.txt");
    write_file(&a, b"one\ntwo\nthree\n");
    write_file(&delete_path, b"gone\n");
    write_file(&move_src, b"moving\n");
    read_into_cache(&cache, &a).await;
    read_into_cache(&cache, &delete_path).await;
    read_into_cache(&cache, &move_src).await;
    let tool = make_tool(&cache, workspace.path());

    let patch = json!({
        "operations": [
            { "op": "add", "path": "nested/new_file.txt", "content": "brand new\nsecond line\n" },
            {
                "op": "update",
                "path": a.to_str().unwrap(),
                "edits": [{ "old_string": "two", "new_string": "TWO" }]
            },
            { "op": "delete", "path": delete_path.to_str().unwrap() },
            { "op": "move", "path": move_src.to_str().unwrap(), "new_path": "moved/moved.txt" }
        ]
    });

    let result = run(&tool, patch).await;
    assert!(!result.is_error, "{}", result.content);
    let new_file = workspace.path().join("nested/new_file.txt");
    assert_eq!(text(&new_file), "brand new\nsecond line\n");
    assert_eq!(text(&a), "one\nTWO\nthree\n");
    assert!(!delete_path.exists());
    let moved = workspace.path().join("moved/moved.txt");
    assert_eq!(text(&moved), "moving\n");
    assert!(!move_src.exists());
    assert!(
        result.content.contains("Patch applied: 4 operation(s)"),
        "{}",
        result.content
    );
    assert!(
        result.content.contains("added nested/new_file.txt"),
        "{}",
        result.content
    );
    assert!(result.content.contains("updated"), "{}", result.content);
    assert!(result.content.contains("deleted"), "{}", result.content);
    assert!(result.content.contains("moved"), "{}", result.content);

    let mut guard = cache.write().unwrap();
    assert!(guard.get(&delete_path).is_none(), "deleted file must leave cache");
    assert!(guard.get(&move_src).is_none(), "moved source must leave cache");
    assert!(guard.get(&moved).is_some(), "move destination must be cached");
    assert!(guard.get(&new_file).is_some(), "added file must be cached");
    assert!(guard.get(&a).is_some(), "updated file stays cached");
}

#[tokio::test]
async fn update_uses_eol_normalization_and_replace_all_across_multiple_edits() {
    let workspace = TempDir::new().unwrap();
    let cache = make_cache();
    let file = workspace.path().join("crlf.txt");
    write_file(&file, b"alpha\r\nbeta\r\nbeta\r\n");
    read_into_cache(&cache, &file).await;
    let tool = make_tool(&cache, workspace.path());

    let patch = json!({
        "operations": [{
            "op": "update",
            "path": file.to_str().unwrap(),
            "edits": [
                { "old_string": "beta", "new_string": "gamma", "replace_all": true },
                { "old_string": "alpha\ngamma", "new_string": "ALPHA\nGAMMA" }
            ]
        }]
    });
    let result = run(&tool, patch).await;
    assert!(!result.is_error, "{}", result.content);
    assert_eq!(text(&file), "ALPHA\r\nGAMMA\r\ngamma\r\n");
}

#[tokio::test]
async fn validation_failure_leaves_zero_changes() {
    let workspace = TempDir::new().unwrap();
    let cache = make_cache();
    let existing = workspace.path().join("existing.txt");
    write_file(&existing, b"original\n");
    read_into_cache(&cache, &existing).await;
    let tool = make_tool(&cache, workspace.path());

    let patch = json!({
        "operations": [
            { "op": "add", "path": "should_not_exist.txt", "content": "x" },
            {
                "op": "update",
                "path": existing.to_str().unwrap(),
                "edits": [{ "old_string": "missing", "new_string": "y" }]
            }
        ]
    });
    let result = run(&tool, patch).await;
    assert!(result.is_error);
    assert!(result.content.contains("no files were changed"), "{}", result.content);
    assert!(result.content.contains("old_string not found"), "{}", result.content);
    assert!(!workspace.path().join("should_not_exist.txt").exists());
    assert_eq!(text(&existing), "original\n");
}

#[tokio::test]
async fn add_rejects_existing_file_without_overwriting() {
    let workspace = TempDir::new().unwrap();
    let cache = make_cache();
    let file = workspace.path().join("exists.txt");
    write_file(&file, b"keep me\n");
    let tool = make_tool(&cache, workspace.path());

    let result = run(
        &tool,
        json!({"operations": [{"op": "add", "path": file.to_str().unwrap(), "content": "overwrite"}]}),
    )
    .await;
    assert!(result.is_error);
    assert!(result.content.contains("already exists"), "{}", result.content);
    assert_eq!(text(&file), "keep me\n");
}

#[tokio::test]
async fn update_delete_move_require_read_first() {
    let workspace = TempDir::new().unwrap();
    let cache = make_cache();
    let file = workspace.path().join("unread.txt");
    write_file(&file, b"content\n");
    let move_src = workspace.path().join("move_unread.txt");
    write_file(&move_src, b"move me\n");
    let tool = make_tool(&cache, workspace.path());

    for patch in [
        json!({"operations": [{"op": "update", "path": file.to_str().unwrap(), "edits": [{"old_string": "content", "new_string": "changed"}]}]}),
        json!({"operations": [{"op": "delete", "path": file.to_str().unwrap()}]}),
        json!({"operations": [{"op": "move", "path": move_src.to_str().unwrap(), "new_path": "moved.txt"}]}),
    ] {
        let result = run(&tool, patch).await;
        assert!(result.is_error, "{}", result.content);
        assert!(result.content.contains("must Read"), "{}", result.content);
    }
    assert_eq!(text(&file), "content\n");
    assert!(move_src.exists());
    assert!(!workspace.path().join("moved.txt").exists());
}

#[tokio::test]
async fn update_rejects_stale_file_modified_after_read() {
    let workspace = TempDir::new().unwrap();
    let cache = make_cache();
    let file = workspace.path().join("stale.txt");
    write_file(&file, b"v1\n");
    read_into_cache(&cache, &file).await;
    std::thread::sleep(std::time::Duration::from_millis(30));
    write_file(&file, b"v2 external\n");
    let tool = make_tool(&cache, workspace.path());

    let result = run(
        &tool,
        json!({"operations": [{"op": "update", "path": file.to_str().unwrap(), "edits": [{"old_string": "v2", "new_string": "v3"}]}]}),
    )
    .await;
    assert!(result.is_error);
    assert!(result.content.contains("modified externally"), "{}", result.content);
    assert_eq!(text(&file), "v2 external\n");
}

#[tokio::test]
async fn paths_outside_workspace_are_rejected_including_move_destinations() {
    let workspace = TempDir::new().unwrap();
    let outside = TempDir::new().unwrap();
    let cache = make_cache();
    let src = workspace.path().join("src.txt");
    write_file(&src, b"src\n");
    read_into_cache(&cache, &src).await;
    let outside_new = outside.path().join("new.txt");
    let outside_move = outside.path().join("moved.txt");
    let tool = make_tool(&cache, workspace.path());

    let add_outside = run(
        &tool,
        json!({"operations": [{"op": "add", "path": outside_new.to_str().unwrap(), "content": "bad"}]}),
    )
    .await;
    assert!(add_outside.is_error);
    assert!(
        add_outside.content.contains("Refusing to access"),
        "{}",
        add_outside.content
    );
    assert!(!outside_new.exists());

    let move_outside = run(
        &tool,
        json!({"operations": [{"op": "move", "path": src.to_str().unwrap(), "new_path": outside_move.to_str().unwrap()}]}),
    )
    .await;
    assert!(move_outside.is_error);
    assert!(
        move_outside.content.contains("Refusing to access"),
        "{}",
        move_outside.content
    );
    assert!(src.exists());
    assert!(!outside_move.exists());
}

#[tokio::test]
async fn duplicate_target_paths_are_rejected() {
    let workspace = TempDir::new().unwrap();
    let cache = make_cache();
    let file = workspace.path().join("dup.txt");
    write_file(&file, b"one\ntwo\n");
    read_into_cache(&cache, &file).await;
    let tool = make_tool(&cache, workspace.path());

    let result = run(
        &tool,
        json!({"operations": [
            {"op": "update", "path": file.to_str().unwrap(), "edits": [{"old_string": "one", "new_string": "ONE"}]},
            {"op": "delete", "path": file.to_str().unwrap()}
        ]}),
    )
    .await;
    assert!(result.is_error);
    assert!(result.content.contains("duplicate target path"), "{}", result.content);
    assert_eq!(text(&file), "one\ntwo\n");
}

#[tokio::test]
async fn move_rejects_existing_destination_and_same_path() {
    let workspace = TempDir::new().unwrap();
    let cache = make_cache();
    let src = workspace.path().join("src.txt");
    let dst = workspace.path().join("dst.txt");
    write_file(&src, b"src\n");
    write_file(&dst, b"dst\n");
    read_into_cache(&cache, &src).await;
    let tool = make_tool(&cache, workspace.path());

    let existing = run(
        &tool,
        json!({"operations": [{"op": "move", "path": src.to_str().unwrap(), "new_path": dst.to_str().unwrap()}]}),
    )
    .await;
    assert!(existing.is_error);
    assert!(existing.content.contains("already exists"), "{}", existing.content);

    let same = run(
        &tool,
        json!({"operations": [{"op": "move", "path": src.to_str().unwrap(), "new_path": src.to_str().unwrap()}]}),
    )
    .await;
    assert!(same.is_error);
    assert!(same.content.contains("same path"), "{}", same.content);
    assert_eq!(text(&src), "src\n");
    assert_eq!(text(&dst), "dst\n");
}

#[tokio::test]
async fn enforces_operation_count_and_payload_limits() {
    let workspace = TempDir::new().unwrap();
    let cache = make_cache();
    let tool = make_tool(&cache, workspace.path());

    let too_many: Vec<Value> = (0..=MAX_PATCH_OPERATIONS)
        .map(|i| json!({"op": "add", "path": format!("f{i}.txt"), "content": "x"}))
        .collect();
    let result = run(&tool, json!({"operations": too_many})).await;
    assert!(result.is_error);
    assert!(result.content.contains("maximum is 20"), "{}", result.content);

    let huge = "x".repeat(MAX_PATCH_PAYLOAD_BYTES + 1);
    let result = run(
        &tool,
        json!({"operations": [{"op": "add", "path": "huge.txt", "content": huge}]}),
    )
    .await;
    assert!(result.is_error);
    assert!(result.content.contains("payload exceeds"), "{}", result.content);
    assert!(!workspace.path().join("huge.txt").exists());
}

#[tokio::test]
async fn rejects_malformed_operations() {
    let workspace = TempDir::new().unwrap();
    let cache = make_cache();
    let tool = make_tool(&cache, workspace.path());

    let cases = [
        json!({}),
        json!({"operations": []}),
        json!({"operations": ["not-an-object"]}),
        json!({"operations": [{"op": "rename", "path": "a.txt"}]}),
        json!({"operations": [{"op": "add", "path": "a.txt"}]}),
        json!({"operations": [{"op": "update", "path": "a.txt"}]}),
        json!({"operations": [{"op": "update", "path": "a.txt", "edits": []}]}),
        json!({"operations": [{"op": "update", "path": "a.txt", "edits": [{"old_string": "a"}]}]}),
        json!({"operations": [{"op": "move", "path": "a.txt"}]}),
        json!({"operations": [{"op": "delete", "path": ""}]}),
    ];
    for case in cases {
        let result = run(&tool, case.clone()).await;
        assert!(result.is_error, "case {case} should fail");
    }
}

#[tokio::test]
async fn commit_failure_rolls_back_applied_operations() {
    let workspace = TempDir::new().unwrap();
    let cache = make_cache();
    let added = workspace.path().join("added.txt");
    // Target a directory so the second commit fails after the first op applied.
    let blocked = workspace.path().join("blocked");
    fs::create_dir_all(&blocked).unwrap();
    let tool = make_tool(&cache, workspace.path());

    let planned = vec![
        PlannedOp {
            index: 0,
            kind: PatchOpKind::Add,
            display_path: "added.txt".into(),
            display_new_path: None,
            src: added.clone(),
            dst: None,
            write_bytes: Some(b"new\n".to_vec()),
            backup: None,
        },
        PlannedOp {
            index: 1,
            kind: PatchOpKind::Update,
            display_path: "blocked".into(),
            display_new_path: None,
            src: blocked.clone(),
            dst: None,
            write_bytes: Some(b"nope\n".to_vec()),
            backup: Some(b"orig\n".to_vec()),
        },
    ];

    let error = tool.execute_plan(&planned).unwrap_err();
    assert!(error.contains("commit failed"), "{error}");
    assert!(error.contains("rolled_back=true"), "{error}");
    assert!(error.contains("operation[1] (update)"), "{error}");
    assert!(!added.exists(), "applied add must be rolled back");
    assert!(blocked.is_dir());
}

#[test]
fn metadata_and_describe() {
    let workspace = TempDir::new().unwrap();
    let cache = make_cache();
    let tool = make_tool(&cache, workspace.path());
    assert_eq!(tool.name(), "ApplyPatch");
    assert_eq!(tool.category(), ToolCategory::Edit);
    assert!(!tool.is_concurrency_safe(&json!({})));
    assert!(!tool.is_deferred());
    assert_eq!(tool.max_result_size(), 20_000);
    assert_eq!(tool.describe(&json!({})), "Apply patch");
    assert_eq!(
        tool.describe(&json!({"operations": [
            {"op": "add", "path": "a", "content": ""},
            {"op": "update", "path": "b", "edits": [{"old_string": "x", "new_string": "y"}]},
            {"op": "delete", "path": "c"},
            {"op": "move", "path": "d", "new_path": "e"}
        ]})),
        "Apply patch: 4 file(s) (add 1, update 1, delete 1, move 1)"
    );
}

#[test]
fn line_diff_counts_trims_common_prefix_and_suffix() {
    assert_eq!(line_diff_counts("a\nb\nc\n", "a\nB\nc\n"), (1, 1));
    assert_eq!(line_diff_counts("", "x\ny\n"), (2, 0));
    assert_eq!(line_diff_counts("x\n", ""), (0, 1));
    assert_eq!(line_diff_counts("same\n", "same\n"), (0, 0));
}
