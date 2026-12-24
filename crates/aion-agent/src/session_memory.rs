//! Background session notes (SessionMemory) for compaction.
//!
//! While a conversation runs, a lightweight background side-query
//! periodically condenses the new transcript into rolling session notes
//! (stored as `<session_dir>/session_memory.json`). When compaction runs and
//! the notes are fresh, the summary request uses `notes + recent tail`
//! instead of the full history; any failure falls back to the existing
//! full-history autocompact. Disabled by default (`[session_memory] enabled =
//! false`): no side-query, no file I/O, and compaction is unchanged.

use std::fs;
use std::path::Path;
use std::time::Instant;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use tokio::sync::oneshot;

use aion_config::session_memory::SessionMemoryConfig;
use aion_providers::provider::LlmProvider;
use aion_types::llm::LlmRequest;
use aion_types::message::{ContentBlock, Message, Role};
use tracing::{debug, info, warn};

use crate::cancel::CancelFlag;
use crate::compact::auto::is_compact_boundary;
use crate::context_usage::estimate_content_tokens;
use crate::side_query::{SideQueryError, run_side_query};

/// Current on-disk notes file format version.
pub(crate) const SESSION_MEMORY_VERSION: u32 = 1;
/// Minimum notes length (characters) for the compaction notes path.
pub(crate) const MIN_NOTE_CHARS: usize = 200;
/// Fixed output cap for the extraction side-query.
const EXTRACT_MAX_TOKENS: u32 = 2_000;
/// Appended when an overweight extraction reply is truncated.
const NOTES_TRUNCATED_SUFFIX: &str = "\n…[notes truncated]";
/// Prepended when an overlong transcript delta is truncated.
const TRANSCRIPT_OMITTED_MARKER: &str = "…[earlier transcript omitted]\n";

/// On-disk notes file (`<session_dir>/session_memory.json`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct SessionMemoryFile {
    pub(crate) version: u32,
    pub(crate) updated_at: DateTime<Utc>,
    pub(crate) covered_through: usize,
    pub(crate) tool_calls_at_update: u32,
    pub(crate) notes: String,
}

/// Snapshot of the notes handed to the compaction path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SessionNotes {
    pub(crate) notes: String,
    pub(crate) covered_through: usize,
}

/// Result of parsing the extraction reply.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ParsedNotes {
    pub(crate) text: String,
    pub(crate) truncated: bool,
}

/// Reason an extraction attempt failed or produced nothing usable.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ExtractFailure {
    pub(crate) reason: &'static str,
}

impl ExtractFailure {
    fn new(reason: &'static str) -> Self {
        Self { reason }
    }

    fn from_side_query(error: SideQueryError) -> Self {
        match error {
            SideQueryError::Timeout => Self::new("timeout"),
            SideQueryError::ApiError => Self::new("api_error"),
            SideQueryError::NonEndTurn => Self::new("empty_reply"),
            SideQueryError::Cancelled => Self::new("cancelled"),
        }
    }
}

/// Outcome sent back by the background extraction task.
#[derive(Debug)]
pub(crate) struct ExtractOutcome {
    pub(crate) result: Result<ParsedNotes, ExtractFailure>,
    pub(crate) duration_ms: u64,
}

/// A background extraction task that has not been collected yet.
pub(crate) struct InFlightUpdate {
    pub(crate) receiver: oneshot::Receiver<ExtractOutcome>,
    pub(crate) cancel: std::sync::Arc<CancelFlag>,
    /// `messages.len()` at scheduling time.
    pub(crate) covered_through: usize,
    /// Cumulative tool calls at scheduling time.
    pub(crate) tool_calls_at_update: u32,
}

impl std::fmt::Debug for InFlightUpdate {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("InFlightUpdate").finish_non_exhaustive()
    }
}

/// In-memory session notes state kept by an engine instance.
#[derive(Debug, Default)]
pub(crate) struct SessionMemoryState {
    pub(crate) notes: String,
    pub(crate) covered_through: usize,
    pub(crate) tool_calls_since_update: usize,
    pub(crate) tool_calls_total: u32,
    pub(crate) updates_used: u32,
    pub(crate) in_flight: Option<InFlightUpdate>,
}

