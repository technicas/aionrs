//! Pre-message phase of the JSON stream protocol.
//!
//! Before the first `Message` command arrives, the host is allowed to send
//! any number of `AddMcpServer` commands to connect additional MCP servers
//! up front. This phase drains those (and only those) commands, then hands
//! off the first non-`AddMcpServer` command it sees to the main dispatch
//! loop in `session.rs`.

use std::collections::HashMap;
use std::sync::Arc;

use aion_agent::engine::AgentEngine;
use aion_agent::output::OutputSink;
use aion_config::config::{McpServerConfig, TransportType};
use aion_mcp::elicitation::ElicitationHandler;
use aion_mcp::manager::McpManager;
use aion_mcp::resources_tools::{ResourceServerCatalog, register_resource_tools_with_catalog};
use aion_mcp::tool_proxy::register_single_server_tools;
use aion_protocol::commands::ProtocolCommand;
use aion_protocol::events::ProtocolEvent;
use aion_protocol::writer::{ProtocolEmitter, ProtocolWriter};
use tokio::sync::mpsc::UnboundedReceiver;

fn to_mcp_server_config(
    transport: &str,
    command: Option<String>,
    args: Option<Vec<String>>,
    env: Option<HashMap<String, String>>,
    url: Option<String>,
    headers: Option<HashMap<String, String>>,
) -> Result<McpServerConfig, String> {
    let transport_type = match transport {
        "stdio" => TransportType::Stdio,
        "sse" => TransportType::Sse,
        "streamable-http" | "streamable_http" => TransportType::StreamableHttp,
        other => return Err(format!("unknown transport: {other}")),
    };
    Ok(McpServerConfig {
        transport: transport_type,
        command,
        args,
        env,
        url,
        headers,
        deferred: Some(false),
        startup_timeout_ms: None,
    })
}

/// Outcome of draining the pre-message phase.
pub(super) enum PreMessageOutcome {
    /// A `Stop` command was received before any `Message` — the caller
    /// should shut down immediately without entering the main loop.
    Stop,
    /// The phase ended because a non-`AddMcpServer` command arrived (or the
    /// channel closed). Carries any MCP managers connected during the phase
    /// plus the command that ended it (`None` if the channel closed).
    Continue {
        dynamic_managers: Vec<Arc<McpManager>>,
        next_command: Option<Box<ProtocolCommand>>,
    },
}

