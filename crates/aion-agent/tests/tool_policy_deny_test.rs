//! Integration coverage for `ToolPolicy::Deny` through the full
//! `AgentBootstrap::build()` pipeline (P5-459 / BUG-122 follow-up).
//!
//! The fixture creates a real project skill on disk and an in-process
//! Streamable-HTTP MCP server exposing a deferred tool. With `deny(["Skill"])`
//! the built engine/prompt/ToolSearch must hide the skill while keeping the
//! regular tools and dynamically registered MCP tools available.

mod common;

use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use serde_json::json;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::mpsc;

use aion_agent::bootstrap::AgentBootstrap;
use aion_agent::output::OutputSink;
use aion_agent::output::null_sink::NullSink;
use aion_agent::tool_policy::ToolPolicy;
use aion_config::config::{McpConfig, McpServerConfig, TransportType};
use aion_providers::{LlmProvider, ProviderError};
use aion_types::llm::{LlmEvent, LlmRequest};
use aion_types::message::{StopReason, TokenUsage};

use common::test_config;

const SKILL_NAME: &str = "deny-policy-probe";
const SKILL_DESCRIPTION: &str = "DENY_POLICY_SKILL_DESCRIPTION";
const SKILL_BODY: &str = "DENY_POLICY_SKILL_BODY";

#[derive(Debug, Clone)]
struct RecordedRequest {
    system: String,
    tools: Vec<(String, bool)>,
}

#[derive(Default)]
struct CapturingProvider {
    requests: Mutex<Vec<RecordedRequest>>,
}

impl CapturingProvider {
    fn recorded(&self) -> Vec<RecordedRequest> {
        self.requests.lock().unwrap().clone()
    }
}

#[async_trait]
impl LlmProvider for CapturingProvider {
    async fn stream(&self, request: &LlmRequest) -> Result<mpsc::Receiver<LlmEvent>, ProviderError> {
        self.requests.lock().unwrap().push(RecordedRequest {
            system: request.system.clone(),
            tools: request
                .tools
                .iter()
                .map(|tool| (tool.name.clone(), tool.deferred))
                .collect(),
        });

        let (tx, rx) = mpsc::channel(4);
        let _ = tx.try_send(LlmEvent::TextDelta("ok".to_string()));
        let _ = tx.try_send(LlmEvent::Done {
            stop_reason: StopReason::EndTurn,
            usage: TokenUsage::default(),
        });
        Ok(rx)
    }
}

fn null_output() -> Arc<dyn OutputSink> {
    Arc::new(NullSink)
}

fn write_skill_fixture(workspace: &Path) {
    std::fs::create_dir(workspace.join(".git")).unwrap();
    let skill_dir = workspace.join(".aionrs").join("skills").join(SKILL_NAME);
    std::fs::create_dir_all(&skill_dir).unwrap();
    std::fs::write(
        skill_dir.join("SKILL.md"),
        format!("---\nname: {SKILL_NAME}\ndescription: {SKILL_DESCRIPTION}\n---\n\n{SKILL_BODY}\n"),
    )
    .unwrap();
}

fn sse_response(json_rpc: &str, session_id: &str) -> Vec<u8> {
    let body = format!("event: message\ndata: {json_rpc}\n\n");
    let mut head = String::from("HTTP/1.1 200 OK\r\n");
    head.push_str("Content-Type: text/event-stream\r\n");
    head.push_str(&format!("mcp-session-id: {session_id}\r\n"));
    head.push_str(&format!("Content-Length: {}\r\n", body.len()));
    head.push_str("Connection: close\r\n\r\n");
    head.push_str(&body);
    head.into_bytes()
}

fn accepted_202() -> Vec<u8> {
    b"HTTP/1.1 202 Accepted\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_vec()
}

