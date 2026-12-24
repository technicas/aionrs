//! Autocompact: context-threshold-triggered LLM summarization.
//!
//! When the best-known context size exceeds the configured threshold, this module
//! calls the LLM to produce a structured summary of the conversation,
//! then replaces the full history with a compact boundary marker and the
//! summary.  A circuit breaker prevents runaway retries.

use aion_config::compact::CompactConfig;
use aion_providers::{LlmProvider, ProviderError};
use aion_types::compact::{CompactMetadata, CompactTrigger};
use aion_types::llm::{LlmEvent, LlmRequest, ThinkingConfig};
use aion_types::message::{ContentBlock, Message, Role, TokenUsage};
use tokio::sync::mpsc;

use super::prompt::{
    COMPACT_MAX_OUTPUT_TOKENS, COMPACT_SYSTEM_PROMPT, build_compact_prompt, build_compact_quality_retry_prompt,
    build_summary_content, format_compact_summary,
};
use super::state::CompactState;

/// Maximum number of prompt-too-long retries.
const MAX_PTL_RETRIES: u32 = 2;

/// Minimum substantive summary length in characters (whitespace excluded).
pub(crate) const MIN_SUMMARY_CHARS: usize = 6;

/// Relative minimum: one summary character per this many summarized history
/// characters (0.1%).
const SUMMARY_HISTORY_RATIO_DIVISOR: usize = 1000;

/// Upper bound on the relative minimum so very large histories do not demand
/// unreasonably large summaries.
const MAX_RELATIVE_MIN_SUMMARY_CHARS: usize = 200;

/// A summary with at most this many distinct non-whitespace characters is
/// considered repetitive at or above [`MIN_SUMMARY_CHARS`].
const REPETITIVE_MAX_UNIQUE_CHARS_SHORT: usize = 3;

/// A long summary with at most this many distinct non-whitespace characters is
/// considered repetitive.
const REPETITIVE_MIN_CHARS_FOR_UNIQUE_CAP: usize = 40;
const REPETITIVE_MAX_UNIQUE_CHARS_LONG: usize = 5;

/// Repeated-line check: at least this many non-empty lines, and fewer than half
/// of them distinct.
const REPETITIVE_MIN_LINES: usize = 6;

/// Single-character-line check: at least this many non-empty lines, with at
/// least half of them exactly one character long.
const DEGENERATE_MIN_LINES: usize = 5;

/// Periodic repetition check (`abcabc...` or a repeated sentence): minimum
/// length and minimum repetitions of the repeating block.
const REPEATED_PERIOD_MIN_CHARS: usize = 12;
const REPEATED_PERIOD_MIN_REPEATS: usize = 3;

/// Content prefix for the compact boundary marker message.
pub const BOUNDARY_PREFIX: &str = "[Conversation compacted]";

// ── Public types ────────────────────────────────────────────────────────────

/// Result of a successful autocompact operation.
#[derive(Debug, Clone)]
pub struct CompactResult {
    /// Post-compact messages that replace the original conversation.
    /// Contains a boundary marker and a summary message.
    pub messages: Vec<Message>,
    /// How many original messages were summarized.
    pub messages_summarized: usize,
    /// Best-known context token count before compaction.
    pub pre_compact_tokens: u64,
}

/// Errors specific to autocompact.
#[derive(Debug, thiserror::Error)]
pub enum CompactError {
    #[error("LLM provider error: {0}")]
    Provider(#[from] ProviderError),
    #[error("Prompt too long after {attempts} retries")]
    PromptTooLong { attempts: u32 },
    #[error("Empty response from LLM")]
    EmptyResponse,
    #[error("Stream error: {0}")]
    StreamError(String),
    #[error("Circuit breaker tripped after {failures} consecutive failures")]
    CircuitBroken { failures: u32 },
    #[error("Summary rejected by quality check: {reason}")]
    LowQualitySummary { reason: &'static str },
}

/// Why a generated summary failed the quality check.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SummaryRejection {
    TooShort { chars: usize, min_chars: usize },
    Repetitive,
    Degenerate,
}

impl SummaryRejection {
    pub(crate) fn code(self) -> &'static str {
        match self {
            Self::TooShort { .. } => "too_short",
            Self::Repetitive => "repetitive",
            Self::Degenerate => "degenerate",
        }
    }
}

