//! One live language-server process: stdio JSON-RPC transport, initialize
//! handshake, request/response matching, `publishDiagnostics` collection and
//! document synchronization.

use std::collections::HashMap;
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{Value, json};
use tokio::io::{BufReader, BufWriter};
use tokio::process::{ChildStdin, ChildStdout};
use tokio::sync::{Mutex as AsyncMutex, oneshot};
use tokio::task::JoinHandle;

use aion_config::lsp::LspServerConfig;
use aion_process::ContainedChild;

use super::framing::{path_to_uri, read_frame, write_frame};

/// Timeouts for language-server interactions.
#[derive(Debug, Clone, Copy)]
pub struct LspTimeouts {
    pub init: Duration,
    pub request: Duration,
    pub diagnostics: Duration,
}

impl Default for LspTimeouts {
    fn default() -> Self {
        Self {
            init: Duration::from_secs(15),
            request: Duration::from_secs(10),
            diagnostics: Duration::from_secs(3),
        }
    }
}

/// One diagnostic from `textDocument/publishDiagnostics` (0-based LSP line and
/// UTF-16 character offsets; formatted 1-based for output).
#[derive(Debug, Clone, PartialEq)]
pub struct LspDiagnostic {
    pub line: u32,
    pub character: u32,
    pub end_line: u32,
    pub end_character: u32,
    /// LSP severity: 1 error, 2 warning, 3 information, 4 hint.
    pub severity: Option<u8>,
    pub code: Option<String>,
    pub source: Option<String>,
    pub message: String,
}

/// A resolved location (`definition` / `references` result), 0-based.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LspLocation {
    pub uri: String,
    pub start_line: u32,
    pub start_character: u32,
    pub end_line: u32,
    pub end_character: u32,
}

struct DiagnosticsBucket {
    seq: u64,
    items: Vec<LspDiagnostic>,
}

struct ServerShared {
    pending: AsyncMutex<HashMap<u64, oneshot::Sender<Result<Value, String>>>>,
    diagnostics: AsyncMutex<HashMap<String, DiagnosticsBucket>>,
    diagnostics_changed: tokio::sync::Notify,
    open_documents: AsyncMutex<HashMap<String, u64>>,
    closed: AtomicBool,
}

/// A running language-server process (contained so its whole process tree is
/// terminated when the handle is dropped or killed).
pub(crate) struct ServerHandle {
    child: Mutex<Option<ContainedChild>>,
    stdin: Arc<AsyncMutex<BufWriter<ChildStdin>>>,
    shared: Arc<ServerShared>,
    reader: JoinHandle<()>,
    next_id: AtomicU64,
}

impl ServerHandle {
    /// Spawn the configured server directly (no shell) in `root`, then perform
    /// the `initialize` / `initialized` handshake.
    pub(crate) async fn start(
        language: &str,
        config: &LspServerConfig,
        root: &std::path::Path,
        timeouts: &LspTimeouts,
    ) -> Result<Arc<Self>, String> {
        let mut cmd = tokio::process::Command::new(&config.command);
        cmd.args(&config.args)
            .current_dir(root)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit());
        let mut child = ContainedChild::spawn(&mut cmd)
            .map_err(|e| format!("failed to start language server '{}': {e}", config.command))?;
        let stdin = child
            .take_stdin()
            .ok_or_else(|| "failed to capture language server stdin".to_string())?;
        let stdout = child
            .take_stdout()
            .ok_or_else(|| "failed to capture language server stdout".to_string())?;

        let shared = Arc::new(ServerShared {
            pending: AsyncMutex::new(HashMap::new()),
            diagnostics: AsyncMutex::new(HashMap::new()),
            diagnostics_changed: tokio::sync::Notify::new(),
            open_documents: AsyncMutex::new(HashMap::new()),
            closed: AtomicBool::new(false),
        });
        let stdin = Arc::new(AsyncMutex::new(BufWriter::new(stdin)));
        let reader = tokio::spawn(run_reader(
            BufReader::new(stdout),
            Arc::clone(&stdin),
            Arc::clone(&shared),
            language.to_string(),
        ));
        let handle = Arc::new(Self {
            child: Mutex::new(Some(child)),
            stdin,
            shared,
            reader,
            next_id: AtomicU64::new(1),
        });

