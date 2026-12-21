use std::collections::HashMap;
use std::time::Duration;

use tokio::io::AsyncBufReadExt;

use super::*;

fn grandchild_command() -> (&'static str, Vec<String>) {
    #[cfg(windows)]
    {
        let script = "$p = Start-Process -FilePath powershell -ArgumentList '-NoProfile', '-Command', 'Start-Sleep -Seconds 20' -PassThru -WindowStyle Hidden; Write-Output $p.Id; Wait-Process -Id $p.Id";
        (
            "powershell",
            vec!["-NoProfile".into(), "-Command".into(), script.into()],
        )
    }
    #[cfg(not(windows))]
    {
        ("sh", vec!["-c".into(), "sleep 20 & echo $!; wait".into()])
    }
}

async fn read_grandchild_pid(transport: &StdioTransport) -> u32 {
    let mut stdout = transport.stdout.lock().await;
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let mut line = String::new();
            let n = stdout.read_line(&mut line).await.expect("read child stdout");
            assert!(n > 0, "child exited before printing grandchild pid");
            if let Ok(pid) = line.trim().parse::<u32>() {
                return pid;
            }
        }
    })
    .await
    .expect("timed out waiting for grandchild pid")
}

#[tokio::test]
async fn close_terminates_grandchild_process_tree() {
    let (command, args) = grandchild_command();
    let transport = StdioTransport::spawn(command, &args, &HashMap::new())
        .await
        .expect("spawn stdio transport");
    let grandchild = read_grandchild_pid(&transport).await;
    assert!(
        process_alive(grandchild).await,
        "grandchild {grandchild} should be running"
    );

    transport.close().await.expect("close transport");
    assert_process_exits(grandchild, "stdio close").await;
}

#[tokio::test]
async fn drop_terminates_grandchild_process_tree() {
    let (command, args) = grandchild_command();
    let transport = StdioTransport::spawn(command, &args, &HashMap::new())
        .await
        .expect("spawn stdio transport");
    let grandchild = read_grandchild_pid(&transport).await;
    assert!(
        process_alive(grandchild).await,
        "grandchild {grandchild} should be running"
    );

    drop(transport);
    assert_process_exits(grandchild, "stdio drop").await;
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