// ── Trigger check ───────────────────────────────────────────────────────────

/// Check if autocompact should trigger based on the best-known context size.
///
/// When `autocompact_threshold_pct` is set, threshold = context_window * pct / 100.
/// Otherwise falls back to: `threshold = context_window - output_reserve - autocompact_buffer`
pub fn should_autocompact(context_tokens: u64, config: &CompactConfig) -> bool {
    if !config.enabled {
        return false;
    }
    let threshold = if let Some(pct) = config.autocompact_threshold_pct {
        config.context_window * pct as usize / 100
    } else {
        let effective_window = config.context_window.saturating_sub(config.output_reserve);
        effective_window.saturating_sub(config.autocompact_buffer)
    };
    context_tokens as usize >= threshold
}

// ── Core autocompact ────────────────────────────────────────────────────────

/// Execute autocompact: call LLM to summarize the conversation.
///
/// 1. Build a summary prompt and send conversation + prompt to the LLM.
/// 2. If the prompt is too long, truncate oldest 20% messages and retry
///    (up to [`MAX_PTL_RETRIES`] times).
/// 3. Parse the `<summary>` from the response.
/// 4. Return a [`CompactResult`] with boundary marker + summary messages.
///
/// On failure, increments `state.consecutive_failures`.
/// On success, resets the failure counter.
pub async fn autocompact(
    provider: &dyn LlmProvider,
    messages: &[Message],
    model: &str,
    config: &CompactConfig,
    state: &mut CompactState,
) -> Result<CompactResult, CompactError> {
    // Circuit breaker check
    if state.is_circuit_broken(config) {
        return Err(CompactError::CircuitBroken {
            failures: state.consecutive_failures,
        });
    }

    let pre_compact_tokens = state.last_input_tokens;
    let messages_summarized = messages.len();
    let history_chars = history_char_count(messages);

    // Build messages for the compact LLM call: conversation + summary prompt
    let prompt = build_compact_prompt();
    let mut conv_messages = messages.to_vec();
    conv_messages.push(Message::new(Role::User, vec![ContentBlock::Text { text: prompt }]));

    let formatted = match summarize_conversation(
        provider,
        model,
        &mut conv_messages,
        history_chars,
        PtlTruncation::DropOldest,
    )
    .await
    {
        Ok(formatted) => formatted,
        Err(error) => {
            state.record_failure();
            return Err(error);
        }
    };

    state.record_success();
    Ok(build_compact_result(
        formatted,
        CompactTrigger::Auto,
        messages_summarized,
        pre_compact_tokens,
        false,
    ))
}

/// Execute autocompact using the auto-maintained session notes plus the
/// recent conversation tail as the summary input instead of the full history.
///
/// Failures deliberately do NOT touch `state.consecutive_failures`: the caller
/// logs and falls back to the full-history [`autocompact`] path, which keeps
/// the existing circuit-breaker behavior.
pub(crate) async fn autocompact_with_notes(
    provider: &dyn LlmProvider,
    notes: &str,
    tail: &[Message],
    all_messages: &[Message],
    model: &str,
    config: &CompactConfig,
    state: &mut CompactState,
) -> Result<CompactResult, CompactError> {
    if state.is_circuit_broken(config) {
        return Err(CompactError::CircuitBroken {
            failures: state.consecutive_failures,
        });
    }

    let pre_compact_tokens = state.last_input_tokens;
    let messages_summarized = all_messages.len();
    let history_chars = history_char_count(all_messages);

    let notes_message = format!(
        "Session notes covering the earlier part of this conversation (auto-maintained, may be incomplete — the verbatim tail follows):\n\n{notes}\n\n---\nRecent conversation tail:"
    );
    let mut conv_messages = Vec::with_capacity(tail.len() + 2);
    conv_messages.push(Message::new(
        Role::User,
        vec![ContentBlock::Text { text: notes_message }],
    ));
    conv_messages.extend_from_slice(tail);
    conv_messages.push(Message::new(
        Role::User,
        vec![ContentBlock::Text {
            text: build_compact_prompt(),
        }],
    ));

    let formatted = summarize_conversation(
        provider,
        model,
        &mut conv_messages,
        history_chars,
        PtlTruncation::KeepLeadingNotes,
    )
    .await?;
    state.record_success();
    Ok(build_compact_result(
        formatted,
        CompactTrigger::Auto,
        messages_summarized,
        pre_compact_tokens,
        true,
    ))
}

