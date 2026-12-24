use super::{
    AgentEngine, AgentError, CacheBreakDetector, CompactLevel, CompactState, ProviderCompat, build_assistant_content,
    merge_tool_results, tool_call_malformed_fingerprint,
};

// ---------------------------------------------------------------------------
// set_config tests — apply_config_update()
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests_set_config {
    use std::sync::{Arc, Mutex};

    use aion_config::compat::ReasoningCompat;
    use aion_providers::error::ProviderError;
    use aion_providers::provider::LlmProvider;
    use aion_tools::registry::ToolRegistry;
    use aion_types::llm::{LlmEvent, LlmRequest};
    use aion_types::message::ImageInputCapability;

    use super::{CompactLevel, ProviderCompat};
    use crate::confirm::ToolConfirmer;
    use crate::output::OutputSink;

    struct NullOutput;
    impl OutputSink for NullOutput {
        fn emit_text_delta(&self, _: &str, _: &str) {}
        fn emit_thinking(&self, _: &str, _: &str) {}
        fn emit_tool_call(&self, _: &str, _: &str, _: &str) {}
        fn emit_tool_result(&self, _: &str, _: &str, _: bool, _: &str) {}
        fn emit_stream_start(&self, _: &str) {}
        fn emit_stream_end(&self, _: &str, _: usize, _: u64, _: u64, _: u64, _: u64) {}
        fn emit_error(&self, _: &str) {}
        fn emit_info(&self, _: &str) {}
    }

    struct NullProvider;
    #[async_trait::async_trait]
    impl LlmProvider for NullProvider {
        async fn stream(&self, _: &LlmRequest) -> Result<tokio::sync::mpsc::Receiver<LlmEvent>, ProviderError> {
            let (_tx, rx) = tokio::sync::mpsc::channel(1);
            Ok(rx)
        }
    }

    fn make_engine(model: &str) -> super::AgentEngine {
        super::AgentEngine {
            provider: Arc::new(NullProvider),
            model: model.to_string(),
            max_tokens: Some(4096),
            thinking: None,
            compat: ProviderCompat::anthropic_defaults(),
            system_prompt: String::new(),
            reasoning_effort: None,
            messages: vec![],
            total_usage: Default::default(),
            msg_id: String::new(),
            pending_turn_id: None,
            pending_turn_origin: None,
            current_turn_id: None,
            max_turns_per_run: Some(10),
            max_tool_call_malformed_turns: 3,
            max_tool_call_failure_turns: 3,
            tools: ToolRegistry::new(),
            tool_policy: Default::default(),
            confirmer: Arc::new(Mutex::new(ToolConfirmer::new(true, vec![]))),
            allow_list: vec![],
            hooks: None,
            session_manager: None,
            current_session: None,
            output: Arc::new(NullOutput),
            approval_manager: None,
            subagent_approval: Default::default(),
            ask_manager: None,
            protocol_writer: None,
            cancel_flag: None,
            subagent_notifier: None,
            fork_snapshot_slot: None,
            fork_denied_tools: Default::default(),
            compact_config: aion_config::compact::CompactConfig::default(),
            compact_state: super::CompactState::new(),
            context_state: Default::default(),
            prompt_usage: Default::default(),
            compact_level: CompactLevel::default(),
            toon_enabled: false,
            plan_state: Default::default(),
            plan_active_flag: None,
            plan_approval_manager: None,
            workspace: Default::default(),
            plan_directory: Default::default(),
            cache_detector: super::CacheBreakDetector::new(),
            memory_recall: Default::default(),
            session_memory: Default::default(),
            commands: crate::commands::default_registry(),
        }
    }

    fn make_engine_with_compat(model: &str, compat: ProviderCompat) -> super::AgentEngine {
        let mut engine = make_engine(model);
        engine.compat = compat;
        engine
    }

    // --- Cycle 1 tests (updated signature) ---

    #[test]
    fn set_config_changes_model() {
        let mut engine = make_engine("old-model");
        let changes = engine.apply_config_update(Some("new-model".into()), None, None, None, None, None);
        assert_eq!(engine.model, "new-model");
        assert_eq!(changes.len(), 1);
        assert!(changes[0].contains("old-model"));
        assert!(changes[0].contains("new-model"));
    }

    #[test]
    fn set_config_none_model_no_change() {
        let mut engine = make_engine("current");
        let changes = engine.apply_config_update(None, None, None, None, None, None);
        assert_eq!(engine.model, "current");
        assert!(changes.is_empty());
    }

    #[test]
    fn set_config_same_model_still_reports_change() {
        let mut engine = make_engine("same");
        let changes = engine.apply_config_update(Some("same".into()), None, None, None, None, None);
        assert_eq!(changes.len(), 1);
    }

    #[test]
    fn set_config_empty_string_model_accepted() {
        let mut engine = make_engine("real-model");
        engine.apply_config_update(Some(String::new()), None, None, None, None, None);
        assert_eq!(engine.model, "");
    }

    #[test]
    fn set_config_model_does_not_affect_other_state() {
        let mut engine = make_engine("m");
        engine.reasoning_effort = Some("high".into());
        engine.apply_config_update(Some("new-m".into()), None, None, None, None, None);
        assert_eq!(engine.model, "new-m");
        assert_eq!(engine.reasoning_effort.as_deref(), Some("high"));
    }

    #[test]
    fn set_config_model_change_resets_stale_image_capability() {
        let compat = ProviderCompat {
            image_input: Some(ImageInputCapability::Supported),
            ..Default::default()
        };
        let mut engine = make_engine_with_compat("vision-model", compat);

        let changes = engine.apply_config_update(Some("text-model".into()), None, None, None, None, None);

        assert_eq!(engine.compat.image_input(), ImageInputCapability::Unknown);
        assert!(changes.iter().any(|change| change.contains("image input")));
    }

    #[test]
    fn set_config_applies_host_resolved_image_capability_with_model() {
        let mut engine = make_engine("old-model");

        let changes = engine.apply_config_update(
            Some("vision-model".into()),
            Some(ImageInputCapability::Supported),
            None,
            None,
            None,
            None,
        );

        assert_eq!(engine.model, "vision-model");
        assert_eq!(engine.compat.image_input(), ImageInputCapability::Supported);
        assert!(changes.iter().any(|change| change.contains("image input")));
    }

    // --- Cycle 2: Effort config tests ---

    #[test]
    fn set_config_changes_effort() {
        let mut engine = make_engine_with_compat("m", ProviderCompat::openai_defaults());
        assert!(engine.reasoning_effort.is_none());
        let changes = engine.apply_config_update(None, None, None, None, Some("high".into()), None);
        assert_eq!(engine.reasoning_effort.as_deref(), Some("high"));
        assert_eq!(changes.len(), 1);
        assert!(changes[0].contains("high"));
    }

    #[test]
    fn set_config_clears_effort_with_empty_string() {
        let mut engine = make_engine("m");
        engine.reasoning_effort = Some("high".into());
        let changes = engine.apply_config_update(None, None, None, None, Some(String::new()), None);
        assert!(engine.reasoning_effort.is_none());
        assert_eq!(changes.len(), 1);
    }

    // --- Cycle 2: Thinking config tests ---

    #[test]
    fn set_config_enables_thinking() {
        let mut engine = make_engine("m");
        let changes = engine.apply_config_update(None, None, Some("enabled".into()), Some(16000), None, None);
        match &engine.thinking {
            Some(aion_types::llm::ThinkingConfig::Enabled { budget_tokens }) => {
                assert_eq!(*budget_tokens, 16000);
            }
            other => panic!("expected Enabled, got: {other:?}"),
        }
        assert_eq!(changes.len(), 1);
    }

    #[test]
    fn set_config_disables_thinking() {
        let mut engine = make_engine("m");
        engine.thinking = Some(aion_types::llm::ThinkingConfig::Enabled { budget_tokens: 8000 });
        let changes = engine.apply_config_update(None, None, Some("disabled".into()), None, None, None);
        match &engine.thinking {
            Some(aion_types::llm::ThinkingConfig::Disabled) => {}
            other => panic!("expected Disabled, got: {other:?}"),
        }
        assert_eq!(changes.len(), 1);
    }

    #[test]
    fn set_config_thinking_enabled_default_budget() {
        let mut engine = make_engine("m");
        let changes = engine.apply_config_update(None, None, Some("enabled".into()), None, None, None);
        match &engine.thinking {
            Some(aion_types::llm::ThinkingConfig::Enabled { budget_tokens }) => {
                assert!(*budget_tokens > 0);
            }
            other => panic!("expected Enabled with default budget, got: {other:?}"),
        }
        assert_eq!(changes.len(), 1);
    }

    #[test]
    fn set_config_invalid_thinking_ignored() {
        let mut engine = make_engine("m");
        engine.thinking = Some(aion_types::llm::ThinkingConfig::Enabled { budget_tokens: 8000 });
        let changes = engine.apply_config_update(None, None, Some("invalid_value".into()), None, None, None);
        match &engine.thinking {
            Some(aion_types::llm::ThinkingConfig::Enabled { budget_tokens }) => {
                assert_eq!(*budget_tokens, 8000);
            }
            other => panic!("expected Enabled unchanged, got: {other:?}"),
        }
        assert_eq!(changes.len(), 1);
        assert!(changes[0].contains("invalid") || changes[0].contains("ignored"));
    }

    // --- Cycle 2: Combined fields test ---

    #[test]
    fn set_config_all_fields_at_once() {
        let compat = ProviderCompat {
            reasoning: ReasoningCompat {
                supports_thinking: Some(true),
                supports_effort: Some(true),
                effort_levels: Some(vec!["low".into()]),
            },
            ..Default::default()
        };
        let mut engine = make_engine_with_compat("old-model", compat);
        let changes = engine.apply_config_update(
            Some("new-model".into()),
            None,
            Some("enabled".into()),
            Some(12000),
            Some("low".into()),
            None,
        );
        assert_eq!(engine.model, "new-model");
        assert_eq!(engine.reasoning_effort.as_deref(), Some("low"));
        match &engine.thinking {
            Some(aion_types::llm::ThinkingConfig::Enabled { budget_tokens }) => {
                assert_eq!(*budget_tokens, 12000);
            }
            other => panic!("expected Enabled, got: {other:?}"),
        }
        assert_eq!(changes.len(), 3);
    }

    // --- Cycle 2: White-box edge case tests ---

    #[test]
    fn set_config_thinking_budget_only_updates_existing_enabled() {
        let mut engine = make_engine("m");
        engine.thinking = Some(aion_types::llm::ThinkingConfig::Enabled { budget_tokens: 5000 });
        let changes = engine.apply_config_update(None, None, None, Some(20000), None, None);
        match &engine.thinking {
            Some(aion_types::llm::ThinkingConfig::Enabled { budget_tokens }) => {
                assert_eq!(*budget_tokens, 20000);
            }
            other => panic!("expected Enabled with 20000, got: {other:?}"),
        }
        assert_eq!(changes.len(), 1);
    }

    #[test]
    fn set_config_thinking_budget_ignored_when_disabled() {
        let mut engine = make_engine("m");
        engine.thinking = Some(aion_types::llm::ThinkingConfig::Disabled);
        let changes = engine.apply_config_update(None, None, None, Some(20000), None, None);
        match &engine.thinking {
            Some(aion_types::llm::ThinkingConfig::Disabled) => {}
            other => panic!("expected Disabled unchanged, got: {other:?}"),
        }
        assert!(changes.is_empty());
    }

    #[test]
    fn set_config_thinking_enabled_applies_even_when_capability_is_false() {
        let compat = ProviderCompat {
            reasoning: ReasoningCompat {
                supports_thinking: Some(false),
                ..Default::default()
            },
            ..Default::default()
        };
        let mut engine = make_engine_with_compat("m", compat);

        let changes = engine.apply_config_update(None, None, Some("enabled".into()), Some(16000), None, None);

        match &engine.thinking {
            Some(aion_types::llm::ThinkingConfig::Enabled { budget_tokens }) => {
                assert_eq!(*budget_tokens, 16000);
            }
            other => panic!("expected Enabled with 16000, got: {other:?}"),
        }
        assert_eq!(changes, vec!["thinking: enabled (budget: 16000)"]);
    }

    #[test]
    fn set_config_effort_valid_values() {
        let compat = ProviderCompat {
            reasoning: ReasoningCompat {
                supports_effort: Some(true),
                effort_levels: Some(vec!["low".into(), "medium".into(), "high".into(), "max".into()]),
                ..Default::default()
            },
            ..Default::default()
        };
        for value in ["low", "medium", "high", "max"] {
            let mut engine = make_engine_with_compat("m", compat.clone());
            engine.apply_config_update(None, None, None, None, Some(value.to_string()), None);
            assert_eq!(
                engine.reasoning_effort.as_deref(),
                Some(value),
                "effort should be set to {value}"
            );
        }
    }

    // --- Capability validation tests ---

    #[test]
    fn set_config_thinking_applies_when_capability_is_false() {
        let mut engine = make_engine_with_compat("m", ProviderCompat::openai_defaults());
        let changes = engine.apply_config_update(None, None, Some("enabled".into()), None, None, None);
        assert_eq!(changes, vec!["thinking: enabled (budget: 10000)"]);
        assert!(matches!(
            engine.thinking,
            Some(aion_types::llm::ThinkingConfig::Enabled { budget_tokens: 10000 })
        ));
    }

    #[test]
    fn set_config_effort_rejected_when_unsupported() {
        let mut engine = make_engine("m"); // anthropic defaults: supports_effort = false
        let changes = engine.apply_config_update(None, None, None, None, Some("high".into()), None);
        assert!(changes.iter().any(|c| c.contains("not supported")));
        assert!(engine.reasoning_effort.is_none());
    }

    #[test]
    fn set_config_effort_rejected_invalid_level() {
        let mut engine = make_engine_with_compat("m", ProviderCompat::openai_defaults());
        let changes = engine.apply_config_update(None, None, None, None, Some("max".into()), None);
        assert!(changes.iter().any(|c| c.contains("invalid")));
        assert!(engine.reasoning_effort.is_none());
    }

    #[test]
    fn set_config_effort_clear_always_works() {
        let mut engine = make_engine("m"); // anthropic defaults: supports_effort = false
        engine.reasoning_effort = Some("high".into());
        let changes = engine.apply_config_update(None, None, None, None, Some(String::new()), None);
        assert!(engine.reasoning_effort.is_none());
        assert!(changes.iter().any(|c| c.contains("cleared")));
    }
}

// ---------------------------------------------------------------------------
// Phase 6 tests — apply_context_modifiers()
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests_phase6 {
    use std::sync::{Arc, Mutex};

    use aion_providers::error::ProviderError;
    use aion_providers::provider::LlmProvider;
    use aion_tools::registry::ToolRegistry;
    use aion_types::llm::{LlmEvent, LlmRequest};
    use aion_types::skill_types::{ContextModifier, EffortLevel};

    use super::{CompactLevel, ProviderCompat};
    use crate::confirm::ToolConfirmer;
    use crate::output::OutputSink;

    struct NullOutput;
    impl OutputSink for NullOutput {
        fn emit_text_delta(&self, _: &str, _: &str) {}
        fn emit_thinking(&self, _: &str, _: &str) {}
        fn emit_tool_call(&self, _: &str, _: &str, _: &str) {}
        fn emit_tool_result(&self, _: &str, _: &str, _: bool, _: &str) {}
        fn emit_stream_start(&self, _: &str) {}
        fn emit_stream_end(&self, _: &str, _: usize, _: u64, _: u64, _: u64, _: u64) {}
        fn emit_error(&self, _: &str) {}
        fn emit_info(&self, _: &str) {}
    }

    struct NullProvider;
    #[async_trait::async_trait]
    impl LlmProvider for NullProvider {
        async fn stream(&self, _: &LlmRequest) -> Result<tokio::sync::mpsc::Receiver<LlmEvent>, ProviderError> {
            let (_tx, rx) = tokio::sync::mpsc::channel(1);
            Ok(rx)
        }
    }

    fn make_engine(model: &str, allow_list: Vec<String>) -> super::AgentEngine {
        super::AgentEngine {
            provider: Arc::new(NullProvider),
            model: model.to_string(),
            max_tokens: Some(4096),
            thinking: None,
            compat: ProviderCompat::anthropic_defaults(),
            system_prompt: String::new(),
            reasoning_effort: None,
            messages: vec![],
            total_usage: Default::default(),
            msg_id: String::new(),
            pending_turn_id: None,
            pending_turn_origin: None,
            current_turn_id: None,
            max_turns_per_run: Some(10),
            max_tool_call_malformed_turns: 3,
            max_tool_call_failure_turns: 3,
            tools: ToolRegistry::new(),
            tool_policy: Default::default(),
            confirmer: Arc::new(Mutex::new(ToolConfirmer::new(true, allow_list.clone()))),
            allow_list,
            hooks: None,
            session_manager: None,
            current_session: None,
            output: Arc::new(NullOutput),
            approval_manager: None,
            subagent_approval: Default::default(),
            ask_manager: None,
            protocol_writer: None,
            cancel_flag: None,
            subagent_notifier: None,
            fork_snapshot_slot: None,
            fork_denied_tools: Default::default(),
            compact_config: aion_config::compact::CompactConfig::default(),
            compact_state: super::CompactState::new(),
            context_state: Default::default(),
            prompt_usage: Default::default(),
            compact_level: CompactLevel::default(),
            toon_enabled: false,
            plan_state: Default::default(),
            plan_active_flag: None,
            plan_approval_manager: None,
            workspace: Default::default(),
            plan_directory: Default::default(),
            cache_detector: super::CacheBreakDetector::new(),
            memory_recall: Default::default(),
            session_memory: Default::default(),
            commands: crate::commands::default_registry(),
        }
    }

    #[test]
    fn tc_6_21_model_override_applied() {
        let mut engine = make_engine("original-model", vec![]);
        let modifiers = vec![Some(ContextModifier {
            model: Some("override-model".to_string()),
            ..Default::default()
        })];
        engine.apply_context_modifiers(&modifiers);
        assert_eq!(engine.model, "override-model");
    }

    #[test]
    fn tc_6_22_effort_override_applied() {
        let mut engine = make_engine("m", vec![]);
        let modifiers = vec![Some(ContextModifier {
            effort: Some(EffortLevel::High),
            ..Default::default()
        })];
        engine.apply_context_modifiers(&modifiers);
        assert_eq!(engine.reasoning_effort.as_deref(), Some("high"));
    }

    #[test]
    fn tc_6_22b_effort_all_variants() {
        for (level, expected) in [
            (EffortLevel::Low, "low"),
            (EffortLevel::Medium, "medium"),
            (EffortLevel::High, "high"),
            (EffortLevel::Max, "max"),
        ] {
            let mut engine = make_engine("m", vec![]);
            engine.apply_context_modifiers(&[Some(ContextModifier {
                effort: Some(level),
                ..Default::default()
            })]);
            assert_eq!(
                engine.reasoning_effort.as_deref(),
                Some(expected),
                "EffortLevel::{level:?} should map to {expected:?}"
            );
        }
    }

    #[test]
    fn tc_6_23_allowed_tools_no_duplicates() {
        let mut engine = make_engine("m", vec!["ExecCommand".to_string()]);
        let modifiers = vec![Some(ContextModifier {
            allowed_tools: vec!["ExecCommand".to_string(), "Read".to_string()],
            ..Default::default()
        })];
        engine.apply_context_modifiers(&modifiers);
        let bash_count = engine.allow_list.iter().filter(|t| t.as_str() == "ExecCommand").count();
        assert_eq!(bash_count, 1, "ExecCommand should appear exactly once");
        assert!(engine.allow_list.contains(&"Read".to_string()));
    }

    #[test]
    fn tc_6_24_none_modifiers_skipped() {
        let mut engine = make_engine("original", vec![]);
        engine.apply_context_modifiers(&[None, None]);
        assert_eq!(engine.model, "original");
        assert!(engine.reasoning_effort.is_none());
    }

    #[test]
    fn tc_6_25_empty_modifiers_no_change() {
        let mut engine = make_engine("current-model", vec![]);
        engine.apply_context_modifiers(&[]);
        assert_eq!(engine.model, "current-model");
        assert!(engine.allow_list.is_empty());
    }

    #[test]
    fn tc_6_26_none_model_does_not_overwrite() {
        let mut engine = make_engine("current-model", vec![]);
        engine.apply_context_modifiers(&[Some(ContextModifier {
            allowed_tools: vec!["ExecCommand".to_string()],
            ..Default::default()
        })]);
        assert_eq!(engine.model, "current-model");
        assert!(engine.allow_list.contains(&"ExecCommand".to_string()));
    }

    #[test]
    fn tc_6_27_multiple_modifiers_stacked() {
        let mut engine = make_engine("initial", vec![]);
        let modifiers = vec![
            Some(ContextModifier {
                model: Some("model-a".to_string()),
                allowed_tools: vec!["ExecCommand".to_string()],
                ..Default::default()
            }),
            Some(ContextModifier {
                model: Some("model-b".to_string()),
                allowed_tools: vec!["Read".to_string()],
                ..Default::default()
            }),
        ];
        engine.apply_context_modifiers(&modifiers);
        assert_eq!(engine.model, "model-b", "last model wins");
        assert!(engine.allow_list.contains(&"ExecCommand".to_string()));
        assert!(engine.allow_list.contains(&"Read".to_string()));
    }

    #[test]
    fn tc_6_28_modifier_applied_after_tool_execution_not_during() {
        let mut engine = make_engine("original", vec![]);
        let model_before = engine.model.clone();
        let modifiers = vec![Some(ContextModifier {
            model: Some("new-model".to_string()),
            ..Default::default()
        })];
        assert_eq!(engine.model, model_before);
        engine.apply_context_modifiers(&modifiers);
        assert_eq!(engine.model, "new-model");
        assert_eq!(model_before, "original");
    }
}