async fn read_http_request(socket: &mut tokio::net::TcpStream) -> String {
    let mut buf = Vec::new();
    let mut tmp = [0u8; 1024];
    let header_end = loop {
        let Ok(n) = socket.read(&mut tmp).await else {
            return String::from_utf8_lossy(&buf).into_owned();
        };
        if n == 0 {
            return String::from_utf8_lossy(&buf).into_owned();
        }
        buf.extend_from_slice(&tmp[..n]);
        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break pos + 4;
        }
    };
    let headers = String::from_utf8_lossy(&buf[..header_end]).to_lowercase();
    let content_length = headers
        .lines()
        .find_map(|line| line.strip_prefix("content-length:"))
        .and_then(|value| value.trim().parse::<usize>().ok())
        .unwrap_or(0);
    while buf.len() < header_end + content_length {
        let Ok(n) = socket.read(&mut tmp).await else {
            break;
        };
        if n == 0 {
            break;
        }
        buf.extend_from_slice(&tmp[..n]);
    }
    String::from_utf8_lossy(&buf).into_owned()
}

/// Start an in-process Streamable-HTTP MCP server exposing one deferred tool
/// named `tool`. Two MCP server configs pointing at this server trigger the
/// cross-server collision prefixing, yielding `mcp__srv_tool` and
/// `mcp__other_tool` in the registry.
async fn spawn_deferred_mcp_server() -> (String, tokio::task::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let url = format!("http://{addr}/mcp");
    let handle = tokio::spawn(async move {
        loop {
            let Ok((mut socket, _)) = listener.accept().await else {
                break;
            };
            let request = read_http_request(&mut socket).await;
            let response = if request.contains("tools/list") {
                sse_response(
                    r#"{"jsonrpc":"2.0","id":2,"result":{"tools":[{"name":"tool","description":"Deferred MCP probe tool","inputSchema":{"type":"object"}}]}}"#,
                    "session-probe",
                )
            } else if request.contains("\"initialize\"") {
                sse_response(
                    r#"{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":"2025-03-26","capabilities":{"tools":{}},"serverInfo":{"name":"probe-mcp","version":"1.0"}}}"#,
                    "session-probe",
                )
            } else {
                accepted_202()
            };
            let _ = socket.write_all(&response).await;
            let _ = socket.flush().await;
        }
    });
    (url, handle)
}

fn mcp_server_config(url: &str) -> McpServerConfig {
    McpServerConfig {
        transport: TransportType::StreamableHttp,
        command: None,
        args: None,
        env: None,
        url: Some(url.to_string()),
        headers: None,
        deferred: Some(true),
        startup_timeout_ms: Some(5_000),
    }
}

async fn build_engine_with_policy(
    workspace: &Path,
    url: &str,
    policy: ToolPolicy,
    provider: Arc<CapturingProvider>,
) -> aion_agent::engine::AgentEngine {
    let mut config = test_config();
    config.mcp = McpConfig {
        servers: HashMap::from([
            ("srv".to_string(), mcp_server_config(url)),
            ("other".to_string(), mcp_server_config(url)),
        ]),
    };
    let provider_dyn: Arc<dyn LlmProvider> = provider;
    AgentBootstrap::new(config, workspace.to_string_lossy().to_string(), null_output())
        .provider(provider_dyn)
        .tool_policy(policy)
        .build()
        .await
        .expect("bootstrap with fake MCP server should succeed")
        .engine
}

