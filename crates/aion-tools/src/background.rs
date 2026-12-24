//! Background process table for `ExecCommand` (`run_in_background`) and its
//! companion tools (`BashOutput`, `KillShell`, `ListBackgroundTasks`).
//!
//! Each background task owns a containment handle ([`ContainedChild`]) so its
//! whole process tree can be terminated (Windows Job Object / Unix process
//! group), and redirects stdout/stderr into a per-task log file under the
//! manager-controlled log directory. No user-supplied path participates in the
//! log location.

use std::collections::HashMap;
use std::fs::{File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use aion_config::shell::{ResolvedShell, shell_command_builder};
use aion_process::{ContainedChild, DEFAULT_POST_PROCESS_DRAIN};
pub use aion_protocol::events::BackgroundTaskStatus;
use tokio::io::AsyncReadExt;
use tokio::task::JoinHandle;

/// Maximum number of tasks (running + finished) retained per session.
pub const MAX_BACKGROUND_TASKS: usize = 64;
/// Maximum wait requested via `BashOutput`'s `wait` parameter.
pub const MAX_WAIT_MS: u64 = 600_000;
/// Maximum bytes returned by one `BashOutput` call.
pub const MAX_READ_BYTES: usize = 50_000;
/// Per-stream in-memory buffer cap while a foreground command is within its
/// auto-background grace period (early exits return via the foreground format).
const MAX_GRACE_STREAM_BYTES: usize = 1024 * 1024;
const KILL_WAIT: Duration = Duration::from_secs(2);
const POLL_INTERVAL: Duration = Duration::from_millis(25);
/// How often the background watcher polls a live task for exit.
const WATCH_INTERVAL: Duration = Duration::from_millis(50);

static NEXT_MANAGER_ID: AtomicU64 = AtomicU64::new(0);

#[derive(Debug, Clone)]
pub struct BackgroundTaskSnapshot {
    pub id: String,
    pub command: String,
    pub status: BackgroundTaskStatus,
    pub exit_code: Option<i32>,
    pub output_path: PathBuf,
    pub elapsed_ms: u64,
}

impl BackgroundTaskSnapshot {
    pub fn status_line(&self) -> String {
        match (self.status, self.exit_code) {
            (BackgroundTaskStatus::Killed, _) => BackgroundTaskStatus::Killed.as_str().to_string(),
            (_, Some(code)) => format!("{} (exit code {code})", self.status.as_str()),
            (_, None) => self.status.as_str().to_string(),
        }
    }
}

/// Terminal-state update emitted once when a background task stops running
/// (natural exit or kill). The output body is intentionally absent; read it
/// with `BashOutput` / the task log file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BackgroundTaskUpdate {
    pub task_id: String,
    pub status: BackgroundTaskStatus,
    pub exit_code: Option<i32>,
    pub output_path: PathBuf,
    pub elapsed_ms: u64,
}

/// Host-installed listener for terminal background task updates. Called from
/// the watcher task or from `read`/`list`/`kill` refresh paths, never while a
/// task lock is held.
pub trait BackgroundTaskObserver: Send + Sync {
    fn on_background_task_update(&self, update: &BackgroundTaskUpdate);

    /// Called after a tool call returned a terminal snapshot for `task_id`
    /// (via `BashOutput`, `KillShell`, or `ListBackgroundTasks`), or when the
    /// task list included a terminal task. Observers that queue completion
    /// notices use this to acknowledge the task so the model does not receive
    /// the same terminal state twice. Default implementation does nothing.
    fn on_background_task_observed(&self, _task_id: &str) {}
}

#[derive(Debug)]
pub struct ReadOutput {
    pub snapshot: BackgroundTaskSnapshot,
    /// New output since the previous `BashOutput` call for this task (may be
    /// filtered). Empty when nothing new arrived.
    pub output: String,
    /// More unread bytes remain in the log after this call.
    pub has_more: bool,
}

/// Outcome of running a command with a foreground grace period.
#[derive(Debug)]
pub enum GraceOutcome {
    /// The command exited within the grace period; return the foreground format.
    Exited {
        exit_code: Option<i32>,
        stdout: Vec<u8>,
        stderr: Vec<u8>,
    },
    /// The grace period elapsed while the command was still running; it is now
    /// a regular background task.
    Promoted(BackgroundTaskSnapshot),
    /// The turn was cancelled during the grace period and the process tree was
    /// terminated.
    Cancelled { stdout: Vec<u8>, stderr: Vec<u8> },
}

