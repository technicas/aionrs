use std::collections::HashMap;
use std::os::windows::io::RawHandle;
use std::time::Duration;

use windows_sys::Win32::Foundation::{CloseHandle, FILETIME, HANDLE, INVALID_HANDLE_VALUE, WAIT_TIMEOUT};
use windows_sys::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS, TH32CS_SNAPTHREAD,
    THREADENTRY32, Thread32First, Thread32Next,
};
use windows_sys::Win32::System::JobObjects::{AssignProcessToJobObject, CreateJobObjectW, TerminateJobObject};
use windows_sys::Win32::System::Threading::{
    GetProcessTimes, OpenProcess, OpenThread, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_TERMINATE, ResumeThread,
    THREAD_SUSPEND_RESUME, TerminateProcess, WaitForSingleObject,
};

const SYNCHRONIZE: u32 = 0x0010_0000;
const MAX_TREE_SWEEP_ROUNDS: usize = 12;
const TREE_SWEEP_INTERVAL: Duration = Duration::from_millis(10);

pub(crate) struct JobObject {
    job: HANDLE,
    root_pid: u32,
    root_created: Option<u64>,
}

unsafe impl Send for JobObject {}
unsafe impl Sync for JobObject {}

impl JobObject {
    pub(crate) fn assign_and_resume(child_raw: RawHandle, pid: u32) -> std::result::Result<Self, String> {
        let job = unsafe { CreateJobObjectW(std::ptr::null(), std::ptr::null()) };
        if job.is_null() {
            return Err(format!("CreateJobObjectW failed: {}", std::io::Error::last_os_error()));
        }

        let this = Self {
            job,
            root_pid: pid,
            root_created: process_creation_time(pid),
        };

        let ok = unsafe { AssignProcessToJobObject(job, child_raw as HANDLE) };
        if ok == 0 {
            return Err(format!(
                "AssignProcessToJobObject failed: {}",
                std::io::Error::last_os_error()
            ));
        }

        if let Err(error) = resume_threads(pid) {
            let _ = this.terminate();
            return Err(format!("resume failed: {error}"));
        }

        Ok(this)
    }

    pub(crate) fn terminate(&self) -> std::io::Result<()> {
        // BUG-187: packaged shells (for example the Microsoft Store `pwsh`
        // MSIX) can spawn children outside this Job Object, so terminating the
        // job only kills the direct child. Snapshot the descendant tree before
        // the job kill (while the root is alive), terminate the job, then
        // terminate any remaining descendants by identity and sweep for late
        // children.
        let mut known: HashMap<u32, Option<u64>> = HashMap::new();
        if self.root_pid != 0 {
            known.insert(self.root_pid, self.root_created);
        }
        expand_descendants(&mut known, &snapshot_processes());
        let result = self.terminate_job();
        terminate_process_tree(known);
        result
    }

    fn terminate_job(&self) -> std::io::Result<()> {
        let ok = unsafe { TerminateJobObject(self.job, 1) };
        if ok == 0 {
            Err(std::io::Error::last_os_error())
        } else {
            Ok(())
        }
    }
}

impl Drop for JobObject {
    fn drop(&mut self) {
        unsafe { CloseHandle(self.job) };
    }
}

#[derive(Clone, Copy)]
struct ProcessSnapshotEntry {
    pid: u32,
    ppid: u32,
    created: Option<u64>,
}

fn process_creation_time(pid: u32) -> Option<u64> {
    if pid == 0 {
        return None;
    }
    let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
    if handle.is_null() {
        return None;
    }
    let created = process_creation_time_from_handle(handle);
    unsafe { CloseHandle(handle) };
    created
}

fn process_creation_time_from_handle(handle: HANDLE) -> Option<u64> {
    let mut creation = FILETIME {
        dwLowDateTime: 0,
        dwHighDateTime: 0,
    };
    let mut exit = FILETIME {
        dwLowDateTime: 0,
        dwHighDateTime: 0,
    };
    let mut kernel = FILETIME {
        dwLowDateTime: 0,
        dwHighDateTime: 0,
    };
    let mut user = FILETIME {
        dwLowDateTime: 0,
        dwHighDateTime: 0,
    };
    let ok = unsafe { GetProcessTimes(handle, &mut creation, &mut exit, &mut kernel, &mut user) };
    if ok == 0 {
        return None;
    }
    Some(((creation.dwHighDateTime as u64) << 32) | creation.dwLowDateTime as u64)
}