impl SessionMemoryState {
    /// Apply a loaded file when its cursor is still valid for the history.
    pub(crate) fn apply_loaded(&mut self, file: SessionMemoryFile, messages_len: usize) {
        self.notes = file.notes;
        self.covered_through = file.covered_through.min(messages_len);
        self.tool_calls_total = file.tool_calls_at_update;
        self.tool_calls_since_update = 0;
    }

    pub(crate) fn notes_view(&self) -> Option<SessionNotes> {
        if self.notes.trim().is_empty() {
            None
        } else {
            Some(SessionNotes {
                notes: self.notes.clone(),
                covered_through: self.covered_through,
            })
        }
    }

    pub(crate) fn record_tool_calls(&mut self, count: usize) {
        self.tool_calls_since_update = self.tool_calls_since_update.saturating_add(count);
        self.tool_calls_total = self.tool_calls_total.saturating_add(count as u32);
    }

    pub(crate) fn reset_after_compaction(&mut self, messages_len: usize) {
        self.cancel_in_flight();
        self.notes.clear();
        self.covered_through = messages_len;
        self.tool_calls_since_update = 0;
    }

    pub(crate) fn cancel_in_flight(&mut self) {
        if let Some(in_flight) = self.in_flight.take() {
            in_flight.cancel.cancel();
        }
    }
}

/// Runtime context owned by the engine: resolved config and mutable state.
#[derive(Debug, Default)]
pub(crate) struct SessionMemoryRuntime {
    pub(crate) config: SessionMemoryConfig,
    pub(crate) state: SessionMemoryState,
}

/// Gate check for scheduling a background extraction (before rendering the
/// delta). Returns `None` when an update may be scheduled.
pub(crate) fn update_skip_reason(
    config: &SessionMemoryConfig,
    in_flight: bool,
    tool_calls_since_update: usize,
    new_messages: usize,
    updates_used: u32,
    cancelled: bool,
) -> Option<&'static str> {
    if !config.enabled {
        return Some("disabled");
    }
    if in_flight {
        return Some("in_flight");
    }
    if tool_calls_since_update < config.update_every_tool_calls {
        return Some("below_threshold");
    }
    if new_messages < config.min_new_messages {
        return Some("few_new_messages");
    }
    if config.max_updates_per_session > 0 && updates_used >= config.max_updates_per_session {
        return Some("call_budget");
    }
    if cancelled {
        return Some("cancelled");
    }
    None
}

fn extract_system_prompt(target_note_chars: usize) -> String {
    format!(
        "You maintain concise rolling session notes for later context compaction.\n\
         Update the notes using the new transcript. Output only the updated notes as Markdown — \
         no code fences, no preamble, no commentary.\n\
         Keep these sections when relevant: ## Task, ## Progress, ## Decisions, ## Files, ## Open items.\n\
         Preserve explicit user requirements, key decisions, files changed, errors and fixes, \
         pending work, and current progress. Do not invent anything not present in the current \
         notes or the new transcript. Never store secrets, tokens, or credentials.\n\
         Keep the total length within roughly {target_note_chars} characters."
    )
}

/// Render conversation messages as a plain-text transcript for extraction.
///
/// Tool results and tool inputs are truncated to `max_tool_result_chars`
/// characters; thinking blocks are skipped.
pub(crate) fn render_transcript(messages: &[Message], max_tool_result_chars: usize) -> String {
    let tool_names = build_tool_name_map(messages);
    let mut lines: Vec<String> = Vec::new();
    for message in messages {
        match message.role {
            Role::User => {
                for block in &message.content {
                    match block {
                        ContentBlock::Text { text } => {
                            let text = text.trim();
                            if !text.is_empty() {
                                lines.push(format!("[user] {text}"));
                            }
                        }
                        ContentBlock::ToolResult {
                            tool_use_id, content, ..
                        } => {
                            let name = tool_names.get(tool_use_id).map(String::as_str).unwrap_or("tool");
                            lines.push(format!(
                                "[tool_result: {name}] {}",
                                truncate_chars(content, max_tool_result_chars)
                            ));
                        }
                        ContentBlock::Image { .. } => lines.push("[user] [image omitted]".to_string()),
                        _ => {}
                    }
                }
            }
            Role::Assistant => {
                for block in &message.content {
                    match block {
                        ContentBlock::Text { text } => {
                            let text = text.trim();
                            if !text.is_empty() {
                                lines.push(format!("[assistant] {text}"));
                            }
                        }
                        ContentBlock::ToolUse { name, input, .. } => {
                            lines.push(format!(
                                "[tool_use: {name}] {}",
                                truncate_chars(&input.to_string(), max_tool_result_chars)
                            ));
                        }
                        _ => {}
                    }
                }
            }
            Role::System | Role::Tool => {
                let label = if message.role == Role::System { "system" } else { "tool" };
                for block in &message.content {
                    if let ContentBlock::Text { text } = block {
                        let text = text.trim();
                        if !text.is_empty() {
                            lines.push(format!("[{label}] {text}"));
                        }
                    }
                }
            }
        }
    }
    lines.join("\n")
}

