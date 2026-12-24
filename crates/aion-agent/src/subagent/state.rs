use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Instant;

use aion_protocol::events::SubagentStatus;
use aion_types::message::{ContentBlock, TokenUsage};
use tokio::sync::{mpsc, watch};
use tokio::task::JoinHandle;

use crate::cancel::CancelFlag;
use crate::engine::AgentResult;
use crate::output::SubagentUpdateEvent;
use crate::spawner::SubAgentConfig;

use super::agents::AGENT_TYPE_GENERAL;
use super::notifier::{NoticeStatus, SubagentNotice, SubagentNotifier};
use super::steps::SubagentStepTracker;

/// Commands delivered to a background sub-agent driver task.
pub(crate) enum SubagentCommand {
    /// Start a model run with the given content blocks.
    Run { blocks: Vec<ContentBlock>, msg_id: String },
    /// Stop the driver task and mark the entry closed.
    Close,
}

/// Result of deciding what to do with an incoming `SendMessage`.
pub(crate) enum SendDecision {
    /// Entry is running; message queued as the next turn.
    Queued,
    /// Entry was terminal; message should start a new run (entry is now
    /// marked running).
    Start(String),
    /// Entry is permanently closed.
    Closed,
}

/// Point-in-time view of a sub-agent used by tools and `WaitAgent`.
#[derive(Debug, Clone)]
pub struct SubagentSnapshot {
    pub id: String,
    pub name: String,
    pub prompt_preview: String,
    /// Resolved sub-agent type (`explore`, `verifier`, or a custom agent);
    /// `None` is the default `general` behavior.
    pub agent_type: Option<String>,
    pub status: SubagentStatus,
    pub turns: usize,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub elapsed_ms: u64,
    pub result_text: Option<String>,
    pub error: Option<String>,
}

struct SubagentInner {
    status: SubagentStatus,
    turns: usize,
    usage: TokenUsage,
    result_text: Option<String>,
    error: Option<String>,
    elapsed_ms: u64,
    active_since: Option<Instant>,
    pending_messages: VecDeque<String>,
}

/// Shared state for one session-scoped sub-agent.
pub(crate) struct SubagentEntry {
    pub(crate) id: String,
    pub(crate) name: String,
    pub(crate) prompt_preview: String,
    pub(crate) agent_type: Option<String>,
    pub(crate) parent_call_id: Option<String>,
    pub(crate) order: u64,
    pub(crate) cancel: Arc<CancelFlag>,
    pub(crate) close_requested: AtomicBool,
    pub(crate) cmd_tx: mpsc::UnboundedSender<SubagentCommand>,
    handle: Mutex<Option<JoinHandle<()>>>,
    inner: Mutex<SubagentInner>,
    updates: Arc<watch::Sender<u64>>,
    notifier: Arc<SubagentNotifier>,
    /// Monotonic run version; bumped when a terminal entry starts a new run.
    run_seq: Arc<AtomicU64>,
    step_tracker: Arc<SubagentStepTracker>,
}

impl SubagentEntry {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn new(
        id: String,
        order: u64,
        config: &SubAgentConfig,
        agent_type: Option<String>,
        parent_call_id: Option<String>,
        cancel: Arc<CancelFlag>,
        cmd_tx: mpsc::UnboundedSender<SubagentCommand>,
        updates: Arc<watch::Sender<u64>>,
        notifier: Arc<SubagentNotifier>,
        run_seq: Arc<AtomicU64>,
        step_tracker: Arc<SubagentStepTracker>,
    ) -> Self {
        let now = Instant::now();
        Self {
            id,
            name: config.name.clone(),
            prompt_preview: prompt_preview(&config.prompt),
            agent_type,
            parent_call_id,
            order,
            cancel,
            close_requested: AtomicBool::new(false),
            cmd_tx,
            handle: Mutex::new(None),
            inner: Mutex::new(SubagentInner {
                status: SubagentStatus::Running,
                turns: 0,
                usage: TokenUsage::default(),
                result_text: None,
                error: None,
                elapsed_ms: 0,
                active_since: Some(now),
                pending_messages: VecDeque::new(),
            }),
            updates,
            notifier,
            run_seq,
            step_tracker,
        }
    }