/// Short machine-readable reason for a compact failure (for logs).
pub(crate) fn compact_failure_reason(error: &CompactError) -> &'static str {
    match error {
        CompactError::Provider(_) => "provider_error",
        CompactError::PromptTooLong { .. } => "prompt_too_long",
        CompactError::EmptyResponse => "empty_response",
        CompactError::StreamError(_) => "stream_error",
        CompactError::CircuitBroken { .. } => "circuit_broken",
        CompactError::LowQualitySummary { .. } => "quality_check",
    }
}

/// How a prompt-too-long retry shrinks the conversation part of the request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PtlTruncation {
    /// Drop the oldest ~20% of the conversation (full-history path).
    DropOldest,
    /// Keep the leading session-notes message and drop the oldest ~20% of the
    /// tail messages only, so a retried notes-path request still carries the
    /// notes it reports as `notes_used = true`. When the tail cannot shrink
    /// further the request gives up with `PromptTooLong`, letting the caller
    /// fall back to the full-history path (`notes_used = false`).
    KeepLeadingNotes,
}

/// Send the summary request, validate the reply, and retry once on a quality
/// rejection. Does not touch [`CompactState`] counters.
async fn summarize_conversation(
    provider: &dyn LlmProvider,
    model: &str,
    conv_messages: &mut Vec<Message>,
    history_chars: usize,
    truncation: PtlTruncation,
) -> Result<String, CompactError> {
    let mut quality_retried = false;
    loop {
        let summary_text = request_summary(provider, model, conv_messages, truncation).await?;
        if summary_text.trim().is_empty() {
            return Err(CompactError::EmptyResponse);
        }
        let formatted = format_compact_summary(&summary_text);
        match validate_summary_quality(&formatted, history_chars) {
            Ok(()) => return Ok(formatted),
            Err(rejection) if !quality_retried => {
                tracing::warn!(
                    target: "aion_agent",
                    reason = rejection.code(),
                    "autocompact summary rejected by quality check; retrying once"
                );
                let retry_prompt = build_compact_quality_retry_prompt(rejection.code());
                if let Some(last) = conv_messages.last_mut() {
                    *last = Message::new(Role::User, vec![ContentBlock::Text { text: retry_prompt }]);
                } else {
                    conv_messages.push(Message::new(
                        Role::User,
                        vec![ContentBlock::Text { text: retry_prompt }],
                    ));
                }
                quality_retried = true;
            }
            Err(rejection) => {
                tracing::warn!(
                    target: "aion_agent",
                    reason = rejection.code(),
                    "autocompact summary rejected by quality check after retry; keeping original history"
                );
                return Err(CompactError::LowQualitySummary {
                    reason: rejection.code(),
                });
            }
        }
    }
}

fn build_compact_result(
    formatted: String,
    trigger: CompactTrigger,
    messages_summarized: usize,
    pre_compact_tokens: u64,
    notes_used: bool,
) -> CompactResult {
    let summary_content = build_summary_content(&formatted, true);

    let metadata = CompactMetadata {
        trigger,
        pre_compact_tokens,
        messages_summarized,
        notes_used,
    };

    let boundary_text = format!(
        "{BOUNDARY_PREFIX}\n{}",
        serde_json::to_string(&metadata).expect("CompactMetadata serialization cannot fail")
    );

    let boundary_msg = Message::new(Role::User, vec![ContentBlock::Text { text: boundary_text }]);

    let summary_msg = Message::new(Role::User, vec![ContentBlock::Text { text: summary_content }]);

    CompactResult {
        messages: vec![boundary_msg, summary_msg],
        messages_summarized,
        pre_compact_tokens,
    }
}

// ── Helpers ─────────────────────────────────────────────────────────────────