/// Why `spawn_with_grace` could not run the grace path.
#[derive(Debug)]
pub enum GraceError {
    /// Log-file setup failed before the process started; the caller may fall
    /// back to the legacy foreground path.
    Setup(String),
    /// Spawning or promoting the process failed (reported to the model).
    Execution(String),
}

#[derive(Clone, Copy)]
enum GraceStream {
    Stdout,
    Stderr,
}

#[derive(Default)]
struct GraceBuffers {
    stdout: Vec<u8>,
    stderr: Vec<u8>,
    stdout_truncated: bool,
    stderr_truncated: bool,
}

impl GraceBuffers {
    fn append(&mut self, stream: GraceStream, data: &[u8]) {
        let (buffer, truncated) = match stream {
            GraceStream::Stdout => (&mut self.stdout, &mut self.stdout_truncated),
            GraceStream::Stderr => (&mut self.stderr, &mut self.stderr_truncated),
        };
        if *truncated {
            return;
        }
        let remaining = MAX_GRACE_STREAM_BYTES.saturating_sub(buffer.len());
        if data.len() <= remaining {
            buffer.extend_from_slice(data);
        } else {
            buffer.extend_from_slice(&data[..remaining]);
            *truncated = true;
        }
    }
}

/// Options for [`BackgroundTaskManager::monitor_with_cancel`].
pub struct MonitorOptions<'a> {
    pub until: Option<&'a str>,
    pub lines: Option<usize>,
    pub timeout_ms: u64,
    pub cancel: Option<&'a dyn crate::tool::CancelWait>,
}

/// Why a `Monitor` wait returned.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MonitorStop {
    UntilMatched { needle: String },
    LinesReached { lines: usize },
    TaskFinished,
    TimedOut { timeout_ms: u64 },
    Cancelled,
    OutputLimit,
}

/// Incremental batch read returned by `Monitor`.
#[derive(Debug)]
pub struct MonitorOutput {
    pub snapshot: BackgroundTaskSnapshot,
    pub output: String,
    /// More unread output remains after this batch.
    pub has_more: bool,
    pub stop: MonitorStop,
    pub elapsed_ms: u64,
}

struct TaskState {
    command: String,
    output_path: PathBuf,
    status: BackgroundTaskStatus,
    exit_code: Option<i32>,
    killed: bool,
    read_offset: u64,
    started_at: Instant,
    child: Option<ContainedChild>,
}

impl TaskState {
    fn snapshot(&self, id: &str) -> BackgroundTaskSnapshot {
        BackgroundTaskSnapshot {
            id: id.to_owned(),
            command: self.command.clone(),
            status: self.status,
            exit_code: self.exit_code,
            output_path: self.output_path.clone(),
            elapsed_ms: self.started_at.elapsed().as_millis() as u64,
        }
    }

    /// Refresh the OS process status. Returns a terminal [`BackgroundTaskUpdate`]
    /// exactly once — on the transition out of `Running` — so every refresh
    /// path (watcher, `read`, `list`, `kill`) shares one emit-once guarantee.
    fn refresh(&mut self, id: &str) -> Option<BackgroundTaskUpdate> {
        if self.status != BackgroundTaskStatus::Running {
            return None;
        }
        let exited = match self.child.as_mut() {
            Some(child) => child.try_wait().unwrap_or_default(),
            None => None,
        };
        let status = exited?;
        if self.killed {
            // A forced termination's exit code is synthetic; omit it.
            self.exit_code = None;
            self.status = BackgroundTaskStatus::Killed;
        } else {
            self.exit_code = status.code();
            self.status = if self.exit_code == Some(0) {
                BackgroundTaskStatus::Completed
            } else {
                BackgroundTaskStatus::Failed
            };
        }
        self.child = None;
        Some(BackgroundTaskUpdate {
            task_id: id.to_owned(),
            status: self.status,
            exit_code: self.exit_code,
            output_path: self.output_path.clone(),
            elapsed_ms: self.started_at.elapsed().as_millis() as u64,
        })
    }
}

struct TaskEntry {
    id: String,
    state: Mutex<TaskState>,
}

impl TaskEntry {
    fn lock(&self) -> std::sync::MutexGuard<'_, TaskState> {
        self.state.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

pub struct BackgroundTaskManager {
    log_dir: PathBuf,
    owned_dir: Option<PathBuf>,
    next_id: AtomicU64,
    tasks: Mutex<HashMap<String, Arc<TaskEntry>>>,
    observer: Option<Arc<dyn BackgroundTaskObserver>>,
}

impl BackgroundTaskManager {
    /// Manager writing task logs under `log_dir` (created lazily at spawn).
    pub fn new(log_dir: PathBuf) -> Self {
        Self {
            log_dir,
            owned_dir: None,
            next_id: AtomicU64::new(1),
            tasks: Mutex::new(HashMap::new()),
            observer: None,
        }
    }

