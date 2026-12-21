use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use async_trait::async_trait;
use serde_json::Value;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, BufWriter};
use tokio::process::{ChildStdin, ChildStdout};
use tokio::sync::{Mutex, oneshot};
use tokio::task::JoinHandle;

use aion_process::ContainedChild;

use super::{McpError, McpTransport};
use crate::elicitation::{ElicitationHandler, handle_server_request};
use crate::protocol::{JsonRpcRequest, JsonRpcResponse};

type PendingMap = Arc<Mutex<HashMap<u64, oneshot::Sender<Result<JsonRpcResponse, McpError>>>>>;

/// Stdio transport: communicates with MCP server via child process stdin/stdout.
///
/// The child is spawned inside an `aion-process` containment boundary
/// (Windows Job Object / Unix process group), so terminating the transport or
/// dropping it kills the whole process tree — including grandchildren such as
/// the CUA native helper spawned by the dsh wrapper (REQ-052 phase B).
///
/// A background reader task demultiplexes child stdout: JSON-RPC responses
/// resolve pending requests, while server→client requests (for example
/// `elicitation/create`) are answered through the installed
/// [`ElicitationHandler`] and written back to child stdin.
pub struct StdioTransport {
    stdin: Arc<Mutex<BufWriter<ChildStdin>>>,
    pending: PendingMap,
    child: Mutex<ContainedChild>,
    reader: JoinHandle<()>,
    next_id: AtomicU64,
}

impl StdioTransport {
    /// Spawn a contained child process without server-request support
    pub async fn spawn(command: &str, args: &[String], env: &HashMap<String, String>) -> Result<Self, McpError> {
        Self::spawn_with_elicitation(command, args, env, "", None).await
    }

    /// Spawn a contained child process, optionally answering server
    /// `elicitation/create` requests through `elicitation`.
    pub async fn spawn_with_elicitation(
        command: &str,
        args: &[String],
        env: &HashMap<String, String>,
        server_name: &str,
        elicitation: Option<Arc<dyn ElicitationHandler>>,
    ) -> Result<Self, McpError> {
        let mut cmd = tokio::process::Command::new(command);
        cmd.args(args)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::inherit())
            .envs(env);

        let mut child = ContainedChild::spawn(&mut cmd)
            .map_err(|e| McpError::Transport(format!("Failed to spawn '{}': {}", command, e)))?;

        let stdin = child
            .take_stdin()
            .ok_or_else(|| McpError::Transport("Failed to capture child stdin".into()))?;
        let stdout = child
            .take_stdout()
            .ok_or_else(|| McpError::Transport("Failed to capture child stdout".into()))?;

        let stdin = Arc::new(Mutex::new(BufWriter::new(stdin)));
        let pending: PendingMap = Arc::new(Mutex::new(HashMap::new()));
        let reader = tokio::spawn(run_reader(
            BufReader::new(stdout),
            Arc::clone(&stdin),
            Arc::clone(&pending),
            server_name.to_string(),
            elicitation,
        ));

        Ok(Self {
            stdin,
            pending,
            child: Mutex::new(child),
            reader,
            next_id: AtomicU64::new(1),
        })
    }

    /// Get the next request ID
    pub fn next_id(&self) -> u64 {
        self.next_id.fetch_add(1, Ordering::Relaxed)
    }

    /// Send a JSON-RPC message (request or notification) via stdin
    async fn send(&self, req: &JsonRpcRequest) -> Result<(), McpError> {
        let json =
            serde_json::to_string(req).map_err(|e| McpError::Transport(format!("JSON serialize error: {}", e)))?;

        let mut stdin = self.stdin.lock().await;
        stdin
            .write_all(json.as_bytes())
            .await
            .map_err(|e| McpError::Transport(format!("Write to stdin failed: {}", e)))?;
        stdin
            .write_all(b"\n")
            .await
            .map_err(|e| McpError::Transport(format!("Write newline failed: {}", e)))?;
        stdin
            .flush()
            .await
            .map_err(|e| McpError::Transport(format!("Flush stdin failed: {}", e)))?;
        Ok(())
    }
}

impl Drop for StdioTransport {
    fn drop(&mut self) {
        self.reader.abort();
    }
}

