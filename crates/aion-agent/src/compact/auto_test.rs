use super::*;

#[cfg(test)]
mod tests {
    use super::*;
    use aion_types::compact::CompactTrigger;

    fn default_config() -> CompactConfig {
        CompactConfig::default()
    }

    // ── should_autocompact (TC-2.4-01..03, TC-2.4-14) ──────────────────

    #[test]
    fn above_threshold_triggers() {
        // threshold = 200k - 20k - 13k = 167k
        let config = default_config();
        assert!(should_autocompact(170_000, &config));
    }

    #[test]
    fn below_threshold_does_not_trigger() {
        let config = default_config();
        assert!(!should_autocompact(160_000, &config));
    }

    #[test]
    fn at_exact_threshold_triggers() {
        let config = default_config();
        assert!(should_autocompact(167_000, &config));
    }

    #[test]
    fn disabled_config_never_triggers() {
        let config = CompactConfig {
            enabled: false,
            ..default_config()
        };
        assert!(!should_autocompact(999_999, &config));
    }

    #[test]
    fn custom_config_threshold() {
        let config = CompactConfig {
            context_window: 100_000,
            output_reserve: 10_000,
            autocompact_buffer: 5_000,
            ..default_config()
        };
        // threshold = 100k - 10k - 5k = 85k
        assert!(!should_autocompact(80_000, &config));
        assert!(should_autocompact(85_000, &config));
        assert!(should_autocompact(90_000, &config));
    }

    #[test]
    fn zero_tokens_does_not_trigger() {
        let config = default_config();
        assert!(!should_autocompact(0, &config));
    }

    #[test]
    fn threshold_pct_overrides_default_calculation() {
        let config = CompactConfig {
            context_window: 200_000,
            autocompact_threshold_pct: Some(50),
            ..default_config()
        };
        // threshold = 200k * 50 / 100 = 100k
        assert!(!should_autocompact(99_999, &config));
        assert!(should_autocompact(100_000, &config));
        assert!(should_autocompact(150_000, &config));
    }

    #[test]
    fn threshold_pct_zero_triggers_immediately() {
        let config = CompactConfig {
            autocompact_threshold_pct: Some(0),
            ..default_config()
        };
        // threshold = 0, any non-negative triggers
        assert!(should_autocompact(0, &config));
        assert!(should_autocompact(1, &config));
    }

    #[test]
    fn threshold_pct_100_never_triggers() {
        let config = CompactConfig {
            context_window: 200_000,
            autocompact_threshold_pct: Some(100),
            ..default_config()
        };
        // threshold = 200k, provider never reports 200k input_tokens
        assert!(!should_autocompact(199_999, &config));
        assert!(should_autocompact(200_000, &config));
    }

    #[test]
    fn threshold_pct_none_uses_default_logic() {
        let config = CompactConfig {
            autocompact_threshold_pct: None,
            ..default_config()
        };
        // Same as default: threshold = 200k - 20k - 13k = 167k
        assert!(!should_autocompact(166_999, &config));
        assert!(should_autocompact(167_000, &config));
    }

    // ── truncate_for_retry ──────────────────────────────────────────────

    #[test]
    fn truncate_drops_20_percent() {
        let msgs: Vec<Message> = (0..10)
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

        let result = truncate_for_retry(&msgs).unwrap();
        // Drop 20% of 10 = 2 messages, remaining 8
        assert_eq!(result.len(), 8);
    }

    #[test]
    fn truncate_ensures_user_first() {
        let msgs: Vec<Message> = (0..5)
            .map(|i| {
                Message::new(
                    Role::Assistant,
                    vec![ContentBlock::Text {
                        text: format!("msg-{i}"),
                    }],
                )
            })
            .collect();

        let result = truncate_for_retry(&msgs).unwrap();
        assert_eq!(result[0].role, Role::User);
    }

    #[test]
    fn truncate_too_few_returns_none() {
        let msgs = vec![Message::new(
            Role::User,
            vec![ContentBlock::Text {
                text: "only one".to_string(),
            }],
        )];
        assert!(truncate_for_retry(&msgs).is_none());
    }

    #[test]
    fn truncate_empty_returns_none() {
        assert!(truncate_for_retry(&[]).is_none());
    }

