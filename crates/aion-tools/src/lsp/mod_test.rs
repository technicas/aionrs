use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use serde_json::{Value, json};

use aion_config::lsp::{LspConfig, LspServerConfig};

use super::server::parse_locations;
use super::*;
use crate::Tool;
use crate::apply_patch::ApplyPatchTool;
use crate::edit::EditTool;
use crate::write::WriteTool;

fn entry(command: &str, args: Vec<&str>) -> LspServerConfig {
    LspServerConfig {
        command: command.to_string(),
        args: args.into_iter().map(ToString::to_string).collect(),
        root: None,
        enable: true,
    }
}

fn config_for(language: &str, server: LspServerConfig) -> LspConfig {
    LspConfig {
        servers: BTreeMap::from([(language.to_string(), server)]),
    }
}

#[test]
fn to_lsp_position_converts_one_based_input() {
    assert_eq!(to_lsp_position(1, 1), Some((0, 0)));
    assert_eq!(to_lsp_position(10, 5), Some((9, 4)));
    assert_eq!(to_lsp_position(0, 1), None);
    assert_eq!(to_lsp_position(1, 0), None);
}

#[test]
fn diagnostics_formatting_uses_one_based_positions_and_severity_labels() {
    let report = DiagnosticsReport {
        items: vec![
            LspDiagnostic {
                line: 2,
                character: 4,
                end_line: 2,
                end_character: 9,
                severity: Some(1),
                code: Some("TS2322".to_string()),
                source: Some("ts".to_string()),
                message: "Type mismatch".to_string(),
            },
            LspDiagnostic {
                line: 0,
                character: 0,
                end_line: 0,
                end_character: 1,
                severity: Some(2),
                code: None,
                source: None,
                message: "line one\nline two".to_string(),
            },
        ],
        timed_out: false,
    };
    let report = format_diagnostics_report("src/a.ts", &report, 10);
    assert!(report.starts_with("LSP diagnostics for src/a.ts (2):"), "{report}");
    assert!(report.contains("3:5 error: Type mismatch [ts TS2322]"), "{report}");
    assert!(report.contains("1:1 warning: line one line two"), "{report}");
}

#[test]
fn diagnostics_report_truncates_and_notes_timeout() {
    let items = (0..5)
        .map(|i| LspDiagnostic {
            line: i,
            character: 0,
            end_line: i,
            end_character: 1,
            severity: Some(1),
            code: None,
            source: None,
            message: format!("err {i}"),
        })
        .collect();
    let report = DiagnosticsReport { items, timed_out: true };
    let text = format_diagnostics_report("a.rs", &report, 2);
    assert!(text.contains("(5):"), "{text}");
    assert!(text.contains("err 0"), "{text}");
    assert!(text.contains("err 1"), "{text}");
    assert!(!text.contains("err 2"), "{text}");
    assert!(text.contains("... and 3 more diagnostics"), "{text}");
    assert!(text.contains("timeout"), "{text}");
}

#[test]
fn parse_locations_handles_location_arrays_links_and_null() {
    let uri = "file:///C:/a.rs";
    let locations = parse_locations(&json!([
        { "uri": uri, "range": { "start": { "line": 1, "character": 2 }, "end": { "line": 1, "character": 5 } } }
    ]));
    assert_eq!(locations.len(), 1);
    assert_eq!(locations[0].start_line, 1);
    assert_eq!(locations[0].end_character, 5);

    let links = parse_locations(&json!([
        {
            "targetUri": uri,
            "targetRange": { "start": { "line": 0, "character": 0 }, "end": { "line": 9, "character": 0 } },
            "targetSelectionRange": { "start": { "line": 3, "character": 1 }, "end": { "line": 3, "character": 4 } }
        }
    ]));
    assert_eq!(links.len(), 1);
    assert_eq!(links[0].start_line, 3);
    assert_eq!(links[0].end_line, 3);

    assert!(parse_locations(&Value::Null).is_empty());
    assert!(parse_locations(&json!([])).is_empty());
}