fn build_tool_name_map(messages: &[Message]) -> std::collections::HashMap<String, String> {
    let mut map = std::collections::HashMap::new();
    for message in messages {
        for block in &message.content {
            if let ContentBlock::ToolUse { id, name, .. } = block {
                map.insert(id.clone(), name.clone());
            }
        }
    }
    map
}

/// Render the transcript delta since `covered_through`, keeping only the newest
/// `max_transcript_chars` characters when over the limit.
pub(crate) fn render_delta_transcript(
    messages: &[Message],
    covered_through: usize,
    max_transcript_chars: usize,
    max_tool_result_chars: usize,
) -> String {
    if covered_through >= messages.len() {
        return String::new();
    }
    let transcript = render_transcript(&messages[covered_through..], max_tool_result_chars);
    let char_count = transcript.chars().count();
    if char_count <= max_transcript_chars {
        return transcript;
    }
    let skip = char_count - max_transcript_chars;
    let byte_index = transcript.char_indices().nth(skip).map(|(index, _)| index).unwrap_or(0);
    format!("{TRANSCRIPT_OMITTED_MARKER}{}", &transcript[byte_index..])
}

/// Build the standalone extraction request (no history objects, no tools).
pub(crate) fn build_extract_request(
    model: &str,
    old_notes: &str,
    transcript: &str,
    config: &SessionMemoryConfig,
) -> LlmRequest {
    let old = old_notes.trim();
    let old = if old.is_empty() { "(empty)" } else { old };
    let user = format!("## Current notes\n{old}\n\n## New transcript\n{transcript}");
    LlmRequest {
        model: model.to_string(),
        system: extract_system_prompt(config.target_note_chars),
        messages: vec![Message::now(Role::User, vec![ContentBlock::Text { text: user }])],
        tools: Vec::new(),
        max_tokens: Some(EXTRACT_MAX_TOKENS),
        thinking: None,
        reasoning_effort: None,
    }
}

/// Parse the extraction reply: strip optional Markdown fences, reject empty
/// output, and truncate overlong notes on a character boundary.
pub(crate) fn parse_notes_reply(reply: &str, max_note_chars: usize) -> Result<ParsedNotes, ExtractFailure> {
    let mut text = reply.trim();
    if let Some(rest) = text.strip_prefix("```") {
        let body = rest.split_once('\n').map(|(_, body)| body).unwrap_or("");
        let body = body.trim_end();
        let body = body.strip_suffix("```").unwrap_or(body);
        text = body.trim();
    }
    if text.is_empty() {
        return Err(ExtractFailure::new("empty_reply"));
    }
    if text.chars().count() > max_note_chars {
        let mut truncated = truncate_chars(text, max_note_chars).to_string();
        truncated.push_str(NOTES_TRUNCATED_SUFFIX);
        Ok(ParsedNotes {
            text: truncated,
            truncated: true,
        })
    } else {
        Ok(ParsedNotes {
            text: text.to_string(),
            truncated: false,
        })
    }
}

/// Load `<session_dir>/session_memory.json`. Missing file → `Ok(None)`.
pub(crate) fn load_session_memory_file(path: &Path) -> Result<Option<SessionMemoryFile>, &'static str> {
    match fs::read_to_string(path) {
        Ok(raw) => serde_json::from_str(&raw).map(Some).map_err(|_| "parse_error"),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(_) => Err("io_error"),
    }
}