// ---------------------------------------------------------------------------
// Phase 2 tests — run_compaction()
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests_compact {
    use std::env;
    use std::sync::{Arc, Mutex};

    use aion_config::compact::CompactConfig;
    use aion_config::config::{CliArgs, Config};
    use aion_config::hooks::{HookDef, HookEngine, HooksConfig};
    use aion_providers::error::ProviderError;
    use aion_providers::provider::LlmProvider;
    use aion_tools::registry::ToolRegistry;
    use aion_types::llm::{LlmEvent, LlmRequest};
    use aion_types::message::{ContentBlock, ImageInputCapability, ImageUrl, Message, Role, StopReason, TokenUsage};
    use chrono::Utc;
    use serde_json::json;
    use tempfile::tempdir;
    use tokio::sync::mpsc;

    use super::{CompactLevel, ProviderCompat};
    use crate::compact::auto::should_autocompact;
    use crate::compact::state::CompactState;
    use crate::confirm::ToolConfirmer;
    use crate::context_usage::{ContextState, ContextUsageSource};
    use crate::output::{InfoLevel, OutputSink};
    use crate::session::{Session, SessionManager};

    struct NullOutput;
    impl OutputSink for NullOutput {
        fn emit_text_delta(&self, _: &str, _: &str) {}
        fn emit_thinking(&self, _: &str, _: &str) {}
        fn emit_tool_call(&self, _: &str, _: &str, _: &str) {}
        fn emit_tool_result(&self, _: &str, _: &str, _: bool, _: &str) {}
        fn emit_stream_start(&self, _: &str) {}
        fn emit_stream_end(&self, _: &str, _: usize, _: u64, _: u64, _: u64, _: u64) {}
        fn emit_error(&self, _: &str) {}
        fn emit_info(&self, _: &str) {}
    }

    #[derive(Default)]
    struct RecordingOutput {
        tool_results: Mutex<Vec<(String, String, bool, String)>>,
        errors: Mutex<Vec<String>>,
        infos: Mutex<Vec<String>>,
    }

    impl OutputSink for RecordingOutput {
        fn emit_text_delta(&self, _: &str, _: &str) {}
        fn emit_thinking(&self, _: &str, _: &str) {}
        fn emit_tool_call(&self, _: &str, _: &str, _: &str) {}
        fn emit_tool_result(&self, tool_use_id: &str, name: &str, is_error: bool, content: &str) {
            self.tool_results.lock().unwrap().push((
                tool_use_id.to_string(),
                name.to_string(),
                is_error,
                content.to_string(),
            ));
        }
        fn emit_stream_start(&self, _: &str) {}
        fn emit_stream_end(&self, _: &str, _: usize, _: u64, _: u64, _: u64, _: u64) {}

        fn emit_error(&self, msg: &str) {
            self.errors.lock().unwrap().push(msg.to_string());
        }

        fn emit_info(&self, msg: &str) {
            self.infos.lock().unwrap().push(msg.to_string());
        }
    }

    struct NullProvider;
    #[async_trait::async_trait]
    impl LlmProvider for NullProvider {
        async fn stream(&self, _: &LlmRequest) -> Result<tokio::sync::mpsc::Receiver<LlmEvent>, ProviderError> {
            let (_tx, rx) = tokio::sync::mpsc::channel(1);
            Ok(rx)
        }
    }

    struct SuccessfulProvider {
        usage: TokenUsage,
    }

    #[async_trait::async_trait]
    impl LlmProvider for SuccessfulProvider {
        async fn stream(&self, _: &LlmRequest) -> Result<mpsc::Receiver<LlmEvent>, ProviderError> {
            let (tx, rx) = mpsc::channel(4);
            tx.send(LlmEvent::TextDelta("<summary>condensed context</summary>".into()))
                .await
                .unwrap();
            tx.send(LlmEvent::Done {
                stop_reason: StopReason::EndTurn,
                usage: self.usage.clone(),
            })
            .await
            .unwrap();
            Ok(rx)
        }
    }

    #[derive(Default)]
    struct RecordingRejectingProvider {
        requests: Mutex<Vec<LlmRequest>>,
    }

    #[async_trait::async_trait]
    impl LlmProvider for RecordingRejectingProvider {
        async fn stream(&self, request: &LlmRequest) -> Result<tokio::sync::mpsc::Receiver<LlmEvent>, ProviderError> {
            self.requests.lock().unwrap().push(request.clone());
            Err(ProviderError::Connection("intentional test failure".to_owned()))
        }
    }

    fn make_compact_engine(
        compact_config: CompactConfig,
        compact_state: CompactState,
        messages: Vec<Message>,
    ) -> super::AgentEngine {
        make_compact_engine_with_output(compact_config, compact_state, messages, Arc::new(NullOutput))
    }

    fn make_compact_engine_with_output(
        compact_config: CompactConfig,
        compact_state: CompactState,
        messages: Vec<Message>,
        output: Arc<dyn OutputSink>,
    ) -> super::AgentEngine {
        super::AgentEngine {
            provider: Arc::new(NullProvider),
            model: "test-model".to_string(),
            max_tokens: Some(4096),
            thinking: None,
            compat: ProviderCompat::anthropic_defaults(),
            system_prompt: String::new(),
            reasoning_effort: None,
            messages,
            total_usage: Default::default(),
            msg_id: String::new(),
            pending_turn_id: None,
            pending_turn_origin: None,
            current_turn_id: None,
            max_turns_per_run: Some(10),
            max_tool_call_malformed_turns: 3,
            max_tool_call_failure_turns: 3,
            tools: ToolRegistry::new(),
            tool_policy: Default::default(),
            confirmer: Arc::new(Mutex::new(ToolConfirmer::new(true, vec![]))),
            allow_list: vec![],
            hooks: None,
            session_manager: None,
            current_session: None,
            output,
            approval_manager: None,
            subagent_approval: Default::default(),
            ask_manager: None,
            protocol_writer: None,
            cancel_flag: None,
            subagent_notifier: None,
            fork_snapshot_slot: None,
            fork_denied_tools: Default::default(),
            compact_config,
            compact_state,
            context_state: Default::default(),
            prompt_usage: Default::default(),
            compact_level: CompactLevel::default(),
            toon_enabled: false,
            plan_state: Default::default(),
            plan_active_flag: None,
            plan_approval_manager: None,
            workspace: Default::default(),
            plan_directory: Default::default(),
            cache_detector: super::CacheBreakDetector::new(),
            memory_recall: Default::default(),
            session_memory: Default::default(),
            commands: crate::commands::default_registry(),
        }
    }

    fn test_config() -> Config {
        Config::resolve(&CliArgs {
            provider: Some("anthropic".to_string()),
            api_key: Some("sk-test".to_string()),
            base_url: None,
            model: Some("test-model".to_string()),
            max_tokens: Some(4096),
            thinking: None,
            thinking_budget: None,
            max_turns: None,
            max_tool_call_malformed_turns: None,
            max_tool_call_failure_turns: None,
            system_prompt: None,
            profile: None,
            auto_approve: true,
            project_dir: None,
        })
        .unwrap()
    }

    fn tool_use_msg(id: &str, name: &str) -> Message {
        Message::new(
            Role::Assistant,
            vec![ContentBlock::ToolUse {
                id: id.to_string(),
                name: name.to_string(),
                input: json!({}),
                extra: None,
            }],
        )
    }

    fn tool_use_msg_with_two_calls(first_id: &str, second_id: &str) -> Message {
        Message::new(
            Role::Assistant,
            vec![
                ContentBlock::ToolUse {
                    id: first_id.to_string(),
                    name: "Read".to_string(),
                    input: json!({}),
                    extra: None,
                },
                ContentBlock::ToolUse {
                    id: second_id.to_string(),
                    name: "ExecCommand".to_string(),
                    input: json!({}),
                    extra: None,
                },
            ],
        )
    }

    fn tool_result_msg(id: &str, content: &str) -> Message {
        Message::new(
            Role::User,
            vec![ContentBlock::ToolResult {
                tool_use_id: id.to_string(),
                content: content.to_string(),
                is_error: false,
            }],
        )
    }

    #[test]
    fn abort_current_turn_closes_pending_tool_uses() {
        let output = Arc::new(RecordingOutput::default());
        let mut engine = make_compact_engine_with_output(
            CompactConfig::default(),
            CompactState::new(),
            vec![
                Message::new(
                    Role::User,
                    vec![ContentBlock::Text {
                        text: "run tools".to_string(),
                    }],
                ),
                tool_use_msg_with_two_calls("call_read", "call_bash"),
            ],
            output.clone(),
        );

        engine.abort_current_turn("Tool execution canceled by user");

        let last = engine.messages.last().expect("synthetic result message");
        assert_eq!(last.role, Role::User);
        assert_eq!(last.content.len(), 2);
        assert!(
            matches!(&last.content[0], ContentBlock::ToolResult { tool_use_id, content, is_error }
                if tool_use_id == "call_read" && content == "Tool execution canceled by user" && *is_error)
        );
        assert!(
            matches!(&last.content[1], ContentBlock::ToolResult { tool_use_id, content, is_error }
                if tool_use_id == "call_bash" && content == "Tool execution canceled by user" && *is_error)
        );
        assert_eq!(engine.compact_state.last_input_tokens, 14);

        let emitted = output.tool_results.lock().unwrap();
        assert_eq!(emitted.len(), 2);
        assert_eq!(
            emitted[0],
            (
                "call_read".into(),
                "Read".into(),
                true,
                "Tool execution canceled by user".into()
            )
        );
        assert_eq!(
            emitted[1],
            (
                "call_bash".into(),
                "ExecCommand".into(),
                true,
                "Tool execution canceled by user".into()
            )
        );
    }

    #[derive(Default)]
    struct LevelRecordingOutput {
        infos: Mutex<Vec<String>>,
        leveled_infos: Mutex<Vec<(InfoLevel, String)>>,
    }

    impl OutputSink for LevelRecordingOutput {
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

        fn emit_info_level(&self, level: InfoLevel, msg: &str) {
            self.leveled_infos.lock().unwrap().push((level, msg.to_string()));
        }
    }

    fn run_cache_turns(engine: &mut super::AgentEngine, second_usage: TokenUsage) {
        engine.cache_detector.record_request("prompt", &[]);
        engine.record_turn_usage(&TokenUsage {
            input_tokens: 10_000,
            output_tokens: 100,
            cache_creation_tokens: 2_000,
            cache_read_tokens: 8_000,
        });
        engine.cache_detector.record_request("prompt", &[]);
        engine.record_turn_usage(&second_usage);
    }

    #[test]
    fn cache_full_miss_is_emitted_as_warning_info_level() {
        let output = Arc::new(LevelRecordingOutput::default());
        let mut engine =
            make_compact_engine_with_output(CompactConfig::default(), CompactState::new(), vec![], output.clone());

        run_cache_turns(
            &mut engine,
            TokenUsage {
                input_tokens: 10_000,
                output_tokens: 100,
                cache_creation_tokens: 10_000,
                cache_read_tokens: 0,
            },
        );

        assert!(
            output.infos.lock().unwrap().is_empty(),
            "leveled cache diagnostics must not also fall back to unleveled emit_info"
        );
        assert_eq!(
            output.leveled_infos.lock().unwrap().as_slice(),
            [(InfoLevel::Warning, "Cache full miss: TtlExpiry".to_string())]
        );
    }

    #[test]
    fn cache_partial_and_healthy_diagnostics_use_info_level_and_remain_gated() {
        let hidden_output = Arc::new(LevelRecordingOutput::default());
        let mut hidden = make_compact_engine_with_output(
            CompactConfig::default(),
            CompactState::new(),
            vec![],
            hidden_output.clone(),
        );
        run_cache_turns(
            &mut hidden,
            TokenUsage {
                input_tokens: 10_000,
                output_tokens: 100,
                cache_creation_tokens: 6_000,
                cache_read_tokens: 4_000,
            },
        );
        assert!(hidden_output.leveled_infos.lock().unwrap().is_empty());

        let partial_output = Arc::new(LevelRecordingOutput::default());
        let mut partial = make_compact_engine_with_output(
            CompactConfig {
                cache_diagnostics: true,
                ..Default::default()
            },
            CompactState::new(),
            vec![],
            partial_output.clone(),
        );
        run_cache_turns(
            &mut partial,
            TokenUsage {
                input_tokens: 10_000,
                output_tokens: 100,
                cache_creation_tokens: 6_000,
                cache_read_tokens: 4_000,
            },
        );
        let partial_infos = partial_output.leveled_infos.lock().unwrap();
        let partial_diag: Vec<_> = partial_infos
            .iter()
            .filter(|(_, msg)| msg.starts_with("Cache: 40% hit rate"))
            .collect();
        assert_eq!(partial_diag.len(), 1, "partial miss diagnostic: {:?}", *partial_infos);
        assert_eq!(partial_diag[0].0, InfoLevel::Info);
        assert!(partial_infos.iter().all(|(level, _)| *level == InfoLevel::Info));
        drop(partial_infos);

        let healthy_output = Arc::new(LevelRecordingOutput::default());
        let mut healthy = make_compact_engine_with_output(
            CompactConfig {
                cache_diagnostics: true,
                ..Default::default()
            },
            CompactState::new(),
            vec![],
            healthy_output.clone(),
        );
        run_cache_turns(
            &mut healthy,
            TokenUsage {
                input_tokens: 10_000,
                output_tokens: 100,
                cache_creation_tokens: 2_000,
                cache_read_tokens: 8_000,
            },
        );
        let healthy_infos = healthy_output.leveled_infos.lock().unwrap();
        assert!(
            healthy_infos
                .iter()
                .any(|(level, msg)| *level == InfoLevel::Info && msg == "Cache: 80% hit rate"),
            "healthy diagnostic should be emitted at info level: {:?}",
            *healthy_infos
        );
        assert!(healthy_infos.iter().all(|(level, _)| *level == InfoLevel::Info));
    }

    #[test]
    fn cache_full_miss_is_reported_as_info_not_error() {
        let output = Arc::new(RecordingOutput::default());
        let mut engine =
            make_compact_engine_with_output(CompactConfig::default(), CompactState::new(), vec![], output.clone());

        engine.cache_detector.record_request("prompt", &[]);
        engine.record_turn_usage(&TokenUsage {
            input_tokens: 10_000,
            output_tokens: 100,
            cache_creation_tokens: 2_000,
            cache_read_tokens: 8_000,
        });

        engine.cache_detector.record_request("prompt", &[]);
        engine.record_turn_usage(&TokenUsage {
            input_tokens: 10_000,
            output_tokens: 100,
            cache_creation_tokens: 10_000,
            cache_read_tokens: 0,
        });

        assert!(
            output.errors.lock().unwrap().is_empty(),
            "cache diagnostics should not emit terminal errors"
        );
        assert!(
            output
                .infos
                .lock()
                .unwrap()
                .iter()
                .any(|msg| msg == "Cache full miss: TtlExpiry"),
            "full cache misses should remain visible as diagnostics"
        );
    }

    #[test]
    fn provider_turn_total_replaces_previous_context_estimate() {
        let mut state = CompactState::new();
        state.last_input_tokens = 100_000;
        let mut engine = make_compact_engine(CompactConfig::default(), state, vec![]);

        engine.record_turn_usage(&TokenUsage {
            input_tokens: 693,
            output_tokens: 102,
            cache_read_tokens: 512,
            ..Default::default()
        });

        assert_eq!(engine.compact_state.last_input_tokens, 795);
        assert_eq!(engine.context_state.context_usage, 795);
        assert_eq!(engine.context_state.source, ContextUsageSource::ProviderExact);
    }

    #[test]
    fn missing_provider_usage_does_not_reset_context_to_zero() {
        let mut engine = make_compact_engine(CompactConfig::default(), CompactState::new(), vec![]);
        engine.context_state.replace_with_local_estimate(1_234);
        engine.sync_compact_watermark();

        let has_provider_usage = engine.record_turn_usage(&TokenUsage::default());

        assert!(!has_provider_usage);
        assert_eq!(engine.context_state.context_usage, 1_234);
        assert_eq!(engine.compact_state.last_input_tokens, 1_234);
        assert_eq!(engine.context_state.source, ContextUsageSource::LocalProjected);
    }

    #[test]
    fn resume_restores_persisted_context_watermark_and_counts() {
        let mut context_state = ContextState::default();
        context_state.replace_with_provider_usage(54_321);
        context_state.compact_count = 2;
        context_state.microcompact_count = 5;
        let session = Session {
            id: "resume-context".into(),
            forked_from: None,
            root_id: None,
            created_at: Utc::now(),
            updated_at: Utc::now(),
            provider: "anthropic".into(),
            model: "test-model".into(),
            cwd: "/tmp".into(),
            total_usage: TokenUsage::default(),
            context_state,
            messages: Vec::new(),
        };
        let provider: Arc<dyn LlmProvider> = Arc::new(NullProvider);

        let engine = super::AgentEngine::resume_with_provider(
            provider,
            test_config(),
            ToolRegistry::new(),
            Arc::new(NullOutput),
            session,
            env::temp_dir(),
        );
        let status = engine.context_status();

        assert_eq!(status.context_usage, 54_321);
        assert_eq!(status.compact_count, 2);
        assert_eq!(status.microcompact_count, 5);
        assert_eq!(status.source, ContextUsageSource::ProviderExact);
        assert_eq!(engine.compact_state.last_input_tokens, 54_321);
    }

    #[tokio::test]
    async fn user_message_and_local_projection_are_saved_before_provider_failure() {
        let directory = tempdir().unwrap();
        let mut config = test_config();
        config.session.enabled = true;
        config.session.directory = directory.path().display().to_string();
        let provider: Arc<dyn LlmProvider> = Arc::new(RecordingRejectingProvider::default());
        let mut engine = super::AgentEngine::new_with_provider(
            provider,
            config,
            ToolRegistry::new(),
            Arc::new(NullOutput),
            directory.path().to_path_buf(),
        );
        engine
            .init_session(
                "anthropic",
                &directory.path().display().to_string(),
                Some("saved-before-call"),
            )
            .unwrap();

        assert!(engine.run("hello before failure", "msg-1").await.is_err());

        let manager = SessionManager::new(directory.path().to_path_buf(), 10);
        let loaded = manager.load("saved-before-call").unwrap();
        assert_eq!(loaded.messages.len(), 1);
        assert!(loaded.context_state.context_usage > 0);
        assert_eq!(loaded.context_state.source, ContextUsageSource::LocalProjected);
    }

    #[tokio::test]
    async fn assistant_response_saves_exact_provider_context_usage() {
        let directory = tempdir().unwrap();
        let mut config = test_config();
        config.session.enabled = true;
        config.session.directory = directory.path().display().to_string();
        let provider: Arc<dyn LlmProvider> = Arc::new(SuccessfulProvider {
            usage: TokenUsage {
                input_tokens: 100,
                output_tokens: 20,
                ..Default::default()
            },
        });
        let mut engine = super::AgentEngine::new_with_provider(
            provider,
            config,
            ToolRegistry::new(),
            Arc::new(NullOutput),
            directory.path().to_path_buf(),
        );
        engine
            .init_session(
                "anthropic",
                &directory.path().display().to_string(),
                Some("saved-after-response"),
            )
            .unwrap();

        engine.run("hello", "msg-2").await.unwrap();

        let manager = SessionManager::new(directory.path().to_path_buf(), 10);
        let loaded = manager.load("saved-after-response").unwrap();
        assert_eq!(loaded.messages.len(), 2);
        assert_eq!(loaded.context_state.context_usage, 120);
        assert_eq!(loaded.context_state.source, ContextUsageSource::ProviderExact);
    }

    #[tokio::test]
    async fn run_stamps_one_turn_id_per_run_and_honors_host_supplied_id() {
        let directory = tempdir().unwrap();
        let mut config = test_config();
        config.session.enabled = true;
        config.session.directory = directory.path().display().to_string();
        let provider: Arc<dyn LlmProvider> = Arc::new(SuccessfulProvider {
            usage: TokenUsage::default(),
        });
        let mut engine = super::AgentEngine::new_with_provider(
            provider,
            config,
            ToolRegistry::new(),
            Arc::new(NullOutput),
            directory.path().to_path_buf(),
        );
        engine
            .init_session(
                "anthropic",
                &directory.path().display().to_string(),
                Some("turn-stamps"),
            )
            .unwrap();

        // Turn 1: engine mints its own id; user + assistant share it.
        engine.run("first", "msg-1").await.unwrap();
        let first_turn = engine.current_turn_id().expect("minted").to_owned();

        // Turn 2: host-supplied id wins and is consumed exactly once.
        engine.set_next_turn_id(Some("turn_host123".into()));
        engine.run("second", "msg-2").await.unwrap();
        assert_eq!(engine.current_turn_id(), Some("turn_host123"));

        let manager = SessionManager::new(directory.path().to_path_buf(), 10);
        let loaded = manager.load("turn-stamps").unwrap();
        assert_eq!(loaded.messages.len(), 4);
        let turn_ids: Vec<_> = loaded.messages.iter().map(|m| m.turn_id.as_deref()).collect();
        assert_eq!(
            turn_ids,
            vec![
                Some(first_turn.as_str()),
                Some(first_turn.as_str()),
                Some("turn_host123"),
                Some("turn_host123"),
            ],
            "every message of a run carries that run's turn id"
        );
        assert_ne!(first_turn, "turn_host123");
    }

    #[test]
    fn all_tool_results_are_added_before_the_next_threshold_check() {
        let config = CompactConfig {
            context_window: 1_000,
            autocompact_threshold_pct: Some(60),
            ..Default::default()
        };
        let mut engine = make_compact_engine(config, CompactState::new(), vec![]);
        engine.record_turn_usage(&TokenUsage {
            input_tokens: 500,
            output_tokens: 50,
            ..Default::default()
        });
        assert!(!should_autocompact(
            engine.compact_state.last_input_tokens,
            &engine.compact_config
        ));

        let tool_results = vec![
            ContentBlock::ToolResult {
                tool_use_id: "call-1".into(),
                content: "a".repeat(200),
                is_error: false,
            },
            ContentBlock::ToolResult {
                tool_use_id: "call-2".into(),
                content: "b".repeat(200),
                is_error: false,
            },
        ];
        engine.record_tool_context_estimate(&tool_results, &[]);

        assert_eq!(engine.compact_state.last_input_tokens, 650);
        assert!(should_autocompact(
            engine.compact_state.last_input_tokens,
            &engine.compact_config
        ));
    }

    // -- Emergency check fires when at limit --

    #[tokio::test]
    async fn emergency_fires_when_at_limit() {
        let config = CompactConfig {
            context_window: 200_000,
            emergency_buffer: 3_000,
            ..Default::default()
        };
        let mut state = CompactState::new();
        state.last_input_tokens = 198_000; // >= 197k limit

        let mut engine = make_compact_engine(config, state, vec![]);
        let result = engine.run_compaction().await;

        match result {
            Err(super::AgentError::ContextTooLong { input_tokens, limit }) => {
                assert_eq!(input_tokens, 198_000);
                assert_eq!(limit, 197_000);
            }
            other => panic!("expected ContextTooLong, got: {:?}", other),
        }
    }

    // -- Emergency does not fire when below limit --

    #[tokio::test]
    async fn emergency_silent_below_limit() {
        let config = CompactConfig::default();
        let mut state = CompactState::new();
        state.last_input_tokens = 190_000; // below 197k

        let mut engine = make_compact_engine(config, state, vec![]);
        assert!(engine.run_compaction().await.is_ok());
    }

    // -- Microcompact runs when count trigger fires --

    #[tokio::test]
    async fn microcompact_clears_old_results() {
        // The latest tool round is protected. Of the 11 consumed results,
        // keep_recent=3 leaves 8 eligible for clearing.
        let mut messages = Vec::new();
        for i in 0..12 {
            let id = format!("t{i}");
            messages.push(tool_use_msg(&id, "Read"));
            messages.push(tool_result_msg(&id, &format!("data-{i}")));
        }

        let config = CompactConfig {
            micro_keep_recent: 3,
            micro_enabled: true,
            ..Default::default()
        };
        let state = CompactState::new();

        let mut engine = make_compact_engine(config, state, messages);
        engine.context_state.replace_with_provider_usage(1_000);
        engine.sync_compact_watermark();
        engine.run_compaction().await.unwrap();

        // The three most recent consumed results and the current round remain.
        let cleared_count = engine
            .messages
            .iter()
            .flat_map(|m| &m.content)
            .filter(|b| matches!(b, ContentBlock::ToolResult { content, .. } if content == "[Tool result cleared]"))
            .count();

        assert_eq!(cleared_count, 8);
        assert_eq!(engine.context_state.microcompact_count, 1);
        assert_eq!(engine.context_state.context_usage, 1_000);
        assert_eq!(engine.compact_state.last_input_tokens, 1_000);
        assert_eq!(engine.context_state.source, ContextUsageSource::LocalProjected);
    }

    #[tokio::test]
    async fn microcompact_does_not_lower_the_emergency_watermark() {
        let mut messages = Vec::new();
        // The latest round is protected, so use four rounds to leave three
        // consumed results and still exceed the count trigger threshold.
        for i in 0..4 {
            let id = format!("t{i}");
            messages.push(tool_use_msg(&id, "Read"));
            messages.push(tool_result_msg(&id, &"x".repeat(4_000)));
        }

        let config = CompactConfig {
            context_window: 200_000,
            emergency_buffer: 3_000,
            max_failures: 3,
            micro_keep_recent: 1,
            micro_enabled: true,
            ..Default::default()
        };
        let mut state = CompactState::new();
        state.last_input_tokens = 198_000;
        state.consecutive_failures = 3;

        let mut engine = make_compact_engine(config, state, messages);
        engine.context_state.replace_with_provider_usage(198_000);
        engine.sync_compact_watermark();

        let result = engine.run_compaction().await;

        assert!(matches!(
            result,
            Err(super::AgentError::ContextTooLong {
                input_tokens: 198_000,
                limit: 197_000
            })
        ));
        let cleared_count = engine
            .messages
            .iter()
            .flat_map(|message| &message.content)
            .filter(|block| {
                matches!(
                    block,
                    ContentBlock::ToolResult { content, .. } if content == "[Tool result cleared]"
                )
            })
            .count();
        assert_eq!(cleared_count, 2);
        assert_eq!(engine.context_state.microcompact_count, 1);
        assert_eq!(engine.context_state.context_usage, 198_000);
        assert_eq!(engine.compact_state.last_input_tokens, 198_000);
        assert_eq!(engine.context_state.source, ContextUsageSource::LocalProjected);
    }

    #[tokio::test]
    async fn successful_autocompact_updates_persisted_count_and_local_estimate() {
        let config = CompactConfig {
            context_window: 100,
            autocompact_threshold_pct: Some(50),
            emergency_buffer: 10,
            ..Default::default()
        };
        let mut state = CompactState::new();
        state.last_input_tokens = 60;
        let messages = vec![
            Message::new(Role::User, vec![ContentBlock::Text { text: "first".into() }]),
            Message::new(Role::Assistant, vec![ContentBlock::Text { text: "second".into() }]),
            Message::new(Role::User, vec![ContentBlock::Text { text: "third".into() }]),
        ];
        let mut engine = make_compact_engine(config, state, messages);
        engine.provider = Arc::new(SuccessfulProvider {
            usage: TokenUsage::default(),
        });
        engine.context_state.replace_with_provider_usage(60);
        engine.sync_compact_watermark();

        engine.run_compaction().await.unwrap();

        assert_eq!(engine.context_state.compact_count, 1);
        assert_eq!(engine.context_state.source, ContextUsageSource::LocalProjected);
        assert_eq!(engine.messages.len(), 2);
        assert_eq!(
            engine.compact_state.last_input_tokens,
            engine.context_state.context_usage
        );
    }

    struct LowQualitySummaryProvider;

    #[async_trait::async_trait]
    impl LlmProvider for LowQualitySummaryProvider {
        async fn stream(&self, _: &LlmRequest) -> Result<mpsc::Receiver<LlmEvent>, ProviderError> {
            let (tx, rx) = mpsc::channel(4);
            tx.send(LlmEvent::TextDelta("<summary>x</summary>".into()))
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
    async fn low_quality_summary_keeps_original_history_and_records_failure() {
        let config = CompactConfig {
            context_window: 100,
            autocompact_threshold_pct: Some(50),
            emergency_buffer: 10,
            ..Default::default()
        };
        let mut state = CompactState::new();
        state.last_input_tokens = 60;
        let messages = vec![
            Message::new(Role::User, vec![ContentBlock::Text { text: "first".into() }]),
            Message::new(Role::Assistant, vec![ContentBlock::Text { text: "second".into() }]),
            Message::new(Role::User, vec![ContentBlock::Text { text: "third".into() }]),
        ];
        let output = Arc::new(RecordingOutput::default());
        let mut engine = make_compact_engine_with_output(config, state, messages, output.clone());
        engine.provider = Arc::new(LowQualitySummaryProvider);
        engine.context_state.replace_with_provider_usage(60);
        engine.sync_compact_watermark();

        engine.run_compaction().await.unwrap();

        assert_eq!(
            engine.messages.len(),
            3,
            "failed compaction must keep the original history"
        );
        let texts: Vec<String> = engine
            .messages
            .iter()
            .flat_map(|message| message.content.iter())
            .filter_map(|block| match block {
                ContentBlock::Text { text } => Some(text.clone()),
                _ => None,
            })
            .collect();
        assert_eq!(texts, vec!["first", "second", "third"]);
        assert_eq!(engine.context_state.compact_count, 0);
        assert_eq!(engine.compact_state.consecutive_failures, 1);
        let errors = output.errors.lock().unwrap();
        assert!(
            errors
                .iter()
                .any(|error| error.contains("Autocompact failed") && error.contains("too_short")),
            "expected low-quality failure error, got: {errors:?}"
        );
    }

    // -- Disabled config skips micro and auto but not emergency --

    #[tokio::test]
    async fn disabled_config_skips_micro_auto() {
        let mut messages = Vec::new();
        for i in 0..12 {
            let id = format!("t{i}");
            messages.push(tool_use_msg(&id, "Read"));
            messages.push(tool_result_msg(&id, &format!("data-{i}")));
        }

        let config = CompactConfig {
            enabled: false,
            micro_keep_recent: 3,
            ..Default::default()
        };
        let state = CompactState::new();

        let mut engine = make_compact_engine(config, state, messages);
        engine.run_compaction().await.unwrap();

        // Nothing should be cleared (microcompact skipped)
        let cleared_count = engine
            .messages
            .iter()
            .flat_map(|m| &m.content)
            .filter(|b| matches!(b, ContentBlock::ToolResult { content, .. } if content == "[Tool result cleared]"))
            .count();

        assert_eq!(cleared_count, 0, "microcompact should be skipped when disabled");
    }

    #[tokio::test]
    async fn disabled_config_still_fires_emergency() {
        let config = CompactConfig {
            enabled: false,
            context_window: 200_000,
            emergency_buffer: 3_000,
            ..Default::default()
        };
        let mut state = CompactState::new();
        state.last_input_tokens = 198_000;

        let mut engine = make_compact_engine(config, state, vec![]);
        let result = engine.run_compaction().await;

        assert!(
            matches!(result, Err(super::AgentError::ContextTooLong { .. })),
            "emergency should fire even when disabled"
        );
    }

    // -- Zero tokens on first turn does not trigger anything --

    #[tokio::test]
    async fn first_turn_zero_tokens_no_compaction() {
        let config = CompactConfig::default();
        let state = CompactState::new(); // context_tokens = 0

        let mut engine = make_compact_engine(config, state, vec![]);
        assert!(engine.run_compaction().await.is_ok());
        assert_eq!(engine.compact_state.last_input_tokens, 0);
    }

    #[tokio::test]
    async fn autocompact_projects_images_without_mutating_failed_history() {
        let config = CompactConfig {
            context_window: 100,
            emergency_buffer: 10,
            autocompact_threshold_pct: Some(50),
            ..Default::default()
        };
        let mut state = CompactState::new();
        state.last_input_tokens = 60;
        let messages = vec![Message::new(
            Role::User,
            vec![
                ContentBlock::Text {
                    text: "Attachment path: /tmp/image.png".to_owned(),
                },
                ContentBlock::Image {
                    image_url: ImageUrl {
                        url: "data:image/png;base64,abcd".to_owned(),
                    },
                },
            ],
        )];
        let provider = Arc::new(RecordingRejectingProvider::default());
        let mut engine = make_compact_engine(config, state, messages);
        engine.provider = provider.clone();
        engine.compat.image_input = Some(ImageInputCapability::Unsupported);

        engine.run_compaction().await.unwrap();

        let requests = provider.requests.lock().unwrap();
        assert_eq!(requests.len(), 1);
        assert!(
            requests[0]
                .messages
                .iter()
                .flat_map(|message| &message.content)
                .all(|block| !matches!(block, ContentBlock::Image { .. }))
        );
        assert!(
            engine.messages[0]
                .content
                .iter()
                .any(|block| matches!(block, ContentBlock::Image { .. }))
        );
    }

    // -- Circuit broken prevents autocompact, emergency still fires --

    #[tokio::test]
    async fn circuit_broken_skips_auto_but_emergency_fires() {
        let config = CompactConfig {
            context_window: 200_000,
            emergency_buffer: 3_000,
            max_failures: 3,
            ..Default::default()
        };
        let mut state = CompactState::new();
        state.last_input_tokens = 198_000; // triggers both auto and emergency
        state.consecutive_failures = 3; // circuit broken

        let mut engine = make_compact_engine(config, state, vec![]);
        let result = engine.run_compaction().await;

        // Auto is skipped due to circuit breaker; emergency fires
        assert!(matches!(result, Err(super::AgentError::ContextTooLong { .. })));
    }

    // -- Lifecycle hooks: pre_compact (advisory) and session_start from commands --

    fn marker_env_command(path: &std::path::Path, var: &str) -> String {
        use aion_config::shell::{ShellKind, default_shell};
        let p = path.display();
        match default_shell().kind {
            ShellKind::PowerShell => format!("Set-Content -Path '{p}' -Value $env:{var}"),
            ShellKind::Cmd => format!("echo %{var}%>\"{p}\""),
            _ => format!("printf '%s' \"${var}\" > '{p}'"),
        }
    }

    fn hook_def(name: &str, command: &str) -> HookDef {
        HookDef {
            name: name.to_string(),
            tool_match: vec![],
            file_match: vec![],
            matcher: None,
            command: command.to_string(),
            timeout_ms: 5_000,
        }
    }

    fn read_marker(path: &std::path::Path) -> Option<String> {
        std::fs::read_to_string(path).ok().map(|text| text.trim().to_string())
    }

    #[tokio::test]
    async fn pre_compact_hook_is_advisory_and_does_not_block_microcompact() {
        let dir = tempdir().unwrap();
        let marker = dir.path().join("pre-compact.txt");
        let mut messages = Vec::new();
        for i in 0..12 {
            let id = format!("t{i}");
            messages.push(tool_use_msg(&id, "Read"));
            messages.push(tool_result_msg(&id, &format!("data-{i}")));
        }
        let mut engine = make_compact_engine(
            CompactConfig {
                micro_keep_recent: 3,
                micro_enabled: true,
                ..Default::default()
            },
            CompactState::new(),
            messages,
        );
        engine.context_state.replace_with_provider_usage(1_000);
        engine.sync_compact_watermark();
        engine.hooks = Some(HookEngine::new(
            HooksConfig {
                pre_compact: vec![
                    hook_def("notify", &marker_env_command(&marker, "COMPACT_TRIGGER")),
                    hook_def("noise", "exit 1"),
                ],
                ..Default::default()
            },
            dir.path().to_path_buf(),
        ));

        engine.run_compaction().await.unwrap();

        assert_eq!(read_marker(&marker).as_deref(), Some("auto"));
        let cleared_count = engine
            .messages
            .iter()
            .flat_map(|m| &m.content)
            .filter(|b| matches!(b, ContentBlock::ToolResult { content, .. } if content == "[Tool result cleared]"))
            .count();
        assert_eq!(cleared_count, 8, "advisory hook must not block microcompact");
    }

    #[tokio::test]
    async fn manual_compact_command_runs_pre_compact_hook_with_manual_trigger() {
        let dir = tempdir().unwrap();
        let marker = dir.path().join("manual-compact.txt");
        let messages = vec![
            Message::new(Role::User, vec![ContentBlock::Text { text: "a".into() }]),
            Message::new(Role::Assistant, vec![ContentBlock::Text { text: "b".into() }]),
            Message::new(Role::User, vec![ContentBlock::Text { text: "c".into() }]),
        ];
        let mut engine = make_compact_engine(CompactConfig::default(), CompactState::new(), messages);
        engine.hooks = Some(HookEngine::new(
            HooksConfig {
                pre_compact: vec![hook_def("notify", &marker_env_command(&marker, "COMPACT_TRIGGER"))],
                ..Default::default()
            },
            dir.path().to_path_buf(),
        ));

        let result = engine.handle_command("/compact").await;

        assert!(result.is_ok(), "compact command should not error out: {result:?}");
        assert_eq!(read_marker(&marker).as_deref(), Some("manual"));
    }

    #[tokio::test]
    async fn clear_command_runs_session_start_hook_with_clear_source() {
        let dir = tempdir().unwrap();
        let marker = dir.path().join("clear-start.txt");
        let messages = vec![Message::new(Role::User, vec![ContentBlock::Text { text: "a".into() }])];
        let mut engine = make_compact_engine(CompactConfig::default(), CompactState::new(), messages);
        engine.hooks = Some(HookEngine::new(
            HooksConfig {
                session_start: vec![hook_def("notify", &marker_env_command(&marker, "SESSION_SOURCE"))],
                ..Default::default()
            },
            dir.path().to_path_buf(),
        ));

        let result = engine.handle_command("/clear").await;

        assert!(result.is_ok(), "clear command should not error out: {result:?}");
        assert_eq!(read_marker(&marker).as_deref(), Some("clear"));
        assert!(engine.messages.is_empty());
    }

    fn marker_envs_command(path: &std::path::Path, vars: &[&str]) -> String {
        use aion_config::shell::{ShellKind, default_shell};
        let p = path.display();
        match default_shell().kind {
            ShellKind::PowerShell => {
                let joined = vars
                    .iter()
                    .map(|var| format!("$env:{var}"))
                    .collect::<Vec<_>>()
                    .join("|");
                format!("Set-Content -Path '{p}' -Value \"{joined}\"")
            }
            ShellKind::Cmd => {
                let joined = vars.iter().map(|var| format!("%{var}%")).collect::<Vec<_>>().join("|");
                format!("echo {joined}>\"{p}\"")
            }
            _ => {
                let joined = vars.iter().map(|var| format!("${var}")).collect::<Vec<_>>().join("|");
                format!("printf '%s' \"{joined}\" > '{p}'")
            }
        }
    }

    fn append_literal_command(path: &std::path::Path, text: &str) -> String {
        use aion_config::shell::{ShellKind, default_shell};
        let p = path.display();
        match default_shell().kind {
            ShellKind::PowerShell => format!("Add-Content -Path '{p}' -Value '{text}'"),
            ShellKind::Cmd => format!("echo {text}>>\"{p}\""),
            _ => format!("printf '%s\\n' '{text}' >> '{p}'"),
        }
    }

    #[tokio::test]
    async fn post_compact_fires_after_microcompact_with_strategy_and_freed_tokens() {
        let dir = tempdir().unwrap();
        let marker = dir.path().join("post-compact-micro.txt");
        let mut messages = Vec::new();
        for i in 0..12 {
            let id = format!("t{i}");
            messages.push(tool_use_msg(&id, "Read"));
            messages.push(tool_result_msg(&id, &format!("data-{i}")));
        }
        let mut engine = make_compact_engine(
            CompactConfig {
                micro_keep_recent: 3,
                micro_enabled: true,
                ..Default::default()
            },
            CompactState::new(),
            messages,
        );
        engine.context_state.replace_with_provider_usage(1_000);
        engine.sync_compact_watermark();
        engine.hooks = Some(HookEngine::new(
            HooksConfig {
                post_compact: vec![
                    hook_def(
                        "notify",
                        &marker_envs_command(
                            &marker,
                            &[
                                "COMPACT_TRIGGER",
                                "COMPACT_STRATEGY",
                                "CONTEXT_TOKENS_BEFORE",
                                "CONTEXT_TOKENS_AFTER",
                                "COMPACT_FREED_TOKENS",
                                "COMPACT_MESSAGES_SUMMARIZED",
                            ],
                        ),
                    ),
                    hook_def("noise", "exit 1"),
                ],
                ..Default::default()
            },
            dir.path().to_path_buf(),
        ));

        engine.run_compaction().await.unwrap();

        let written = read_marker(&marker).expect("post_compact must run after microcompact");
        let parts: Vec<&str> = written.split('|').collect();
        assert_eq!(parts.len(), 6, "{written}");
        assert_eq!(parts[0], "auto");
        assert_eq!(parts[1], "microcompact");
        let before: u64 = parts[2].parse().unwrap();
        let after: u64 = parts[3].parse().unwrap();
        let freed: u64 = parts[4].parse().unwrap();
        assert!(before > 0);
        assert!(freed > 0);
        assert_eq!(before, after + freed);
        assert!(
            parts[5].is_empty(),
            "microcompact does not set summarized count: {written}"
        );
        let cleared_count = engine
            .messages
            .iter()
            .flat_map(|m| &m.content)
            .filter(|b| matches!(b, ContentBlock::ToolResult { content, .. } if content == "[Tool result cleared]"))
            .count();
        assert_eq!(cleared_count, 8, "post_compact failure must not block microcompact");
    }

    #[tokio::test]
    async fn post_compact_fires_after_autocompact_with_summary_counts() {
        let dir = tempdir().unwrap();
        let marker = dir.path().join("post-compact-auto.txt");
        let config = CompactConfig {
            context_window: 100,
            autocompact_threshold_pct: Some(50),
            emergency_buffer: 10,
            ..Default::default()
        };
        let mut state = CompactState::new();
        state.last_input_tokens = 60;
        let messages = vec![
            Message::new(Role::User, vec![ContentBlock::Text { text: "first".into() }]),
            Message::new(Role::Assistant, vec![ContentBlock::Text { text: "second".into() }]),
            Message::new(Role::User, vec![ContentBlock::Text { text: "third".into() }]),
        ];
        let mut engine = make_compact_engine(config, state, messages);
        engine.provider = Arc::new(SuccessfulProvider {
            usage: TokenUsage::default(),
        });
        engine.context_state.replace_with_provider_usage(60);
        engine.sync_compact_watermark();
        engine.hooks = Some(HookEngine::new(
            HooksConfig {
                post_compact: vec![hook_def(
                    "notify",
                    &marker_envs_command(
                        &marker,
                        &[
                            "COMPACT_TRIGGER",
                            "COMPACT_STRATEGY",
                            "CONTEXT_TOKENS_BEFORE",
                            "CONTEXT_TOKENS_AFTER",
                            "COMPACT_MESSAGES_SUMMARIZED",
                        ],
                    ),
                )],
                ..Default::default()
            },
            dir.path().to_path_buf(),
        ));

        engine.run_compaction().await.unwrap();

        let written = read_marker(&marker).expect("post_compact must run after autocompact");
        let parts: Vec<&str> = written.split('|').collect();
        assert_eq!(parts.len(), 5, "{written}");
        assert_eq!(parts[0], "auto");
        assert_eq!(parts[1], "autocompact");
        assert_eq!(parts[2], "60");
        let after: u64 = parts[3].parse().unwrap();
        assert_eq!(after, engine.context_state.context_usage);
        assert!(
            after > 0,
            "after tokens should be the post-compaction estimate: {after}"
        );
        let summarized: usize = parts[4].parse().unwrap();
        assert!(summarized > 0, "summarized count expected: {written}");
    }

    #[tokio::test]
    async fn post_compact_fires_for_manual_compact_after_session_start() {
        let dir = tempdir().unwrap();
        let order_marker = dir.path().join("manual-order.txt");
        let env_marker = dir.path().join("manual-post-compact.txt");
        let messages = vec![
            Message::new(Role::User, vec![ContentBlock::Text { text: "a".into() }]),
            Message::new(Role::Assistant, vec![ContentBlock::Text { text: "b".into() }]),
            Message::new(Role::User, vec![ContentBlock::Text { text: "c".into() }]),
        ];
        let mut engine = make_compact_engine(CompactConfig::default(), CompactState::new(), messages);
        engine.provider = Arc::new(SuccessfulProvider {
            usage: TokenUsage::default(),
        });
        engine.hooks = Some(HookEngine::new(
            HooksConfig {
                session_start: vec![hook_def(
                    "start",
                    &append_literal_command(&order_marker, "session_start"),
                )],
                post_compact: vec![
                    hook_def("order", &append_literal_command(&order_marker, "post_compact")),
                    hook_def(
                        "env",
                        &marker_envs_command(
                            &env_marker,
                            &[
                                "COMPACT_TRIGGER",
                                "COMPACT_STRATEGY",
                                "CONTEXT_TOKENS_BEFORE",
                                "CONTEXT_TOKENS_AFTER",
                                "COMPACT_MESSAGES_SUMMARIZED",
                            ],
                        ),
                    ),
                ],
                ..Default::default()
            },
            dir.path().to_path_buf(),
        ));

        let result = engine.handle_command("/compact").await;
        assert!(result.is_ok(), "compact command should succeed: {result:?}");

        let order = read_marker(&order_marker).expect("order marker");
        let lines: Vec<&str> = order.lines().map(str::trim).filter(|l| !l.is_empty()).collect();
        assert_eq!(lines, vec!["session_start", "post_compact"]);
        let written = read_marker(&env_marker).expect("manual post_compact env");
        let parts: Vec<&str> = written.split('|').collect();
        assert_eq!(parts.len(), 5, "{written}");
        assert_eq!(parts[0], "manual");
        assert_eq!(parts[1], "autocompact");
        let summarized: usize = parts[4].parse().unwrap();
        assert!(summarized > 0, "summarized count expected: {written}");
    }

    #[tokio::test]
    async fn post_compact_not_fired_when_compact_noop_or_failed() {
        let dir = tempdir().unwrap();
        let marker = dir.path().join("post-compact-none.txt");

        // Manual compact on an already-short conversation is a no-op.
        let mut short_engine = make_compact_engine(
            CompactConfig::default(),
            CompactState::new(),
            vec![Message::new(Role::User, vec![ContentBlock::Text { text: "a".into() }])],
        );
        short_engine.hooks = Some(HookEngine::new(
            HooksConfig {
                post_compact: vec![hook_def("notify", &marker_envs_command(&marker, &["COMPACT_TRIGGER"]))],
                ..Default::default()
            },
            dir.path().to_path_buf(),
        ));
        short_engine.handle_command("/compact").await.unwrap();
        assert!(
            read_marker(&marker).is_none(),
            "noop manual compact must not fire post_compact"
        );

        // Failed autocompact must not fire post_compact.
        let config = CompactConfig {
            context_window: 100,
            autocompact_threshold_pct: Some(50),
            emergency_buffer: 10,
            ..Default::default()
        };
        let mut state = CompactState::new();
        state.last_input_tokens = 60;
        let messages = vec![
            Message::new(Role::User, vec![ContentBlock::Text { text: "first".into() }]),
            Message::new(Role::Assistant, vec![ContentBlock::Text { text: "second".into() }]),
            Message::new(Role::User, vec![ContentBlock::Text { text: "third".into() }]),
        ];
        let mut engine = make_compact_engine(config, state, messages);
        engine.provider = Arc::new(LowQualitySummaryProvider);
        engine.context_state.replace_with_provider_usage(60);
        engine.sync_compact_watermark();
        engine.hooks = Some(HookEngine::new(
            HooksConfig {
                post_compact: vec![hook_def("notify", &marker_envs_command(&marker, &["COMPACT_TRIGGER"]))],
                ..Default::default()
            },
            dir.path().to_path_buf(),
        ));
        engine.run_compaction().await.unwrap();
        assert!(
            read_marker(&marker).is_none(),
            "failed autocompact must not fire post_compact"
        );
    }
}

// ---------------------------------------------------------------------------
// Phase 3 tests — plan mode integration in apply_context_modifiers()
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests_plan_mode {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex};

    use aion_providers::error::ProviderError;
    use aion_providers::provider::LlmProvider;
    use aion_tools::registry::ToolRegistry;
    use aion_types::llm::{LlmEvent, LlmRequest};
    use aion_types::skill_types::{ContextModifier, PlanModeTransition};

    use super::{CompactLevel, ProviderCompat};
    use crate::compact::state::CompactState;
    use crate::confirm::ToolConfirmer;
    use crate::output::OutputSink;
    use crate::plan::state::PlanState;

    struct NullOutput;
    impl OutputSink for NullOutput {
        fn emit_text_delta(&self, _: &str, _: &str) {}
        fn emit_thinking(&self, _: &str, _: &str) {}
        fn emit_tool_call(&self, _: &str, _: &str, _: &str) {}
        fn emit_tool_result(&self, _: &str, _: &str, _: bool, _: &str) {}
        fn emit_stream_start(&self, _: &str) {}
        fn emit_stream_end(&self, _: &str, _: usize, _: u64, _: u64, _: u64, _: u64) {}
        fn emit_error(&self, _: &str) {}
        fn emit_info(&self, _: &str) {}
    }

    struct NullProvider;
    #[async_trait::async_trait]
    impl LlmProvider for NullProvider {
        async fn stream(&self, _: &LlmRequest) -> Result<tokio::sync::mpsc::Receiver<LlmEvent>, ProviderError> {
            let (_tx, rx) = tokio::sync::mpsc::channel(1);
            Ok(rx)
        }
    }

    fn make_plan_engine(allow_list: Vec<String>) -> super::AgentEngine {
        let flag = Arc::new(AtomicBool::new(false));
        super::AgentEngine {
            provider: Arc::new(NullProvider),
            model: "test-model".to_string(),
            max_tokens: Some(4096),
            thinking: None,
            compat: ProviderCompat::anthropic_defaults(),
            system_prompt: String::new(),
            reasoning_effort: None,
            messages: vec![],
            total_usage: Default::default(),
            msg_id: String::new(),
            pending_turn_id: None,
            pending_turn_origin: None,
            current_turn_id: None,
            max_turns_per_run: Some(10),
            max_tool_call_malformed_turns: 3,
            max_tool_call_failure_turns: 3,
            tools: ToolRegistry::new(),
            tool_policy: Default::default(),
            confirmer: Arc::new(Mutex::new(ToolConfirmer::new(true, allow_list.clone()))),
            allow_list,
            hooks: None,
            session_manager: None,
            current_session: None,
            output: Arc::new(NullOutput),
            approval_manager: None,
            subagent_approval: Default::default(),
            ask_manager: None,
            protocol_writer: None,
            cancel_flag: None,
            subagent_notifier: None,
            fork_snapshot_slot: None,
            fork_denied_tools: Default::default(),
            compact_config: aion_config::compact::CompactConfig::default(),
            compact_state: CompactState::new(),
            context_state: Default::default(),
            prompt_usage: Default::default(),
            compact_level: CompactLevel::default(),
            toon_enabled: false,
            plan_state: PlanState::default(),
            plan_active_flag: Some(flag),
            plan_approval_manager: None,
            workspace: Default::default(),
            plan_directory: Default::default(),
            cache_detector: super::CacheBreakDetector::new(),
            memory_recall: Default::default(),
            session_memory: Default::default(),
            commands: crate::commands::default_registry(),
        }
    }

    // --- TC-3.5-03: Enter transition activates plan mode ---

    #[test]
    fn enter_transition_activates_plan_mode() {
        let mut engine = make_plan_engine(vec!["Read".into(), "ExecCommand".into()]);
        let modifiers = vec![Some(ContextModifier {
            plan_mode_transition: Some(PlanModeTransition::Enter),
            ..Default::default()
        })];

        engine.apply_context_modifiers(&modifiers);

        assert!(engine.plan_state.is_active, "plan mode should be active");
        assert_eq!(
            engine.plan_state.pre_plan_allow_list,
            vec!["Read".to_string(), "ExecCommand".to_string()],
            "pre_plan_allow_list should capture original allow_list"
        );
    }

    // --- TC-3.5-03 supplement: shared flag updated on enter ---

    #[test]
    fn enter_transition_updates_shared_flag() {
        let mut engine = make_plan_engine(vec![]);
        let flag = engine.plan_active_flag.clone().unwrap();
        assert!(!flag.load(Ordering::Acquire));

        engine.apply_context_modifiers(&[Some(ContextModifier {
            plan_mode_transition: Some(PlanModeTransition::Enter),
            ..Default::default()
        })]);

        assert!(flag.load(Ordering::Acquire), "shared flag should be true");
    }

    // --- TC-3.5-04: Exit transition deactivates plan mode and restores allow_list ---

    #[test]
    fn exit_transition_deactivates_and_restores() {
        let mut engine = make_plan_engine(vec!["Read".into(), "ExecCommand".into()]);

        // Enter plan mode first
        engine.apply_context_modifiers(&[Some(ContextModifier {
            plan_mode_transition: Some(PlanModeTransition::Enter),
            ..Default::default()
        })]);
        assert!(engine.plan_state.is_active);

        // Modify allow_list while in plan mode (simulating a skill adding tools)
        engine.allow_list.push("NewTool".into());

        // Exit plan mode
        engine.apply_context_modifiers(&[Some(ContextModifier {
            plan_mode_transition: Some(PlanModeTransition::Exit { plan_content: None }),
            ..Default::default()
        })]);

        assert!(!engine.plan_state.is_active, "plan mode should be inactive");
        assert_eq!(
            engine.allow_list,
            vec!["Read".to_string(), "ExecCommand".to_string()],
            "allow_list should be restored to pre-plan state"
        );
    }

    // --- TC-3.5-04 supplement: shared flag updated on exit ---

    #[test]
    fn exit_transition_updates_shared_flag() {
        let mut engine = make_plan_engine(vec![]);
        let flag = engine.plan_active_flag.clone().unwrap();

        // Enter
        engine.apply_context_modifiers(&[Some(ContextModifier {
            plan_mode_transition: Some(PlanModeTransition::Enter),
            ..Default::default()
        })]);
        assert!(flag.load(Ordering::Acquire));

        // Exit
        engine.apply_context_modifiers(&[Some(ContextModifier {
            plan_mode_transition: Some(PlanModeTransition::Exit { plan_content: None }),
            ..Default::default()
        })]);
        assert!(!flag.load(Ordering::Acquire), "shared flag should be false after exit");
    }

    // --- TC-3.5-05: No transition does not affect plan state ---

    #[test]
    fn no_transition_does_not_affect_plan_state() {
        let mut engine = make_plan_engine(vec![]);

        engine.apply_context_modifiers(&[Some(ContextModifier {
            model: Some("new-model".into()),
            plan_mode_transition: None,
            ..Default::default()
        })]);

        assert_eq!(engine.model, "new-model");
        assert!(!engine.plan_state.is_active, "plan state should remain inactive");
    }

    // --- Enter + other modifiers applied together ---

    #[test]
    fn enter_with_model_override_both_applied() {
        let mut engine = make_plan_engine(vec![]);

        engine.apply_context_modifiers(&[Some(ContextModifier {
            model: Some("planning-model".into()),
            plan_mode_transition: Some(PlanModeTransition::Enter),
            ..Default::default()
        })]);

        assert!(engine.plan_state.is_active);
        assert_eq!(engine.model, "planning-model");
    }

    // --- No plan_active_flag set does not panic ---

    #[test]
    fn enter_without_flag_does_not_panic() {
        let mut engine = make_plan_engine(vec![]);
        engine.plan_active_flag = None;

        engine.apply_context_modifiers(&[Some(ContextModifier {
            plan_mode_transition: Some(PlanModeTransition::Enter),
            ..Default::default()
        })]);

        assert!(engine.plan_state.is_active);
    }
}

#[cfg(test)]
mod tests_handle_command {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};

    use aion_config::compact::CompactConfig;
    use aion_protocol::events::ToolCategory;
    use aion_providers::error::ProviderError;
    use aion_providers::provider::LlmProvider;
    use aion_tools::Tool;
    use aion_tools::registry::ToolRegistry;
    use aion_types::llm::{LlmEvent, LlmRequest};
    use aion_types::message::{ContentBlock, ImageInputCapability, ImageUrl, Message, Role, StopReason, TokenUsage};
    use aion_types::tool::ToolResult;
    use async_trait::async_trait;
    use serde_json::{Value, json};
    use tokio::sync::mpsc::{Receiver, channel};

    use super::{AgentEngine, AgentError, CacheBreakDetector, CompactLevel, ProviderCompat};
    use crate::commands::default_registry;
    use crate::compact::state::CompactState;
    use crate::confirm::ToolConfirmer;
    use crate::output::OutputSink;
    use crate::turn::TurnKind;

    struct NullOutput;
    impl OutputSink for NullOutput {
        fn emit_text_delta(&self, _: &str, _: &str) {}
        fn emit_thinking(&self, _: &str, _: &str) {}
        fn emit_tool_call(&self, _: &str, _: &str, _: &str) {}
        fn emit_tool_result(&self, _: &str, _: &str, _: bool, _: &str) {}
        fn emit_stream_start(&self, _: &str) {}
        fn emit_stream_end(&self, _: &str, _: usize, _: u64, _: u64, _: u64, _: u64) {}
        fn emit_error(&self, _: &str) {}
        fn emit_info(&self, _: &str) {}
    }

    struct NullProvider;
    #[async_trait::async_trait]
    impl LlmProvider for NullProvider {
        async fn stream(&self, _: &LlmRequest) -> Result<Receiver<LlmEvent>, ProviderError> {
            let (_tx, rx) = channel(1);
            Ok(rx)
        }
    }

    fn make_engine() -> AgentEngine {
        AgentEngine {
            provider: Arc::new(NullProvider),
            model: "test-model".to_string(),
            max_tokens: Some(4096),
            thinking: None,
            compat: ProviderCompat::anthropic_defaults(),
            system_prompt: String::new(),
            reasoning_effort: None,
            messages: vec![],
            total_usage: Default::default(),
            msg_id: String::new(),
            pending_turn_id: None,
            pending_turn_origin: None,
            current_turn_id: None,
            max_turns_per_run: Some(10),
            max_tool_call_malformed_turns: 3,
            max_tool_call_failure_turns: 3,
            tools: ToolRegistry::new(),
            tool_policy: Default::default(),
            confirmer: Arc::new(Mutex::new(ToolConfirmer::new(true, vec![]))),
            allow_list: vec![],
            hooks: None,
            session_manager: None,
            current_session: None,
            output: Arc::new(NullOutput),
            approval_manager: None,
            subagent_approval: Default::default(),
            ask_manager: None,
            protocol_writer: None,
            cancel_flag: None,
            subagent_notifier: None,
            fork_snapshot_slot: None,
            fork_denied_tools: Default::default(),
            compact_config: CompactConfig::default(),
            compact_state: CompactState::new(),
            context_state: Default::default(),
            prompt_usage: Default::default(),
            compact_level: CompactLevel::default(),
            toon_enabled: false,
            plan_state: Default::default(),
            plan_active_flag: None,
            plan_approval_manager: None,
            workspace: Default::default(),
            plan_directory: Default::default(),
            cache_detector: CacheBreakDetector::new(),
            memory_recall: Default::default(),
            session_memory: Default::default(),
            commands: default_registry(),
        }
    }

    #[tokio::test]
    async fn handle_command_quit() {
        let mut engine = make_engine();
        let err = engine.handle_command("/quit").await.unwrap_err();
        assert!(matches!(err, AgentError::UserAborted));
    }

    #[tokio::test]
    async fn handle_command_exit_alias() {
        let mut engine = make_engine();
        let err = engine.handle_command("/exit").await.unwrap_err();
        assert!(matches!(err, AgentError::UserAborted));
    }

    #[tokio::test]
    async fn handle_command_unknown() {
        let mut engine = make_engine();
        let result = engine.handle_command("/nonexistent").await.unwrap();
        assert!(result.is_none());
    }

    #[tokio::test]
    async fn handle_command_clear() {
        let mut engine = make_engine();
        engine.messages.push(Message::new(
            Role::User,
            vec![ContentBlock::Text {
                text: "hello".to_string(),
            }],
        ));
        assert_eq!(engine.messages.len(), 1);

        let result = engine.handle_command("/clear").await;
        let result = result.unwrap().expect("clear command should be handled");
        assert_eq!(result.turns, 0);
        assert!(engine.messages.is_empty());
        assert_eq!(engine.compact_state.last_input_tokens, 0);
    }

    #[tokio::test]
    async fn handle_context_command_is_read_only() {
        let mut engine = make_engine();
        engine.context_state.context_usage = 42_000;
        let before = engine.context_state.clone();

        let result = engine
            .handle_command("/context all")
            .await
            .unwrap()
            .expect("context command should be handled");

        assert_eq!(result.turns, 0);
        assert_eq!(engine.context_state, before);
        assert!(engine.messages.is_empty());
    }

    #[tokio::test]
    async fn handle_command_with_args() {
        let mut engine = make_engine();
        let result = engine
            .handle_command("/help compact")
            .await
            .unwrap()
            .expect("help command should be handled");
        assert_eq!(result.turns, 0);
    }

    #[tokio::test]
    async fn handle_command_not_a_command() {
        let mut engine = make_engine();
        let result = engine.handle_command("hello world").await.unwrap();
        assert!(result.is_none());
    }

    #[tokio::test]
    async fn run_intercepts_help_returns_zero_turns() {
        let mut engine = make_engine();
        let result = engine.run("/help", "msg-1").await.unwrap();
        assert_eq!(result.turns, 0);
        assert_eq!(result.usage.input_tokens, 0);
    }

    #[tokio::test]
    async fn run_intercepts_quit_returns_user_aborted() {
        let mut engine = make_engine();
        let err = engine.run("/quit", "msg-1").await.unwrap_err();
        assert!(matches!(err, AgentError::UserAborted));
    }

    #[tokio::test]
    async fn run_with_blocks_intercepts_single_text_context_command() {
        let mut engine = make_engine();
        let result = engine
            .run_with_blocks(
                vec![ContentBlock::Text {
                    text: "/context".into(),
                }],
                "msg-context",
            )
            .await
            .unwrap();

        assert_eq!(result.turns, 0);
        assert!(engine.messages.is_empty());
    }

    #[test]
    fn slash_command_list_returns_all() {
        let engine = make_engine();
        let list = engine.slash_command_list();
        assert!(list.len() >= 5);
        let names: Vec<&str> = list.iter().map(|(n, _)| n.as_str()).collect();
        assert!(names.contains(&"help"));
        assert!(names.contains(&"compact"));
        assert!(names.contains(&"context"));
        assert!(names.contains(&"clear"));
        assert!(names.contains(&"quit"));
    }

    // --- run() text-only behavior ---

    struct SingleResponseProvider;
    #[async_trait]
    impl LlmProvider for SingleResponseProvider {
        async fn stream(&self, _: &LlmRequest) -> Result<Receiver<LlmEvent>, ProviderError> {
            let (tx, rx) = channel(2);
            let _ = tx.send(LlmEvent::TextDelta("hello".to_string())).await;
            let _ = tx
                .send(LlmEvent::Done {
                    stop_reason: StopReason::EndTurn,
                    usage: TokenUsage::default(),
                })
                .await;
            Ok(rx)
        }
    }

    #[derive(Default)]
    struct RetryingToolProvider {
        requests: Mutex<Vec<LlmRequest>>,
    }

    #[async_trait]
    impl LlmProvider for RetryingToolProvider {
        async fn stream(&self, request: &LlmRequest) -> Result<Receiver<LlmEvent>, ProviderError> {
            let request_index = {
                let mut requests = self.requests.lock().unwrap();
                let request_index = requests.len();
                requests.push(request.clone());
                request_index
            };
            let (tx, rx) = channel(5);

            if request_index < 3 {
                let _ = tx.send(LlmEvent::TextDelta("I will retry".to_string())).await;
                let _ = tx
                    .send(LlmEvent::ToolUse {
                        id: format!("failed-call-{request_index}"),
                        name: "FailingTool".to_string(),
                        input: json!({ "resource": "same" }),
                        extra: None,
                    })
                    .await;
                let _ = tx
                    .send(LlmEvent::ToolUse {
                        id: format!("successful-call-{request_index}"),
                        name: "SuccessfulTool".to_string(),
                        input: json!({ "resource": request_index }),
                        extra: None,
                    })
                    .await;
                let _ = tx
                    .send(LlmEvent::Done {
                        stop_reason: StopReason::ToolUse,
                        usage: TokenUsage::default(),
                    })
                    .await;
            } else {
                let _ = tx
                    .send(LlmEvent::TextDelta(
                        "The tool is blocked; please resolve its error before retrying.".to_string(),
                    ))
                    .await;
                let _ = tx
                    .send(LlmEvent::Done {
                        stop_reason: StopReason::EndTurn,
                        usage: TokenUsage::default(),
                    })
                    .await;
            }

            Ok(rx)
        }
    }

    struct FailingTool {
        executions: Arc<AtomicUsize>,
    }

    #[async_trait]
    impl Tool for FailingTool {
        fn name(&self) -> &str {
            "FailingTool"
        }

        fn description(&self) -> &str {
            "always fails for loop-guard testing"
        }

        fn input_schema(&self) -> Value {
            json!({ "type": "object" })
        }

        fn is_concurrency_safe(&self, _: &Value) -> bool {
            true
        }

        async fn execute(&self, _: Value) -> ToolResult {
            self.executions.fetch_add(1, Ordering::SeqCst);
            ToolResult {
                content: "resource remains unavailable".to_string(),
                is_error: true,
            }
        }

        fn category(&self) -> ToolCategory {
            ToolCategory::Info
        }
    }

    struct SuccessfulTool {
        executions: Arc<AtomicUsize>,
    }

    #[async_trait]
    impl Tool for SuccessfulTool {
        fn name(&self) -> &str {
            "SuccessfulTool"
        }

        fn description(&self) -> &str {
            "always succeeds for loop-guard testing"
        }

        fn input_schema(&self) -> Value {
            json!({ "type": "object" })
        }

        fn is_concurrency_safe(&self, _: &Value) -> bool {
            true
        }

        async fn execute(&self, _: Value) -> ToolResult {
            self.executions.fetch_add(1, Ordering::SeqCst);
            ToolResult {
                content: "progress recorded".to_string(),
                is_error: false,
            }
        }

        fn category(&self) -> ToolCategory {
            ToolCategory::Info
        }
    }

    fn make_engine_with_provider(provider: Arc<dyn LlmProvider>) -> AgentEngine {
        let mut engine = make_engine();
        engine.provider = provider;
        engine.max_turns_per_run = Some(1);
        engine
    }

    #[tokio::test]
    async fn run_treats_aion_files_marker_as_plain_text() {
        let mut engine = make_engine_with_provider(Arc::new(SingleResponseProvider));
        let input = "discuss [[AION_FILES]] and file.txt";
        let _ = engine.run(input, "msg-1").await;

        let user_msg = engine
            .messages
            .iter()
            .find(|m| m.role == Role::User)
            .expect("user message");
        assert_eq!(user_msg.content.len(), 1);
        match &user_msg.content[0] {
            ContentBlock::Text { text } => assert_eq!(text, input),
            _ => panic!("expected plain text block, got {:?}", user_msg.content[0]),
        }
    }

    #[tokio::test]
    async fn visible_retry_text_and_successful_tools_do_not_reset_repeated_failure() {
        let provider = Arc::new(RetryingToolProvider::default());
        let failed_executions = Arc::new(AtomicUsize::new(0));
        let successful_executions = Arc::new(AtomicUsize::new(0));
        let mut engine = make_engine_with_provider(provider.clone());
        engine.max_turns_per_run = Some(10);
        engine.tools.register(Box::new(FailingTool {
            executions: failed_executions.clone(),
        }));
        engine.tools.register(Box::new(SuccessfulTool {
            executions: successful_executions.clone(),
        }));

        let result = engine.run("finish the task", "msg-tool-loop").await.unwrap();

        assert_eq!(failed_executions.load(Ordering::SeqCst), 3);
        assert_eq!(successful_executions.load(Ordering::SeqCst), 3);
        assert_eq!(result.stop_reason, StopReason::EndTurn);
        assert_eq!(result.turns, 3);
        assert!(result.text.contains("tool is blocked"));

        let requests = provider.requests.lock().unwrap();
        assert_eq!(requests.len(), 4);
        assert!(requests[..3].iter().all(|request| !request.tools.is_empty()));
        assert!(requests[3].tools.is_empty());
        assert!(requests[2].messages.iter().any(|message| {
            message.content.iter().any(|block| {
                matches!(
                    block,
                    ContentBlock::ToolResult { content, is_error: true, .. }
                        if content.contains("same tool call has failed 2/3 times")
                )
            })
        }));
        assert!(requests[3].messages.iter().any(|message| {
            message.content.iter().any(|block| {
                matches!(
                    block,
                    ContentBlock::ToolResult { content, is_error: true, .. }
                        if content.contains("resource remains unavailable")
                )
            })
        }));
    }

    #[tokio::test]
    async fn run_with_blocks_accepts_image_blocks() {
        let mut engine = make_engine_with_provider(Arc::new(SingleResponseProvider));
        engine.compat.image_input = Some(ImageInputCapability::Supported);
        let blocks = vec![
            ContentBlock::Text {
                text: "look at this".to_string(),
            },
            ContentBlock::Image {
                image_url: ImageUrl {
                    url: "data:image/png;base64,abcd".to_string(),
                },
            },
        ];
        let _ = engine.run_with_blocks(blocks.clone(), "msg-2").await;

        let user_msg = engine
            .messages
            .iter()
            .find(|m| m.role == Role::User)
            .expect("user message");
        assert_eq!(user_msg.content.len(), 2);
        assert!(matches!(user_msg.content[0], ContentBlock::Text { .. }));
        assert!(matches!(user_msg.content[1], ContentBlock::Image { .. }));
    }

    #[tokio::test]
    async fn run_with_blocks_keeps_unsupported_image_in_history() {
        let mut engine = make_engine_with_provider(Arc::new(SingleResponseProvider));
        engine.compat.image_input = Some(ImageInputCapability::Unsupported);
        let blocks = vec![ContentBlock::Image {
            image_url: ImageUrl {
                url: "data:image/png;base64,abcd".to_owned(),
            },
        }];

        engine.run_with_blocks(blocks, "msg-3").await.unwrap();

        assert!(engine.messages.iter().any(|message| {
            message
                .content
                .iter()
                .any(|block| matches!(block, ContentBlock::Image { .. }))
        }));
    }

    #[test]
    fn build_request_omits_invalid_image_without_mutating_history() {
        let mut engine = make_engine();
        engine.compat.image_input = Some(ImageInputCapability::Supported);
        engine.messages.push(Message::new(
            Role::User,
            vec![ContentBlock::Image {
                image_url: ImageUrl {
                    url: "data:image/png;base64,!!!".to_owned(),
                },
            }],
        ));

        let request = engine.build_request(TurnKind::Normal);

        assert!(matches!(request.messages[0].content[0], ContentBlock::Text { .. }));
        assert!(matches!(engine.messages[0].content[0], ContentBlock::Image { .. }));
    }

    #[test]
    fn model_switch_projects_historical_snapshot_for_current_capability() {
        let mut engine = make_engine();
        engine.compat.image_input = Some(ImageInputCapability::Supported);
        engine.messages.push(Message::new(
            Role::User,
            vec![
                ContentBlock::Text {
                    text: "Attachment path: /tmp/image.png".to_owned(),
                },
                ContentBlock::Image {
                    image_url: ImageUrl {
                        url: "data:image/png;base64,abcd".to_owned(),
                    },
                },
            ],
        ));
        engine.model = "text-only-model".to_owned();
        engine.compat.image_input = Some(ImageInputCapability::Unsupported);

        let request = engine.build_request(TurnKind::Normal);

        assert_eq!(request.model, "text-only-model");
        assert!(
            request.messages[0]
                .content
                .iter()
                .all(|block| !matches!(block, ContentBlock::Image { .. }))
        );
        assert!(
            request.messages[0]
                .content
                .iter()
                .any(|block| matches!(block, ContentBlock::Text { text } if text.contains("/tmp/image.png")))
        );
        assert!(
            request.messages[0]
                .content
                .iter()
                .any(|block| matches!(block, ContentBlock::Text { text } if text.contains("does not support vision")))
        );
        assert_eq!(engine.messages.len(), 1);
        assert!(
            engine.messages[0]
                .content
                .iter()
                .any(|block| matches!(block, ContentBlock::Image { .. }))
        );
    }

    #[test]
    fn unknown_capability_uses_text_only_request_projection() {
        let mut engine = make_engine();
        engine.messages.push(Message::new(
            Role::User,
            vec![ContentBlock::Image {
                image_url: ImageUrl {
                    url: "data:image/png;base64,abcd".to_owned(),
                },
            }],
        ));

        let request = engine.build_request(TurnKind::Normal);

        assert!(matches!(request.messages[0].content[0], ContentBlock::Text { .. }));
        assert!(matches!(engine.messages[0].content[0], ContentBlock::Image { .. }));
    }
}

