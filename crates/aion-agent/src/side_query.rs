//! Shared lightweight side-query helper.
//!
//! Used by features that issue one standalone provider request without
//! conversation history, tools, output events or usage accounting (memory
//! recall, session-memory extraction). The caller builds the [`LlmRequest`];
//! this helper handles streaming, the timeout, cooperative cancellation and
//! the `EndTurn`-only contract.

use std::time::Duration;

use aion_providers::provider::LlmProvider;
use aion_types::llm::{LlmEvent, LlmRequest};
use aion_types::message::StopReason;
use tokio::sync::mpsc::Receiver;

use crate::cancel::CancelFlag;

/// Why a side-query did not produce a usable text reply.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SideQueryError {
    /// The request or stream did not finish within the timeout.
    Timeout,
    /// Provider creation or stream error.
    ApiError,
    /// The stream ended without a clean `EndTurn` (tool call, MaxTokens, missing Done).
    NonEndTurn,
    /// The shared cancellation flag fired before or during the request.
    Cancelled,
}

enum StreamStop {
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

async fn consume_stream(
    provider: &dyn LlmProvider,
    request: &LlmRequest,
    cancel: Option<&CancelFlag>,
) -> Result<String, StreamStop> {
    let mut rx: Receiver<LlmEvent> = tokio::select! {
        biased;
        _ = wait_cancel(cancel) => return Err(StreamStop::Cancelled),
        result = provider.stream(request) => match result {
            Ok(rx) => rx,
            Err(_) => return Err(StreamStop::ApiError),
        },
    };
    let mut text = String::new();
    let mut stop_reason: Option<StopReason> = None;
    let mut tool_calls = 0usize;
    loop {
        tokio::select! {
            biased;
            _ = wait_cancel(cancel) => return Err(StreamStop::Cancelled),
            event = rx.recv() => match event {
                Some(LlmEvent::TextDelta(delta)) => text.push_str(&delta),
                Some(LlmEvent::ThinkingDelta(_))
                | Some(LlmEvent::ThinkingSignature(_))
                | Some(LlmEvent::ProviderItem { .. }) => {}
                Some(LlmEvent::ToolUse { .. }) => tool_calls += 1,
                Some(LlmEvent::Done { stop_reason: reason, .. }) => stop_reason = Some(reason),
                Some(LlmEvent::Error(_)) => return Err(StreamStop::ApiError),
                None => break,
            },
        }
    }
    if tool_calls > 0 || stop_reason != Some(StopReason::EndTurn) {
        return Err(StreamStop::NonEndTurn);
    }
    Ok(text)
}

/// Run one standalone side-query and return the concatenated reply text.
///
/// No output events are emitted, no usage is recorded, and no retries occur.
/// Errors are mapped to [`SideQueryError`]; callers decide whether to degrade
/// silently, cool down, or fall back.
pub(crate) async fn run_side_query(
    provider: &dyn LlmProvider,
    request: &LlmRequest,
    timeout_ms: u64,
    cancel: Option<&CancelFlag>,
) -> Result<String, SideQueryError> {
    let timeout = Duration::from_millis(timeout_ms);
    match tokio::time::timeout(timeout, consume_stream(provider, request, cancel)).await {
        Err(_) => Err(SideQueryError::Timeout),
        Ok(Err(StreamStop::Cancelled)) => Err(SideQueryError::Cancelled),
        Ok(Err(StreamStop::ApiError)) => Err(SideQueryError::ApiError),
        Ok(Err(StreamStop::NonEndTurn)) => Err(SideQueryError::NonEndTurn),
        Ok(Ok(text)) => Ok(text),
    }
}