    #[test]
    fn truncate_preserves_user_first_without_placeholder() {
        // First remaining message is already User — no placeholder needed
        let msgs: Vec<Message> = (0..10)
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

        let result = truncate_for_retry(&msgs).unwrap();
        // msgs[2] (User) should be first; no placeholder prepended
        assert_eq!(result.len(), 8);
        match &result[0].content[0] {
            ContentBlock::Text { text } => assert_eq!(text, "msg-2"),
            _ => panic!("expected Text"),
        }
    }

    // ── boundary detection / extraction ─────────────────────────────────

    #[test]
    fn detect_boundary_message() {
        let metadata = CompactMetadata {
            trigger: CompactTrigger::Auto,
            pre_compact_tokens: 150_000,
            messages_summarized: 42,
            notes_used: false,
        };
        let text = format!("{BOUNDARY_PREFIX}\n{}", serde_json::to_string(&metadata).unwrap());
        let msg = Message::new(Role::User, vec![ContentBlock::Text { text }]);
        assert!(is_compact_boundary(&msg));
    }

    #[test]
    fn non_boundary_message() {
        let msg = Message::new(
            Role::User,
            vec![ContentBlock::Text {
                text: "hello".to_string(),
            }],
        );
        assert!(!is_compact_boundary(&msg));
    }

    #[test]
    fn extract_metadata_from_boundary() {
        let metadata = CompactMetadata {
            trigger: CompactTrigger::Auto,
            pre_compact_tokens: 150_000,
            messages_summarized: 42,
            notes_used: false,
        };
        let text = format!("{BOUNDARY_PREFIX}\n{}", serde_json::to_string(&metadata).unwrap());
        let msg = Message::new(Role::User, vec![ContentBlock::Text { text }]);
        let extracted = extract_compact_metadata(&msg).unwrap();
        assert_eq!(extracted, metadata);
    }

    #[test]
    fn extract_metadata_from_non_boundary_returns_none() {
        let msg = Message::new(
            Role::User,
            vec![ContentBlock::Text {
                text: "not a boundary".to_string(),
            }],
        );
        assert!(extract_compact_metadata(&msg).is_none());
    }
    // ── Summary quality validation (REQ-020 plan B) ─────────────────────

    use std::collections::VecDeque;
    use std::sync::Mutex;

    use aion_types::message::StopReason;

    const GOOD_SUMMARY_BODY: &str = "Primary request: add summary quality validation for autocompact so degenerate model output is never persisted. \
Key details: the validator checks minimum length relative to the summarized history, repeated lines, low character diversity, and one-character lines. \
Files touched: crates/aion-agent/src/compact/auto.rs and crates/aion-agent/src/compact/prompt.rs. \
Pending work: run targeted tests, clippy, and formatting checks before committing the change.";

    struct ScriptedSummaryProvider {
        responses: Mutex<VecDeque<String>>,
        requests: Mutex<Vec<LlmRequest>>,
    }

    impl ScriptedSummaryProvider {
        fn new(responses: Vec<String>) -> Self {
            Self {
                responses: Mutex::new(responses.into()),
                requests: Mutex::new(Vec::new()),
            }
        }

        fn requests(&self) -> Vec<LlmRequest> {
            self.requests.lock().unwrap().clone()
        }
    }

    #[async_trait::async_trait]
    impl LlmProvider for ScriptedSummaryProvider {
        async fn stream(&self, request: &LlmRequest) -> Result<mpsc::Receiver<LlmEvent>, ProviderError> {
            self.requests.lock().unwrap().push(request.clone());
            let text = self
                .responses
                .lock()
                .unwrap()
                .pop_front()
                .unwrap_or_else(|| format!("<summary>{GOOD_SUMMARY_BODY}</summary>"));
            let (tx, rx) = mpsc::channel(4);
            tx.send(LlmEvent::TextDelta(text)).await.unwrap();
            tx.send(LlmEvent::Done {
                stop_reason: StopReason::EndTurn,
                usage: TokenUsage::default(),
            })
            .await
            .unwrap();
            Ok(rx)
        }
    }

    fn history_with_chars(total_chars: usize) -> Vec<Message> {
        let unit = "work record ";
        let repeat = (total_chars / unit.len()).max(1) + 1;
        let text: String = unit.repeat(repeat).chars().take(total_chars.max(1)).collect();
        vec![Message::new(Role::User, vec![ContentBlock::Text { text }])]
    }