// ---------------------------------------------------------------------------
// Refactor unit tests — merge_tool_results() / TurnGuards
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests_loop_helpers {
    use aion_types::message::{ContentBlock, StopReason, TokenUsage};
    use serde_json::json;

    use super::{AgentError, build_assistant_content, merge_tool_results, tool_call_malformed_fingerprint};
    use crate::stream::StreamOutcome;
    use crate::tool_call::{
        DEFAULT_MAX_ALL_ERROR_TOOL_ROUNDS, DEFAULT_MAX_TOOL_CALL_FAILURE, DeniedToolCall, ToolCallDenialReason,
        ToolCallFailureFingerprint, ToolCallMalformedReason, tool_call_failure_fingerprint,
    };
    use crate::turn::{FinalizationReason, ToolLoopWarning, TurnGuardAction, TurnGuards, TurnKind, TurnOutcome};

    fn tool_use(id: &str, name: &str) -> ContentBlock {
        tool_use_with_input(id, name, json!({}))
    }

    fn tool_use_with_input(id: &str, name: &str, input: serde_json::Value) -> ContentBlock {
        ContentBlock::ToolUse {
            id: id.to_string(),
            name: name.to_string(),
            input,
            extra: None,
        }
    }

    fn failed_exec_fingerprint() -> Option<ToolCallFailureFingerprint> {
        tool_call_failure_fingerprint(&[tool_use("call", "ExecCommand")])
    }

    fn executed_result(id: &str) -> ContentBlock {
        ContentBlock::ToolResult {
            tool_use_id: id.to_string(),
            content: format!("ok:{id}"),
            is_error: false,
        }
    }

    /// Mixed malformed + executable calls must re-interleave so each result
    /// lands at its originating call's index, with executed results consumed
    /// in order for the non-malformed slots.
    #[test]
    fn merge_interleaves_malformed_and_executed_in_call_order() {
        let calls = vec![tool_use("bad", ""), tool_use("ok1", "Read"), tool_use("ok2", "Glob")];
        let reasons = vec![Some(ToolCallMalformedReason::EmptyFunctionName), None, None];
        let executed = vec![executed_result("ok1"), executed_result("ok2")];
        let modifiers = vec![None, None];

        let denied = vec![None, None, None];
        let (results, mods) = merge_tool_results(&calls, &reasons, &denied, executed, modifiers);

        assert_eq!(results.len(), 3);
        // Slot 0: synthetic malformed error result for "bad".
        assert!(matches!(
            &results[0],
            ContentBlock::ToolResult { tool_use_id, is_error: true, .. } if tool_use_id == "bad"
        ));
        // Slots 1,2: executed results, consumed in order.
        assert!(matches!(
            &results[1],
            ContentBlock::ToolResult { tool_use_id, is_error: false, .. } if tool_use_id == "ok1"
        ));
        assert!(matches!(
            &results[2],
            ContentBlock::ToolResult { tool_use_id, is_error: false, .. } if tool_use_id == "ok2"
        ));
        assert_eq!(mods.len(), 3);
    }

    #[test]
    fn merge_all_malformed_needs_no_executed_results() {
        let calls = vec![tool_use("bad1", ""), tool_use("bad2", "")];
        let reasons = vec![
            Some(ToolCallMalformedReason::EmptyFunctionName),
            Some(ToolCallMalformedReason::EmptyFunctionName),
        ];

        let denied = vec![None, None];
        let (results, mods) = merge_tool_results(&calls, &reasons, &denied, Vec::new(), Vec::new());

        assert_eq!(results.len(), 2);
        assert!(
            results
                .iter()
                .all(|r| matches!(r, ContentBlock::ToolResult { is_error: true, .. }))
        );
        assert!(mods.iter().all(Option::is_none));
    }

    #[test]
    fn merge_interleaves_policy_denial_without_executing_it() {
        let calls = vec![tool_use("denied", "ExecCommand"), tool_use("ok", "Read")];
        let reasons = vec![None, None];
        let denied = vec![
            Some(DeniedToolCall {
                name: "ExecCommand".to_string(),
                reason: ToolCallDenialReason::Policy,
            }),
            None,
        ];
        let executed = vec![executed_result("ok")];

        let (results, mods) = merge_tool_results(&calls, &reasons, &denied, executed, vec![None]);

        assert!(matches!(
            &results[0],
            ContentBlock::ToolResult {
                tool_use_id,
                content,
                is_error: true,
            } if tool_use_id == "denied" && content.contains("not available")
        ));
        assert!(matches!(
            &results[1],
            ContentBlock::ToolResult { tool_use_id, is_error: false, .. } if tool_use_id == "ok"
        ));
        assert!(mods.iter().all(Option::is_none));
    }

    #[test]
    fn turn_budget_reached_respects_limit_and_none() {
        let mut guards = TurnGuards::new(Some(2), 3, DEFAULT_MAX_TOOL_CALL_FAILURE);
        assert_eq!(guards.turn_budget_reached(), None);
        guards.record_counted_turn();
        guards.record_counted_turn();
        assert_eq!(guards.turn_budget_reached(), Some(2));

        // No limit configured → never reached.
        let mut unlimited = TurnGuards::new(None, 3, DEFAULT_MAX_TOOL_CALL_FAILURE);
        for _ in 0..1_000 {
            unlimited.record_counted_turn();
        }
        assert_eq!(unlimited.turn_budget_reached(), None);
    }

    #[test]
    fn after_tool_round_warns_then_finalizes_repeated_exact_failure() {
        let mut guards = TurnGuards::new(Some(100), 3, DEFAULT_MAX_TOOL_CALL_FAILURE);
        assert!(matches!(
            guards.after_tool_round(None, failed_exec_fingerprint(), true),
            TurnGuardAction::Continue
        ));
        assert!(matches!(
            guards.after_tool_round(None, failed_exec_fingerprint(), true),
            TurnGuardAction::Warn(ToolLoopWarning::ExactFailure { count: 2, limit: 3 })
        ));
        assert!(matches!(
            guards.after_tool_round(None, failed_exec_fingerprint(), true),
            TurnGuardAction::Finalize(FinalizationReason::ToolFailure)
        ));
    }

    #[test]
    fn after_tool_round_resets_tool_call_failure_streak_on_success() {
        let mut guards = TurnGuards::new(Some(100), 3, DEFAULT_MAX_TOOL_CALL_FAILURE);
        assert!(matches!(
            guards.after_tool_round(None, failed_exec_fingerprint(), true),
            TurnGuardAction::Continue
        ));
        // A non-error tool round resets the streak.
        assert!(matches!(
            guards.after_tool_round(None, None, false),
            TurnGuardAction::Continue
        ));
        assert_eq!(guards.tool_call_failure_count(), 0);
        assert_eq!(guards.all_error_tool_round_count(), 0);
        // So a single subsequent tool-call-failure round must not trip the breaker.
        assert!(matches!(
            guards.after_tool_round(None, failed_exec_fingerprint(), true),
            TurnGuardAction::Continue
        ));
    }

    #[test]
    fn after_tool_round_tracks_repeated_failure_across_mixed_success_rounds() {
        let mut guards = TurnGuards::new(Some(100), 3, DEFAULT_MAX_TOOL_CALL_FAILURE);

        assert!(matches!(
            guards.after_tool_round(None, failed_exec_fingerprint(), false),
            TurnGuardAction::Continue
        ));
        assert!(matches!(
            guards.after_tool_round(None, failed_exec_fingerprint(), false),
            TurnGuardAction::Warn(ToolLoopWarning::ExactFailure { count: 2, limit: 3 })
        ));
        assert!(matches!(
            guards.after_tool_round(None, failed_exec_fingerprint(), false),
            TurnGuardAction::Finalize(FinalizationReason::ToolFailure)
        ));
    }

    #[test]
    fn after_tool_round_does_not_trip_exact_breaker_for_different_tool_inputs() {
        let mut guards = TurnGuards::new(Some(100), 3, DEFAULT_MAX_TOOL_CALL_FAILURE);

        for index in 0..2 {
            let fingerprint = tool_call_failure_fingerprint(&[tool_use_with_input(
                &format!("call-{index}"),
                "ExecCommand",
                json!({ "cmd": format!("command-{index}") }),
            )]);

            assert!(matches!(
                guards.after_tool_round(None, fingerprint, true),
                TurnGuardAction::Continue
            ));
            assert_eq!(guards.tool_call_failure_count(), 1);
        }
    }

    #[test]
    fn after_tool_round_warns_then_finalizes_variable_all_error_rounds() {
        let mut guards = TurnGuards::new(Some(100), 3, DEFAULT_MAX_TOOL_CALL_FAILURE);

        for index in 1..=DEFAULT_MAX_ALL_ERROR_TOOL_ROUNDS {
            let fingerprint = tool_call_failure_fingerprint(&[tool_use_with_input(
                &format!("call-{index}"),
                "ExecCommand",
                json!({ "cmd": format!("unique-command-{index}") }),
            )]);
            let action = guards.after_tool_round(None, fingerprint, true);

            match index {
                3 => assert!(matches!(
                    action,
                    TurnGuardAction::Warn(ToolLoopWarning::AllErrorRounds { count: 3, limit: 8 })
                )),
                DEFAULT_MAX_ALL_ERROR_TOOL_ROUNDS => assert!(matches!(
                    action,
                    TurnGuardAction::Finalize(FinalizationReason::ToolFailure)
                )),
                _ => assert!(matches!(action, TurnGuardAction::Continue)),
            }
        }
    }

    #[test]
    fn after_tool_round_warns_then_finalizes_alternating_cycle() {
        let mut guards = TurnGuards::new(Some(100), 3, DEFAULT_MAX_TOOL_CALL_FAILURE);

        for index in 0..6 {
            let variant = index % 2;
            let fingerprint = tool_call_failure_fingerprint(&[tool_use_with_input(
                &format!("call-{index}"),
                "ExecCommand",
                json!({ "cmd": format!("command-{variant}") }),
            )]);
            let action = guards.after_tool_round(None, fingerprint, true);

            match index {
                2 => assert!(matches!(
                    action,
                    TurnGuardAction::Warn(ToolLoopWarning::AllErrorRounds { .. })
                )),
                3 => assert!(matches!(
                    action,
                    TurnGuardAction::Warn(ToolLoopWarning::Cycle {
                        period: 2,
                        repetitions: 2,
                        limit: 3,
                    })
                )),
                5 => assert!(matches!(
                    action,
                    TurnGuardAction::Finalize(FinalizationReason::ToolFailure)
                )),
                _ => assert!(matches!(action, TurnGuardAction::Continue)),
            }
        }
    }

    #[test]
    fn zero_failure_limit_disables_all_tool_failure_guards() {
        let mut guards = TurnGuards::new(Some(100), 3, 0);

        for _ in 0..20 {
            assert!(matches!(
                guards.after_tool_round(None, failed_exec_fingerprint(), true),
                TurnGuardAction::Continue
            ));
        }
    }

    #[test]
    fn after_tool_round_requests_finalize_when_budget_is_exhausted() {
        let mut guards = TurnGuards::new(Some(1), 3, DEFAULT_MAX_TOOL_CALL_FAILURE);
        guards.record_counted_turn();
        assert!(matches!(
            guards.after_tool_round(None, None, false),
            TurnGuardAction::Finalize(FinalizationReason::TurnBudget)
        ));
    }

    #[test]
    fn after_tool_round_stop_breaker_takes_priority_over_finalize() {
        let mut guards = TurnGuards::new(Some(1), 1, DEFAULT_MAX_TOOL_CALL_FAILURE);
        guards.record_counted_turn();

        let calls = vec![tool_use("bad", "")];
        let reasons = vec![Some(ToolCallMalformedReason::EmptyFunctionName)];
        let fingerprint = tool_call_malformed_fingerprint(&calls, &reasons);

        assert!(matches!(
            guards.after_tool_round(fingerprint, None, false),
            TurnGuardAction::Stop(AgentError::ToolCallMalformed { count: 1, limit: 1 })
        ));
    }

    #[test]
    fn turn_kind_finalization_has_control_prompt_and_disables_tools() {
        assert!(TurnKind::Normal.control_prompt().is_none());
        assert!(!TurnKind::Normal.disable_tools());
        assert_eq!(TurnKind::Normal.diagnostic_phase(), "normal");

        let kind = TurnKind::Finalization(FinalizationReason::TurnBudget);
        assert!(kind.disable_tools());
        assert_eq!(kind.diagnostic_phase(), "turn_budget_finalization");
        assert!(
            kind.control_prompt()
                .expect("finalization must have a control prompt")
                .contains("Do not call any more tools")
        );
    }

    #[test]
    fn retry_guards_each_allow_exactly_one_attempt_per_run() {
        let mut guards = TurnGuards::new(None, 3, DEFAULT_MAX_TOOL_CALL_FAILURE);
        assert!(guards.allow_max_tokens_reasoning_retry());
        assert!(!guards.allow_max_tokens_reasoning_retry());
        // The empty-final retry budget is independent and also single-use.
        assert!(guards.allow_empty_final_retry());
        assert!(!guards.allow_empty_final_retry());
        assert!(!guards.allow_max_tokens_reasoning_retry());
    }

    #[test]
    fn turn_kind_max_tokens_prompt_names_truncation() {
        let kind = TurnKind::Finalization(FinalizationReason::MaxTokens);
        let prompt = kind
            .control_prompt()
            .expect("max token continuation must have a prompt");

        assert_eq!(kind.diagnostic_phase(), "max_tokens_finalization");
        assert!(prompt.contains("previous response was cut off"));
        assert!(prompt.contains("Finish the answer"));
    }

    #[test]
    fn turn_kind_tool_failure_prompt_explains_blocker_and_disables_tools() {
        let kind = TurnKind::Finalization(FinalizationReason::ToolFailure);
        let prompt = kind
            .control_prompt()
            .expect("tool failure finalization must have a prompt");

        assert!(kind.disable_tools());
        assert_eq!(kind.diagnostic_phase(), "tool_failure_finalization");
        assert!(prompt.contains("Do not call any more tools"));
        assert!(prompt.contains("concrete blocker"));
        assert!(prompt.contains("Do not mention internal retry counters"));
    }

    #[test]
    fn turn_kind_empty_final_prompt_requests_visible_answer() {
        let kind = TurnKind::Finalization(FinalizationReason::EmptyFinal);
        let prompt = kind.control_prompt().expect("empty final nudge must have a prompt");

        assert_eq!(kind.diagnostic_phase(), "empty_final_retry");
        assert!(prompt.contains("visible answer text"));
        assert!(prompt.contains("Do not send reasoning only"));
    }

    fn stream_outcome(assistant_text: &str, stop_reason: StopReason, tool_calls: Vec<ContentBlock>) -> StreamOutcome {
        StreamOutcome {
            assistant_text: assistant_text.to_string(),
            thinking_text: String::new(),
            thinking_signature: None,
            provider_items: Vec::new(),
            tool_calls,
            stop_reason,
            usage: TokenUsage::default(),
        }
    }

    #[test]
    fn turn_outcome_classifies_tool_round_before_final_text() {
        let outcome = stream_outcome(
            "I will inspect this.",
            StopReason::EndTurn,
            vec![tool_use("call-1", "Read")],
        );

        assert!(matches!(TurnOutcome::from_stream(outcome), TurnOutcome::ToolRound(_)));
    }

    #[test]
    fn assistant_content_keeps_provider_items_before_visible_content() {
        let mut outcome = stream_outcome("Done", StopReason::ToolUse, vec![tool_use("call-1", "Read")]);
        outcome.provider_items.push(ContentBlock::ProviderItem {
            provider: "openai_responses".to_string(),
            item: json!({"id": "rs_1", "type": "reasoning"}),
        });

        let content = build_assistant_content(&outcome);

        assert!(matches!(content[0], ContentBlock::ProviderItem { .. }));
        assert!(matches!(content[1], ContentBlock::Text { .. }));
        assert!(matches!(content[2], ContentBlock::ToolUse { .. }));
    }

    #[test]
    fn turn_outcome_classifies_visible_end_turn_as_final() {
        let outcome = stream_outcome("Done", StopReason::EndTurn, Vec::new());

        assert!(matches!(TurnOutcome::from_stream(outcome), TurnOutcome::Final(_)));
    }

    #[test]
    fn turn_outcome_classifies_max_tokens_as_truncated_even_with_text() {
        let outcome = stream_outcome("I will now write the file", StopReason::MaxTokens, Vec::new());

        assert!(matches!(TurnOutcome::from_stream(outcome), TurnOutcome::Truncated(_)));
    }

    #[test]
    fn turn_outcome_classifies_empty_end_turn_as_empty_final() {
        let outcome = stream_outcome("   ", StopReason::EndTurn, Vec::new());

        assert!(matches!(TurnOutcome::from_stream(outcome), TurnOutcome::EmptyFinal(_)));
    }
}

