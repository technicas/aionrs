use std::collections::HashMap;
use std::future::Future;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use futures::stream::{FuturesUnordered, StreamExt};
use serde_json::json;

use super::config::{McpServerConfig, TransportType};
use super::elicitation::ElicitationHandler;
use super::protocol::{
    ClientCapabilities, ClientInfo, InitializeParams, InitializeResult, JsonRpcRequest, McpResource,
    McpResourceTemplate, McpToolDef, McpToolResult, ResourceTemplatesListResult, ResourcesListResult,
    ResourcesReadResult, ToolsListResult,
};
use super::transport::sse::SseTransport;
use super::transport::stdio::StdioTransport;
use super::transport::streamable_http::StreamableHttpTransport;
use super::transport::{McpError, McpTransport};

const DEFAULT_STARTUP_TIMEOUT_MS: u64 = 30_000;

/// Result of reading one MCP resource.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ResourceRead {
    /// Text resource content.
    Text(String),
    /// Binary resource: decoded byte count and optional MIME type (content is
    /// never returned to the model).
    Binary { bytes: usize, mime_type: Option<String> },
}

/// Estimate decoded byte length from a base64 payload (ignoring whitespace).
fn estimate_base64_decoded_len(blob: &str) -> usize {
    let filtered: Vec<u8> = blob.bytes().filter(|b| !b.is_ascii_whitespace()).collect();
    let padding = filtered.iter().rev().take_while(|b| **b == b'=').count();
    let data = filtered.len().saturating_sub(padding);
    (data / 4) * 3
        + match data % 4 {
            2 => 1,
            3 => 2,
            _ => 0,
        }
}

/// A connected MCP server with its discovered tools and capabilities
struct McpServer {
    #[allow(dead_code)]
    name: String,
    transport: Box<dyn McpTransport>,
    tools: Vec<McpToolDef>,
    /// Whether the server declared resources capability in its initialize response
    supports_resources: bool,
}

/// Manages connections to multiple MCP servers
pub struct McpManager {
    servers: HashMap<String, McpServer>,
    /// Monotonically increasing request ID counter for all JSON-RPC calls
    next_id: AtomicU64,
    /// Optional host handler for MCP server `elicitation/create` requests.
    /// When present, stdio/SSE servers declare the `elicitation` capability.
    elicitation: Option<Arc<dyn ElicitationHandler>>,
}

impl McpManager {
    /// Connect to all configured MCP servers
    pub async fn connect_all(configs: &HashMap<String, McpServerConfig>) -> Result<Self, McpError> {
        Self::connect_all_with_elicitation(configs, None).await
    }

    /// Connect to all configured MCP servers, answering server
    /// `elicitation/create` requests through `elicitation` when provided.
    pub async fn connect_all_with_elicitation(
        configs: &HashMap<String, McpServerConfig>,
        elicitation: Option<Arc<dyn ElicitationHandler>>,
    ) -> Result<Self, McpError> {
        let handler = elicitation.clone();
        let mut manager = Self::connect_all_with_connector(configs, move |name, config| {
            let handler = handler.clone();
            async move { Self::connect_server(&name, &config, handler).await }
        })
        .await?;
        manager.elicitation = elicitation;
        Ok(manager)
    }

    async fn connect_all_with_connector<F, Fut>(
        configs: &HashMap<String, McpServerConfig>,
        connector: F,
    ) -> Result<Self, McpError>
    where
        F: Fn(String, McpServerConfig) -> Fut,
        Fut: Future<Output = Result<McpServer, McpError>>,
    {
        let mut servers = HashMap::new();
        let mut pending = FuturesUnordered::new();

        for (name, config) in configs {
            let name = name.clone();
            let config = config.clone();
            let connect = connector(name.clone(), config.clone());
            pending.push(async move {
                let result = Self::with_startup_timeout(&name, &config, connect).await;
                (name, result)
            });
        }

        while let Some((name, result)) = pending.next().await {
            match result {
                Ok(server) => {
                    tracing::info!(target: "aion_mcp", server = %name, tools = server.tools.len(), resources = server.supports_resources, "mcp server connected");
                    servers.insert(name, server);
                }
                Err(e) => {
                    // Non-fatal: continue with other servers
                    tracing::warn!(target: "aion_mcp", server = %name, error = %e, "mcp server connection failed");
                }
            }
        }

        Ok(Self {
            servers,
            next_id: AtomicU64::new(10),
            elicitation: None,
        })
    }