    fn last_user_text(request: &LlmRequest) -> String {
        request
            .messages
            .iter()
            .rev()
            .find(|message| message.role == Role::User)
            .and_then(|message| {
                message.content.iter().find_map(|block| match block {
                    ContentBlock::Text { text } => Some(text.clone()),
                    _ => None,
                })
            })
            .unwrap_or_default()
    }

    #[test]
    fn quality_validator_accepts_normal_and_short_valid_summaries() {
        assert!(
            validate_summary_quality(GOOD_SUMMARY_BODY, 50_000).is_ok(),
            "normal detailed summary must pass"
        );
        assert!(
            validate_summary_quality("condensed context", 200).is_ok(),
            "short summary is valid when the history itself is short"
        );
        assert!(
            validate_summary_quality("manual summary", 54).is_ok(),
            "manual short summary must not be rejected"
        );
    }

    #[test]
    fn quality_validator_rejects_too_short_summaries() {
        assert_eq!(
            validate_summary_quality("x", 1_000),
            Err(SummaryRejection::TooShort {
                chars: 1,
                min_chars: MIN_SUMMARY_CHARS
            })
        );
        assert!(matches!(
            validate_summary_quality("short", 1_000),
            Err(SummaryRejection::TooShort { .. })
        ));
        let short = "Short summary only useful for tiny chats.";
        assert!(
            matches!(
                validate_summary_quality(short, 100_000),
                Err(SummaryRejection::TooShort { min_chars, .. }) if min_chars == 100
            ),
            "summary far shorter than 0.1% of a large history must be rejected"
        );
    }

    #[test]
    fn quality_validator_rejects_repetitive_summaries() {
        let repeated_lines = "This repeated line keeps appearing.\n".repeat(8);
        assert_eq!(
            validate_summary_quality(&repeated_lines, 500),
            Err(SummaryRejection::Repetitive)
        );
        assert_eq!(
            validate_summary_quality("xxxxxxxxxxxx", 500),
            Err(SummaryRejection::Repetitive)
        );
        assert_eq!(
            validate_summary_quality("abcdabcdabcdabcdabcdabcd", 500),
            Err(SummaryRejection::Repetitive)
        );
    }

    #[test]
    fn quality_validator_rejects_degenerate_single_character_lines() {
        let degenerate = "a\nb\nc\nd\ne\nThis sentence contains enough distinct words to pass the length check easily.";
        assert_eq!(
            validate_summary_quality(degenerate, 500),
            Err(SummaryRejection::Degenerate)
        );
    }

    #[tokio::test]
    async fn autocompact_normal_summary_makes_single_request() {
        let provider = ScriptedSummaryProvider::new(vec![format!("<summary>{GOOD_SUMMARY_BODY}</summary>")]);
        let messages = history_with_chars(400);
        let mut state = CompactState::new();
        let result = autocompact(
            &provider,
            &messages,
            "test-model",
            &CompactConfig::default(),
            &mut state,
        )
        .await
        .expect("normal summary should pass");
        assert_eq!(state.consecutive_failures, 0);
        assert_eq!(result.messages.len(), 2);
        let requests = provider.requests();
        assert_eq!(requests.len(), 1, "good summary must not retry");
        assert!(!last_user_text(&requests[0]).contains("QUALITY RETRY"));
    }

    #[tokio::test]
    async fn autocompact_retries_once_on_single_char_summary_and_accepts_retry() {
        let provider =
            ScriptedSummaryProvider::new(vec!["x".to_string(), format!("<summary>{GOOD_SUMMARY_BODY}</summary>")]);
        let messages = history_with_chars(400);
        let mut state = CompactState::new();
        let result = autocompact(
            &provider,
            &messages,
            "test-model",
            &CompactConfig::default(),
            &mut state,
        )
        .await
        .expect("retry with good summary should succeed");
        assert_eq!(state.consecutive_failures, 0);
        let summary_message = result.messages[1]
            .content
            .iter()
            .find_map(|block| match block {
                ContentBlock::Text { text } => Some(text.clone()),
                _ => None,
            })
            .expect("summary text");
        assert!(
            summary_message.contains("summary quality validation"),
            "{summary_message}"
        );

        let requests = provider.requests();
        assert_eq!(requests.len(), 2, "low-quality summary must trigger exactly one retry");
        assert_eq!(requests[0].model, requests[1].model);
        assert_eq!(requests[0].system, requests[1].system);
        let first_prompt = last_user_text(&requests[0]);
        let retry_prompt = last_user_text(&requests[1]);
        assert!(!first_prompt.contains("QUALITY RETRY"));
        assert!(retry_prompt.contains("QUALITY RETRY"), "{retry_prompt}");
        assert!(retry_prompt.contains("too_short"), "{retry_prompt}");
    }

