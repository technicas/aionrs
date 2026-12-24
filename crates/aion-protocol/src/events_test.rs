use super::*;

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn test_ready_event_serialization() {
        let event = ProtocolEvent::Ready {
            version: "0.1.0".to_string(),
            session_id: Some("abc123".to_string()),
            capabilities: Capabilities {
                tool_approval: true,
                image_input: ImageInputCapability::Supported,
                thinking: true,
                effort: false,
                effort_levels: vec![],
                modes: vec!["default".into(), "auto_edit".into(), "yolo".into()],
                current_mode: "default".into(),
                mcp: false,
            },
        };
        let json = serde_json::to_value(&event).unwrap();
        assert_eq!(json["type"], "ready");
        assert_eq!(json["version"], "0.1.0");
        assert_eq!(json["session_id"], "abc123");
        assert_eq!(json["capabilities"]["tool_approval"], true);

        // session_id omitted when None
        let event_no_sid = ProtocolEvent::Ready {
            version: "0.1.0".to_string(),
            session_id: None,
            capabilities: Capabilities {
                tool_approval: true,
                image_input: ImageInputCapability::Unknown,
                thinking: true,
                effort: false,
                effort_levels: vec![],
                modes: vec!["default".into(), "auto_edit".into(), "yolo".into()],
                current_mode: "default".into(),
                mcp: false,
            },
        };
        let json2 = serde_json::to_value(&event_no_sid).unwrap();
        assert!(json2.get("session_id").is_none());
    }

    #[test]
    fn test_text_delta_event_serialization() {
        let event = ProtocolEvent::TextDelta {
            text: "hello".to_string(),
            msg_id: "m1".to_string(),
        };
        let json = serde_json::to_value(&event).unwrap();
        assert_eq!(json["type"], "text_delta");
        assert_eq!(json["text"], "hello");
        assert_eq!(json["msg_id"], "m1");
    }

    #[test]
    fn test_tool_request_event_serialization() {
        let event = ProtocolEvent::ToolRequest {
            msg_id: "m1".to_string(),
            call_id: "c1".to_string(),
            tool: ToolInfo {
                name: "ExecCommand".to_string(),
                category: ToolCategory::Exec,
                args: json!({"cmd": "ls"}),
                description: "Execute: ls".to_string(),
            },
        };
        let json = serde_json::to_value(&event).unwrap();
        assert_eq!(json["type"], "tool_request");
        assert_eq!(json["tool"]["category"], "exec");
    }

    #[test]
    fn test_tool_result_event_serialization() {
        let event = ProtocolEvent::ToolResult {
            msg_id: "m1".to_string(),
            call_id: "c1".to_string(),
            tool_name: "Read".to_string(),
            status: ToolStatus::Success,
            output: "file content".to_string(),
            output_type: OutputType::Text,
            metadata: None,
        };
        let json = serde_json::to_value(&event).unwrap();
        assert_eq!(json["type"], "tool_result");
        assert_eq!(json["status"], "success");
        assert!(json.get("metadata").is_none());
    }

    #[test]
    fn test_error_event_serialization() {
        let event = ProtocolEvent::Error {
            msg_id: None,
            error: ErrorInfo {
                code: "rate_limit".to_string(),
                message: "Too many requests".to_string(),
                retryable: true,
            },
        };
        let json = serde_json::to_value(&event).unwrap();
        assert_eq!(json["type"], "error");
        assert!(json.get("msg_id").is_none());
        assert_eq!(json["error"]["retryable"], true);
    }

    #[test]
    fn test_stream_end_with_usage() {
        let event = ProtocolEvent::StreamEnd {
            msg_id: "m1".to_string(),
            usage: Some(Usage {
                input_tokens: 100,
                output_tokens: 50,
                cache_read_tokens: Some(20),
                cache_write_tokens: None,
            }),
        };
        let json = serde_json::to_value(&event).unwrap();
        assert_eq!(json["type"], "stream_end");
        assert_eq!(json["usage"]["input_tokens"], 100);
        assert!(json["usage"].get("cache_write_tokens").is_none());
    }

    #[test]
    fn test_tool_category_display() {
        assert_eq!(ToolCategory::Info.to_string(), "info");
        assert_eq!(ToolCategory::Edit.to_string(), "edit");
        assert_eq!(ToolCategory::Exec.to_string(), "exec");
        assert_eq!(ToolCategory::Mcp.to_string(), "mcp");
    }

    #[test]
    fn test_ready_event_with_expanded_capabilities() {
        let event = ProtocolEvent::Ready {
            version: "0.2.0".to_string(),
            session_id: Some("abc".to_string()),
            capabilities: Capabilities {
                tool_approval: true,
                image_input: ImageInputCapability::Supported,
                thinking: true,
                effort: true,
                effort_levels: vec!["low".into(), "medium".into(), "high".into()],
                modes: vec!["default".into(), "auto_edit".into(), "yolo".into()],
                current_mode: "default".into(),
                mcp: false,
            },
        };
        let json = serde_json::to_value(&event).unwrap();
        assert_eq!(json["capabilities"]["thinking"], true);
        assert_eq!(json["capabilities"]["image_input"], "supported");
        assert_eq!(json["capabilities"]["effort"], true);
        assert_eq!(json["capabilities"]["effort_levels"][0], "low");
        assert_eq!(json["capabilities"]["modes"][2], "yolo");
    }

    #[test]
    fn test_mcp_ready_event_serialization() {
        let event = ProtocolEvent::McpReady {
            name: "team-tools".to_string(),
            tools: vec!["team_send_message".into(), "team_task_create".into()],
        };
        let json = serde_json::to_value(&event).unwrap();
        assert_eq!(json["type"], "mcp_ready");
        assert_eq!(json["name"], "team-tools");
        assert_eq!(json["tools"][0], "team_send_message");
        assert_eq!(json["tools"][1], "team_task_create");
        assert_eq!(json["tools"].as_array().unwrap().len(), 2);
    }

    #[test]
    fn test_pong_event_serialization() {
        let event = ProtocolEvent::Pong;
        let json = serde_json::to_value(&event).unwrap();
        assert_eq!(json["type"], "pong");
        assert_eq!(json.as_object().unwrap().len(), 1);
    }

    #[test]
    fn test_config_changed_event_serialization() {
        let event = ProtocolEvent::ConfigChanged {
            capabilities: Capabilities {
                tool_approval: true,
                image_input: ImageInputCapability::Unsupported,
                thinking: false,
                effort: true,
                effort_levels: vec!["low".into(), "medium".into(), "high".into()],
                modes: vec!["default".into(), "auto_edit".into(), "yolo".into()],
                current_mode: "default".into(),
                mcp: true,
            },
        };
        let json = serde_json::to_value(&event).unwrap();
        assert_eq!(json["type"], "config_changed");
        assert_eq!(json["capabilities"]["thinking"], false);
        assert_eq!(json["capabilities"]["effort"], true);
        assert_eq!(json["capabilities"]["image_input"], "unsupported");
    }

    #[test]
    fn test_ask_user_question_event_serialization() {
        let event = ProtocolEvent::AskUserQuestion {
            msg_id: "msg-1".to_string(),
            call_id: "call_ask".to_string(),
            questions: serde_json::json!([{
                "question": "Which database?",
                "options": [{"label": "PostgreSQL"}, {"label": "SQLite"}],
                "multiSelect": false
            }]),
        };
        let json = serde_json::to_value(&event).unwrap();
        assert_eq!(json["type"], "ask_user_question");
        assert_eq!(json["msg_id"], "msg-1");
        assert_eq!(json["call_id"], "call_ask");
        assert_eq!(json["questions"][0]["question"], "Which database?");
        assert_eq!(json["questions"][0]["options"][0]["label"], "PostgreSQL");
        assert_eq!(json["questions"][0]["multiSelect"], false);
    }

    #[test]
    fn test_plan_submitted_event_serialization() {
        let event = ProtocolEvent::PlanSubmitted {
            msg_id: "msg-2".to_string(),
            call_id: "call_plan".to_string(),
            plan: "# Plan\n\n1. Do the thing".to_string(),
            plan_path: Some("/workspace/.aionrs/plans/s1.md".to_string()),
        };
        let json = serde_json::to_value(&event).unwrap();
        assert_eq!(json["type"], "plan_submitted");
        assert_eq!(json["msg_id"], "msg-2");
        assert_eq!(json["call_id"], "call_plan");
        assert_eq!(json["plan"], "# Plan\n\n1. Do the thing");
        assert_eq!(json["plan_path"], "/workspace/.aionrs/plans/s1.md");

        let no_path = ProtocolEvent::PlanSubmitted {
            msg_id: "msg-2".to_string(),
            call_id: "call_plan".to_string(),
            plan: "plan".to_string(),
            plan_path: None,
        };
        let json = serde_json::to_value(&no_path).unwrap();
        assert!(json.get("plan_path").is_none(), "plan_path omitted when absent: {json}");
    }

    #[test]
    fn test_subagent_update_event_serialization() {
        let event = ProtocolEvent::SubagentUpdate {
            subagent_id: "sa_deadbeef".to_string(),
            name: "explore".to_string(),
            status: SubagentStatus::Running,
            parent_call_id: Some("call_spawn".to_string()),
            description: Some("Summarize src/a".to_string()),
            turns: Some(2),
            tokens_in: Some(120),
            tokens_out: Some(45),
            elapsed_ms: Some(1500),
            steps_total: Some(7),
            result_excerpt: None,
            error_excerpt: None,
            agent_type: Some("explore".to_string()),
        };
        let json = serde_json::to_value(&event).unwrap();
        assert_eq!(json["type"], "subagent_update");
        assert_eq!(json["subagent_id"], "sa_deadbeef");
        assert_eq!(json["name"], "explore");
        assert_eq!(json["agent_type"], "explore");
        assert_eq!(json["status"], "running");
        assert_eq!(json["parent_call_id"], "call_spawn");
        assert_eq!(json["description"], "Summarize src/a");
        assert_eq!(json["turns"], 2);
        assert_eq!(json["tokens_in"], 120);
        assert_eq!(json["tokens_out"], 45);
        assert_eq!(json["elapsed_ms"], 1500);
        assert_eq!(json["steps_total"], 7);

        let minimal = ProtocolEvent::SubagentUpdate {
            subagent_id: "sa_1".to_string(),
            name: "worker".to_string(),
            status: SubagentStatus::Closed,
            parent_call_id: None,
            description: None,
            turns: None,
            tokens_in: None,
            tokens_out: None,
            elapsed_ms: None,
            steps_total: None,
            result_excerpt: None,
            error_excerpt: None,
            agent_type: None,
        };
        let json = serde_json::to_value(&minimal).unwrap();
        assert_eq!(json["status"], "closed");
        for key in [
            "parent_call_id",
            "description",
            "turns",
            "tokens_in",
            "tokens_out",
            "elapsed_ms",
            "steps_total",
            "result_excerpt",
            "error_excerpt",
            "agent_type",
        ] {
            assert!(json.get(key).is_none(), "{key} omitted when absent: {json}");
        }
    }

    #[test]
    fn subagent_update_serializes_agent_type_when_present() {
        let event = ProtocolEvent::SubagentUpdate {
            subagent_id: "sa_fork0001".to_string(),
            name: "forker".to_string(),
            status: SubagentStatus::Running,
            parent_call_id: Some("call_spawn_fork".to_string()),
            description: None,
            turns: None,
            tokens_in: None,
            tokens_out: None,
            elapsed_ms: None,
            steps_total: None,
            result_excerpt: None,
            error_excerpt: None,
            agent_type: Some("fork".to_string()),
        };
        let json = serde_json::to_value(&event).unwrap();
        assert_eq!(json["type"], "subagent_update");
        assert_eq!(json["agent_type"], "fork");
    }

    #[test]
    fn subagent_update_omits_agent_type_when_none() {
        let event = ProtocolEvent::SubagentUpdate {
            subagent_id: "sa_legacy01".to_string(),
            name: "worker".to_string(),
            status: SubagentStatus::Running,
            parent_call_id: None,
            description: None,
            turns: None,
            tokens_in: None,
            tokens_out: None,
            elapsed_ms: None,
            steps_total: None,
            result_excerpt: None,
            error_excerpt: None,
            agent_type: None,
        };
        let json = serde_json::to_value(&event).unwrap();
        assert!(
            json.get("agent_type").is_none(),
            "absent agent_type must be omitted, not null: {json}"
        );
        assert!(!json.as_object().unwrap().values().any(serde_json::Value::is_null));
    }

    #[test]
    fn subagent_status_serializes_snake_case_and_reports_terminal() {
        assert_eq!(serde_json::to_value(SubagentStatus::Completed).unwrap(), "completed");
        assert_eq!(
            serde_json::to_value(SubagentStatus::Interrupted).unwrap(),
            "interrupted"
        );
        assert_eq!(SubagentStatus::Failed.to_string(), "failed");
        assert!(!SubagentStatus::Running.is_terminal());
        for status in [
            SubagentStatus::Completed,
            SubagentStatus::Failed,
            SubagentStatus::Interrupted,
            SubagentStatus::Closed,
        ] {
            assert!(status.is_terminal(), "{status} should be terminal");
        }
    }
    #[test]
    fn test_subagent_step_event_serialization_carries_no_payloads() {
        let running = ProtocolEvent::SubagentStep {
            subagent_id: "sa_deadbeef".to_string(),
            run_seq: 2,
            step_index: 1,
            call_id: "call_read_1".to_string(),
            tool_name: "Read".to_string(),
            status: StepStatus::Running,
            elapsed_ms: None,
        };
        let json = serde_json::to_value(&running).unwrap();
        assert_eq!(json["type"], "subagent_step");
        assert_eq!(json["subagent_id"], "sa_deadbeef");
        assert_eq!(json["run_seq"], 2);
        assert_eq!(json["step_index"], 1);
        assert_eq!(json["call_id"], "call_read_1");
        assert_eq!(json["tool_name"], "Read");
        assert_eq!(json["status"], "running");
        assert!(json.get("elapsed_ms").is_none(), "running elapsed_ms omitted: {json}");
        for forbidden in ["input", "output", "content", "text", "args", "thinking"] {
            assert!(
                json.get(forbidden).is_none(),
                "subagent_step must not carry {forbidden}: {json}"
            );
        }

        let failed = ProtocolEvent::SubagentStep {
            subagent_id: "sa_deadbeef".to_string(),
            run_seq: 2,
            step_index: 2,
            call_id: "call_exec_2".to_string(),
            tool_name: "ExecCommand".to_string(),
            status: StepStatus::Error,
            elapsed_ms: Some(87),
        };
        let json = serde_json::to_value(&failed).unwrap();
        assert_eq!(json["status"], "error");
        assert_eq!(json["elapsed_ms"], 87);

        let done = ProtocolEvent::SubagentStep {
            subagent_id: "sa_deadbeef".to_string(),
            run_seq: 2,
            step_index: 3,
            call_id: "call_glob_3".to_string(),
            tool_name: "Glob".to_string(),
            status: StepStatus::Done,
            elapsed_ms: Some(12),
        };
        assert_eq!(serde_json::to_value(&done).unwrap()["status"], "done");
    }

    #[test]
    fn test_subagent_update_includes_optional_steps_total() {
        let event = ProtocolEvent::SubagentUpdate {
            subagent_id: "sa_1".to_string(),
            name: "worker".to_string(),
            status: SubagentStatus::Completed,
            parent_call_id: None,
            description: None,
            turns: Some(1),
            tokens_in: None,
            tokens_out: None,
            elapsed_ms: Some(10),
            steps_total: Some(47),
            result_excerpt: None,
            error_excerpt: None,
            agent_type: None,
        };
        let json = serde_json::to_value(&event).unwrap();
        assert_eq!(json["steps_total"], 47);

        let without = ProtocolEvent::SubagentUpdate {
            subagent_id: "sa_1".to_string(),
            name: "worker".to_string(),
            status: SubagentStatus::Running,
            parent_call_id: None,
            description: None,
            turns: None,
            tokens_in: None,
            tokens_out: None,
            elapsed_ms: None,
            steps_total: None,
            result_excerpt: None,
            error_excerpt: None,
            agent_type: None,
        };
        let json = serde_json::to_value(&without).unwrap();
        assert!(
            json.get("steps_total").is_none(),
            "steps_total omitted when absent: {json}"
        );
    }

    #[test]
    fn json_stream_protocol_version_constant_is_0_3_0() {
        assert_eq!(crate::JSON_STREAM_PROTOCOL_VERSION, "0.3.0");
    }
    #[test]
    fn test_subagent_update_excerpt_fields_are_optional() {
        let completed = ProtocolEvent::SubagentUpdate {
            subagent_id: "sa_1".to_string(),
            name: "worker".to_string(),
            status: SubagentStatus::Completed,
            parent_call_id: None,
            description: None,
            turns: Some(1),
            tokens_in: None,
            tokens_out: None,
            elapsed_ms: Some(10),
            steps_total: Some(2),
            result_excerpt: Some("Final plain-text summary".to_string()),
            error_excerpt: None,
            agent_type: None,
        };
        let json = serde_json::to_value(&completed).unwrap();
        assert_eq!(json["result_excerpt"], "Final plain-text summary");
        assert!(
            json.get("error_excerpt").is_none(),
            "absent excerpt omitted, not null: {json}"
        );
        assert!(!json.as_object().unwrap().values().any(serde_json::Value::is_null));

        let failed = ProtocolEvent::SubagentUpdate {
            subagent_id: "sa_2".to_string(),
            name: "worker".to_string(),
            status: SubagentStatus::Failed,
            parent_call_id: None,
            description: None,
            turns: Some(1),
            tokens_in: None,
            tokens_out: None,
            elapsed_ms: Some(10),
            steps_total: None,
            result_excerpt: None,
            error_excerpt: Some("provider failed".to_string()),
            agent_type: None,
        };
        let json = serde_json::to_value(&failed).unwrap();
        assert_eq!(json["error_excerpt"], "provider failed");
        assert!(json.get("result_excerpt").is_none(), "absent excerpt omitted: {json}");

        let running = ProtocolEvent::SubagentUpdate {
            subagent_id: "sa_3".to_string(),
            name: "worker".to_string(),
            status: SubagentStatus::Running,
            parent_call_id: None,
            description: None,
            turns: None,
            tokens_in: None,
            tokens_out: None,
            elapsed_ms: None,
            steps_total: None,
            result_excerpt: None,
            error_excerpt: None,
            agent_type: None,
        };
        let json = serde_json::to_value(&running).unwrap();
        assert!(json.get("result_excerpt").is_none(), "{json}");
        assert!(json.get("error_excerpt").is_none(), "{json}");
    }

    #[test]
    fn test_info_event_level_is_optional_and_skipped_when_none() {
        let legacy = ProtocolEvent::Info {
            msg_id: "m1".to_string(),
            message: "hello".to_string(),
            level: None,
        };
        let json = serde_json::to_value(&legacy).unwrap();
        assert_eq!(json["type"], "info");
        assert_eq!(json["message"], "hello");
        assert!(
            json.get("level").is_none(),
            "legacy info events must omit level for backward compatibility: {json}"
        );

        let warning = ProtocolEvent::Info {
            msg_id: String::new(),
            message: "cache".to_string(),
            level: Some(InfoLevel::Warning),
        };
        let json = serde_json::to_value(&warning).unwrap();
        assert_eq!(json["type"], "info");
        assert_eq!(json["level"], "warning");

        for (level, wire) in [
            (InfoLevel::Success, "success"),
            (InfoLevel::Info, "info"),
            (InfoLevel::Warning, "warning"),
        ] {
            let json = serde_json::to_value(ProtocolEvent::Info {
                msg_id: String::new(),
                message: String::new(),
                level: Some(level),
            })
            .unwrap();
            assert_eq!(json["level"], wire);
        }
    }

    #[test]
    fn hook_event_serializes_new_lifecycle_event_names() {
        for event_name in [
            "post_compact",
            "permission_denied",
            "notification",
            "task_created",
            "task_completed",
            "stop_failure",
        ] {
            let event = ProtocolEvent::HookEvent {
                event: event_name.to_string(),
                hook: "probe".to_string(),
                action: HookEventAction::Ran,
                level: HookEventLevel::Info,
                tool: None,
            };
            let json = serde_json::to_value(&event).unwrap();
            assert_eq!(json["type"], "hook_event");
            assert_eq!(json["event"], event_name);
            assert_eq!(json["hook"], "probe");
            assert_eq!(json["action"], "ran");
            assert_eq!(json["level"], "info");
            assert!(json.get("tool").is_none(), "tool omitted when absent: {json}");
        }

        let denied = ProtocolEvent::HookEvent {
            event: "permission_denied".to_string(),
            hook: "deny".to_string(),
            action: HookEventAction::Ran,
            level: HookEventLevel::Info,
            tool: Some("Write".to_string()),
        };
        let json = serde_json::to_value(&denied).unwrap();
        assert_eq!(json["tool"], "Write");
    }
}