#[tokio::test]
async fn unconfigured_language_returns_explicit_error() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("main.rs");
    std::fs::write(&file, "fn main() {}\n").unwrap();

    let empty = LspService::new(LspConfig::default(), dir.path().to_path_buf());
    let error = empty.diagnostics(&file).await.unwrap_err();
    assert!(error.contains("No LSP language server is configured"), "{error}");

    let ts_only = LspService::new(
        config_for("typescript", entry("typescript-language-server", vec!["--stdio"])),
        dir.path().to_path_buf(),
    );
    let error = ts_only.diagnostics(&file).await.unwrap_err();
    assert!(error.contains("configured languages: typescript"), "{error}");
}

#[tokio::test]
async fn missing_server_binary_returns_start_error() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("main.rs");
    std::fs::write(&file, "fn main() {}\n").unwrap();
    let service = LspService::new(
        config_for("rust", entry("aionrs-definitely-missing-lsp-binary", vec![])),
        dir.path().to_path_buf(),
    );
    let error = service.diagnostics(&file).await.unwrap_err();
    assert!(error.contains("failed to start language server"), "{error}");
}

struct FixedProvider;

#[async_trait]
impl EditDiagnosticsProvider for FixedProvider {
    async fn diagnostics_summary(&self, path: &Path) -> Option<String> {
        Some(format!(
            "LSP diagnostics for {} (1):\n  1:1 error: fake",
            path.file_name()?.to_string_lossy()
        ))
    }
}

#[tokio::test]
async fn edit_write_and_patch_append_provider_summary() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = dir.path().to_path_buf();
    let provider: Arc<dyn EditDiagnosticsProvider> = Arc::new(FixedProvider);

    let write =
        WriteTool::new_with_policy(None, workspace.clone(), vec![]).with_edit_diagnostics(Arc::clone(&provider));
    let target = workspace.join("a.ts");
    let result = write
        .execute(json!({ "file_path": target.to_string_lossy(), "content": "const a = 1;\n" }))
        .await;
    assert!(!result.is_error, "{}", result.content);
    assert!(result.content.contains("Created"), "{}", result.content);
    assert!(
        result.content.contains("LSP diagnostics for a.ts"),
        "{}",
        result.content
    );

    let edit = EditTool::new_with_policy(None, workspace.clone(), vec![]).with_edit_diagnostics(Arc::clone(&provider));
    let result = edit
        .execute(json!({
            "file_path": target.to_string_lossy(),
            "old_string": "const a = 1;",
            "new_string": "const a = 2;"
        }))
        .await;
    assert!(!result.is_error, "{}", result.content);
    assert!(result.content.contains("Edited"), "{}", result.content);
    assert!(
        result.content.contains("LSP diagnostics for a.ts"),
        "{}",
        result.content
    );

    let patch = ApplyPatchTool::new_with_policy(None, workspace.clone(), vec![]).with_edit_diagnostics(provider);
    let result = patch
        .execute(json!({
            "operations": [{
                "op": "add",
                "path": "b.ts",
                "content": "const b = 1;\n"
            }]
        }))
        .await;
    assert!(!result.is_error, "{}", result.content);
    assert!(
        result.content.contains("LSP diagnostics for b.ts"),
        "{}",
        result.content
    );
}

#[tokio::test]
async fn edit_tools_without_provider_append_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let write = WriteTool::new_with_policy(None, dir.path().to_path_buf(), vec![]);
    let target = dir.path().join("a.ts");
    let result = write
        .execute(json!({ "file_path": target.to_string_lossy(), "content": "x\n" }))
        .await;
    assert!(!result.is_error);
    assert!(!result.content.contains("LSP"), "{}", result.content);
}

// --- fake language server scripts -----------------------------------------

