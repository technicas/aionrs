use super::*;

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[tokio::test]
    async fn grep_tool_finds_pattern_in_own_source() {
        let tool = GrepTool::new(PathBuf::from(env!("CARGO_MANIFEST_DIR")));
        let input = json!({
            "pattern": "GrepTool",
            "path": env!("CARGO_MANIFEST_DIR")
        });
        let result = tool.execute(input).await;
        assert!(!result.is_error, "grep failed: {}", result.content);
        assert!(result.content.contains("GrepTool"));
    }

    #[tokio::test]
    async fn execute_uses_cwd_for_relative_path() {
        use std::fs;
        let tmp = tempfile::tempdir().unwrap();
        fs::write(tmp.path().join("searchable.txt"), "unique_grep_marker_xyz").unwrap();

        let tool = GrepTool::new(tmp.path().to_path_buf());
        let input = json!({"pattern": "unique_grep_marker_xyz", "path": "."});
        let result = tool.execute(input).await;
        assert!(!result.is_error, "unexpected error: {}", result.content);
        assert!(
            result.content.contains("unique_grep_marker_xyz"),
            "should find pattern, got: {}",
            result.content
        );
    }

    // -- REQ-051 parameter extensions ----------------------------------------

    fn rg_available() -> bool {
        std::process::Command::new("rg")
            .arg("--version")
            .output()
            .map(|output| output.status.success())
            .unwrap_or(false)
    }

    fn write(dir: &std::path::Path, name: &str, content: &str) -> String {
        let path = dir.join(name);
        std::fs::write(&path, content).unwrap();
        path.to_string_lossy().into_owned()
    }

    #[tokio::test]
    async fn default_content_output_is_unchanged() {
        if !rg_available() {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        write(dir.path(), "a.txt", "match one\nmatch two\nother\n");
        let tool = GrepTool::new(dir.path().to_path_buf());

        let result = tool.execute(json!({"pattern": "match"})).await;
        assert!(!result.is_error, "{}", result.content);
        assert!(result.content.contains("a.txt:1:match one"), "{}", result.content);
        assert!(result.content.contains("a.txt:2:match two"), "{}", result.content);
        assert!(!result.content.contains("truncated"), "{}", result.content);
    }

    #[tokio::test]
    async fn output_mode_files_with_matches_and_count() {
        if !rg_available() {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        write(dir.path(), "a.txt", "needle one\nneedle two\n");
        write(dir.path(), "b.txt", "needle three\n");
        let tool = GrepTool::new(dir.path().to_path_buf());

        let files = tool
            .execute(json!({"pattern": "needle", "output_mode": "files_with_matches"}))
            .await;
        assert!(!files.is_error, "{}", files.content);
        assert!(files.content.contains("a.txt"), "{}", files.content);
        assert!(files.content.contains("b.txt"), "{}", files.content);
        assert!(
            !files.content.contains(":1:"),
            "must list file paths only: {}",
            files.content
        );

        let count = tool.execute(json!({"pattern": "needle", "output_mode": "count"})).await;
        assert!(!count.is_error, "{}", count.content);
        assert!(count.content.contains("a.txt:2"), "{}", count.content);
        assert!(count.content.contains("b.txt:1"), "{}", count.content);
    }

    #[tokio::test]
    async fn context_adds_surrounding_lines() {
        if !rg_available() {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        write(dir.path(), "a.txt", "line1\nline2\nTARGET\nline4\nline5\n");
        let tool = GrepTool::new(dir.path().to_path_buf());

        let result = tool.execute(json!({"pattern": "TARGET", "context": 1})).await;
        assert!(!result.is_error, "{}", result.content);
        assert!(result.content.contains("line2"), "{}", result.content);
        assert!(result.content.contains("TARGET"), "{}", result.content);
        assert!(result.content.contains("line4"), "{}", result.content);
        assert!(!result.content.contains("line1"), "{}", result.content);
    }

    #[tokio::test]
    async fn multiline_matches_across_lines() {
        if !rg_available() {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        write(dir.path(), "a.txt", "start\nmiddle\nend\n");
        let tool = GrepTool::new(dir.path().to_path_buf());

        let single = tool.execute(json!({"pattern": "start\\nmiddle"})).await;
        assert!(
            single.is_error,
            "rg rejects \\n patterns without -U: {}",
            single.content
        );
        assert!(single.content.contains("rg error:"), "{}", single.content);
        assert!(single.content.contains("multiline"), "{}", single.content);

        let multi = tool
            .execute(json!({"pattern": "start\\nmiddle", "multiline": true}))
            .await;
        assert!(!multi.is_error, "{}", multi.content);
        assert!(multi.content.contains("start"), "{}", multi.content);
        assert!(multi.content.contains("middle"), "{}", multi.content);
    }

    #[tokio::test]
    async fn head_limit_truncates_and_zero_is_unlimited() {
        if !rg_available() {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        write(dir.path(), "a.txt", "hit 1\nhit 2\nhit 3\nhit 4\nhit 5\n");
        let tool = GrepTool::new(dir.path().to_path_buf());

        let limited = tool.execute(json!({"pattern": "hit", "head_limit": 2})).await;
        assert!(!limited.is_error, "{}", limited.content);
        let lines: Vec<&str> = limited.content.lines().collect();
        assert_eq!(lines.len(), 3, "2 result lines + truncation note: {lines:?}");
        assert!(limited.content.contains("hit 1") && limited.content.contains("hit 2"));
        assert!(!limited.content.contains("hit 3"));
        assert!(
            limited.content.contains("[truncated: showing 2 of 5 lines"),
            "{}",
            limited.content
        );

        let unlimited = tool.execute(json!({"pattern": "hit", "head_limit": 0})).await;
        assert!(!unlimited.is_error, "{}", unlimited.content);
        assert_eq!(unlimited.content.lines().count(), 5, "{}", unlimited.content);
        assert!(!unlimited.content.contains("truncated"));
    }

    #[tokio::test]
    async fn output_char_cap_truncates_with_note() {
        if !rg_available() {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let big = "a".repeat(15_000);
        write(dir.path(), "a.txt", &format!("{big}\n{big}\n{big}\n"));
        let tool = GrepTool::new(dir.path().to_path_buf());

        let result = tool.execute(json!({"pattern": "a+", "head_limit": 0})).await;
        assert!(!result.is_error, "{}", result.content);
        assert!(
            result.content.contains("[truncated: output exceeded 20000 characters"),
            "{}",
            &result.content[result.content.len().saturating_sub(200)..]
        );
        assert!(
            result.content.chars().count() < 21_000,
            "{}",
            result.content.chars().count()
        );
    }

    #[tokio::test]
    async fn type_filter_restricts_file_types() {
        if !rg_available() {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        write(dir.path(), "a.rs", "needle_here\n");
        write(dir.path(), "b.txt", "needle_here\n");
        let tool = GrepTool::new(dir.path().to_path_buf());

        let result = tool.execute(json!({"pattern": "needle_here", "type": "rust"})).await;
        assert!(!result.is_error, "{}", result.content);
        assert!(result.content.contains("a.rs"), "{}", result.content);
        assert!(!result.content.contains("b.txt"), "{}", result.content);
    }

    #[tokio::test]
    async fn clamps_context_and_head_limit_with_notes() {
        if !rg_available() {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        write(dir.path(), "a.txt", "note_target\n");
        let tool = GrepTool::new(dir.path().to_path_buf());

        let result = tool
            .execute(json!({"pattern": "note_target", "context": 99, "head_limit": 5000}))
            .await;
        assert!(!result.is_error, "{}", result.content);
        assert!(
            result.content.contains("[note: context clamped to 20"),
            "{}",
            result.content
        );
        assert!(
            result.content.contains("[note: head_limit clamped to 1000"),
            "{}",
            result.content
        );
    }

    #[tokio::test]
    async fn rejects_invalid_new_parameters() {
        let dir = tempfile::tempdir().unwrap();
        let tool = GrepTool::new(dir.path().to_path_buf());

        for input in [
            json!({"pattern": "x", "output_mode": "weird"}),
            json!({"pattern": "x", "output_mode": 5}),
            json!({"pattern": "x", "context": "two"}),
            json!({"pattern": "x", "multiline": "yes"}),
            json!({"pattern": "x", "head_limit": -1}),
            json!({"pattern": "x", "head_limit": "ten"}),
            json!({"pattern": "x", "type": "bad type"}),
            json!({"pattern": "x", "type": 1}),
        ] {
            let result = tool.execute(input.clone()).await;
            assert!(result.is_error, "input {input} should fail");
            assert!(result.content.starts_with("Grep error:"), "{}", result.content);
        }
    }

    #[test]
    fn fallback_rejects_multiline_and_type_only() {
        let plain = parse_options(&json!({"pattern": "x"})).unwrap();
        assert!(fallback_support_error(&plain).is_none());

        let multiline = parse_options(&json!({"pattern": "x", "multiline": true})).unwrap();
        let error = fallback_support_error(&multiline).unwrap();
        assert!(error.contains("multiline"), "{error}");
        assert!(error.contains("ripgrep"), "{error}");

        let typed = parse_options(&json!({"pattern": "x", "type": "rust"})).unwrap();
        let error = fallback_support_error(&typed).unwrap();
        assert!(error.contains("type") && error.contains("rust"), "{error}");
    }

    #[test]
    fn fallback_notes_mention_ignored_filters() {
        let options = parse_options(&json!({"pattern": "x", "glob": "*.rs", "context": 2})).unwrap();
        let notes = options.fallback_notes().join("\n");
        assert!(notes.contains("glob filter is ignored without ripgrep"), "{notes}");
        assert!(notes.contains("context is ignored without ripgrep"), "{notes}");
    }

    #[test]
    fn line_file_prefix_handles_windows_drive_paths() {
        assert_eq!(line_file_prefix("src/a.rs:12:text"), Some("src/a.rs"));
        assert_eq!(line_file_prefix(r"C:\repo\a.rs:3:hello:world"), Some(r"C:\repo\a.rs"));
        assert_eq!(line_file_prefix("no line number here"), None);
    }
}