    /// Manager with a unique directory under the OS temp dir, removed on drop.
    pub fn with_temp_dir() -> Self {
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|elapsed| elapsed.as_nanos())
            .unwrap_or(0);
        let suffix = NEXT_MANAGER_ID.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("aionrs-background-{}-{unique:x}-{suffix}", std::process::id()));
        Self {
            log_dir: dir.clone(),
            owned_dir: Some(dir),
            next_id: AtomicU64::new(1),
            tasks: Mutex::new(HashMap::new()),
            observer: None,
        }
    }

    /// Install an observer that receives one terminal update per task.
    /// Without an observer no events are emitted (lazy refresh still works).
    pub fn with_observer(mut self, observer: Arc<dyn BackgroundTaskObserver>) -> Self {
        self.observer = Some(observer);
        self
    }

    fn notify(&self, update: Option<BackgroundTaskUpdate>) {
        if let (Some(observer), Some(update)) = (&self.observer, update) {
            observer.on_background_task_update(&update);
        }
    }

    fn observe_terminal(&self, snapshot: &BackgroundTaskSnapshot) {
        if snapshot.status == BackgroundTaskStatus::Running {
            return;
        }
        if let Some(observer) = &self.observer {
            observer.on_background_task_observed(&snapshot.id);
        }
    }

    pub fn log_dir(&self) -> &Path {
        &self.log_dir
    }

    fn tasks(&self) -> std::sync::MutexGuard<'_, HashMap<String, Arc<TaskEntry>>> {
        self.tasks.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn lookup(&self, id: &str) -> Result<Arc<TaskEntry>, String> {
        self.tasks()
            .get(id)
            .cloned()
            .ok_or_else(|| format!("Background task not found: {id}"))
    }

    fn next_task_id(&self) -> String {
        loop {
            let sequence = self.next_id.fetch_add(1, Ordering::Relaxed);
            let id = format!("b{sequence:07x}");
            if !self.tasks().contains_key(&id) {
                return id;
            }
        }
    }

    /// Spawn `command` in the background. Returns immediately with the task
    /// snapshot (status `running`); stdout and stderr are appended to the
    /// task's log file.
    pub fn spawn(
        &self,
        command: &str,
        shell: &ResolvedShell,
        cwd: &Path,
        runtime_env: &HashMap<String, String>,
    ) -> Result<BackgroundTaskSnapshot, String> {
        if self.tasks().len() >= MAX_BACKGROUND_TASKS {
            return Err(format!(
                "Too many background tasks (maximum {MAX_BACKGROUND_TASKS}); stop or let some finish first"
            ));
        }
        std::fs::create_dir_all(&self.log_dir).map_err(|error| {
            format!(
                "Failed to create background task log directory {}: {error}",
                self.log_dir.display()
            )
        })?;

        let id = self.next_task_id();
        let output_path = self.log_dir.join(format!("{id}.log"));
        let log_file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&output_path)
            .map_err(|error| format!("Failed to open background task log {}: {error}", output_path.display()))?;
        let stderr_file = log_file
            .try_clone()
            .map_err(|error| format!("Failed to clone background task log handle: {error}"))?;

        let mut builder = shell_command_builder(shell, command, false);
        builder
            .envs(runtime_env)
            .current_dir(cwd)
            .stdin(Stdio::null())
            .stdout(Stdio::from(log_file))
            .stderr(Stdio::from(stderr_file));

        let child = ContainedChild::spawn(&mut builder)
            .map_err(|error| format!("Failed to start background command: {error}"))?;
        let state = TaskState {
            command: command.to_owned(),
            output_path: output_path.clone(),
            status: BackgroundTaskStatus::Running,
            exit_code: None,
            killed: false,
            read_offset: 0,
            started_at: Instant::now(),
            child: Some(child),
        };
        let snapshot = state.snapshot(&id);
        let entry = Arc::new(TaskEntry {
            id: id.clone(),
            state: Mutex::new(state),
        });
        self.tasks().insert(id, Arc::clone(&entry));
        self.spawn_watcher(Arc::downgrade(&entry));
        tracing::info!(
            target: "aion_tools",
            task_id = %snapshot.id,
            shell_kind = shell.kind.name(),
            cwd = %cwd.display(),
            "background command started"
        );
        Ok(snapshot)
    }

    /// Whether another background task fits under [`MAX_BACKGROUND_TASKS`].
    pub fn has_capacity(&self) -> bool {
        self.tasks().len() < MAX_BACKGROUND_TASKS
    }

    /// Run `command` with a foreground grace period.
    ///
    /// While within `grace` the command behaves like a foreground call
    /// (stdout/stderr are streamed into the task log and a bounded in-memory
    /// buffer). If it exits in time the result is returned as
    /// [`GraceOutcome::Exited`] and the log file is removed. If the grace
    /// period elapses first the process is promoted into the background task
    /// table and [`GraceOutcome::Promoted`] is returned; readers keep
    /// appending to the same log file. Cancellation during the grace period
    /// terminates the process tree and returns [`GraceOutcome::Cancelled`].
    #[allow(clippy::too_many_arguments)]
    pub async fn spawn_with_grace(
        &self,
        command: &str,
        shell: &ResolvedShell,
        cwd: &Path,
        runtime_env: &HashMap<String, String>,
        grace: Duration,
        cancel: Option<&dyn crate::tool::CancelWait>,
    ) -> Result<GraceOutcome, GraceError> {
        std::fs::create_dir_all(&self.log_dir).map_err(|error| {
            GraceError::Setup(format!(
                "Failed to create background task log directory {}: {error}",
                self.log_dir.display()
            ))
        })?;
        let id = self.next_task_id();
        let output_path = self.log_dir.join(format!("{id}.log"));
        let log_file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&output_path)
            .map_err(|error| {
                GraceError::Setup(format!(
                    "Failed to open background task log {}: {error}",
                    output_path.display()
                ))
            })?;
        let log = Arc::new(Mutex::new(log_file));
        let buffers = Arc::new(Mutex::new(GraceBuffers::default()));
        let buffering = Arc::new(AtomicBool::new(true));

        let mut builder = shell_command_builder(shell, command, false);
        builder
            .envs(runtime_env)
            .current_dir(cwd)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = match ContainedChild::spawn(&mut builder) {
            Ok(child) => child,
            Err(error) => {
                let _remove_result = std::fs::remove_file(&output_path);
                return Err(GraceError::Execution(format!("Failed to execute command: {error}")));
            }
        };
        let started_at = Instant::now();
        let stdout_reader = child.take_stdout().map(|reader| {
            spawn_grace_reader(
                reader,
                GraceStream::Stdout,
                Arc::clone(&log),
                Arc::clone(&buffers),
                Arc::clone(&buffering),
            )
        });
        let stderr_reader = child.take_stderr().map(|reader| {
            spawn_grace_reader(
                reader,
                GraceStream::Stderr,
                Arc::clone(&log),
                Arc::clone(&buffers),
                Arc::clone(&buffering),
            )
        });

        let deadline = Instant::now() + grace;
        let mut exit_code: Option<Option<i32>> = None;
        let mut cancelled = false;
        loop {
            if let Ok(Some(status)) = child.try_wait() {
                exit_code = Some(status.code());
                break;
            }
            if cancel.is_some_and(|cancel| cancel.is_cancelled()) {
                cancelled = true;
                break;
            }
            if Instant::now() >= deadline {
                break;
            }
            wait_poll_interval(cancel).await;
        }

        if let Some(exit_code) = exit_code {
            drain_grace_reader(stdout_reader).await;
            drain_grace_reader(stderr_reader).await;
            let (stdout, stderr) = take_grace_buffers(&buffers);
            let _remove_result = std::fs::remove_file(&output_path);
            return Ok(GraceOutcome::Exited {
                exit_code,
                stdout,
                stderr,
            });
        }

        if cancelled {
            let _terminate_result = child.terminate();
            drain_grace_reader(stdout_reader).await;
            drain_grace_reader(stderr_reader).await;
            let (stdout, stderr) = take_grace_buffers(&buffers);
            let _remove_result = std::fs::remove_file(&output_path);
            return Ok(GraceOutcome::Cancelled { stdout, stderr });
        }

        if self.tasks().len() >= MAX_BACKGROUND_TASKS {
            let _terminate_result = child.terminate();
            drain_grace_reader(stdout_reader).await;
            drain_grace_reader(stderr_reader).await;
            let _remove_result = std::fs::remove_file(&output_path);
            return Err(GraceError::Execution(format!(
                "Too many background tasks (maximum {MAX_BACKGROUND_TASKS}); the command was stopped after exceeding \
                 the foreground grace period"
            )));
        }

        // Promotion: stop buffering in memory (the log file is the source of
        // truth from now on) and hand the child to a regular task entry.
        buffering.store(false, Ordering::Release);
        let state = TaskState {
            command: command.to_owned(),
            output_path: output_path.clone(),
            status: BackgroundTaskStatus::Running,
            exit_code: None,
            killed: false,
            read_offset: 0,
            started_at,
            child: Some(child),
        };
        let snapshot = state.snapshot(&id);
        let entry = Arc::new(TaskEntry {
            id: id.clone(),
            state: Mutex::new(state),
        });
        self.tasks().insert(id, Arc::clone(&entry));
        self.spawn_watcher(Arc::downgrade(&entry));
        tracing::info!(
            target: "aion_tools",
            task_id = %snapshot.id,
            shell_kind = shell.kind.name(),
            cwd = %cwd.display(),
            "background command started after foreground grace period"
        );
        Ok(GraceOutcome::Promoted(snapshot))
    }

    /// Wait for incremental output of background command `id` until `until`
    /// matches a complete line, `lines` new complete lines arrive, the task
    /// finishes, the timeout elapses, or the turn is cancelled.
    ///
    /// Shares the task's single read cursor with `BashOutput` / `TaskOutput`.
    /// When `until` matches (or the line batch fills), bytes after the stop
    /// point stay unread for the next reader. A trailing partial line is not
    /// consumed while waiting so the next call sees the complete line.
    pub async fn monitor_with_cancel(&self, id: &str, options: MonitorOptions<'_>) -> Result<MonitorOutput, String> {
        let entry = self.lookup(id)?;
        let timeout_ms = options.timeout_ms.min(MAX_WAIT_MS);
        let started = Instant::now();
        let deadline = started + Duration::from_millis(timeout_ms);
        let mut pending_update: Option<BackgroundTaskUpdate> = None;

        let (snapshot, output, has_more, stop) = loop {
            let (status, offset, output_path, update) = {
                let mut state = entry.lock();
                let update = state.refresh(&entry.id);
                (state.status, state.read_offset, state.output_path.clone(), update)
            };
            if pending_update.is_none() {
                pending_update = update;
            }
            let (text, consumed, chunk_more) = read_log_chunk(&output_path, offset, MAX_READ_BYTES)?;
            let text_len = text.len();

            if status != BackgroundTaskStatus::Running {
                let (snapshot, late) = advance_monitor_offset(&entry, offset, consumed);
                pending_update = pending_update.or(late);
                break (snapshot, text, chunk_more, MonitorStop::TaskFinished);
            }
            if options.cancel.is_some_and(|cancel| cancel.is_cancelled()) {
                let (snapshot, late) = advance_monitor_offset(&entry, offset, consumed);
                pending_update = pending_update.or(late);
                break (snapshot, text, chunk_more, MonitorStop::Cancelled);
            }
            if let Some(decision) = earliest_monitor_stop(&text, options.until, options.lines) {
                match decision {
                    MonitorStopDecision::Until { end, needle } => {
                        let (snapshot, late) = advance_monitor_offset(&entry, offset, end);
                        pending_update = pending_update.or(late);
                        let has_more = end < text_len || chunk_more;
                        break (
                            snapshot,
                            text[..end].to_string(),
                            has_more,
                            MonitorStop::UntilMatched { needle },
                        );
                    }
                    MonitorStopDecision::Lines { end, lines } => {
                        let (snapshot, late) = advance_monitor_offset(&entry, offset, end);
                        pending_update = pending_update.or(late);
                        let has_more = end < text_len || chunk_more;
                        break (
                            snapshot,
                            text[..end].to_string(),
                            has_more,
                            MonitorStop::LinesReached { lines },
                        );
                    }
                }
            }
            if consumed >= MAX_READ_BYTES {
                let (snapshot, late) = advance_monitor_offset(&entry, offset, consumed);
                pending_update = pending_update.or(late);
                break (snapshot, text, true, MonitorStop::OutputLimit);
            }
            if timeout_ms == 0 || Instant::now() >= deadline {
                let (snapshot, late) = advance_monitor_offset(&entry, offset, consumed);
                pending_update = pending_update.or(late);
                break (snapshot, text, chunk_more, MonitorStop::TimedOut { timeout_ms });
            }
            wait_poll_interval(options.cancel).await;
        };

        self.notify(pending_update);
        self.observe_terminal(&snapshot);
        Ok(MonitorOutput {
            snapshot,
            output,
            has_more,
            stop,
            elapsed_ms: started.elapsed().as_millis() as u64,
        })
    }

    /// Start a lightweight watcher that emits the terminal update when the
    /// task exits naturally, without waiting for a tool call to refresh it.
    ///
    /// Holds only a `Weak<TaskEntry>` and releases it while sleeping, so the
    /// watcher exits as soon as the manager (and its task table) is dropped.
    /// The entry lock is never held across `.await` or the observer call.
    fn spawn_watcher(&self, weak_entry: std::sync::Weak<TaskEntry>) {
        let Ok(handle) = tokio::runtime::Handle::try_current() else {
            // No async runtime (e.g. synchronous test/CLI context): status is
            // still refreshed lazily by read/list/kill.
            return;
        };
        let observer = self.observer.clone();
        handle.spawn(async move {
            loop {
                let Some(entry) = weak_entry.upgrade() else {
                    return;
                };
                let (update, running) = {
                    let mut state = entry.lock();
                    let update = state.refresh(&entry.id);
                    (update, state.status == BackgroundTaskStatus::Running)
                };
                if let (Some(observer), Some(update)) = (&observer, update) {
                    observer.on_background_task_update(&update);
                }
                if !running {
                    return;
                }
                drop(entry);
                tokio::time::sleep(WATCH_INTERVAL).await;
            }
        });
    }

    /// Read new output for `id`, optionally waiting for new output or exit.
    pub async fn read(&self, id: &str, filter: Option<&str>, wait_ms: u64) -> Result<ReadOutput, String> {
        self.read_with_cancel(id, filter, wait_ms, None).await
    }

    /// Like [`Self::read`], but also stops waiting as soon as `cancel` reports
    /// cancellation and returns the current snapshot/output. The wait never
    /// runs past the requested timeout, and returns earlier when output
    /// arrives, the task reaches a terminal state, or cancellation fires.
    pub async fn read_with_cancel(
        &self,
        id: &str,
        filter: Option<&str>,
        wait_ms: u64,
        cancel: Option<&dyn crate::tool::CancelWait>,
    ) -> Result<ReadOutput, String> {
        let entry = self.lookup(id)?;
        let wait = Duration::from_millis(wait_ms.min(MAX_WAIT_MS));
        let deadline = Instant::now() + wait;
        let mut pending_update: Option<BackgroundTaskUpdate> = None;
        loop {
            let (status, offset, update) = {
                let mut state = entry.lock();
                let update = state.refresh(&entry.id);
                (state.status, state.read_offset, update)
            };
            if pending_update.is_none() {
                pending_update = update;
            }
            if cancel.is_some_and(|cancel| cancel.is_cancelled()) {
                break;
            }
            let log_len = std::fs::metadata(self.log_path(&entry)?)
                .map(|metadata| metadata.len())
                .unwrap_or(0);
            let has_new = log_len > offset;
            if has_new || status != BackgroundTaskStatus::Running || wait.is_zero() || Instant::now() >= deadline {
                break;
            }
            wait_poll_interval(cancel).await;
        }

        let mut state = entry.lock();
        let late_update = state.refresh(&entry.id);
        let snapshot = state.snapshot(&entry.id);
        let start = state.read_offset;
        let (text, consumed, has_more) = read_log_chunk(&state.output_path, start, MAX_READ_BYTES)?;
        state.read_offset = start + consumed as u64;
        drop(state);
        self.notify(pending_update.or(late_update));
        self.observe_terminal(&snapshot);

        let output = match filter {
            Some(filter) if !filter.is_empty() => text
                .lines()
                .filter(|line| line.contains(filter))
                .collect::<Vec<_>>()
                .join("\n"),
            _ => text,
        };
        Ok(ReadOutput {
            snapshot,
            output,
            has_more,
        })
    }

    fn log_path(&self, entry: &TaskEntry) -> Result<PathBuf, String> {
        Ok(entry.lock().output_path.clone())
    }

    /// Terminate the task's process tree and wait briefly for it to exit.
    pub async fn kill(&self, id: &str) -> Result<BackgroundTaskSnapshot, String> {
        let entry = self.lookup(id)?;
        let mut already_done: Option<(BackgroundTaskSnapshot, Option<BackgroundTaskUpdate>)> = None;
        {
            let mut state = entry.lock();
            let update = state.refresh(&entry.id);
            if state.status != BackgroundTaskStatus::Running {
                already_done = Some((state.snapshot(&entry.id), update));
            } else {
                state.killed = true;
                if let Some(child) = state.child.as_mut() {
                    child
                        .terminate()
                        .map_err(|error| format!("Failed to terminate background task {id}: {error}"))?;
                }
            }
        }
        if let Some((snapshot, update)) = already_done {
            self.notify(update);
            self.observe_terminal(&snapshot);
            return Ok(snapshot);
        }
        let deadline = Instant::now() + KILL_WAIT;
        loop {
            let (snapshot, update) = {
                let mut state = entry.lock();
                let update = state.refresh(&entry.id);
                (state.snapshot(&entry.id), update)
            };
            self.notify(update);
            if snapshot.status != BackgroundTaskStatus::Running {
                self.observe_terminal(&snapshot);
                tracing::info!(
                    target: "aion_tools",
                    task_id = %snapshot.id,
                    status = snapshot.status.as_str(),
                    "background command terminated"
                );
                return Ok(snapshot);
            }
            if Instant::now() >= deadline {
                return Err(format!(
                    "Background task {id} is still running after termination request"
                ));
            }
            tokio::time::sleep(POLL_INTERVAL).await;
        }
    }

    /// Snapshot every tracked task (statuses refreshed).
    pub fn list(&self) -> Vec<BackgroundTaskSnapshot> {
        let entries: Vec<Arc<TaskEntry>> = self.tasks().values().cloned().collect();
        let mut snapshots: Vec<BackgroundTaskSnapshot> = Vec::with_capacity(entries.len());
        let mut updates: Vec<BackgroundTaskUpdate> = Vec::new();
        for entry in &entries {
            let mut state = entry.lock();
            if let Some(update) = state.refresh(&entry.id) {
                updates.push(update);
            }
            snapshots.push(state.snapshot(&entry.id));
        }
        for update in updates {
            self.notify(Some(update));
        }
        for snapshot in &snapshots {
            self.observe_terminal(snapshot);
        }
        snapshots.sort_by(|left, right| left.id.cmp(&right.id));
        snapshots
    }
}

