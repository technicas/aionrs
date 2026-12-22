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

/// BUG-187: packaged/Store `pwsh` (observed with PowerShell 7.7 MSIX) spawns
/// native children outside the containing Job Object. Terminating the job kills
/// the direct `pwsh` child only; `cmd.exe` and `ping.exe` must still die.
#[cfg(windows)]
async fn spawn_pwsh_cmd_ping_chain() -> Option<(ContainedChild, u32, Vec<u32>)> {
    let mut command = Command::new("pwsh");
    command.args(["-NoProfile", "-Command", "cmd /c ping -n 30 127.0.0.1 >nul"]);
    let Ok(child) = ContainedChild::spawn(&mut command) else {
        eprintln!("skipping BUG-187 pwsh chain test: pwsh is not available");
        return None;
    };
    let root = child.id().expect("contained child should expose its pid");
    let mut descendants = Vec::new();
    for _ in 0..100 {
        descendants = descendant_pids(root);
        if descendants.len() >= 2 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(
        descendants.len() >= 2,
        "expected pwsh -> cmd -> ping descendants, got {descendants:?}"
    );
    for &pid in &descendants {
        assert!(process_alive(pid), "descendant {pid} should be running");
    }
    Some((child, root, descendants))
}

#[cfg(windows)]
#[tokio::test]
async fn terminate_kills_descendants_of_packaged_pwsh() {
    let Some((mut child, _root, descendants)) = spawn_pwsh_cmd_ping_chain().await else {
        return;
    };

    child.terminate().expect("terminate process tree");
    assert_descendants_exit(&descendants, "contained terminate").await;
}

#[cfg(windows)]
#[tokio::test]
async fn drop_kills_descendants_of_packaged_pwsh() {
    let Some((child, _root, descendants)) = spawn_pwsh_cmd_ping_chain().await else {
        return;
    };

    drop(child);
    assert_descendants_exit(&descendants, "contained drop").await;
}

#[cfg(windows)]
fn descendant_pids(root: u32) -> Vec<u32> {
    use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
    };

    let mut pairs = Vec::new();
    unsafe {
        let snapshot = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if snapshot == INVALID_HANDLE_VALUE {
            return Vec::new();
        }
        let mut entry: PROCESSENTRY32W = std::mem::zeroed();
        entry.dwSize = std::mem::size_of::<PROCESSENTRY32W>() as u32;
        let mut ok = Process32FirstW(snapshot, &mut entry);
        while ok != 0 {
            pairs.push((entry.th32ProcessID, entry.th32ParentProcessID));
            entry.dwSize = std::mem::size_of::<PROCESSENTRY32W>() as u32;
            ok = Process32NextW(snapshot, &mut entry);
        }
        CloseHandle(snapshot);
    }

    let mut descendants = Vec::new();
    let mut frontier = vec![root];
    while let Some(parent) = frontier.pop() {
        for &(pid, ppid) in &pairs {
            if ppid == parent && pid != root && pid != std::process::id() && !descendants.contains(&pid) {
                descendants.push(pid);
                frontier.push(pid);
            }
        }
    }
    descendants
}

#[cfg(windows)]
async fn assert_descendants_exit(pids: &[u32], label: &str) {
    let mut leaked = Vec::new();
    for &pid in pids {
        let mut exited = false;
        for _ in 0..60 {
            if !process_alive(pid) {
                exited = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        if !exited {
            leaked.push(pid);
        }
    }
    if !leaked.is_empty() {
        // Never leave ping/cmd behind even when the assertion fails.
        for &pid in &leaked {
            force_kill(pid);
        }
        panic!("descendants {leaked:?} were still alive after {label}");
    }
}

#[cfg(windows)]
fn force_kill(pid: u32) {
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::Threading::{OpenProcess, PROCESS_TERMINATE, TerminateProcess};

    let handle = unsafe { OpenProcess(PROCESS_TERMINATE, 0, pid) };
    if !handle.is_null() {
        unsafe {
            TerminateProcess(handle, 1);
            CloseHandle(handle);
        }
    }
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
