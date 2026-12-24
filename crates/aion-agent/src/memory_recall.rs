//! Query-based memory recall: a lightweight side-query selects up to N memory
//! files for the current user request and the rendered memories are prepended
//! to the user's message.
//!
//! Design invariants:
//! - Opt-in only (`[memory.recall] enabled = true`, disabled by default).
//! - Every failure degrades to "no injection": the main turn is never blocked,
//!   never fails and never receives recall output events or usage.
//! - The side-query carries only candidate metadata and the user's text: no
//!   conversation history, no memory bodies and no tools.
//! - Already-shown memories (previously injected in this conversation, or read
//!   with the `Memory` tool) are excluded from the candidate list.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use aion_config::memory::MemoryRecallConfig;
use aion_memory::paths::{ENTRYPOINT_NAME, is_memory_path};
use aion_memory::store::{read_memory, scan_memory_files};
use aion_memory::types::{MemoryEntry, MemoryHeader};
use aion_providers::provider::LlmProvider;
use aion_types::llm::{LlmEvent, LlmRequest};
use aion_types::message::{ContentBlock, Message, Role, StopReason};
use tokio::sync::mpsc::Receiver;
use tracing::{debug, info, warn};

use crate::cancel::CancelFlag;

/// Opening tag of the injected block. Also used to rebuild the "already shown"
/// set from conversation history (resume / fork / compaction).
pub(crate) const RECALL_TAG_OPEN: &str = "<recalled_memories>";
/// Closing tag of the injected block.
pub(crate) const RECALL_TAG_CLOSE: &str = "</recalled_memories>";

/// Fixed output cap for the side-query; it only returns a short filename list.
const RECALL_MAX_TOKENS: u32 = 128;
/// Queries shorter than this are skipped (auto-continuation, "continue", ...).
const MIN_QUERY_CHARS: usize = 8;
/// Upper bound of the user text sent to the side-query.
const MAX_QUERY_CHARS: usize = 2_000;
/// User turns skipped after an empty/invalid selection.
const EMPTY_SELECTION_COOLDOWN_TURNS: u8 = 3;
/// Per-candidate line cap in the side-query prompt.
const MAX_CANDIDATE_LINE_CHARS: usize = 200;
/// Appended to a truncated memory body.
const BODY_TRUNCATION_SUFFIX: &str = "\n…[truncated; read the full file with the Memory tool]";

fn recall_system_prompt(max_selected: usize) -> String {
    format!(
        "You select persistent memories that may be relevant to the user's request.\n\
         You receive a candidate list of memory files and the user's request.\n\
         Choose at most {max_selected} filenames from the candidate list that are likely relevant.\n\
         Rules:\n\
         - Return only filenames that appear verbatim in the candidate list.\n\
         - Never invent filenames, and never return the {ENTRYPOINT_NAME} index.\n\
         - If no candidate is clearly relevant, return an empty array.\n\
         - Reply with only a JSON object and nothing else: {{\"selected\": [\"filename.md\"]}}"
    )
}

/// Runtime recall state kept by an engine instance (one per session).
#[derive(Debug, Default)]
pub(crate) struct MemoryRecallState {
    /// Filenames already injected or read in this conversation.
    shown: HashSet<String>,
    /// Remaining user turns that skip the side-query after an empty selection.
    cooldown_left: u8,
    /// Side-query calls issued in this engine instance.
    calls: u32,
}

impl MemoryRecallState {
    /// Replace `shown` with the filenames recorded in `<recalled_memories>`
    /// blocks across `messages` (used on resume and after compaction).
    pub(crate) fn rebuild_from_messages(&mut self, messages: &[Message]) {
        self.shown = parse_shown_from_messages(messages);
    }

    pub(crate) fn mark_shown(&mut self, filename: &str) {
        self.shown.insert(filename.to_string());
    }

    #[cfg(test)]
    pub(crate) fn is_shown(&self, filename: &str) -> bool {
        self.shown.contains(filename)
    }

    #[cfg(test)]
    pub(crate) fn cooldown_left(&self) -> u8 {
        self.cooldown_left
    }

    #[cfg(test)]
    pub(crate) fn calls(&self) -> u32 {
        self.calls
    }
}

