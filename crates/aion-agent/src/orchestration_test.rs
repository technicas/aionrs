use super::*;

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    // -- truncate_display -----------------------------------------------------

    #[test]
    fn truncate_display_ascii_short_unchanged() {
        assert_eq!(truncate_display("hello", 10), "hello");
    }

    #[test]
    fn truncate_display_ascii_truncated() {
        let result = truncate_display("hello world", 5);
        assert!(result.ends_with("..."));
        assert!(result.len() <= 20);
    }

    #[test]
    fn truncate_display_cjk_does_not_panic() {
        // 200 CJK chars: each is 3 bytes, so byte index 200 falls mid-character
        let cjk: String = "你好世界测试".chars().cycle().take(200).collect();
        let result = truncate_display(&cjk, 50);
        assert!(result.ends_with("..."));
    }

    #[test]
    fn truncate_display_mixed_cjk_ascii_does_not_panic() {
        let mixed = "abc你好def世界ghi测试".repeat(20);
        let result = truncate_display(&mixed, 30);
        assert!(result.ends_with("..."));
    }

    // -- truncate_result ------------------------------------------------------

    #[test]
    fn truncate_result_short_unchanged() {
        let s = "short content";
        assert_eq!(truncate_result(s, 1000), s);
    }

    #[test]
    fn truncate_result_cjk_does_not_panic() {
        let cjk: String = "这是一段较长的中文内容用于测试截断功能".repeat(50);
        let result = truncate_result(&cjk, 100);
        assert!(result.contains("truncated"));
    }

    #[test]
    fn truncate_result_mixed_cjk_ascii_does_not_panic() {
        let mixed = "Hello你好World世界Test测试".repeat(100);
        let result = truncate_result(&mixed, 200);
        assert!(result.contains("truncated"));
    }

    // -- maybe_append_deferred_hint -------------------------------------------

    #[test]
    fn deferred_hint_appended_when_required_field_missing() {
        let schema = json!({
            "type": "object",
            "properties": { "tasks": { "type": "array" } },
            "required": ["tasks"]
        });
        let input = json!({});
        let result = maybe_append_deferred_hint("Missing or invalid 'tasks' array", schema, &input);
        assert!(result.contains("Missing or invalid 'tasks' array"));
        assert!(result.contains("ToolSearch"));
    }

    #[test]
    fn deferred_hint_not_appended_when_required_fields_present() {
        let schema = json!({
            "type": "object",
            "properties": { "tasks": { "type": "array" } },
            "required": ["tasks"]
        });
        let input = json!({"tasks": [{"name": "t1", "prompt": "do x"}]});
        let result = maybe_append_deferred_hint("Some runtime error", schema, &input);
        assert_eq!(result, "Some runtime error");
        assert!(!result.contains("ToolSearch"));
    }

    #[test]
    fn deferred_hint_not_appended_when_no_required_field() {
        let schema = json!({
            "type": "object",
            "properties": {}
        });
        let input = json!({});
        let result = maybe_append_deferred_hint("some error", schema, &input);
        assert_eq!(result, "some error");
    }

    #[test]
    fn deferred_hint_not_appended_when_required_is_empty() {
        let schema = json!({
            "type": "object",
            "properties": {},
            "required": []
        });
        let input = json!({});
        let result = maybe_append_deferred_hint("some error", schema, &input);
        assert_eq!(result, "some error");
    }

    #[test]
    fn deferred_hint_appended_for_partial_missing_fields() {
        let schema = json!({
            "type": "object",
            "properties": {
                "a": { "type": "string" },
                "b": { "type": "string" }
            },
            "required": ["a", "b"]
        });
        let input = json!({"a": "present"});
        let result = maybe_append_deferred_hint("validation failed", schema, &input);
        assert!(result.contains("ToolSearch"));
    }

    // -- execute_single integration tests (deferred tool hint) ----------------

    use aion_tools::Tool;
    use aion_tools::registry::ToolRegistry;

    struct MockDeferredTool {
        schema: serde_json::Value,
    }

    #[async_trait::async_trait]
    impl Tool for MockDeferredTool {
        fn name(&self) -> &str {
            "MockDeferred"
        }
        fn description(&self) -> &str {
            "A mock deferred tool for testing"
        }
        fn input_schema(&self) -> serde_json::Value {
            self.schema.clone()
        }
        fn is_concurrency_safe(&self, _input: &serde_json::Value) -> bool {
            true
        }
        fn is_deferred(&self) -> bool {
            true
        }
        async fn execute(&self, input: serde_json::Value) -> aion_types::tool::ToolResult {
            if input.get("tasks").is_none() {
                return aion_types::tool::ToolResult {
                    content: "Missing or invalid 'tasks' array".to_string(),
                    is_error: true,
                };
            }
            aion_types::tool::ToolResult {
                content: "ok".to_string(),
                is_error: false,
            }
        }
        fn category(&self) -> aion_protocol::events::ToolCategory {
            aion_protocol::events::ToolCategory::Exec
        }
    }

    struct MockNonDeferredTool;

    #[async_trait::async_trait]
    impl Tool for MockNonDeferredTool {
        fn name(&self) -> &str {
            "MockNonDeferred"
        }
        fn description(&self) -> &str {
            "A mock non-deferred tool"
        }
        fn input_schema(&self) -> serde_json::Value {
            json!({
                "type": "object",
                "properties": { "cmd": { "type": "string" } },
                "required": ["cmd"]
            })
        }
        fn is_concurrency_safe(&self, _input: &serde_json::Value) -> bool {
            true
        }
        async fn execute(&self, input: serde_json::Value) -> aion_types::tool::ToolResult {
            if input.get("cmd").is_none() {
                return aion_types::tool::ToolResult {
                    content: "Missing cmd".to_string(),
                    is_error: true,
                };
            }
            aion_types::tool::ToolResult {
                content: "ok".to_string(),
                is_error: false,
            }
        }
        fn category(&self) -> aion_protocol::events::ToolCategory {
            aion_protocol::events::ToolCategory::Exec
        }
    }

    fn make_registry_with_deferred() -> ToolRegistry {
        let mut registry = ToolRegistry::new();
        registry.register(Box::new(MockDeferredTool {
            schema: json!({
                "type": "object",
                "properties": { "tasks": { "type": "array" } },
                "required": ["tasks"]
            }),
        }));
        registry.register(Box::new(MockNonDeferredTool));
        registry
    }

    #[tokio::test]
    async fn execute_single_deferred_tool_error_missing_required_appends_hint() {
        let registry = make_registry_with_deferred();
        let call = ContentBlock::ToolUse {
            id: "call_1".into(),
            name: "MockDeferred".into(),
            input: json!({}),
            extra: None,
        };
        let (result, _, follow_up_blocks) =
            execute_single(&registry, &call, None, aion_compact::CompactLevel::Off, false).await;
        assert!(follow_up_blocks.is_empty());
        if let ContentBlock::ToolResult { content, is_error, .. } = &result {
            assert!(is_error);
            assert!(content.contains("Missing or invalid 'tasks' array"));
            assert!(content.contains("ToolSearch"));
        } else {
            panic!("expected ToolResult");
        }
    }

    #[tokio::test]
    async fn execute_single_deferred_tool_error_with_required_present_no_hint() {
        let registry = make_registry_with_deferred();
        // tasks is present but wrong type — tool still fails, but required field exists
        let call = ContentBlock::ToolUse {
            id: "call_2".into(),
            name: "MockDeferred".into(),
            input: json!({"tasks": "not_an_array"}),
            extra: None,
        };
        let (result, _, follow_up_blocks) =
            execute_single(&registry, &call, None, aion_compact::CompactLevel::Off, false).await;
        assert!(follow_up_blocks.is_empty());
        if let ContentBlock::ToolResult { content, is_error, .. } = &result {
            // Tool succeeds because input.get("tasks") is Some
            assert!(!is_error);
            assert!(!content.contains("ToolSearch"));
        } else {
            panic!("expected ToolResult");
        }
    }

    #[tokio::test]
    async fn execute_single_deferred_tool_success_no_hint() {
        let registry = make_registry_with_deferred();
        let call = ContentBlock::ToolUse {
            id: "call_3".into(),
            name: "MockDeferred".into(),
            input: json!({"tasks": [{"name": "t1", "prompt": "do x"}]}),
            extra: None,
        };
        let (result, _, follow_up_blocks) =
            execute_single(&registry, &call, None, aion_compact::CompactLevel::Off, false).await;
        assert!(follow_up_blocks.is_empty());
        if let ContentBlock::ToolResult { content, is_error, .. } = &result {
            assert!(!is_error);
            assert_eq!(content, "ok");
        } else {
            panic!("expected ToolResult");
        }
    }

    #[tokio::test]
    async fn execute_single_non_deferred_tool_error_no_hint() {
        let registry = make_registry_with_deferred();
        let call = ContentBlock::ToolUse {
            id: "call_4".into(),
            name: "MockNonDeferred".into(),
            input: json!({}),
            extra: None,
        };
        let (result, _, follow_up_blocks) =
            execute_single(&registry, &call, None, aion_compact::CompactLevel::Off, false).await;
        assert!(follow_up_blocks.is_empty());
        if let ContentBlock::ToolResult { content, is_error, .. } = &result {
            assert!(is_error);
            assert!(content.contains("Missing cmd"));
            assert!(!content.contains("ToolSearch"));
        } else {
            panic!("expected ToolResult");
        }
    }
}

