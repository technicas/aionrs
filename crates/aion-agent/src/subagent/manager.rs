use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use aion_config::subagent::{SubagentConfig as SubagentSettings, SubagentLimits};
use aion_protocol::events::SubagentStatus;
use aion_tools::CancelWait;
use tokio::sync::{mpsc, watch};

use crate::cancel::CancelFlag;
use crate::output::OutputSink;
use crate::spawner::{AgentSpawner, ChildSpec, SubAgentConfig};

use super::agents::AGENT_TYPE_FORK;
use super::fork::ForkSnapshot;
use super::notifier::SubagentNotifier;
use super::runtime::{next_run_msg_id, run_driver, run_step_flusher};
use super::state::{SendDecision, SubagentCommand, SubagentEntry, SubagentSnapshot, text_blocks};
use super::steps::{STEP_BATCH_INTERVAL_MS, SubagentStepSink, SubagentStepTracker};

/// Maximum accepted `SendMessage`/`ResumeAgent` message length in bytes.
pub const MAX_MESSAGE_BYTES: usize = 32 * 1024;

/// Default prompt used by `ResumeAgent` when no message is supplied.
pub const DEFAULT_RESUME_PROMPT: &str = "Continue from where you stopped and complete the original task.";

/// How long `InterruptAgent` waits for a cooperative stop before returning
/// "interrupt requested". The cancel flag is set immediately either way.
const INTERRUPT_SETTLE_MS: u64 = 5_000;

/// Resolved launch path for one background sub-agent in a batch.
enum BackgroundLaunch {
    /// Standard six-tool child engine.
    Child(Box<ChildSpec>),
    /// Context-fork engine that inherits the parent snapshot.
    Fork,
}

/// Outcome of `SendMessage`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SendOutcome {
    /// Entry was running; message queued as the next turn.
    Queued,
    /// Entry was terminal; message started a new turn.
    Resumed,
}

/// Outcome of `ResumeAgent`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResumeOutcome {
    Resumed,
}

/// Outcome of `InterruptAgent`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InterruptOutcome {
    /// The entry stopped with status `interrupted`.
    Interrupted,
    /// The entry was not running (or finished before cancellation landed).
    Was(SubagentStatus),
    /// Cancellation was requested while the entry is still finishing its
    /// current step (for example a long-running tool).
    Requested,
}

/// Outcome of `CloseAgent`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CloseOutcome {
    Closed { prior: SubagentStatus },
    AlreadyClosed,
}

/// Session-scoped registry of background sub-agents.
///
/// Each background sub-agent owns a driver task that holds one long-lived
/// `AgentEngine`. The manager enforces `[subagent]` limits, routes lifecycle
/// operations, and emits status updates through the parent output sink.
pub struct SubagentManager {
    spawner: Arc<AgentSpawner>,
    output: Arc<dyn OutputSink>,
    entries: Mutex<HashMap<String, Arc<SubagentEntry>>>,
    updates: Arc<watch::Sender<u64>>,
    notifier: Arc<SubagentNotifier>,
    next_order: AtomicU64,
}

impl SubagentManager {
    pub fn new(spawner: Arc<AgentSpawner>, output: Arc<dyn OutputSink>) -> Self {
        let notifier = Arc::new(SubagentNotifier::from_settings(&SubagentSettings::default()));
        Self::new_with_notifier(spawner, output, notifier)
    }

    /// Create a manager sharing `notifier` with the parent agent engine.
    pub(crate) fn new_with_notifier(
        spawner: Arc<AgentSpawner>,
        output: Arc<dyn OutputSink>,
        notifier: Arc<SubagentNotifier>,
    ) -> Self {
        let (updates, _rx) = watch::channel(0u64);
        Self {
            spawner,
            output,
            entries: Mutex::new(HashMap::new()),
            updates: Arc::new(updates),
            notifier,
            next_order: AtomicU64::new(0),
        }
    }

    pub fn limits(&self) -> SubagentLimits {
        self.spawner.subagent_limits()
    }

    pub fn running_count(&self) -> usize {
        let entries = self.lock_entries();
        entries
            .values()
            .filter(|entry| entry.status() == SubagentStatus::Running)
            .count()
    }

    pub fn retained_count(&self) -> usize {
        let entries = self.lock_entries();
        entries
            .values()
            .filter(|entry| entry.status() != SubagentStatus::Closed)
            .count()
    }

