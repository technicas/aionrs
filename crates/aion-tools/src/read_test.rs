use super::*;

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::io::Write;
    use tempfile::tempdir;

    use aion_config::file_cache::FileCacheConfig;

    fn make_cache() -> Arc<RwLock<FileStateCache>> {
        let config = FileCacheConfig {
            max_entries: 100,
            max_size_bytes: 25 * 1024 * 1024,
            enabled: true,
        };
        Arc::new(RwLock::new(FileStateCache::new(&config)))
    }

    // -- Basic read tests (no cache) --

    #[tokio::test]
    async fn test_read_file_full() {
        let dir = tempdir().unwrap();
        let file_path = dir.path().join("test.txt");
        let mut file = std::fs::File::create(&file_path).unwrap();
        writeln!(file, "line one").unwrap();
        writeln!(file, "line two").unwrap();
        writeln!(file, "line three").unwrap();
        drop(file);

        let tool = ReadTool::new(None);
        let input = json!({ "file_path": file_path.to_str().unwrap() });
        let result = tool.execute(input).await;

        assert!(!result.is_error);
        assert!(result.content.contains("1\tline one"));
        assert!(result.content.contains("2\tline two"));
        assert!(result.content.contains("3\tline three"));
    }

    #[tokio::test]
    async fn test_read_file_with_offset_and_limit() {
        let dir = tempdir().unwrap();
        let file_path = dir.path().join("lines.txt");
        let mut file = std::fs::File::create(&file_path).unwrap();
        for i in 1..=10 {
            writeln!(file, "line {}", i).unwrap();
        }
        drop(file);

        let tool = ReadTool::new(None);
        let input = json!({
            "file_path": file_path.to_str().unwrap(),
            "offset": 2,
            "limit": 3
        });
        let result = tool.execute(input).await;

        assert!(!result.is_error);
        let lines: Vec<&str> = result.content.lines().collect();
        assert_eq!(lines.len(), 3);
        assert!(lines[0].contains("3\tline 3"));
        assert!(lines[1].contains("4\tline 4"));
        assert!(lines[2].contains("5\tline 5"));
    }

    #[tokio::test]
    async fn test_read_nonexistent_file() {
        let tool = ReadTool::new(None);
        let input = json!({ "file_path": "/tmp/nonexistent_file_abc123.txt" });
        let result = tool.execute(input).await;

        assert!(result.is_error);
        assert!(result.content.contains("Failed to read file"));
    }

    #[tokio::test]
    async fn test_read_empty_file() {
        let dir = tempdir().unwrap();
        let file_path = dir.path().join("empty.txt");
        std::fs::File::create(&file_path).unwrap();

        let tool = ReadTool::new(None);
        let input = json!({ "file_path": file_path.to_str().unwrap() });
        let result = tool.execute(input).await;

        assert!(!result.is_error);
        assert!(result.content.is_empty());
    }

    #[tokio::test]
    async fn test_read_large_file_truncation() {
        let dir = tempdir().unwrap();
        let file_path = dir.path().join("large.txt");
        let mut file = std::fs::File::create(&file_path).unwrap();
        for i in 1..=200 {
            writeln!(file, "line number {}", i).unwrap();
        }
        drop(file);

        let tool = ReadTool::new(None);
        let input = json!({ "file_path": file_path.to_str().unwrap() });
        let result = tool.execute(input).await;

        assert!(!result.is_error);
        let lines: Vec<&str> = result.content.lines().collect();
        assert_eq!(lines.len(), 200);
        assert!(lines[0].contains("1\tline number 1"));
        assert!(lines[199].contains("200\tline number 200"));
    }

    // -- Dedup tests (with cache) --

    #[tokio::test]
    async fn dedup_returns_stub_on_unchanged_file() {
        let dir = tempdir().unwrap();
        let file_path = dir.path().join("dedup.txt");
        std::fs::write(&file_path, "hello\n").unwrap();

        let cache = make_cache();
        let tool = ReadTool::new(Some(cache));

        let input = json!({ "file_path": file_path.to_str().unwrap() });

        // First read: full content.
        let r1 = tool.execute(input.clone()).await;
        assert!(!r1.is_error);
        assert!(r1.content.contains("hello"));

        // Second read: dedup stub.
        let r2 = tool.execute(input).await;
        assert!(!r2.is_error);
        assert_eq!(r2.content, FILE_UNCHANGED_STUB);
    }

    #[tokio::test]
    async fn dedup_returns_new_content_after_modification() {
        let dir = tempdir().unwrap();
        let file_path = dir.path().join("modified.txt");
        std::fs::write(&file_path, "version1\n").unwrap();

        let cache = make_cache();
        let tool = ReadTool::new(Some(cache));

        let input = json!({ "file_path": file_path.to_str().unwrap() });

        let r1 = tool.execute(input.clone()).await;
        assert!(r1.content.contains("version1"));

        // Modify the file — ensure mtime changes.
        std::thread::sleep(std::time::Duration::from_millis(50));
        std::fs::write(&file_path, "version2\n").unwrap();

        let r2 = tool.execute(input).await;
        assert!(!r2.is_error);
        assert!(r2.content.contains("version2"));
    }

    #[tokio::test]
    async fn dedup_different_offset_limit_returns_full() {
        let dir = tempdir().unwrap();
        let file_path = dir.path().join("multi.txt");
        let mut file = std::fs::File::create(&file_path).unwrap();
        for i in 1..=20 {
            writeln!(file, "line {}", i).unwrap();
        }
        drop(file);

        let cache = make_cache();
        let tool = ReadTool::new(Some(cache));

        let input1 = json!({
            "file_path": file_path.to_str().unwrap(),
            "offset": 0,
            "limit": 10
        });
        let r1 = tool.execute(input1).await;
        assert!(!r1.is_error);
        assert!(r1.content.contains("line 1"));

        // Different range: should return full content, not stub.
        let input2 = json!({
            "file_path": file_path.to_str().unwrap(),
            "offset": 10,
            "limit": 10
        });
        let r2 = tool.execute(input2).await;
        assert!(!r2.is_error);
        assert!(r2.content.contains("line 11"));
        assert!(!r2.content.contains(FILE_UNCHANGED_STUB));
    }

    #[tokio::test]
    async fn no_cache_always_returns_full_content() {
        let dir = tempdir().unwrap();
        let file_path = dir.path().join("nocache.txt");
        std::fs::write(&file_path, "data\n").unwrap();

        let tool = ReadTool::new(None);
        let input = json!({ "file_path": file_path.to_str().unwrap() });

        let r1 = tool.execute(input.clone()).await;
        assert!(r1.content.contains("data"));

        let r2 = tool.execute(input).await;
        assert!(r2.content.contains("data"));
        assert_ne!(r2.content, FILE_UNCHANGED_STUB);
    }

    #[tokio::test]
    async fn nonexistent_file_not_cached() {
        let cache = make_cache();
        let tool = ReadTool::new(Some(cache.clone()));

        let input = json!({ "file_path": "/tmp/nonexistent_xyz_789.txt" });
        let r = tool.execute(input).await;
        assert!(r.is_error);

        // Cache should be empty.
        let c = cache.read().unwrap();
        assert!(c.is_empty());
    }

    #[tokio::test]
    async fn dedup_empty_file() {
        let dir = tempdir().unwrap();
        let file_path = dir.path().join("empty.txt");
        std::fs::File::create(&file_path).unwrap();

        let cache = make_cache();
        let tool = ReadTool::new(Some(cache));

        let input = json!({ "file_path": file_path.to_str().unwrap() });

        let r1 = tool.execute(input.clone()).await;
        assert!(!r1.is_error);

        let r2 = tool.execute(input).await;
        assert!(!r2.is_error);
        assert_eq!(r2.content, FILE_UNCHANGED_STUB);
    }

    // -- REQ-047: image and PDF support ---

    const PNG_1X1_B64: &str =
        "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVQIHWP4z8DwHwAFgAI/ScL3WQAAAABJRU5ErkJggg==";

    fn write_png(path: &std::path::Path) {
        use base64::Engine;
        let bytes = base64::engine::general_purpose::STANDARD.decode(PNG_1X1_B64).unwrap();
        std::fs::write(path, bytes).unwrap();
    }

    #[tokio::test]
    async fn read_image_attaches_follow_up_block_and_skips_cache() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("pixel.png");
        write_png(&path);
        let cache = make_cache();
        let tool = ReadTool::new(Some(cache.clone()));
        let input = json!({ "file_path": path.to_str().unwrap() });

        let out = tool.execute_with_follow_up(input.clone()).await;
        assert!(!out.result.is_error, "{}", out.result.content);
        assert!(
            out.result.content.contains("Image loaded from"),
            "{}",
            out.result.content
        );
        assert_eq!(out.follow_up_blocks.len(), 1);
        assert!(matches!(
            &out.follow_up_blocks[0],
            aion_types::message::ContentBlock::Image { image_url }
                if image_url.url.starts_with("data:image/png;base64,")
        ));
        assert!(
            cache.read().unwrap().is_empty(),
            "image reads must not populate dedup cache"
        );

        // Re-reading the same image must attach it again (never a dedup stub).
        let again = tool.execute_with_follow_up(input).await;
        assert!(!again.result.is_error);
        assert_eq!(again.follow_up_blocks.len(), 1);
    }

    #[tokio::test]
    async fn read_image_direct_execute_returns_success_text_without_block() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("photo.jpg");
        // Minimal JPEG magic is sufficient for extension/magic agreement.
        std::fs::write(&path, b"\xff\xd8\xff\xe0fakejpegbytes").unwrap();
        let tool = ReadTool::new(None);
        let result = tool.execute(json!({ "file_path": path.to_str().unwrap() })).await;
        assert!(!result.is_error, "{}", result.content);
        assert!(result.content.contains("Image loaded from"), "{}", result.content);
    }

    #[tokio::test]
    async fn read_image_rejects_invalid_content_and_relative_path() {
        let dir = tempdir().unwrap();
        let bad = dir.path().join("bad.png");
        std::fs::write(&bad, b"not an image").unwrap();
        let tool = ReadTool::new(None);

        let invalid = tool
            .execute_with_follow_up(json!({ "file_path": bad.to_str().unwrap() }))
            .await;
        assert!(invalid.result.is_error);
        assert!(
            invalid.result.content.contains("File content is not a supported"),
            "{}",
            invalid.result.content
        );
        assert!(invalid.follow_up_blocks.is_empty());

        let relative = tool
            .execute_with_follow_up(json!({ "file_path": "relative.png" }))
            .await;
        assert!(relative.result.is_error);
        assert!(
            relative.result.content.contains("absolute path"),
            "{}",
            relative.result.content
        );
    }

    #[test]
    fn requires_image_input_for_is_input_dependent() {
        let tool = ReadTool::new(None);
        assert!(!tool.requires_image_input(), "Read itself is not a pure image tool");
        for image in ["/tmp/a.png", "/tmp/a.JPG", "/tmp/a.jpeg", "/tmp/a.gif", "/tmp/a.webp"] {
            assert!(
                tool.requires_image_input_for(&json!({ "file_path": image })),
                "{image} should require vision"
            );
        }
        for text in ["/tmp/a.txt", "/tmp/a.pdf", "/tmp/a.PDF", "/tmp/a", ""] {
            assert!(
                !tool.requires_image_input_for(&json!({ "file_path": text })),
                "{text} must not require vision"
            );
        }
        assert!(!tool.requires_image_input_for(&json!({})));
        assert!(!tool.requires_image_input_for(&json!({ "file_path": 5 })));
    }

    #[tokio::test]
    async fn read_pdf_routes_to_pdf_extractor_and_validates_pages_type() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("doc.pdf");
        std::fs::write(&path, b"not a real pdf").unwrap();
        let tool = ReadTool::new(None);

        let result = tool
            .execute_with_follow_up(json!({ "file_path": path.to_str().unwrap() }))
            .await;
        assert!(result.result.is_error);
        assert!(
            result.result.content.contains("missing %PDF- header"),
            "PDF route should surface the extractor error, not a binary placeholder: {}",
            result.result.content
        );
        assert!(result.follow_up_blocks.is_empty());

        let bad_pages = tool
            .execute_with_follow_up(json!({ "file_path": path.to_str().unwrap(), "pages": 3 }))
            .await;
        assert!(bad_pages.result.is_error);
        assert!(
            bad_pages.result.content.contains("`pages` must be a string"),
            "{}",
            bad_pages.result.content
        );
    }

    #[tokio::test]
    async fn read_pdf_error_is_not_cached_and_text_cache_still_works() {
        let dir = tempdir().unwrap();
        let pdf = dir.path().join("broken.pdf");
        std::fs::write(&pdf, b"broken").unwrap();
        let text = dir.path().join("note.txt");
        std::fs::write(&text, b"hello\n").unwrap();
        let cache = make_cache();
        let tool = ReadTool::new(Some(cache.clone()));

        let failed = tool
            .execute_with_follow_up(json!({ "file_path": pdf.to_str().unwrap() }))
            .await;
        assert!(failed.result.is_error);
        assert!(cache.read().unwrap().is_empty(), "failed PDF reads must not cache");

        let first = tool.execute(json!({ "file_path": text.to_str().unwrap() })).await;
        assert!(first.content.contains("hello"));
        let second = tool.execute(json!({ "file_path": text.to_str().unwrap() })).await;
        assert_eq!(second.content, FILE_UNCHANGED_STUB);
    }
}