    #[tokio::test]
    async fn autocompact_retries_once_on_repetitive_summary_and_accepts_retry() {
        let repetitive = "Repeated sentence that carries no new information.\n".repeat(8);
        let provider = ScriptedSummaryProvider::new(vec![
            format!("<summary>{repetitive}</summary>"),
            format!("<summary>{GOOD_SUMMARY_BODY}</summary>"),
        ]);
        let messages = history_with_chars(400);
        let mut state = CompactState::new();
        let result = autocompact(
            &provider,
            &messages,
            "test-model",
            &CompactConfig::default(),
            &mut state,
        )
        .await
        .expect("retry after repetitive summary should succeed");
        assert_eq!(state.consecutive_failures, 0);
        assert_eq!(result.messages.len(), 2);
        let retry_prompt = last_user_text(&provider.requests()[1]);
        assert!(retry_prompt.contains("repetitive"), "{retry_prompt}");
    }

    #[tokio::test]
    async fn autocompact_low_quality_after_retry_records_one_failure() {
        let provider = ScriptedSummaryProvider::new(vec!["x".to_string(), "y".to_string()]);
        let messages = history_with_chars(400);
        let mut state = CompactState::new();
        let err = autocompact(
            &provider,
            &messages,
            "test-model",
            &CompactConfig::default(),
            &mut state,
        )
        .await
        .expect_err("two low-quality summaries must fail compaction");
        assert!(
            matches!(err, CompactError::LowQualitySummary { reason: "too_short" }),
            "unexpected error: {err:?}"
        );
        assert_eq!(
            state.consecutive_failures, 1,
            "one autocompact attempt records one failure"
        );
        assert_eq!(provider.requests().len(), 2, "must retry at most once");
    }

    #[tokio::test]
    async fn autocompact_with_notes_uses_notes_and_tail_instead_of_full_history() {
        let provider = ScriptedSummaryProvider::new(vec![format!("<summary>{GOOD_SUMMARY_BODY}</summary>")]);
        let all_messages = vec![
            Message::new(
                Role::User,
                vec![ContentBlock::Text {
                    text: format!("EARLY_HISTORY_MARKER {}", "early ".repeat(40)),
                }],
            ),
            Message::new(
                Role::Assistant,
                vec![ContentBlock::Text {
                    text: "TAIL_MARKER recent assistant answer".to_string(),
                }],
            ),
        ];
        let tail = vec![all_messages[1].clone()];
        let mut state = CompactState::new();
        state.last_input_tokens = 170_000;
        let result = autocompact_with_notes(
            &provider,
            "SESSION_NOTES_MARKER: concise notes",
            &tail,
            &all_messages,
            "test-model",
            &CompactConfig::default(),
            &mut state,
        )
        .await
        .expect("notes summary should pass");
        assert_eq!(state.consecutive_failures, 0);
        assert_eq!(result.messages_summarized, all_messages.len());
        assert_eq!(result.pre_compact_tokens, 170_000);

        let requests = provider.requests();
        assert_eq!(requests.len(), 1);
        let sent = &requests[0].messages;
        let first_text = match &sent[0].content[0] {
            ContentBlock::Text { text } => text.clone(),
            other => panic!("expected text, got {other:?}"),
        };
        assert!(first_text.contains("SESSION_NOTES_MARKER"), "{first_text}");
        assert!(first_text.contains("Recent conversation tail:"), "{first_text}");
        assert!(
            sent.iter().any(|message| message.content.iter().any(|block| matches!(
                block,
                ContentBlock::Text { text } if text.contains("TAIL_MARKER")
            ))),
            "tail message must be included verbatim"
        );
        assert!(
            !sent.iter().any(|message| message.content.iter().any(|block| matches!(
                block,
                ContentBlock::Text { text } if text.contains("EARLY_HISTORY_MARKER")
            ))),
            "early history must not be sent on the notes path"
        );
        assert!(last_user_text(&requests[0]).contains("conversation so far"));
        let boundary = extract_compact_metadata(&result.messages[0]).expect("metadata");
        assert!(boundary.notes_used);
        assert_eq!(boundary.messages_summarized, all_messages.len());
    }