/// Engine-owned recall context: resolved config, memory directory, and
/// per-session state.
#[derive(Debug, Default)]
pub(crate) struct MemoryRecallContext {
    pub(crate) config: MemoryRecallConfig,
    pub(crate) memory_dir: Option<PathBuf>,
    pub(crate) state: MemoryRecallState,
}

/// Extract the plain text of the user's message blocks, joined by newlines.
pub(crate) fn query_text(content_blocks: &[ContentBlock]) -> String {
    content_blocks
        .iter()
        .filter_map(|block| match block {
            ContentBlock::Text { text } => Some(text.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n")
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SkipReason {
    Disabled,
    NoMemoryDir,
    NoCandidates,
    AllShown,
    ShortQuery,
    Cooldown,
    CallBudget,
    Cancelled,
}

impl SkipReason {
    fn as_str(self) -> &'static str {
        match self {
            Self::Disabled => "disabled",
            Self::NoMemoryDir => "no_memory_dir",
            Self::NoCandidates => "no_candidates",
            Self::AllShown => "all_shown",
            Self::ShortQuery => "short_query",
            Self::Cooldown => "cooldown",
            Self::CallBudget => "call_budget",
            Self::Cancelled => "cancelled",
        }
    }
}

fn log_skip(reason: SkipReason) {
    debug!(target: "aion_agent", reason = reason.as_str(), "memory recall skipped");
}

/// Unshown candidate headers for a recall attempt (newest first).
#[derive(Debug)]
pub(crate) struct CandidateSet {
    /// Total memory files returned by the scan.
    pub(crate) scanned: usize,
    pub(crate) candidates: Vec<MemoryHeader>,
}

/// Scan the memory directory and drop already-shown entries.
pub(crate) fn candidates_for_recall(
    memory_dir: &Path,
    shown: &HashSet<String>,
    max_candidates: usize,
) -> Result<CandidateSet, String> {
    let headers = scan_memory_files(memory_dir).map_err(|err| err.to_string())?;
    let scanned = headers.len();
    let mut candidates: Vec<MemoryHeader> = headers
        .into_iter()
        .filter(|header| !shown.contains(&header.filename))
        .collect();
    candidates.truncate(max_candidates);
    Ok(CandidateSet { scanned, candidates })
}

/// Format one candidate line for the side-query prompt.
fn format_candidate_line(header: &MemoryHeader) -> String {
    let type_tag = header
        .memory_type
        .map(|memory_type| format!("[{}] ", memory_type.as_str()))
        .unwrap_or_default();
    let timestamp = header.mtime.format("%Y-%m-%dT%H:%M:%S");
    let description = header
        .description
        .as_deref()
        .map(str::trim)
        .filter(|description| !description.is_empty())
        .map(|description| format!(": {description}"))
        .unwrap_or_default();
    truncate_chars(
        &format!("- {type_tag}{} ({timestamp}){description}", header.filename),
        MAX_CANDIDATE_LINE_CHARS,
    )
    .to_string()
}

/// Build the standalone lightweight side-query request. It carries no
/// conversation history, no memory bodies and no tools.
pub(crate) fn build_recall_request(
    model: &str,
    candidates: &[MemoryHeader],
    query: &str,
    max_selected: usize,
) -> LlmRequest {
    let mut user = String::from("## Candidates\n");
    for candidate in candidates {
        user.push_str(&format_candidate_line(candidate));
        user.push('\n');
    }
    user.push_str("\n## User request\n");
    user.push_str(query);
    LlmRequest {
        model: model.to_string(),
        system: recall_system_prompt(max_selected),
        messages: vec![Message::now(Role::User, vec![ContentBlock::Text { text: user }])],
        tools: Vec::new(),
        max_tokens: Some(RECALL_MAX_TOKENS),
        thinking: None,
        reasoning_effort: None,
    }
}

/// Result of parsing and whitelisting the model's filename selection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum RecallParseOutcome {
    /// Validated filenames in model order (may be empty when the model
    /// explicitly selected none).
    Selected(Vec<String>),
    /// The model returned entries but none matched a candidate filename.
    NoValidSelection { raw_count: usize },
    /// The reply could not be parsed into a filename selection.
    ParseError,
}

/// Parse the side-query reply and keep only filenames that exactly match a
/// candidate (whitelist, deduplicated, capped at `max_selected`).
pub(crate) fn parse_recall_reply(reply: &str, allowed: &[String], max_selected: usize) -> RecallParseOutcome {
    let Some(raw) = extract_raw_selection(reply) else {
        return RecallParseOutcome::ParseError;
    };
    let raw_count = raw.len();
    if raw_count == 0 {
        return RecallParseOutcome::Selected(Vec::new());
    }
    if max_selected == 0 {
        return RecallParseOutcome::NoValidSelection { raw_count };
    }
    let allowed_set: HashSet<&str> = allowed.iter().map(String::as_str).collect();
    let mut selected: Vec<String> = Vec::new();
    for candidate in raw {
        let trimmed = candidate
            .trim()
            .trim_matches(|ch| ch == '"' || ch == '\'' || ch == '`')
            .trim();
        if trimmed.is_empty()
            || trimmed == ENTRYPOINT_NAME
            || trimmed.contains('/')
            || trimmed.contains('\\')
            || !allowed_set.contains(trimmed)
        {
            continue;
        }
        if selected.iter().any(|existing| existing == trimmed) {
            continue;
        }
        selected.push(trimmed.to_string());
        if selected.len() >= max_selected {
            break;
        }
    }
    if selected.is_empty() {
        RecallParseOutcome::NoValidSelection { raw_count }
    } else {
        RecallParseOutcome::Selected(selected)
    }
}

/// Return the raw filename list: the first JSON object's `selected` string
/// array when present, otherwise a line-based fallback (`- file.md` / `file.md`).
fn extract_raw_selection(reply: &str) -> Option<Vec<String>> {
    if let Some(value) = first_json_object(reply) {
        let selected = value.get("selected")?;
        let items = selected.as_array()?;
        return Some(
            items
                .iter()
                .filter_map(|item| item.as_str().map(str::to_string))
                .collect(),
        );
    }
    line_fallback_selection(reply)
}

fn first_json_object(text: &str) -> Option<serde_json::Value> {
    let mut search_from = 0usize;
    while let Some(relative) = text[search_from..].find('{') {
        let open = search_from + relative;
        let close = matching_brace(text, open)?;
        if let Ok(value) = serde_json::from_str::<serde_json::Value>(&text[open..=close])
            && value.is_object()
        {
            return Some(value);
        }
        search_from = close + 1;
    }
    None
}

fn matching_brace(text: &str, open: usize) -> Option<usize> {
    let mut depth = 0usize;
    let mut in_string = false;
    let mut escaped = false;
    for (offset, ch) in text[open..].char_indices() {
        if in_string {
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                in_string = false;
            }
            continue;
        }
        match ch {
            '"' => in_string = true,
            '{' => depth += 1,
            '}' => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    return Some(open + offset);
                }
            }
            _ => {}
        }
    }
    None
}