    fn startup_timeout(config: &McpServerConfig) -> Duration {
        Duration::from_millis(config.startup_timeout_ms.unwrap_or(DEFAULT_STARTUP_TIMEOUT_MS))
    }

    async fn with_startup_timeout<Fut>(
        name: &str,
        config: &McpServerConfig,
        connect: Fut,
    ) -> Result<McpServer, McpError>
    where
        Fut: Future<Output = Result<McpServer, McpError>>,
    {
        let timeout = Self::startup_timeout(config);
        match tokio::time::timeout(timeout, connect).await {
            Ok(result) => result,
            Err(_) => Err(McpError::Transport(format!(
                "MCP server '{name}' startup timed out after {}ms; set startup_timeout_ms to increase it",
                timeout.as_millis()
            ))),
        }
    }

    /// Connect a single additional MCP server after initial setup.
    /// Returns the list of tool names exposed by the server.
    pub async fn connect_one(&mut self, name: String, config: &McpServerConfig) -> Result<Vec<String>, McpError> {
        let server = Self::with_startup_timeout(
            &name,
            config,
            Self::connect_server(&name, config, self.elicitation.clone()),
        )
        .await?;
        let tool_names: Vec<String> = server.tools.iter().map(|t| t.name.clone()).collect();
        tracing::info!(target: "aion_mcp", server = %name, tools = server.tools.len(), resources = server.supports_resources, "mcp server connected");
        self.servers.insert(name, server);
        Ok(tool_names)
    }

    /// Client capabilities sent in `initialize`. Elicitation is declared only
    /// when the transport can answer server requests and a handler is installed.
    fn client_capabilities(supports_elicitation: bool) -> ClientCapabilities {
        ClientCapabilities {
            tools: Some(json!({})),
            elicitation: supports_elicitation.then(|| json!({})),
        }
    }

    /// Connect to a single MCP server: create transport, initialize, discover tools
    async fn connect_server(
        name: &str,
        config: &McpServerConfig,
        elicitation: Option<Arc<dyn ElicitationHandler>>,
    ) -> Result<McpServer, McpError> {
        let empty_map = HashMap::new();

        // 1. Create transport. Streamable HTTP cannot answer server→client
        // requests, so elicitation is never advertised for it.
        let mut supports_elicitation = false;
        let transport: Box<dyn McpTransport> = match config.transport {
            TransportType::Stdio => {
                let command = config
                    .command
                    .as_deref()
                    .ok_or_else(|| McpError::InitFailed("stdio transport requires 'command'".into()))?;
                let args = config.args.as_deref().unwrap_or(&[]);
                let env = config.env.as_ref().unwrap_or(&empty_map);
                supports_elicitation = elicitation.is_some();
                Box::new(StdioTransport::spawn_with_elicitation(command, args, env, name, elicitation).await?)
            }
            TransportType::Sse => {
                let url = config
                    .url
                    .as_deref()
                    .ok_or_else(|| McpError::InitFailed("SSE transport requires 'url'".into()))?;
                let headers = config.headers.as_ref().unwrap_or(&empty_map);
                supports_elicitation = elicitation.is_some();
                Box::new(SseTransport::connect_with_elicitation(url, headers, name, elicitation).await?)
            }
            TransportType::StreamableHttp => {
                let url = config
                    .url
                    .as_deref()
                    .ok_or_else(|| McpError::InitFailed("streamable-http transport requires 'url'".into()))?;
                let headers = config.headers.as_ref().unwrap_or(&empty_map);
                Box::new(StreamableHttpTransport::connect(url, headers).await?)
            }
        };

        // 2. Initialize handshake
        let init_params = InitializeParams {
            protocol_version: "2025-03-26".to_string(),
            capabilities: Self::client_capabilities(supports_elicitation),
            client_info: ClientInfo {
                name: "aionrs".to_string(),
                version: "0.3.0".to_string(),
            },
        };

        let init_req = JsonRpcRequest::new(
            1,
            "initialize",
            Some(
                serde_json::to_value(&init_params)
                    .map_err(|e| McpError::InitFailed(format!("Failed to serialize init params: {}", e)))?,
            ),
        );

        let init_response = transport.request(&init_req).await?;
        let init_result: InitializeResult = serde_json::from_value(
            init_response
                .result
                .ok_or_else(|| McpError::InitFailed("No result in initialize response".into()))?,
        )
        .map_err(|e| McpError::InitFailed(format!("Failed to parse init result: {}", e)))?;

        // Check whether server declared resources capability
        let supports_resources = init_result
            .capabilities
            .get("resources")
            .map(|v| !v.is_null())
            .unwrap_or(false);

        // 3. Send initialized notification
        let initialized_notification = JsonRpcRequest::notification("notifications/initialized", None);
        transport.notify(&initialized_notification).await?;

        // 4. List tools
        let list_req = JsonRpcRequest::new(2, "tools/list", None);
        let list_response = transport.request(&list_req).await?;
        let tools_result: ToolsListResult = serde_json::from_value(
            list_response
                .result
                .ok_or_else(|| McpError::InitFailed("No result in tools/list response".into()))?,
        )
        .map_err(|e| McpError::InitFailed(format!("Failed to parse tools list: {}", e)))?;

        Ok(McpServer {
            name: name.to_string(),
            transport,
            tools: tools_result.tools,
            supports_resources,
        })
    }

