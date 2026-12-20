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