fn line_fallback_selection(reply: &str) -> Option<Vec<String>> {
    let mut selected = Vec::new();
    for line in reply.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with("```") {
            continue;
        }
        let token = trimmed
            .strip_prefix("- ")
            .or_else(|| trimmed.strip_prefix("* "))
            .unwrap_or(trimmed)
            .trim()
            .trim_matches(|ch| ch == '"' || ch == '\'' || ch == '`' || ch == ',');
        if token.is_empty() || token.chars().any(char::is_whitespace) {
            continue;
        }
        if token.to_ascii_lowercase().ends_with(".md") {
            selected.push(token.to_string());
        }
    }
    if selected.is_empty() { None } else { Some(selected) }
}

/// One selected memory ready to be rendered into the injected block.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RecalledEntry {
    pub(crate) filename: String,
    pub(crate) name: String,
    pub(crate) memory_type: Option<String>,
    pub(crate) description: Option<String>,
    pub(crate) body: String,
}

impl RecalledEntry {
    pub(crate) fn from_memory(filename: &str, entry: MemoryEntry) -> Self {
        let name = entry
            .frontmatter
            .name
            .clone()
            .filter(|name| !name.trim().is_empty())
            .unwrap_or_else(|| filename.to_string());
        let memory_type = entry
            .frontmatter
            .memory_type
            .map(|memory_type| memory_type.as_str().to_string());
        let description = entry
            .frontmatter
            .description
            .clone()
            .filter(|description| !description.trim().is_empty());
        Self {
            filename: filename.to_string(),
            name,
            memory_type,
            description,
            body: entry.content,
        }
    }
}