impl Drop for BackgroundTaskManager {
    fn drop(&mut self) {
        let entries: Vec<Arc<TaskEntry>> = self
            .tasks
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .values()
            .cloned()
            .collect();
        for entry in entries {
            let mut state = entry.lock();
            if state.status == BackgroundTaskStatus::Running {
                state.killed = true;
                if let Some(child) = state.child.as_mut() {
                    let _terminate_result = child.terminate();
                }
                // Manager is being dropped: refresh for bookkeeping only,
                // no observer notification.
                let _ = state.refresh(&entry.id);
            }
            // Persist the "killed" classification for snapshots taken between
            // terminate() and the OS reaping the exit status.
            if state.killed && state.status == BackgroundTaskStatus::Running {
                state.status = BackgroundTaskStatus::Killed;
            }
            state.child = None;
        }
        self.tasks
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clear();
        if let Some(dir) = &self.owned_dir {
            let _remove_result = std::fs::remove_dir_all(dir);
        }
    }
}

/// Sleep one poll interval, waking early when the optional cancellation view
/// fires so a wait loop never runs past its cancellation.
async fn wait_poll_interval(cancel: Option<&dyn crate::tool::CancelWait>) {
    let sleep = tokio::time::sleep(POLL_INTERVAL);
    match cancel {
        Some(cancel) if !cancel.is_cancelled() => {
            tokio::select! {
                _ = sleep => {}
                _ = cancel.cancelled() => {}
            }
        }
        _ => sleep.await,
    }
}

