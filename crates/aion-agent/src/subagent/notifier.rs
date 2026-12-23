use std::collections::{HashSet, VecDeque};
use std::sync::{Mutex, MutexGuard, PoisonError};

use aion_config::subagent::SubagentConfig as SubagentSettings;
use aion_protocol::events::BackgroundTaskStatus;

/// Maximum number of undelivered completion notices kept in the queue.
pub(crate) const MAX_PENDING_NOTICES: usize = 16;

/// Maximum size in bytes of one rendered notification message injected into
/// the parent conversation.
pub(crate) const MAX_NOTICE_MESSAGE_BYTES: usize = 4096;

/// Bound on remembered acknowledgement keys.
const MAX_ACKED_KEYS: usize = 1024;

const NOTICE_HEADER: &str = "[Background task notifications - automatic notices, not user requests]";
const NOTICE_FOOTER: &str = "(Use TaskOutput to read or wait for a background task and TaskStop to stop it; \
legacy: ListAgents, WaitAgent, BashOutput, ListBackgroundTasks.)";
const ELLIPSIS: char = '…';

/// Terminal state reported by a background sub-agent completion notice.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum NoticeStatus {
    Completed,
    Failed,
}

impl NoticeStatus {
    fn label(self) -> &'static str {
        match self {
            Self::Completed => "completed",
            Self::Failed => "failed",
        }
    }

    fn excerpt_label(self) -> &'static str {
        match self {
            Self::Completed => "result",
            Self::Failed => "error",
        }
    }
}

/// One queued completion notice for a background sub-agent run.
#[derive(Debug, Clone)]
pub(crate) struct SubagentNotice {
    pub(crate) subagent_id: String,
    pub(crate) name: String,
    /// Monotonic run version of this sub-agent entry; a later
    /// `SendMessage`/`ResumeAgent` starts a new run with a new sequence.
    pub(crate) run_seq: u64,
    pub(crate) status: NoticeStatus,
    pub(crate) turns: usize,
    pub(crate) tokens_in: u64,
    pub(crate) tokens_out: u64,
    pub(crate) elapsed_ms: u64,
    pub(crate) excerpt: String,
}

/// One queued completion notice for a background command started by
/// `ExecCommand` with `run_in_background`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct BackgroundNotice {
    pub(crate) task_id: String,
    pub(crate) status: BackgroundTaskStatus,
    pub(crate) exit_code: Option<i32>,
    pub(crate) output_path: String,
    pub(crate) elapsed_ms: u64,
}

#[derive(Debug, Clone)]
enum NoticeItem {
    Subagent(SubagentNotice),
    Background(BackgroundNotice),
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
enum NoticeKey {
    Subagent(String, u64),
    Background(String),
}

impl NoticeItem {
    fn key(&self) -> NoticeKey {
        match self {
            Self::Subagent(notice) => NoticeKey::Subagent(notice.subagent_id.clone(), notice.run_seq),
            Self::Background(notice) => NoticeKey::Background(notice.task_id.clone()),
        }
    }
}

#[derive(Debug, Default)]
struct NotifierState {
    pending: VecDeque<NoticeItem>,
    acked: HashSet<NoticeKey>,
    dropped: usize,
}

/// In-memory queue of background completion notices shared between the
/// sub-agent runtime and background command manager (producers) and the parent
/// engine (consumer).
///
/// Notices are produced synchronously at the terminal transition so they can
/// never be lost to a polling race. The parent engine drains them at safe
/// boundaries: the start of a run and before every model turn. Lifecycle tools
/// that return a terminal snapshot (`TaskOutput`/`TaskStop`, `WaitAgent`,
/// `ListAgents`, `InterruptAgent`, `CloseAgent`, and starting a new run via
/// `SendMessage`/`ResumeAgent` for sub-agents; `TaskOutput`/`TaskStop`,
/// `BashOutput`, `KillShell`, and `ListBackgroundTasks` for background
/// commands) `ack` the observed entry so the same result is not delivered
/// twice.
pub(crate) struct SubagentNotifier {
    notify_subagent: bool,
    notify_background: bool,
    excerpt_chars: usize,
    state: Mutex<NotifierState>,
}

impl SubagentNotifier {
    pub(crate) fn new(enabled: bool, excerpt_chars: usize) -> Self {
        Self {
            notify_subagent: enabled,
            notify_background: false,
            excerpt_chars,
            state: Mutex::new(NotifierState::default()),
        }
    }

    /// Enable or disable terminal notifications for background commands.
    pub(crate) fn with_background_notifications(mut self, enabled: bool) -> Self {
        self.notify_background = enabled;
        self
    }

    pub(crate) fn from_settings(settings: &SubagentSettings) -> Self {
        Self::new(settings.notify_parent, settings.notify_excerpt_chars)
            .with_background_notifications(settings.notify_background_tasks)
    }