fn render_recalled_entry(entry: &RecalledEntry, max_body_chars: usize) -> String {
    let mut out = String::new();
    out.push_str("### ");
    out.push_str(&entry.filename);
    out.push_str(" — ");
    out.push_str(&entry.name);
    if let Some(memory_type) = &entry.memory_type {
        out.push_str(&format!(" ({memory_type})"));
    }
    out.push('\n');
    if let Some(description) = &entry.description {
        out.push_str(&format!("Description: {description}\n"));
    }
    let body = entry.body.trim_end();
    if body.chars().count() > max_body_chars {
        out.push_str(truncate_chars(body, max_body_chars));
        out.push_str(BODY_TRUNCATION_SUFFIX);
    } else {
        out.push_str(body);
    }
    out
}

/// Result of formatting the recalled entries under the character budget.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct FormattedRecall {
    /// The full `<recalled_memories>` block, or `None` when nothing fits.
    pub(crate) text: Option<String>,
    /// Filenames that made it into the block, in order.
    pub(crate) injected: Vec<String>,
    /// Entries dropped because of the total character budget.
    pub(crate) dropped: usize,
}

fn render_recall_block(rendered: &[String], candidate_count: usize) -> String {
    let kept = rendered.len();
    let mut out = String::new();
    out.push_str(RECALL_TAG_OPEN);
    out.push('\n');
    out.push_str("Auto-selected from the persistent memory system as possibly relevant to this request\n");
    out.push_str(&format!(
        "({kept} of {candidate_count} candidates; older entries may be stale — verify file paths, function names and flags before relying on them; use the Memory tool to read the full file or update it).\n"
    ));
    for entry in rendered {
        out.push('\n');
        out.push_str(entry);
        out.push('\n');
    }
    out.push_str(RECALL_TAG_CLOSE);
    out
}

/// Render the selected entries into one block, dropping trailing entries while
/// the block exceeds `max_total_chars` (character count).
pub(crate) fn format_recalled_memories(
    entries: &[RecalledEntry],
    candidate_count: usize,
    max_body_chars: usize,
    max_total_chars: usize,
) -> FormattedRecall {
    let rendered: Vec<String> = entries
        .iter()
        .map(|entry| render_recalled_entry(entry, max_body_chars))
        .collect();
    for kept in (1..=entries.len()).rev() {
        let block = render_recall_block(&rendered[..kept], candidate_count);
        if block.chars().count() <= max_total_chars {
            return FormattedRecall {
                text: Some(block),
                injected: entries[..kept].iter().map(|entry| entry.filename.clone()).collect(),
                dropped: entries.len() - kept,
            };
        }
    }
    FormattedRecall {
        text: None,
        injected: Vec::new(),
        dropped: entries.len(),
    }
}

/// Rebuild the set of already-shown filenames from `<recalled_memories>`
/// blocks in conversation history.
pub(crate) fn parse_shown_from_messages(messages: &[Message]) -> HashSet<String> {
    let mut shown = HashSet::new();
    for message in messages {
        for block in &message.content {
            let ContentBlock::Text { text } = block else {
                continue;
            };
            let mut rest = text.as_str();
            while let Some(start) = rest.find(RECALL_TAG_OPEN) {
                let after_open = &rest[start + RECALL_TAG_OPEN.len()..];
                let Some(end) = after_open.find(RECALL_TAG_CLOSE) else {
                    break;
                };
                collect_shown_in_block(&after_open[..end], &mut shown);
                rest = &after_open[end + RECALL_TAG_CLOSE.len()..];
            }
        }
    }
    shown
}