/// Drain `AddMcpServer` commands until a `Stop` or a different command
/// arrives.
pub(super) async fn run(
    cmd_rx: &mut UnboundedReceiver<ProtocolCommand>,
    engine: &mut AgentEngine,
    output: &Arc<dyn OutputSink>,
    writer: &Arc<ProtocolWriter>,
    initial_managers: &[Arc<McpManager>],
    elicitation_handler: Option<Arc<dyn ElicitationHandler>>,
) -> PreMessageOutcome {
    let mut dynamic_managers: Vec<Arc<McpManager>> = Vec::new();
    // Shared view over the startup manager(s) plus every dynamic manager, so
    // ListMcpResources / ReadMcpResource cover servers added at runtime too.
    let resource_catalog = ResourceServerCatalog::from_managers(initial_managers);

    while let Some(cmd) = cmd_rx.recv().await {
        match cmd {
            ProtocolCommand::AddMcpServer {
                name,
                transport,
                command,
                args,
                env,
                url,
                headers,
            } => {
                tracing::info!(target: "aion_mcp", %name, %transport, ?command, "AddMcpServer received");
                let config = match to_mcp_server_config(&transport, command, args, env, url, headers) {
                    Ok(c) => c,
                    Err(e) => {
                        output.emit_error(&format!("AddMcpServer '{name}': {e}"));
                        continue;
                    }
                };

                let mut single_configs = HashMap::new();
                single_configs.insert(name.clone(), config.clone());
                tracing::info!(target: "aion_mcp", %name, "connecting to mcp server");
                match McpManager::connect_all_with_elicitation(&single_configs, elicitation_handler.clone()).await {
                    Ok(mgr) => {
                        let tool_names: Vec<String> = mgr.all_tools().iter().map(|(_, t)| t.name.clone()).collect();
                        tracing::info!(target: "aion_mcp", %name, tools = tool_names.len(), "mcp server connected");
                        let mgr_arc = Arc::new(mgr);
                        let builtin_names = engine.tool_names();
                        register_single_server_tools(
                            engine.registry_mut(),
                            &mgr_arc,
                            &name,
                            &builtin_names,
                            config.deferred.unwrap_or(true),
                        );
                        // REQ-051 follow-up: expose ListMcpResources /
                        // ReadMcpResource once any server declares resources;
                        // when already registered, refresh them with the
                        // catalog so they see dynamically added servers too.
                        let resource_tools =
                            register_resource_tools_with_catalog(engine.registry_mut(), &resource_catalog, &mgr_arc);
                        // ToolSearch keeps a snapshot of deferred tool defs;
                        // refresh it so dynamically registered deferred tools
                        // (resource tools, deferred MCP tools) are discoverable.
                        engine.refresh_tool_search_defs();
                        tracing::info!(
                            target: "aion_mcp",
                            %name,
                            resource_tools_registered = resource_tools,
                            "AddMcpServer dynamic registration complete"
                        );
                        dynamic_managers.push(mgr_arc);
                        let _ = writer.emit(&ProtocolEvent::McpReady {
                            name,
                            tools: tool_names,
                        });
                    }
                    Err(e) => {
                        tracing::warn!(target: "aion_mcp", %name, error = %e, "mcp server connection failed");
                        output.emit_error(&format!("AddMcpServer '{name}' failed: {e}"));
                    }
                }
            }
            ProtocolCommand::Stop => return PreMessageOutcome::Stop,
            other => {
                return PreMessageOutcome::Continue {
                    dynamic_managers,
                    next_command: Some(Box::new(other)),
                };
            }
        }
    }

    PreMessageOutcome::Continue {
        dynamic_managers,
        next_command: None,
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    use aion_agent::engine::AgentEngine;
    use aion_agent::output::null_sink::NullSink;
    use aion_config::compact::CompactConfig;
    use aion_config::compat::ProviderCompat;
    use aion_config::config::{Config, McpConfig, ProviderType, SessionConfig, SkillsPermissionConfig, ToolsConfig};
    use aion_config::file_cache::FileCacheConfig;
    use aion_config::hooks::HooksConfig;
    use aion_config::logging::LoggingConfig;
    use aion_config::plan::PlanConfig;
    use aion_config::shell::ShellConfig;
    use aion_protocol::writer::ProtocolWriter;
    use aion_tools::registry::ToolRegistry;
    use tokio::sync::mpsc;

    use super::*;

    fn test_config() -> Config {
        Config {
            provider_label: "anthropic".to_string(),
            memory_dir: None,
            provider: ProviderType::Anthropic,
            api_key: "test-key".to_string(),
            base_url: "http://localhost:0".to_string(),
            model: "test-model".to_string(),
            max_tokens: Some(1024),
            max_turns: Some(4),
            max_tool_call_malformed_turns: Some(3),
            max_tool_call_failure_turns: Some(3),
            system_prompt: None,
            thinking: None,
            prompt_caching: false,
            compat: ProviderCompat::anthropic_defaults(),
            tools: ToolsConfig {
                auto_approve: true,
                allow_list: vec![],
                write_allow_paths: vec![],
                exec_command_requires_explicit_approval: false,
                exec_auto_background_ms: 30_000,
                exec_sleep_guard_ms: 10_000,
                skills: SkillsPermissionConfig::default(),
            },
            session: SessionConfig {
                enabled: false,
                directory: "/tmp/aionrs-cli-test-sessions".to_string(),
                max_sessions: 1,
            },
            compact: CompactConfig::default(),
            memory: Default::default(),
            session_memory: Default::default(),
            plan: PlanConfig::default(),
            subagent: Default::default(),
            agents: Default::default(),
            lsp: Default::default(),
            shell: ShellConfig::default(),
            file_cache: FileCacheConfig::default(),
            hooks: HooksConfig::default(),
            trust_project_hooks: false,
            bedrock: None,
            vertex: None,
            mcp: McpConfig::default(),
            logging: LoggingConfig::default(),
        }
    }

    fn test_engine() -> AgentEngine {
        let mut registry = ToolRegistry::new();
        let defs = registry.to_tool_defs();
        registry.register(Box::new(aion_tools::tool_search::ToolSearchTool::new(defs)));
        AgentEngine::new(test_config(), registry, Arc::new(NullSink), std::env::temp_dir())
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

    fn json_response(body: &str) -> Vec<u8> {
        format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            body.len(),
            body
        )
        .into_bytes()
    }

    /// In-process Streamable-HTTP MCP server. `with_resources` controls whether
    /// the server declares the resources capability.
    async fn spawn_mcp_server(with_resources: bool) -> (String, Arc<AtomicBool>) {
        let stop = Arc::new(AtomicBool::new(false));
        let stop_flag = Arc::clone(&stop);
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let url = format!("http://{addr}/mcp");
        tokio::spawn(async move {
            loop {
                if stop_flag.load(Ordering::Acquire) {
                    break;
                }
                let Ok(Ok((mut socket, _))) =
                    tokio::time::timeout(std::time::Duration::from_millis(200), listener.accept()).await
                else {
                    continue;
                };
                let request = read_http_request(&mut socket).await;
                let response = if request.contains("\"method\":\"initialize\"") {
                    let capabilities = if with_resources {
                        r#"{"tools":{},"resources":{}}"#
                    } else {
                        r#"{"tools":{}}"#
                    };
                    json_response(&format!(
                        r#"{{"jsonrpc":"2.0","id":1,"result":{{"protocolVersion":"2025-03-26","capabilities":{capabilities},"serverInfo":{{"name":"dyn","version":"1"}}}}}}"#
                    ))
                } else if request.contains("\"method\":\"tools/list\"") {
                    json_response(r#"{"jsonrpc":"2.0","id":2,"result":{"tools":[]}}"#)
                } else if request.contains("\"method\":\"resources/list\"") {
                    json_response(
                        r#"{"jsonrpc":"2.0","id":10,"result":{"resources":[{"uri":"doc://a","name":"Doc A"}]}}"#,
                    )
                } else if request.contains("\"method\":\"resources/templates/list\"") {
                    json_response(
                        r#"{"jsonrpc":"2.0","id":11,"result":{"resourceTemplates":[{"uriTemplate":"doc://{id}","name":"Doc Template","mimeType":"text/plain"}]}}"#,
                    )
                } else {
                    b"HTTP/1.1 202 Accepted\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_vec()
                };
                let _ = socket.write_all(&response).await;
                let _ = socket.flush().await;
            }
        });
        (url, stop)
    }

    fn add_server_command(name: &str, url: &str) -> ProtocolCommand {
        ProtocolCommand::AddMcpServer {
            name: name.to_string(),
            transport: "streamable-http".to_string(),
            command: None,
            args: None,
            env: None,
            url: Some(url.to_string()),
            headers: None,
        }
    }

    #[tokio::test]
    async fn dynamic_add_mcp_server_with_resources_registers_resource_tools_and_refreshes_tool_search() {
        let (url, stop) = spawn_mcp_server(true).await;
        let mut engine = test_engine();
        let output: Arc<dyn OutputSink> = Arc::new(NullSink);
        let writer = Arc::new(ProtocolWriter::new());
        let (tx, mut rx) = mpsc::unbounded_channel();
        tx.send(add_server_command("dyn", &url)).unwrap();
        drop(tx);

        let outcome = run(&mut rx, &mut engine, &output, &writer, &[], None).await;
        let PreMessageOutcome::Continue {
            dynamic_managers,
            next_command,
        } = outcome
        else {
            panic!("expected Continue outcome");
        };
        assert!(next_command.is_none());
        assert_eq!(dynamic_managers.len(), 1);

        let names = engine.tool_names();
        assert!(names.iter().any(|n| n == "ListMcpResources"), "names: {names:?}");
        assert!(names.iter().any(|n| n == "ReadMcpResource"), "names: {names:?}");

        // Resource tools are deferred: ToolSearch must find the refreshed catalog entry.
        let search = engine.registry_mut().get("ToolSearch").expect("ToolSearch present");
        let found = search.execute(serde_json::json!({"query": "ListMcpResources"})).await;
        assert!(!found.is_error, "{}", found.content);
        assert!(found.content.contains("ListMcpResources"), "{}", found.content);

        // And the registered tools see the dynamic server's resources + templates.
        let list = engine.registry_mut().get("ListMcpResources").expect("list tool");
        let listed = list.execute(serde_json::json!({})).await;
        assert!(!listed.is_error, "{}", listed.content);
        assert!(listed.content.contains("dyn | doc://a | Doc A"), "{}", listed.content);
        assert!(
            listed
                .content
                .contains("dyn | template | doc://{id} | Doc Template | text/plain | -"),
            "{}",
            listed.content
        );
        stop.store(true, Ordering::Release);
    }

    #[tokio::test]
    async fn dynamic_add_mcp_server_without_resources_does_not_register_resource_tools() {
        let (url, stop) = spawn_mcp_server(false).await;
        let mut engine = test_engine();
        let output: Arc<dyn OutputSink> = Arc::new(NullSink);
        let writer = Arc::new(ProtocolWriter::new());
        let (tx, mut rx) = mpsc::unbounded_channel();
        tx.send(add_server_command("plain", &url)).unwrap();
        drop(tx);

        let outcome = run(&mut rx, &mut engine, &output, &writer, &[], None).await;
        assert!(matches!(outcome, PreMessageOutcome::Continue { .. }));
        stop.store(true, Ordering::Release);

        let names = engine.tool_names();
        assert!(names.iter().any(|n| n == "ToolSearch"));
        assert!(
            !names.iter().any(|n| n == "ListMcpResources" || n == "ReadMcpResource"),
            "servers without resources must not register the resource tools: {names:?}"
        );
    }

    #[tokio::test]
    async fn already_registered_resource_tools_are_refreshed_with_dynamic_server() {
        // Simulate a startup resource manager (empty manager) whose tools were
        // registered at bootstrap; adding a dynamic resource server must make
        // those tools see it without duplicating registrations.
        let (url, stop) = spawn_mcp_server(true).await;
        let mut engine = test_engine();
        let initial: Arc<McpManager> = Arc::new(McpManager::connect_all(&HashMap::new()).await.unwrap());
        {
            let registry = engine.registry_mut();
            registry.register(Box::new(aion_mcp::resources_tools::ListMcpResourcesTool::new(
                Arc::clone(&initial),
            )));
            registry.register(Box::new(aion_mcp::resources_tools::ReadMcpResourceTool::new(
                Arc::clone(&initial),
            )));
        }
        let output: Arc<dyn OutputSink> = Arc::new(NullSink);
        let writer = Arc::new(ProtocolWriter::new());
        let (tx, mut rx) = mpsc::unbounded_channel();
        tx.send(add_server_command("dyn", &url)).unwrap();
        drop(tx);

        let _ = run(&mut rx, &mut engine, &output, &writer, &[Arc::clone(&initial)], None).await;

        let names = engine.tool_names();
        assert_eq!(
            names.iter().filter(|n| *n == "ListMcpResources").count(),
            1,
            "registration must stay idempotent: {names:?}"
        );
        let list = engine.registry_mut().get("ListMcpResources").expect("list tool");
        let listed = list.execute(serde_json::json!({})).await;
        assert!(!listed.is_error, "{}", listed.content);
        assert!(listed.content.contains("dyn | doc://a | Doc A"), "{}", listed.content);
        stop.store(true, Ordering::Release);
    }
}