fn spawn_grace_reader<R>(
    mut reader: R,
    stream: GraceStream,
    log: Arc<Mutex<File>>,
    buffers: Arc<Mutex<GraceBuffers>>,
    buffering: Arc<AtomicBool>,
) -> JoinHandle<()>
where
    R: tokio::io::AsyncRead + Unpin + Send + 'static,
{
    tokio::spawn(async move {
        let mut chunk = [0_u8; 8192];
        loop {
            let read = match reader.read(&mut chunk).await {
                Ok(0) | Err(_) => break,
                Ok(read) => read,
            };
            {
                let mut file = log.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
                let _ = file.write_all(&chunk[..read]);
                let _ = file.flush();
            }
            if buffering.load(Ordering::Acquire) {
                let mut buffers = buffers.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
                buffers.append(stream, &chunk[..read]);
            }
        }
    })
}

async fn drain_grace_reader(handle: Option<JoinHandle<()>>) {
    let Some(mut handle) = handle else {
        return;
    };
    if tokio::time::timeout(DEFAULT_POST_PROCESS_DRAIN, &mut handle)
        .await
        .is_err()
    {
        handle.abort();
    }
}

fn take_grace_buffers(buffers: &Arc<Mutex<GraceBuffers>>) -> (Vec<u8>, Vec<u8>) {
    let buffers = buffers.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    (buffers.stdout.clone(), buffers.stderr.clone())
}

