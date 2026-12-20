use std::sync::Arc;
use std::sync::Mutex;

use async_trait::async_trait;
use serde_json::{Value, json};

use aion_protocol::events::ToolCategory;
use aion_tools::Tool;

use super::*;
use crate::manager::McpManager;
use crate::protocol::{JsonRpcRequest, JsonRpcResponse};
use crate::transport::{McpError, McpTransport};

struct MockTransport {
    responses: Mutex<Vec<Value>>,
}

impl MockTransport {
    fn new(responses: Vec<Value>) -> Self {
        Self {
            responses: Mutex::new(responses),
        }
    }
}

#[async_trait]
impl McpTransport for MockTransport {
    async fn request(&self, req: &JsonRpcRequest) -> Result<JsonRpcResponse, McpError> {
        let mut guard = self.responses.lock().unwrap();
        if guard.is_empty() {
            return Err(McpError::Transport("unexpected extra MCP request".into()));
        }
        let result = guard.remove(0);
        Ok(JsonRpcResponse {
            jsonrpc: "2.0".to_string(),
            id: req.id,
            result: Some(result),
            error: None,
        })
    }

    async fn notify(&self, _req: &JsonRpcRequest) -> Result<(), McpError> {
        Ok(())
    }

    async fn close(&self) -> Result<(), McpError> {
        Ok(())
    }
}

struct ErrorTransport;

#[async_trait]
impl McpTransport for ErrorTransport {
    async fn request(&self, _req: &JsonRpcRequest) -> Result<JsonRpcResponse, McpError> {
        Err(McpError::Transport("mock transport error".into()))
    }

    async fn notify(&self, _req: &JsonRpcRequest) -> Result<(), McpError> {
        Ok(())
    }

    async fn close(&self) -> Result<(), McpError> {
        Ok(())
    }
}

fn multi_server_manager() -> Arc<McpManager> {
    let long_description = "d".repeat(200);
    Arc::new(McpManager::new_for_test(vec![
        (
            "alpha",
            true,
            Box::new(MockTransport::new(vec![json!({
                "resources": [
                    {"uri": "skill://internal-skill", "name": "Internal"},
                    {
                        "uri": "doc://a",
                        "name": "Doc A",
                        "mimeType": "text/markdown",
                        "description": long_description
                    },
                    {"uri": "blob://bin"}
                ]
            })])),
        ),
        ("beta", true, Box::new(ErrorTransport)),
        ("gamma", false, Box::new(MockTransport::new(vec![]))),
        (
            "delta",
            true,
            Box::new(MockTransport::new(vec![json!({"resources": []})])),
        ),
    ]))
}

#[tokio::test]
async fn list_mcp_resources_across_servers_with_diagnostics() {
    let tool = ListMcpResourcesTool::new(multi_server_manager());

    let result = tool.execute(json!({})).await;

    assert!(!result.is_error, "{}", result.content);
    assert!(
        !result.content.contains("skill://"),
        "internal skill resources must be hidden"
    );
    assert!(
        result
            .content
            .contains("alpha | doc://a | Doc A | text/markdown | dddd"),
        "{}",
        result.content
    );
    assert!(
        result.content.contains("..."),
        "long descriptions must be truncated: {}",
        result.content
    );
    assert!(
        !result.content.contains(&"d".repeat(130)),
        "description exceeded truncation"
    );
    assert!(
        result.content.contains("alpha | blob://bin | - | - | -"),
        "{}",
        result.content
    );
    assert!(
        result.content.contains("[beta] error: "),
        "per-server list error must be reported: {}",
        result.content
    );
    assert!(
        result.content.contains("[gamma] resources not supported"),
        "{}",
        result.content
    );
    assert!(
        !result.content.contains("[delta]"),
        "empty server yields no lines: {}",
        result.content
    );
}

