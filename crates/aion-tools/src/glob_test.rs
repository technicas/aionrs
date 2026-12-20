use super::*;

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::fs;
    use tempfile::tempdir;

    use aion_types::tool::ToolResult;

    async fn run_glob(pattern: &str, path: &str) -> ToolResult {
        let tool = GlobTool::new(PathBuf::from(path));
        let input = json!({ "pattern": pattern, "path": path });
        tool.execute(input).await
    }

    #[tokio::test]
    async fn test_glob_matches_pattern() {
        let dir = tempdir().unwrap();
        let base = dir.path();

        fs::write(base.join("main.rs"), "fn main() {}").unwrap();
        fs::write(base.join("lib.rs"), "pub mod lib;").unwrap();
        fs::write(base.join("notes.txt"), "some notes").unwrap();
        fs::write(base.join("readme.md"), "# Readme").unwrap();

        let result = run_glob("*.rs", base.to_str().unwrap()).await;

        assert!(!result.is_error, "glob should succeed");
        let lines: Vec<&str> = result.content.lines().collect();
        assert_eq!(lines.len(), 2, "should match exactly 2 .rs files");
        for line in &lines {
            assert!(line.ends_with(".rs"), "each match should be a .rs file, got: {}", line);
        }
        assert!(!result.content.contains("notes.txt"), "should not include .txt files");
        assert!(!result.content.contains("readme.md"), "should not include .md files");
    }

    #[tokio::test]
    async fn test_glob_no_matches() {
        let dir = tempdir().unwrap();
        let base = dir.path();

        fs::write(base.join("main.rs"), "fn main() {}").unwrap();
        fs::write(base.join("lib.rs"), "pub mod lib;").unwrap();

        let result = run_glob("*.xyz", base.to_str().unwrap()).await;

        assert!(!result.is_error, "no-match glob should not be an error");
        assert_eq!(result.content, "No files matched the pattern");
    }

    #[tokio::test]
    async fn test_glob_with_limit() {
        let dir = tempdir().unwrap();
        let base = dir.path();

        for i in 0..5 {
            fs::write(base.join(format!("file_{}.txt", i)), format!("content {}", i)).unwrap();
        }

        let result = run_glob("*.txt", base.to_str().unwrap()).await;

        assert!(!result.is_error, "glob should succeed");
        let lines: Vec<&str> = result.content.lines().collect();
        assert_eq!(lines.len(), 5, "all 5 files should be returned");
    }

    #[tokio::test]
    async fn test_glob_recursive() {
        let dir = tempdir().unwrap();
        let base = dir.path();

        // Create nested directory structure
        let sub_a = base.join("a");
        let sub_b = base.join("a").join("b");
        fs::create_dir_all(&sub_b).unwrap();

        fs::write(base.join("root.txt"), "root level").unwrap();
        fs::write(sub_a.join("mid.txt"), "middle level").unwrap();
        fs::write(sub_b.join("deep.txt"), "deep level").unwrap();
        // Non-matching file
        fs::write(sub_a.join("skip.rs"), "not a txt").unwrap();

        let result = run_glob("**/*.txt", base.to_str().unwrap()).await;

        assert!(!result.is_error, "recursive glob should succeed");
        let lines: Vec<&str> = result.content.lines().collect();
        assert_eq!(lines.len(), 3, "should find 3 .txt files across all levels");
        assert!(result.content.contains("root.txt"), "should include root-level file");
        assert!(result.content.contains("mid.txt"), "should include mid-level file");
        assert!(result.content.contains("deep.txt"), "should include deep-level file");
        assert!(!result.content.contains("skip.rs"), "should not include .rs files");
    }

    #[tokio::test]
    async fn execute_uses_cwd_for_relative_path() {
        let tmp = tempdir().unwrap();
        fs::write(tmp.path().join("marker.txt"), "hello").unwrap();

        let tool = GlobTool::new(tmp.path().to_path_buf());
        let input = json!({"pattern": "marker.txt"});
        let result = tool.execute(input).await;
        assert!(!result.is_error, "unexpected error: {}", result.content);
        assert!(
            result.content.contains("marker.txt"),
            "should find marker.txt, got: {}",
            result.content
        );
    }
}

#[cfg(test)]
mod extension_tests {
    use super::*;
    use serde_json::json;
    use std::fs::{self, File};
    use std::time::{Duration, UNIX_EPOCH};
    use tempfile::tempdir;

    fn set_mtime(path: &std::path::Path, secs_after_epoch: u64) {
        let file = File::options().write(true).open(path).unwrap();
        file.set_modified(UNIX_EPOCH + Duration::from_secs(secs_after_epoch))
            .unwrap();
    }

    async fn run(dir: &std::path::Path, input: serde_json::Value) -> aion_types::tool::ToolResult {
        let tool = GlobTool::new(dir.to_path_buf());
        tool.execute(input).await
    }