    /// Start one background sub-agent.
    pub fn start_background(
        &self,
        config: SubAgentConfig,
        parent_call_id: Option<String>,
    ) -> Result<SubagentSnapshot, String> {
        let mut snapshots = self.start_background_batch(vec![config], parent_call_id, None)?;
        snapshots.pop().ok_or_else(|| "Failed to start sub-agent".to_string())
    }

    /// Start a batch of background sub-agents, validating all limits before
    /// creating any entry (all-or-nothing).
    ///
    /// `fork_context` carries the parent snapshot for `subagent_type: "fork"`
    /// tasks; it is required when any task is a fork and ignored otherwise.
    pub fn start_background_batch(
        &self,
        configs: Vec<SubAgentConfig>,
        parent_call_id: Option<String>,
        fork_context: Option<Arc<ForkSnapshot>>,
    ) -> Result<Vec<SubagentSnapshot>, String> {
        if configs.is_empty() {
            return Err("No tasks provided".to_string());
        }
        let limits = self.limits();
        // Resolve every type/ChildSpec before creating any entry so an unknown
        // type, invalid profile or missing fork context rejects the whole
        // batch.
        let mut launches = Vec::with_capacity(configs.len());
        for config in &configs {
            validate_task_config(config, &limits)?;
            let profile = self
                .spawner
                .agent_registry()
                .resolve_selection(config.agent_type.as_deref())?;
            if profile.is_some_and(|profile| profile.is_fork) {
                if fork_context.is_none() {
                    return Err("Fork sub-agents require a parent context snapshot".to_string());
                }
                launches.push(BackgroundLaunch::Fork);
            } else {
                launches.push(BackgroundLaunch::Child(Box::new(
                    self.spawner.resolve_child_spec(config)?,
                )));
            }
        }

        let mut entries = self.lock_entries();
        let running = entries
            .values()
            .filter(|entry| entry.status() == SubagentStatus::Running)
            .count();
        let parallel_total = running + configs.len();
        if parallel_total > limits.max_parallel {
            return Err(format!(
                "Too many sub-agents: {} (max {})",
                parallel_total, limits.max_parallel
            ));
        }
        let retained = entries
            .values()
            .filter(|entry| entry.status() != SubagentStatus::Closed)
            .count();
        let retained_total = retained + configs.len();
        if retained_total > limits.max_total {
            return Err(format!(
                "Too many retained sub-agents: {} (max_total {}); close unused sub-agents with CloseAgent",
                retained_total, limits.max_total
            ));
        }

        let mut snapshots = Vec::with_capacity(configs.len());
        for (config, launch) in configs.into_iter().zip(launches) {
            let agent_type = match &launch {
                BackgroundLaunch::Fork => Some(AGENT_TYPE_FORK.to_string()),
                BackgroundLaunch::Child(spec) => spec.agent_type.clone(),
            };
            // Forks prepend the fork preamble to their first user message;
            // the entry prompt preview still reflects the task prompt.
            let initial_prompt = match &launch {
                BackgroundLaunch::Fork => fork_context
                    .as_deref()
                    .expect("fork context is checked before creating entries")
                    .first_user_message(&config.prompt),
                BackgroundLaunch::Child(_) => config.prompt.clone(),
            };
            let id = generate_id(&entries);
            let order = self.next_order.fetch_add(1, Ordering::Relaxed);
            let cancel = Arc::new(CancelFlag::new());
            let (cmd_tx, cmd_rx) = mpsc::unbounded_channel();
            let run_seq = Arc::new(AtomicU64::new(1));
            let step_tracker = Arc::new(SubagentStepTracker::new(
                id.clone(),
                Arc::clone(&self.output),
                Arc::clone(&run_seq),
                Duration::from_millis(STEP_BATCH_INTERVAL_MS),
            ));
            let entry = Arc::new(SubagentEntry::new(
                id.clone(),
                order,
                &config,
                agent_type,
                parent_call_id.clone(),
                Arc::clone(&cancel),
                cmd_tx.clone(),
                Arc::clone(&self.updates),
                Arc::clone(&self.notifier),
                Arc::clone(&run_seq),
                Arc::clone(&step_tracker),
            ));
            let step_sink: Arc<dyn OutputSink> = Arc::new(SubagentStepSink::new(Arc::clone(&step_tracker)));
            let engine = match launch {
                BackgroundLaunch::Child(spec) => {
                    self.spawner
                        .build_background_engine(&config, spec.as_ref(), Arc::clone(&cancel), step_sink)
                }
                BackgroundLaunch::Fork => {
                    let snapshot = fork_context
                        .as_deref()
                        .expect("fork context is checked before creating entries");
                    self.spawner
                        .build_fork_engine(&config, snapshot, Arc::clone(&cancel), step_sink)
                }
            };
            let driver_entry = Arc::clone(&entry);
            let output = Arc::clone(&self.output);
            let handle = tokio::spawn(run_driver(
                driver_entry,
                engine,
                cmd_rx,
                output,
                Arc::clone(&step_tracker),
            ));
            entry.set_handle(handle);
            tokio::spawn(run_step_flusher(
                Arc::clone(&step_tracker),
                Arc::clone(&entry),
                step_tracker.flush_interval(),
            ));

            tracing::info!(
                target: "aion_agent",
                subagent_id = %id,
                name = %config.name,
                background = true,
                "subagent started"
            );

            let initial = SubagentCommand::Run {
                blocks: text_blocks(initial_prompt),
                msg_id: next_run_msg_id(&id),
            };
            if cmd_tx.send(initial).is_err() {
                entry.finish_failed("failed to start subagent driver".to_string());
                self.notifier.ack(&id, entry.run_seq());
                tracing::error!(target: "aion_agent", subagent_id = %id, "failed to start subagent driver");
            }
            snapshots.push(entry.snapshot());
            entries.insert(id, entry);
        }

        Ok(snapshots)
    }