#[cfg(test)]
mod tests_tool_policy_enforcement {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};

    use aion_protocol::events::ToolCategory;
    use aion_providers::error::ProviderError;
    use aion_providers::provider::LlmProvider;
    use aion_tools::Tool;
    use aion_tools::registry::ToolRegistry;
    use aion_types::llm::{LlmEvent, LlmRequest};
    use aion_types::message::{ContentBlock, ImageInputCapability};
    use aion_types::tool::ToolResult;
    use async_trait::async_trait;
    use serde_json::{Value, json};

    use super::{AgentEngine, CacheBreakDetector, CompactLevel, CompactState, ProviderCompat};
    use crate::commands::default_registry;
    use crate::confirm::ToolConfirmer;
    use crate::output::OutputSink;
    use crate::tool_policy::ToolPolicy;
    use crate::turn::TurnKind;

    struct NullOutput;

    impl OutputSink for NullOutput {
        fn emit_text_delta(&self, _: &str, _: &str) {}
        fn emit_thinking(&self, _: &str, _: &str) {}
        fn emit_tool_call(&self, _: &str, _: &str, _: &str) {}
        fn emit_tool_result(&self, _: &str, _: &str, _: bool, _: &str) {}
        fn emit_stream_start(&self, _: &str) {}
        fn emit_stream_end(&self, _: &str, _: usize, _: u64, _: u64, _: u64, _: u64) {}
        fn emit_error(&self, _: &str) {}
        fn emit_info(&self, _: &str) {}
    }

    struct NullProvider;

    #[async_trait]
    impl LlmProvider for NullProvider {
        async fn stream(&self, _: &LlmRequest) -> Result<tokio::sync::mpsc::Receiver<LlmEvent>, ProviderError> {
            let (_tx, rx) = tokio::sync::mpsc::channel(1);
            Ok(rx)
        }
    }

    struct CountingTool {
        name: &'static str,
        executions: Arc<AtomicUsize>,
        requires_image_input: bool,
    }

    #[async_trait]
    impl Tool for CountingTool {
        fn name(&self) -> &str {
            self.name
        }

        fn description(&self) -> &str {
            "count executions"
        }

        fn input_schema(&self) -> Value {
            json!({"type": "object"})
        }

        fn is_concurrency_safe(&self, _: &Value) -> bool {
            true
        }

        async fn execute(&self, _: Value) -> ToolResult {
            self.executions.fetch_add(1, Ordering::SeqCst);
            ToolResult {
                content: "ok".to_string(),
                is_error: false,
            }
        }

        fn requires_image_input(&self) -> bool {
            self.requires_image_input
        }

        fn category(&self) -> ToolCategory {
            ToolCategory::Info
        }
    }

    fn make_engine(read_executions: Arc<AtomicUsize>, exec_executions: Arc<AtomicUsize>) -> AgentEngine {
        let mut tools = ToolRegistry::new();
        tools.register(Box::new(CountingTool {
            name: "Read",
            executions: read_executions,
            requires_image_input: false,
        }));
        tools.register(Box::new(CountingTool {
            name: "ExecCommand",
            executions: exec_executions,
            requires_image_input: false,
        }));

        AgentEngine {
            provider: Arc::new(NullProvider),
            compat: ProviderCompat::anthropic_defaults(),
            thinking: None,
            system_prompt: String::new(),
            model: "test-model".to_string(),
            reasoning_effort: None,
            messages: Vec::new(),
            total_usage: Default::default(),
            msg_id: "test-message".to_string(),
            pending_turn_id: None,
            pending_turn_origin: None,
            current_turn_id: None,
            max_tokens: Some(4096),
            max_turns_per_run: Some(10),
            max_tool_call_malformed_turns: 3,
            max_tool_call_failure_turns: 3,
            tools,
            tool_policy: ToolPolicy::allow_only(["Read"]),
            confirmer: Arc::new(Mutex::new(ToolConfirmer::new(true, vec![]))),
            allow_list: vec![],
            hooks: None,
            session_manager: None,
            current_session: None,
            output: Arc::new(NullOutput),
            approval_manager: None,
            subagent_approval: Default::default(),
            ask_manager: None,
            protocol_writer: None,
            cancel_flag: None,
            subagent_notifier: None,
            fork_snapshot_slot: None,
            fork_denied_tools: Default::default(),
            compact_config: Default::default(),
            compact_state: CompactState::new(),
            context_state: Default::default(),
            prompt_usage: Default::default(),
            compact_level: CompactLevel::default(),
            toon_enabled: false,
            plan_state: Default::default(),
            plan_active_flag: None,
            plan_approval_manager: None,
            workspace: Default::default(),
            plan_directory: Default::default(),
            cache_detector: CacheBreakDetector::new(),
            memory_recall: Default::default(),
            session_memory: Default::default(),
            commands: default_registry(),
        }
    }

    fn tool_use(id: &str, name: &str) -> ContentBlock {
        ContentBlock::ToolUse {
            id: id.to_string(),
            name: name.to_string(),
            input: json!({}),
            extra: None,
        }
    }

    #[test]
    fn build_request_only_advertises_policy_allowed_tools() {
        let mut engine = make_engine(Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)));

        let request = engine.build_request(TurnKind::Normal);
        let tool_names: Vec<_> = request.tools.iter().map(|tool| tool.name.as_str()).collect();

        assert_eq!(tool_names, vec!["Read"]);
    }

    #[test]
    fn build_request_with_deny_policy_advertises_every_tool_except_denied() {
        let mut engine = make_engine(Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)));
        engine.tools.register(Box::new(CountingTool {
            name: "Skill",
            executions: Arc::new(AtomicUsize::new(0)),
            requires_image_input: false,
        }));
        engine.tool_policy = ToolPolicy::deny(["Skill"]);

        let request = engine.build_request(TurnKind::Normal);
        let tool_names: Vec<_> = request.tools.iter().map(|tool| tool.name.as_str()).collect();

        assert!(tool_names.contains(&"Read"), "{tool_names:?}");
        assert!(tool_names.contains(&"ExecCommand"), "{tool_names:?}");
        assert!(
            !tool_names.contains(&"Skill"),
            "denied Skill must not be advertised: {tool_names:?}"
        );
    }

    #[tokio::test]
    async fn execute_tool_round_rejects_denied_skill_and_runs_other_tools() {
        let read_executions = Arc::new(AtomicUsize::new(0));
        let exec_executions = Arc::new(AtomicUsize::new(0));
        let skill_executions = Arc::new(AtomicUsize::new(0));
        let mut engine = make_engine(Arc::clone(&read_executions), Arc::clone(&exec_executions));
        engine.tools.register(Box::new(CountingTool {
            name: "Skill",
            executions: Arc::clone(&skill_executions),
            requires_image_input: false,
        }));
        engine.tool_policy = ToolPolicy::deny(["Skill"]);
        let calls = vec![tool_use("denied-skill", "Skill"), tool_use("allowed-read", "Read")];

        let output = engine.execute_tool_round(&calls).await.unwrap();

        assert_eq!(skill_executions.load(Ordering::SeqCst), 0);
        assert_eq!(read_executions.load(Ordering::SeqCst), 1);
        assert!(matches!(
            &output.tool_results[0],
            ContentBlock::ToolResult { is_error: true, content, .. } if content.contains("not available")
        ));
        assert!(matches!(
            &output.tool_results[1],
            ContentBlock::ToolResult { is_error: false, .. }
        ));
    }

    #[test]
    fn build_request_with_deny_policy_hides_spawn_and_tool_search() {
        let mut engine = make_engine(Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)));
        engine.tools.register(Box::new(CountingTool {
            name: "Spawn",
            executions: Arc::new(AtomicUsize::new(0)),
            requires_image_input: false,
        }));
        engine.tools.register(Box::new(CountingTool {
            name: "ToolSearch",
            executions: Arc::new(AtomicUsize::new(0)),
            requires_image_input: false,
        }));
        engine.tool_policy = ToolPolicy::deny(["Spawn", "ToolSearch"]);

        let request = engine.build_request(TurnKind::Normal);
        let tool_names: Vec<_> = request.tools.iter().map(|tool| tool.name.as_str()).collect();

        assert!(tool_names.contains(&"Read"), "{tool_names:?}");
        assert!(tool_names.contains(&"ExecCommand"), "{tool_names:?}");
        assert!(
            !tool_names.contains(&"Spawn"),
            "denied Spawn must not be advertised: {tool_names:?}"
        );
        assert!(
            !tool_names.contains(&"ToolSearch"),
            "denied ToolSearch must not be advertised: {tool_names:?}"
        );
    }

    #[tokio::test]
    async fn execute_tool_round_rejects_denied_spawn_and_tool_search_and_runs_other_tools() {
        let read_executions = Arc::new(AtomicUsize::new(0));
        let exec_executions = Arc::new(AtomicUsize::new(0));
        let spawn_executions = Arc::new(AtomicUsize::new(0));
        let search_executions = Arc::new(AtomicUsize::new(0));
        let mut engine = make_engine(Arc::clone(&read_executions), Arc::clone(&exec_executions));
        engine.tools.register(Box::new(CountingTool {
            name: "Spawn",
            executions: Arc::clone(&spawn_executions),
            requires_image_input: false,
        }));
        engine.tools.register(Box::new(CountingTool {
            name: "ToolSearch",
            executions: Arc::clone(&search_executions),
            requires_image_input: false,
        }));
        engine.tool_policy = ToolPolicy::deny(["Spawn", "ToolSearch"]);
        let calls = vec![
            tool_use("denied-spawn", "Spawn"),
            tool_use("denied-search", "ToolSearch"),
            tool_use("allowed-read", "Read"),
        ];

        let output = engine.execute_tool_round(&calls).await.unwrap();

        assert_eq!(spawn_executions.load(Ordering::SeqCst), 0);
        assert_eq!(search_executions.load(Ordering::SeqCst), 0);
        assert_eq!(read_executions.load(Ordering::SeqCst), 1);
        for (index, denied_name) in [(0, "Spawn"), (1, "ToolSearch")] {
            assert!(
                matches!(
                    &output.tool_results[index],
                    ContentBlock::ToolResult { is_error: true, content, .. }
                        if content.contains("not available") && content.contains(denied_name)
                ),
                "denied tool result must report {denied_name} as unavailable: {:?}",
                output.tool_results[index]
            );
        }
        assert!(matches!(
            &output.tool_results[2],
            ContentBlock::ToolResult { is_error: false, .. }
        ));
    }

    #[test]
    fn build_request_only_advertises_image_tool_to_supported_models() {
        let image_executions = Arc::new(AtomicUsize::new(0));
        let mut engine = make_engine(Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)));
        engine.tools.register(Box::new(CountingTool {
            name: "ViewImage",
            executions: image_executions,
            requires_image_input: true,
        }));
        engine.tool_policy = ToolPolicy::allow_only(["Read", "ViewImage"]);
        engine.compat.image_input = Some(ImageInputCapability::Unsupported);

        let text_only_request = engine.build_request(TurnKind::Normal);
        assert!(text_only_request.tools.iter().all(|tool| tool.name != "ViewImage"));

        engine.compat.image_input = Some(ImageInputCapability::Supported);
        let vision_request = engine.build_request(TurnKind::Normal);
        assert!(vision_request.tools.iter().any(|tool| tool.name == "ViewImage"));
    }

    #[tokio::test]
    async fn execute_tool_round_rejects_denied_tools_before_execution() {
        let read_executions = Arc::new(AtomicUsize::new(0));
        let exec_executions = Arc::new(AtomicUsize::new(0));
        let mut engine = make_engine(Arc::clone(&read_executions), Arc::clone(&exec_executions));
        let calls = vec![tool_use("denied", "ExecCommand"), tool_use("allowed", "Read")];

        let output = engine.execute_tool_round(&calls).await.unwrap();

        assert_eq!(exec_executions.load(Ordering::SeqCst), 0);
        assert_eq!(read_executions.load(Ordering::SeqCst), 1);
        assert!(matches!(
            &output.tool_results[0],
            ContentBlock::ToolResult { is_error: true, content, .. } if content.contains("not available")
        ));
        assert!(matches!(
            &output.tool_results[1],
            ContentBlock::ToolResult { is_error: false, .. }
        ));
        assert!(!output.all_tool_results_error);
        assert!(output.tool_call_failure_fingerprint.is_some());
    }

    #[tokio::test]
    async fn read_image_is_capability_denied_while_text_read_still_works() {
        let read_executions = Arc::new(AtomicUsize::new(0));
        let exec_executions = Arc::new(AtomicUsize::new(0));
        let mut engine = make_engine(read_executions, exec_executions);
        engine.tools = ToolRegistry::new();
        engine.tools.register(Box::new(aion_tools::read::ReadTool::new(None)));
        engine.tool_policy = ToolPolicy::default();
        engine.compat.image_input = Some(ImageInputCapability::Unsupported);

        let dir = tempfile::tempdir().unwrap();
        let text_path = dir.path().join("note.txt");
        std::fs::write(&text_path, "hello text\n").unwrap();
        let image_path = dir.path().join("pic.png");
        std::fs::write(&image_path, b"\x89PNG\r\n\x1a\nfakedata").unwrap();

        let calls = vec![
            ContentBlock::ToolUse {
                id: "img".into(),
                name: "Read".into(),
                input: json!({ "file_path": image_path.to_str().unwrap() }),
                extra: None,
            },
            ContentBlock::ToolUse {
                id: "txt".into(),
                name: "Read".into(),
                input: json!({ "file_path": text_path.to_str().unwrap() }),
                extra: None,
            },
        ];

        let output = engine.execute_tool_round(&calls).await.unwrap();

        assert!(
            matches!(
                &output.tool_results[0],
                ContentBlock::ToolResult { is_error: true, content, .. }
                    if content.contains("Image input is not supported")
            ),
            "image Read on a non-vision model must be rejected explicitly: {:?}",
            output.tool_results[0]
        );
        assert!(
            matches!(
                &output.tool_results[1],
                ContentBlock::ToolResult { is_error: false, content, .. }
                    if content.contains("hello text")
            ),
            "text Read must keep working on a non-vision model: {:?}",
            output.tool_results[1]
        );

        // Read stays advertised to non-vision models (capability is per-input).
        let request = engine.build_request(TurnKind::Normal);
        assert!(
            request.tools.iter().any(|tool| tool.name == "Read"),
            "Read must remain in the tool list for non-vision models"
        );
    }
}

