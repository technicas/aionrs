use super::*;

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use aion_providers::{LlmProvider, ProviderError};
    use aion_types::llm::{LlmEvent, LlmRequest};
    use aion_types::message::{ContentBlock, Message, Role, StopReason, TokenUsage};
    use tokio::sync::mpsc;

    use super::*;
    use crate::commands::{CommandContext, CommandRegistry};
    use crate::compact::state::CompactState;
    use crate::context_usage::{ContextState, PromptUsage};
    use crate::output::null_sink::NullSink;

    struct NullProvider;
    #[async_trait::async_trait]
    impl LlmProvider for NullProvider {
        async fn stream(&self, _: &LlmRequest) -> Result<tokio::sync::mpsc::Receiver<LlmEvent>, ProviderError> {
            let (_tx, rx) = tokio::sync::mpsc::channel(1);
            Ok(rx)
        }
    }

    struct SuccessfulProvider;

    #[async_trait::async_trait]
    impl LlmProvider for SuccessfulProvider {
        async fn stream(&self, _: &LlmRequest) -> Result<mpsc::Receiver<LlmEvent>, ProviderError> {
            let (tx, rx) = mpsc::channel(4);
            tx.send(LlmEvent::TextDelta("<summary>manual summary</summary>".into()))
                .await
                .unwrap();
            tx.send(LlmEvent::Done {
                stop_reason: StopReason::EndTurn,
                usage: TokenUsage::default(),
            })
            .await
            .unwrap();
            Ok(rx)
        }
    }

    #[derive(Default)]
    struct InfoRecordingSink {
        infos: std::sync::Mutex<Vec<String>>,
    }

    impl crate::output::OutputSink for InfoRecordingSink {
        fn emit_text_delta(&self, _: &str, _: &str) {}
        fn emit_thinking(&self, _: &str, _: &str) {}
        fn emit_tool_call(&self, _: &str, _: &str, _: &str) {}
        fn emit_tool_result(&self, _: &str, _: &str, _: bool, _: &str) {}
        fn emit_stream_start(&self, _: &str) {}
        fn emit_stream_end(&self, _: &str, _: usize, _: u64, _: u64, _: u64, _: u64) {}
        fn emit_error(&self, _: &str) {}
        fn emit_info(&self, msg: &str) {
            self.infos.lock().unwrap().push(msg.to_string());
        }
    }

    fn request_first_text(request: &LlmRequest) -> String {
        request
            .messages
            .first()
            .map(|message| {
                message
                    .content
                    .iter()
                    .filter_map(|block| match block {
                        ContentBlock::Text { text } => Some(text.as_str()),
                        _ => None,
                    })
                    .collect::<Vec<_>>()
                    .join("")
            })
            .unwrap_or_default()
    }

    /// Replies prompt-too-long to notes-path summary requests and a good
    /// summary to any other request (the full-history fallback).
    struct NotesPathPtlProvider {
        requests: std::sync::Mutex<Vec<LlmRequest>>,
    }

    const FULL_HISTORY_SUMMARY: &str = "Primary request: test session notes compaction fallback. \
        Key details: the notes path hit prompt-too-long and compaction fell back to the full history summary input. \
        Pending work: none.";

    #[async_trait::async_trait]
    impl LlmProvider for NotesPathPtlProvider {
        async fn stream(&self, request: &LlmRequest) -> Result<mpsc::Receiver<LlmEvent>, ProviderError> {
            self.requests.lock().unwrap().push(request.clone());
            if request_first_text(request).starts_with("Session notes covering") {
                return Err(ProviderError::PromptTooLong("scripted notes path too long".to_string()));
            }
            let (tx, rx) = mpsc::channel(4);
            tx.send(LlmEvent::TextDelta(format!(
                "<summary>{FULL_HISTORY_SUMMARY}</summary>"
            )))
            .await
            .unwrap();
            tx.send(LlmEvent::Done {
                stop_reason: StopReason::EndTurn,
                usage: TokenUsage::default(),
            })
            .await
            .unwrap();
            Ok(rx)
        }
    }

    #[tokio::test]
    async fn compact_notes_path_ptl_exhaustion_falls_back_to_full_history() {
        let ptl_provider = Arc::new(NotesPathPtlProvider {
            requests: std::sync::Mutex::new(Vec::new()),
        });
        let provider: Arc<dyn LlmProvider> = ptl_provider.clone();
        let registry = CommandRegistry::new();
        let output = InfoRecordingSink::default();
        let long_notes = format!(
            "## Task\nSESSION_NOTES_MARKER keep working on the long implementation task\n## Progress\nseveral tool calls done; the work is progressing steadily and the remaining steps are tracked below\n## Decisions\nkeep the notes concise and accurate; preserve the marker text for verification\n## Files\nnone changed in this test run; the summary should mention the verified progress and pending work\n## Open items\nnone; the task is on track. {}",
            "extra notes context ".repeat(8)
        );
        // Each message is 18 chars -> 5 estimated tokens; keep_recent_tokens=6
        // makes the tail two messages so the notes path trims once then gives up.
        let mut messages: Vec<Message> = (0..6)
            .map(|index| {
                Message::new(
                    if index % 2 == 0 { Role::User } else { Role::Assistant },
                    vec![ContentBlock::Text {
                        text: format!("FULL_HISTORY_MSG_{index}"),
                    }],
                )
            })
            .collect();
        let mut state = CompactState::new();
        let mut context_state = ContextState::default();
        let prompt_usage = PromptUsage::default();
        let context_tools = Vec::new();
        let config = aion_config::compact::CompactConfig::default();
        let session_memory_config = aion_config::session_memory::SessionMemoryConfig {
            enabled: true,
            compact_keep_recent_tokens: 6,
            compact_keep_recent_max_tokens: 200,
            min_keep_text_messages: 1,
            ..Default::default()
        };
        let session_notes = Some(crate::session_memory::SessionNotes {
            notes: long_notes,
            covered_through: 0,
        });
        let mut ctx = CommandContext {
            messages: &mut messages,
            compact_state: &mut state,
            compact_config: &config,
            provider: Arc::clone(&provider),
            model: "test-model",
            output: &output,
            registry: &registry,
            context_state: &mut context_state,
            prompt_usage: &prompt_usage,
            context_tools: &context_tools,
            dynamic_system_tokens: 0,
            session_memory_config: &session_memory_config,
            session_notes,
        };

        let result = CompactCommand.execute(&mut ctx, "").await.unwrap();
        assert_eq!(result, CommandResult::ContextChanged);
        assert_eq!(ctx.messages.len(), 2);

        let requests = ptl_provider.requests.lock().unwrap().clone();
        let notes_requests: Vec<&LlmRequest> = requests
            .iter()
            .filter(|request| request_first_text(request).starts_with("Session notes covering"))
            .collect();
        let full_requests: Vec<&LlmRequest> = requests
            .iter()
            .filter(|request| !request_first_text(request).starts_with("Session notes covering"))
            .collect();
        assert_eq!(
            notes_requests.len(),
            2,
            "initial notes request plus one tail-trim retry"
        );
        assert_eq!(full_requests.len(), 1, "fallback full-history request");
        for request in &notes_requests {
            assert!(
                request_first_text(request).contains("SESSION_NOTES_MARKER"),
                "notes must never be dropped on the notes path"
            );
        }
        assert!(
            request_first_text(full_requests[0]).contains("FULL_HISTORY_MSG_0"),
            "fallback must send the full history"
        );

        let metadata = ctx
            .messages
            .first()
            .and_then(auto::extract_compact_metadata)
            .expect("metadata");
        assert!(
            !metadata.notes_used,
            "a full-history fallback summary must record notes_used=false"
        );
        let infos = output.infos.lock().unwrap();
        assert!(
            infos
                .iter()
                .any(|msg| msg.contains("Context compacted:") && !msg.contains("(session notes)")),
            "expected full-history compaction info without the notes suffix, got {infos:?}"
        );
    }

    #[tokio::test]
    async fn compact_already_compact_guard() {
        let provider: Arc<dyn LlmProvider> = Arc::new(NullProvider);
        let registry = CommandRegistry::new();
        let output = NullSink;
        let mut messages = vec![Message::new(Role::User, vec![ContentBlock::Text { text: "hi".into() }])];
        let mut state = CompactState::new();
        let mut context_state = ContextState::default();
        let prompt_usage = PromptUsage::default();
        let context_tools = Vec::new();
        let config = aion_config::compact::CompactConfig::default();

        let session_memory_config = aion_config::session_memory::SessionMemoryConfig::default();
        let mut ctx = CommandContext {
            messages: &mut messages,
            compact_state: &mut state,
            compact_config: &config,
            provider,
            model: "test-model",
            output: &output,
            registry: &registry,
            context_state: &mut context_state,
            prompt_usage: &prompt_usage,
            context_tools: &context_tools,
            dynamic_system_tokens: 0,
            session_memory_config: &session_memory_config,
            session_notes: None,
        };

        let cmd = CompactCommand;
        let result = cmd.execute(&mut ctx, "").await.unwrap();
        assert_eq!(result, CommandResult::Continue);
        assert_eq!(ctx.messages.len(), 1);
    }

    #[tokio::test]
    async fn compact_resets_circuit_breaker() {
        let provider: Arc<dyn LlmProvider> = Arc::new(NullProvider);
        let registry = CommandRegistry::new();
        let output = NullSink;
        let mut messages: Vec<Message> = (0..10)
            .map(|i| {
                let role = if i % 2 == 0 { Role::User } else { Role::Assistant };
                Message::new(
                    role,
                    vec![ContentBlock::Text {
                        text: format!("msg-{i}"),
                    }],
                )
            })
            .collect();
        let mut state = CompactState::new();
        state.consecutive_failures = 5;
        let mut context_state = ContextState::default();
        let prompt_usage = PromptUsage::default();
        let context_tools = Vec::new();
        let config = aion_config::compact::CompactConfig::default();

        let session_memory_config = aion_config::session_memory::SessionMemoryConfig::default();
        let mut ctx = CommandContext {
            messages: &mut messages,
            compact_state: &mut state,
            compact_config: &config,
            provider,
            model: "test-model",
            output: &output,
            registry: &registry,
            context_state: &mut context_state,
            prompt_usage: &prompt_usage,
            context_tools: &context_tools,
            dynamic_system_tokens: 0,
            session_memory_config: &session_memory_config,
            session_notes: None,
        };

        let cmd = CompactCommand;
        let _ = cmd.execute(&mut ctx, "").await;
        // Circuit breaker was reset to 0 before the call, then failure increments it
        assert!(ctx.compact_state.consecutive_failures <= 1);
    }

    #[tokio::test]
    async fn successful_manual_compact_increments_count_and_requests_persistence() {
        let provider: Arc<dyn LlmProvider> = Arc::new(SuccessfulProvider);
        let registry = CommandRegistry::new();
        let output = NullSink;
        let mut messages: Vec<Message> = (0..6)
            .map(|index| {
                Message::new(
                    if index % 2 == 0 { Role::User } else { Role::Assistant },
                    vec![ContentBlock::Text {
                        text: format!("message-{index}"),
                    }],
                )
            })
            .collect();
        let mut state = CompactState::new();
        state.last_input_tokens = 50_000;
        let mut context_state = ContextState {
            context_usage: 50_000,
            ..ContextState::default()
        };
        let prompt_usage = PromptUsage::default();
        let context_tools = Vec::new();
        let config = aion_config::compact::CompactConfig::default();
        let session_memory_config = aion_config::session_memory::SessionMemoryConfig::default();
        let mut ctx = CommandContext {
            messages: &mut messages,
            compact_state: &mut state,
            compact_config: &config,
            provider,
            model: "test-model",
            output: &output,
            registry: &registry,
            context_state: &mut context_state,
            prompt_usage: &prompt_usage,
            context_tools: &context_tools,
            dynamic_system_tokens: 0,
            session_memory_config: &session_memory_config,
            session_notes: None,
        };

        let result = CompactCommand.execute(&mut ctx, "").await.unwrap();

        assert_eq!(result, CommandResult::ContextChanged);
        assert_eq!(ctx.context_state.compact_count, 1);
        assert_eq!(ctx.messages.len(), 2);
    }
}