    /// List sub-agents in creation order.
    pub fn list(&self, include_closed: bool) -> Vec<SubagentSnapshot> {
        let entries = self.lock_entries();
        let mut list: Vec<Arc<SubagentEntry>> = entries
            .values()
            .filter(|entry| include_closed || entry.status() != SubagentStatus::Closed)
            .cloned()
            .collect();
        list.sort_by_key(|entry| entry.order);
        let mut snapshots = Vec::with_capacity(list.len());
        for entry in &list {
            let (snapshot, run_seq) = entry.snapshot_with_seq();
            if snapshot.status.is_terminal() {
                self.notifier.ack(&entry.id, run_seq);
            }
            snapshots.push(snapshot);
        }
        snapshots
    }

    /// Deliver a message to a sub-agent.
    ///
    /// Running entries queue the message as their next turn; completed,
    /// failed, or interrupted entries start a new turn reusing history.
    pub fn send_message(&self, id: &str, message: &str) -> Result<SendOutcome, String> {
        validate_message(message)?;
        let entry = self.get_entry(id)?;
        match entry.decide_send(message.to_string()) {
            SendDecision::Closed => Err(format!("Subagent {id} is closed and cannot accept messages")),
            SendDecision::Queued => Ok(SendOutcome::Queued),
            SendDecision::Start(message) => {
                let new_seq = entry.run_seq();
                self.notifier.ack(&entry.id, new_seq.saturating_sub(1));
                self.send_run(&entry, message)?;
                Ok(SendOutcome::Resumed)
            }
        }
    }

    /// Resume a stopped sub-agent with an optional new message.
    pub fn resume(&self, id: &str, message: Option<&str>) -> Result<ResumeOutcome, String> {
        let entry = self.get_entry(id)?;
        let message = match message {
            Some(message) => {
                validate_message(message)?;
                message.to_string()
            }
            None => DEFAULT_RESUME_PROMPT.to_string(),
        };
        entry.prepare_resume()?;
        let new_seq = entry.run_seq();
        self.notifier.ack(&entry.id, new_seq.saturating_sub(1));
        self.send_run(&entry, message)?;
        Ok(ResumeOutcome::Resumed)
    }

    /// Wait until every target reaches a terminal state or the timeout
    /// elapses. Targets default to all running entries.
    pub async fn wait(
        &self,
        ids: Option<Vec<String>>,
        all: bool,
        timeout: Duration,
    ) -> Result<Vec<SubagentSnapshot>, String> {
        self.wait_with_cancel(ids, all, timeout, None).await
    }

