//! MCP resource tools: `ListMcpResources` and `ReadMcpResource` (REQ-051).
//!
//! Read-only, deferred tools that expose MCP server `resources/list`,
//! `resources/templates/list` and `resources/read` to the model. Internal
//! `skill://` resources are never exposed. Binary blobs are summarized (never
//! injected as base64); text is bounded; per-server errors are reported
//! without failing the whole listing.
//!
//! Both tools read from a shared [`ResourceServerCatalog`] so servers added
//! dynamically via JSON-stream `AddMcpServer` are covered by the same tools
//! that were registered at startup (or registered on first dynamic server
//! that supports resources).

use std::sync::{Arc, PoisonError, RwLock};

use async_trait::async_trait;
use serde_json::{Value, json};

use aion_protocol::events::ToolCategory;
use aion_tools::Tool;
use aion_tools::registry::ToolRegistry;
use aion_types::tool::{JsonSchema, ToolResult};

use crate::manager::{McpManager, ResourceRead};
use crate::transport::McpError;

pub const LIST_MCP_RESOURCES_TOOL_NAME: &str = "ListMcpResources";
pub const READ_MCP_RESOURCE_TOOL_NAME: &str = "ReadMcpResource";

/// Character cap for ListMcpResources output.
pub const LIST_RESOURCES_MAX_CHARS: usize = 20_000;
/// Default character cap for ReadMcpResource text.
pub const READ_RESOURCE_DEFAULT_MAX_CHARS: usize = 20_000;
/// Minimum accepted `max_chars` for ReadMcpResource.
pub const READ_RESOURCE_MIN_MAX_CHARS: usize = 1_000;
/// Maximum accepted `max_chars` for ReadMcpResource.
pub const READ_RESOURCE_MAX_MAX_CHARS: usize = 50_000;
/// Maximum description length shown per resource in listings.
const MAX_DESCRIPTION_CHARS: usize = 120;
/// Maximum resource templates listed per server (extra entries are noted).
pub const MAX_TEMPLATES_PER_SERVER: usize = 50;

fn truncate_chars(text: &str, max_chars: usize) -> String {
    let mut chars = text.chars();
    let prefix: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        format!("{prefix}...")
    } else {
        prefix
    }
}

fn bounded_text(text: &str, max_chars: usize, truncated_note: &str) -> String {
    if text.chars().count() <= max_chars {
        return text.to_owned();
    }
    let prefix: String = text.chars().take(max_chars).collect();
    format!("{prefix}\n{truncated_note}")
}

fn is_internal_skill_uri(uri: &str) -> bool {
    uri.starts_with("skill://")
}

/// Shared view over every [`McpManager`] that can contribute MCP resources:
/// the startup manager plus managers created by dynamic `AddMcpServer`.
#[derive(Clone, Default)]
pub struct ResourceServerCatalog {
    managers: Arc<RwLock<Vec<Arc<McpManager>>>>,
}

impl ResourceServerCatalog {
    pub fn new(manager: Arc<McpManager>) -> Self {
        Self {
            managers: Arc::new(RwLock::new(vec![manager])),
        }
    }

    pub fn from_managers(managers: &[Arc<McpManager>]) -> Self {
        let catalog = Self::default();
        for manager in managers {
            catalog.add(Arc::clone(manager));
        }
        catalog
    }

    /// Add a manager to the catalog (deduplicated by `Arc` identity).
    pub fn add(&self, manager: Arc<McpManager>) {
        let mut managers = self.managers.write().unwrap_or_else(PoisonError::into_inner);
        if !managers.iter().any(|existing| Arc::ptr_eq(existing, &manager)) {
            managers.push(manager);
        }
    }

    fn managers(&self) -> Vec<Arc<McpManager>> {
        self.managers.read().unwrap_or_else(PoisonError::into_inner).clone()
    }

    /// All connected server names across managers, sorted and deduplicated.
    pub fn server_names(&self) -> Vec<String> {
        let mut names: Vec<String> = self
            .managers()
            .iter()
            .flat_map(|manager| manager.server_names())
            .collect();
        names.sort();
        names.dedup();
        names
    }

