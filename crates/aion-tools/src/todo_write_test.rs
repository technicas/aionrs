use super::*;

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn entry(content: &str, status: &str) -> Value {
        json!({ "content": content, "status": status })
    }

    #[tokio::test]
    async fn valid_snapshot_returns_short_summary() {
        let tool = TodoWriteTool::new();
        let result = tool
            .execute(json!({
                "todos": [
                    entry("Read the existing code", "completed"),
                    { "content": "Implement TodoWrite", "status": "in_progress", "active_text": "Writing the tool", "priority": "high" },
                    { "content": "Add tests", "status": "pending", "priority": "medium" }
                ]
            }))
            .await;

        assert!(!result.is_error, "{}", result.content);
        assert_eq!(
            result.content,
            "Todo list updated: 3 items (completed: 1, in_progress: 1, pending: 1)"
        );
        assert!(
            !result.content.contains("Read the existing code"),
            "summary stays short"
        );
    }

    #[tokio::test]
    async fn all_six_statuses_are_accepted_and_counted() {
        let tool = TodoWriteTool::new();
        let result = tool
            .execute(json!({
                "todos": [
                    entry("a", "pending"),
                    entry("b", "in_progress"),
                    entry("c", "completed"),
                    entry("d", "failed"),
                    entry("e", "cancelled"),
                    entry("f", "skipped")
                ]
            }))
            .await;

        assert!(!result.is_error, "{}", result.content);
        assert_eq!(
            result.content,
            "Todo list updated: 6 items (completed: 1, in_progress: 1, pending: 1, failed: 1, cancelled: 1, skipped: 1)"
        );
    }

    #[tokio::test]
    async fn optional_null_fields_are_tolerated() {
        let tool = TodoWriteTool::new();
        let result = tool
            .execute(json!({
                "todos": [{
                    "content": "task",
                    "status": "pending",
                    "active_text": null,
                    "priority": null
                }]
            }))
            .await;
        assert!(!result.is_error, "{}", result.content);
        assert_eq!(result.content, "Todo list updated: 1 items (pending: 1)");
    }

    #[tokio::test]
    async fn missing_or_non_array_todos_are_rejected() {
        let tool = TodoWriteTool::new();
        for input in [json!({}), json!({ "todos": "not-an-array" }), json!({ "todos": 5 })] {
            let result = tool.execute(input).await;
            assert!(result.is_error, "expected error for input: {result:?}");
            assert!(result.content.starts_with("Invalid todo list:"), "{}", result.content);
        }
    }

    #[tokio::test]
    async fn empty_todos_array_is_rejected() {
        let tool = TodoWriteTool::new();
        let result = tool.execute(json!({ "todos": [] })).await;
        assert!(result.is_error);
        assert!(result.content.contains("must not be empty"), "{}", result.content);
    }

    #[tokio::test]
    async fn entry_shape_and_content_are_validated() {
        let tool = TodoWriteTool::new();
        let cases = [
            (json!({ "todos": ["not-an-object"] }), "must be an object"),
            (
                json!({ "todos": [{ "status": "pending" }] }),
                "content must be a string",
            ),
            (
                json!({ "todos": [{ "content": 42, "status": "pending" }] }),
                "content must be a string",
            ),
            (
                json!({ "todos": [{ "content": "   ", "status": "pending" }] }),
                "must not be empty",
            ),
            (json!({ "todos": [{ "content": "task" }] }), "status is required"),
            (
                json!({ "todos": [{ "content": "task", "status": 3 }] }),
                "status must be a string",
            ),
            (
                json!({ "todos": [{ "content": "task", "status": "pending", "active_text": 1 }] }),
                "active_text must be a string",
            ),
            (
                json!({ "todos": [{ "content": "task", "status": "pending", "priority": "urgent" }] }),
                "priority 'urgent' is invalid",
            ),
            (
                json!({ "todos": [{ "content": "task", "status": "pending", "priority": 2 }] }),
                "priority must be a string",
            ),
        ];
        for (input, expected) in cases {
            let result = tool.execute(input.clone()).await;
            assert!(result.is_error, "input {input} should fail");
            assert!(
                result.content.contains(expected),
                "input {input}: expected '{expected}' in '{}'",
                result.content
            );
        }
    }

    #[tokio::test]
    async fn unknown_status_is_rejected_with_allowed_values() {
        let tool = TodoWriteTool::new();
        let result = tool.execute(json!({ "todos": [entry("task", "done")] })).await;
        assert!(result.is_error);
        assert!(
            result.content.contains("status 'done' is invalid"),
            "{}",
            result.content
        );
        for status in ["pending", "in_progress", "completed", "failed", "cancelled", "skipped"] {
            assert!(result.content.contains(status), "{}", result.content);
        }
    }

    #[tokio::test]
    async fn entry_limit_is_enforced() {
        let tool = TodoWriteTool::new();
        let at_limit: Vec<Value> = (0..MAX_TODO_ENTRIES)
            .map(|index| entry(&format!("task {index}"), "pending"))
            .collect();
        let ok = tool.execute(json!({ "todos": at_limit })).await;
        assert!(!ok.is_error, "{}", ok.content);

        let over_limit: Vec<Value> = (0..=MAX_TODO_ENTRIES)
            .map(|index| entry(&format!("task {index}"), "pending"))
            .collect();
        let err = tool.execute(json!({ "todos": over_limit })).await;
        assert!(err.is_error);
        assert!(err.content.contains("maximum is 64"), "{}", err.content);
    }

    #[tokio::test]
    async fn content_character_limit_is_enforced() {
        let tool = TodoWriteTool::new();
        let at_limit = "字".repeat(MAX_TODO_CONTENT_CHARS);
        let ok = tool.execute(json!({ "todos": [entry(&at_limit, "pending")] })).await;
        assert!(!ok.is_error, "2000 multibyte chars must fit: {}", ok.content);

        let over_limit = "字".repeat(MAX_TODO_CONTENT_CHARS + 1);
        let err = tool.execute(json!({ "todos": [entry(&over_limit, "pending")] })).await;
        assert!(err.is_error);
        assert!(err.content.contains("exceeds 2000 characters"), "{}", err.content);
    }

    #[test]
    fn tool_metadata_and_schema() {
        let tool = TodoWriteTool::new();
        assert_eq!(tool.name(), "TodoWrite");
        assert!(!tool.description().is_empty());
        assert!(tool.is_concurrency_safe(&json!({})));
        assert!(!tool.is_deferred());
        assert!(matches!(tool.category(), ToolCategory::Info));

        let schema = tool.input_schema();
        assert_eq!(schema["required"], json!(["todos"]));
        let todos = &schema["properties"]["todos"];
        assert_eq!(todos["type"], "array");
        assert_eq!(todos["maxItems"], MAX_TODO_ENTRIES);
        let item = &todos["items"];
        assert_eq!(item["required"], json!(["content", "status"]));
        assert_eq!(
            item["properties"]["status"]["enum"],
            json!(["pending", "in_progress", "completed", "failed", "cancelled", "skipped"])
        );
        assert_eq!(item["properties"]["priority"]["enum"], json!(["low", "medium", "high"]));
        assert!(item["properties"].get("active_text").is_some());
    }
}