        let root_uri = path_to_uri(root);
        let root_name = root
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_else(|| "workspace".to_string());
        let params = json!({
            "processId": std::process::id(),
            "clientInfo": { "name": "aionrs", "version": env!("CARGO_PKG_VERSION") },
            "rootUri": root_uri,
            "workspaceFolders": [{ "uri": root_uri, "name": root_name }],
            "capabilities": {
                "textDocument": {
                    "synchronization": { "dynamicRegistration": false, "didSave": true },
                    "publishDiagnostics": { "relatedInformation": false },
                    "definition": { "linkSupport": true },
                    "references": {}
                },
                "workspace": { "configuration": false, "workspaceFolders": false }
            }
        });
        if let Err(error) = handle.request("initialize", params, timeouts.init).await {
            handle.kill();
            return Err(format!(
                "language server '{}' initialize failed: {error}",
                config.command
            ));
        }
        if let Err(error) = handle.notify("initialized", json!({})).await {
            handle.kill();
            return Err(format!(
                "language server '{}' initialized notification failed: {error}",
                config.command
            ));
        }
        tracing::info!(target: "aion_tools", language = %language, command = %config.command, "LSP language server started");
        Ok(handle)
    }

    pub(crate) fn is_closed(&self) -> bool {
        self.shared.closed.load(Ordering::Acquire)
    }

    /// Terminate the server process tree and stop its reader task.
    pub(crate) fn kill(&self) {
        self.shared.closed.store(true, Ordering::Release);
        if let Ok(mut guard) = self.child.lock()
            && let Some(mut child) = guard.take()
        {
            let _ = child.terminate();
        }
        self.reader.abort();
        self.shared.diagnostics_changed.notify_waiters();
    }

    async fn write(&self, message: &Value) -> Result<(), String> {
        let mut stdin = self.stdin.lock().await;
        write_frame(&mut *stdin, message)
            .await
            .map_err(|e| format!("failed to write to language server: {e}"))
    }

    async fn notify(&self, method: &str, params: Value) -> Result<(), String> {
        self.write(&json!({ "jsonrpc": "2.0", "method": method, "params": params }))
            .await
    }

    pub(crate) async fn request(&self, method: &str, params: Value, timeout: Duration) -> Result<Value, String> {
        if self.is_closed() {
            return Err("language server is not running".to_string());
        }
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = oneshot::channel();
        self.shared.pending.lock().await.insert(id, tx);
        if let Err(error) = self
            .write(&json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params }))
            .await
        {
            self.shared.pending.lock().await.remove(&id);
            return Err(error);
        }
        match tokio::time::timeout(timeout, rx).await {
            Ok(Ok(Ok(value))) => Ok(value),
            Ok(Ok(Err(message))) => Err(message),
            Ok(Err(_)) => Err("language server connection closed".to_string()),
            Err(_) => {
                self.shared.pending.lock().await.remove(&id);
                Err(format!(
                    "language server request '{method}' timed out after {}ms",
                    timeout.as_millis()
                ))
            }
        }
    }

    /// Open the document on first use or send a full-content `didChange`.
    /// Returns the diagnostics sequence number observed before the change.
    pub(crate) async fn sync_document(&self, uri: &str, language_id: &str, text: &str) -> Result<u64, String> {
        let after_seq = self
            .shared
            .diagnostics
            .lock()
            .await
            .get(uri)
            .map(|bucket| bucket.seq)
            .unwrap_or(0);
        let mut documents = self.shared.open_documents.lock().await;
        let opened = documents.contains_key(uri);
        let version = documents.get(uri).map(|version| version + 1).unwrap_or(1);
        if opened {
            self.notify(
                "textDocument/didChange",
                json!({
                    "textDocument": { "uri": uri, "version": version },
                    "contentChanges": [{ "text": text }]
                }),
            )
            .await?;
        } else {
            self.notify(
                "textDocument/didOpen",
                json!({
                    "textDocument": {
                        "uri": uri,
                        "languageId": language_id,
                        "version": version,
                        "text": text
                    }
                }),
            )
            .await?;
        }
        documents.insert(uri.to_string(), version);
        Ok(after_seq)
    }

    /// Wait for a `publishDiagnostics` newer than `after_seq` for `uri`.
    /// Returns `(diagnostics, timed_out)`; on timeout the last known items
    /// (possibly empty) are returned.
    pub(crate) async fn wait_diagnostics(
        &self,
        uri: &str,
        after_seq: u64,
        timeout: Duration,
    ) -> (Vec<LspDiagnostic>, bool) {
        let deadline = tokio::time::Instant::now() + timeout;
        loop {
            {
                let diagnostics = self.shared.diagnostics.lock().await;
                if let Some(bucket) = diagnostics.get(uri)
                    && bucket.seq > after_seq
                {
                    return (bucket.items.clone(), false);
                }
            }
            if self.is_closed() || tokio::time::Instant::now() >= deadline {
                let timed_out = !self.is_closed();
                let latest = self
                    .shared
                    .diagnostics
                    .lock()
                    .await
                    .get(uri)
                    .map(|bucket| bucket.items.clone())
                    .unwrap_or_default();
                return (latest, timed_out);
            }
            let _ = tokio::time::timeout(Duration::from_millis(25), self.shared.diagnostics_changed.notified()).await;
        }
    }
}

