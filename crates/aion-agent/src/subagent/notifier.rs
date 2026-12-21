use std::collections::{HashSet, VecDeque};
use std::sync::{Mutex, MutexGuard, PoisonError};

use aion_config::subagent::SubagentConfig as SubagentSettings;

/// Maximum number of undelivered completion notices kept in the queue.
pub(crate) const MAX_PENDING_NOTICES: usize = 16;

/// Maximum size in bytes of one rendered notification message injected into
/// the parent conversation.
pub(crate) const MAX_NOTICE_MESSAGE_BYTES: usize = 4096;

/// Bound on remembered `(subagent_id, run_seq)` acknowledgements.
const MAX_ACKED_KEYS: usize = 1024;

const NOTICE_HEADER: &str = "[Background subagent notifications - automatic notices, not user requests]";
const NOTICE_FOOTER: &str = "(Use ListAgents or WaitAgent for the full result.)";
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

#[derive(Debug, Default)]
struct NotifierState {
    pending: VecDeque<SubagentNotice>,
    acked: HashSet<(String, u64)>,
    dropped: usize,
}

/// In-memory queue of background sub-agent completion notices shared between
/// the sub-agent runtime (producer) and the parent engine (consumer).
///
/// Notices are produced synchronously at the terminal transition so they can
/// never be lost to a polling race. The parent engine drains them at safe
/// boundaries: the start of a run and before every model turn. Lifecycle tools
/// that return a terminal snapshot (`WaitAgent`, `ListAgents`, `InterruptAgent`,
/// `CloseAgent`, and starting a new run via `SendMessage`/`ResumeAgent`) `ack`
/// the observed `(subagent_id, run_seq)` so the same result is not delivered
/// twice.
pub(crate) struct SubagentNotifier {
    enabled: bool,
    excerpt_chars: usize,
    state: Mutex<NotifierState>,
}

impl SubagentNotifier {
    pub(crate) fn new(enabled: bool, excerpt_chars: usize) -> Self {
        Self {
            enabled,
            excerpt_chars,
            state: Mutex::new(NotifierState::default()),
        }
    }

    pub(crate) fn from_settings(settings: &SubagentSettings) -> Self {
        Self::new(settings.notify_parent, settings.notify_excerpt_chars)
    }

    fn lock_state(&self) -> MutexGuard<'_, NotifierState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Queue a completion notice. No-op when `notify_parent` is disabled or
    /// when the same `(subagent_id, run_seq)` was already acknowledged.
    pub(crate) fn push(&self, mut notice: SubagentNotice) {
        if !self.enabled {
            return;
        }
        notice.excerpt = truncate_excerpt(&notice.excerpt, self.excerpt_chars);
        let key = (notice.subagent_id.clone(), notice.run_seq);
        let mut state = self.lock_state();
        if state.acked.remove(&key) {
            return;
        }
        if state.pending.len() >= MAX_PENDING_NOTICES
            && let Some(dropped) = state.pending.pop_front()
        {
            state.dropped = state.dropped.saturating_add(1);
            tracing::warn!(
                target: "aion_agent",
                subagent_id = %dropped.subagent_id,
                run_seq = dropped.run_seq,
                dropped = state.dropped,
                "subagent notification queue full; dropped oldest notice"
            );
        }
        state.pending.push_back(notice);
    }

    /// Mark `(subagent_id, run_seq)` as already observed by the parent.
    /// Removes a queued notice for that run and suppresses a late arrival.
    pub(crate) fn ack(&self, subagent_id: &str, run_seq: u64) {
        if !self.enabled {
            return;
        }
        let mut state = self.lock_state();
        state
            .pending
            .retain(|notice| !(notice.subagent_id == subagent_id && notice.run_seq == run_seq));
        if state.acked.len() >= MAX_ACKED_KEYS {
            state.acked.clear();
        }
        state.acked.insert((subagent_id.to_owned(), run_seq));
    }

    /// Drain all pending notices in completion order.
    pub(crate) fn drain(&self) -> Vec<SubagentNotice> {
        let mut state = self.lock_state();
        let mut drained = Vec::new();
        while let Some(notice) = state.pending.pop_front() {
            let key = (notice.subagent_id.clone(), notice.run_seq);
            if state.acked.remove(&key) {
                continue;
            }
            drained.push(notice);
        }
        drained
    }

    /// Drain all pending notices and render them into one message, or `None`
    /// when the queue is empty.
    pub(crate) fn drain_message(&self) -> Option<String> {
        let notices = self.drain();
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
pub(crate) fn format_notices(notices: &[SubagentNotice]) -> String {
    if notices.is_empty() {
        return String::new();
    }
    let meta: Vec<String> = notices.iter().map(format_meta_line).collect();
    let excerpt_sources: Vec<Option<(String, String)>> = notices
        .iter()
        .map(|notice| {
            if notice.excerpt.is_empty() {
                None
            } else {
                Some((format!("  {}: ", notice.status.excerpt_label()), notice.excerpt.clone()))
            }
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
            "{NOTICE_HEADER}\n{} background subagent notice(s) omitted; use ListAgents or WaitAgent.",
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

fn format_meta_line(notice: &SubagentNotice) -> String {
    format!(
        "- {} ({}): {} | turns={} | tokens={} in / {} out | elapsed={:.1}s",
        notice.name,
        notice.subagent_id,
        notice.status.label(),
        notice.turns,
        notice.tokens_in,
        notice.tokens_out,
        notice.elapsed_ms as f64 / 1000.0
    )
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
