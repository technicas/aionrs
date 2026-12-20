use super::*;

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::Path;

    use serde_json::json;
    use tempfile::TempDir;

    use super::*;

    fn setup() -> (TempDir, PathBuf) {
        let tmp = tempfile::tempdir().unwrap();
        let mem_dir = tmp.path().join("memory");
        ensure_memory_dir(&mem_dir).unwrap();
        (tmp, mem_dir)
    }

    fn write_input(name: &str, description: &str, memory_type: &str, content: &str) -> Value {
        json!({
            "action": "write",
            "name": name,
            "description": description,
            "type": memory_type,
            "content": content,
        })
    }

    fn index_text(mem_dir: &Path) -> String {
        fs::read_to_string(mem_dir.join(ENTRYPOINT_NAME)).unwrap_or_default()
    }

    #[tokio::test]
    async fn write_creates_memory_file_and_updates_index() {
        let (_tmp, mem_dir) = setup();
        let tool = MemoryTool::new(mem_dir.clone());

        let result = tool
            .execute(write_input(
                "Release Checklist",
                "Steps required before a release",
                "project",
                "Always run just push before tagging.",
            ))
            .await;

        assert!(!result.is_error, "{}", result.content);
        assert!(
            result.content.contains("project_release_checklist.md"),
            "{}",
            result.content
        );

        let file = mem_dir.join("project_release_checklist.md");
        let raw = fs::read_to_string(&file).unwrap();
        assert!(raw.contains("name: Release Checklist"));
        assert!(raw.contains("description: Steps required before a release"));
        assert!(raw.contains("type: project"));
        assert!(raw.contains("Always run just push before tagging."));

        let index = index_text(&mem_dir);
        assert_eq!(
            index,
            "- [Release Checklist](project_release_checklist.md) \u{2014} Steps required before a release\n"
        );
    }

    #[tokio::test]
    async fn write_read_update_round_trip_replaces_index_line() {
        let (_tmp, mem_dir) = setup();
        let tool = MemoryTool::new(mem_dir.clone());

        let created = tool
            .execute(write_input(
                "User Role",
                "Who the user is",
                "user",
                "Senior Rust engineer.",
            ))
            .await;
        assert!(!created.is_error, "{}", created.content);

        let read = tool
            .execute(json!({ "action": "read", "filename": "user_user_role.md" }))
            .await;
        assert!(!read.is_error, "{}", read.content);
        assert!(read.content.contains("Name: User Role"));
        assert!(read.content.contains("Description: Who the user is"));
        assert!(read.content.contains("Type: user"));
        assert!(read.content.contains("Senior Rust engineer."));

        let updated = tool
            .execute(write_input(
                "User Role",
                "Updated description",
                "user",
                "Staff engineer who prefers concise answers.",
            ))
            .await;
        assert!(!updated.is_error, "{}", updated.content);

        let raw = fs::read_to_string(mem_dir.join("user_user_role.md")).unwrap();
        assert!(raw.contains("Staff engineer who prefers concise answers."));
        assert!(!raw.contains("Senior Rust engineer."));

        let index = index_text(&mem_dir);
        let lines: Vec<&str> = index.lines().collect();
        assert_eq!(lines.len(), 1, "index must keep exactly one line: {index}");
        assert!(lines[0].contains("Updated description"));
        assert!(!index.contains("Who the user is"));
    }

    #[tokio::test]
    async fn write_sanitizes_newlines_in_name_and_description() {
        let (_tmp, mem_dir) = setup();
        let tool = MemoryTool::new(mem_dir.clone());

        let result = tool
            .execute(write_input(
                "Multi\nLine   Name",
                "desc\nwith\tbreaks",
                "feedback",
                "body",
            ))
            .await;
        assert!(!result.is_error, "{}", result.content);

        let index = index_text(&mem_dir);
        assert_eq!(index.lines().count(), 1, "index entry must stay on one line: {index:?}");
        assert!(index.contains("[Multi Line Name](feedback_multi_line_name.md)"));
        assert!(index.contains("desc with breaks"));
    }

    #[tokio::test]
    async fn list_returns_index_and_files() {
        let (_tmp, mem_dir) = setup();
        let tool = MemoryTool::new(mem_dir.clone());

        let empty = tool.execute(json!({ "action": "list" })).await;
        assert!(!empty.is_error, "{}", empty.content);
        assert!(empty.content.contains("(empty)"));
        assert!(empty.content.contains("Memory files (0)"));

        tool.execute(write_input("Alpha", "first memory", "reference", "where to find X"))
            .await;
        tool.execute(write_input("Beta", "second memory", "feedback", "always do Y"))
            .await;

        let listed = tool.execute(json!({ "action": "list" })).await;
        assert!(!listed.is_error, "{}", listed.content);
        assert!(listed.content.contains("reference_alpha.md"));
        assert!(listed.content.contains("feedback_beta.md"));
        assert!(listed.content.contains("first memory"));
        assert!(listed.content.contains("second memory"));
        assert!(listed.content.contains("Memory files (2)"));
    }

    #[tokio::test]
    async fn delete_removes_file_and_index_entry() {
        let (_tmp, mem_dir) = setup();
        let tool = MemoryTool::new(mem_dir.clone());

        tool.execute(write_input("Alpha", "first memory", "reference", "body a"))
            .await;
        tool.execute(write_input("Beta", "second memory", "feedback", "body b"))
            .await;

        let deleted = tool
            .execute(json!({ "action": "delete", "filename": "reference_alpha.md" }))
            .await;
        assert!(!deleted.is_error, "{}", deleted.content);
        assert!(!mem_dir.join("reference_alpha.md").exists());

        let index = index_text(&mem_dir);
        assert!(!index.contains("reference_alpha.md"), "index: {index}");
        assert!(index.contains("feedback_beta.md"), "index: {index}");

        let missing = tool
            .execute(json!({ "action": "delete", "filename": "reference_alpha.md" }))
            .await;
        assert!(missing.is_error);
        assert!(missing.content.contains("not found"), "{}", missing.content);
    }

    #[tokio::test]
    async fn delete_rejects_memory_index_file() {
        let (_tmp, mem_dir) = setup();
        fs::write(mem_dir.join(ENTRYPOINT_NAME), "- [A](a.md) \u{2014} a\n").unwrap();
        let tool = MemoryTool::new(mem_dir.clone());

        let result = tool
            .execute(json!({ "action": "delete", "filename": ENTRYPOINT_NAME }))
            .await;
        assert!(result.is_error, "{}", result.content);
        assert!(mem_dir.join(ENTRYPOINT_NAME).exists());
    }

    #[tokio::test]
    async fn rejects_out_of_bounds_filenames() {
        let (tmp, mem_dir) = setup();
        let tool = MemoryTool::new(mem_dir.clone());
        let outside = tmp.path().join("escape.md");

        for bad in [
            "../escape.md",
            "..\\escape.md",
            outside.to_string_lossy().as_ref(),
            "sub/nested.md",
            "sub\\nested.md",
            "MEMORY",
            "notes.txt",
            "",
        ] {
            for action in ["read", "delete"] {
                let result = tool.execute(json!({ "action": action, "filename": bad })).await;
                assert!(result.is_error, "action={action} filename={bad:?} should be rejected");
            }
        }
        assert!(!outside.exists(), "nothing may be written outside the memory directory");
    }

    #[tokio::test]
    async fn read_missing_file_and_missing_params_are_errors() {
        let (_tmp, mem_dir) = setup();
        let tool = MemoryTool::new(mem_dir);

        let missing_param = tool.execute(json!({ "action": "read" })).await;
        assert!(missing_param.is_error);

        let not_found = tool
            .execute(json!({ "action": "read", "filename": "user_missing.md" }))
            .await;
        assert!(not_found.is_error);
        assert!(not_found.content.contains("not found"), "{}", not_found.content);
    }

    #[tokio::test]
    async fn write_validates_required_fields_and_type() {
        let (_tmp, mem_dir) = setup();
        let tool = MemoryTool::new(mem_dir.clone());

        let no_action = tool.execute(json!({})).await;
        assert!(no_action.is_error);

        let bad_action = tool.execute(json!({ "action": "rename" })).await;
        assert!(bad_action.is_error);
        assert!(bad_action.content.contains("Invalid action"));

        let bad_type = tool.execute(write_input("N", "D", "secret", "body")).await;
        assert!(bad_type.is_error);
        assert!(bad_type.content.contains("Invalid memory type"), "{}", bad_type.content);

        let empty_name = tool.execute(write_input("   ", "D", "user", "body")).await;
        assert!(empty_name.is_error);

        let empty_description = tool.execute(write_input("N", "", "user", "body")).await;
        assert!(empty_description.is_error);

        let empty_content = tool.execute(write_input("N", "D", "user", "  ")).await;
        assert!(empty_content.is_error);

        assert!(
            !mem_dir.join(ENTRYPOINT_NAME).exists(),
            "rejected writes must not touch the index"
        );
    }

    #[tokio::test]
    async fn write_creates_memory_directory_when_missing() {
        let tmp = tempfile::tempdir().unwrap();
        let mem_dir = tmp.path().join("nested").join("memory");
        assert!(!mem_dir.exists());
        let tool = MemoryTool::new(mem_dir.clone());

        let result = tool.execute(write_input("Fresh", "new dir", "project", "hello")).await;
        assert!(!result.is_error, "{}", result.content);
        assert!(mem_dir.is_dir());
        assert!(mem_dir.join("project_fresh.md").is_file());
        assert!(mem_dir.join(ENTRYPOINT_NAME).is_file());
    }

    #[tokio::test]
    async fn list_on_missing_directory_reports_empty_without_creating_it() {
        let tmp = tempfile::tempdir().unwrap();
        let mem_dir = tmp.path().join("absent-memory");
        let tool = MemoryTool::new(mem_dir.clone());

        let result = tool.execute(json!({ "action": "list" })).await;
        assert!(!result.is_error, "{}", result.content);
        assert!(result.content.contains("does not exist"), "{}", result.content);
        assert!(!mem_dir.exists());
    }

    #[tokio::test]
    async fn custom_memory_dir_is_used_instead_of_default_location() {
        let (_tmp, custom_dir) = setup();
        let tool = MemoryTool::new(custom_dir.clone());

        let result = tool
            .execute(write_input("Scoped", "bound dir", "user", "only in custom dir"))
            .await;
        assert!(!result.is_error, "{}", result.content);
        assert!(custom_dir.join("user_scoped.md").is_file());
        assert_eq!(tool.memory_dir(), custom_dir.as_path());
    }

    #[tokio::test]
    async fn tool_metadata_is_stable() {
        let tmp = tempfile::tempdir().unwrap();
        let tool = MemoryTool::new(tmp.path().join("memory"));

        assert_eq!(tool.name(), "Memory");
        assert_eq!(tool.category(), ToolCategory::Edit);
        assert!(!tool.is_concurrency_safe(&json!({ "action": "write" })));
        assert!(tool.is_concurrency_safe(&json!({ "action": "read" })));
        assert!(tool.is_concurrency_safe(&json!({ "action": "list" })));
        assert!(!tool.is_concurrency_safe(&json!({ "action": "delete" })));

        let schema = tool.input_schema();
        assert_eq!(schema["required"], json!(["action"]));
        assert_eq!(schema["properties"]["action"]["enum"], json!(MEMORY_ACTIONS));
        assert_eq!(
            tool.describe(&json!({ "action": "read", "filename": "user_a.md" })),
            "Memory: read user_a.md"
        );
        assert_eq!(
            tool.describe(&write_input("Title", "D", "user", "secret body")),
            "Memory: write Title"
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn symlink_escaping_memory_dir_is_rejected_for_read_write_delete() {
        use std::os::unix::fs::symlink;

        let tmp = tempfile::tempdir().unwrap();
        let mem_dir = tmp.path().join("memory");
        ensure_memory_dir(&mem_dir).unwrap();
        let outside = tmp.path().join("outside.md");
        fs::write(&outside, "outside content").unwrap();

        let link = mem_dir.join("project_escape.md");
        symlink(&outside, &link).unwrap();
        let tool = MemoryTool::new(mem_dir.clone());

        let read = tool
            .execute(json!({ "action": "read", "filename": "project_escape.md" }))
            .await;
        assert!(
            read.is_error,
            "reading through an escaping symlink must fail: {}",
            read.content
        );

        let delete = tool
            .execute(json!({ "action": "delete", "filename": "project_escape.md" }))
            .await;
        assert!(
            delete.is_error,
            "deleting through an escaping symlink must fail: {}",
            delete.content
        );
        assert!(outside.exists());

        // A write whose generated target is a symlink pointing outside must be
        // refused without following the link.
        let write = tool
            .execute(write_input("Escape", "escape attempt", "project", "overwritten"))
            .await;
        assert!(write.is_error, "writing through a symlink must fail: {}", write.content);
        assert_eq!(fs::read_to_string(&outside).unwrap(), "outside content");
    }
}