    fn lock_state(&self) -> MutexGuard<'_, NotifierState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn enqueue(&self, notice: NoticeItem) {
        let key = notice.key();
        let mut state = self.lock_state();
        if state.acked.remove(&key) {
            return;
        }
        if state.pending.len() >= MAX_PENDING_NOTICES
            && let Some(dropped) = state.pending.pop_front()
        {
            state.dropped = state.dropped.saturating_add(1);
            match &dropped {
                NoticeItem::Subagent(subagent) => tracing::warn!(
                    target: "aion_agent",
                    subagent_id = %subagent.subagent_id,
                    run_seq = subagent.run_seq,
                    dropped = state.dropped,
                    "background notification queue full; dropped oldest notice"
                ),
                NoticeItem::Background(background) => tracing::warn!(
                    target: "aion_agent",
                    task_id = %background.task_id,
                    dropped = state.dropped,
                    "background notification queue full; dropped oldest notice"
                ),
            }
        }
        state.pending.push_back(notice);
    }

    /// Queue a sub-agent completion notice. No-op when `notify_parent` is
    /// disabled or when the same `(subagent_id, run_seq)` was already
    /// acknowledged.
    pub(crate) fn push(&self, mut notice: SubagentNotice) {
        if !self.notify_subagent {
            return;
        }
        notice.excerpt = truncate_excerpt(&notice.excerpt, self.excerpt_chars);
        self.enqueue(NoticeItem::Subagent(notice));
    }

    /// Queue a background command terminal notice. No-op when
    /// `notify_background_tasks` is disabled or when the task was already
    /// acknowledged.
    pub(crate) fn push_background(&self, notice: BackgroundNotice) {
        if !self.notify_background {
            return;
        }
        self.enqueue(NoticeItem::Background(notice));
    }

    fn acknowledge(&self, key: NoticeKey) {
        let mut state = self.lock_state();
        state.pending.retain(|item| item.key() != key);
        if state.acked.len() >= MAX_ACKED_KEYS {
            state.acked.clear();
        }
        state.acked.insert(key);
    }

    /// Mark `(subagent_id, run_seq)` as already observed by the parent.
    /// Removes a queued notice for that run and suppresses a late arrival.
    pub(crate) fn ack(&self, subagent_id: &str, run_seq: u64) {
        if !self.notify_subagent {
            return;
        }
        self.acknowledge(NoticeKey::Subagent(subagent_id.to_owned(), run_seq));
    }

    /// Mark a background command task as already observed by the parent.
    /// Removes a queued notice for that task and suppresses a late arrival.
    pub(crate) fn ack_background(&self, task_id: &str) {
        if !self.notify_background {
            return;
        }
        self.acknowledge(NoticeKey::Background(task_id.to_owned()));
    }

    /// Drain pending sub-agent notices in completion order.
    ///
    /// Background notices, if any, stay queued for [`Self::drain_message`].
    #[cfg(test)]
    pub(crate) fn drain(&self) -> Vec<SubagentNotice> {
        let mut state = self.lock_state();
        let mut drained = Vec::new();
        let mut remaining = VecDeque::with_capacity(state.pending.len());
        while let Some(item) = state.pending.pop_front() {
            if state.acked.remove(&item.key()) {
                continue;
            }
            match item {
                NoticeItem::Subagent(notice) => drained.push(notice),
                other => remaining.push_back(other),
            }
        }
        state.pending = remaining;
        drained
    }

    fn drain_items(&self) -> Vec<NoticeItem> {
        let mut state = self.lock_state();
        let mut drained = Vec::new();
        while let Some(item) = state.pending.pop_front() {
            if state.acked.remove(&item.key()) {
                continue;
            }
            drained.push(item);
        }
        drained
    }

    /// Drain all pending notices and render them into one message, or `None`
    /// when the queue is empty.
    pub(crate) fn drain_message(&self) -> Option<String> {
        let notices = self.drain_items();
        if notices.is_empty() {
            return None;
        }
        Some(format_notices(&notices))
    }

    #[cfg(test)]
    pub(crate) fn pending_len(&self) -> usize {
        self.lock_state().pending.len()
    }

    #[cfg(test)]
    pub(crate) fn dropped_count(&self) -> usize {
        self.lock_state().dropped
    }
}