#[cfg(test)]
mod ask_tests {
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    use aion_protocol::events::ProtocolEvent;
    use aion_protocol::writer::ProtocolEmitter;
    use aion_protocol::{QuestionAnswer, QuestionManager, ToolApprovalManager};
    use aion_tools::Tool;
    use aion_tools::ask_user_question::AskUserQuestionTool;
    use aion_tools::registry::ToolRegistry;
    use aion_types::message::ContentBlock;
    use serde_json::{Value, json};

    use crate::orchestration::{ExecutionControl, execute_tool_calls_with_approval};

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

    struct EchoTool;

    #[async_trait::async_trait]
    impl Tool for EchoTool {
        fn name(&self) -> &str {
            "Echo"
        }
        fn description(&self) -> &str {
            "echo"
        }
        fn input_schema(&self) -> Value {
            json!({"type": "object"})
        }
        fn is_concurrency_safe(&self, _input: &Value) -> bool {
            false
        }
        async fn execute(&self, input: Value) -> aion_types::tool::ToolResult {
            aion_types::tool::ToolResult {
                content: input.to_string(),
                is_error: false,
            }
        }
        fn category(&self) -> aion_protocol::events::ToolCategory {
            aion_protocol::events::ToolCategory::Info
        }
    }

    fn ask_registry() -> ToolRegistry {
        let mut registry = ToolRegistry::new();
        registry.register(Box::new(AskUserQuestionTool::new()));
        registry.register(Box::new(EchoTool));
        registry
    }

    fn ask_call(id: &str) -> ContentBlock {
        ContentBlock::ToolUse {
            id: id.to_string(),
            name: "AskUserQuestion".to_string(),
            input: json!({
                "questions": [{
                    "question": "Which database?",
                    "header": "DB",
                    "options": [{"label": "PostgreSQL"}, {"label": "SQLite"}],
                    "multiSelect": false
                }]
            }),
            extra: None,
        }
    }

    fn sample_answers() -> Vec<QuestionAnswer> {
        vec![QuestionAnswer {
            question: "Which database?".into(),
            labels: vec!["PostgreSQL".into()],
        }]
    }