    fn find_manager(&self, server: &str) -> Option<Arc<McpManager>> {
        self.managers()
            .into_iter()
            .find(|manager| manager.server_names().iter().any(|name| name == server))
    }

    /// Whether any connected server declared the resources capability.
    pub fn any_server_supports_resources(&self) -> bool {
        self.managers()
            .iter()
            .any(|manager| manager.any_server_supports_resources())
    }
}

/// Register `ListMcpResources` / `ReadMcpResource` with the shared `catalog`.
///
/// Used after connecting a dynamic `AddMcpServer` server: the manager is
/// always added to the catalog; when the tools already exist they are replaced
/// with catalog-backed instances (covering every manager added so far), and
/// when they do not exist yet they are registered only if some server declares
/// the resources capability. Returns `true` when the tools were registered or
/// refreshed by this call.
pub fn register_resource_tools_with_catalog(
    registry: &mut ToolRegistry,
    catalog: &ResourceServerCatalog,
    manager: &Arc<McpManager>,
) -> bool {
    catalog.add(Arc::clone(manager));
    let has_list = registry.get(LIST_MCP_RESOURCES_TOOL_NAME).is_some();
    let has_read = registry.get(READ_MCP_RESOURCE_TOOL_NAME).is_some();
    if has_list && has_read {
        registry.insert_or_replace(Box::new(ListMcpResourcesTool::with_catalog(catalog.clone())));
        registry.insert_or_replace(Box::new(ReadMcpResourceTool::with_catalog(catalog.clone())));
        return true;
    }
    if !catalog.any_server_supports_resources() {
        return false;
    }
    if !has_list {
        registry.register(Box::new(ListMcpResourcesTool::with_catalog(catalog.clone())));
    }
    if !has_read {
        registry.register(Box::new(ReadMcpResourceTool::with_catalog(catalog.clone())));
    }
    true
}

/// `ListMcpResources`: list resources and resource templates across connected
/// MCP servers.
pub struct ListMcpResourcesTool {
    catalog: ResourceServerCatalog,
}

impl ListMcpResourcesTool {
    pub fn new(manager: Arc<McpManager>) -> Self {
        Self {
            catalog: ResourceServerCatalog::new(manager),
        }
    }

    pub fn with_catalog(catalog: ResourceServerCatalog) -> Self {
        Self { catalog }
    }