impl Drop for ServerHandle {
    fn drop(&mut self) {
        self.kill();
    }
}

async fn run_reader(
    mut stdout: BufReader<ChildStdout>,
    stdin: Arc<AsyncMutex<BufWriter<ChildStdin>>>,
    shared: Arc<ServerShared>,
    language: String,
) {
    loop {
        match read_frame(&mut stdout).await {
            Ok(Some(value)) => {
                if let Some(method) = value.get("method").and_then(Value::as_str) {
                    if let Some(id) = value.get("id").cloned() {
                        let response = server_request_response(method, id, value.get("params"));
                        let mut writer = stdin.lock().await;
                        if let Err(error) = write_frame(&mut *writer, &response).await {
                            tracing::warn!(target: "aion_tools", %language, error = %error, "failed to answer language server request");
                        }
                    } else if method == "textDocument/publishDiagnostics" {
                        let params = value.get("params").cloned().unwrap_or(Value::Null);
                        apply_publish_diagnostics(&shared, &params).await;
                    } else {
                        tracing::debug!(target: "aion_tools", %language, method, "ignoring language server notification");
                    }
                } else if let Some(id) = value.get("id").and_then(Value::as_u64) {
                    let outcome = if let Some(error) = value.get("error") {
                        Err(format!(
                            "language server error {}: {}",
                            error.get("code").and_then(Value::as_i64).unwrap_or(0),
                            error.get("message").and_then(Value::as_str).unwrap_or("unknown")
                        ))
                    } else {
                        Ok(value.get("result").cloned().unwrap_or(Value::Null))
                    };
                    if let Some(tx) = shared.pending.lock().await.remove(&id) {
                        let _ = tx.send(outcome);
                    }
                }
            }
            Ok(None) => break,
            Err(error) => {
                tracing::warn!(target: "aion_tools", %language, error = %error, "language server stream error");
                break;
            }
        }
    }
    shared.closed.store(true, Ordering::Release);
    let waiting: Vec<_> = shared.pending.lock().await.drain().map(|(_, tx)| tx).collect();
    for tx in waiting {
        let _ = tx.send(Err("language server exited".to_string()));
    }
    shared.diagnostics_changed.notify_waiters();
}