    /// Wait like [`SubagentManager::wait`] while racing an optional cooperative
    /// cancel view. Cancellation returns the current snapshots (not an error).
    pub async fn wait_with_cancel(
        &self,
        ids: Option<Vec<String>>,
        all: bool,
        timeout: Duration,
        cancel: Option<&dyn CancelWait>,
    ) -> Result<Vec<SubagentSnapshot>, String> {
        if ids.is_some() && all {
            return Err("Provide either 'ids' or 'all', not both".to_string());
        }
        let targets: Vec<Arc<SubagentEntry>> = match ids {
            Some(ids) => {
                if ids.is_empty() {
                    return Err("'ids' must not be empty".to_string());
                }
                let mut targets = Vec::with_capacity(ids.len());
                for id in ids {
                    targets.push(self.get_entry(&id)?);
                }
                targets
            }
            None => {
                let entries = self.lock_entries();
                let mut targets: Vec<Arc<SubagentEntry>> = entries
                    .values()
                    .filter(|entry| entry.status() == SubagentStatus::Running)
                    .cloned()
                    .collect();
                targets.sort_by_key(|entry| entry.order);
                targets
            }
        };

        if targets.is_empty() {
            return Ok(Vec::new());
        }

        let mut rx = self.updates.subscribe();
        let deadline = tokio::time::Instant::now() + timeout;
        loop {
            let snapshots: Vec<SubagentSnapshot> = targets.iter().map(|entry| entry.snapshot()).collect();
            if snapshots.iter().all(|snapshot| snapshot.status.is_terminal()) {
                self.ack_terminal(&targets);
                return Ok(snapshots);
            }
            if tokio::time::Instant::now() >= deadline || cancel.is_some_and(|cancel| cancel.is_cancelled()) {
                self.ack_terminal(&targets);
                return Ok(snapshots);
            }
            let cancelled = async {
                match cancel {
                    Some(cancel) => cancel.cancelled().await,
                    None => std::future::pending::<()>().await,
                }
            };
            tokio::select! {
                _ = tokio::time::sleep_until(deadline) => {}
                _ = cancelled => {}
                changed = rx.changed() => {
                    if changed.is_err() {
                        let snapshots: Vec<SubagentSnapshot> = targets.iter().map(|entry| entry.snapshot()).collect();
                        self.ack_terminal(&targets);
                        return Ok(snapshots);
                    }
                }
            }
        }
    }

    /// Request cooperative interruption of a running sub-agent.
    pub async fn interrupt(&self, id: &str) -> Result<InterruptOutcome, String> {
        let entry = self.get_entry(id)?;
        let (snapshot, run_seq) = entry.snapshot_with_seq();
        let status = snapshot.status;
        self.notifier.ack(id, run_seq);
        if status != SubagentStatus::Running {
            return Ok(InterruptOutcome::Was(status));
        }
        entry.cancel.cancel();
        let settled = self
            .wait_until_status(&entry, Duration::from_millis(INTERRUPT_SETTLE_MS), |status| {
                status != SubagentStatus::Running
            })
            .await;
        if !settled {
            return Ok(InterruptOutcome::Requested);
        }
        let after = entry.status();
        if after == SubagentStatus::Interrupted {
            Ok(InterruptOutcome::Interrupted)
        } else {
            Ok(InterruptOutcome::Was(after))
        }
    }

    /// Close a sub-agent: interrupt if running, await its driver task, and
    /// release its concurrency/retention slot. Closing a closed entry is a
    /// non-error no-op.
    pub async fn close(&self, id: &str) -> Result<CloseOutcome, String> {
        let entry = self.get_entry(id)?;
        let (snapshot, run_seq) = entry.snapshot_with_seq();
        self.notifier.ack(&entry.id, run_seq);
        let prior = snapshot.status;
        if prior == SubagentStatus::Closed {
            return Ok(CloseOutcome::AlreadyClosed);
        }
        self.signal_close(&entry);
        self.join_driver(&entry).await;
        if entry.ensure_closed() {
            self.output.emit_subagent_update(&entry.update_event());
        }
        Ok(CloseOutcome::Closed { prior })
    }

    /// Signal every non-closed sub-agent to stop without waiting.
    pub fn close_all(&self) {
        for entry in self.entries_snapshot() {
            if entry.status() == SubagentStatus::Closed {
                continue;
            }
            self.notifier.ack(&entry.id, entry.run_seq());
            self.signal_close(&entry);
        }
    }

    /// Signal every non-closed sub-agent to stop and wait for driver tasks.
    pub async fn close_all_and_wait(&self) {
        let entries = self.entries_snapshot();
        for entry in &entries {
            if entry.status() == SubagentStatus::Closed {
                continue;
            }
            self.notifier.ack(&entry.id, entry.run_seq());
            self.signal_close(entry);
        }
        for entry in &entries {
            self.join_driver(entry).await;
            if entry.ensure_closed() {
                self.output.emit_subagent_update(&entry.update_event());
            }
        }
    }

    /// Acknowledge every target whose current run is already terminal, using
    /// the run version captured together with the observed snapshot.
    fn ack_terminal(&self, targets: &[Arc<SubagentEntry>]) {
        for entry in targets {
            let (snapshot, run_seq) = entry.snapshot_with_seq();
            if snapshot.status.is_terminal() {
                self.notifier.ack(&entry.id, run_seq);
            }
        }
    }