    fn lock_inner(&self) -> MutexGuard<'_, SubagentInner> {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn notify(&self) {
        self.updates.send_modify(|version| *version = version.wrapping_add(1));
    }

    pub(crate) fn status(&self) -> SubagentStatus {
        self.lock_inner().status
    }

    /// Current run version of this entry.
    pub(crate) fn run_seq(&self) -> u64 {
        self.run_seq.load(Ordering::Acquire)
    }

    /// Snapshot paired with the run version it was taken at, so callers can
    /// acknowledge exactly the run they observed.
    ///
    /// `begin_run_locked` bumps `run_seq` while holding the inner lock, so
    /// reading it under the same lock yields a consistent pair.
    pub(crate) fn snapshot_with_seq(&self) -> (SubagentSnapshot, u64) {
        let inner = self.lock_inner();
        let snapshot = self.snapshot_locked(&inner);
        let run_seq = self.run_seq.load(Ordering::Acquire);
        (snapshot, run_seq)
    }

    /// Subscribe to entry status-change notifications.
    pub(crate) fn subscribe_updates(&self) -> watch::Receiver<u64> {
        self.updates.subscribe()
    }

    pub(crate) fn is_close_requested(&self) -> bool {
        self.close_requested.load(Ordering::Acquire)
    }

    pub(crate) fn set_handle(&self, handle: JoinHandle<()>) {
        *self.handle.lock().unwrap_or_else(PoisonError::into_inner) = Some(handle);
    }

    pub(crate) fn take_handle(&self) -> Option<JoinHandle<()>> {
        self.handle.lock().unwrap_or_else(PoisonError::into_inner).take()
    }

    pub(crate) fn snapshot(&self) -> SubagentSnapshot {
        let inner = self.lock_inner();
        self.snapshot_locked(&inner)
    }

    fn snapshot_locked(&self, inner: &SubagentInner) -> SubagentSnapshot {
        let active_ms = inner
            .active_since
            .map(|start| u64::try_from(start.elapsed().as_millis()).unwrap_or(u64::MAX))
            .unwrap_or(0);
        SubagentSnapshot {
            id: self.id.clone(),
            name: self.name.clone(),
            prompt_preview: self.prompt_preview.clone(),
            agent_type: self.agent_type.clone(),
            status: inner.status,
            turns: inner.turns,
            input_tokens: inner.usage.input_tokens,
            output_tokens: inner.usage.output_tokens,
            elapsed_ms: inner.elapsed_ms.saturating_add(active_ms),
            result_text: inner.result_text.clone(),
            error: inner.error.clone(),
        }
    }

    pub(crate) fn update_event(&self) -> SubagentUpdateEvent {
        let snapshot = self.snapshot();
        SubagentUpdateEvent {
            subagent_id: snapshot.id,
            name: snapshot.name,
            status: snapshot.status,
            parent_call_id: self.parent_call_id.clone(),
            description: Some(snapshot.prompt_preview),
            turns: Some(snapshot.turns),
            tokens_in: Some(snapshot.input_tokens),
            tokens_out: Some(snapshot.output_tokens),
            elapsed_ms: Some(snapshot.elapsed_ms),
            steps_total: {
                let total = self.step_tracker.steps_total();
                (total > 0).then_some(total)
            },
            result_excerpt: match snapshot.status {
                SubagentStatus::Completed => subagent_excerpt(snapshot.result_text.as_deref().unwrap_or("")),
                _ => None,
            },
            error_excerpt: match snapshot.status {
                SubagentStatus::Failed => subagent_excerpt(snapshot.error.as_deref().unwrap_or("")),
                _ => None,
            },
            agent_type: Some(self.agent_type.clone().unwrap_or_else(|| AGENT_TYPE_GENERAL.to_owned())),
        }
    }

    /// Driver-side start of one model run: mark running, clear stale result
    /// state, and clear a previous cancellation.
    pub(crate) fn begin_driver_run(&self) {
        let mut inner = self.lock_inner();
        inner.status = SubagentStatus::Running;
        inner.result_text = None;
        inner.error = None;
        if inner.active_since.is_none() {
            inner.active_since = Some(Instant::now());
        }
        drop(inner);
        self.notify();
    }

    /// Mark the run completed. Returns `true` when queued messages remain, in
    /// which case the entry stays `running` and the driver immediately starts
    /// the next turn instead of emitting a terminal state.
    ///
    /// Queued `SendMessage` turns are only drained while the entry keeps
    /// running; once a run reaches a terminal state (interrupted / failed /
    /// closed) any still-queued messages are discarded, see
    /// [`Self::finish_interrupted`].
    pub(crate) fn finish_success(&self, result: AgentResult) -> bool {
        let mut inner = self.lock_inner();
        inner.turns += result.turns;
        inner.usage = result.usage;
        if !inner.pending_messages.is_empty() {
            inner.result_text = None;
            inner.error = None;
            drop(inner);
            self.notify();
            return true;
        }
        inner.status = SubagentStatus::Completed;
        inner.result_text = Some(result.text);
        inner.error = None;
        settle_elapsed(&mut inner);
        let notice = self.notice_locked(&inner, NoticeStatus::Completed);
        drop(inner);
        if let Some(notice) = notice {
            self.notifier.push(notice);
        }
        self.notify();
        false
    }

    /// Mark the entry interrupted and discard any queued `SendMessage` turns.
    ///
    /// BUG-177: an interrupt is an explicit stop. Messages queued while the
    /// sub-agent was running describe turns of the run that was just stopped;
    /// keeping them would let a later `ResumeAgent` run with the resume message
    /// and then continue with the stale queue, overwriting the resume result.
    /// Interrupting therefore drops the queue, and a resume starts from the
    /// resume message alone.
    pub(crate) fn finish_interrupted(&self) {
        let mut inner = self.lock_inner();
        inner.status = SubagentStatus::Interrupted;
        self.clear_pending_locked(&mut inner, "interrupted");
        inner.result_text = None;
        inner.error = None;
        settle_elapsed(&mut inner);
        drop(inner);
        self.notify();
    }

    /// Mark the entry failed and discard any queued `SendMessage` turns
    /// (same terminal-transition semantics as [`Self::finish_interrupted`]).
    pub(crate) fn finish_failed(&self, error: String) {
        let mut inner = self.lock_inner();
        inner.status = SubagentStatus::Failed;
        self.clear_pending_locked(&mut inner, "failed");
        inner.result_text = None;
        inner.error = Some(error);
        settle_elapsed(&mut inner);
        let notice = self.notice_locked(&inner, NoticeStatus::Failed);
        drop(inner);
        if let Some(notice) = notice {
            self.notifier.push(notice);
        }
        self.notify();
    }

    /// Mark closed. Returns `true` when this call performed the transition.
    pub(crate) fn finish_closed(&self) -> bool {
        let mut inner = self.lock_inner();
        let changed = inner.status != SubagentStatus::Closed;
        inner.status = SubagentStatus::Closed;
        self.clear_pending_locked(&mut inner, "closed");
        inner.result_text = None;
        inner.error = None;
        settle_elapsed(&mut inner);
        drop(inner);
        if changed {
            self.notify();
        }
        changed
    }

    /// Drop queued turns for a terminal transition and log how many were
    /// discarded (BUG-177). Returns the discarded count.
    fn clear_pending_locked(&self, inner: &mut SubagentInner, reason: &str) -> usize {
        let dropped = inner.pending_messages.len();
        if dropped > 0 {
            inner.pending_messages.clear();
            tracing::info!(
                target: "aion_agent",
                subagent_id = %self.id,
                dropped,
                reason,
                "discarded queued subagent messages"
            );
        }
        dropped
    }

    pub(crate) fn ensure_closed(&self) -> bool {
        self.finish_closed()
    }

    pub(crate) fn pop_pending_message(&self) -> Option<String> {
        self.lock_inner().pending_messages.pop_front()
    }

    /// Decide how `SendMessage` treats this entry, updating state atomically.
    pub(crate) fn decide_send(&self, message: String) -> SendDecision {
        let mut inner = self.lock_inner();
        match inner.status {
            SubagentStatus::Running => {
                inner.pending_messages.push_back(message);
                SendDecision::Queued
            }
            SubagentStatus::Closed => SendDecision::Closed,
            _ => {
                self.begin_run_locked(&mut inner);
                drop(inner);
                self.notify();
                SendDecision::Start(message)
            }
        }
    }

    /// Prepare a terminal (or interrupted) entry for a resumed run.
    pub(crate) fn prepare_resume(&self) -> Result<(), String> {
        let mut inner = self.lock_inner();
        match inner.status {
            SubagentStatus::Running => Err(format!(
                "Subagent {} is still running; use SendMessage to queue a message",
                self.id
            )),
            SubagentStatus::Closed => Err(format!("Subagent {} is closed and cannot be resumed", self.id)),
            _ => {
                self.begin_run_locked(&mut inner);
                drop(inner);
                self.notify();
                Ok(())
            }
        }
    }

    fn notice_locked(&self, inner: &SubagentInner, status: NoticeStatus) -> Option<SubagentNotice> {
        let excerpt = match status {
            NoticeStatus::Completed => inner.result_text.clone()?,
            NoticeStatus::Failed => inner.error.clone()?,
        };
        Some(SubagentNotice {
            subagent_id: self.id.clone(),
            name: self.name.clone(),
            run_seq: self.run_seq(),
            status,
            turns: inner.turns,
            tokens_in: inner.usage.input_tokens,
            tokens_out: inner.usage.output_tokens,
            elapsed_ms: inner.elapsed_ms,
            excerpt,
        })
    }

    /// Start a new driver run from a terminal state. Any queued messages left
    /// over from a previous run are stale and must not be replayed after the
    /// new run (BUG-177); terminal transitions already clear the queue, so
    /// this is a defensive guard. Messages queued *while* the new run is
    /// `Running` continue to be drained normally by `finish_success`.
    fn begin_run_locked(&self, inner: &mut SubagentInner) {
        self.cancel.reset();
        self.clear_pending_locked(inner, "run_started");
        self.run_seq.fetch_add(1, Ordering::AcqRel);
        inner.status = SubagentStatus::Running;
        inner.result_text = None;
        inner.error = None;
        if inner.active_since.is_none() {
            inner.active_since = Some(Instant::now());
        }
    }
}