fn snapshot_processes() -> Vec<ProcessSnapshotEntry> {
    let mut processes = Vec::new();
    unsafe {
        let snapshot = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if snapshot == INVALID_HANDLE_VALUE {
            return processes;
        }
        let mut entry: PROCESSENTRY32W = std::mem::zeroed();
        entry.dwSize = std::mem::size_of::<PROCESSENTRY32W>() as u32;
        let mut ok = Process32FirstW(snapshot, &mut entry);
        while ok != 0 {
            processes.push(ProcessSnapshotEntry {
                pid: entry.th32ProcessID,
                ppid: entry.th32ParentProcessID,
                created: process_creation_time(entry.th32ProcessID),
            });
            entry.dwSize = std::mem::size_of::<PROCESSENTRY32W>() as u32;
            ok = Process32NextW(snapshot, &mut entry);
        }
        CloseHandle(snapshot);
    }
    processes
}

fn expand_descendants(known: &mut HashMap<u32, Option<u64>>, processes: &[ProcessSnapshotEntry]) {
    let current: HashMap<u32, Option<u64>> = processes.iter().map(|process| (process.pid, process.created)).collect();
    loop {
        let mut added = false;
        for process in processes {
            if process.pid == 0 || process.pid == std::process::id() || known.contains_key(&process.pid) {
                continue;
            }
            let Some(parent_created) = known.get(&process.ppid) else {
                continue;
            };
            // If the parent pid is alive under a different creation time the
            // pid was reused; this process is not a descendant of our root.
            if let (Some(Some(actual)), Some(expected)) = (current.get(&process.ppid), parent_created)
                && actual != expected
            {
                continue;
            }
            known.insert(process.pid, process.created);
            added = true;
        }
        if !added {
            break;
        }
    }
}

fn terminate_process_tree(mut known: HashMap<u32, Option<u64>>) {
    let self_pid = std::process::id();
    for _ in 0..MAX_TREE_SWEEP_ROUNDS {
        let processes = snapshot_processes();
        expand_descendants(&mut known, &processes);
        let mut terminated_any = false;
        for (&pid, &expected_created) in &known {
            if pid == 0 || pid == 4 || pid == self_pid {
                continue;
            }
            let Some(handle) = open_verified_for_termination(pid, expected_created) else {
                continue;
            };
            let still_running = unsafe { WaitForSingleObject(handle, 0) } == WAIT_TIMEOUT;
            if still_running {
                let _terminated = unsafe { TerminateProcess(handle, 1) };
                terminated_any = true;
            }
            unsafe { CloseHandle(handle) };
        }
        if !terminated_any {
            break;
        }
        std::thread::sleep(TREE_SWEEP_INTERVAL);
    }
}

fn open_verified_for_termination(pid: u32, expected_created: Option<u64>) -> Option<HANDLE> {
    let access = PROCESS_TERMINATE | PROCESS_QUERY_LIMITED_INFORMATION | SYNCHRONIZE;
    let handle = unsafe { OpenProcess(access, 0, pid) };
    if handle.is_null() {
        return None;
    }
    if let Some(expected) = expected_created
        && process_creation_time_from_handle(handle) != Some(expected)
    {
        unsafe { CloseHandle(handle) };
        return None;
    }
    Some(handle)
}

fn resume_threads(pid: u32) -> std::result::Result<(), String> {
    let snapshot = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0) };
    if snapshot == INVALID_HANDLE_VALUE {
        return Err(format!(
            "CreateToolhelp32Snapshot failed: {}",
            std::io::Error::last_os_error()
        ));
    }

    let result = resume_threads_from_snapshot(snapshot, pid);
    unsafe { CloseHandle(snapshot) };
    result
}

fn resume_threads_from_snapshot(snapshot: HANDLE, pid: u32) -> std::result::Result<(), String> {
    let mut entry: THREADENTRY32 = unsafe { std::mem::zeroed() };
    entry.dwSize = std::mem::size_of::<THREADENTRY32>() as u32;

    let mut ok = unsafe { Thread32First(snapshot, &mut entry) };
    if ok == 0 {
        return Err(format!("Thread32First failed: {}", std::io::Error::last_os_error()));
    }

    let mut resumed = 0_u32;
    while ok != 0 {
        if entry.th32OwnerProcessID == pid {
            resume_thread(entry.th32ThreadID)?;
            resumed += 1;
        }
        entry.dwSize = std::mem::size_of::<THREADENTRY32>() as u32;
        ok = unsafe { Thread32Next(snapshot, &mut entry) };
    }

    if resumed == 0 {
        return Err(format!("no threads found for child process {pid}"));
    }

    Ok(())
}

fn resume_thread(thread_id: u32) -> std::result::Result<(), String> {
    let thread = unsafe { OpenThread(THREAD_SUSPEND_RESUME, 0, thread_id) };
    if thread.is_null() {
        return Err(format!(
            "OpenThread({thread_id}) failed: {}",
            std::io::Error::last_os_error()
        ));
    }

    let resume_result = unsafe { ResumeThread(thread) };
    unsafe { CloseHandle(thread) };

    if resume_result == u32::MAX {
        return Err(format!(
            "ResumeThread({thread_id}) failed: {}",
            std::io::Error::last_os_error()
        ));
    }

    Ok(())
}