fn advance_monitor_offset(
    entry: &TaskEntry,
    offset: u64,
    consumed: usize,
) -> (BackgroundTaskSnapshot, Option<BackgroundTaskUpdate>) {
    let mut state = entry.lock();
    let late = state.refresh(&entry.id);
    let target = offset + consumed as u64;
    if target > state.read_offset {
        state.read_offset = target;
    }
    (state.snapshot(&entry.id), late)
}

enum MonitorStopDecision {
    Until { end: usize, needle: String },
    Lines { end: usize, lines: usize },
}

/// Complete lines with the byte offset right after each line's newline and the
/// line content without the trailing `\r\n` / `\n`.
fn complete_line_spans(text: &str) -> Vec<(usize, &str)> {
    let mut spans = Vec::new();
    let mut start = 0;
    for (index, byte) in text.bytes().enumerate() {
        if byte == b'\n' {
            let mut line = &text[start..index];
            if line.ends_with('\r') {
                line = &line[..line.len() - 1];
            }
            spans.push((index + 1, line));
            start = index + 1;
        }
    }
    spans
}

fn earliest_monitor_stop(text: &str, until: Option<&str>, lines: Option<usize>) -> Option<MonitorStopDecision> {
    let spans = complete_line_spans(text);
    let until_candidate = until.filter(|needle| !needle.is_empty()).and_then(|needle| {
        spans
            .iter()
            .find(|(_, line)| line.contains(needle))
            .map(|(end, _)| (*end, needle.to_string()))
    });
    let lines_candidate = lines.and_then(|count| {
        if count == 0 || spans.len() < count {
            None
        } else {
            Some((spans[count - 1].0, count))
        }
    });
    match (until_candidate, lines_candidate) {
        (Some((until_end, needle)), Some((lines_end, count))) => {
            if lines_end < until_end {
                Some(MonitorStopDecision::Lines {
                    end: lines_end,
                    lines: count,
                })
            } else {
                Some(MonitorStopDecision::Until { end: until_end, needle })
            }
        }
        (Some((end, needle)), None) => Some(MonitorStopDecision::Until { end, needle }),
        (None, Some((end, count))) => Some(MonitorStopDecision::Lines { end, lines: count }),
        (None, None) => None,
    }
}