    fn spawn_responder<F>(
        manager: Arc<QuestionManager>,
        call_id: &'static str,
        action: F,
    ) -> tokio::task::JoinHandle<()>
    where
        F: FnOnce(&QuestionManager) + Send + 'static,
    {
        tokio::spawn(async move {
            for _ in 0..400 {
                if manager.has_pending(call_id) {
                    action(&manager);
                    return;
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            panic!("question {call_id} never became pending");
        })
    }

    #[tokio::test]
    async fn answered_question_returns_json_and_emits_only_ask_event() {
        let registry = ask_registry();
        let approval = Arc::new(ToolApprovalManager::new());
        let ask_manager = Arc::new(QuestionManager::new());
        let recorder = Arc::new(RecordingEmitter::default());
        let emitter: Arc<dyn ProtocolEmitter> = recorder.clone();
        let responder = spawn_responder(Arc::clone(&ask_manager), "call_ask_1", |mgr| {
            assert!(mgr.answer("call_ask_1", Some(sample_answers())));
        });

        let outcome = execute_tool_calls_with_approval(
            &registry,
            &[ask_call("call_ask_1")],
            &approval,
            Some(&ask_manager),
            None,
            &emitter,
            "msg_1",
            false,
            &[],
            None,
            aion_compact::CompactLevel::Off,
            false,
        )
        .await
        .unwrap();
        responder.await.unwrap();

        assert_eq!(outcome.results.len(), 1);
        match &outcome.results[0] {
            ContentBlock::ToolResult {
                tool_use_id,
                content,
                is_error,
            } => {
                assert_eq!(tool_use_id, "call_ask_1");
                assert!(!is_error, "{content}");
                let parsed: Value = serde_json::from_str(content).unwrap();
                assert_eq!(parsed["answers"][0]["question"], "Which database?");
                assert_eq!(parsed["answers"][0]["labels"][0], "PostgreSQL");
            }
            other => panic!("expected ToolResult, got {other:?}"),
        }
        assert!(outcome.modifiers.iter().all(Option::is_none));

        let events = recorder.events();
        assert_eq!(events.len(), 1, "only the ask event may be emitted: {events:?}");
        assert_eq!(events[0]["type"], "ask_user_question");
        assert_eq!(events[0]["msg_id"], "msg_1");
        assert_eq!(events[0]["call_id"], "call_ask_1");
        assert_eq!(events[0]["questions"][0]["question"], "Which database?");
        assert_eq!(events[0]["questions"][0]["header"], "DB");
        assert_eq!(events[0]["questions"][0]["multiSelect"], false);
        assert_eq!(events[0]["questions"][0]["options"][0]["label"], "PostgreSQL");
    }

    #[tokio::test]
    async fn declined_question_returns_structured_declined_without_error_flag() {
        let registry = ask_registry();
        let approval = Arc::new(ToolApprovalManager::new());
        let ask_manager = Arc::new(QuestionManager::new());
        let recorder = Arc::new(RecordingEmitter::default());
        let emitter: Arc<dyn ProtocolEmitter> = recorder.clone();
        let responder = spawn_responder(Arc::clone(&ask_manager), "call_ask_2", |mgr| {
            assert!(mgr.answer("call_ask_2", None));
        });

        let outcome = execute_tool_calls_with_approval(
            &registry,
            &[ask_call("call_ask_2")],
            &approval,
            Some(&ask_manager),
            None,
            &emitter,
            "msg_1",
            false,
            &[],
            None,
            aion_compact::CompactLevel::Off,
            false,
        )
        .await
        .unwrap();
        responder.await.unwrap();

        match &outcome.results[0] {
            ContentBlock::ToolResult { content, is_error, .. } => {
                assert!(!is_error, "declined must not be an error result: {content}");
                let parsed: Value = serde_json::from_str(content).unwrap();
                assert_eq!(parsed["declined"], true);
                assert_eq!(parsed["reason"], "user_declined");
            }
            other => panic!("expected ToolResult, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn cancelled_question_returns_structured_declined_with_cancel_reason() {
        let registry = ask_registry();
        let approval = Arc::new(ToolApprovalManager::new());
        let ask_manager = Arc::new(QuestionManager::new());
        let recorder = Arc::new(RecordingEmitter::default());
        let emitter: Arc<dyn ProtocolEmitter> = recorder.clone();
        let responder = spawn_responder(Arc::clone(&ask_manager), "call_ask_3", |mgr| {
            mgr.cancel("call_ask_3");
        });

        let outcome = execute_tool_calls_with_approval(
            &registry,
            &[ask_call("call_ask_3")],
            &approval,
            Some(&ask_manager),
            None,
            &emitter,
            "msg_1",
            false,
            &[],
            None,
            aion_compact::CompactLevel::Off,
            false,
        )
        .await
        .unwrap();
        responder.await.unwrap();

        match &outcome.results[0] {
            ContentBlock::ToolResult { content, is_error, .. } => {
                assert!(!is_error, "{content}");
                let parsed: Value = serde_json::from_str(content).unwrap();
                assert_eq!(parsed["declined"], true);
                assert_eq!(parsed["reason"], "cancelled");
            }
            other => panic!("expected ToolResult, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn cancel_all_cancels_the_pending_question() {
        let registry = ask_registry();
        let approval = Arc::new(ToolApprovalManager::new());
        let ask_manager = Arc::new(QuestionManager::new());
        let recorder = Arc::new(RecordingEmitter::default());
        let emitter: Arc<dyn ProtocolEmitter> = recorder.clone();
        let responder = spawn_responder(Arc::clone(&ask_manager), "call_ask_4", |mgr| {
            mgr.cancel_all();
        });

        let outcome = execute_tool_calls_with_approval(
            &registry,
            &[ask_call("call_ask_4")],
            &approval,
            Some(&ask_manager),
            None,
            &emitter,
            "msg_1",
            false,
            &[],
            None,
            aion_compact::CompactLevel::Off,
            false,
        )
        .await
        .unwrap();
        responder.await.unwrap();

        match &outcome.results[0] {
            ContentBlock::ToolResult { content, is_error, .. } => {
                assert!(!is_error, "{content}");
                assert!(content.contains("\"cancelled\""));
            }
            other => panic!("expected ToolResult, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn invalid_ask_input_returns_error_without_emitting_event_or_approval() {
        let registry = ask_registry();
        let approval = Arc::new(ToolApprovalManager::new());
        let ask_manager = Arc::new(QuestionManager::new());
        let recorder = Arc::new(RecordingEmitter::default());
        let emitter: Arc<dyn ProtocolEmitter> = recorder.clone();

        let call = ContentBlock::ToolUse {
            id: "call_bad".to_string(),
            name: "AskUserQuestion".to_string(),
            input: json!({ "questions": [] }),
            extra: None,
        };
        let outcome = execute_tool_calls_with_approval(
            &registry,
            &[call],
            &approval,
            Some(&ask_manager),
            None,
            &emitter,
            "msg_1",
            false,
            &[],
            None,
            aion_compact::CompactLevel::Off,
            false,
        )
        .await
        .unwrap();

        match &outcome.results[0] {
            ContentBlock::ToolResult { content, is_error, .. } => {
                assert!(is_error);
                assert!(content.contains("Invalid AskUserQuestion input"), "{content}");
            }
            other => panic!("expected ToolResult, got {other:?}"),
        }
        assert!(
            recorder.events().is_empty(),
            "invalid input must not emit ask or approval events"
        );
        assert!(!ask_manager.has_pending("call_bad"));
    }

    #[tokio::test]
    async fn ask_bypasses_approval_and_runs_before_following_tools() {
        let registry = ask_registry();
        let approval = Arc::new(ToolApprovalManager::new());
        let ask_manager = Arc::new(QuestionManager::new());
        let recorder = Arc::new(RecordingEmitter::default());
        let emitter: Arc<dyn ProtocolEmitter> = recorder.clone();
        let responder = spawn_responder(Arc::clone(&ask_manager), "call_first", |mgr| {
            assert!(mgr.answer("call_first", Some(sample_answers())));
        });

        let echo = ContentBlock::ToolUse {
            id: "call_second".to_string(),
            name: "Echo".to_string(),
            input: json!({ "v": 1 }),
            extra: None,
        };
        // auto_approve=false and empty allow-list: Echo requires approval, Ask must not.
        let calls = [ask_call("call_first"), echo];
        let fut = execute_tool_calls_with_approval(
            &registry,
            &calls,
            &approval,
            Some(&ask_manager),
            None,
            &emitter,
            "msg_1",
            false,
            &[],
            None,
            aion_compact::CompactLevel::Off,
            false,
        );
        tokio::pin!(fut);
        tokio::select! {
            _ = &mut fut => panic!("Echo should block on approval after Ask resolved"),
            _ = tokio::time::sleep(Duration::from_millis(80)) => {}
        }
        let pending: Vec<Value> = recorder
            .events()
            .into_iter()
            .filter(|e| e["type"] == "tool_request")
            .collect();
        assert_eq!(pending.len(), 1, "only Echo should request approval");
        assert_eq!(pending[0]["tool"]["name"], "Echo");
        assert!(
            recorder.events().iter().any(|e| e["type"] == "ask_user_question"),
            "ask event must be emitted before Echo approval"
        );

        // Resolve Echo approval so the future finishes.
        approval.resolve("call_second", aion_protocol::ToolApprovalResult::Approved);
        let outcome = fut.await.unwrap();
        responder.await.unwrap();
        assert_eq!(outcome.results.len(), 2);
        assert!(
            matches!(&outcome.results[1], ContentBlock::ToolResult { tool_use_id, is_error: false, .. } if tool_use_id == "call_second")
        );
    }

    #[tokio::test]
    async fn dropping_awaiting_future_clears_pending_question() {
        let registry = ask_registry();
        let approval = Arc::new(ToolApprovalManager::new());
        let ask_manager = Arc::new(QuestionManager::new());
        let recorder = Arc::new(RecordingEmitter::default());
        let emitter: Arc<dyn ProtocolEmitter> = recorder.clone();

        let result = tokio::time::timeout(
            Duration::from_millis(60),
            execute_tool_calls_with_approval(
                &registry,
                &[ask_call("call_drop")],
                &approval,
                Some(&ask_manager),
                None,
                &emitter,
                "msg_1",
                false,
                &[],
                None,
                aion_compact::CompactLevel::Off,
                false,
            ),
        )
        .await;
        assert!(result.is_err(), "ask should still be awaiting");
        assert!(
            !ask_manager.has_pending("call_drop"),
            "dropped future must clear the pending question via RAII guard"
        );
    }

    #[tokio::test]
    async fn dropped_host_channel_quits_execution() {
        let registry = ask_registry();
        let approval = Arc::new(ToolApprovalManager::new());
        let ask_manager = Arc::new(QuestionManager::new());
        let recorder = Arc::new(RecordingEmitter::default());
        let emitter: Arc<dyn ProtocolEmitter> = recorder.clone();
        let responder = spawn_responder(Arc::clone(&ask_manager), "call_quit", |mgr| {
            mgr.drop_pending("call_quit");
        });

        let outcome = execute_tool_calls_with_approval(
            &registry,
            &[ask_call("call_quit")],
            &approval,
            Some(&ask_manager),
            None,
            &emitter,
            "msg_1",
            false,
            &[],
            None,
            aion_compact::CompactLevel::Off,
            false,
        )
        .await;
        responder.await.unwrap();
        assert!(matches!(outcome, Err(ExecutionControl::Quit)));
    }

    #[tokio::test]
    async fn without_ask_manager_ask_tool_is_not_intercepted_and_uses_fallback_execute() {
        let registry = ask_registry();
        let approval = Arc::new(ToolApprovalManager::new());
        let recorder = Arc::new(RecordingEmitter::default());
        let emitter: Arc<dyn ProtocolEmitter> = recorder.clone();

        // auto_approve=true so the call reaches execute_single.
        let outcome = execute_tool_calls_with_approval(
            &registry,
            &[ask_call("call_nohost")],
            &approval,
            None,
            None,
            &emitter,
            "msg_1",
            true,
            &[],
            None,
            aion_compact::CompactLevel::Off,
            false,
        )
        .await
        .unwrap();

        match &outcome.results[0] {
            ContentBlock::ToolResult { content, is_error, .. } => {
                assert!(is_error);
                assert!(content.contains("host engine"), "{content}");
            }
            other => panic!("expected ToolResult, got {other:?}"),
        }
        assert!(recorder.events().iter().any(|e| e["type"] == "tool_running"));
        assert!(recorder.events().iter().all(|e| e["type"] != "ask_user_question"));
    }
}

#[cfg(test)]
mod plan_tests {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    use aion_protocol::events::ProtocolEvent;
    use aion_protocol::writer::ProtocolEmitter;
    use aion_protocol::{PlanApprovalManager, PlanDecision, ToolApprovalManager};
    use aion_tools::registry::ToolRegistry;
    use aion_types::message::ContentBlock;
    use aion_types::skill_types::PlanModeTransition;
    use serde_json::{Value, json};
    use tempfile::TempDir;

    use crate::orchestration::{ExecutionControl, execute_tool_calls_with_approval};
    use crate::plan::approval::PlanSubmitContext;
    use crate::plan::tools::ExitPlanModeTool;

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

    struct Fixture {
        _workspace: TempDir,
        registry: ToolRegistry,
        approval: Arc<ToolApprovalManager>,
        manager: Arc<PlanApprovalManager>,
        emitter: Arc<RecordingEmitter>,
        flag: Arc<AtomicBool>,
        ctx: PlanSubmitContext,
    }

    impl Fixture {
        fn new(active: bool, session_id: Option<&str>) -> Self {
            let workspace = TempDir::new().unwrap();
            let flag = Arc::new(AtomicBool::new(active));
            let mut registry = ToolRegistry::new();
            registry.register(Box::new(ExitPlanModeTool::new(Arc::clone(&flag))));
            let manager = Arc::new(PlanApprovalManager::new());
            let ctx = PlanSubmitContext {
                manager: Arc::clone(&manager),
                workspace: workspace.path().to_path_buf(),
                plan_directory: workspace.path().join(".aionrs").join("plans"),
                session_id: session_id.map(str::to_owned),
                plan_active: Arc::clone(&flag),
            };
            Self {
                _workspace: workspace,
                registry,
                approval: Arc::new(ToolApprovalManager::new()),
                manager,
                emitter: Arc::new(RecordingEmitter::default()),
                flag,
                ctx,
            }
        }

        fn exit_call(id: &str, input: Value) -> ContentBlock {
            ContentBlock::ToolUse {
                id: id.to_string(),
                name: "ExitPlanMode".to_string(),
                input,
                extra: None,
            }
        }

        async fn run(
            &self,
            calls: &[ContentBlock],
            auto_approve: bool,
            allow_list: &[String],
        ) -> Result<crate::orchestration::ToolCallOutcome, ExecutionControl> {
            let emitter: Arc<dyn ProtocolEmitter> = self.emitter.clone();
            execute_tool_calls_with_approval(
                &self.registry,
                calls,
                &self.approval,
                None,
                Some(&self.ctx),
                &emitter,
                "msg_plan",
                auto_approve,
                allow_list,
                None,
                aion_compact::CompactLevel::Off,
                false,
            )
            .await
        }
    }

    fn spawn_decider<F>(
        manager: Arc<PlanApprovalManager>,
        call_id: &'static str,
        action: F,
    ) -> tokio::task::JoinHandle<()>
    where
        F: FnOnce(&PlanApprovalManager) + Send + 'static,
    {
        tokio::spawn(async move {
            for _ in 0..400 {
                if manager.has_pending(call_id) {
                    action(&manager);
                    return;
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            panic!("plan {call_id} never became pending");
        })
    }

    #[tokio::test]
    async fn approved_plan_returns_exit_modifier_and_only_plan_event() {
        let fixture = Fixture::new(true, None);
        let responder = spawn_decider(Arc::clone(&fixture.manager), "plan_1", |mgr| {
            assert!(mgr.decide("plan_1", PlanDecision::Approved));
        });
        let calls = [Fixture::exit_call("plan_1", json!({"plan": "# Plan\n\nDo it"}))];

        // auto_approve=true + allow-list still cannot bypass plan approval.
        let outcome = fixture.run(&calls, true, &["ExitPlanMode".to_string()]).await.unwrap();
        responder.await.unwrap();

        assert_eq!(outcome.plan_submitted_ids, vec!["plan_1".to_string()]);
        match &outcome.results[0] {
            ContentBlock::ToolResult {
                tool_use_id,
                content,
                is_error,
            } => {
                assert_eq!(tool_use_id, "plan_1");
                assert!(!is_error, "{content}");
                let parsed: Value = serde_json::from_str(content).unwrap();
                assert_eq!(parsed["approved"], true);
            }
            other => panic!("expected ToolResult, got {other:?}"),
        }
        let modifier = outcome.modifiers[0]
            .as_ref()
            .expect("approved plan must produce Exit modifier");
        assert_eq!(
            modifier.plan_mode_transition,
            Some(PlanModeTransition::Exit {
                plan_content: Some("# Plan\n\nDo it".to_string())
            })
        );

        let events = fixture.emitter.events();
        assert_eq!(events.len(), 1, "only plan_submitted may be emitted: {events:?}");
        assert_eq!(events[0]["type"], "plan_submitted");
        assert_eq!(events[0]["call_id"], "plan_1");
        assert_eq!(events[0]["plan"], "# Plan\n\nDo it");
        assert!(events[0].get("plan_path").is_none());
    }

    #[tokio::test]
    async fn rejected_plan_returns_feedback_without_exit_modifier() {
        let fixture = Fixture::new(true, None);
        let responder = spawn_decider(Arc::clone(&fixture.manager), "plan_2", |mgr| {
            assert!(mgr.decide(
                "plan_2",
                PlanDecision::Rejected {
                    feedback: Some("add tests".into())
                }
            ));
        });
        let calls = [Fixture::exit_call("plan_2", json!({"plan": "draft plan"}))];

        let outcome = fixture.run(&calls, true, &[]).await.unwrap();
        responder.await.unwrap();

        match &outcome.results[0] {
            ContentBlock::ToolResult { content, is_error, .. } => {
                assert!(!is_error, "rejection must not be an error result: {content}");
                let parsed: Value = serde_json::from_str(content).unwrap();
                assert_eq!(parsed["approved"], false);
                assert_eq!(parsed["feedback"], "add tests");
                assert!(parsed["message"].as_str().unwrap().contains("Revise the plan"));
            }
            other => panic!("expected ToolResult, got {other:?}"),
        }
        assert!(outcome.modifiers[0].is_none(), "rejection must stay in Plan Mode");
        assert!(fixture.flag.load(Ordering::Acquire), "plan active flag stays true");
        assert_eq!(outcome.plan_submitted_ids, vec!["plan_2".to_string()]);
        let events = fixture.emitter.events();
        assert_eq!(events.len(), 1);
        assert_eq!(events[0]["type"], "plan_submitted");
    }

    #[tokio::test]
    async fn rejected_plan_without_feedback_uses_empty_string() {
        let fixture = Fixture::new(true, None);
        let responder = spawn_decider(Arc::clone(&fixture.manager), "plan_3", |mgr| {
            assert!(mgr.decide("plan_3", PlanDecision::Rejected { feedback: None }));
        });
        let calls = [Fixture::exit_call("plan_3", json!({"plan": "draft"}))];

        let outcome = fixture.run(&calls, false, &[]).await.unwrap();
        responder.await.unwrap();

        let ContentBlock::ToolResult { content, is_error, .. } = &outcome.results[0] else {
            panic!("expected ToolResult");
        };
        assert!(!is_error);
        let parsed: Value = serde_json::from_str(content).unwrap();
        assert_eq!(parsed["approved"], false);
        assert_eq!(parsed["feedback"], "");
        assert!(outcome.modifiers[0].is_none());
    }

    #[tokio::test]
    async fn rejected_plan_feedback_is_truncated_to_limit() {
        let fixture = Fixture::new(true, None);
        let responder = spawn_decider(Arc::clone(&fixture.manager), "plan_long_fb", |mgr| {
            assert!(mgr.decide(
                "plan_long_fb",
                PlanDecision::Rejected {
                    feedback: Some("f".repeat(2_500))
                }
            ));
        });
        let calls = [Fixture::exit_call("plan_long_fb", json!({"plan": "draft"}))];
        let outcome = fixture.run(&calls, true, &[]).await.unwrap();
        responder.await.unwrap();

        let ContentBlock::ToolResult { content, .. } = &outcome.results[0] else {
            panic!("expected ToolResult");
        };
        let parsed: Value = serde_json::from_str(content).unwrap();
        assert_eq!(parsed["feedback"].as_str().unwrap().chars().count(), 2_000);
    }

    #[tokio::test]
    async fn cancelled_plan_returns_structured_result_without_modifier() {
        let fixture = Fixture::new(true, None);
        let responder = spawn_decider(Arc::clone(&fixture.manager), "plan_4", |mgr| {
            mgr.cancel("plan_4");
        });
        let calls = [Fixture::exit_call("plan_4", json!({"plan": "draft"}))];

        let outcome = fixture.run(&calls, false, &[]).await.unwrap();
        responder.await.unwrap();

        let ContentBlock::ToolResult { content, is_error, .. } = &outcome.results[0] else {
            panic!("expected ToolResult");
        };
        assert!(!is_error, "{content}");
        let parsed: Value = serde_json::from_str(content).unwrap();
        assert_eq!(parsed["approved"], false);
        assert_eq!(parsed["reason"], "cancelled");
        assert!(outcome.modifiers[0].is_none());
    }

    #[tokio::test]
    async fn missing_plan_returns_error_without_event() {
        let fixture = Fixture::new(true, None);
        let calls = [Fixture::exit_call("plan_missing", json!({}))];

        let outcome = fixture.run(&calls, true, &[]).await.unwrap();

        let ContentBlock::ToolResult { content, is_error, .. } = &outcome.results[0] else {
            panic!("expected ToolResult");
        };
        assert!(is_error);
        assert!(content.contains("ExitPlanMode:"), "{content}");
        assert!(content.contains("requires the plan text"), "{content}");
        assert!(fixture.emitter.events().is_empty(), "no event for invalid plan");
        assert!(outcome.plan_submitted_ids.is_empty());
        assert!(outcome.modifiers[0].is_none());
        assert!(!fixture.manager.has_pending("plan_missing"));
    }

    #[tokio::test]
    async fn plan_path_inside_plan_directory_is_submitted() {
        let fixture = Fixture::new(true, None);
        let plan_dir = fixture.ctx.plan_directory.clone();
        std::fs::create_dir_all(&plan_dir).unwrap();
        std::fs::write(plan_dir.join("p.md"), "  plan from file  ").unwrap();
        let responder = spawn_decider(Arc::clone(&fixture.manager), "plan_file", |mgr| {
            assert!(mgr.decide("plan_file", PlanDecision::Approved));
        });
        let calls = [Fixture::exit_call(
            "plan_file",
            json!({"plan_path": ".aionrs/plans/p.md"}),
        )];

        let outcome = fixture.run(&calls, false, &[]).await.unwrap();
        responder.await.unwrap();

        let modifier = outcome.modifiers[0].as_ref().expect("modifier");
        assert_eq!(
            modifier.plan_mode_transition,
            Some(PlanModeTransition::Exit {
                plan_content: Some("plan from file".to_string())
            })
        );
        let events = fixture.emitter.events();
        assert_eq!(events[0]["plan"], "plan from file");
        assert!(events[0]["plan_path"].as_str().unwrap().ends_with("p.md"));
    }

    #[tokio::test]
    async fn session_plan_file_is_used_as_fallback() {
        let fixture = Fixture::new(true, Some("sess-9"));
        let plan_dir = fixture.ctx.plan_directory.clone();
        std::fs::create_dir_all(&plan_dir).unwrap();
        std::fs::write(plan_dir.join("sess-9.md"), "fallback plan").unwrap();
        let responder = spawn_decider(Arc::clone(&fixture.manager), "plan_fb", |mgr| {
            assert!(mgr.decide("plan_fb", PlanDecision::Approved));
        });
        let calls = [Fixture::exit_call("plan_fb", json!({}))];

        let outcome = fixture.run(&calls, false, &[]).await.unwrap();
        responder.await.unwrap();
        let modifier = outcome.modifiers[0].as_ref().unwrap();
        assert_eq!(
            modifier.plan_mode_transition,
            Some(PlanModeTransition::Exit {
                plan_content: Some("fallback plan".to_string())
            })
        );
        assert!(
            fixture.emitter.events()[0]["plan_path"]
                .as_str()
                .unwrap()
                .ends_with("sess-9.md")
        );
    }

    #[tokio::test]
    async fn plan_path_outside_plan_directory_is_rejected() {
        let fixture = Fixture::new(true, None);
        std::fs::write(fixture.ctx.workspace.join("secret.md"), "secret").unwrap();
        let calls = [Fixture::exit_call("plan_escape", json!({"plan_path": "secret.md"}))];

        let outcome = fixture.run(&calls, true, &[]).await.unwrap();
        let ContentBlock::ToolResult { content, is_error, .. } = &outcome.results[0] else {
            panic!("expected ToolResult");
        };
        assert!(is_error);
        assert!(content.contains("inside the plan directory"), "{content}");
        assert!(fixture.emitter.events().is_empty());
        assert!(outcome.plan_submitted_ids.is_empty());
    }

    #[tokio::test]
    async fn dropping_awaiting_future_clears_pending_plan() {
        let fixture = Fixture::new(true, None);
        let calls = [Fixture::exit_call("plan_drop", json!({"plan": "draft"}))];

        let result = tokio::time::timeout(Duration::from_millis(60), fixture.run(&calls, false, &[])).await;
        assert!(result.is_err(), "plan approval should still be awaiting");
        assert!(
            !fixture.manager.has_pending("plan_drop"),
            "dropped future must clear pending plan approval via RAII guard"
        );
    }

    #[tokio::test]
    async fn dropped_host_channel_quits_execution() {
        let fixture = Fixture::new(true, None);
        let responder = spawn_decider(Arc::clone(&fixture.manager), "plan_quit", |mgr| {
            mgr.drop_pending("plan_quit");
        });
        let calls = [Fixture::exit_call("plan_quit", json!({"plan": "draft"}))];

        let outcome = fixture.run(&calls, false, &[]).await;
        responder.await.unwrap();
        assert!(matches!(outcome, Err(ExecutionControl::Quit)));
    }

    #[tokio::test]
    async fn not_in_plan_mode_falls_through_to_legacy_tool_path() {
        let fixture = Fixture::new(false, None);
        let calls = [Fixture::exit_call("plan_legacy_err", json!({"plan": "draft"}))];

        let outcome = fixture.run(&calls, true, &[]).await.unwrap();

        let ContentBlock::ToolResult { content, is_error, .. } = &outcome.results[0] else {
            panic!("expected ToolResult");
        };
        assert!(is_error);
        assert!(content.contains("Not in plan mode"), "{content}");
        assert!(outcome.plan_submitted_ids.is_empty());
        assert!(
            fixture.emitter.events().iter().all(|e| e["type"] != "plan_submitted"),
            "no plan event when not in plan mode: {:?}",
            fixture.emitter.events()
        );
    }

    #[tokio::test]
    async fn without_plan_approval_context_keeps_legacy_immediate_exit() {
        let workspace = TempDir::new().unwrap();
        let flag = Arc::new(AtomicBool::new(true));
        let mut registry = ToolRegistry::new();
        registry.register(Box::new(ExitPlanModeTool::new(Arc::clone(&flag))));
        let approval = Arc::new(ToolApprovalManager::new());
        let emitter: Arc<dyn ProtocolEmitter> = Arc::new(RecordingEmitter::default());
        let calls = [Fixture::exit_call("plan_old", json!({"plan": "draft"}))];

        let outcome = execute_tool_calls_with_approval(
            &registry,
            &calls,
            &approval,
            None,
            None,
            &emitter,
            "msg_plan",
            true,
            &[],
            None,
            aion_compact::CompactLevel::Off,
            false,
        )
        .await
        .unwrap();
        // Keep workspace alive for the duration of the call.
        drop(workspace);

        let ContentBlock::ToolResult { content, is_error, .. } = &outcome.results[0] else {
            panic!("expected ToolResult");
        };
        assert!(!is_error, "{content}");
        assert!(content.contains("Exited plan mode"), "{content}");
        let modifier = outcome.modifiers[0].as_ref().expect("legacy exit modifier");
        assert_eq!(
            modifier.plan_mode_transition,
            Some(PlanModeTransition::Exit { plan_content: None })
        );
        assert!(outcome.plan_submitted_ids.is_empty());
    }
}

#[cfg(test)]
mod explicit_approval_tests {
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    use aion_protocol::ToolApprovalManager;
    use aion_protocol::commands::{ApprovalScope, SessionMode};
    use aion_protocol::events::{ProtocolEvent, ToolCategory};
    use aion_protocol::writer::ProtocolEmitter;
    use aion_tools::Tool;
    use aion_tools::registry::ToolRegistry;
    use aion_types::message::ContentBlock;
    use serde_json::{Value, json};

    use crate::orchestration::execute_tool_calls_with_approval;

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

    /// MCP-style tool that opts into forced per-call approval (REQ-052 CUA shape).
    struct ForcedApprovalTool {
        name: &'static str,
        forced: bool,
    }

    #[async_trait::async_trait]
    impl Tool for ForcedApprovalTool {
        fn name(&self) -> &str {
            self.name
        }
        fn description(&self) -> &str {
            "mcp tool"
        }
        fn input_schema(&self) -> Value {
            json!({"type": "object"})
        }
        fn is_concurrency_safe(&self, _input: &Value) -> bool {
            false
        }
        async fn execute(&self, input: Value) -> aion_types::tool::ToolResult {
            aion_types::tool::ToolResult {
                content: format!("executed:{}", input),
                is_error: false,
            }
        }
        fn category(&self) -> ToolCategory {
            ToolCategory::Mcp
        }
        fn requires_explicit_approval(&self) -> bool {
            self.forced
        }
    }

    fn registry_with(name: &'static str, forced: bool) -> ToolRegistry {
        let mut registry = ToolRegistry::new();
        registry.register(Box::new(ForcedApprovalTool { name, forced }));
        registry
    }

    fn call(id: &str, name: &str) -> ContentBlock {
        ContentBlock::ToolUse {
            id: id.to_string(),
            name: name.to_string(),
            input: json!({"code": "click(1, 2)"}),
            extra: None,
        }
    }

    #[tokio::test]
    async fn forced_tool_still_requests_approval_under_yolo_auto_approve_and_allow_list() {
        let registry = registry_with("cua_run_code", true);
        let approval = Arc::new(ToolApprovalManager::new());
        approval.set_mode(SessionMode::Yolo);
        let emitter = Arc::new(RecordingEmitter::default());

        let emitter_trait: Arc<dyn ProtocolEmitter> = emitter.clone();
        let allow = vec!["cua_run_code".to_string()];
        let calls = [call("call_1", "cua_run_code")];
        let fut = execute_tool_calls_with_approval(
            &registry,
            &calls,
            &approval,
            None,
            None,
            &emitter_trait,
            "msg_1",
            true,
            &allow,
            None,
            aion_compact::CompactLevel::Off,
            false,
        );
        tokio::pin!(fut);
        let blocked = tokio::select! {
            _ = &mut fut => false,
            _ = tokio::time::sleep(Duration::from_millis(60)) => true,
        };
        assert!(
            blocked,
            "forced-approval tool must block despite YOLO + auto_approve + allow_list"
        );
        let pending: Vec<Value> = emitter
            .events()
            .into_iter()
            .filter(|e| e["type"] == "tool_request")
            .collect();
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0]["tool"]["name"], "cua_run_code");

        approval.resolve("call_1", aion_protocol::ToolApprovalResult::Approved);
        let outcome = fut.await.unwrap();
        match &outcome.results[0] {
            ContentBlock::ToolResult { is_error, .. } => assert!(!is_error),
            other => panic!("expected ToolResult, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn forced_tool_always_scope_does_not_persist_category_auto_approval() {
        let registry = registry_with("cua_run_code", true);
        let approval = Arc::new(ToolApprovalManager::new());
        let emitter = Arc::new(RecordingEmitter::default());
        let emitter_trait: Arc<dyn ProtocolEmitter> = emitter.clone();

        let calls = [call("call_1", "cua_run_code")];
        let fut = execute_tool_calls_with_approval(
            &registry,
            &calls,
            &approval,
            None,
            None,
            &emitter_trait,
            "msg_1",
            false,
            &[],
            None,
            aion_compact::CompactLevel::Off,
            false,
        );
        tokio::pin!(fut);
        let blocked = tokio::select! {
            _ = &mut fut => false,
            _ = tokio::time::sleep(Duration::from_millis(60)) => true,
        };
        assert!(blocked, "forced-approval tool must wait for approval");
        approval.approve("call_1", ApprovalScope::Always);
        fut.await.unwrap();

        assert!(
            !approval.is_auto_approved("mcp"),
            "Always on a forced-approval tool must not auto-approve the mcp category"
        );
    }

    #[tokio::test]
    async fn control_non_forced_mcp_tool_is_auto_approved_under_yolo() {
        let registry = registry_with("normal_mcp_tool", false);
        let approval = Arc::new(ToolApprovalManager::new());
        approval.set_mode(SessionMode::Yolo);
        let emitter = Arc::new(RecordingEmitter::default());
        let emitter_trait: Arc<dyn ProtocolEmitter> = emitter.clone();

        let outcome = execute_tool_calls_with_approval(
            &registry,
            &[call("call_1", "normal_mcp_tool")],
            &approval,
            None,
            None,
            &emitter_trait,
            "msg_1",
            true,
            &[],
            None,
            aion_compact::CompactLevel::Off,
            false,
        )
        .await
        .unwrap();
        assert!(matches!(
            &outcome.results[0],
            ContentBlock::ToolResult { is_error: false, .. }
        ));
        assert!(
            emitter.events().iter().all(|e| e["type"] != "tool_request"),
            "control tool must not request approval under YOLO"
        );
    }
}

#[cfg(test)]
mod exec_command_approval_tests {
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    use aion_protocol::ToolApprovalManager;
    use aion_protocol::commands::{ApprovalScope, SessionMode};
    use aion_protocol::events::ProtocolEvent;
    use aion_protocol::writer::ProtocolEmitter;
    use aion_tools::Tool;
    use aion_tools::exec_command::ExecCommandTool;
    use aion_tools::registry::ToolRegistry;
    use aion_types::message::ContentBlock;
    use serde_json::{Value, json};

    use crate::orchestration::execute_tool_calls_with_approval;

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

    fn exec_registry(forced: bool) -> (ToolRegistry, tempfile::TempDir) {
        let dir = tempfile::tempdir().unwrap();
        let tool = ExecCommandTool::new(dir.path().to_path_buf()).with_explicit_approval(forced);
        let mut registry = ToolRegistry::new();
        registry.register(Box::new(tool));
        (registry, dir)
    }

    fn exec_call(id: &str, cmd: &str) -> ContentBlock {
        ContentBlock::ToolUse {
            id: id.to_string(),
            name: "ExecCommand".to_string(),
            input: json!({ "cmd": cmd }),
            extra: None,
        }
    }

    #[tokio::test]
    async fn forced_exec_command_blocks_under_yolo_auto_approve_and_allow_list() {
        let (registry, _dir) = exec_registry(true);
        let approval = Arc::new(ToolApprovalManager::new());
        approval.set_mode(SessionMode::Yolo);
        let emitter = Arc::new(RecordingEmitter::default());
        let emitter_trait: Arc<dyn ProtocolEmitter> = emitter.clone();
        let allow = vec!["ExecCommand".to_string()];
        let calls = [exec_call("call_exec", "echo p1070-forced")];

        let fut = execute_tool_calls_with_approval(
            &registry,
            &calls,
            &approval,
            None,
            None,
            &emitter_trait,
            "msg_1",
            true,
            &allow,
            None,
            aion_compact::CompactLevel::Off,
            false,
        );
        tokio::pin!(fut);
        let blocked = tokio::select! {
            _ = &mut fut => false,
            _ = tokio::time::sleep(Duration::from_millis(80)) => true,
        };
        assert!(
            blocked,
            "forced ExecCommand must wait for approval despite YOLO + auto_approve + allow_list"
        );
        let pending: Vec<Value> = emitter
            .events()
            .into_iter()
            .filter(|event| event["type"] == "tool_request")
            .collect();
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0]["tool"]["name"], "ExecCommand");
        assert_eq!(pending[0]["tool"]["category"], "exec");

        approval.approve("call_exec", ApprovalScope::Always);
        let outcome = fut.await.unwrap();
        // Switch back to Default so mode-based YOLO approval no longer masks
        // whether the "always" grant persisted the exec category.
        approval.set_mode(SessionMode::Default);
        assert!(
            !approval.is_auto_approved("exec"),
            "Always on a forced ExecCommand must not persist exec auto-approval"
        );
        match &outcome.results[0] {
            ContentBlock::ToolResult { content, is_error, .. } => {
                assert!(!is_error, "{content}");
                assert!(content.contains("p1070-forced"), "{content}");
            }
            other => panic!("expected ToolResult, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn default_exec_command_is_auto_approved_under_yolo() {
        let (registry, _dir) = exec_registry(false);
        let approval = Arc::new(ToolApprovalManager::new());
        approval.set_mode(SessionMode::Yolo);
        let emitter = Arc::new(RecordingEmitter::default());
        let emitter_trait: Arc<dyn ProtocolEmitter> = emitter.clone();
        let calls = [exec_call("call_exec", "echo p1070-default")];

        let outcome = execute_tool_calls_with_approval(
            &registry,
            &calls,
            &approval,
            None,
            None,
            &emitter_trait,
            "msg_1",
            true,
            &[],
            None,
            aion_compact::CompactLevel::Off,
            false,
        )
        .await
        .unwrap();
        assert!(matches!(
            &outcome.results[0],
            ContentBlock::ToolResult { is_error: false, .. }
        ));
        assert!(
            emitter.events().iter().all(|event| event["type"] != "tool_request"),
            "default ExecCommand must not request approval under YOLO"
        );
    }

    #[tokio::test]
    async fn forced_exec_command_keeps_explicit_tool_trait_flag() {
        let default = ExecCommandTool::new(std::env::temp_dir());
        assert!(!default.requires_explicit_approval());
        let forced = ExecCommandTool::new(std::env::temp_dir()).with_explicit_approval(true);
        assert!(forced.requires_explicit_approval());
    }
}

#[cfg(test)]
mod duplicate_call_id_tests {
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    use aion_protocol::commands::ApprovalScope;
    use aion_protocol::events::{ProtocolEvent, ToolCategory};
    use aion_protocol::writer::ProtocolEmitter;
    use aion_protocol::{ToolApprovalManager, ToolApprovalResult};
    use aion_tools::Tool;
    use aion_tools::registry::ToolRegistry;
    use aion_types::message::ContentBlock;
    use serde_json::{Value, json};

    use crate::orchestration::{ExecutionControl, execute_tool_calls_with_approval};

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

    struct EchoTool;

    #[async_trait::async_trait]
    impl Tool for EchoTool {
        fn name(&self) -> &str {
            "Echo"
        }
        fn description(&self) -> &str {
            "echo"
        }
        fn input_schema(&self) -> Value {
            json!({"type": "object"})
        }
        fn is_concurrency_safe(&self, _input: &Value) -> bool {
            false
        }
        async fn execute(&self, _input: Value) -> aion_types::tool::ToolResult {
            aion_types::tool::ToolResult {
                content: "executed".to_string(),
                is_error: false,
            }
        }
        fn category(&self) -> ToolCategory {
            ToolCategory::Edit
        }
    }

    fn registry() -> ToolRegistry {
        let mut registry = ToolRegistry::new();
        registry.register(Box::new(EchoTool));
        registry
    }

    fn call(id: &str) -> ContentBlock {
        ContentBlock::ToolUse {
            id: id.to_string(),
            name: "Echo".to_string(),
            input: json!({"value": id}),
            extra: None,
        }
    }

    fn tool_result(outcome: &[ContentBlock], index: usize) -> (String, bool) {
        match &outcome[index] {
            ContentBlock::ToolResult {
                tool_use_id,
                content,
                is_error,
            } => {
                assert!(!tool_use_id.is_empty());
                (content.clone(), *is_error)
            }
            other => panic!("expected ToolResult, got {other:?}"),
        }
    }

    fn spawn_approver(
        recorder: Arc<RecordingEmitter>,
        approval: Arc<ToolApprovalManager>,
        call_id: &'static str,
    ) -> tokio::task::JoinHandle<()> {
        tokio::spawn(async move {
            for _ in 0..2000 {
                let requested = recorder.events().iter().any(|event| {
                    event.get("type").and_then(Value::as_str) == Some("tool_request")
                        && event.get("call_id").and_then(Value::as_str) == Some(call_id)
                });
                if requested {
                    approval.approve(call_id, ApprovalScope::Once);
                    return;
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            panic!("tool_request for {call_id} was never emitted");
        })
    }

    #[tokio::test]
    async fn duplicate_call_id_is_rejected_without_emitting_or_overwriting_pending() {
        let registry = registry();
        let approval = Arc::new(ToolApprovalManager::new());
        let old_rx = approval
            .try_request_approval_with_policy("call_dup", &ToolCategory::Edit, false)
            .expect("pre-existing pending request");
        let recorder = Arc::new(RecordingEmitter::default());
        let emitter: Arc<dyn ProtocolEmitter> = recorder.clone();

        let outcome = execute_tool_calls_with_approval(
            &registry,
            &[call("call_dup")],
            &approval,
            None,
            None,
            &emitter,
            "msg_dup",
            false,
            &[],
            None,
            aion_compact::CompactLevel::Off,
            false,
        )
        .await
        .expect("duplicate call_id must not abort the run");

        let (content, is_error) = tool_result(&outcome.results, 0);
        assert!(is_error, "duplicate must produce an error result: {content}");
        assert!(content.contains("duplicate call_id 'call_dup'"), "{content}");
        let events = recorder.events();
        assert!(
            events
                .iter()
                .all(|event| event.get("type").and_then(Value::as_str) != Some("tool_request")),
            "duplicate must not emit ToolRequest: {events:?}"
        );
        assert!(
            events
                .iter()
                .all(|event| event.get("type").and_then(Value::as_str) != Some("tool_cancelled")),
            "duplicate must not emit ToolCancelled: {events:?}"
        );

        // The original pending request is untouched and still resolves.
        approval.approve("call_dup", ApprovalScope::Once);
        assert!(matches!(old_rx.await, Ok(ToolApprovalResult::Approved)));
    }

    #[tokio::test]
    async fn duplicate_call_id_does_not_stop_following_tool_calls() {
        let registry = registry();
        let approval = Arc::new(ToolApprovalManager::new());
        let old_rx = approval
            .try_request_approval_with_policy("call_dup", &ToolCategory::Edit, false)
            .expect("pre-existing pending request");
        let recorder = Arc::new(RecordingEmitter::default());
        let emitter: Arc<dyn ProtocolEmitter> = recorder.clone();
        let approver = spawn_approver(Arc::clone(&recorder), Arc::clone(&approval), "call_next");

        let outcome = execute_tool_calls_with_approval(
            &registry,
            &[call("call_dup"), call("call_next")],
            &approval,
            None,
            None,
            &emitter,
            "msg_dup_next",
            false,
            &[],
            None,
            aion_compact::CompactLevel::Off,
            false,
        )
        .await
        .expect("duplicate call_id must not quit before following calls");
        approver.await.unwrap();

        let (first_content, first_error) = tool_result(&outcome.results, 0);
        assert!(first_error, "{first_content}");
        assert!(
            first_content.contains("duplicate call_id 'call_dup'"),
            "{first_content}"
        );
        let (second_content, second_error) = tool_result(&outcome.results, 1);
        assert!(!second_error, "{second_content}");
        assert_eq!(second_content, "executed");

        let events = recorder.events();
        let requests: Vec<&Value> = events
            .iter()
            .filter(|event| event.get("type").and_then(Value::as_str) == Some("tool_request"))
            .collect();
        assert_eq!(
            requests.len(),
            1,
            "only the non-duplicate call emits ToolRequest: {events:?}"
        );
        assert_eq!(requests[0]["call_id"], "call_next");
        assert!(
            events
                .iter()
                .all(|event| event.get("type").and_then(Value::as_str) != Some("tool_cancelled")),
            "duplicate path must not emit ToolCancelled: {events:?}"
        );

        approval.approve("call_dup", ApprovalScope::Once);
        assert!(matches!(old_rx.await, Ok(ToolApprovalResult::Approved)));
    }

    #[tokio::test]
    async fn normal_single_request_still_emits_request_then_runs() {
        let registry = registry();
        let approval = Arc::new(ToolApprovalManager::new());
        let recorder = Arc::new(RecordingEmitter::default());
        let emitter: Arc<dyn ProtocolEmitter> = recorder.clone();
        let approver = spawn_approver(Arc::clone(&recorder), Arc::clone(&approval), "call_normal");

        let outcome: Result<_, ExecutionControl> = execute_tool_calls_with_approval(
            &registry,
            &[call("call_normal")],
            &approval,
            None,
            None,
            &emitter,
            "msg_normal",
            false,
            &[],
            None,
            aion_compact::CompactLevel::Off,
            false,
        )
        .await;
        let outcome = outcome.expect("normal request must complete");
        approver.await.unwrap();

        let (content, is_error) = tool_result(&outcome.results, 0);
        assert!(!is_error, "{content}");
        assert_eq!(content, "executed");
        let events = recorder.events();
        assert!(events.iter().any(|event| {
            event.get("type").and_then(Value::as_str) == Some("tool_request")
                && event.get("call_id").and_then(Value::as_str) == Some("call_normal")
        }));
    }
}

#[cfg(test)]
mod terminal_hook_tests {
    use std::path::Path;
    use std::sync::{Arc, Mutex};

    use aion_config::hooks::{HookDef, HookEngine, HooksConfig};
    use aion_config::shell::{ShellKind, default_shell};
    use aion_protocol::events::ToolCategory;
    use aion_tools::Tool;
    use aion_tools::registry::ToolRegistry;
    use aion_types::message::ContentBlock;
    use aion_types::tool::ToolResult;
    use serde_json::json;

    use super::*;
    use crate::confirm::{ConfirmResult, ToolConfirmer};

    fn hook(name: &str, command: &str) -> HookDef {
        HookDef {
            name: name.to_string(),
            tool_match: Vec::new(),
            file_match: Vec::new(),
            matcher: None,
            command: command.to_string(),
            timeout_ms: 5_000,
        }
    }

    fn marker_envs_command(path: &Path, vars: &[&str]) -> String {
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

    fn read_marker(path: &Path) -> Option<String> {
        std::fs::read_to_string(path).ok().map(|text| text.trim().to_string())
    }

    struct ExecOnlyTool;

    #[async_trait::async_trait]
    impl Tool for ExecOnlyTool {
        fn name(&self) -> &str {
            "exec_tool"
        }

        fn description(&self) -> &str {
            "exec-only test tool"
        }

        fn input_schema(&self) -> serde_json::Value {
            json!({ "type": "object", "properties": { "command": { "type": "string" } } })
        }

        fn is_concurrency_safe(&self, _input: &serde_json::Value) -> bool {
            false
        }

        async fn execute(&self, _input: serde_json::Value) -> ToolResult {
            ToolResult {
                content: "ran".to_string(),
                is_error: false,
            }
        }

        fn category(&self) -> ToolCategory {
            ToolCategory::Exec
        }
    }

    fn registry() -> ToolRegistry {
        let mut registry = ToolRegistry::new();
        registry.register(Box::new(ExecOnlyTool));
        registry
    }

    fn tool_call(id: &str) -> ContentBlock {
        ContentBlock::ToolUse {
            id: id.to_string(),
            name: "exec_tool".to_string(),
            input: json!({ "command": "echo hi" }),
            extra: None,
        }
    }

    #[tokio::test]
    async fn terminal_permission_request_hook_deny_fires_permission_denied() {
        let dir = tempfile::tempdir().unwrap();
        let marker = dir.path().join("pd-terminal-hook.txt");
        let mut deny_hook = hook("deny", "exit 1");
        deny_hook.tool_match = vec!["exec_tool".to_string()];
        let hook_engine = HookEngine::new(
            HooksConfig {
                permission_request: vec![deny_hook],
                permission_denied: vec![hook(
                    "pd",
                    &marker_envs_command(
                        &marker,
                        &["TOOL_NAME", "PERMISSION_DENIED_SOURCE", "PERMISSION_DENIED_REASON"],
                    ),
                )],
                ..Default::default()
            },
            dir.path().to_path_buf(),
        );
        let confirmer = Arc::new(Mutex::new(ToolConfirmer::new(false, vec![])));
        let registry = registry();

        let result = confirm_call(&registry, &confirmer, &tool_call("call_1"), Some(&hook_engine))
            .await
            .expect("hook denial is not a quit");
        let Some(ContentBlock::ToolResult { content, is_error, .. }) = result else {
            panic!("expected denied tool result");
        };
        assert!(is_error);
        assert!(content.starts_with("Tool denied: Blocked by hook 'deny'"), "{content}");
        let written = read_marker(&marker).expect("permission_denied hook must run");
        let parts: Vec<&str> = written.split('|').collect();
        assert_eq!(parts[0], "exec_tool");
        assert_eq!(parts[1], "permission_request_hook");
        assert!(parts[2].contains("Blocked by hook 'deny'"), "{written}");
    }

    #[tokio::test]
    async fn terminal_user_deny_fires_permission_denied_with_source_user() {
        let dir = tempfile::tempdir().unwrap();
        let marker = dir.path().join("pd-terminal-user.txt");
        let hook_engine = HookEngine::new(
            HooksConfig {
                permission_denied: vec![hook(
                    "pd",
                    &marker_envs_command(
                        &marker,
                        &["TOOL_NAME", "PERMISSION_DENIED_SOURCE", "PERMISSION_DENIED_REASON"],
                    ),
                )],
                ..Default::default()
            },
            dir.path().to_path_buf(),
        );
        let confirmer = Arc::new(Mutex::new(ToolConfirmer::new(false, vec![])));
        confirmer.lock().unwrap().set_forced_result(ConfirmResult::Denied);
        let registry = registry();

        let result = confirm_call(&registry, &confirmer, &tool_call("call_2"), Some(&hook_engine))
            .await
            .expect("denial is not a quit");
        let Some(ContentBlock::ToolResult { content, is_error, .. }) = result else {
            panic!("expected denied tool result");
        };
        assert!(is_error);
        assert_eq!(content, "Tool execution denied by user");
        assert_eq!(
            read_marker(&marker).as_deref(),
            Some("exec_tool|user|Tool execution denied by user")
        );
    }

    #[tokio::test]
    async fn terminal_quit_does_not_fire_permission_denied() {
        let dir = tempfile::tempdir().unwrap();
        let marker = dir.path().join("pd-terminal-quit.txt");
        let hook_engine = HookEngine::new(
            HooksConfig {
                permission_denied: vec![hook("pd", &marker_envs_command(&marker, &["TOOL_NAME"]))],
                ..Default::default()
            },
            dir.path().to_path_buf(),
        );
        let confirmer = Arc::new(Mutex::new(ToolConfirmer::new(false, vec![])));
        confirmer.lock().unwrap().set_forced_result(ConfirmResult::Quit);
        let registry = registry();

        let outcome = confirm_call(&registry, &confirmer, &tool_call("call_3"), Some(&hook_engine)).await;
        assert!(matches!(outcome, Err(ExecutionControl::Quit)));
        assert!(
            read_marker(&marker).is_none(),
            "quit aborts the turn and must not fire permission_denied"
        );
    }
}