const FAKE_PS1: &str = r#"
$ErrorActionPreference = 'Stop'
$stdin = [Console]::OpenStandardInput()
$stdout = [Console]::OpenStandardOutput()
function Read-Line($stream) {
  $bytes = New-Object System.Collections.Generic.List[byte]
  while ($true) {
    $b = $stream.ReadByte()
    if ($b -lt 0) { return $null }
    if ($b -eq 10) { break }
    if ($b -ne 13) { $bytes.Add([byte]$b) }
  }
  return [System.Text.Encoding]::UTF8.GetString($bytes.ToArray())
}
function Read-Message($stream) {
  $len = -1
  while ($true) {
    $line = Read-Line $stream
    if ($null -eq $line) { return $null }
    if ($line -eq '') { break }
    if ($line -like 'Content-Length:*') { $len = [int]$line.Substring(15).Trim() }
  }
  $buf = New-Object byte[] $len
  $off = 0
  while ($off -lt $len) {
    $n = $stream.Read($buf, $off, $len - $off)
    if ($n -le 0) { return $null }
    $off += $n
  }
  return [System.Text.Encoding]::UTF8.GetString($buf)
}
function Write-Message($stream, $obj) {
  $json = $obj | ConvertTo-Json -Depth 10 -Compress
  $body = [System.Text.Encoding]::UTF8.GetBytes($json)
  $header = [System.Text.Encoding]::ASCII.GetBytes("Content-Length: $($body.Length)`r`n`r`n")
  $stream.Write($header, 0, $header.Length)
  $stream.Write($body, 0, $body.Length)
  $stream.Flush()
}
$docs = @{}
while ($true) {
  $msg = Read-Message $stdin
  if ($null -eq $msg) { break }
  $obj = $msg | ConvertFrom-Json
  $method = $obj.method
  if ($method -eq 'initialize') {
    Write-Message $stdout @{ jsonrpc='2.0'; id=$obj.id; result=@{ capabilities=@{} } }
  } elseif ($method -eq 'initialized') {
  } elseif ($method -eq 'textDocument/didOpen' -or $method -eq 'textDocument/didChange') {
    $uri = $obj.params.textDocument.uri
    if ($method -eq 'textDocument/didOpen') { $docs[$uri] = $obj.params.textDocument.text } else { $docs[$uri] = $obj.params.contentChanges[0].text }
    $text = $docs[$uri]
    $diags = @()
    if ($text -match 'ERROR_MARKER') {
      $diags += ,@{ range=@{ start=@{ line=0; character=0 }; end=@{ line=0; character=5 } }; severity=1; code='E001'; source='fake-lsp'; message='fake diagnostic error' }
    }
    if ($text -match 'WARN_MARKER') {
      $diags += ,@{ range=@{ start=@{ line=1; character=2 }; end=@{ line=1; character=4 } }; severity=2; message='second warning' }
    }
    Write-Message $stdout @{ jsonrpc='2.0'; method='textDocument/publishDiagnostics'; params=@{ uri=$uri; diagnostics=@($diags) } }
  } elseif ($method -eq 'textDocument/definition') {
    $uri = $obj.params.textDocument.uri
    Write-Message $stdout @{ jsonrpc='2.0'; id=$obj.id; result=@(@{ uri=$uri; range=@{ start=@{ line=2; character=4 }; end=@{ line=2; character=9 } } }) }
  } elseif ($method -eq 'textDocument/references') {
    $uri = $obj.params.textDocument.uri
    Write-Message $stdout @{ jsonrpc='2.0'; id=$obj.id; result=@(@{ uri=$uri; range=@{ start=@{ line=0; character=0 }; end=@{ line=0; character=3 } } }, @{ uri=$uri; range=@{ start=@{ line=3; character=1 }; end=@{ line=3; character=4 } } }) }
  } elseif ($null -ne $obj.id) {
    Write-Message $stdout @{ jsonrpc='2.0'; id=$obj.id; error=@{ code=-32601; message='Method not found' } }
  }
}
"#;

