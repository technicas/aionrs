use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use async_trait::async_trait;

use aion_protocol::elicitation::{ElicitationOutcome, ElicitationRequest};

use super::*;

static NEXT_TEMP: AtomicU64 = AtomicU64::new(1);

fn temp_path(tag: &str) -> PathBuf {
    let id = NEXT_TEMP.fetch_add(1, Ordering::Relaxed);
    std::env::temp_dir().join(format!("aion-mcp-stdio-test-{}-{}-{}", std::process::id(), tag, id))
}

struct TempFiles(Vec<PathBuf>);

impl TempFiles {
    fn new() -> Self {
        Self(Vec::new())
    }

    fn path(&mut self, tag: &str) -> PathBuf {
        let path = temp_path(tag);
        self.0.push(path.clone());
        path
    }
}

impl Drop for TempFiles {
    fn drop(&mut self) {
        for path in &self.0 {
            let _ = std::fs::remove_file(path);
        }
    }
}

async fn read_pid_file(path: &Path) -> u32 {
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            if let Ok(text) = std::fs::read_to_string(path)
                && let Ok(pid) = text.trim().parse::<u32>()
            {
                return pid;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .expect("timed out waiting for grandchild pid file")
}

/// Command that starts a long-lived grandchild, writes its pid to `pid_file`,
/// then waits for the grandchild.
fn grandchild_command(pid_file: &Path) -> (&'static str, Vec<String>) {
    let pid_file = pid_file.display().to_string();
    #[cfg(windows)]
    {
        let script = format!(
            "$p = Start-Process -FilePath powershell -ArgumentList '-NoProfile', '-Command', 'Start-Sleep -Seconds 20' -PassThru -WindowStyle Hidden; Set-Content -Path '{}' -Value $p.Id; Wait-Process -Id $p.Id",
            pid_file
        );
        ("powershell", vec!["-NoProfile".into(), "-Command".into(), script])
    }
    #[cfg(not(windows))]
    {
        let script = format!("sleep 20 & echo $! > '{}'; wait", pid_file);
        ("sh", vec!["-c".into(), script])
    }
}

#[tokio::test]
async fn close_terminates_grandchild_process_tree() {
    let mut files = TempFiles::new();
    let pid_file = files.path("close");
    let (command, args) = grandchild_command(&pid_file);
    let transport = StdioTransport::spawn(command, &args, &HashMap::new())
        .await
        .expect("spawn stdio transport");
    let grandchild = read_pid_file(&pid_file).await;
    assert!(
        process_alive(grandchild).await,
        "grandchild {grandchild} should be running"
    );

    transport.close().await.expect("close transport");
    assert_process_exits(grandchild, "stdio close").await;
}

#[tokio::test]
async fn drop_terminates_grandchild_process_tree() {
    let mut files = TempFiles::new();
    let pid_file = files.path("drop");
    let (command, args) = grandchild_command(&pid_file);
    let transport = StdioTransport::spawn(command, &args, &HashMap::new())
        .await
        .expect("spawn stdio transport");
    let grandchild = read_pid_file(&pid_file).await;
    assert!(
        process_alive(grandchild).await,
        "grandchild {grandchild} should be running"
    );

    drop(transport);
    assert_process_exits(grandchild, "stdio drop").await;
}

struct AcceptHandler;

#[async_trait]
impl ElicitationHandler for AcceptHandler {
    async fn elicit(&self, request: ElicitationRequest) -> ElicitationOutcome {
        assert_eq!(request.server, "aionui-cua");
        assert_eq!(request.message, "Allow CUA to control Notepad?");
        ElicitationOutcome::accept(serde_json::json!({ "allow": true }))
    }
}

fn elicitation_server_command(response_file: &Path) -> (&'static str, Vec<String>) {
    let response_file = response_file.display().to_string();
    let request_line = r#"{"jsonrpc":"2.0","id":99,"method":"elicitation/create","params":{"message":"Allow CUA to control Notepad?","requestedSchema":{"type":"object","properties":{"allow":{"type":"boolean"}}}}}"#;
    #[cfg(windows)]
    {
        let script = format!(
            "[Console]::Out.WriteLine('{}'); [Console]::Out.Flush(); $line = [Console]::In.ReadLine(); [IO.File]::WriteAllText('{}', $line); Start-Sleep -Seconds 30",
            request_line, response_file
        );
        ("powershell", vec!["-NoProfile".into(), "-Command".into(), script])
    }
    #[cfg(not(windows))]
    {
        let script = format!(
            "printf '%s\\n' '{}'; IFS= read -r line; printf '%s' \"$line\" > '{}'; sleep 30",
            request_line, response_file
        );
        ("sh", vec!["-c".into(), script])
    }
}

#[tokio::test]
async fn stdio_transport_answers_server_elicitation_request() {
    let mut files = TempFiles::new();
    let response_file = files.path("elicit-response");
    let (command, args) = elicitation_server_command(&response_file);
    let transport = StdioTransport::spawn_with_elicitation(
        command,
        &args,
        &HashMap::new(),
        "aionui-cua",
        Some(Arc::new(AcceptHandler)),
    )
    .await
    .expect("spawn stdio transport with elicitation handler");

    let text = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            if let Ok(text) = std::fs::read_to_string(&response_file)
                && !text.trim().is_empty()
            {
                return text;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .expect("timed out waiting for elicitation response");
    let response: serde_json::Value = serde_json::from_str(&text).expect("response should be JSON");
    assert_eq!(response["jsonrpc"], "2.0");
    assert_eq!(response["id"], 99);
    assert_eq!(response["result"]["action"], "accept");
    assert_eq!(response["result"]["content"]["allow"], true);

    transport.close().await.expect("close transport");
}

async fn assert_process_exits(pid: u32, label: &str) {
    for _ in 0..60 {
        if !process_alive(pid).await {
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("process {pid} was still alive after {label}");
}

async fn process_alive(pid: u32) -> bool {
    #[cfg(windows)]
    {
        let script = format!("if (Get-Process -Id {pid} -ErrorAction SilentlyContinue) {{ exit 0 }} else {{ exit 1 }}");
        let status = tokio::process::Command::new("powershell")
            .args(["-NoProfile", "-Command", &script])
            .status()
            .await
            .expect("query process state");
        status.success()
    }
    #[cfg(not(windows))]
    {
        tokio::process::Command::new("kill")
            .args(["-0", &pid.to_string()])
            .status()
            .await
            .map(|status| status.success())
            .unwrap_or(false)
    }
}