fn collect_shown_in_block(block: &str, shown: &mut HashSet<String>) {
    for line in block.lines() {
        let Some(heading) = line.strip_prefix("### ") else {
            continue;
        };
        let Some((filename, _rest)) = heading.split_once(" — ") else {
            continue;
        };
        let filename = filename.trim();
        if filename.ends_with(".md") && filename != ENTRYPOINT_NAME {
            shown.insert(filename.to_string());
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

enum QueryStop {
    Cancelled,
    ApiError,
    NonEndTurn,
}

async fn wait_cancel(cancel: Option<&CancelFlag>) {
    match cancel {
        Some(flag) => flag.cancelled().await,
        None => std::future::pending::<()>().await,
    }
}

async fn consume_recall_stream(
    provider: &dyn LlmProvider,
    request: &LlmRequest,
    cancel: Option<&CancelFlag>,
) -> Result<String, QueryStop> {
    let mut rx: Receiver<LlmEvent> = tokio::select! {
        biased;
        _ = wait_cancel(cancel) => return Err(QueryStop::Cancelled),
        result = provider.stream(request) => match result {
            Ok(rx) => rx,
            Err(_) => return Err(QueryStop::ApiError),
        },
    };
    let mut text = String::new();
    let mut stop_reason: Option<StopReason> = None;
    let mut tool_calls = 0usize;
    loop {
        tokio::select! {
            biased;
            _ = wait_cancel(cancel) => return Err(QueryStop::Cancelled),
            event = rx.recv() => match event {
                Some(LlmEvent::TextDelta(delta)) => text.push_str(&delta),
                Some(LlmEvent::ThinkingDelta(_))
                | Some(LlmEvent::ThinkingSignature(_))
                | Some(LlmEvent::ProviderItem { .. }) => {}
                Some(LlmEvent::ToolUse { .. }) => tool_calls += 1,
                Some(LlmEvent::Done { stop_reason: reason, .. }) => stop_reason = Some(reason),
                Some(LlmEvent::Error(_)) => return Err(QueryStop::ApiError),
                None => break,
            },
        }
    }
    if tool_calls > 0 || stop_reason != Some(StopReason::EndTurn) {
        return Err(QueryStop::NonEndTurn);
    }
    Ok(text)
}

enum QueryOutcome {
    Reply(String),
    Timeout,
    ApiError,
    NonEndTurn,
    Cancelled,
}

async fn query_provider(
    provider: &dyn LlmProvider,
    request: &LlmRequest,
    timeout_ms: u64,
    cancel: Option<&CancelFlag>,
) -> QueryOutcome {
    let timeout = Duration::from_millis(timeout_ms);
    match tokio::time::timeout(timeout, consume_recall_stream(provider, request, cancel)).await {
        Err(_) => QueryOutcome::Timeout,
        Ok(Err(QueryStop::Cancelled)) => QueryOutcome::Cancelled,
        Ok(Err(QueryStop::ApiError)) => QueryOutcome::ApiError,
        Ok(Err(QueryStop::NonEndTurn)) => QueryOutcome::NonEndTurn,
        Ok(Ok(text)) => QueryOutcome::Reply(text),
    }
}

/// Run one recall attempt for a user turn and return the `<recalled_memories>`
/// block to prepend, or `None` when skipped / failed / nothing was injected.
///
/// Never fails the caller: every error is logged and maps to `None`.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn recall_for_request(
    provider: &dyn LlmProvider,
    model: &str,
    memory_dir: Option<&Path>,
    config: &MemoryRecallConfig,
    state: &mut MemoryRecallState,
    query: &str,
    cancel: Option<&CancelFlag>,
) -> Option<String> {
    if !config.enabled {
        log_skip(SkipReason::Disabled);
        return None;
    }
    let Some(memory_dir) = memory_dir.filter(|dir| dir.is_dir()) else {
        log_skip(SkipReason::NoMemoryDir);
        return None;
    };

    let candidate_set = match candidates_for_recall(memory_dir, &state.shown, config.max_candidates) {
        Ok(set) => set,
        Err(_error) => {
            warn!(target: "aion_agent", reason = "scan_error", "memory recall skipped");
            return None;
        }
    };
    if candidate_set.candidates.len() < 2 {
        let reason = if candidate_set.scanned > 0 && candidate_set.candidates.is_empty() {
            SkipReason::AllShown
        } else {
            SkipReason::NoCandidates
        };
        log_skip(reason);
        return None;
    }

    if state.cooldown_left > 0 {
        state.cooldown_left -= 1;
        debug!(
            target: "aion_agent",
            reason = SkipReason::Cooldown.as_str(),
            remaining = state.cooldown_left,
            "memory recall skipped"
        );
        return None;
    }
    let query = query.trim();
    if query.chars().count() < MIN_QUERY_CHARS {
        log_skip(SkipReason::ShortQuery);
        return None;
    }
    if config.max_calls_per_session > 0 && state.calls >= config.max_calls_per_session {
        log_skip(SkipReason::CallBudget);
        return None;
    }
    if cancel.is_some_and(CancelFlag::is_cancelled) {
        log_skip(SkipReason::Cancelled);
        return None;
    }

    state.calls += 1;
    let started = Instant::now();
    let query_for_prompt = truncate_chars(query, MAX_QUERY_CHARS);
    let request = build_recall_request(model, &candidate_set.candidates, query_for_prompt, config.max_selected);
    let outcome = query_provider(provider, &request, config.timeout_ms, cancel).await;
    let duration_ms = started.elapsed().as_millis() as u64;

    let reply = match outcome {
        QueryOutcome::Reply(text) => text,
        QueryOutcome::Timeout => {
            warn!(
                target: "aion_agent",
                reason = "timeout",
                timeout_ms = config.timeout_ms,
                "memory recall failed"
            );
            return None;
        }
        QueryOutcome::ApiError => {
            warn!(target: "aion_agent", reason = "api_error", "memory recall failed");
            return None;
        }
        QueryOutcome::NonEndTurn => {
            state.cooldown_left = EMPTY_SELECTION_COOLDOWN_TURNS;
            debug!(target: "aion_agent", reason = "parse_error", "memory recall skipped");
            return None;
        }
        QueryOutcome::Cancelled => {
            debug!(target: "aion_agent", reason = "cancelled", "memory recall skipped");
            return None;
        }
    };

    let allowed: Vec<String> = candidate_set
        .candidates
        .iter()
        .map(|header| header.filename.clone())
        .collect();
    let selected = match parse_recall_reply(&reply, &allowed, config.max_selected) {
        RecallParseOutcome::ParseError => {
            state.cooldown_left = EMPTY_SELECTION_COOLDOWN_TURNS;
            debug!(target: "aion_agent", reason = "parse_error", "memory recall skipped");
            return None;
        }
        RecallParseOutcome::NoValidSelection { raw_count } => {
            state.cooldown_left = EMPTY_SELECTION_COOLDOWN_TURNS;
            debug!(
                target: "aion_agent",
                reason = "no_valid_selection",
                raw_count,
                "memory recall skipped"
            );
            return None;
        }
        RecallParseOutcome::Selected(files) => {
            if files.is_empty() {
                state.cooldown_left = EMPTY_SELECTION_COOLDOWN_TURNS;
                debug!(target: "aion_agent", reason = "empty_reply", "memory recall skipped");
                return None;
            }
            files
        }
    };

    let known_filtered = selected
        .iter()
        .filter(|filename| state.shown.contains(*filename))
        .count();
    let headers_by_name: HashMap<&str, &MemoryHeader> = candidate_set
        .candidates
        .iter()
        .map(|header| (header.filename.as_str(), header))
        .collect();
    let mut entries = Vec::new();
    for filename in &selected {
        if state.shown.contains(filename) {
            continue;
        }
        let Some(header) = headers_by_name.get(filename.as_str()) else {
            continue;
        };
        if !is_memory_path(&header.file_path, memory_dir) {
            warn!(
                target: "aion_agent",
                reason = "read_error",
                filename = %filename,
                "memory recall skipped one file"
            );
            continue;
        }
        match read_memory(&header.file_path) {
            Ok(entry) => entries.push(RecalledEntry::from_memory(filename, entry)),
            Err(_) => warn!(
                target: "aion_agent",
                reason = "read_error",
                filename = %filename,
                "memory recall skipped one file"
            ),
        }
    }
    if entries.is_empty() {
        warn!(target: "aion_agent", reason = "read_error", "memory recall skipped");
        return None;
    }

    let formatted = format_recalled_memories(
        &entries,
        candidate_set.candidates.len(),
        config.max_body_chars,
        config.max_total_chars,
    );
    let Some(block) = formatted.text else {
        info!(
            target: "aion_agent",
            reason = "budget_exceeded",
            dropped = formatted.dropped,
            "memory recall skipped"
        );
        return None;
    };
    for filename in &formatted.injected {
        state.shown.insert(filename.clone());
    }
    let chars = block.chars().count();
    if formatted.dropped > 0 {
        info!(
            target: "aion_agent",
            dropped_budget = formatted.dropped,
            "memory recall dropped entries over the character budget"
        );
    }
    info!(
        target: "aion_agent",
        candidates = candidate_set.candidates.len(),
        selected = selected.len(),
        injected = formatted.injected.len(),
        known_filtered,
        chars,
        duration_ms,
        model,
        "memory recall completed"
    );
    Some(block)
}

#[cfg(test)]
#[path = "memory_recall_test.rs"]
mod memory_recall_test;