    /// Get all discovered tools with their server names
    pub fn all_tools(&self) -> Vec<(&str, &McpToolDef)> {
        let mut result = Vec::new();
        for (server_name, server) in &self.servers {
            for tool in &server.tools {
                result.push((server_name.as_str(), tool));
            }
        }
        result
    }

    /// Check if a tool name exists across any server
    pub fn has_tool_name(&self, name: &str) -> bool {
        self.servers.values().any(|s| s.tools.iter().any(|t| t.name == name))
    }

    /// Count how many servers have a tool with the given name
    pub fn tool_name_count(&self, name: &str) -> usize {
        self.servers
            .values()
            .filter(|s| s.tools.iter().any(|t| t.name == name))
            .count()
    }

    /// Execute a tool on a specific server
    pub async fn call_tool(
        &self,
        server_name: &str,
        tool_name: &str,
        arguments: serde_json::Value,
    ) -> Result<String, McpError> {
        let server = self
            .servers
            .get(server_name)
            .ok_or_else(|| McpError::ServerNotFound(server_name.to_string()))?;

        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let request = JsonRpcRequest::new(
            id,
            "tools/call",
            Some(json!({
                "name": tool_name,
                "arguments": arguments
            })),
        );

        let response = server.transport.request(&request).await?;

        let result_value = response
            .result
            .ok_or_else(|| McpError::Transport("No result in tool call response".into()))?;

        // Parse result and concatenate text content
        let tool_result: McpToolResult = serde_json::from_value(result_value)
            .map_err(|e| McpError::Transport(format!("Failed to parse tool result: {}", e)))?;

        let mut text_parts = Vec::new();
        for content in &tool_result.content {
            match content {
                super::protocol::McpContent::Text { text } => text_parts.push(text.clone()),
                super::protocol::McpContent::Image { mime_type, .. } => {
                    text_parts.push(format!("[image: {}]", mime_type));
                }
                super::protocol::McpContent::Resource { .. } => {
                    text_parts.push("[resource]".to_string());
                }
            }
        }

        Ok(text_parts.join("\n"))
    }

    /// Get names of all connected servers.
    pub fn server_names(&self) -> Vec<String> {
        self.servers.keys().cloned().collect()
    }

    /// Check if a connected server declared the resources capability.
    pub fn server_supports_resources(&self, server_name: &str) -> bool {
        self.servers
            .get(server_name)
            .map(|s| s.supports_resources)
            .unwrap_or(false)
    }

    /// Whether any connected server declared the resources capability.
    pub fn any_server_supports_resources(&self) -> bool {
        self.servers.values().any(|server| server.supports_resources)
    }

