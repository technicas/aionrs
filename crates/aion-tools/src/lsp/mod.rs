//! Configurable LSP support (REQ-054 MVP).
//!
//! `[lsp.<language>]` entries in the user-level config map a language to a
//! language-server command. Servers are started lazily on first use, spoken
//! to over stdio JSON-RPC (`Content-Length` framing), and torn down with their
//! whole process tree through `aion-process` containment.
//!
//! Supported actions: `diagnostics`, `definition`, `references`. Positions in
//! the public API are LSP-native 0-based `(line, UTF-16 character)`; the `LSP`
//! tool converts 1-based user input and formats 1-based output.

mod framing;
mod server;
mod tool;

pub use framing::{path_to_uri, uri_to_path};
pub use server::{LspDiagnostic, LspLocation, LspTimeouts};
pub use tool::LspTool;

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use async_trait::async_trait;
use serde_json::{Value, json};
use tokio::sync::Mutex;

use aion_config::lsp::LspConfig;

use server::{ServerHandle, parse_locations};

/// Maximum diagnostics attached to an Edit/Write/ApplyPatch result.
pub const MAX_EDIT_DIAGNOSTICS: usize = 10;
/// Maximum diagnostics returned by one `LSP` tool call.
pub const MAX_TOOL_DIAGNOSTICS: usize = 50;

/// Outcome of a diagnostics request.
#[derive(Debug, Clone, PartialEq)]
pub struct DiagnosticsReport {
    pub items: Vec<LspDiagnostic>,
    /// True when the server did not publish diagnostics before the timeout.
    pub timed_out: bool,
}

/// Hook implemented by [`LspService`] so edit tools can append a diagnostics
/// summary after a successful write without depending on the service type.
#[async_trait]
pub trait EditDiagnosticsProvider: Send + Sync {
    /// Returns a diagnostics summary block for `path`, or `None` when the
    /// file's language has no configured server or there is nothing to report.
    /// Errors are logged and swallowed so an edit is never failed by LSP.
    async fn diagnostics_summary(&self, path: &Path) -> Option<String>;
}

/// Shared LSP client for one session: lazily started per-language servers.
pub struct LspService {
    config: LspConfig,
    workspace: PathBuf,
    timeouts: LspTimeouts,
    servers: Mutex<HashMap<String, Arc<ServerHandle>>>,
}

impl LspService {
    pub fn new(config: LspConfig, workspace: PathBuf) -> Self {
        Self::with_timeouts(config, workspace, LspTimeouts::default())
    }

    pub fn with_timeouts(config: LspConfig, workspace: PathBuf, timeouts: LspTimeouts) -> Self {
        // Resolve symlinks / `\\?\` prefixes once so display paths and the
        // tool's resolved file paths share the same prefix.
        let workspace = std::fs::canonicalize(&workspace).unwrap_or(workspace);
        Self {
            config,
            workspace,
            timeouts,
            servers: Mutex::new(HashMap::new()),
        }
    }

    pub fn config(&self) -> &LspConfig {
        &self.config
    }

    pub fn workspace(&self) -> &Path {
        &self.workspace
    }

    /// Configured language key for `path`, when an enabled server matches.
    pub fn language_for_path(&self, path: &Path) -> Option<&str> {
        self.config.language_for_path(path)
    }

    /// Terminate every running language server (called on engine shutdown and
    /// in tests).
    pub async fn shutdown(&self) {
        let handles: Vec<Arc<ServerHandle>> = self.servers.lock().await.drain().map(|(_, h)| h).collect();
        for handle in handles {
            handle.kill();
        }
    }

    fn unconfigured_message(&self, path: &Path) -> String {
        let languages = self.config.enabled_languages();
        if languages.is_empty() {
            format!(
                "No LSP language server is configured (file: {}). Add [lsp.<language>] entries to the user-level aionrs config.",
                path.display()
            )
        } else {
            format!(
                "No LSP language server is configured for {} (configured languages: {}). Add [lsp.<language>] to the user-level aionrs config.",
                path.display(),
                languages.join(", ")
            )
        }
    }

    fn resolve_root(&self, configured: Option<&str>) -> PathBuf {
        match configured {
            Some(root) => {
                let path = Path::new(root);
                if path.is_absolute() {
                    path.to_path_buf()
                } else {
                    self.workspace.join(path)
                }
            }
            None => self.workspace.clone(),
        }
    }