    #[tokio::test]
    async fn hidden_files_excluded_by_default_and_included_when_requested() {
        let dir = tempdir().unwrap();
        fs::write(dir.path().join("visible.txt"), "v").unwrap();
        fs::write(dir.path().join(".hidden.txt"), "h").unwrap();
        fs::create_dir_all(dir.path().join(".secret")).unwrap();
        fs::write(dir.path().join(".secret").join("inside.txt"), "s").unwrap();

        let default = run(dir.path(), json!({"pattern": "**/*.txt", "path": "."})).await;
        assert!(!default.is_error, "{}", default.content);
        assert!(default.content.contains("visible.txt"), "{}", default.content);
        assert!(!default.content.contains(".hidden.txt"), "{}", default.content);
        assert!(!default.content.contains(".secret"), "{}", default.content);

        let with_hidden = run(dir.path(), json!({"pattern": "**/*.txt", "path": ".", "hidden": true})).await;
        assert!(!with_hidden.is_error, "{}", with_hidden.content);
        assert!(with_hidden.content.contains(".hidden.txt"), "{}", with_hidden.content);
        assert!(with_hidden.content.contains("inside.txt"), "{}", with_hidden.content);
    }

    #[tokio::test]
    async fn ignore_patterns_exclude_paths() {
        let dir = tempdir().unwrap();
        fs::create_dir_all(dir.path().join("target")).unwrap();
        fs::write(dir.path().join("target").join("build.txt"), "b").unwrap();
        fs::write(dir.path().join("keep.txt"), "k").unwrap();
        fs::create_dir_all(dir.path().join("sub")).unwrap();
        fs::write(dir.path().join("sub").join("app.log"), "l").unwrap();

        let result = run(
            dir.path(),
            json!({
                "pattern": "**/*",
                "path": ".",
                "ignore": ["target/**", "*.log"]
            }),
        )
        .await;
        assert!(!result.is_error, "{}", result.content);
        assert!(result.content.contains("keep.txt"), "{}", result.content);
        assert!(!result.content.contains("build.txt"), "{}", result.content);
        assert!(!result.content.contains("app.log"), "{}", result.content);
    }

    #[tokio::test]
    async fn limit_returns_globally_newest_files() {
        let dir = tempdir().unwrap();
        let names = [("a.txt", 100), ("b.txt", 300), ("c.txt", 200), ("d.txt", 400)];
        for (name, mtime) in names {
            let path = dir.path().join(name);
            fs::write(&path, "x").unwrap();
            set_mtime(&path, mtime);
        }

        let result = run(dir.path(), json!({"pattern": "*.txt", "path": ".", "limit": 3})).await;
        assert!(!result.is_error, "{}", result.content);
        let lines: Vec<&str> = result.content.lines().collect();
        assert_eq!(&lines[..3], &["d.txt", "b.txt", "c.txt"], "{lines:?}");
        assert!(
            result.content.contains("[truncated: showing 3 of 4 files"),
            "{}",
            result.content
        );
    }

    #[tokio::test]
    async fn scan_cap_marks_truncated_and_stops() {
        let dir = tempdir().unwrap();
        for i in 0..5 {
            fs::write(dir.path().join(format!("f{i}.txt")), "x").unwrap();
        }
        let scan = scan_glob(dir.path(), "*.txt", false, &[], 3).unwrap();
        assert_eq!(scan.files.len(), 3);
        assert!(scan.truncated_scan);

        let complete = scan_glob(dir.path(), "*.txt", false, &[], 5).unwrap();
        assert_eq!(complete.files.len(), 5);
        assert!(!complete.truncated_scan);
    }

    #[tokio::test]
    async fn invalid_glob_parameters_are_rejected() {
        let dir = tempdir().unwrap();
        let cases = [
            json!({"pattern": "*.txt", "hidden": "yes"}),
            json!({"pattern": "*.txt", "ignore": "target/**"}),
            json!({"pattern": "*.txt", "ignore": [5]}),
            json!({"pattern": "*.txt", "ignore": ["[invalid"]}),
            json!({"pattern": "*.txt", "limit": 0}),
            json!({"pattern": "*.txt", "limit": -1}),
            json!({"pattern": "*.txt", "limit": 1001}),
            json!({"pattern": "*.txt", "limit": "ten"}),
        ];
        for case in cases {
            let result = run(dir.path(), case.clone()).await;
            assert!(result.is_error, "case {case} should fail");
        }
    }

    #[tokio::test]
    async fn default_limit_and_empty_still_work() {
        let dir = tempdir().unwrap();
        let empty = run(dir.path(), json!({"pattern": "*.txt", "path": "."})).await;
        assert!(!empty.is_error);
        assert_eq!(empty.content, "No files matched the pattern");

        for i in 0..3 {
            fs::write(dir.path().join(format!("f{i}.txt")), "x").unwrap();
        }
        let result = run(dir.path(), json!({"pattern": "*.txt", "path": "."})).await;
        assert!(!result.is_error, "{}", result.content);
        assert_eq!(result.content.lines().count(), 3);
        assert!(!result.content.contains("truncated"));
    }
}