/// Atomically write the notes file (tmp + rename).
pub(crate) fn persist_session_memory_file(path: &Path, file: &SessionMemoryFile) -> Result<(), &'static str> {
    let Some(parent) = path.parent() else {
        return Err("io_error");
    };
    fs::create_dir_all(parent).map_err(|_| "io_error")?;
    let json = serde_json::to_string_pretty(file).map_err(|_| "io_error")?;
    let tmp_path = path.with_extension("json.tmp");
    fs::write(&tmp_path, json.as_bytes()).map_err(|_| "io_error")?;
    #[cfg(windows)]
    if path.exists()
        && let Err(error) = fs::remove_file(path)
        && error.kind() != std::io::ErrorKind::NotFound
    {
        return Err("io_error");
    }
    fs::rename(&tmp_path, path).map_err(|_| "io_error")
}

/// Remove the notes file after a successful compaction (missing file is fine).
pub(crate) fn clear_session_memory_file(path: &Path) -> Result<(), &'static str> {
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(_) => Err("io_error"),
    }
}

/// Reason the notes-based compaction input cannot be used (`None` = usable).
pub(crate) fn notes_fallback_reason(
    config: &SessionMemoryConfig,
    notes: Option<&SessionNotes>,
    messages_len: usize,
) -> Option<&'static str> {
    if !config.enabled || !config.use_for_compaction {
        return Some("disabled");
    }
    let Some(notes) = notes else {
        return Some("no_notes");
    };
    if notes.notes.trim().chars().count() < MIN_NOTE_CHARS {
        return Some("no_notes");
    }
    if notes.covered_through > messages_len {
        return Some("stale");
    }
    if messages_len - notes.covered_through > config.max_uncovered_messages {
        return Some("stale");
    }
    None
}

/// Choose the notes-based compaction input: `Ok((notes, tail))` when notes
/// are allowed, non-empty and fresh and a usable recent tail exists.
pub(crate) fn select_notes_input(
    config: &SessionMemoryConfig,
    notes: Option<&SessionNotes>,
    messages: &[Message],
) -> Result<(String, TailSelection), &'static str> {
    if let Some(reason) = notes_fallback_reason(config, notes, messages.len()) {
        return Err(reason);
    }
    let Some(notes) = notes else {
        return Err("no_notes");
    };
    match select_recent_tail(messages, config) {
        Some(tail) => Ok((notes.notes.clone(), tail)),
        None => Err("short_history"),
    }
}

/// Recent conversation tail selected for the notes-based compaction input.
#[derive(Debug, Clone)]
pub(crate) struct TailSelection {
    pub(crate) start: usize,
    pub(crate) messages: Vec<Message>,
    pub(crate) tokens: usize,
}

fn is_text_message(message: &Message) -> bool {
    if is_compact_boundary(message) {
        return false;
    }
    let mut has_text = false;
    for block in &message.content {
        match block {
            ContentBlock::Text { text } => {
                if !text.trim().is_empty() {
                    has_text = true;
                }
            }
            ContentBlock::ToolUse { .. } | ContentBlock::ToolResult { .. } => return false,
            _ => {}
        }
    }
    has_text
}

/// Select the newest tail messages for the notes-based summary input.
///
/// Walks back from the newest message until the tail has at least
/// `compact_keep_recent_tokens` tokens and `min_keep_text_messages` text
/// messages, never exceeding `compact_keep_recent_max_tokens` (except when a
/// single newest message alone exceeds it). Returns `None` when the history
/// is too short or has too few text messages to make the notes path useful.
pub(crate) fn select_recent_tail(messages: &[Message], config: &SessionMemoryConfig) -> Option<TailSelection> {
    if messages.len() <= 2 {
        return None;
    }
    let mut tail: Vec<Message> = Vec::new();
    let mut tokens = 0usize;
    let mut text_messages = 0usize;

    for message in messages.iter().rev() {
        let message_tokens = estimate_content_tokens(&message.content) as usize;
        if !tail.is_empty() && tokens + message_tokens > config.compact_keep_recent_max_tokens {
            break;
        }
        tokens += message_tokens;
        if is_text_message(message) {
            text_messages += 1;
        }
        tail.push(message.clone());
        if tokens >= config.compact_keep_recent_tokens && text_messages >= config.min_keep_text_messages {
            break;
        }
    }

    if tokens < config.compact_keep_recent_tokens || text_messages < config.min_keep_text_messages {
        return None;
    }
    tail.reverse();
    let start = messages.len() - tail.len();
    Some(TailSelection {
        start,
        messages: tail,
        tokens,
    })
}