#[tokio::test]
async fn list_mcp_resources_filters_by_server() {
    let manager = multi_server_manager();
    let tool = ListMcpResourcesTool::new(Arc::clone(&manager));

    let alpha = tool.execute(json!({"server": "alpha"})).await;
    assert!(!alpha.is_error, "{}", alpha.content);
    assert!(alpha.content.contains("alpha | doc://a"));
    assert!(!alpha.content.contains("gamma"));

    let gamma = tool.execute(json!({"server": "gamma"})).await;
    assert!(!gamma.is_error);
    assert_eq!(gamma.content, "[gamma] resources not supported");

    let unknown = tool.execute(json!({"server": "nope"})).await;
    assert!(unknown.is_error);
    assert!(
        unknown.content.contains("MCP server not found: nope"),
        "{}",
        unknown.content
    );
    assert!(
        unknown.content.contains("alpha"),
        "known servers should be listed: {}",
        unknown.content
    );
}

#[tokio::test]
async fn list_mcp_resources_empty_and_invalid_params() {
    let empty = Arc::new(McpManager::new_for_test(vec![]));
    let tool = ListMcpResourcesTool::new(empty);
    let result = tool.execute(json!({})).await;
    assert!(!result.is_error);
    assert_eq!(result.content, "No MCP resources found");

    let manager = multi_server_manager();
    let tool = ListMcpResourcesTool::new(manager);
    let bad = tool.execute(json!({"server": 5})).await;
    assert!(bad.is_error);
    assert!(bad.content.contains("`server` must be a string"), "{}", bad.content);
}

#[tokio::test]
async fn read_mcp_resource_returns_text_and_truncates() {
    let text = "x".repeat(1500);
    let manager = Arc::new(McpManager::new_for_test(vec![(
        "alpha",
        true,
        Box::new(MockTransport::new(vec![json!({
            "contents": [{"uri": "doc://a", "mimeType": "text/plain", "text": text}]
        })])),
    )]));
    let tool = ReadMcpResourceTool::new(manager);

    let result = tool
        .execute(json!({"server": "alpha", "uri": "doc://a", "max_chars": 1000}))
        .await;
    assert!(!result.is_error, "{}", result.content);
    assert!(
        result.content.contains("[truncated: 1000 of 1500 chars"),
        "{}",
        result.content
    );
    assert!(result.content.starts_with(&"x".repeat(1000)));
}

#[tokio::test]
async fn read_mcp_resource_full_text_within_limit() {
    let manager = Arc::new(McpManager::new_for_test(vec![(
        "alpha",
        true,
        Box::new(MockTransport::new(vec![json!({
            "contents": [{"uri": "doc://a", "text": "hello resource"}]
        })])),
    )]));
    let tool = ReadMcpResourceTool::new(manager);

    let result = tool.execute(json!({"server": "alpha", "uri": "doc://a"})).await;
    assert!(!result.is_error, "{}", result.content);
    assert_eq!(result.content, "hello resource");
}

#[tokio::test]
async fn read_mcp_resource_binary_returns_summary_only() {
    let manager = Arc::new(McpManager::new_for_test(vec![(
        "alpha",
        true,
        Box::new(MockTransport::new(vec![json!({
            "contents": [{
                "uri": "blob://bin",
                "mimeType": "image/png",
                "blob": "aGVsbG8="
            }]
        })])),
    )]));
    let tool = ReadMcpResourceTool::new(manager);

    let result = tool.execute(json!({"server": "alpha", "uri": "blob://bin"})).await;
    assert!(!result.is_error, "{}", result.content);
    assert_eq!(result.content, "[binary resource: image/png, 5 bytes]");
    assert!(
        !result.content.contains("aGVsbG8"),
        "base64 must not leak into the result"
    );
}