    async fn run(&self, input: &Value) -> Result<String, String> {
        let requested_server = match input.get("server") {
            None | Some(Value::Null) => None,
            Some(Value::String(value)) => {
                let trimmed = value.trim();
                if trimmed.is_empty() {
                    None
                } else {
                    Some(trimmed.to_owned())
                }
            }
            Some(_) => return Err("`server` must be a string".to_owned()),
        };

        let server_names = self.catalog.server_names();

        let targets: Vec<String> = if let Some(server) = requested_server {
            if !server_names.contains(&server) {
                return Err(format!(
                    "MCP server not found: {server} (connected: {})",
                    if server_names.is_empty() {
                        "none".to_owned()
                    } else {
                        server_names.join(", ")
                    }
                ));
            }
            vec![server]
        } else {
            server_names
        };

        let mut lines: Vec<String> = Vec::new();
        for server in targets {
            let Some(manager) = self.catalog.find_manager(&server) else {
                lines.push(format!("[{server}] resources not supported"));
                continue;
            };
            if !manager.server_supports_resources(&server) {
                lines.push(format!("[{server}] resources not supported"));
                continue;
            }
            match manager.list_resources(&server).await {
                Ok(resources) => {
                    for resource in resources {
                        if is_internal_skill_uri(&resource.uri) {
                            continue;
                        }
                        let name = resource.name.as_deref().unwrap_or("-");
                        let mime = resource.mime_type.as_deref().unwrap_or("-");
                        let description = resource
                            .description
                            .as_deref()
                            .map(|text| truncate_chars(text.trim(), MAX_DESCRIPTION_CHARS))
                            .filter(|text| !text.is_empty())
                            .unwrap_or_else(|| "-".to_owned());
                        lines.push(format!("{server} | {} | {name} | {mime} | {description}", resource.uri));
                    }
                }
                Err(error) => {
                    lines.push(format!("[{server}] error: {error}"));
                    continue;
                }
            }
            match manager.list_resource_templates(&server).await {
                Ok(templates) => {
                    let total = templates.len();
                    let mut shown = 0usize;
                    for template in templates {
                        if is_internal_skill_uri(&template.uri_template) {
                            continue;
                        }
                        if shown >= MAX_TEMPLATES_PER_SERVER {
                            break;
                        }
                        shown += 1;
                        let name = template.name.as_deref().unwrap_or("-");
                        let mime = template.mime_type.as_deref().unwrap_or("-");
                        let description = template
                            .description
                            .as_deref()
                            .map(|text| truncate_chars(text.trim(), MAX_DESCRIPTION_CHARS))
                            .filter(|text| !text.is_empty())
                            .unwrap_or_else(|| "-".to_owned());
                        lines.push(format!(
                            "{server} | template | {} | {name} | {mime} | {description}",
                            template.uri_template
                        ));
                    }
                    if total > shown {
                        lines.push(format!(
                            "[{server}] templates truncated: {} more not shown",
                            total - shown
                        ));
                    }
                }
                // Server does not implement resources/templates/list: treat as
                // "no templates" (the resources capability does not require it).
                Err(McpError::JsonRpc { code: -32601, .. }) => {}
                Err(error) => lines.push(format!("[{server}] templates error: {error}")),
            }
        }

        if lines.is_empty() {
            return Ok("No MCP resources found".to_owned());
        }
        Ok(bounded_text(
            &lines.join("\n"),
            LIST_RESOURCES_MAX_CHARS,
            &format!(
                "[truncated: output exceeded {LIST_RESOURCES_MAX_CHARS} characters; specify server or narrow the query]"
            ),
        ))
    }
}

#[async_trait]
impl Tool for ListMcpResourcesTool {
    fn name(&self) -> &str {
        LIST_MCP_RESOURCES_TOOL_NAME
    }

    fn description(&self) -> &str {
        "List resources and resource templates exposed by connected MCP servers (`resources/list`, `resources/templates/list`). \
         Returns one line per resource: server | uri | name | mime type | description, and for servers that provide templates \
         one line per template: server | template | uriTemplate | name | mime type | description. \
         Servers without the resources capability or with request errors are reported per server; \
         internal skill:// URIs are never listed. Optionally pass `server` to filter to one server."
    }

    fn input_schema(&self) -> JsonSchema {
        json!({
            "type": "object",
            "properties": {
                "server": {
                    "type": "string",
                    "description": "Optional MCP server name to list resources from; default lists all connected servers"
                }
            },
            "required": []
        })
    }

    fn is_concurrency_safe(&self, _input: &Value) -> bool {
        true
    }

    fn is_deferred(&self) -> bool {
        true
    }

    async fn execute(&self, input: Value) -> ToolResult {
        match self.run(&input).await {
            Ok(content) => ToolResult {
                content,
                is_error: false,
            },
            Err(message) => ToolResult {
                content: format!("ListMcpResources error: {message}"),
                is_error: true,
            },
        }
    }

    fn max_result_size(&self) -> usize {
        LIST_RESOURCES_MAX_CHARS
    }

    fn category(&self) -> ToolCategory {
        ToolCategory::Info
    }

    fn describe(&self, input: &Value) -> String {
        match input
            .get("server")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            Some(server) => format!("List MCP resources from server {server}"),
            None => "List MCP resources".to_owned(),
        }
    }
}

/// `ReadMcpResource`: read one MCP resource (or template instance) by URI.
pub struct ReadMcpResourceTool {
    catalog: ResourceServerCatalog,
}

impl ReadMcpResourceTool {
    pub fn new(manager: Arc<McpManager>) -> Self {
        Self {
            catalog: ResourceServerCatalog::new(manager),
        }
    }

    pub fn with_catalog(catalog: ResourceServerCatalog) -> Self {
        Self { catalog }
    }