/// Maximum length in characters of a sub-agent result/error excerpt in
/// lifecycle update events (aligned with AionCore's
/// `SUBAGENT_EXCERPT_MAX_CHARS = 1000`).
pub(crate) const SUBAGENT_EXCERPT_MAX_CHARS: usize = 1000;

/// Build a plain-text excerpt for a sub-agent lifecycle update.
///
/// Control characters are removed, whitespace is collapsed to single spaces,
/// and text longer than [`SUBAGENT_EXCERPT_MAX_CHARS`] is truncated to
/// 999 characters plus `…` (exactly 1000 characters). Returns `None` when the
/// cleaned text is empty.
pub(crate) fn subagent_excerpt(text: &str) -> Option<String> {
    // Drop non-whitespace control characters, but keep whitespace so it still
    // acts as a separator when collapsed below.
    let cleaned: String = text
        .chars()
        .filter(|ch| !ch.is_control() || ch.is_whitespace())
        .collect();
    let collapsed = cleaned.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.is_empty() {
        return None;
    }
    let chars: Vec<char> = collapsed.chars().collect();
    if chars.len() <= SUBAGENT_EXCERPT_MAX_CHARS {
        return Some(collapsed);
    }
    let mut excerpt: String = chars.into_iter().take(SUBAGENT_EXCERPT_MAX_CHARS - 1).collect();
    excerpt.push('…');
    Some(excerpt)
}

fn settle_elapsed(inner: &mut SubagentInner) {
    if let Some(start) = inner.active_since.take() {
        let ms = u64::try_from(start.elapsed().as_millis()).unwrap_or(u64::MAX);
        inner.elapsed_ms = inner.elapsed_ms.saturating_add(ms);
    }
}

pub(crate) fn prompt_preview(prompt: &str) -> String {
    let single_line = prompt.split_whitespace().collect::<Vec<_>>().join(" ");
    single_line.chars().take(80).collect()
}

pub(crate) fn text_blocks(text: String) -> Vec<ContentBlock> {
    vec![ContentBlock::Text { text }]
}

#[cfg(test)]
#[path = "state_test.rs"]
mod state_test;