/// Spawn the background extraction task. Returns the in-flight handle.
///
/// The task owns the provider, the request, the timeout and a private cancel
/// flag; it never touches engine state and sends its outcome through the
/// returned oneshot receiver.
pub(crate) fn spawn_extract(
    provider: std::sync::Arc<dyn LlmProvider>,
    request: LlmRequest,
    timeout_ms: u64,
    max_note_chars: usize,
    covered_through: usize,
    tool_calls_at_update: u32,
) -> InFlightUpdate {
    let cancel = std::sync::Arc::new(CancelFlag::new());
    let task_cancel = std::sync::Arc::clone(&cancel);
    let (tx, rx) = oneshot::channel();
    tokio::spawn(async move {
        let started = Instant::now();
        let result = match run_side_query(provider.as_ref(), &request, timeout_ms, Some(task_cancel.as_ref())).await {
            Ok(text) => parse_notes_reply(&text, max_note_chars),
            Err(error) => Err(ExtractFailure::from_side_query(error)),
        };
        let duration_ms = started.elapsed().as_millis() as u64;
        if tx.send(ExtractOutcome { result, duration_ms }).is_err() {
            debug!(target: "aion_agent", "session memory update result dropped; engine gone");
        }
    });
    InFlightUpdate {
        receiver: rx,
        cancel,
        covered_through,
        tool_calls_at_update,
    }
}

/// Collect a finished extraction attempt (non-blocking).
pub(crate) enum PolledUpdate {
    /// No task in flight or it is still running.
    Pending,
    /// Task finished with a parsed notes payload.
    Updated {
        parsed: ParsedNotes,
        duration_ms: u64,
        covered_through: usize,
        tool_calls_at_update: u32,
    },
    /// Task failed; old notes are kept.
    Failed { reason: &'static str, duration_ms: u64 },
}

/// Poll the in-flight extraction task without blocking. On completion the
/// `in_flight` slot is cleared and the outcome classified.
pub(crate) fn poll_extract(state: &mut SessionMemoryState) -> PolledUpdate {
    let Some(in_flight) = state.in_flight.as_mut() else {
        return PolledUpdate::Pending;
    };
    let covered_through = in_flight.covered_through;
    let tool_calls_at_update = in_flight.tool_calls_at_update;
    match in_flight.receiver.try_recv() {
        Ok(outcome) => {
            state.in_flight = None;
            match outcome.result {
                Ok(parsed) => PolledUpdate::Updated {
                    parsed,
                    duration_ms: outcome.duration_ms,
                    covered_through,
                    tool_calls_at_update,
                },
                Err(failure) => PolledUpdate::Failed {
                    reason: failure.reason,
                    duration_ms: outcome.duration_ms,
                },
            }
        }
        Err(oneshot::error::TryRecvError::Empty) => PolledUpdate::Pending,
        Err(oneshot::error::TryRecvError::Closed) => {
            state.in_flight = None;
            PolledUpdate::Failed {
                reason: "cancelled",
                duration_ms: 0,
            }
        }
    }
}

fn truncate_chars(value: &str, max_chars: usize) -> &str {
    if value.chars().count() <= max_chars {
        return value;
    }
    match value.char_indices().nth(max_chars) {
        Some((index, _)) => &value[..index],
        None => value,
    }
}

/// Logging helper for successful persistence/updates (kept here so the engine
/// and tests share the same structured fields).
pub(crate) fn log_updated(duration_ms: u64, parsed: &ParsedNotes, covered_through: usize, update: u32) {
    info!(
        target: "aion_agent",
        duration_ms,
        notes_chars = parsed.text.chars().count(),
        covered_through,
        updates_used = update,
        truncated = parsed.truncated,
        "session memory updated"
    );
}

pub(crate) fn log_failed(reason: &str, duration_ms: u64) {
    warn!(
        target: "aion_agent",
        reason,
        duration_ms,
        "session memory update failed"
    );
}

pub(crate) fn log_skipped(reason: &str) {
    debug!(target: "aion_agent", reason, "session memory update skipped");
}

#[cfg(test)]
#[path = "session_memory_test.rs"]
mod session_memory_test;