    async fn server_for_language(&self, language: &str) -> Result<Arc<ServerHandle>, String> {
        let mut servers = self.servers.lock().await;
        if let Some(existing) = servers.get(language) {
            if !existing.is_closed() {
                return Ok(Arc::clone(existing));
            }
            servers.remove(language);
        }
        let Some(entry) = self.config.enabled(language) else {
            return Err(format!("LSP language server for '{language}' is not configured"));
        };
        let root = self.resolve_root(entry.root.as_deref());
        let handle = ServerHandle::start(language, entry, &root, &self.timeouts).await?;
        servers.insert(language.to_string(), Arc::clone(&handle));
        Ok(handle)
    }

    /// Drop a failed server from the pool and terminate its process tree so
    /// the next call restarts it lazily.
    async fn invalidate(&self, language: &str, server: &Arc<ServerHandle>) {
        {
            let mut servers = self.servers.lock().await;
            if let Some(current) = servers.get(language)
                && Arc::ptr_eq(current, server)
            {
                servers.remove(language);
            }
        }
        server.kill();
    }

    fn should_restart(error: &str) -> bool {
        error.contains("timed out")
            || error.contains("connection closed")
            || error.contains("language server exited")
            || error.contains("is not running")
            || error.starts_with("failed to write")
    }

    async fn open_and_sync(&self, language: &str, server: &ServerHandle, path: &Path) -> Result<(String, u64), String> {
        let uri = path_to_uri(path);
        let text = std::fs::read_to_string(path).map_err(|e| format!("Failed to read {}: {e}", path.display()))?;
        let language_id = language_id_for(language);
        let seq = server.sync_document(&uri, language_id, &text).await?;
        Ok((uri, seq))
    }

    /// Request diagnostics for `path` (opens/changes the document first).
    pub async fn diagnostics(&self, path: &Path) -> Result<DiagnosticsReport, String> {
        let language = self
            .language_for_path(path)
            .ok_or_else(|| self.unconfigured_message(path))?
            .to_string();
        let server = self.server_for_language(&language).await?;
        let (uri, after_seq) = match self.open_and_sync(&language, &server, path).await {
            Ok(value) => value,
            Err(error) => {
                self.invalidate(&language, &server).await;
                return Err(error);
            }
        };
        let (items, timed_out) = server
            .wait_diagnostics(&uri, after_seq, self.timeouts.diagnostics)
            .await;
        if server.is_closed() {
            self.invalidate(&language, &server).await;
        }
        Ok(DiagnosticsReport { items, timed_out })
    }

    /// Resolve definitions at a 0-based LSP position.
    pub async fn definition(&self, path: &Path, line: u32, character: u32) -> Result<Vec<LspLocation>, String> {
        self.location_request(path, "textDocument/definition", line, character, None)
            .await
    }

    /// Find references at a 0-based LSP position (`includeDeclaration: true`).
    pub async fn references(&self, path: &Path, line: u32, character: u32) -> Result<Vec<LspLocation>, String> {
        self.location_request(
            path,
            "textDocument/references",
            line,
            character,
            Some(json!({ "includeDeclaration": true })),
        )
        .await
    }

    async fn location_request(
        &self,
        path: &Path,
        method: &str,
        line: u32,
        character: u32,
        extra_params: Option<Value>,
    ) -> Result<Vec<LspLocation>, String> {
        let language = self
            .language_for_path(path)
            .ok_or_else(|| self.unconfigured_message(path))?
            .to_string();
        let server = self.server_for_language(&language).await?;
        let (uri, _) = match self.open_and_sync(&language, &server, path).await {
            Ok(value) => value,
            Err(error) => {
                self.invalidate(&language, &server).await;
                return Err(error);
            }
        };
        let mut params = json!({
            "textDocument": { "uri": uri },
            "position": { "line": line, "character": character }
        });
        if let Some(extra) = extra_params
            && let (Some(target), Some(extra)) = (params.as_object_mut(), extra.as_object())
        {
            for (key, value) in extra {
                target.insert(key.clone(), value.clone());
            }
        }
        match server.request(method, params, self.timeouts.request).await {
            Ok(result) => Ok(parse_locations(&result)),
            Err(error) => {
                if Self::should_restart(&error) || server.is_closed() {
                    self.invalidate(&language, &server).await;
                }
                Err(error)
            }
        }
    }