/// Read up to `max_bytes` from `path` starting at `offset`, stopping on a UTF-8
/// char boundary. Returns `(text, bytes_consumed, has_more)`.
fn read_log_chunk(path: &Path, offset: u64, max_bytes: usize) -> Result<(String, usize, bool), String> {
    let mut file = File::open(path)
        .map_err(|error| format!("Failed to open background task output {}: {error}", path.display()))?;
    let len = file
        .metadata()
        .map_err(|error| format!("Failed to stat background task output {}: {error}", path.display()))?
        .len();
    if len <= offset {
        return Ok((String::new(), 0, false));
    }
    file.seek(SeekFrom::Start(offset))
        .map_err(|error| format!("Failed to seek background task output: {error}"))?;
    let remaining = (len - offset) as usize;
    let to_read = remaining.min(max_bytes);
    let mut buffer = vec![0_u8; to_read];
    let read = file
        .read(&mut buffer)
        .map_err(|error| format!("Failed to read background task output: {error}"))?;
    buffer.truncate(read);
    let has_more = read < remaining;
    let consumed = match std::str::from_utf8(&buffer) {
        Ok(_) => read,
        Err(error) => {
            if error.valid_up_to() > 0 {
                error.valid_up_to()
            } else if read < remaining {
                // The first byte starts a multi-byte sequence split by the read
                // cap; shrink the cap by one byte and retry is overkill for
                // log chunks. Read the rest of the single character instead.
                let mut extra = [0_u8; 3];
                let more = file.read(&mut extra).unwrap_or(0);
                let mut combined = buffer;
                combined.extend_from_slice(&extra[..more]);
                return match std::str::from_utf8(&combined) {
                    Ok(_) => Ok((
                        String::from_utf8_lossy(&combined).into_owned(),
                        combined.len(),
                        read + more < remaining,
                    )),
                    Err(error) => {
                        let valid = error.valid_up_to();
                        Ok((String::from_utf8_lossy(&combined[..valid]).into_owned(), valid, true))
                    }
                };
            } else {
                read
            }
        }
    };
    let text = String::from_utf8_lossy(&buffer[..consumed]).into_owned();
    Ok((text, consumed, has_more))
}

#[cfg(test)]
#[path = "background_test.rs"]
mod background_test;