#[cfg(not(windows))]
const FAKE_SH: &str = r#"#!/bin/sh
read_message() {
  len=0
  while IFS= read -r line || [ -n "$line" ]; do
    line=$(printf '%s' "$line" | tr -d '\r')
    [ -z "$line" ] && break
    case "$line" in
      Content-Length:*) len=$(printf '%s' "$line" | cut -d: -f2 | tr -d ' ') ;;
    esac
  done
  [ "$len" -gt 0 ] || return 1
  dd bs=1 count="$len" 2>/dev/null
}
send() {
  body="$1"
  bytes=$(printf '%s' "$body" | LC_ALL=C wc -c | tr -d ' ')
  printf 'Content-Length: %s\r\n\r\n%s' "$bytes" "$body"
}
docs=""
while body=$(read_message); do
  id=$(printf '%s' "$body" | sed -n 's/.*"id":\([0-9]*\).*/\1/p')
  case "$body" in
    *'"method":"initialize"'*)
      send "{\"jsonrpc\":\"2.0\",\"id\":$id,\"result\":{\"capabilities\":{}}}" ;;
    *'"method":"initialized"'*)
      : ;;
    *'"method":"textDocument/didOpen"'*|*'"method":"textDocument/didChange"'*)
      uri=$(printf '%s' "$body" | sed -n 's/.*"uri":"\([^"]*\)".*/\1/p' | head -n 1)
      diags=""
      case "$body" in
        *ERROR_MARKER*)
          diags="{\"range\":{\"start\":{\"line\":0,\"character\":0},\"end\":{\"line\":0,\"character\":5}},\"severity\":1,\"code\":\"E001\",\"source\":\"fake-lsp\",\"message\":\"fake diagnostic error\"}" ;;
      esac
      case "$body" in
        *WARN_MARKER*)
          if [ -n "$diags" ]; then diags="$diags,"; fi
          diags="$diags{\"range\":{\"start\":{\"line\":1,\"character\":2},\"end\":{\"line\":1,\"character\":4}},\"severity\":2,\"message\":\"second warning\"}" ;;
      esac
      send "{\"jsonrpc\":\"2.0\",\"method\":\"textDocument/publishDiagnostics\",\"params\":{\"uri\":\"$uri\",\"diagnostics\":[$diags]}}" ;;
    *'"method":"textDocument/definition"'*)
      uri=$(printf '%s' "$body" | sed -n 's/.*"uri":"\([^"]*\)".*/\1/p' | head -n 1)
      send "{\"jsonrpc\":\"2.0\",\"id\":$id,\"result\":[{\"uri\":\"$uri\",\"range\":{\"start\":{\"line\":2,\"character\":4},\"end\":{\"line\":2,\"character\":9}}}]}" ;;
    *'"method":"textDocument/references"'*)
      uri=$(printf '%s' "$body" | sed -n 's/.*"uri":"\([^"]*\)".*/\1/p' | head -n 1)
      send "{\"jsonrpc\":\"2.0\",\"id\":$id,\"result\":[{\"uri\":\"$uri\",\"range\":{\"start\":{\"line\":0,\"character\":0},\"end\":{\"line\":0,\"character\":3}}},{\"uri\":\"$uri\",\"range\":{\"start\":{\"line\":3,\"character\":1},\"end\":{\"line\":3,\"character\":4}}}]}" ;;
    *)
      send "{\"jsonrpc\":\"2.0\",\"id\":$id,\"error\":{\"code\":-32601,\"message\":\"Method not found\"}}" ;;
  esac
done
"#;

/// Write the platform fake-server script into `dir` and return a server config
/// that runs it.
fn fake_server_config(dir: &Path) -> LspServerConfig {
    #[cfg(windows)]
    {
        let script = dir.join("fake_lsp.ps1");
        std::fs::write(&script, FAKE_PS1).unwrap();
        entry(
            "powershell",
            vec![
                "-NoProfile",
                "-ExecutionPolicy",
                "Bypass",
                "-File",
                script.to_string_lossy().as_ref(),
            ],
        )
    }
    #[cfg(not(windows))]
    {
        use std::os::unix::fs::PermissionsExt;
        let script = dir.join("fake_lsp.sh");
        std::fs::write(&script, FAKE_SH).unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        entry(script.to_string_lossy().as_ref(), vec![])
    }
}