/// Render one notification message for `notices`.
///
/// The message always identifies itself as an automatic notice (not a user
/// request) and never exceeds [`MAX_NOTICE_MESSAGE_BYTES`]. When the full
/// excerpts do not fit, each excerpt is truncated to an equal share of the
/// remaining byte budget; metadata lines stay intact.
fn format_notices(notices: &[NoticeItem]) -> String {
    if notices.is_empty() {
        return String::new();
    }
    let meta: Vec<String> = notices.iter().map(format_meta_line).collect();
    let excerpt_sources: Vec<Option<(String, String)>> = notices
        .iter()
        .map(|notice| match notice {
            NoticeItem::Subagent(notice) => {
                if notice.excerpt.is_empty() {
                    None
                } else {
                    Some((format!("  {}: ", notice.status.excerpt_label()), notice.excerpt.clone()))
                }
            }
            NoticeItem::Background(_) => None,
        })
        .collect();

    let full_lines: Vec<Option<String>> = excerpt_sources
        .iter()
        .map(|source| source.as_ref().map(|(prefix, body)| format!("{prefix}{body}")))
        .collect();
    let full = render_notices(&meta, &full_lines);
    if full.len() <= MAX_NOTICE_MESSAGE_BYTES {
        return full;
    }

    let base = render_notices(&meta, &vec![None; meta.len()]);
    if base.len() >= MAX_NOTICE_MESSAGE_BYTES {
        let summary = format!(
            "{NOTICE_HEADER}\n{} notification(s) omitted; use ListAgents, WaitAgent, BashOutput, or ListBackgroundTasks.",
            notices.len()
        );
        return truncate_utf8_bytes(&summary, MAX_NOTICE_MESSAGE_BYTES, "");
    }

    let slots = excerpt_sources.iter().filter(|source| source.is_some()).count();
    let available = MAX_NOTICE_MESSAGE_BYTES - base.len();
    let per_slot = available.checked_div(slots).unwrap_or(0);
    let mut lines: Vec<Option<String>> = Vec::with_capacity(meta.len());
    for source in &excerpt_sources {
        let Some((prefix, body)) = source else {
            lines.push(None);
            continue;
        };
        // One byte is reserved for the newline that separates the excerpt
        // line from the next line in `render_notices`.
        let line_budget = per_slot.saturating_sub(1);
        if line_budget <= prefix.len() {
            lines.push(None);
            continue;
        }
        let body_budget = line_budget - prefix.len();
        let truncated = truncate_utf8_bytes(body, body_budget, &ELLIPSIS.to_string());
        if truncated.is_empty() {
            lines.push(None);
        } else {
            lines.push(Some(format!("{prefix}{truncated}")));
        }
    }
    let rendered = render_notices(&meta, &lines);
    debug_assert!(rendered.len() <= MAX_NOTICE_MESSAGE_BYTES);
    rendered
}

fn render_notices(meta: &[String], excerpt_lines: &[Option<String>]) -> String {
    let mut out = String::new();
    out.push_str(NOTICE_HEADER);
    for (meta_line, excerpt_line) in meta.iter().zip(excerpt_lines.iter()) {
        out.push('\n');
        out.push_str(meta_line);
        if let Some(line) = excerpt_line {
            out.push('\n');
            out.push_str(line);
        }
    }
    out.push('\n');
    out.push_str(NOTICE_FOOTER);
    out
}

fn format_meta_line(notice: &NoticeItem) -> String {
    match notice {
        NoticeItem::Subagent(notice) => format!(
            "- {} ({}): {} | turns={} | tokens={} in / {} out | elapsed={:.1}s",
            notice.name,
            notice.subagent_id,
            notice.status.label(),
            notice.turns,
            notice.tokens_in,
            notice.tokens_out,
            notice.elapsed_ms as f64 / 1000.0
        ),
        NoticeItem::Background(notice) => {
            let exit = notice
                .exit_code
                .map(|code| code.to_string())
                .unwrap_or_else(|| "-".to_string());
            format!(
                "- {}: {} | exit={} | output={} | elapsed={:.1}s",
                notice.task_id,
                notice.status.as_str(),
                exit,
                notice.output_path,
                notice.elapsed_ms as f64 / 1000.0
            )
        }
    }
}

fn truncate_excerpt(text: &str, max_chars: usize) -> String {
    if max_chars == 0 {
        return String::new();
    }
    let collapsed = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.chars().count() <= max_chars {
        return collapsed;
    }
    let keep = max_chars.saturating_sub(1);
    let mut truncated: String = collapsed.chars().take(keep).collect();
    truncated.push(ELLIPSIS);
    truncated
}

fn truncate_utf8_bytes(text: &str, max_bytes: usize, ellipsis: &str) -> String {
    if max_bytes == 0 {
        return String::new();
    }
    if text.len() <= max_bytes {
        return text.to_string();
    }
    let ellipsis_bytes = ellipsis.len();
    if max_bytes <= ellipsis_bytes {
        return String::new();
    }
    let keep = max_bytes - ellipsis_bytes;
    let mut end = 0;
    for (idx, ch) in text.char_indices() {
        let next = idx + ch.len_utf8();
        if next > keep {
            break;
        }
        end = next;
    }
    let mut out = String::with_capacity(end + ellipsis_bytes);
    out.push_str(&text[..end]);
    out.push_str(ellipsis);
    out
}

#[cfg(test)]
#[path = "notifier_test.rs"]
mod notifier_test;