    fn entries_snapshot(&self) -> Vec<Arc<SubagentEntry>> {
        let entries = self.lock_entries();
        let mut list: Vec<Arc<SubagentEntry>> = entries.values().cloned().collect();
        list.sort_by_key(|entry| entry.order);
        list
    }

    fn get_entry(&self, id: &str) -> Result<Arc<SubagentEntry>, String> {
        self.lock_entries()
            .get(id)
            .cloned()
            .ok_or_else(|| format!("Unknown subagent: {id}"))
    }

    fn lock_entries(&self) -> MutexGuard<'_, HashMap<String, Arc<SubagentEntry>>> {
        self.entries.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn send_run(&self, entry: &Arc<SubagentEntry>, message: String) -> Result<(), String> {
        let command = SubagentCommand::Run {
            blocks: text_blocks(message),
            msg_id: next_run_msg_id(&entry.id),
        };
        if entry.cmd_tx.send(command).is_err() {
            entry.finish_failed("subagent driver is not running".to_string());
            self.notifier.ack(&entry.id, entry.run_seq());
            self.output.emit_subagent_update(&entry.update_event());
            return Err(format!("Subagent {} driver is not running", entry.id));
        }
        Ok(())
    }

    fn signal_close(&self, entry: &Arc<SubagentEntry>) {
        entry.close_requested.store(true, Ordering::Release);
        entry.cancel.cancel();
        if entry.cmd_tx.send(SubagentCommand::Close).is_err() {
            tracing::debug!(
                target: "aion_agent",
                subagent_id = %entry.id,
                "subagent driver already exited before Close"
            );
        }
    }

    async fn join_driver(&self, entry: &Arc<SubagentEntry>) {
        if let Some(handle) = entry.take_handle()
            && let Err(err) = handle.await
        {
            tracing::warn!(
                target: "aion_agent",
                subagent_id = %entry.id,
                error = %err,
                "subagent driver task join failed"
            );
        }
    }

    async fn wait_until_status<F>(&self, entry: &Arc<SubagentEntry>, timeout: Duration, predicate: F) -> bool
    where
        F: Fn(SubagentStatus) -> bool,
    {
        let mut rx = self.updates.subscribe();
        let deadline = tokio::time::Instant::now() + timeout;
        loop {
            if predicate(entry.status()) {
                return true;
            }
            if tokio::time::Instant::now() >= deadline {
                return predicate(entry.status());
            }
            tokio::select! {
                _ = tokio::time::sleep_until(deadline) => return predicate(entry.status()),
                changed = rx.changed() => {
                    if changed.is_err() {
                        return predicate(entry.status());
                    }
                }
            }
        }
    }
}

impl Drop for SubagentManager {
    fn drop(&mut self) {
        self.close_all();
    }
}

pub(crate) fn validate_message(message: &str) -> Result<(), String> {
    if message.trim().is_empty() {
        return Err("message must not be empty".to_string());
    }
    if message.len() > MAX_MESSAGE_BYTES {
        return Err(format!("message exceeds {MAX_MESSAGE_BYTES} bytes"));
    }
    Ok(())
}

fn validate_task_config(config: &SubAgentConfig, limits: &SubagentLimits) -> Result<(), String> {
    if config.max_turns == 0 || config.max_turns > limits.max_turns {
        return Err(format!(
            "max_turns for '{}' must be between 1 and {}",
            config.name, limits.max_turns
        ));
    }
    if config.max_tokens < SubagentSettings::MIN_MAX_OUTPUT_TOKENS || config.max_tokens > limits.max_output_tokens {
        return Err(format!(
            "max_output_tokens for '{}' must be between {} and {}",
            config.name,
            SubagentSettings::MIN_MAX_OUTPUT_TOKENS,
            limits.max_output_tokens
        ));
    }
    Ok(())
}

fn generate_id(entries: &HashMap<String, Arc<SubagentEntry>>) -> String {
    loop {
        let raw = uuid::Uuid::now_v7().simple().to_string();
        // The leading hex digits of a UUIDv7 are the millisecond timestamp, so
        // agents created within the same ~65s window share them. Use the
        // trailing random bits so retries on collision get a fresh value.
        let candidate = format!("sa_{}", &raw[raw.len() - 8..]);
        if !entries.contains_key(&candidate) {
            return candidate;
        }
    }
}

#[cfg(test)]
#[path = "manager_test.rs"]
mod manager_test;