fn fast_service(config: LspConfig, workspace: PathBuf) -> Arc<LspService> {
    Arc::new(LspService::with_timeouts(
        config,
        workspace,
        LspTimeouts {
            init: Duration::from_secs(10),
            request: Duration::from_secs(5),
            diagnostics: Duration::from_secs(5),
        },
    ))
}

#[tokio::test]
async fn fake_server_diagnostics_definition_references_and_edit_hook() {
    let dir = tempfile::tempdir().unwrap();
    let scratch = tempfile::tempdir().unwrap();
    let workspace = dir.path().to_path_buf();
    let service = fast_service(
        config_for("typescript", fake_server_config(scratch.path())),
        workspace.clone(),
    );

    // Clean file: no diagnostics.
    let file = workspace.join("app.ts");
    std::fs::write(&file, "const a = 1;\n").unwrap();
    let report = service.diagnostics(&file).await.unwrap();
    assert!(!report.timed_out, "diagnostics must arrive before timeout");
    assert!(report.items.is_empty(), "{:?}", report.items);
    assert!(service.diagnostics_summary(&file).await.is_none());

    // File with ERROR_MARKER: diagnostics reported with source/code/severity.
    let broken = workspace.join("broken.ts");
    std::fs::write(&broken, "ERROR_MARKER\nconst b = 2;\n").unwrap();
    let report = service.diagnostics(&broken).await.unwrap();
    assert_eq!(report.items.len(), 1, "{:?}", report.items);
    assert_eq!(report.items[0].message, "fake diagnostic error");
    assert_eq!(report.items[0].severity, Some(1));
    assert_eq!(report.items[0].code.as_deref(), Some("E001"));
    assert_eq!(report.items[0].source.as_deref(), Some("fake-lsp"));
    assert_eq!(report.items[0].line, 0);
    assert_eq!(report.items[0].character, 0);

    // Edit tool appends diagnostics after the write, syncing the changed text.
    let write = WriteTool::new_with_policy(None, workspace.clone(), vec![])
        .with_edit_diagnostics(Arc::clone(&service) as Arc<dyn EditDiagnosticsProvider>);
    let result = write
        .execute(json!({
            "file_path": broken.to_string_lossy(),
            "content": "ERROR_MARKER\nWARN_MARKER\n"
        }))
        .await;
    assert!(!result.is_error, "{}", result.content);
    assert!(
        result.content.contains("LSP diagnostics for broken.ts (2):"),
        "{}",
        result.content
    );
    assert!(
        result
            .content
            .contains("1:1 error: fake diagnostic error [fake-lsp E001]"),
        "{}",
        result.content
    );
    assert!(
        result.content.contains("2:3 warning: second warning"),
        "{}",
        result.content
    );

    // Writing a clean file again reports no diagnostics block.
    let result = write
        .execute(json!({
            "file_path": broken.to_string_lossy(),
            "content": "const clean = true;\n"
        }))
        .await;
    assert!(!result.is_error, "{}", result.content);
    assert!(!result.content.contains("LSP diagnostics"), "{}", result.content);

    // Tool: definition / references with 1-based input.
    let tool = LspTool::new(Arc::clone(&service));
    let definition = tool
        .execute(json!({ "action": "definition", "file": "app.ts", "line": 1, "character": 7 }))
        .await;
    assert!(!definition.is_error, "{}", definition.content);
    assert!(
        definition.content.contains("Definition of app.ts:1:7 (1):"),
        "{}",
        definition.content
    );
    assert!(definition.content.contains("app.ts:3:5-3:10"), "{}", definition.content);

    let references = tool
        .execute(json!({ "action": "references", "file": "app.ts", "line": 1, "character": 7 }))
        .await;
    assert!(!references.is_error, "{}", references.content);
    assert!(
        references.content.contains("References of app.ts:1:7 (2):"),
        "{}",
        references.content
    );
    assert!(references.content.contains("app.ts:1:1-1:4"), "{}", references.content);
    assert!(references.content.contains("app.ts:4:2-4:5"), "{}", references.content);

    let diagnostics = tool.execute(json!({ "action": "diagnostics", "file": "app.ts" })).await;
    assert!(!diagnostics.is_error, "{}", diagnostics.content);
    assert!(
        diagnostics.content.contains("LSP diagnostics for app.ts (0):"),
        "{}",
        diagnostics.content
    );

    service.shutdown().await;
}