/// Background stdout reader: routes responses to pending requests and answers
/// server→client requests.
async fn run_reader(
    mut stdout: BufReader<ChildStdout>,
    stdin: Arc<Mutex<BufWriter<ChildStdin>>>,
    pending: PendingMap,
    server_name: String,
    elicitation: Option<Arc<dyn ElicitationHandler>>,
) {
    let mut line = String::new();
    loop {
        line.clear();
        let bytes_read = match stdout.read_line(&mut line).await {
            Ok(n) => n,
            Err(e) => {
                tracing::warn!(target: "aion_mcp", server = %server_name, error = %e, "mcp stdio read failed");
                break;
            }
        };
        if bytes_read == 0 {
            break;
        }
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let value: Value = match serde_json::from_str(trimmed) {
            Ok(value) => value,
            Err(e) => {
                tracing::warn!(target: "aion_mcp", server = %server_name, error = %e, "mcp stdio line is not JSON");
                continue;
            }
        };

        if let Some(method) = value.get("method").and_then(Value::as_str) {
            // Server→client request (has id) or notification (no id).
            if let Some(id) = value.get("id").and_then(Value::as_u64) {
                let method = method.to_string();
                let params = value.get("params").cloned().unwrap_or(Value::Null);
                let server = server_name.clone();
                let handler = elicitation.clone();
                let stdin = Arc::clone(&stdin);
                tokio::spawn(async move {
                    let response = handle_server_request(id, &server, &method, params, handler).await;
                    let mut writer = stdin.lock().await;
                    let serialized = match serde_json::to_string(&response) {
                        Ok(json) => json,
                        Err(e) => {
                            tracing::warn!(target: "aion_mcp", server = %server, error = %e, "failed to serialize server-request response");
                            return;
                        }
                    };
                    if let Err(e) = writer.write_all(serialized.as_bytes()).await {
                        tracing::warn!(target: "aion_mcp", server = %server, error = %e, "failed to write server-request response");
                        return;
                    }
                    if let Err(e) = writer.write_all(b"\n").await {
                        tracing::warn!(target: "aion_mcp", server = %server, error = %e, "failed to write server-request response newline");
                        return;
                    }
                    if let Err(e) = writer.flush().await {
                        tracing::warn!(target: "aion_mcp", server = %server, error = %e, "failed to flush server-request response");
                    }
                });
            } else {
                tracing::debug!(target: "aion_mcp", server = %server_name, method, "ignoring mcp server notification");
            }
            continue;
        }

        let Some(id) = value.get("id").and_then(Value::as_u64) else {
            tracing::debug!(target: "aion_mcp", server = %server_name, "ignoring mcp message without id or method");
            continue;
        };
        match serde_json::from_value::<JsonRpcResponse>(value) {
            Ok(response) => {
                if let Some(tx) = pending.lock().await.remove(&id) {
                    let _ = tx.send(Ok(response));
                } else {
                    tracing::debug!(target: "aion_mcp", server = %server_name, id, "mcp response has no pending request");
                }
            }
            Err(e) => {
                tracing::warn!(target: "aion_mcp", server = %server_name, id, error = %e, "failed to parse mcp response");
            }
        }
    }

    let waiting: Vec<_> = pending.lock().await.drain().map(|(_, tx)| tx).collect();
    for tx in waiting {
        let _ = tx.send(Err(McpError::Transport("Child process stdout closed".into())));
    }
}

#[async_trait]
impl McpTransport for StdioTransport {
    async fn request(&self, req: &JsonRpcRequest) -> Result<JsonRpcResponse, McpError> {
        let req_id = req
            .id
            .ok_or_else(|| McpError::Transport("Request must have an id".into()))?;
        let (tx, rx) = oneshot::channel();
        self.pending.lock().await.insert(req_id, tx);
        if let Err(e) = self.send(req).await {
            self.pending.lock().await.remove(&req_id);
            return Err(e);
        }

        let response = rx
            .await
            .map_err(|_| McpError::Transport("Response channel closed unexpectedly".into()))??;

        // Check for JSON-RPC error in response
        if let Some(err) = &response.error {
            return Err(McpError::JsonRpc {
                code: err.code,
                message: err.message.clone(),
            });
        }

        Ok(response)
    }

    async fn notify(&self, req: &JsonRpcRequest) -> Result<(), McpError> {
        self.send(req).await
    }

    async fn close(&self) -> Result<(), McpError> {
        // Terminate the whole contained process tree (Job Object / process group).
        let mut child = self.child.lock().await;
        child
            .terminate()
            .map_err(|e| McpError::Transport(format!("Failed to terminate child process tree: {}", e)))?;
        self.reader.abort();
        Ok(())
    }
}

#[cfg(test)]
#[path = "stdio_test.rs"]
mod stdio_test;