#[cfg(test)]
mod ask_engine_tests {
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    use aion_config::config::{CliArgs, Config};
    use aion_protocol::events::ProtocolEvent;
    use aion_protocol::writer::ProtocolEmitter;
    use aion_protocol::{QuestionAnswer, QuestionManager, ToolApprovalManager};
    use aion_providers::error::ProviderError;
    use aion_providers::provider::LlmProvider;
    use aion_tools::ask_user_question::AskUserQuestionTool;
    use aion_tools::registry::ToolRegistry;
    use aion_types::llm::{LlmEvent, LlmRequest};
    use aion_types::message::{ContentBlock, StopReason, TokenUsage};
    use serde_json::{Value, json};
    use tokio::sync::mpsc;

    use crate::engine::AgentEngine;
    use crate::output::OutputSink;

    #[derive(Default)]
    struct RecordingOutput {
        tool_calls: Mutex<Vec<(String, String)>>,
        tool_results: Mutex<Vec<(String, String, bool)>>,
        errors: Mutex<Vec<String>>,
    }

    impl OutputSink for RecordingOutput {
        fn emit_text_delta(&self, _: &str, _: &str) {}
        fn emit_thinking(&self, _: &str, _: &str) {}
        fn emit_tool_call(&self, tool_use_id: &str, name: &str, _input: &str) {
            self.tool_calls
                .lock()
                .unwrap()
                .push((tool_use_id.to_string(), name.to_string()));
        }
        fn emit_tool_result(&self, tool_use_id: &str, name: &str, is_error: bool, _content: &str) {
            self.tool_results
                .lock()
                .unwrap()
                .push((tool_use_id.to_string(), name.to_string(), is_error));
        }
        fn emit_stream_start(&self, _: &str) {}
        fn emit_stream_end(&self, _: &str, _: usize, _: u64, _: u64, _: u64, _: u64) {}
        fn emit_error(&self, msg: &str) {
            self.errors.lock().unwrap().push(msg.to_string());
        }
        fn emit_info(&self, _: &str) {}
    }

    #[derive(Default)]
    struct RecordingEmitter {
        events: Mutex<Vec<Value>>,
    }

    impl RecordingEmitter {
        fn events(&self) -> Vec<Value> {
            self.events.lock().unwrap().clone()
        }
    }

    impl ProtocolEmitter for RecordingEmitter {
        fn emit(&self, event: &ProtocolEvent) -> std::io::Result<()> {
            self.events.lock().unwrap().push(serde_json::to_value(event).unwrap());
            Ok(())
        }
    }

    struct ScriptedAskProvider {
        turn: AtomicUsize,
        requests: Arc<Mutex<Vec<LlmRequest>>>,
    }

    #[async_trait::async_trait]
    impl LlmProvider for ScriptedAskProvider {
        async fn stream(&self, request: &LlmRequest) -> Result<mpsc::Receiver<LlmEvent>, ProviderError> {
            self.requests.lock().unwrap().push(request.clone());
            let turn = self.turn.fetch_add(1, Ordering::SeqCst);
            let (tx, rx) = mpsc::channel(8);
            if turn == 0 {
                tx.send(LlmEvent::ToolUse {
                    id: "call_ask_1".into(),
                    name: "AskUserQuestion".into(),
                    input: json!({
                        "questions": [{
                            "question": "Which database?",
                            "options": [{"label": "PostgreSQL"}, {"label": "SQLite"}],
                            "multiSelect": false
                        }]
                    }),
                    extra: None,
                })
                .await
                .unwrap();
                tx.send(LlmEvent::Done {
                    stop_reason: StopReason::ToolUse,
                    usage: TokenUsage::default(),
                })
                .await
                .unwrap();
            } else {
                tx.send(LlmEvent::TextDelta("done after ask".into())).await.unwrap();
                tx.send(LlmEvent::Done {
                    stop_reason: StopReason::EndTurn,
                    usage: TokenUsage::default(),
                })
                .await
                .unwrap();
            }
            Ok(rx)
        }
    }

    fn test_config() -> Config {
        let mut config = Config::resolve(&CliArgs {
            provider: Some("anthropic".to_string()),
            api_key: Some("sk-test".to_string()),
            base_url: None,
            model: Some("test-model".to_string()),
            max_tokens: Some(4096),
            thinking: None,
            thinking_budget: None,
            max_turns: Some(4),
            max_tool_call_malformed_turns: Some(2),
            max_tool_call_failure_turns: Some(1),
            system_prompt: None,
            profile: None,
            auto_approve: false,
            project_dir: None,
        })
        .unwrap();
        config.session.enabled = false;
        config.tools.auto_approve = false;
        config.tools.allow_list.clear();
        config
    }

    fn build_engine(
        workspace: &std::path::Path,
        requests: Arc<Mutex<Vec<LlmRequest>>>,
        output: Arc<RecordingOutput>,
        emitter: Arc<RecordingEmitter>,
        ask_manager: Arc<QuestionManager>,
    ) -> AgentEngine {
        let provider = Arc::new(ScriptedAskProvider {
            turn: AtomicUsize::new(0),
            requests,
        });
        let mut registry = ToolRegistry::new();
        registry.register(Box::new(AskUserQuestionTool::new()));
        let mut engine = AgentEngine::new_with_provider_and_env(
            provider,
            test_config(),
            registry,
            output,
            PathBuf::from(workspace),
            Vec::new(),
        );
        engine.set_approval_manager(Arc::new(ToolApprovalManager::new()));
        engine.set_protocol_writer(emitter);
        engine.set_ask_manager(ask_manager);
        engine
    }

    fn spawn_answer(ask_manager: Arc<QuestionManager>, answers: Option<Vec<QuestionAnswer>>) {
        tokio::spawn(async move {
            for _ in 0..400 {
                if ask_manager.has_pending("call_ask_1") {
                    assert!(ask_manager.answer("call_ask_1", answers));
                    return;
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            panic!("question never became pending");
        });
    }

    #[tokio::test]
    async fn answered_ask_round_suppresses_tool_output_and_feeds_answers_to_next_turn() {
        let workspace = tempfile::tempdir().unwrap();
        let requests = Arc::new(Mutex::new(Vec::new()));
        let output = Arc::new(RecordingOutput::default());
        let emitter = Arc::new(RecordingEmitter::default());
        let ask_manager = Arc::new(QuestionManager::new());
        let mut engine = build_engine(
            workspace.path(),
            Arc::clone(&requests),
            Arc::clone(&output),
            Arc::clone(&emitter),
            Arc::clone(&ask_manager),
        );

        let answers = vec![QuestionAnswer {
            question: "Which database?".into(),
            labels: vec!["PostgreSQL".into()],
        }];
        spawn_answer(Arc::clone(&ask_manager), Some(answers));

        let result = engine.run("hello", "msg_ask_1").await.unwrap();
        assert_eq!(result.text, "done after ask");
        assert!(output.errors.lock().unwrap().is_empty());

        // No ordinary tool-call/tool-result events leak for AskUserQuestion.
        assert!(
            output.tool_calls.lock().unwrap().is_empty(),
            "AskUserQuestion must not emit a generic tool_call: {:?}",
            output.tool_calls.lock().unwrap()
        );
        assert!(
            output.tool_results.lock().unwrap().is_empty(),
            "AskUserQuestion must not emit a generic tool_result: {:?}",
            output.tool_results.lock().unwrap()
        );

        // Exactly one ask event; no approval request / tool_running / tool_result.
        let events = emitter.events();
        assert_eq!(events.len(), 1, "unexpected protocol events: {events:?}");
        assert_eq!(events[0]["type"], "ask_user_question");
        assert_eq!(events[0]["call_id"], "call_ask_1");

        // The next provider request must carry the tool_result with the answers.
        let recorded = requests.lock().unwrap();
        assert_eq!(recorded.len(), 2);
        let tool_result = recorded[1]
            .messages
            .iter()
            .flat_map(|message| message.content.iter())
            .find_map(|block| match block {
                ContentBlock::ToolResult {
                    tool_use_id,
                    content,
                    is_error,
                } if tool_use_id == "call_ask_1" => Some((content.clone(), *is_error)),
                _ => None,
            })
            .expect("tool_result for call_ask_1 in second request");
        assert!(!tool_result.1, "answered ask must not be an error result");
        let parsed: Value = serde_json::from_str(&tool_result.0).unwrap();
        assert_eq!(parsed["answers"][0]["labels"][0], "PostgreSQL");
    }

    #[tokio::test]
    async fn declined_ask_continues_turn_without_tripping_failure_guard() {
        let workspace = tempfile::tempdir().unwrap();
        let requests = Arc::new(Mutex::new(Vec::new()));
        let output = Arc::new(RecordingOutput::default());
        let emitter = Arc::new(RecordingEmitter::default());
        let ask_manager = Arc::new(QuestionManager::new());
        let mut engine = build_engine(
            workspace.path(),
            Arc::clone(&requests),
            Arc::clone(&output),
            Arc::clone(&emitter),
            Arc::clone(&ask_manager),
        );

        spawn_answer(Arc::clone(&ask_manager), None);

        // max_tool_call_failure_turns is 1: if declined were is_error=true the
        // round guard would abort instead of continuing to the final text.
        let result = engine.run("hello", "msg_ask_2").await.unwrap();
        assert_eq!(result.text, "done after ask");

        let recorded = requests.lock().unwrap();
        assert_eq!(recorded.len(), 2, "declined ask must continue to the next model turn");
        let tool_result = recorded[1]
            .messages
            .iter()
            .flat_map(|message| message.content.iter())
            .find_map(|block| match block {
                ContentBlock::ToolResult {
                    tool_use_id,
                    content,
                    is_error,
                } if tool_use_id == "call_ask_1" => Some((content.clone(), *is_error)),
                _ => None,
            })
            .expect("tool_result for call_ask_1 in second request");
        assert!(!tool_result.1, "declined ask must not be an error result");
        let parsed: Value = serde_json::from_str(&tool_result.0).unwrap();
        assert_eq!(parsed["declined"], true);
        assert_eq!(parsed["reason"], "user_declined");

        assert!(output.tool_calls.lock().unwrap().is_empty());
        assert!(output.tool_results.lock().unwrap().is_empty());
        let events = emitter.events();
        assert_eq!(events.len(), 1, "unexpected protocol events: {events:?}");
        assert_eq!(events[0]["type"], "ask_user_question");
    }
}

#[cfg(test)]
mod plan_engine_tests {
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    use aion_config::config::{CliArgs, Config};
    use aion_protocol::events::ProtocolEvent;
    use aion_protocol::writer::ProtocolEmitter;
    use aion_protocol::{PlanApprovalManager, PlanDecision, ToolApprovalManager};
    use aion_providers::error::ProviderError;
    use aion_providers::provider::LlmProvider;
    use aion_tools::registry::ToolRegistry;
    use aion_types::llm::{LlmEvent, LlmRequest};
    use aion_types::message::{ContentBlock, StopReason, TokenUsage};
    use serde_json::{Value, json};
    use tokio::sync::mpsc;

    use crate::engine::AgentEngine;
    use crate::output::OutputSink;
    use crate::plan::tools::ExitPlanModeTool;

    type PlanEngineFixture = (
        AgentEngine,
        Arc<RecordingOutput>,
        Arc<RecordingEmitter>,
        Arc<Mutex<Vec<LlmRequest>>>,
    );

    #[derive(Default)]
    struct RecordingOutput {
        tool_calls: Mutex<Vec<(String, String)>>,
        tool_results: Mutex<Vec<(String, String, bool)>>,
    }

    impl OutputSink for RecordingOutput {
        fn emit_text_delta(&self, _: &str, _: &str) {}
        fn emit_thinking(&self, _: &str, _: &str) {}
        fn emit_tool_call(&self, tool_use_id: &str, name: &str, _input: &str) {
            self.tool_calls
                .lock()
                .unwrap()
                .push((tool_use_id.to_string(), name.to_string()));
        }
        fn emit_tool_result(&self, tool_use_id: &str, name: &str, is_error: bool, _content: &str) {
            self.tool_results
                .lock()
                .unwrap()
                .push((tool_use_id.to_string(), name.to_string(), is_error));
        }
        fn emit_stream_start(&self, _: &str) {}
        fn emit_stream_end(&self, _: &str, _: usize, _: u64, _: u64, _: u64, _: u64) {}
        fn emit_error(&self, _: &str) {}
        fn emit_info(&self, _: &str) {}
    }

    #[derive(Default)]
    struct RecordingEmitter {
        events: Mutex<Vec<Value>>,
    }

    impl RecordingEmitter {
        fn events(&self) -> Vec<Value> {
            self.events.lock().unwrap().clone()
        }
    }

    impl ProtocolEmitter for RecordingEmitter {
        fn emit(&self, event: &ProtocolEvent) -> std::io::Result<()> {
            self.events.lock().unwrap().push(serde_json::to_value(event).unwrap());
            Ok(())
        }
    }

    struct ScriptedPlanProvider {
        turn: AtomicUsize,
        requests: Arc<Mutex<Vec<LlmRequest>>>,
        input: Value,
    }

    #[async_trait::async_trait]
    impl LlmProvider for ScriptedPlanProvider {
        async fn stream(&self, request: &LlmRequest) -> Result<mpsc::Receiver<LlmEvent>, ProviderError> {
            self.requests.lock().unwrap().push(request.clone());
            let turn = self.turn.fetch_add(1, Ordering::SeqCst);
            let (tx, rx) = mpsc::channel(8);
            if turn == 0 {
                tx.send(LlmEvent::ToolUse {
                    id: "call_plan_1".into(),
                    name: "ExitPlanMode".into(),
                    input: self.input.clone(),
                    extra: None,
                })
                .await
                .unwrap();
                tx.send(LlmEvent::Done {
                    stop_reason: StopReason::ToolUse,
                    usage: TokenUsage::default(),
                })
                .await
                .unwrap();
            } else {
                tx.send(LlmEvent::TextDelta("done after plan".into())).await.unwrap();
                tx.send(LlmEvent::Done {
                    stop_reason: StopReason::EndTurn,
                    usage: TokenUsage::default(),
                })
                .await
                .unwrap();
            }
            Ok(rx)
        }
    }

    fn config() -> Config {
        let mut config = Config::resolve(&CliArgs {
            provider: Some("anthropic".to_string()),
            api_key: Some("sk-test".to_string()),
            base_url: None,
            model: Some("test-model".to_string()),
            max_tokens: Some(4096),
            thinking: None,
            thinking_budget: None,
            max_turns: Some(4),
            max_tool_call_malformed_turns: Some(2),
            max_tool_call_failure_turns: Some(1),
            system_prompt: None,
            profile: None,
            auto_approve: false,
            project_dir: None,
        })
        .unwrap();
        config.session.enabled = false;
        config
    }

    fn build_engine(
        workspace: &std::path::Path,
        input: Value,
        flag: Arc<AtomicBool>,
        plan_manager: Arc<PlanApprovalManager>,
    ) -> PlanEngineFixture {
        let requests = Arc::new(Mutex::new(Vec::new()));
        let output = Arc::new(RecordingOutput::default());
        let emitter = Arc::new(RecordingEmitter::default());
        let provider = Arc::new(ScriptedPlanProvider {
            turn: AtomicUsize::new(0),
            requests: Arc::clone(&requests),
            input,
        });
        let mut registry = ToolRegistry::new();
        registry.register(Box::new(ExitPlanModeTool::new(Arc::clone(&flag))));
        let mut engine = AgentEngine::new_with_provider_and_env(
            provider,
            config(),
            registry,
            output.clone(),
            PathBuf::from(workspace),
            Vec::new(),
        );
        engine.set_approval_manager(Arc::new(ToolApprovalManager::new()));
        engine.set_protocol_writer(emitter.clone());
        engine.set_plan_approval_manager(plan_manager);
        engine.set_plan_active_flag(Arc::clone(&flag));
        engine.plan_state.is_active = true;
        (engine, output, emitter, requests)
    }

    #[tokio::test]
    async fn approved_plan_exits_plan_mode_and_suppresses_tool_row() {
        let workspace = tempfile::tempdir().unwrap();
        let flag = Arc::new(AtomicBool::new(true));
        let plan_manager = Arc::new(PlanApprovalManager::new());
        let (mut engine, output, emitter, requests) = build_engine(
            workspace.path(),
            json!({"plan": "# Plan\n\n1. Implement"}),
            Arc::clone(&flag),
            Arc::clone(&plan_manager),
        );

        let responder = {
            let manager = Arc::clone(&plan_manager);
            tokio::spawn(async move {
                for _ in 0..400 {
                    if manager.has_pending("call_plan_1") {
                        assert!(manager.decide("call_plan_1", PlanDecision::Approved));
                        return;
                    }
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
                panic!("plan approval never became pending");
            })
        };

        let result = engine.run("make a plan", "msg_plan_run").await.unwrap();
        responder.await.unwrap();

        assert_eq!(result.text, "done after plan");
        assert!(!engine.plan_state.is_active, "approved plan must exit plan mode");
        assert!(!flag.load(Ordering::Acquire), "plan active flag must be cleared");
        assert!(
            output.tool_calls.lock().unwrap().is_empty(),
            "submitted plan suppresses tool_call"
        );
        assert!(
            output.tool_results.lock().unwrap().is_empty(),
            "submitted plan suppresses tool_result"
        );
        let events = emitter.events();
        assert_eq!(events.len(), 1, "unexpected events: {events:?}");
        assert_eq!(events[0]["type"], "plan_submitted");
        assert_eq!(events[0]["call_id"], "call_plan_1");

        let recorded = requests.lock().unwrap();
        assert_eq!(recorded.len(), 2);
        let tool_result = recorded[1]
            .messages
            .iter()
            .flat_map(|message| message.content.iter())
            .find_map(|block| match block {
                ContentBlock::ToolResult {
                    tool_use_id,
                    content,
                    is_error,
                } if tool_use_id == "call_plan_1" => Some((content.clone(), *is_error)),
                _ => None,
            })
            .expect("tool_result for call_plan_1");
        assert!(!tool_result.1);
        let parsed: Value = serde_json::from_str(&tool_result.0).unwrap();
        assert_eq!(parsed["approved"], true);
    }

    #[tokio::test]
    async fn invalid_plan_error_still_emits_deferred_tool_row_and_stays_in_plan_mode() {
        let workspace = tempfile::tempdir().unwrap();
        let flag = Arc::new(AtomicBool::new(true));
        let plan_manager = Arc::new(PlanApprovalManager::new());
        let (mut engine, output, emitter, _requests) = build_engine(
            workspace.path(),
            json!({}),
            Arc::clone(&flag),
            Arc::clone(&plan_manager),
        );

        let result = engine.run("make a plan", "msg_plan_bad").await.unwrap();
        assert_eq!(result.text, "done after plan");

        let calls = output.tool_calls.lock().unwrap().clone();
        assert_eq!(calls, vec![("call_plan_1".to_string(), "ExitPlanMode".to_string())]);
        let results = output.tool_results.lock().unwrap().clone();
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].0, "call_plan_1");
        assert_eq!(results[0].1, "ExitPlanMode");
        assert!(results[0].2, "missing plan must be an error result");
        assert!(emitter.events().is_empty(), "invalid plan must not emit PlanSubmitted");
        assert!(engine.plan_state.is_active, "invalid plan must not exit plan mode");
        assert!(flag.load(Ordering::Acquire));
    }
}

#[cfg(test)]
mod subagent_cancel_tests {
    use std::sync::{Arc, Mutex};