/// Minimal responses to server→client requests that common servers send
/// during startup. Unknown requests answer `-32601` so the server never hangs.
fn server_request_response(method: &str, id: Value, params: Option<&Value>) -> Value {
    match method {
        "workspace/configuration" => {
            let count = params
                .and_then(|params| params.get("items"))
                .and_then(Value::as_array)
                .map(Vec::len)
                .unwrap_or(0);
            json!({ "jsonrpc": "2.0", "id": id, "result": vec![Value::Null; count] })
        }
        "client/registerCapability" | "client/unregisterCapability" | "workspace/workspaceFolders" => {
            json!({ "jsonrpc": "2.0", "id": id, "result": Value::Null })
        }
        other => json!({
            "jsonrpc": "2.0",
            "id": id,
            "error": { "code": -32601, "message": format!("Method not found: {other}") }
        }),
    }
}

async fn apply_publish_diagnostics(shared: &ServerShared, params: &Value) {
    let Some(uri) = params.get("uri").and_then(Value::as_str) else {
        return;
    };
    let items: Vec<LspDiagnostic> = params
        .get("diagnostics")
        .and_then(Value::as_array)
        .map(|entries| entries.iter().filter_map(parse_diagnostic).collect())
        .unwrap_or_default();
    {
        let mut diagnostics = shared.diagnostics.lock().await;
        let bucket = diagnostics.entry(uri.to_string()).or_insert(DiagnosticsBucket {
            seq: 0,
            items: Vec::new(),
        });
        bucket.seq += 1;
        bucket.items = items;
    }
    shared.diagnostics_changed.notify_waiters();
}

fn parse_diagnostic(value: &Value) -> Option<LspDiagnostic> {
    let range = value.get("range")?;
    let message = value.get("message").and_then(Value::as_str)?.to_string();
    let position = |key: &str| -> (u32, u32) {
        let pos = range.get(key);
        (
            pos.and_then(|pos| pos.get("line")).and_then(Value::as_u64).unwrap_or(0) as u32,
            pos.and_then(|pos| pos.get("character"))
                .and_then(Value::as_u64)
                .unwrap_or(0) as u32,
        )
    };
    let (line, character) = position("start");
    let (end_line, end_character) = position("end");
    let severity = value.get("severity").and_then(Value::as_u64).map(|s| s as u8);
    let code = value.get("code").and_then(|code| match code {
        Value::String(text) => Some(text.clone()),
        Value::Number(number) => Some(number.to_string()),
        _ => None,
    });
    let source = value.get("source").and_then(Value::as_str).map(ToString::to_string);
    Some(LspDiagnostic {
        line,
        character,
        end_line,
        end_character,
        severity,
        code,
        source,
        message,
    })
}

/// Normalize an LSP `definition` / `references` result (Location, Location[],
/// LocationLink[], or null) into a flat location list.
pub(crate) fn parse_locations(result: &Value) -> Vec<LspLocation> {
    let mut out = Vec::new();
    let entries: Vec<&Value> = match result {
        Value::Array(items) => items.iter().collect(),
        Value::Null => Vec::new(),
        other => vec![other],
    };
    for entry in entries {
        if let Some(uri) = entry.get("uri").and_then(Value::as_str) {
            let range = entry.get("range");
            out.push(location_from(uri, range));
        } else if let Some(uri) = entry.get("targetUri").and_then(Value::as_str) {
            let range = entry.get("targetSelectionRange").or_else(|| entry.get("targetRange"));
            out.push(location_from(uri, range));
        }
    }
    out
}

fn location_from(uri: &str, range: Option<&Value>) -> LspLocation {
    let position = |key: &str, field: &str| -> u32 {
        range
            .and_then(|range| range.get(key))
            .and_then(|pos| pos.get(field))
            .and_then(Value::as_u64)
            .unwrap_or(0) as u32
    };
    LspLocation {
        uri: uri.to_string(),
        start_line: position("start", "line"),
        start_character: position("start", "character"),
        end_line: position("end", "line"),
        end_character: position("end", "character"),
    }
}