/// Send the compact request (with prompt-too-long truncation retries) and
/// return the raw summary text.
async fn request_summary(
    provider: &dyn LlmProvider,
    model: &str,
    conv_messages: &mut Vec<Message>,
    truncation: PtlTruncation,
) -> Result<String, CompactError> {
    let mut ptl_attempts = 0u32;

    loop {
        let request = LlmRequest {
            model: model.to_string(),
            system: COMPACT_SYSTEM_PROMPT.to_string(),
            messages: conv_messages.clone(),
            tools: vec![],
            max_tokens: Some(COMPACT_MAX_OUTPUT_TOKENS),
            thinking: Some(ThinkingConfig::Disabled),
            reasoning_effort: None,
        };

        match provider.stream(&request).await {
            Ok(rx) => match collect_stream_text(rx).await {
                Ok((text, _usage)) => return Ok(text),
                Err(e) => return Err(e),
            },
            Err(ProviderError::PromptTooLong(_)) if ptl_attempts < MAX_PTL_RETRIES => {
                ptl_attempts += 1;
                // Remove the summary prompt (last msg), truncate, re-add prompt.
                // Preserve the exact trailing prompt so a quality-retry
                // instruction survives prompt-too-long truncation.
                let prompt_text = conv_messages
                    .last()
                    .and_then(|message| {
                        message.content.iter().find_map(|block| match block {
                            ContentBlock::Text { text } => Some(text.clone()),
                            _ => None,
                        })
                    })
                    .unwrap_or_else(build_compact_prompt);
                let conversation_part = &conv_messages[..conv_messages.len() - 1];
                let truncated = match truncation {
                    PtlTruncation::DropOldest => truncate_for_retry(conversation_part),
                    PtlTruncation::KeepLeadingNotes => {
                        let Some((notes_message, tail)) = conversation_part.split_first() else {
                            return Err(CompactError::PromptTooLong { attempts: ptl_attempts });
                        };
                        truncate_tail_for_retry(tail).map(|mut tail| {
                            let mut result = Vec::with_capacity(tail.len() + 1);
                            result.push(notes_message.clone());
                            result.append(&mut tail);
                            result
                        })
                    }
                };
                match truncated {
                    Some(mut truncated) => {
                        truncated.push(Message::new(Role::User, vec![ContentBlock::Text { text: prompt_text }]));
                        *conv_messages = truncated;
                    }
                    None => {
                        return Err(CompactError::PromptTooLong { attempts: ptl_attempts });
                    }
                }
            }
            Err(ProviderError::PromptTooLong(_)) => {
                return Err(CompactError::PromptTooLong { attempts: ptl_attempts });
            }
            Err(e) => return Err(CompactError::Provider(e)),
        }
    }
}

/// Heuristic quality check for a generated summary.
///
/// Rejects summaries that are too short (absolute floor and 0.1% of the
/// summarized history, capped), mostly one-character lines, repetitive lines,
/// or low-diversity / periodically repeated content. A normal concise summary
/// passes even when it is much shorter than the summarized history.
pub(crate) fn validate_summary_quality(summary: &str, history_chars: usize) -> Result<(), SummaryRejection> {
    let substantive = summary.strip_prefix("Summary:\n").unwrap_or(summary).trim();
    let non_ws: Vec<char> = substantive.chars().filter(|ch| !ch.is_whitespace()).collect();
    let chars = non_ws.len();
    let relative_min = (history_chars / SUMMARY_HISTORY_RATIO_DIVISOR).min(MAX_RELATIVE_MIN_SUMMARY_CHARS);
    let min_chars = MIN_SUMMARY_CHARS.max(relative_min);
    if chars < min_chars {
        return Err(SummaryRejection::TooShort { chars, min_chars });
    }

    let lines: Vec<&str> = substantive
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect();
    let single_char_lines = lines.iter().filter(|line| line.chars().count() == 1).count();
    if lines.len() >= DEGENERATE_MIN_LINES && single_char_lines * 2 >= lines.len() {
        return Err(SummaryRejection::Degenerate);
    }
    if lines.len() >= REPETITIVE_MIN_LINES {
        let unique_lines: std::collections::HashSet<&str> = lines.iter().copied().collect();
        if unique_lines.len() * 2 < lines.len() {
            return Err(SummaryRejection::Repetitive);
        }
    }

    let unique_chars: std::collections::HashSet<char> = non_ws.iter().copied().collect();
    let unique = unique_chars.len();
    if chars >= MIN_SUMMARY_CHARS && unique <= REPETITIVE_MAX_UNIQUE_CHARS_SHORT {
        return Err(SummaryRejection::Repetitive);
    }
    if chars >= REPETITIVE_MIN_CHARS_FOR_UNIQUE_CAP && unique <= REPETITIVE_MAX_UNIQUE_CHARS_LONG {
        return Err(SummaryRejection::Repetitive);
    }
    if is_periodically_repeated(&non_ws) {
        return Err(SummaryRejection::Repetitive);
    }
    Ok(())
}