#[tokio::test]
async fn read_mcp_resource_reports_errors_diagnostically() {
    let manager = Arc::new(McpManager::new_for_test(vec![(
        "alpha",
        true,
        Box::new(MockTransport::new(vec![json!({"contents": [{"uri": "doc://empty"}]})])),
    )]));
    let tool = ReadMcpResourceTool::new(Arc::clone(&manager));

    let empty = tool.execute(json!({"server": "alpha", "uri": "doc://empty"})).await;
    assert!(empty.is_error);
    assert!(empty.content.contains("doc://empty"), "{}", empty.content);
    assert!(empty.content.contains("no text or blob content"), "{}", empty.content);

    let skill = tool
        .execute(json!({"server": "alpha", "uri": "skill://internal"}))
        .await;
    assert!(skill.is_error);
    assert!(
        skill.content.contains("skill:// resources are internal"),
        "{}",
        skill.content
    );

    let missing_uri = tool.execute(json!({"server": "alpha"})).await;
    assert!(missing_uri.is_error);
    assert!(
        missing_uri.content.contains("Missing required parameter: uri"),
        "{}",
        missing_uri.content
    );

    let missing_server = tool.execute(json!({"uri": "doc://a"})).await;
    assert!(missing_server.is_error);
    assert!(
        missing_server.content.contains("Missing required parameter: server"),
        "{}",
        missing_server.content
    );

    let unknown = tool.execute(json!({"server": "nope", "uri": "doc://a"})).await;
    assert!(unknown.is_error);
    assert!(
        unknown.content.contains("MCP server not found: nope"),
        "{}",
        unknown.content
    );

    let bad_chars = tool
        .execute(json!({"server": "alpha", "uri": "doc://a", "max_chars": "many"}))
        .await;
    assert!(bad_chars.is_error);
    assert!(
        bad_chars.content.contains("`max_chars` must be an integer"),
        "{}",
        bad_chars.content
    );

    // Unsupported server
    let unsupported = Arc::new(McpManager::new_for_test(vec![(
        "plain",
        false,
        Box::new(MockTransport::new(vec![])),
    )]));
    let tool = ReadMcpResourceTool::new(unsupported);
    let result = tool.execute(json!({"server": "plain", "uri": "doc://a"})).await;
    assert!(result.is_error);
    assert!(
        result.content.contains("[plain] resources not supported"),
        "{}",
        result.content
    );
}

#[tokio::test]
async fn read_mcp_resource_transport_error_is_reported() {
    let manager = Arc::new(McpManager::new_for_test(vec![(
        "alpha",
        true,
        Box::new(ErrorTransport),
    )]));
    let tool = ReadMcpResourceTool::new(manager);

    let result = tool.execute(json!({"server": "alpha", "uri": "doc://a"})).await;
    assert!(result.is_error);
    assert!(
        result.content.contains("MCP resource error [alpha] doc://a"),
        "{}",
        result.content
    );
    assert!(result.content.contains("mock transport error"), "{}", result.content);
}

#[test]
fn tool_metadata_list_and_read() {
    let manager = multi_server_manager();
    let list = ListMcpResourcesTool::new(Arc::clone(&manager));
    assert_eq!(list.name(), "ListMcpResources");
    assert_eq!(list.category(), ToolCategory::Info);
    assert!(list.is_deferred());
    assert!(list.is_concurrency_safe(&json!({})));
    assert_eq!(list.max_result_size(), 20_000);
    assert_eq!(list.describe(&json!({})), "List MCP resources");
    assert_eq!(
        list.describe(&json!({"server": "alpha"})),
        "List MCP resources from server alpha"
    );

    let read = ReadMcpResourceTool::new(manager);
    assert_eq!(read.name(), "ReadMcpResource");
    assert_eq!(read.category(), ToolCategory::Info);
    assert!(read.is_deferred());
    assert!(read.is_concurrency_safe(&json!({})));
    assert_eq!(read.max_result_size(), 50_000);
    assert_eq!(
        read.describe(&json!({"server": "alpha", "uri": "doc://a"})),
        "Read MCP resource doc://a from alpha"
    );
}