#[tokio::test]
async fn deny_skill_hides_skill_everywhere_but_keeps_other_and_mcp_tools() {
    let workspace = tempfile::tempdir().unwrap();
    write_skill_fixture(workspace.path());
    let (url, server_handle) = spawn_deferred_mcp_server().await;

    let provider = Arc::new(CapturingProvider::default());
    let mut engine = build_engine_with_policy(
        workspace.path(),
        &url,
        ToolPolicy::deny(["Skill"]),
        Arc::clone(&provider),
    )
    .await;

    // Registry: Skill absent; regular tools and dynamically registered MCP
    // tools present.
    let names = engine.tool_names();
    assert!(
        !names.iter().any(|name| name == "Skill"),
        "Skill must be absent: {names:?}"
    );
    for expected in ["Read", "Spawn", "ToolSearch", "mcp__srv_tool", "mcp__other_tool"] {
        assert!(
            names.iter().any(|name| name == expected),
            "expected tool {expected} in {names:?}"
        );
    }

    let result = engine
        .run("hello", "msg-1")
        .await
        .expect("engine run with deny policy should succeed");
    assert_eq!(result.text, "ok");

    let recorded = provider.recorded();
    assert_eq!(recorded.len(), 1, "one model request expected");
    let request = &recorded[0];

    // Prompt: the real on-disk skill is neither listed nor advertised via the
    // Skill tool.
    assert!(
        !request.system.contains(SKILL_NAME),
        "denied skill must not be listed in the system prompt"
    );
    assert!(
        !request.system.contains(SKILL_DESCRIPTION),
        "denied skill description must not appear in the system prompt"
    );
    assert!(
        !request.system.contains(SKILL_BODY),
        "denied skill body must not appear in the system prompt"
    );
    assert!(
        !request.system.contains("Skill tool"),
        "denied Skill tool must not be advertised in the system prompt"
    );

    // Tool definitions: Skill absent, built-ins and deferred MCP tools present.
    let tool_names: Vec<&str> = request.tools.iter().map(|(name, _)| name.as_str()).collect();
    assert!(
        !tool_names.contains(&"Skill"),
        "Skill must not be advertised: {tool_names:?}"
    );
    assert!(tool_names.contains(&"Read"), "Read must be advertised: {tool_names:?}");
    assert!(
        tool_names.contains(&"Spawn"),
        "Spawn must be advertised: {tool_names:?}"
    );
    assert!(
        tool_names.contains(&"mcp__srv_tool"),
        "MCP tool mcp__srv_tool must be advertised: {tool_names:?}"
    );
    assert!(
        request
            .tools
            .iter()
            .any(|(name, deferred)| name == "mcp__srv_tool" && *deferred),
        "mcp__srv_tool must remain deferred"
    );

    // ToolSearch: denied skill is not discoverable; deferred MCP tools are.
    let registry = engine.registry_mut();
    let tool_search = registry.get("ToolSearch").expect("ToolSearch must be registered");
    let skill_search = tool_search.execute(json!({"query": SKILL_NAME})).await;
    assert!(
        skill_search.content.starts_with("No deferred tools matching"),
        "denied skill must not be discoverable via ToolSearch: {}",
        skill_search.content
    );
    let skill_tool_search = tool_search.execute(json!({"query": "Skill"})).await;
    assert!(
        !skill_tool_search.content.contains("\"name\": \"Skill\""),
        "denied Skill tool must not be discoverable via ToolSearch: {}",
        skill_tool_search.content
    );
    let mcp_search = tool_search.execute(json!({"query": "mcp__srv_tool"})).await;
    assert!(
        mcp_search.content.contains("mcp__srv_tool"),
        "deferred MCP tool must be discoverable via ToolSearch: {}",
        mcp_search.content
    );
    let mcp_desc_search = tool_search.execute(json!({"query": "deferred mcp probe"})).await;
    assert!(
        mcp_desc_search.content.contains("mcp__srv_tool") && mcp_desc_search.content.contains("mcp__other_tool"),
        "all deferred MCP tools must be discoverable via ToolSearch: {}",
        mcp_desc_search.content
    );

    // Control: without the deny policy the same fixture exposes the skill and
    // advertises the Skill tool, proving the assertions above are not vacuous.
    let control_provider = Arc::new(CapturingProvider::default());
    let mut control_engine = build_engine_with_policy(
        workspace.path(),
        &url,
        ToolPolicy::Unrestricted,
        Arc::clone(&control_provider),
    )
    .await;
    let control_names = control_engine.tool_names();
    assert!(
        control_names.iter().any(|name| name == "Skill"),
        "control build must register Skill: {control_names:?}"
    );
    control_engine
        .run("hello", "msg-2")
        .await
        .expect("control engine run should succeed");
    let control_recorded = control_provider.recorded();
    assert_eq!(control_recorded.len(), 1);
    let control_prompt = &control_recorded[0].system;
    assert!(
        control_prompt.contains(SKILL_NAME),
        "control prompt must list the on-disk skill (fixture sanity)"
    );
    assert!(
        control_prompt.contains("Skill tool"),
        "control prompt must advertise the Skill tool"
    );

    server_handle.abort();
}