fn is_periodically_repeated(chars: &[char]) -> bool {
    if chars.len() < REPEATED_PERIOD_MIN_CHARS {
        return false;
    }
    let max_period = chars.len() / REPEATED_PERIOD_MIN_REPEATS;
    for period in 1..=max_period {
        if chars.iter().enumerate().all(|(index, ch)| *ch == chars[index % period]) {
            return true;
        }
    }
    false
}

/// Count characters in the summarized history used for the relative length
/// floor.
fn history_char_count(messages: &[Message]) -> usize {
    messages
        .iter()
        .flat_map(|message| message.content.iter())
        .map(|block| match block {
            ContentBlock::Text { text } => text.chars().count(),
            ContentBlock::ToolResult { content, .. } => content.chars().count(),
            ContentBlock::Thinking { thinking, .. } => thinking.chars().count(),
            _ => 0,
        })
        .sum()
}

/// Collect all text from a streaming LLM response.
async fn collect_stream_text(mut rx: mpsc::Receiver<LlmEvent>) -> Result<(String, TokenUsage), CompactError> {
    let mut text = String::new();

    while let Some(event) = rx.recv().await {
        match event {
            LlmEvent::TextDelta(delta) => text.push_str(&delta),
            LlmEvent::Done { usage, .. } => return Ok((text, usage)),
            LlmEvent::Error(e) => return Err(CompactError::StreamError(e)),
            // Ignore thinking deltas and tool calls (shouldn't happen in compact)
            _ => {}
        }
    }

    // Channel closed without a Done event
    Err(CompactError::EmptyResponse)
}

/// Truncate the oldest ~20% of messages for PTL retry.
///
/// Returns `None` if there are too few messages to truncate meaningfully.
fn truncate_for_retry(messages: &[Message]) -> Option<Vec<Message>> {
    if messages.len() < 2 {
        return None;
    }

    let drop_count = (messages.len() / 5).max(1);
    if drop_count >= messages.len() {
        return None;
    }

    let remaining = &messages[drop_count..];
    let mut result = Vec::with_capacity(remaining.len() + 1);

    // Ensure the first message is User role for API compatibility
    if remaining.first().map(|m| m.role) != Some(Role::User) {
        result.push(Message::new(
            Role::User,
            vec![ContentBlock::Text {
                text: "[earlier conversation truncated for compaction retry]".to_string(),
            }],
        ));
    }

    result.extend_from_slice(remaining);
    Some(result)
}

/// Truncate the oldest ~20% of the tail messages for a notes-path PTL retry.
///
/// The leading notes message is never part of `tail` and therefore never
/// dropped. Returns `None` when the tail cannot be shrunk further, so the
/// caller gives up on the notes path and falls back to full-history
/// compaction.
fn truncate_tail_for_retry(tail: &[Message]) -> Option<Vec<Message>> {
    if tail.len() < 2 {
        return None;
    }

    let drop_count = (tail.len() / 5).max(1);
    if drop_count >= tail.len() {
        return None;
    }

    Some(tail[drop_count..].to_vec())
}

/// Check if a message is a compact boundary marker.
pub fn is_compact_boundary(message: &Message) -> bool {
    message.content.iter().any(|block| {
        if let ContentBlock::Text { text } = block {
            text.starts_with(BOUNDARY_PREFIX)
        } else {
            false
        }
    })
}

/// Extract [`CompactMetadata`] from a boundary marker message.
pub fn extract_compact_metadata(message: &Message) -> Option<CompactMetadata> {
    for block in &message.content {
        if let ContentBlock::Text { text } = block
            && let Some(json_str) = text.strip_prefix(BOUNDARY_PREFIX)
        {
            let json_str = json_str.trim_start_matches('\n');
            return serde_json::from_str(json_str).ok();
        }
    }
    None
}

#[cfg(test)]
#[path = "auto_test.rs"]
mod auto_test;