    #[tokio::test]
    async fn autocompact_with_notes_failure_does_not_touch_circuit_breaker() {
        let provider = ScriptedSummaryProvider::new(vec!["x".to_string(), "y".to_string()]);
        let all_messages = history_with_chars(400);
        let tail = all_messages.clone();
        let mut state = CompactState::new();
        state.consecutive_failures = 1;
        let err = autocompact_with_notes(
            &provider,
            "SESSION_NOTES_MARKER",
            &tail,
            &all_messages,
            "test-model",
            &CompactConfig::default(),
            &mut state,
        )
        .await
        .expect_err("low-quality notes summary must fail");
        assert!(matches!(err, CompactError::LowQualitySummary { .. }), "{err:?}");
        assert_eq!(
            state.consecutive_failures, 1,
            "notes-path failure must not increment the full-path failure counter"
        );
    }

    enum ScriptedStep {
        Reply(String),
        PromptTooLong,
    }

    struct ScriptedPtlProvider {
        steps: Mutex<VecDeque<ScriptedStep>>,
        requests: Mutex<Vec<LlmRequest>>,
    }

    impl ScriptedPtlProvider {
        fn new(steps: Vec<ScriptedStep>) -> Self {
            Self {
                steps: Mutex::new(steps.into()),
                requests: Mutex::new(Vec::new()),
            }
        }

        fn requests(&self) -> Vec<LlmRequest> {
            self.requests.lock().unwrap().clone()
        }
    }

    #[async_trait::async_trait]
    impl LlmProvider for ScriptedPtlProvider {
        async fn stream(&self, request: &LlmRequest) -> Result<mpsc::Receiver<LlmEvent>, ProviderError> {
            self.requests.lock().unwrap().push(request.clone());
            let step = self
                .steps
                .lock()
                .unwrap()
                .pop_front()
                .unwrap_or_else(|| ScriptedStep::Reply(format!("<summary>{GOOD_SUMMARY_BODY}</summary>")));
            match step {
                ScriptedStep::PromptTooLong => {
                    Err(ProviderError::PromptTooLong("scripted prompt too long".to_string()))
                }
                ScriptedStep::Reply(text) => {
                    let (tx, rx) = mpsc::channel(4);
                    tx.send(LlmEvent::TextDelta(text)).await.unwrap();
                    tx.send(LlmEvent::Done {
                        stop_reason: StopReason::EndTurn,
                        usage: TokenUsage::default(),
                    })
                    .await
                    .unwrap();
                    Ok(rx)
                }
            }
        }
    }

    fn tail_messages(count: usize) -> Vec<Message> {
        (0..count)
            .map(|index| {
                let role = if index % 2 == 0 { Role::User } else { Role::Assistant };
                Message::new(
                    role,
                    vec![ContentBlock::Text {
                        text: format!("TAIL_MSG_{index} recent conversation content"),
                    }],
                )
            })
            .collect()
    }