    use tokio::sync::mpsc;

    use aion_config::config::{CliArgs, Config};
    use aion_providers::error::ProviderError;
    use aion_providers::provider::LlmProvider;
    use aion_tools::registry::ToolRegistry;
    use aion_types::llm::{LlmEvent, LlmRequest};
    use aion_types::message::{ContentBlock, Role, StopReason, TokenUsage};

    use super::{AgentEngine, AgentError};
    use crate::cancel::CancelFlag;
    use crate::output::OutputSink;

    struct NullOutput;
    impl OutputSink for NullOutput {
        fn emit_text_delta(&self, _: &str, _: &str) {}
        fn emit_thinking(&self, _: &str, _: &str) {}
        fn emit_tool_call(&self, _: &str, _: &str, _: &str) {}
        fn emit_tool_result(&self, _: &str, _: &str, _: bool, _: &str) {}
        fn emit_stream_start(&self, _: &str) {}
        fn emit_stream_end(&self, _: &str, _: usize, _: u64, _: u64, _: u64, _: u64) {}
        fn emit_error(&self, _: &str) {}
        fn emit_info(&self, _: &str) {}
    }

    fn test_config() -> Config {
        let mut config = Config::resolve(&CliArgs {
            provider: Some("anthropic".to_string()),
            api_key: Some("sk-test".to_string()),
            base_url: None,
            model: Some("test-model".to_string()),
            max_tokens: Some(4096),
            thinking: None,
            thinking_budget: None,
            max_turns: Some(4),
            max_tool_call_malformed_turns: Some(2),
            max_tool_call_failure_turns: Some(2),
            system_prompt: None,
            profile: None,
            auto_approve: true,
            project_dir: None,
        })
        .unwrap();
        config.session.enabled = false;
        config.tools.auto_approve = true;
        config
    }

    struct BlockingStreamProvider {
        requests: Mutex<usize>,
        held: Mutex<Vec<mpsc::Sender<LlmEvent>>>,
    }

    #[async_trait::async_trait]
    impl LlmProvider for BlockingStreamProvider {
        async fn stream(&self, _: &LlmRequest) -> Result<mpsc::Receiver<LlmEvent>, ProviderError> {
            *self.requests.lock().unwrap() += 1;
            let (tx, rx) = mpsc::channel(8);
            tx.try_send(LlmEvent::TextDelta("partial".to_string())).unwrap();
            // Hold the sender so the stream never reaches `Done`.
            self.held.lock().unwrap().push(tx);
            Ok(rx)
        }
    }

    struct NeverStreamProvider {
        requests: Mutex<usize>,
    }

    #[async_trait::async_trait]
    impl LlmProvider for NeverStreamProvider {
        async fn stream(&self, _: &LlmRequest) -> Result<mpsc::Receiver<LlmEvent>, ProviderError> {
            *self.requests.lock().unwrap() += 1;
            let (_tx, rx) = mpsc::channel(1);
            Ok(rx)
        }
    }

    fn build_engine(provider: Arc<dyn LlmProvider>) -> AgentEngine {
        AgentEngine::new_with_provider(
            provider,
            test_config(),
            ToolRegistry::new(),
            Arc::new(NullOutput),
            std::env::temp_dir(),
        )
    }

    #[tokio::test]
    async fn cancel_before_run_returns_interrupted_without_calling_provider() {
        let provider = Arc::new(NeverStreamProvider {
            requests: Mutex::new(0),
        });
        let mut engine = build_engine(provider.clone());
        let cancel = Arc::new(CancelFlag::new());
        cancel.cancel();
        engine.set_cancel_flag(cancel);

        let result = engine.run("hello", "m1").await;

        assert!(matches!(result, Err(AgentError::Interrupted)), "{result:?}");
        assert_eq!(*provider.requests.lock().unwrap(), 0);
    }