#[tokio::test]
async fn tool_validates_arguments_and_unconfigured_files() {
    let dir = tempfile::tempdir().unwrap();
    let scratch = tempfile::tempdir().unwrap();
    let workspace = dir.path().to_path_buf();
    let service = fast_service(
        config_for("typescript", fake_server_config(scratch.path())),
        workspace.clone(),
    );
    let tool = LspTool::new(service);

    let missing_file = tool
        .execute(json!({ "action": "diagnostics", "file": "nope.ts" }))
        .await;
    assert!(missing_file.is_error);
    assert!(missing_file.content.contains("not found"), "{}", missing_file.content);

    std::fs::write(workspace.join("app.ts"), "const a = 1;\n").unwrap();
    let bad_action = tool.execute(json!({ "action": "hover", "file": "app.ts" })).await;
    assert!(bad_action.is_error);
    assert!(
        bad_action.content.contains("Invalid LSP action"),
        "{}",
        bad_action.content
    );

    std::fs::write(workspace.join("main.rs"), "fn main() {}\n").unwrap();
    let unconfigured = tool
        .execute(json!({ "action": "diagnostics", "file": "main.rs" }))
        .await;
    assert!(unconfigured.is_error);
    assert!(
        unconfigured.content.contains("configured languages: typescript"),
        "{}",
        unconfigured.content
    );

    let missing_line = tool
        .execute(json!({ "action": "definition", "file": "app.ts", "character": 1 }))
        .await;
    assert!(missing_line.is_error);
    assert!(missing_line.content.contains("'line'"), "{}", missing_line.content);

    let zero_line = tool
        .execute(json!({ "action": "definition", "file": "app.ts", "line": 0, "character": 1 }))
        .await;
    assert!(zero_line.is_error);
    assert!(zero_line.content.contains(">= 1"), "{}", zero_line.content);
}

#[tokio::test]
async fn silent_server_times_out_and_is_dropped() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = dir.path().to_path_buf();
    std::fs::write(workspace.join("a.ts"), "const a = 1;\n").unwrap();
    #[cfg(windows)]
    let config = entry("powershell", vec!["-NoProfile", "-Command", "Start-Sleep -Seconds 30"]);
    #[cfg(not(windows))]
    let config = entry("sh", vec!["-c", "sleep 30"]);
    let service = LspService::with_timeouts(
        config_for("typescript", config),
        workspace.clone(),
        LspTimeouts {
            init: Duration::from_millis(300),
            request: Duration::from_millis(300),
            diagnostics: Duration::from_millis(300),
        },
    );
    let error = service.diagnostics(&workspace.join("a.ts")).await.unwrap_err();
    assert!(error.contains("initialize failed"), "{error}");
    assert!(error.contains("timed out"), "{error}");
    // A failed start leaves no live server in the pool.
    assert!(service.servers.lock().await.is_empty());
    service.shutdown().await;
}

#[tokio::test]
async fn missing_binary_pool_state_is_clean() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = dir.path().to_path_buf();
    std::fs::write(workspace.join("a.rs"), "fn main() {}\n").unwrap();
    let service = LspService::new(
        config_for("rust", entry("aionrs-definitely-missing-lsp-binary", vec![])),
        workspace.clone(),
    );
    let _ = service.diagnostics(&workspace.join("a.rs")).await.unwrap_err();
    assert!(service.servers.lock().await.is_empty());
}