    fn request_messages_text(request: &LlmRequest) -> String {
        request
            .messages
            .iter()
            .flat_map(|message| &message.content)
            .filter_map(|block| match block {
                ContentBlock::Text { text } => Some(text.as_str()),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    #[tokio::test]
    async fn autocompact_with_notes_ptl_retry_preserves_notes_and_trim_tail() {
        let provider = ScriptedPtlProvider::new(vec![
            ScriptedStep::PromptTooLong,
            ScriptedStep::Reply(format!("<summary>{GOOD_SUMMARY_BODY}</summary>")),
        ]);
        let tail = tail_messages(10);
        let mut all_messages = vec![Message::new(
            Role::User,
            vec![ContentBlock::Text {
                text: format!("EARLY_HISTORY_MARKER {}", "early ".repeat(40)),
            }],
        )];
        all_messages.extend(tail.iter().cloned());
        let mut state = CompactState::new();
        let result = autocompact_with_notes(
            &provider,
            "SESSION_NOTES_MARKER: concise notes",
            &tail,
            &all_messages,
            "test-model",
            &CompactConfig::default(),
            &mut state,
        )
        .await
        .expect("notes path should succeed after a PTL retry");

        assert_eq!(state.consecutive_failures, 0);
        let requests = provider.requests();
        assert_eq!(requests.len(), 2, "one PTL retry expected");
        for request in &requests {
            let first_text = match &request.messages[0].content[0] {
                ContentBlock::Text { text } => text.clone(),
                other => panic!("expected text, got {other:?}"),
            };
            assert!(
                first_text.contains("SESSION_NOTES_MARKER"),
                "notes must survive the PTL retry: {first_text}"
            );
            assert!(first_text.contains("Recent conversation tail:"), "{first_text}");
        }
        let retry_messages = &requests[1].messages;
        assert!(
            retry_messages.len() < requests[0].messages.len(),
            "PTL retry must trim the tail"
        );
        let retry_text = request_messages_text(&requests[1]);
        assert!(
            retry_text.contains("TAIL_MSG_9"),
            "newest tail message kept: {retry_text}"
        );
        assert!(!retry_text.contains("TAIL_MSG_0"), "oldest tail dropped: {retry_text}");
        assert!(!retry_text.contains("TAIL_MSG_1"), "oldest tail dropped: {retry_text}");
        assert!(!retry_text.contains("EARLY_HISTORY_MARKER"), "{retry_text}");
        assert!(last_user_text(&requests[1]).contains("conversation so far"));
        let boundary = extract_compact_metadata(&result.messages[0]).expect("metadata");
        assert!(boundary.notes_used, "notes were preserved in the successful retry");
    }

    #[tokio::test]
    async fn autocompact_with_notes_ptl_exhausted_keeps_notes_and_returns_prompt_too_long() {
        let provider = ScriptedPtlProvider::new(vec![
            ScriptedStep::PromptTooLong,
            ScriptedStep::PromptTooLong,
            ScriptedStep::PromptTooLong,
        ]);
        let tail = tail_messages(2);
        let all_messages = tail.clone();
        let mut state = CompactState::new();
        let err = autocompact_with_notes(
            &provider,
            "SESSION_NOTES_MARKER: concise notes",
            &tail,
            &all_messages,
            "test-model",
            &CompactConfig::default(),
            &mut state,
        )
        .await
        .expect_err("notes path must give up when the tail cannot shrink further");
        assert!(
            matches!(err, CompactError::PromptTooLong { attempts: 2 }),
            "unexpected error: {err:?}"
        );
        assert_eq!(
            state.consecutive_failures, 0,
            "notes-path failure must not touch the circuit breaker"
        );
        let requests = provider.requests();
        assert_eq!(
            requests.len(),
            2,
            "first retry trims the tail; the second has nothing left to trim"
        );
        for request in &requests {
            let first_text = match &request.messages[0].content[0] {
                ContentBlock::Text { text } => text.clone(),
                other => panic!("expected text, got {other:?}"),
            };
            assert!(
                first_text.contains("SESSION_NOTES_MARKER"),
                "notes must never be dropped on the notes path: {first_text}"
            );
        }
        let retry_text = request_messages_text(&requests[1]);
        assert!(
            retry_text.contains("TAIL_MSG_1"),
            "newest tail message kept: {retry_text}"
        );
        assert!(!retry_text.contains("TAIL_MSG_0"), "oldest tail dropped: {retry_text}");
    }

    #[test]
    fn compact_failure_reason_maps_every_variant() {
        assert_eq!(compact_failure_reason(&CompactError::EmptyResponse), "empty_response");
        assert_eq!(
            compact_failure_reason(&CompactError::PromptTooLong { attempts: 2 }),
            "prompt_too_long"
        );
        assert_eq!(
            compact_failure_reason(&CompactError::StreamError("x".to_string())),
            "stream_error"
        );
        assert_eq!(
            compact_failure_reason(&CompactError::CircuitBroken { failures: 3 }),
            "circuit_broken"
        );
        assert_eq!(
            compact_failure_reason(&CompactError::LowQualitySummary { reason: "too_short" }),
            "quality_check"
        );
    }
}