    /// Display path relative to the workspace when possible.
    pub fn display_path(&self, path: &Path) -> String {
        match path.strip_prefix(&self.workspace) {
            Ok(relative) if !relative.as_os_str().is_empty() => relative.display().to_string(),
            _ => path.display().to_string(),
        }
    }
}

#[async_trait]
impl EditDiagnosticsProvider for LspService {
    async fn diagnostics_summary(&self, path: &Path) -> Option<String> {
        self.language_for_path(path)?;
        match self.diagnostics(path).await {
            Ok(report) if report.items.is_empty() => None,
            Ok(report) => Some(format_diagnostics_report(
                &self.display_path(path),
                &report,
                MAX_EDIT_DIAGNOSTICS,
            )),
            Err(error) => {
                tracing::debug!(target: "aion_tools", error = %error, "LSP diagnostics unavailable after edit");
                None
            }
        }
    }
}

/// Append an edit-time diagnostics summary (if any) to an edit tool result.
pub async fn append_edit_diagnostics(
    provider: &Option<Arc<dyn EditDiagnosticsProvider>>,
    path: &Path,
    content: String,
) -> String {
    let Some(provider) = provider else {
        return content;
    };
    match provider.diagnostics_summary(path).await {
        Some(summary) => format!("{content}\n\n{summary}"),
        None => content,
    }
}

fn language_id_for(language: &str) -> &str {
    match language {
        "typescript" => "typescript",
        "javascript" => "javascript",
        "shellscript" | "sh" => "shellscript",
        other => other,
    }
}

fn severity_label(severity: Option<u8>) -> &'static str {
    match severity {
        Some(1) => "error",
        Some(2) => "warning",
        Some(3) => "information",
        Some(4) => "hint",
        _ => "diagnostic",
    }
}

/// Format one diagnostic as `line:col severity message [source code]` (1-based
/// line and UTF-16 column).
pub fn format_diagnostic_line(diagnostic: &LspDiagnostic) -> String {
    let message = diagnostic.message.replace(['\r', '\n'], " ");
    let mut line = format!(
        "{}:{} {}: {}",
        diagnostic.line + 1,
        diagnostic.character + 1,
        severity_label(diagnostic.severity),
        message
    );
    let mut suffix = String::new();
    if let Some(source) = &diagnostic.source {
        suffix.push_str(source);
    }
    if let Some(code) = &diagnostic.code {
        if !suffix.is_empty() {
            suffix.push(' ');
        }
        suffix.push_str(code);
    }
    if !suffix.is_empty() {
        line.push_str(&format!(" [{suffix}]"));
    }
    line
}

/// Format a diagnostics report with a header, capped at `max_items` entries.
pub fn format_diagnostics_report(display_path: &str, report: &DiagnosticsReport, max_items: usize) -> String {
    let total = report.items.len();
    let mut out = format!("LSP diagnostics for {display_path} ({total}):");
    if total == 0 {
        out.push_str("\n  no diagnostics");
    }
    for item in report.items.iter().take(max_items) {
        out.push_str("\n  ");
        out.push_str(&format_diagnostic_line(item));
    }
    if total > max_items {
        out.push_str(&format!("\n  ... and {} more diagnostics", total - max_items));
    }
    if report.timed_out {
        out.push_str("\n  (note: language server did not publish diagnostics before the timeout)");
    }
    out
}

/// Format a `definition` / `references` result (1-based positions).
pub fn format_locations(service: &LspService, heading: &str, locations: &[LspLocation]) -> String {
    if locations.is_empty() {
        return format!("{heading}: none found");
    }
    let mut out = format!("{heading} ({}):", locations.len());
    for location in locations {
        let path = uri_to_path(&location.uri)
            .map(|path| service.display_path(&path))
            .unwrap_or_else(|| location.uri.clone());
        out.push_str(&format!(
            "\n  {path}:{}:{}-{}:{}",
            location.start_line + 1,
            location.start_character + 1,
            location.end_line + 1,
            location.end_character + 1
        ));
    }
    out
}

/// Convert 1-based tool input to a 0-based LSP position (`None` when < 1).
pub fn to_lsp_position(line: u64, character: u64) -> Option<(u32, u32)> {
    if line == 0 || character == 0 {
        return None;
    }
    let line = u32::try_from(line - 1).ok()?;
    let character = u32::try_from(character - 1).ok()?;
    Some((line, character))
}

#[cfg(test)]
#[path = "mod_test.rs"]
mod mod_test;