    async fn run(&self, input: &Value) -> Result<String, String> {
        let server = input
            .get("server")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .ok_or_else(|| "Missing required parameter: server".to_owned())?;
        let uri = input
            .get("uri")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .ok_or_else(|| "Missing required parameter: uri".to_owned())?;

        if is_internal_skill_uri(uri) {
            return Err("skill:// resources are internal and cannot be read with ReadMcpResource".to_owned());
        }

        let max_chars = match input.get("max_chars") {
            None | Some(Value::Null) => READ_RESOURCE_DEFAULT_MAX_CHARS,
            Some(value) => {
                let Some(raw) = value.as_i64() else {
                    return Err(format!(
                        "`max_chars` must be an integer between {READ_RESOURCE_MIN_MAX_CHARS} and {READ_RESOURCE_MAX_MAX_CHARS}"
                    ));
                };
                raw.clamp(READ_RESOURCE_MIN_MAX_CHARS as i64, READ_RESOURCE_MAX_MAX_CHARS as i64) as usize
            }
        };

        let Some(manager) = self.catalog.find_manager(server) else {
            return Err(format!("MCP server not found: {server}"));
        };
        if !manager.server_supports_resources(server) {
            return Err(format!("[{server}] resources not supported"));
        }

        match manager.read_resource_content(server, uri).await {
            Ok(ResourceRead::Text(text)) => {
                let total = text.chars().count();
                if total <= max_chars {
                    Ok(text)
                } else {
                    let prefix: String = text.chars().take(max_chars).collect();
                    Ok(format!(
                        "{prefix}\n[truncated: {max_chars} of {total} chars; raise max_chars or read a smaller resource]"
                    ))
                }
            }
            Ok(ResourceRead::Binary { bytes, mime_type }) => {
                let mime = mime_type.as_deref().unwrap_or("application/octet-stream");
                Ok(format!("[binary resource: {mime}, {bytes} bytes]"))
            }
            Err(error) => Err(format!("MCP resource error [{server}] {uri}: {error}")),
        }
    }
}

#[async_trait]
impl Tool for ReadMcpResourceTool {
    fn name(&self) -> &str {
        READ_MCP_RESOURCE_TOOL_NAME
    }

    fn description(&self) -> &str {
        "Read a resource from an MCP server (`resources/read`) by server name and URI. \
         Template URIs listed by ListMcpResources can be instantiated with concrete values and read the same way. \
         Text resources are truncated to `max_chars` (default 20000, range 1000-50000) with a truncation note. \
         Binary (blob) resources return only a summary such as `[binary resource: image/png, 1234 bytes]`. \
         Internal skill:// resources cannot be read."
    }

    fn input_schema(&self) -> JsonSchema {
        json!({
            "type": "object",
            "properties": {
                "server": {
                    "type": "string",
                    "description": "MCP server name that owns the resource"
                },
                "uri": {
                    "type": "string",
                    "description": "Resource URI as returned by ListMcpResources (or a concrete instance of a listed uriTemplate)"
                },
                "max_chars": {
                    "type": "integer",
                    "description": "Maximum characters of text to return (default 20000, range 1000-50000)"
                }
            },
            "required": ["server", "uri"]
        })
    }

    fn is_concurrency_safe(&self, _input: &Value) -> bool {
        true
    }

    fn is_deferred(&self) -> bool {
        true
    }

    async fn execute(&self, input: Value) -> ToolResult {
        match self.run(&input).await {
            Ok(content) => ToolResult {
                content,
                is_error: false,
            },
            Err(message) => ToolResult {
                content: format!("ReadMcpResource error: {message}"),
                is_error: true,
            },
        }
    }

    fn max_result_size(&self) -> usize {
        READ_RESOURCE_MAX_MAX_CHARS
    }

    fn category(&self) -> ToolCategory {
        ToolCategory::Info
    }

    fn describe(&self, input: &Value) -> String {
        let server = input.get("server").and_then(Value::as_str).unwrap_or("?");
        let uri = input.get("uri").and_then(Value::as_str).unwrap_or("?");
        format!("Read MCP resource {uri} from {server}")
    }
}

#[cfg(test)]
#[path = "resources_tools_test.rs"]
mod resources_tools_test;