    #[tokio::test]
    async fn cancel_during_stream_returns_interrupted() {
        let provider = Arc::new(BlockingStreamProvider {
            requests: Mutex::new(0),
            held: Mutex::new(Vec::new()),
        });
        let mut engine = build_engine(provider.clone());
        let cancel = Arc::new(CancelFlag::new());
        engine.set_cancel_flag(cancel.clone());

        let cancel_handle = cancel.clone();
        let run_task = tokio::spawn(async move { engine.run("hello", "m1").await });

        for _ in 0..200 {
            if *provider.requests.lock().unwrap() > 0 {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
        assert_eq!(*provider.requests.lock().unwrap(), 1, "provider should be streaming");
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        cancel_handle.cancel();

        let result = tokio::time::timeout(std::time::Duration::from_secs(1), run_task)
            .await
            .expect("run should return promptly after cancel")
            .expect("run task should not panic");
        assert!(matches!(result, Err(AgentError::Interrupted)), "{result:?}");
    }

    #[tokio::test]
    async fn cancel_before_tool_round_returns_interrupted_and_abort_closes_tool_use() {
        let provider = Arc::new(NeverStreamProvider {
            requests: Mutex::new(0),
        });
        let mut engine = build_engine(provider);
        let cancel = Arc::new(CancelFlag::new());
        cancel.cancel();
        engine.set_cancel_flag(cancel);

        // Simulate the assistant tool_use message already being in history.
        engine.messages.push(aion_types::message::Message::new(
            Role::Assistant,
            vec![ContentBlock::ToolUse {
                id: "call_1".to_string(),
                name: "Read".to_string(),
                input: serde_json::json!({ "file_path": "x" }),
                extra: None,
            }],
        ));

        let calls = vec![ContentBlock::ToolUse {
            id: "call_1".to_string(),
            name: "Read".to_string(),
            input: serde_json::json!({ "file_path": "x" }),
            extra: None,
        }];
        let outcome = engine.execute_tool_round(&calls).await;
        assert!(matches!(outcome, Err(AgentError::Interrupted)));

        engine.abort_current_turn("Subagent interrupted");
        let last = engine.messages.last().expect("synthetic tool result");
        assert_eq!(last.role, Role::User);
        assert!(matches!(
            &last.content[0],
            ContentBlock::ToolResult {
                tool_use_id,
                content,
                is_error: true
            } if tool_use_id == "call_1" && content == "Subagent interrupted"
        ));
    }

    struct BlockingThenTextProvider {
        requests: Mutex<usize>,
        held: Mutex<Vec<mpsc::Sender<LlmEvent>>>,
    }

    #[async_trait::async_trait]
    impl LlmProvider for BlockingThenTextProvider {
        async fn stream(&self, _: &LlmRequest) -> Result<mpsc::Receiver<LlmEvent>, ProviderError> {
            let mut requests = self.requests.lock().unwrap();
            *requests += 1;
            let call = *requests;
            drop(requests);
            let (tx, rx) = mpsc::channel(8);
            if call == 1 {
                tx.try_send(LlmEvent::TextDelta("partial".to_string())).unwrap();
                self.held.lock().unwrap().push(tx);
            } else {
                tx.try_send(LlmEvent::TextDelta("continued".to_string())).unwrap();
                tx.try_send(LlmEvent::Done {
                    stop_reason: StopReason::EndTurn,
                    usage: TokenUsage {
                        input_tokens: 7,
                        output_tokens: 3,
                        ..TokenUsage::default()
                    },
                })
                .unwrap();
            }
            Ok(rx)
        }
    }

    #[tokio::test]
    async fn cancelled_stream_keeps_user_prompt_history_resumable() {
        let provider = Arc::new(BlockingThenTextProvider {
            requests: Mutex::new(0),
            held: Mutex::new(Vec::new()),
        });
        let mut engine = build_engine(provider.clone());
        let cancel = Arc::new(CancelFlag::new());
        engine.set_cancel_flag(cancel.clone());
        let run_task = tokio::spawn(async move {
            let outcome = engine.run("hello", "m1").await;
            (engine, outcome)
        });
        for _ in 0..200 {
            if *provider.requests.lock().unwrap() > 0 {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        cancel.cancel();
        let (mut engine, outcome) = run_task.await.unwrap();
        assert!(matches!(outcome, Err(AgentError::Interrupted)));

        // The cancelled stream added no assistant message; history ends with the
        // user prompt, and abort_current_turn is a no-op leaving it valid.
        engine.abort_current_turn("Subagent interrupted");
        let last = engine.messages.last().expect("user prompt remains");
        assert_eq!(last.role, Role::User);
        assert!(matches!(&last.content[0], ContentBlock::Text { text } if text == "hello"));

        // Clearing the cancellation lets a resumed run continue from that history.
        cancel.reset();
        engine.clear_cancel_flag();
        let result = engine.run("continue", "m2").await.unwrap();
        assert_eq!(result.text, "continued");
        assert_eq!(result.usage.input_tokens, 7);
    }
}

// ---------------------------------------------------------------------------
// Background sub-agent completion notifications (REQ-049 phase 2a)
// ---------------------------------------------------------------------------

#[cfg(test)]
mod subagent_notification_tests {
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};

    use async_trait::async_trait;
    use serde_json::{Value, json};

    use aion_config::config::{CliArgs, Config};
    use aion_providers::error::ProviderError;
    use aion_providers::provider::LlmProvider;
    use aion_tools::Tool;
    use aion_tools::registry::ToolRegistry;
    use aion_types::llm::{LlmEvent, LlmRequest};
    use aion_types::message::{ContentBlock, Role, StopReason, TokenUsage};
    use aion_types::tool::{JsonSchema, ToolResult};
    use tokio::sync::mpsc;

    use super::super::AgentEngine;
    use crate::output::OutputSink;
    use crate::session::SessionManager;
    use crate::subagent::notifier::{BackgroundNotice, NoticeStatus, SubagentNotice, SubagentNotifier};

    struct NullOutput;
    impl OutputSink for NullOutput {
        fn emit_text_delta(&self, _: &str, _: &str) {}
        fn emit_thinking(&self, _: &str, _: &str) {}
        fn emit_tool_call(&self, _: &str, _: &str, _: &str) {}
        fn emit_tool_result(&self, _: &str, _: &str, _: bool, _: &str) {}
        fn emit_stream_start(&self, _: &str) {}
        fn emit_stream_end(&self, _: &str, _: usize, _: u64, _: u64, _: u64, _: u64) {}
        fn emit_error(&self, _: &str) {}
        fn emit_info(&self, _: &str) {}
    }

    enum Step {
        ToolUse {
            id: &'static str,
            name: &'static str,
        },
        ToolUseWithInput {
            id: &'static str,
            name: &'static str,
            input: Value,
        },
        Text(&'static str),
    }

    struct SequenceProvider {
        steps: Vec<Step>,
        turn: AtomicUsize,
        requests: Mutex<Vec<LlmRequest>>,
    }

    impl SequenceProvider {
        fn new(steps: Vec<Step>) -> Arc<Self> {
            Arc::new(Self {
                steps,
                turn: AtomicUsize::new(0),
                requests: Mutex::new(Vec::new()),
            })
        }

        fn requests(&self) -> Vec<LlmRequest> {
            self.requests.lock().unwrap().clone()
        }
    }

    #[async_trait]
    impl LlmProvider for SequenceProvider {
        async fn stream(&self, request: &LlmRequest) -> Result<mpsc::Receiver<LlmEvent>, ProviderError> {
            self.requests.lock().unwrap().push(request.clone());
            let index = self
                .turn
                .fetch_add(1, Ordering::SeqCst)
                .min(self.steps.len().saturating_sub(1));
            let (tx, rx) = mpsc::channel(8);
            match &self.steps[index] {
                Step::ToolUse { id, name } => {
                    tx.try_send(LlmEvent::ToolUse {
                        id: (*id).to_string(),
                        name: (*name).to_string(),
                        input: json!({}),
                        extra: None,
                    })
                    .unwrap();
                    tx.try_send(LlmEvent::Done {
                        stop_reason: StopReason::ToolUse,
                        usage: TokenUsage::default(),
                    })
                    .unwrap();
                }
                Step::ToolUseWithInput { id, name, input } => {
                    tx.try_send(LlmEvent::ToolUse {
                        id: (*id).to_string(),
                        name: (*name).to_string(),
                        input: input.clone(),
                        extra: None,
                    })
                    .unwrap();
                    tx.try_send(LlmEvent::Done {
                        stop_reason: StopReason::ToolUse,
                        usage: TokenUsage::default(),
                    })
                    .unwrap();
                }
                Step::Text(text) => {
                    tx.try_send(LlmEvent::TextDelta((*text).to_string())).unwrap();
                    tx.try_send(LlmEvent::Done {
                        stop_reason: StopReason::EndTurn,
                        usage: TokenUsage::default(),
                    })
                    .unwrap();
                }
            }
            Ok(rx)
        }
    }

    struct NoticeProbeTool {
        notifier: Arc<SubagentNotifier>,
        notice: Mutex<Option<SubagentNotice>>,
        background: Mutex<Option<BackgroundNotice>>,
    }

    #[async_trait]
    impl Tool for NoticeProbeTool {
        fn name(&self) -> &str {
            "NoticeProbe"
        }

        fn description(&self) -> &str {
            "Probe tool that queues a subagent completion notice"
        }

        fn input_schema(&self) -> JsonSchema {
            json!({"type": "object"})
        }

        fn is_concurrency_safe(&self, _input: &Value) -> bool {
            false
        }

        fn category(&self) -> aion_protocol::events::ToolCategory {
            aion_protocol::events::ToolCategory::Exec
        }

        async fn execute(&self, _input: Value) -> ToolResult {
            if let Some(notice) = self.notice.lock().unwrap().take() {
                self.notifier.push(notice);
            }
            if let Some(background) = self.background.lock().unwrap().take() {
                self.notifier.push_background(background);
            }
            ToolResult {
                content: "probe ok".to_string(),
                is_error: false,
            }
        }
    }

    fn test_config(session_directory: Option<&std::path::Path>) -> Config {
        let mut config = Config::resolve(&CliArgs {
            provider: Some("anthropic".to_string()),
            api_key: Some("sk-test".to_string()),
            base_url: None,
            model: Some("test-model".to_string()),
            max_tokens: Some(4096),
            thinking: None,
            thinking_budget: None,
            max_turns: Some(4),
            max_tool_call_malformed_turns: Some(2),
            max_tool_call_failure_turns: Some(2),
            system_prompt: None,
            profile: None,
            auto_approve: true,
            project_dir: None,
        })
        .unwrap();
        config.session.enabled = session_directory.is_some();
        if let Some(dir) = session_directory {
            config.session.directory = dir.display().to_string();
        }
        config
    }

    fn notice(id: &str, name: &str, run_seq: u64, excerpt: &str) -> SubagentNotice {
        SubagentNotice {
            subagent_id: id.to_string(),
            name: name.to_string(),
            run_seq,
            status: NoticeStatus::Completed,
            turns: 2,
            tokens_in: 10,
            tokens_out: 5,
            elapsed_ms: 1_234,
            excerpt: excerpt.to_string(),
        }
    }

    fn message_text(message: &aion_types::message::Message) -> String {
        message
            .content
            .iter()
            .filter_map(|block| match block {
                ContentBlock::Text { text } => Some(text.as_str()),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    #[tokio::test]
    async fn run_start_injects_pending_notice_before_real_prompt() {
        let provider = SequenceProvider::new(vec![Step::Text("ok")]);
        let mut engine = AgentEngine::new_with_provider_and_env(
            provider.clone(),
            test_config(None),
            ToolRegistry::new(),
            Arc::new(NullOutput),
            PathBuf::from("/tmp"),
            Vec::new(),
        );
        let notifier = Arc::new(SubagentNotifier::new(true, 1000));
        notifier.push(notice("sa_1", "worker", 1, "fresh result"));
        engine.set_subagent_notifier(Arc::clone(&notifier));

        engine.run("real user prompt", "msg-1").await.unwrap();

        let requests = provider.requests();
        assert_eq!(requests.len(), 1);
        let first = &requests[0].messages[0];
        assert_eq!(first.role, Role::User);
        assert_eq!(first.content.len(), 2, "notice block then real prompt");
        let ContentBlock::Text { text: notice_text } = &first.content[0] else {
            panic!("expected text notice block");
        };
        assert!(
            notice_text.contains("automatic notices, not user requests"),
            "{notice_text}"
        );
        assert!(notice_text.contains("worker"), "{notice_text}");
        assert!(notice_text.contains("fresh result"), "{notice_text}");
        let ContentBlock::Text { text: user_text } = &first.content[1] else {
            panic!("expected text user block");
        };
        assert_eq!(user_text, "real user prompt");
        assert_eq!(notifier.pending_len(), 0, "notice must be consumed");
    }

    #[tokio::test]
    async fn run_start_without_pending_notices_leaves_prompt_unchanged() {
        let provider = SequenceProvider::new(vec![Step::Text("ok")]);
        let mut engine = AgentEngine::new_with_provider_and_env(
            provider.clone(),
            test_config(None),
            ToolRegistry::new(),
            Arc::new(NullOutput),
            PathBuf::from("/tmp"),
            Vec::new(),
        );
        engine.set_subagent_notifier(Arc::new(SubagentNotifier::new(true, 1000)));

        engine.run("plain prompt", "msg-1").await.unwrap();

        let requests = provider.requests();
        let first = &requests[0].messages[0];
        assert_eq!(first.content.len(), 1);
        assert_eq!(message_text(first), "plain prompt");
    }

    #[tokio::test]
    async fn notice_queued_after_previous_run_is_injected_at_next_run_start() {
        let provider = SequenceProvider::new(vec![Step::Text("first answer"), Step::Text("second answer")]);
        let mut engine = AgentEngine::new_with_provider_and_env(
            provider.clone(),
            test_config(None),
            ToolRegistry::new(),
            Arc::new(NullOutput),
            PathBuf::from("/tmp"),
            Vec::new(),
        );
        let notifier = Arc::new(SubagentNotifier::new(true, 1000));
        engine.set_subagent_notifier(Arc::clone(&notifier));

        engine.run("first prompt", "msg-1").await.unwrap();
        notifier.push(notice("sa_2", "late-worker", 1, "late result"));
        engine.run("second prompt", "msg-2").await.unwrap();

        let requests = provider.requests();
        assert_eq!(requests.len(), 2);
        let second_run_first_user = requests[1]
            .messages
            .iter()
            .find(|message| message.role == Role::User && message_text(message).contains("second prompt"))
            .expect("second run user message");
        let text = message_text(second_run_first_user);
        assert!(text.contains("late-worker"), "{text}");
        assert!(text.contains("late result"), "{text}");
        let notice_pos = text.find("late-worker").unwrap();
        let prompt_pos = text.find("second prompt").unwrap();
        assert!(notice_pos < prompt_pos, "notice must precede the real prompt: {text}");
        assert_eq!(notifier.pending_len(), 0);
    }

    #[tokio::test]
    async fn multiple_pending_notices_merge_into_one_message() {
        let provider = SequenceProvider::new(vec![Step::Text("ok")]);
        let mut engine = AgentEngine::new_with_provider_and_env(
            provider.clone(),
            test_config(None),
            ToolRegistry::new(),
            Arc::new(NullOutput),
            PathBuf::from("/tmp"),
            Vec::new(),
        );
        let notifier = Arc::new(SubagentNotifier::new(true, 1000));
        notifier.push(notice("sa_a", "alpha", 1, "first"));
        notifier.push(notice("sa_b", "beta", 1, "second"));
        engine.set_subagent_notifier(Arc::clone(&notifier));

        engine.run("go", "msg-1").await.unwrap();

        let requests = provider.requests();
        let first = &requests[0].messages[0];
        let notice_text = first
            .content
            .iter()
            .find_map(|block| match block {
                ContentBlock::Text { text } if text.contains("Background task notifications") => Some(text.clone()),
                _ => None,
            })
            .expect("notification block");
        assert_eq!(
            notice_text.matches("[Background task notifications").count(),
            1,
            "notices must merge into one message"
        );
        assert!(
            notice_text.contains("alpha") && notice_text.contains("beta"),
            "{notice_text}"
        );
    }

    #[tokio::test]
    async fn mid_run_turn_boundary_injects_notice_without_breaking_tool_round() {
        let provider = SequenceProvider::new(vec![
            Step::ToolUse {
                id: "call_probe",
                name: "NoticeProbe",
            },
            Step::Text("final answer"),
        ]);
        let notifier = Arc::new(SubagentNotifier::new(true, 1000));
        let mut registry = ToolRegistry::new();
        registry.register(Box::new(NoticeProbeTool {
            notifier: Arc::clone(&notifier),
            notice: Mutex::new(Some(notice("sa_3", "mid-worker", 1, "mid-run result"))),
            background: Mutex::new(None),
        }));
        let mut engine = AgentEngine::new_with_provider_and_env(
            provider.clone(),
            test_config(None),
            registry,
            Arc::new(NullOutput),
            PathBuf::from("/tmp"),
            Vec::new(),
        );
        engine.set_subagent_notifier(Arc::clone(&notifier));

        let result = engine.run("run the probe", "msg-1").await.unwrap();
        assert_eq!(result.text, "final answer");

        let requests = provider.requests();
        assert_eq!(requests.len(), 2, "tool round then final turn");
        let first_request_text: String = requests[0].messages.iter().map(message_text).collect();
        assert!(
            !first_request_text.contains("mid-worker"),
            "notice must not appear before it is pushed: {first_request_text}"
        );

        let second_messages = &requests[1].messages;
        let last = second_messages.last().expect("notice message");
        assert_eq!(last.role, Role::User);
        let last_text = message_text(last);
        assert!(
            last_text.contains("automatic notices, not user requests"),
            "{last_text}"
        );
        assert!(last_text.contains("mid-worker"), "{last_text}");
        assert!(last_text.contains("mid-run result"), "{last_text}");
        assert_eq!(notifier.pending_len(), 0, "notice must be consumed at the boundary");

        // The tool result user message must still precede the synthetic notice
        // and the history must keep both messages as separate entries.
        let tool_result_pos = second_messages
            .iter()
            .position(|message| {
                message
                    .content
                    .iter()
                    .any(|block| matches!(block, ContentBlock::ToolResult { .. }))
            })
            .expect("tool result message");
        assert!(tool_result_pos + 1 < second_messages.len());
        assert!(message_text(&second_messages[tool_result_pos + 1]).contains("mid-worker"));
    }

    #[tokio::test]
    async fn history_persists_synthetic_notice_and_resume_keeps_it() {
        let dir = tempfile::tempdir().unwrap();
        let provider = SequenceProvider::new(vec![Step::Text("answer one")]);
        let config = test_config(Some(dir.path()));
        let mut engine = AgentEngine::new_with_provider_and_env(
            provider.clone(),
            config.clone(),
            ToolRegistry::new(),
            Arc::new(NullOutput),
            dir.path().to_path_buf(),
            Vec::new(),
        );
        engine
            .init_session("anthropic", &dir.path().display().to_string(), Some("notify-session"))
            .unwrap();
        let notifier = Arc::new(SubagentNotifier::new(true, 1000));
        notifier.push(notice("sa_4", "persisted-worker", 1, "persisted result"));
        engine.set_subagent_notifier(Arc::clone(&notifier));

        engine.run("hello", "msg-1").await.unwrap();

        let manager = SessionManager::new(dir.path().to_path_buf(), 10);
        let loaded = manager.load("notify-session").unwrap();
        assert_eq!(loaded.messages.len(), 2);
        let first_text = message_text(&loaded.messages[0]);
        assert!(first_text.contains("persisted-worker"), "{first_text}");
        assert!(first_text.contains("persisted result"), "{first_text}");
        assert!(first_text.contains("hello"), "{first_text}");

        let resumed_provider = SequenceProvider::new(vec![Step::Text("answer two")]);
        let mut resumed = AgentEngine::resume_with_provider(
            resumed_provider.clone(),
            config,
            ToolRegistry::new(),
            Arc::new(NullOutput),
            loaded,
            dir.path().to_path_buf(),
        );
        resumed.run("follow up", "msg-2").await.unwrap();
        let requests = resumed_provider.requests();
        let all_text: String = requests[0].messages.iter().map(message_text).collect();
        assert!(all_text.contains("persisted-worker"), "{all_text}");
        assert!(all_text.contains("follow up"), "{all_text}");
    }

    #[tokio::test]
    async fn disabled_notifier_leaves_prompt_unchanged() {
        let provider = SequenceProvider::new(vec![Step::Text("ok")]);
        let mut engine = AgentEngine::new_with_provider_and_env(
            provider.clone(),
            test_config(None),
            ToolRegistry::new(),
            Arc::new(NullOutput),
            PathBuf::from("/tmp"),
            Vec::new(),
        );
        let notifier = Arc::new(SubagentNotifier::new(false, 1000));
        notifier.push(notice("sa_5", "disabled-worker", 1, "never shown"));
        engine.set_subagent_notifier(notifier);

        engine.run("plain prompt", "msg-1").await.unwrap();

        let requests = provider.requests();
        let first_text = message_text(&requests[0].messages[0]);
        assert_eq!(first_text, "plain prompt");
        assert!(!first_text.contains("disabled-worker"));
    }

    // --- Background command terminal notifications (P5-1196) ---

    fn background_notice(task_id: &str, status: aion_protocol::events::BackgroundTaskStatus) -> BackgroundNotice {
        BackgroundNotice {
            task_id: task_id.to_string(),
            status,
            exit_code: Some(0),
            output_path: format!("C:/tmp/aionrs-bg/{task_id}.log"),
            elapsed_ms: 2_345,
        }
    }

    fn background_notifier() -> Arc<SubagentNotifier> {
        Arc::new(SubagentNotifier::new(true, 1000).with_background_notifications(true))
    }

    #[tokio::test]
    async fn run_start_injects_background_task_notice_before_real_prompt() {
        let provider = SequenceProvider::new(vec![Step::Text("ok")]);
        let mut engine = AgentEngine::new_with_provider_and_env(
            provider.clone(),
            test_config(None),
            ToolRegistry::new(),
            Arc::new(NullOutput),
            PathBuf::from("/tmp"),
            Vec::new(),
        );
        let notifier = background_notifier();
        notifier.push_background(background_notice(
            "b0000007",
            aion_protocol::events::BackgroundTaskStatus::Completed,
        ));
        engine.set_subagent_notifier(Arc::clone(&notifier));

        engine.run("real user prompt", "msg-1").await.unwrap();

        let requests = provider.requests();
        assert_eq!(requests.len(), 1);
        let first = &requests[0].messages[0];
        assert_eq!(first.role, Role::User);
        assert_eq!(first.content.len(), 2, "notice block then real prompt");
        let ContentBlock::Text { text: notice_text } = &first.content[0] else {
            panic!("expected text notice block");
        };
        assert!(
            notice_text.contains("automatic notices, not user requests"),
            "{notice_text}"
        );
        assert!(notice_text.contains("b0000007"), "{notice_text}");
        assert!(notice_text.contains("completed | exit=0"), "{notice_text}");
        assert!(
            notice_text.contains("output=C:/tmp/aionrs-bg/b0000007.log"),
            "{notice_text}"
        );
        assert!(notice_text.contains("elapsed=2.3s"), "{notice_text}");
        assert!(notice_text.contains("BashOutput"), "{notice_text}");
        assert!(
            !notice_text.contains("result:"),
            "no output body in notice: {notice_text}"
        );
        let ContentBlock::Text { text: user_text } = &first.content[1] else {
            panic!("expected text user block");
        };
        assert_eq!(user_text, "real user prompt");
        assert_eq!(notifier.pending_len(), 0, "notice must be consumed");
    }

    #[tokio::test]
    async fn run_start_skips_background_notice_acknowledged_by_tool() {
        let provider = SequenceProvider::new(vec![Step::Text("ok")]);
        let mut engine = AgentEngine::new_with_provider_and_env(
            provider.clone(),
            test_config(None),
            ToolRegistry::new(),
            Arc::new(NullOutput),
            PathBuf::from("/tmp"),
            Vec::new(),
        );
        let notifier = background_notifier();
        notifier.push_background(background_notice(
            "b0000008",
            aion_protocol::events::BackgroundTaskStatus::Failed,
        ));
        notifier.ack_background("b0000008");
        engine.set_subagent_notifier(Arc::clone(&notifier));

        engine.run("plain prompt", "msg-1").await.unwrap();

        let requests = provider.requests();
        let first = &requests[0].messages[0];
        assert_eq!(first.content.len(), 1, "acknowledged notice must not be injected");
        assert_eq!(message_text(first), "plain prompt");
    }

    #[tokio::test]
    async fn mid_run_turn_boundary_injects_background_task_notice() {
        let provider = SequenceProvider::new(vec![
            Step::ToolUse {
                id: "call_probe",
                name: "NoticeProbe",
            },
            Step::Text("final answer"),
        ]);
        let notifier = background_notifier();
        let mut registry = ToolRegistry::new();
        registry.register(Box::new(NoticeProbeTool {
            notifier: Arc::clone(&notifier),
            notice: Mutex::new(None),
            background: Mutex::new(Some(background_notice(
                "b0000009",
                aion_protocol::events::BackgroundTaskStatus::Completed,
            ))),
        }));
        let mut engine = AgentEngine::new_with_provider_and_env(
            provider.clone(),
            test_config(None),
            registry,
            Arc::new(NullOutput),
            PathBuf::from("/tmp"),
            Vec::new(),
        );
        engine.set_subagent_notifier(Arc::clone(&notifier));

        let result = engine.run("run the probe", "msg-1").await.unwrap();
        assert_eq!(result.text, "final answer");

        let requests = provider.requests();
        assert_eq!(requests.len(), 2, "tool round then final turn");
        let first_request_text: String = requests[0].messages.iter().map(message_text).collect();
        assert!(
            !first_request_text.contains("b0000009"),
            "notice must not appear before it is pushed: {first_request_text}"
        );
        let last = requests[1].messages.last().expect("notice message");
        assert_eq!(last.role, Role::User);
        let last_text = message_text(last);
        assert!(
            last_text.contains("automatic notices, not user requests"),
            "{last_text}"
        );
        assert!(last_text.contains("b0000009"), "{last_text}");
        assert!(last_text.contains("completed | exit=0"), "{last_text}");
        assert_eq!(notifier.pending_len(), 0, "notice must be consumed at the boundary");
    }

    #[tokio::test]
    async fn mixed_subagent_and_background_notices_merge_in_one_injected_block() {
        let provider = SequenceProvider::new(vec![Step::Text("ok")]);
        let mut engine = AgentEngine::new_with_provider_and_env(
            provider.clone(),
            test_config(None),
            ToolRegistry::new(),
            Arc::new(NullOutput),
            PathBuf::from("/tmp"),
            Vec::new(),
        );
        let notifier = background_notifier();
        notifier.push(notice("sa_1", "alpha", 1, "sub result"));
        notifier.push_background(background_notice(
            "b000000a",
            aion_protocol::events::BackgroundTaskStatus::Completed,
        ));
        engine.set_subagent_notifier(Arc::clone(&notifier));

        engine.run("go", "msg-1").await.unwrap();

        let requests = provider.requests();
        let first_text = message_text(&requests[0].messages[0]);
        assert_eq!(
            first_text.matches("[Background task notifications").count(),
            1,
            "{first_text}"
        );
        assert!(first_text.contains("alpha"), "{first_text}");
        assert!(first_text.contains("b000000a"), "{first_text}");
        let alpha_pos = first_text.find("alpha").unwrap();
        let background_pos = first_text.find("b000000a").unwrap();
        assert!(alpha_pos < background_pos, "FIFO order must be kept: {first_text}");
    }

    struct NoopEmitter;
    impl aion_protocol::writer::ProtocolEmitter for NoopEmitter {
        fn emit(&self, _event: &aion_protocol::events::ProtocolEvent) -> std::io::Result<()> {
            Ok(())
        }
    }

    #[tokio::test]
    async fn engine_publishes_subagent_approval_channel_only_when_both_parts_attached() {
        use crate::subagent::approval::SubagentApprovalHandle;

        let provider = SequenceProvider::new(vec![Step::Text("ok")]);
        let mut engine = AgentEngine::new_with_provider_and_env(
            provider,
            test_config(None),
            ToolRegistry::new(),
            Arc::new(NullOutput),
            PathBuf::from("/tmp"),
            Vec::new(),
        );
        let handle = SubagentApprovalHandle::new();
        engine.set_subagent_approval_handle(handle.clone());
        assert!(handle.current().is_none());

        let manager = Arc::new(aion_protocol::ToolApprovalManager::new());
        engine.set_approval_manager(Arc::clone(&manager));
        assert!(handle.current().is_none(), "manager alone must not publish a channel");

        let writer: Arc<dyn aion_protocol::writer::ProtocolEmitter> = Arc::new(NoopEmitter);
        engine.set_protocol_writer(writer);
        let channel = handle.current().expect("manager + writer must publish the channel");
        assert!(Arc::ptr_eq(&channel.approval_manager, &manager));
    }

    #[tokio::test]
    async fn engine_returns_promptly_when_bash_output_wait_is_cancelled() {
        use std::collections::HashMap;
        use std::time::{Duration, Instant};

        use aion_config::shell::resolve_shell;
        use aion_tools::background::BackgroundTaskManager;
        use aion_tools::background_tools::BashOutputTool;

        use crate::cancel::CancelFlag;
        use crate::error::AgentError;

        let workspace = tempfile::tempdir().unwrap();
        let manager = Arc::new(BackgroundTaskManager::with_temp_dir());
        let shell = resolve_shell(Some(if cfg!(windows) { "powershell" } else { "sh" })).unwrap();
        let cmd = if cfg!(windows) {
            "Start-Sleep -Seconds 30"
        } else {
            "sleep 30"
        };
        let task = manager.spawn(cmd, &shell, workspace.path(), &HashMap::new()).unwrap();

        let provider = SequenceProvider::new(vec![
            Step::ToolUseWithInput {
                id: "call_bash",
                name: "BashOutput",
                input: json!({"bash_id": task.id.clone(), "wait": 600_000}),
            },
            Step::Text("should not reach"),
        ]);
        let mut registry = ToolRegistry::new();
        registry.register(Box::new(BashOutputTool::new(Arc::clone(&manager))));
        let mut engine = AgentEngine::new_with_provider_and_env(
            provider,
            test_config(None),
            registry,
            Arc::new(NullOutput),
            workspace.path().to_path_buf(),
            Vec::new(),
        );
        let cancel = Arc::new(CancelFlag::new());
        engine.set_cancel_flag(Arc::clone(&cancel));

        let run = tokio::spawn(async move { engine.run("wait on background task", "msg-cancel").await });
        tokio::time::sleep(Duration::from_millis(250)).await;
        let cancel_sent = Instant::now();
        cancel.cancel();
        let outcome = tokio::time::timeout(Duration::from_secs(5), run)
            .await
            .expect("engine must return promptly after cancellation")
            .unwrap();
        let elapsed = cancel_sent.elapsed();
        assert!(
            matches!(outcome, Err(AgentError::Interrupted)),
            "expected Interrupted, got {:?}",
            outcome.map(|result| result.text)
        );
        assert!(elapsed < Duration::from_secs(3), "engine took {elapsed:?} to stop");
        let _ = manager.kill(&task.id).await;
    }

    fn notification_hook(name: &str, command: &str) -> aion_config::hooks::HookDef {
        aion_config::hooks::HookDef {
            name: name.to_string(),
            tool_match: Vec::new(),
            file_match: Vec::new(),
            matcher: None,
            command: command.to_string(),
            timeout_ms: 5_000,
        }
    }

    fn notification_marker_command(path: &std::path::Path, vars: &[&str]) -> String {
        use aion_config::shell::{ShellKind, default_shell};
        let p = path.display();
        match default_shell().kind {
            ShellKind::PowerShell => {
                let joined = vars
                    .iter()
                    .map(|var| format!("$env:{var}"))
                    .collect::<Vec<_>>()
                    .join("|");
                format!("Set-Content -Path '{p}' -Value \"{joined}\"")
            }
            ShellKind::Cmd => {
                let joined = vars.iter().map(|var| format!("%{var}%")).collect::<Vec<_>>().join("|");
                format!("echo {joined}>\"{p}\"")
            }
            _ => {
                let joined = vars.iter().map(|var| format!("${var}")).collect::<Vec<_>>().join("|");
                format!("printf '%s' \"{joined}\" > '{p}'")
            }
        }
    }

    fn notification_read_marker(path: &std::path::Path) -> Option<String> {
        std::fs::read_to_string(path).ok().map(|text| text.trim().to_string())
    }

    #[tokio::test]
    async fn notification_hook_fires_at_run_start_with_type_and_text() {
        let dir = tempfile::tempdir().unwrap();
        let marker = dir.path().join("notification-run-start.txt");
        let mut config = test_config(None);
        config.hooks.notification = vec![notification_hook(
            "notify",
            &notification_marker_command(&marker, &["NOTIFICATION_TYPE", "NOTIFICATION_TEXT"]),
        )];
        let provider = SequenceProvider::new(vec![Step::Text("ok")]);
        let mut engine = AgentEngine::new_with_provider_and_env(
            provider.clone(),
            config,
            ToolRegistry::new(),
            Arc::new(NullOutput),
            dir.path().to_path_buf(),
            Vec::new(),
        );
        let notifier = Arc::new(SubagentNotifier::new(true, 1000));
        notifier.push(notice("sa_1", "worker", 1, "fresh result"));
        engine.set_subagent_notifier(Arc::clone(&notifier));

        engine.run("real user prompt", "msg-1").await.unwrap();

        let written = notification_read_marker(&marker).expect("notification hook must run");
        assert!(written.starts_with("background_notice|"), "{written}");
        assert!(written.contains("worker"), "{written}");
        assert!(written.contains("fresh result"), "{written}");
        assert!(request_contains_text_like(&provider.requests()[0], "real user prompt"));
    }

    fn request_contains_text_like(request: &LlmRequest, needle: &str) -> bool {
        request
            .messages
            .iter()
            .any(|message| message_text(message).contains(needle))
    }

    #[tokio::test]
    async fn notification_hook_fires_at_turn_boundary() {
        let dir = tempfile::tempdir().unwrap();
        let marker = dir.path().join("notification-boundary.txt");
        let mut config = test_config(None);
        config.hooks.notification = vec![notification_hook(
            "notify",
            &notification_marker_command(&marker, &["NOTIFICATION_TYPE", "NOTIFICATION_TEXT"]),
        )];
        let provider = SequenceProvider::new(vec![
            Step::ToolUse {
                id: "call_probe",
                name: "NoticeProbe",
            },
            Step::Text("final answer"),
        ]);
        let notifier = Arc::new(SubagentNotifier::new(true, 1000));
        let mut registry = ToolRegistry::new();
        registry.register(Box::new(NoticeProbeTool {
            notifier: Arc::clone(&notifier),
            notice: Mutex::new(Some(notice("sa_boundary", "mid-worker", 1, "mid-run result"))),
            background: Mutex::new(None),
        }));
        let mut engine = AgentEngine::new_with_provider_and_env(
            provider,
            config,
            registry,
            Arc::new(NullOutput),
            dir.path().to_path_buf(),
            Vec::new(),
        );
        engine.set_subagent_notifier(Arc::clone(&notifier));

        engine.run("run it", "msg-boundary").await.unwrap();

        let written = notification_read_marker(&marker).expect("boundary notification hook must run");
        assert!(written.starts_with("background_notice|"), "{written}");
        assert!(written.contains("mid-worker"), "{written}");
        assert!(written.contains("mid-run result"), "{written}");
    }

    #[tokio::test]
    async fn notification_hook_not_fired_without_pending_notice() {
        let dir = tempfile::tempdir().unwrap();
        let marker = dir.path().join("notification-none.txt");
        let mut config = test_config(None);
        config.hooks.notification = vec![notification_hook(
            "notify",
            &notification_marker_command(&marker, &["NOTIFICATION_TYPE"]),
        )];
        let provider = SequenceProvider::new(vec![Step::Text("ok")]);
        let mut engine = AgentEngine::new_with_provider_and_env(
            provider,
            config,
            ToolRegistry::new(),
            Arc::new(NullOutput),
            dir.path().to_path_buf(),
            Vec::new(),
        );
        engine.set_subagent_notifier(Arc::new(SubagentNotifier::new(true, 1000)));

        engine.run("plain prompt", "msg-none").await.unwrap();

        assert!(
            notification_read_marker(&marker).is_none(),
            "notification hooks must not run without a pending notice"
        );
    }

    #[tokio::test]
    async fn notification_hook_failure_does_not_block_injection_and_stdout_is_not_injected() {
        use aion_config::shell::{ShellKind, default_shell};

        let dir = tempfile::tempdir().unwrap();
        let echo = match default_shell().kind {
            ShellKind::PowerShell => "Write-Output 'notification-stdout-leak'".to_string(),
            ShellKind::Cmd => "echo notification-stdout-leak".to_string(),
            _ => "printf 'notification-stdout-leak\\n'".to_string(),
        };
        let mut config = test_config(None);
        config.hooks.notification = vec![notification_hook("fails", "exit 1"), notification_hook("noisy", &echo)];
        let provider = SequenceProvider::new(vec![Step::Text("ok")]);
        let mut engine = AgentEngine::new_with_provider_and_env(
            provider.clone(),
            config,
            ToolRegistry::new(),
            Arc::new(NullOutput),
            dir.path().to_path_buf(),
            Vec::new(),
        );
        let notifier = Arc::new(SubagentNotifier::new(true, 1000));
        notifier.push(notice("sa_2", "worker-2", 1, "kept result"));
        engine.set_subagent_notifier(Arc::clone(&notifier));

        let result = engine
            .run("real prompt", "msg-fail")
            .await
            .expect("notice injection continues");
        assert_eq!(result.text, "ok");
        let requests = provider.requests();
        assert_eq!(requests.len(), 1);
        let text = message_text(&requests[0].messages[0]);
        assert!(text.contains("kept result"), "notice must still be injected: {text}");
        assert!(text.contains("real prompt"), "{text}");
        assert!(
            !text.contains("notification-stdout-leak"),
            "notification hook stdout must not be injected: {text}"
        );
        assert_eq!(notifier.pending_len(), 0);
    }
}

#[cfg(test)]
mod fork_engine_tests {
    use std::collections::HashMap;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex, RwLock};

    use async_trait::async_trait;
    use serde_json::{Value, json};
    use tokio::sync::mpsc;

    use aion_config::config::{CliArgs, Config};
    use aion_protocol::events::ToolCategory;
    use aion_providers::{LlmProvider, ProviderError};
    use aion_tools::Tool;
    use aion_tools::background::BackgroundTaskManager;
    use aion_tools::exec_command::ExecCommandTool;
    use aion_tools::registry::ToolRegistry;
    use aion_types::llm::{LlmEvent, LlmRequest, ThinkingConfig};
    use aion_types::message::{ContentBlock, ImageInputCapability, Message, Role, StopReason};
    use aion_types::tool::ToolResult;

    use super::super::AgentEngine;
    use crate::cancel::CancelFlag;
    use crate::output::null_sink::NullSink;
    use crate::spawn_tool::SpawnTool;
    use crate::spawner::{AgentSpawner, SubAgentConfig};
    use crate::subagent::fork::{FORK_DENIED_TOOLS, FORK_PREAMBLE, ForkSnapshot, fork_denied_tools};
    use crate::tool_policy::ToolPolicy;
    use crate::turn::TurnKind;

    struct StubTool {
        name: &'static str,
        description: &'static str,
        deferred: bool,
        calls: Arc<AtomicUsize>,
    }

    #[async_trait]
    impl Tool for StubTool {
        fn name(&self) -> &str {
            self.name
        }

        fn description(&self) -> &str {
            self.description
        }

        fn input_schema(&self) -> Value {
            json!({"type": "object", "properties": {"x": {"type": "string"}}})
        }

        fn is_concurrency_safe(&self, _input: &Value) -> bool {
            true
        }

        async fn execute(&self, _input: Value) -> ToolResult {
            self.calls.fetch_add(1, Ordering::SeqCst);
            ToolResult {
                content: format!("{} ok", self.name),
                is_error: false,
            }
        }

        fn category(&self) -> ToolCategory {
            ToolCategory::Info
        }

        fn is_deferred(&self) -> bool {
            self.deferred
        }
    }

    fn stub(name: &'static str, description: &'static str, deferred: bool) -> (Box<StubTool>, Arc<AtomicUsize>) {
        let calls = Arc::new(AtomicUsize::new(0));
        (
            Box::new(StubTool {
                name,
                description,
                deferred,
                calls: Arc::clone(&calls),
            }),
            calls,
        )
    }

    struct CapturingProvider {
        requests: Mutex<Vec<LlmRequest>>,
    }

    impl CapturingProvider {
        fn new() -> Arc<Self> {
            Arc::new(Self {
                requests: Mutex::new(Vec::new()),
            })
        }

        fn requests(&self) -> Vec<LlmRequest> {
            self.requests.lock().unwrap().clone()
        }
    }

    #[async_trait]
    impl LlmProvider for CapturingProvider {
        async fn stream(&self, request: &LlmRequest) -> Result<mpsc::Receiver<LlmEvent>, ProviderError> {
            self.requests.lock().unwrap().push(request.clone());
            let (tx, rx) = mpsc::channel(4);
            tx.try_send(LlmEvent::TextDelta("ok".to_string())).unwrap();
            tx.try_send(LlmEvent::Done {
                stop_reason: StopReason::EndTurn,
                usage: Default::default(),
            })
            .unwrap();
            Ok(rx)
        }
    }

    fn test_config() -> Config {
        let mut config = Config::resolve(&CliArgs {
            provider: Some("anthropic".to_string()),
            api_key: Some("sk-test".to_string()),
            base_url: None,
            model: Some("parent-model".to_string()),
            max_tokens: Some(4096),
            thinking: None,
            thinking_budget: None,
            max_turns: Some(10),
            max_tool_call_malformed_turns: Some(3),
            max_tool_call_failure_turns: Some(3),
            system_prompt: Some("PARENT SYSTEM PROMPT".to_string()),
            profile: None,
            auto_approve: true,
            project_dir: None,
        })
        .expect("config");
        config.session.enabled = false;
        config.tools.auto_approve = true;
        config
    }

    fn build_engine(
        provider: Arc<dyn LlmProvider>,
        config: Config,
        tools: ToolRegistry,
        workspace: &std::path::Path,
    ) -> AgentEngine {
        AgentEngine::new_with_provider_and_env(
            provider,
            config,
            tools,
            Arc::new(NullSink),
            workspace.to_path_buf(),
            Vec::new(),
        )
    }

    fn real_parent_tools(workspace: &std::path::Path) -> ToolRegistry {
        let mut tools = ToolRegistry::new();
        tools.register(stub("Read", "read a file", false).0);
        let spawner = AgentSpawner::new(
            CapturingProvider::new(),
            test_config(),
            workspace.to_path_buf(),
            ToolPolicy::Unrestricted,
        );
        tools.register(Box::new(SpawnTool::new(Arc::new(spawner))));
        tools.register(stub("ListAgents", "list sub-agents", true).0);
        tools.register(Box::new(ExecCommandTool::new_with_background_tasks(
            workspace.to_path_buf(),
            Vec::new(),
            Arc::new(BackgroundTaskManager::with_temp_dir()),
        )));
        tools
    }

    fn fork_task() -> SubAgentConfig {
        SubAgentConfig {
            name: "forker".to_string(),
            prompt: "do fork work".to_string(),
            max_turns: 5,
            max_tokens: 1024,
            system_prompt: None,
            agent_type: Some("fork".to_string()),
        }
    }

    fn def_signature(defs: &[aion_types::tool::ToolDef]) -> Vec<(String, String, String, bool)> {
        defs.iter()
            .map(|def| {
                (
                    def.name.clone(),
                    def.description.clone(),
                    serde_json::to_string(&def.input_schema).unwrap(),
                    def.deferred,
                )
            })
            .collect()
    }

    #[test]
    fn publish_fork_snapshot_sets_system_model_policy_tools_and_stripped_messages() {
        let workspace = tempfile::tempdir().unwrap();
        let (read, _) = stub("Read", "read a file", false);
        let mut tools = ToolRegistry::new();
        tools.register(read);
        let provider = CapturingProvider::new();
        let mut engine = build_engine(provider, test_config(), tools, workspace.path());
        engine.set_tool_policy(ToolPolicy::deny(["Spawn"]));
        engine.messages = vec![
            Message::new(
                Role::User,
                vec![ContentBlock::Text {
                    text: "parent question".to_string(),
                }],
            ),
            Message::new(
                Role::Assistant,
                vec![ContentBlock::ToolUse {
                    id: "call_spawn".to_string(),
                    name: "Spawn".to_string(),
                    input: json!({}),
                    extra: None,
                }],
            ),
        ];
        engine.refresh_local_context_estimate();
        let parent_usage = engine.context_state.context_usage;
        let slot: Arc<RwLock<Option<ForkSnapshot>>> = Arc::new(RwLock::new(None));
        engine.set_fork_snapshot_slot(Arc::clone(&slot));
        engine.publish_fork_snapshot();

        let snapshot = slot.read().unwrap().clone().expect("snapshot published");
        assert_eq!(snapshot.system_prompt, "PARENT SYSTEM PROMPT");
        assert_eq!(snapshot.model, "parent-model");
        assert_eq!(snapshot.tool_policy, ToolPolicy::deny(["Spawn"]));
        assert_eq!(snapshot.tools.tool_names(), vec!["Read"]);
        assert_eq!(
            snapshot.messages.len(),
            1,
            "trailing assistant tool-use batch is stripped"
        );
        assert_eq!(snapshot.messages[0].role, Role::User);
        assert_eq!(snapshot.max_tokens, Some(4096));
        assert_eq!(snapshot.parent_context_usage, parent_usage);
        assert!(snapshot.parent_context_usage > 0);
    }

    #[test]
    fn publish_fork_snapshot_is_noop_without_slot() {
        let workspace = tempfile::tempdir().unwrap();
        let provider = CapturingProvider::new();
        let mut engine = build_engine(provider, test_config(), ToolRegistry::new(), workspace.path());
        engine.messages = vec![Message::new(
            Role::User,
            vec![ContentBlock::Text {
                text: "hello".to_string(),
            }],
        )];
        assert!(engine.fork_snapshot_slot.is_none());
        engine.publish_fork_snapshot();
        assert_eq!(engine.messages.len(), 1, "publishing does not mutate engine state");
    }

    #[tokio::test]
    async fn fork_denied_tool_returns_fork_restricted_error_without_execution() {
        let workspace = tempfile::tempdir().unwrap();
        let mut tools = ToolRegistry::new();
        let mut counters = Vec::new();
        for name in [
            "Spawn",
            "ListAgents",
            "TaskStop",
            "AskUserQuestion",
            "EnterPlanMode",
            "BashOutput",
        ] {
            let (tool, calls) = stub(name, "stub", false);
            tools.register(tool);
            counters.push((name, calls));
        }
        let (read, read_calls) = stub("Read", "read a file", false);
        tools.register(read);
        let provider = CapturingProvider::new();
        let mut engine = build_engine(provider, test_config(), tools, workspace.path());
        engine.set_fork_denied_tools(fork_denied_tools(false));

        let calls: Vec<ContentBlock> = [
            "Spawn",
            "ListAgents",
            "TaskStop",
            "AskUserQuestion",
            "EnterPlanMode",
            "BashOutput",
        ]
        .iter()
        .enumerate()
        .map(|(index, name)| ContentBlock::ToolUse {
            id: format!("call_{index}"),
            name: (*name).to_string(),
            input: json!({}),
            extra: None,
        })
        .chain(std::iter::once(ContentBlock::ToolUse {
            id: "call_read".to_string(),
            name: "Read".to_string(),
            input: json!({"file_path": "x"}),
            extra: None,
        }))
        .collect();

        let output = engine.execute_tool_round(&calls).await.unwrap();
        assert_eq!(output.tool_results.len(), 7);
        for (index, (name, counter)) in counters.iter().enumerate() {
            let ContentBlock::ToolResult { content, is_error, .. } = &output.tool_results[index] else {
                panic!("expected tool result for {name}");
            };
            assert!(*is_error, "{name} must be rejected");
            assert!(
                content.contains("not available to forked sub-agents"),
                "{name}: {content}"
            );
            assert_eq!(counter.load(Ordering::SeqCst), 0, "{name} must not execute");
        }
        let ContentBlock::ToolResult { content, is_error, .. } = &output.tool_results[6] else {
            panic!("expected Read result");
        };
        assert!(!*is_error, "allowed tools still execute: {content}");
        assert_eq!(read_calls.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn fork_tool_definitions_match_parent_normal_defs() {
        let workspace = tempfile::tempdir().unwrap();
        let provider = CapturingProvider::new();
        let mut parent = build_engine(
            provider.clone(),
            test_config(),
            real_parent_tools(workspace.path()),
            workspace.path(),
        );
        parent.set_tool_policy(ToolPolicy::Unrestricted);
        let slot: Arc<RwLock<Option<ForkSnapshot>>> = Arc::new(RwLock::new(None));
        parent.set_fork_snapshot_slot(Arc::clone(&slot));
        parent.publish_fork_snapshot();
        let snapshot = slot.read().unwrap().clone().unwrap();

        let spawner = AgentSpawner::new(
            provider,
            test_config(),
            workspace.path().to_path_buf(),
            ToolPolicy::Unrestricted,
        );
        let fork = spawner.build_fork_engine(&fork_task(), &snapshot, Arc::new(CancelFlag::new()), Arc::new(NullSink));
        let parent_defs = parent.tool_definitions_for_turn(TurnKind::Normal);
        let fork_defs = fork.tool_definitions_for_turn(TurnKind::Normal);
        assert_eq!(
            def_signature(&parent_defs),
            def_signature(&fork_defs),
            "fork tool definitions must equal the parent request definitions"
        );
        assert!(
            fork_defs.iter().any(|def| def.name == "Spawn" && def.deferred),
            "fork-denied tools stay advertised with identical definitions"
        );
    }

    #[test]
    fn seed_fork_context_sets_estimate_and_compact_watermark() {
        let workspace = tempfile::tempdir().unwrap();
        let provider = CapturingProvider::new();
        let mut engine = build_engine(provider, test_config(), ToolRegistry::new(), workspace.path());
        let history = vec![
            Message::new(
                Role::User,
                vec![ContentBlock::Text {
                    text: "inherited question".to_string(),
                }],
            ),
            Message::new(
                Role::Assistant,
                vec![ContentBlock::Text {
                    text: "inherited answer".to_string(),
                }],
            ),
        ];
        engine.seed_fork_context(history);
        assert_eq!(engine.messages.len(), 2);
        assert!(
            engine.context_state.context_usage > 0,
            "seeded context must be estimated"
        );
        assert_eq!(
            engine.compact_state.last_input_tokens, engine.context_state.context_usage,
            "compact watermark tracks the seeded estimate"
        );
    }

    #[tokio::test]
    async fn fork_first_request_matches_parent_system_tools_and_history_prefix() {
        let workspace = tempfile::tempdir().unwrap();
        let provider = CapturingProvider::new();
        let mut parent = build_engine(
            provider.clone(),
            test_config(),
            real_parent_tools(workspace.path()),
            workspace.path(),
        );
        parent.set_tool_policy(ToolPolicy::Unrestricted);
        let slot: Arc<RwLock<Option<ForkSnapshot>>> = Arc::new(RwLock::new(None));
        parent.set_fork_snapshot_slot(Arc::clone(&slot));
        parent.run("hello parent", "parent-msg").await.unwrap();
        // Publishing happens at tool-round start in real runs; for this direct
        // run we publish the snapshot after the completed turn.
        parent.publish_fork_snapshot();
        let snapshot = slot.read().unwrap().clone().unwrap();
        let parent_request = provider.requests().last().expect("parent request").clone();

        let fork_provider = CapturingProvider::new();
        let spawner = AgentSpawner::new(
            fork_provider.clone(),
            test_config(),
            workspace.path().to_path_buf(),
            ToolPolicy::Unrestricted,
        );
        let mut fork_engine =
            spawner.build_fork_engine(&fork_task(), &snapshot, Arc::new(CancelFlag::new()), Arc::new(NullSink));
        let first_message = snapshot.first_user_message("do fork work");
        fork_engine.run(&first_message, "fork-msg").await.unwrap();
        let fork_request = &fork_provider.requests()[0];

        assert_eq!(fork_request.model, parent_request.model);
        assert_eq!(
            fork_request.max_tokens, parent_request.max_tokens,
            "fork request max_tokens must match the parent snapshot"
        );
        assert_eq!(fork_request.system, parent_request.system);
        assert_eq!(
            def_signature(&fork_request.tools),
            def_signature(&parent_request.tools),
            "tools must match the parent request byte-for-byte"
        );
        let parent_messages: Vec<Value> = parent_request
            .messages
            .iter()
            .map(|message| serde_json::to_value(message).unwrap())
            .collect();
        let fork_prefix: Vec<Value> = fork_request.messages[..parent_messages.len()]
            .iter()
            .map(|message| serde_json::to_value(message).unwrap())
            .collect();
        assert_eq!(
            fork_prefix, parent_messages,
            "fork history must start with the parent prefix"
        );
        let last_text = fork_request
            .messages
            .last()
            .and_then(|message| {
                message.content.iter().find_map(|block| match block {
                    ContentBlock::Text { text } => Some(text.clone()),
                    _ => None,
                })
            })
            .expect("fork task text");
        assert!(last_text.starts_with(FORK_PREAMBLE), "{last_text}");
        assert!(last_text.ends_with("do fork work"), "{last_text}");
    }

    #[tokio::test]
    async fn fork_exec_command_instance_has_no_background() {
        let workspace = tempfile::tempdir().unwrap();
        let provider = CapturingProvider::new();
        let mut parent = build_engine(
            provider,
            test_config(),
            real_parent_tools(workspace.path()),
            workspace.path(),
        );
        parent.set_tool_policy(ToolPolicy::Unrestricted);
        let slot: Arc<RwLock<Option<ForkSnapshot>>> = Arc::new(RwLock::new(None));
        parent.set_fork_snapshot_slot(Arc::clone(&slot));
        parent.publish_fork_snapshot();
        let snapshot = slot.read().unwrap().clone().unwrap();

        let spawner = AgentSpawner::new(
            CapturingProvider::new(),
            test_config(),
            workspace.path().to_path_buf(),
            ToolPolicy::Unrestricted,
        );
        let fork = spawner.build_fork_engine(&fork_task(), &snapshot, Arc::new(CancelFlag::new()), Arc::new(NullSink));
        let parent_tool = parent.tools.get("ExecCommand").expect("parent exec");
        let fork_tool = fork.tools.get("ExecCommand").expect("fork exec");
        assert_eq!(fork_tool.description(), parent_tool.description());
        assert_eq!(fork_tool.input_schema(), parent_tool.input_schema());

        let result = fork_tool
            .execute(json!({"cmd": "echo hi", "run_in_background": true}))
            .await;
        assert!(result.is_error, "{}", result.content);
        assert!(
            result
                .content
                .contains("Background execution is not available in this session"),
            "{}",
            result.content
        );
    }

    #[tokio::test]
    async fn fork_spawn_guard_tool_rejects_without_parent_manager() {
        let workspace = tempfile::tempdir().unwrap();
        let parent_provider = CapturingProvider::new();
        let mut parent = build_engine(
            parent_provider,
            test_config(),
            real_parent_tools(workspace.path()),
            workspace.path(),
        );
        parent.set_tool_policy(ToolPolicy::Unrestricted);
        let slot: Arc<RwLock<Option<ForkSnapshot>>> = Arc::new(RwLock::new(None));
        parent.set_fork_snapshot_slot(Arc::clone(&slot));
        parent.publish_fork_snapshot();
        let snapshot = slot.read().unwrap().clone().unwrap();

        let spawner = AgentSpawner::new(
            CapturingProvider::new(),
            test_config(),
            workspace.path().to_path_buf(),
            ToolPolicy::Unrestricted,
        );
        let fork = spawner.build_fork_engine(&fork_task(), &snapshot, Arc::new(CancelFlag::new()), Arc::new(NullSink));
        let parent_spawn = parent.tools.get("Spawn").expect("parent Spawn");
        let fork_spawn = fork.tools.get("Spawn").expect("fork Spawn guard");
        assert_eq!(
            fork_spawn.description(),
            parent_spawn.description(),
            "guard Spawn keeps the parent definition for cache parity"
        );
        assert_eq!(fork_spawn.input_schema(), parent_spawn.input_schema());

        let result = fork_spawn
            .execute(json!({"tasks": [{"name": "child", "prompt": "p"}]}))
            .await;
        assert!(result.is_error, "guard Spawn must reject calls: {}", result.content);
        assert!(
            result.content.contains("not available to forked sub-agents"),
            "{}",
            result.content
        );
    }

    #[tokio::test]
    async fn dropping_parent_engine_releases_fork_snapshot_and_spawn_tool() {
        let workspace = tempfile::tempdir().unwrap();
        let slot: Arc<RwLock<Option<ForkSnapshot>>> = Arc::new(RwLock::new(None));
        let slot_weak = Arc::downgrade(&slot);

        let mut tools = ToolRegistry::new();
        let (probe, probe_calls) = stub("Read", "read a file", false);
        let probe_weak = Arc::downgrade(&probe_calls);
        drop(probe_calls);
        tools.register(probe);
        let spawner = AgentSpawner::new(
            CapturingProvider::new(),
            test_config(),
            workspace.path().to_path_buf(),
            ToolPolicy::Unrestricted,
        );
        tools.register(Box::new(
            SpawnTool::new(Arc::new(spawner)).with_fork_slot(Arc::clone(&slot)),
        ));

        let mut engine = build_engine(CapturingProvider::new(), test_config(), tools, workspace.path());
        engine.set_fork_snapshot_slot(Arc::clone(&slot));
        engine.messages = vec![Message::new(
            Role::User,
            vec![ContentBlock::Text {
                text: "parent history".to_string(),
            }],
        )];
        engine.publish_fork_snapshot();
        assert!(slot.read().unwrap().is_some(), "snapshot must be published");

        drop(slot);
        let live = slot_weak
            .upgrade()
            .expect("engine must hold the only strong slot handle");
        assert!(live.read().unwrap().is_some());
        drop(live);

        drop(engine);

        assert!(
            slot_weak.upgrade().is_none(),
            "slot and its snapshot must be released after the parent engine drops"
        );
        assert!(
            probe_weak.upgrade().is_none(),
            "snapshot tool registry must be released after the parent engine drops"
        );
    }

    #[derive(Default)]
    struct LogFields {
        events: Mutex<Vec<HashMap<String, String>>>,
    }

    #[derive(Default)]
    struct FieldCollector {
        fields: HashMap<String, String>,
    }

    impl tracing::field::Visit for FieldCollector {
        fn record_str(&mut self, field: &tracing::field::Field, value: &str) {
            self.fields.insert(field.name().to_string(), value.to_string());
        }

        fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
            self.fields.insert(
                field.name().to_string(),
                format!("{value:?}").trim_matches('"').to_string(),
            );
        }

        fn record_u64(&mut self, field: &tracing::field::Field, value: u64) {
            self.fields.insert(field.name().to_string(), value.to_string());
        }
    }

    impl tracing::Subscriber for LogFields {
        fn register_callsite(&self, _metadata: &'static tracing::Metadata<'static>) -> tracing::subscriber::Interest {
            tracing::subscriber::Interest::sometimes()
        }

        fn enabled(&self, _metadata: &tracing::Metadata<'_>) -> bool {
            true
        }

        fn new_span(&self, _span: &tracing::span::Attributes<'_>) -> tracing::span::Id {
            tracing::span::Id::from_u64(1)
        }

        fn record(&self, _span: &tracing::span::Id, _values: &tracing::span::Record<'_>) {}

        fn record_follows_from(&self, _span: &tracing::span::Id, _follows: &tracing::span::Id) {}

        fn event(&self, event: &tracing::Event<'_>) {
            let mut collector = FieldCollector::default();
            event.record(&mut collector);
            self.events.lock().unwrap().push(collector.fields);
        }

        fn enter(&self, _span: &tracing::span::Id) {}

        fn exit(&self, _span: &tracing::span::Id) {}
    }

    #[tokio::test]
    async fn build_fork_engine_consumes_snapshot_generation_fields() {
        let workspace = tempfile::tempdir().unwrap();
        let mut config = test_config();
        config.max_tokens = Some(2048);
        config.thinking = None;
        let mut parent = build_engine(
            CapturingProvider::new(),
            config.clone(),
            ToolRegistry::new(),
            workspace.path(),
        );
        parent.set_tool_policy(ToolPolicy::Unrestricted);
        let slot: Arc<RwLock<Option<ForkSnapshot>>> = Arc::new(RwLock::new(None));
        parent.set_fork_snapshot_slot(Arc::clone(&slot));
        parent.publish_fork_snapshot();
        let mut snapshot = slot.read().unwrap().clone().unwrap();

        // Parent runtime generation parameters that differ from the spawner's
        // base config.
        snapshot.max_tokens = Some(4096);
        snapshot.thinking = Some(ThinkingConfig::Enabled { budget_tokens: 2048 });
        snapshot.compat.image_input = Some(ImageInputCapability::Unsupported);
        snapshot.parent_context_usage = 4321;

        let logs = Arc::new(LogFields::default());
        let guard = tracing::subscriber::set_default(logs.clone());
        let fork_provider = CapturingProvider::new();
        let mut spawner_config = config;
        spawner_config.thinking = Some(ThinkingConfig::Disabled);
        spawner_config.compat.image_input = Some(ImageInputCapability::Supported);
        let spawner = AgentSpawner::new(
            fork_provider.clone(),
            spawner_config,
            workspace.path().to_path_buf(),
            ToolPolicy::Unrestricted,
        );
        let mut fork =
            spawner.build_fork_engine(&fork_task(), &snapshot, Arc::new(CancelFlag::new()), Arc::new(NullSink));
        drop(guard);

        assert_eq!(
            fork.compat().image_input,
            Some(ImageInputCapability::Unsupported),
            "fork engine must use the snapshot compat"
        );
        {
            let events = logs.events.lock().unwrap();
            let build_log = events
                .iter()
                .find(|fields| {
                    fields
                        .get("message")
                        .is_some_and(|message| message == "building fork sub-agent engine")
                })
                .expect("fork build must log parent_context_usage");
            assert_eq!(build_log.get("parent_context_usage").map(String::as_str), Some("4321"));
        }

        fork.run(&snapshot.first_user_message("do fork work"), "fork-msg")
            .await
            .unwrap();
        let request = &fork_provider.requests()[0];
        assert_eq!(
            request.max_tokens,
            Some(4096),
            "snapshot max_tokens wins over base config and task default"
        );
        match &request.thinking {
            Some(ThinkingConfig::Enabled { budget_tokens }) => assert_eq!(*budget_tokens, 2048),
            other => panic!("fork must inherit snapshot thinking, got {other:?}"),
        }

        // Without a parent max_tokens the task limit applies.
        snapshot.max_tokens = None;
        let fallback_provider = CapturingProvider::new();
        let spawner = AgentSpawner::new(
            fallback_provider.clone(),
            test_config(),
            workspace.path().to_path_buf(),
            ToolPolicy::Unrestricted,
        );
        let mut fork =
            spawner.build_fork_engine(&fork_task(), &snapshot, Arc::new(CancelFlag::new()), Arc::new(NullSink));
        fork.run(&snapshot.first_user_message("do fork work"), "fork-msg-2")
            .await
            .unwrap();
        assert_eq!(fallback_provider.requests()[0].max_tokens, Some(1024));
    }

    #[tokio::test]
    async fn fork_exec_command_instance_preserves_explicit_approval() {
        let workspace = tempfile::tempdir().unwrap();
        let mut config = test_config();
        config.tools.exec_command_requires_explicit_approval = true;
        let mut tools = ToolRegistry::new();
        tools.register(Box::new(
            ExecCommandTool::new_with_background_tasks(
                workspace.path().to_path_buf(),
                Vec::new(),
                Arc::new(BackgroundTaskManager::with_temp_dir()),
            )
            .with_explicit_approval(true),
        ));
        let mut parent = build_engine(CapturingProvider::new(), config.clone(), tools, workspace.path());
        parent.set_tool_policy(ToolPolicy::Unrestricted);
        let slot: Arc<RwLock<Option<ForkSnapshot>>> = Arc::new(RwLock::new(None));
        parent.set_fork_snapshot_slot(Arc::clone(&slot));
        parent.publish_fork_snapshot();
        let snapshot = slot.read().unwrap().clone().unwrap();

        let spawner = AgentSpawner::new(
            CapturingProvider::new(),
            config,
            workspace.path().to_path_buf(),
            ToolPolicy::Unrestricted,
        );
        let fork = spawner.build_fork_engine(&fork_task(), &snapshot, Arc::new(CancelFlag::new()), Arc::new(NullSink));
        let parent_exec = parent.tools.get("ExecCommand").expect("parent ExecCommand");
        let fork_exec = fork.tools.get("ExecCommand").expect("fork ExecCommand");
        assert!(parent_exec.requires_explicit_approval());
        assert!(
            fork_exec.requires_explicit_approval(),
            "fork ExecCommand replacement must keep explicit approval semantics"
        );
        assert_eq!(fork_exec.description(), parent_exec.description());
        assert_eq!(fork_exec.input_schema(), parent_exec.input_schema());
    }

    #[tokio::test]
    async fn fork_restricted_covers_all_denied_tools_and_exec_explicit() {
        let workspace = tempfile::tempdir().unwrap();
        let mut tools = ToolRegistry::new();
        let mut counters: HashMap<String, Arc<AtomicUsize>> = HashMap::new();
        for &name in FORK_DENIED_TOOLS {
            let (tool, calls) = stub(name, "stub", false);
            tools.register(tool);
            counters.insert(name.to_string(), calls);
        }
        let (exec, exec_calls) = stub("ExecCommand", "exec", false);
        tools.register(exec);
        counters.insert("ExecCommand".to_string(), exec_calls);
        let allowed = [
            "Read",
            "Write",
            "Edit",
            "ApplyPatch",
            "Grep",
            "Glob",
            "ViewImage",
            "TaskCreate",
            "TaskUpdate",
            "TaskList",
            "Skill",
        ];
        for &name in &allowed {
            let (tool, calls) = stub(name, "stub", false);
            tools.register(tool);
            counters.insert(name.to_string(), calls);
        }
        let provider = CapturingProvider::new();
        let mut engine = build_engine(provider, test_config(), tools, workspace.path());
        engine.set_fork_denied_tools(fork_denied_tools(false));

        let mut calls: Vec<ContentBlock> = FORK_DENIED_TOOLS
            .iter()
            .enumerate()
            .map(|(index, name)| ContentBlock::ToolUse {
                id: format!("denied_{index}"),
                name: (*name).to_string(),
                input: json!({}),
                extra: None,
            })
            .collect();
        calls.push(ContentBlock::ToolUse {
            id: "exec_allowed".to_string(),
            name: "ExecCommand".to_string(),
            input: json!({}),
            extra: None,
        });
        for (index, name) in allowed.iter().enumerate() {
            calls.push(ContentBlock::ToolUse {
                id: format!("allowed_{index}"),
                name: (*name).to_string(),
                input: json!({}),
                extra: None,
            });
        }
        let output = engine.execute_tool_round(&calls).await.unwrap();
        assert_eq!(output.tool_results.len(), calls.len());
        let result_at = |index: usize| -> (&str, bool) {
            match &output.tool_results[index] {
                ContentBlock::ToolResult { content, is_error, .. } => (content.as_str(), *is_error),
                _ => panic!("expected tool result at {index}"),
            }
        };

        for (index, name) in FORK_DENIED_TOOLS.iter().enumerate() {
            let (content, is_error) = result_at(index);
            assert!(is_error, "{name} must be rejected: {content}");
            assert!(
                content.contains("not available to forked sub-agents"),
                "{name}: {content}"
            );
            assert_eq!(counters[*name].load(Ordering::SeqCst), 0, "{name} must not execute");
        }
        for name in [
            "Spawn",
            "ListAgents",
            "SendMessage",
            "WaitAgent",
            "InterruptAgent",
            "ResumeAgent",
            "CloseAgent",
        ] {
            let index = FORK_DENIED_TOOLS.iter().position(|n| *n == name).unwrap();
            let (content, _) = result_at(index);
            assert!(
                content.contains("cannot spawn or manage other sub-agents"),
                "{name}: {content}"
            );
        }
        for name in [
            "TaskOutput",
            "TaskStop",
            "BashOutput",
            "KillShell",
            "ListBackgroundTasks",
            "Monitor",
        ] {
            let index = FORK_DENIED_TOOLS.iter().position(|n| *n == name).unwrap();
            let (content, _) = result_at(index);
            assert!(content.contains("cannot manage background tasks"), "{name}: {content}");
        }
        let ask_index = FORK_DENIED_TOOLS.iter().position(|n| *n == "AskUserQuestion").unwrap();
        assert!(
            result_at(ask_index)
                .0
                .contains("report what the parent needs to decide")
        );
        for name in ["EnterPlanMode", "ExitPlanMode"] {
            let index = FORK_DENIED_TOOLS.iter().position(|n| *n == name).unwrap();
            let (content, _) = result_at(index);
            assert!(content.contains("plan mode is disabled for forks"), "{name}: {content}");
        }

        // ExecCommand is allowed in the default mode and in the same mixed batch.
        let (exec_content, exec_is_error) = result_at(FORK_DENIED_TOOLS.len());
        assert!(
            !exec_is_error,
            "ExecCommand must run when explicit approval is off: {exec_content}"
        );
        assert_eq!(counters["ExecCommand"].load(Ordering::SeqCst), 1);
        for (offset, name) in allowed.iter().enumerate() {
            let index = FORK_DENIED_TOOLS.len() + 1 + offset;
            let (content, is_error) = result_at(index);
            assert!(!is_error, "{name} must execute in a fork: {content}");
            assert_eq!(counters[*name].load(Ordering::SeqCst), 1, "{name} execution count");
        }

        // With explicit approval enabled, ExecCommand joins the deny set.
        engine.set_fork_denied_tools(fork_denied_tools(true));
        let output = engine
            .execute_tool_round(&[ContentBlock::ToolUse {
                id: "exec_denied".to_string(),
                name: "ExecCommand".to_string(),
                input: json!({}),
                extra: None,
            }])
            .await
            .unwrap();
        let ContentBlock::ToolResult { content, is_error, .. } = &output.tool_results[0] else {
            panic!("expected ExecCommand result");
        };
        assert!(
            *is_error,
            "ExecCommand must be rejected with explicit approval on: {content}"
        );
        assert!(
            content.contains("not available to forked sub-agents in this runtime"),
            "{content}"
        );
        assert!(content.contains("do not run shell commands"), "{content}");
        assert_eq!(
            counters["ExecCommand"].load(Ordering::SeqCst),
            1,
            "denied ExecCommand must not execute"
        );
    }
}

#[cfg(test)]
mod plan_mode_guard_tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use async_trait::async_trait;
    use serde_json::{Value, json};
    use tokio::sync::mpsc;

    use aion_config::config::{CliArgs, Config};
    use aion_protocol::events::ToolCategory;
    use aion_providers::{LlmProvider, ProviderError};
    use aion_tools::Tool;
    use aion_tools::registry::ToolRegistry;
    use aion_types::llm::{LlmEvent, LlmRequest};
    use aion_types::message::{ContentBlock, StopReason};
    use aion_types::tool::ToolResult;

    use super::super::AgentEngine;
    use crate::output::null_sink::NullSink;

    struct StubTool {
        name: &'static str,
        category: ToolCategory,
        calls: Arc<AtomicUsize>,
    }

    #[async_trait]
    impl Tool for StubTool {
        fn name(&self) -> &str {
            self.name
        }

        fn description(&self) -> &str {
            "stub tool"
        }

        fn input_schema(&self) -> Value {
            json!({"type": "object"})
        }

        fn is_concurrency_safe(&self, _input: &Value) -> bool {
            true
        }

        async fn execute(&self, _input: Value) -> ToolResult {
            self.calls.fetch_add(1, Ordering::SeqCst);
            ToolResult {
                content: format!("{} ok", self.name),
                is_error: false,
            }
        }

        fn category(&self) -> ToolCategory {
            self.category
        }
    }

    fn stub(name: &'static str, category: ToolCategory) -> (Box<StubTool>, Arc<AtomicUsize>) {
        let calls = Arc::new(AtomicUsize::new(0));
        (
            Box::new(StubTool {
                name,
                category,
                calls: Arc::clone(&calls),
            }),
            calls,
        )
    }

    struct TextProvider;

    #[async_trait]
    impl LlmProvider for TextProvider {
        async fn stream(&self, _request: &LlmRequest) -> Result<mpsc::Receiver<LlmEvent>, ProviderError> {
            let (tx, rx) = mpsc::channel(4);
            tx.try_send(LlmEvent::TextDelta("ok".to_string())).unwrap();
            tx.try_send(LlmEvent::Done {
                stop_reason: StopReason::EndTurn,
                usage: Default::default(),
            })
            .unwrap();
            Ok(rx)
        }
    }

    fn test_config() -> Config {
        let mut config = Config::resolve(&CliArgs {
            provider: Some("anthropic".to_string()),
            api_key: Some("sk-test".to_string()),
            base_url: None,
            model: Some("parent-model".to_string()),
            max_tokens: Some(4096),
            thinking: None,
            thinking_budget: None,
            max_turns: Some(10),
            max_tool_call_malformed_turns: Some(3),
            max_tool_call_failure_turns: Some(3),
            system_prompt: Some("PARENT SYSTEM PROMPT".to_string()),
            profile: None,
            auto_approve: true,
            project_dir: None,
        })
        .expect("config");
        config.session.enabled = false;
        config.tools.auto_approve = true;
        config
    }

    fn tool_use(id: &str, name: &str, input: Value) -> ContentBlock {
        ContentBlock::ToolUse {
            id: id.to_string(),
            name: name.to_string(),
            input,
            extra: None,
        }
    }

    #[tokio::test]
    async fn plan_mode_rejects_spawn_and_other_exec_tools_at_execution_layer() {
        let workspace = tempfile::tempdir().unwrap();
        let mut tools = ToolRegistry::new();
        let (spawn, spawn_calls) = stub("Spawn", ToolCategory::Exec);
        let (write, write_calls) = stub("Write", ToolCategory::Exec);
        let (read, read_calls) = stub("Read", ToolCategory::Info);
        let (exit_plan, exit_calls) = stub("ExitPlanMode", ToolCategory::Info);
        tools.register(spawn);
        tools.register(write);
        tools.register(read);
        tools.register(exit_plan);
        let mut engine = AgentEngine::new_with_provider_and_env(
            Arc::new(TextProvider),
            test_config(),
            tools,
            Arc::new(NullSink),
            workspace.path().to_path_buf(),
            Vec::new(),
        );
        engine.plan_state.is_active = true;

        let calls = vec![
            tool_use(
                "c_spawn",
                "Spawn",
                json!({"tasks": [{"name": "forker", "prompt": "p", "subagent_type": "fork"}]}),
            ),
            tool_use("c_write", "Write", json!({})),
            tool_use("c_read", "Read", json!({})),
            tool_use("c_exit", "ExitPlanMode", json!({})),
        ];
        let output = engine.execute_tool_round(&calls).await.unwrap();
        assert_eq!(output.tool_results.len(), 4);

        for (index, name, counter) in [(0, "Spawn", &spawn_calls), (1, "Write", &write_calls)] {
            let ContentBlock::ToolResult { content, is_error, .. } = &output.tool_results[index] else {
                panic!("expected tool result for {name}");
            };
            assert!(*is_error, "{name} must be rejected in plan mode: {content}");
            assert!(content.contains("not available in plan mode"), "{name}: {content}");
            assert!(content.contains("Exit plan mode"), "{name}: {content}");
            assert_eq!(counter.load(Ordering::SeqCst), 0, "{name} must not execute");
        }

        let ContentBlock::ToolResult { content, is_error, .. } = &output.tool_results[2] else {
            panic!("expected Read result");
        };
        assert!(!*is_error, "Info tools stay available in plan mode: {content}");
        assert_eq!(read_calls.load(Ordering::SeqCst), 1);

        let ContentBlock::ToolResult { content, is_error, .. } = &output.tool_results[3] else {
            panic!("expected ExitPlanMode result");
        };
        assert!(!*is_error, "ExitPlanMode must stay available in plan mode: {content}");
        assert_eq!(exit_calls.load(Ordering::SeqCst), 1);
        assert_eq!(spawn_calls.load(Ordering::SeqCst), 0);

        // Leaving plan mode restores normal execution for the same tools.
        engine.plan_state.is_active = false;
        let output = engine
            .execute_tool_round(&[tool_use("c_spawn_again", "Spawn", json!({}))])
            .await
            .unwrap();
        let ContentBlock::ToolResult { is_error, .. } = &output.tool_results[0] else {
            panic!("expected Spawn result");
        };
        assert!(!*is_error, "Spawn runs again after leaving plan mode");
        assert_eq!(spawn_calls.load(Ordering::SeqCst), 1);
    }
}
