use std::time::Duration;

use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::Command;

use super::ContainedChild;

async fn spawn_with_grandchild() -> (ContainedChild, BufReader<tokio::process::ChildStdout>) {
    let mut command = grandchild_command();
    command.stdout(std::process::Stdio::piped());
    let mut child = ContainedChild::spawn(&mut command).expect("spawn contained child");
    let stdout = child.take_stdout().expect("stdout pipe");
    (child, BufReader::new(stdout))
}

/// Command that starts a long-lived grandchild, prints its pid, then waits.
#[cfg(windows)]
fn grandchild_command() -> Command {
    let script = "$p = Start-Process -FilePath powershell -ArgumentList '-NoProfile', '-Command', 'Start-Sleep -Seconds 20' -PassThru -WindowStyle Hidden; Write-Output $p.Id; Wait-Process -Id $p.Id";
    let mut command = Command::new("powershell");
    command.args(["-NoProfile", "-Command", script]);
    command
}

#[cfg(unix)]
fn grandchild_command() -> Command {
    let mut command = Command::new("sh");
    command.args(["-c", "sleep 20 & echo $!; wait"]);
    command
}

async fn read_pid(reader: &mut BufReader<tokio::process::ChildStdout>) -> u32 {
    let mut line = String::new();
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            line.clear();
            let n = reader.read_line(&mut line).await.expect("read child stdout");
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
async fn terminate_kills_grandchild_process_tree() {
    let (mut child, mut stdout) = spawn_with_grandchild().await;
    let grandchild = read_pid(&mut stdout).await;
    assert!(process_alive(grandchild), "grandchild {grandchild} should be running");

    child.terminate().expect("terminate process tree");
    assert_process_exits(grandchild, "contained terminate").await;
}

#[tokio::test]
async fn drop_kills_grandchild_process_tree() {
    let (child, mut stdout) = spawn_with_grandchild().await;
    let grandchild = read_pid(&mut stdout).await;
    assert!(process_alive(grandchild), "grandchild {grandchild} should be running");

    drop(child);
    assert_process_exits(grandchild, "contained drop").await;
}

async fn assert_process_exits(pid: u32, label: &str) {
    for _ in 0..60 {
        if !process_alive(pid) {
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("process {pid} was still alive after {label}");
}

#[cfg(unix)]
fn process_alive(pid: u32) -> bool {
    let Ok(target) = i32::try_from(pid) else {
        return false;
    };
    let rc = unsafe { libc::kill(target, 0) };
    rc == 0 || !matches!(std::io::Error::last_os_error().raw_os_error(), Some(libc::ESRCH))
}

#[cfg(windows)]
fn process_alive(pid: u32) -> bool {
    use windows_sys::Win32::Foundation::{CloseHandle, WAIT_TIMEOUT};
    use windows_sys::Win32::System::Threading::{OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, WaitForSingleObject};

    const SYNCHRONIZE: u32 = 0x0010_0000;

    let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION | SYNCHRONIZE, 0, pid) };
    if handle.is_null() {
        return false;
    }
    let wait_result = unsafe { WaitForSingleObject(handle, 0) };
    unsafe { CloseHandle(handle) };
    wait_result == WAIT_TIMEOUT
}