    /// List all resources from a server.
    pub async fn list_resources(&self, server_name: &str) -> Result<Vec<McpResource>, McpError> {
        let server = self
            .servers
            .get(server_name)
            .ok_or_else(|| McpError::ServerNotFound(server_name.to_string()))?;

        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let request = JsonRpcRequest::new(id, "resources/list", None);
        let response = server.transport.request(&request).await?;

        let result_value = response
            .result
            .ok_or_else(|| McpError::Transport("No result in resources/list response".into()))?;

        let list_result: ResourcesListResult = serde_json::from_value(result_value)
            .map_err(|e| McpError::Transport(format!("Failed to parse resources/list: {}", e)))?;

        Ok(list_result.resources)
    }

    /// List resource templates (`resources/templates/list`) from a server.
    ///
    /// Servers that do not implement the method answer JSON-RPC `-32601`
    /// (surfaced as [`McpError::JsonRpc`]) — callers treat that as "no
    /// templates".
    pub async fn list_resource_templates(&self, server_name: &str) -> Result<Vec<McpResourceTemplate>, McpError> {
        let server = self
            .servers
            .get(server_name)
            .ok_or_else(|| McpError::ServerNotFound(server_name.to_string()))?;

        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let request = JsonRpcRequest::new(id, "resources/templates/list", None);
        let response = server.transport.request(&request).await?;
        if let Some(err) = &response.error {
            return Err(McpError::JsonRpc {
                code: err.code,
                message: err.message.clone(),
            });
        }

        let result_value = response
            .result
            .ok_or_else(|| McpError::Transport("No result in resources/templates/list response".into()))?;

        let list_result: ResourceTemplatesListResult = serde_json::from_value(result_value)
            .map_err(|e| McpError::Transport(format!("Failed to parse resources/templates/list: {}", e)))?;

        Ok(list_result.resource_templates)
    }

    /// Read a single resource by URI from a server. Returns the text content.
    pub async fn read_resource(&self, server_name: &str, uri: &str) -> Result<String, McpError> {
        match self.read_resource_content(server_name, uri).await? {
            ResourceRead::Text(text) => Ok(text),
            ResourceRead::Binary { .. } => Err(McpError::Transport(format!("No text content in resource '{}'", uri))),
        }
    }

    /// Read a single resource by URI, returning text or a binary summary.
    ///
    /// Text content wins over binary content when a response carries both.
    pub async fn read_resource_content(&self, server_name: &str, uri: &str) -> Result<ResourceRead, McpError> {
        let server = self
            .servers
            .get(server_name)
            .ok_or_else(|| McpError::ServerNotFound(server_name.to_string()))?;

        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let request = JsonRpcRequest::new(id, "resources/read", Some(json!({ "uri": uri })));
        let response = server.transport.request(&request).await?;

        let result_value = response
            .result
            .ok_or_else(|| McpError::Transport("No result in resources/read response".into()))?;

        let read_result: ResourcesReadResult = serde_json::from_value(result_value)
            .map_err(|e| McpError::Transport(format!("Failed to parse resources/read: {}", e)))?;

        let mut binary: Option<ResourceRead> = None;
        for content in read_result.contents {
            if let Some(text) = content.text {
                return Ok(ResourceRead::Text(text));
            }
            if binary.is_none()
                && let Some(blob) = content.blob
            {
                binary = Some(ResourceRead::Binary {
                    bytes: estimate_base64_decoded_len(&blob),
                    mime_type: content.mime_type.clone(),
                });
            }
        }
        binary.ok_or_else(|| McpError::Transport(format!("resource '{}' has no text or blob content", uri)))
    }

    /// Gracefully shutdown all servers
    pub async fn shutdown(&self) {
        for (name, server) in &self.servers {
            if let Err(e) = server.transport.close().await {
                tracing::warn!(target: "aion_mcp", server = %name, error = %e, "error closing mcp server");
            }
        }
    }

    /// Test-only constructor: build a manager from pre-configured servers.
    #[cfg(any(test, feature = "test-utils"))]
    pub fn new_for_test(entries: Vec<(&str, bool, Box<dyn super::transport::McpTransport>)>) -> Self {
        let mut servers = HashMap::new();
        for (name, supports_resources, transport) in entries {
            servers.insert(
                name.to_string(),
                McpServer {
                    name: name.to_string(),
                    transport,
                    tools: vec![],
                    supports_resources,
                },
            );
        }
        Self {
            servers,
            next_id: AtomicU64::new(10),
            elicitation: None,
        }
    }
}

#[cfg(test)]
#[path = "manager_test.rs"]
mod manager_test;
