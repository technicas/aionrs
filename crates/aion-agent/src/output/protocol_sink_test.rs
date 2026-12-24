use std::io;
use std::sync::Mutex;

use aion_protocol::events::{ProtocolEvent, SubagentStatus};
use aion_protocol::writer::ProtocolEmitter;

use super::{OutputSink, ProtocolSink, SubagentUpdateEvent};

#[derive(Default)]
struct RecordingEmitter {
    events: Mutex<Vec<String>>,
}

impl ProtocolEmitter for RecordingEmitter {
    fn emit(&self, event: &ProtocolEvent) -> io::Result<()> {
        self.events
            .lock()
            .map_err(|_| io::Error::other("lock poisoned"))?
            .push(serde_json::to_string(event).map_err(|e| io::Error::other(e.to_string()))?);
        Ok(())
    }
}

#[test]
fn emit_subagent_update_maps_to_protocol_event() {
    let emitter = std::sync::Arc::new(RecordingEmitter::default());
    let sink = ProtocolSink::with_emitter(emitter.clone());

    sink.emit_subagent_update(&SubagentUpdateEvent {
        subagent_id: "sa_1234abcd".to_string(),
        name: "explore".to_string(),
        status: SubagentStatus::Completed,
        parent_call_id: Some("call_spawn".to_string()),
        description: Some("Summarize src/a".to_string()),
        turns: Some(3),
        tokens_in: Some(120),
        tokens_out: Some(45),
        elapsed_ms: Some(1500),
        steps_total: Some(4),
        result_excerpt: Some("done result".to_string()),
        error_excerpt: None,
        agent_type: Some("explore".to_string()),
    });

    let events = emitter.events.lock().unwrap();
    assert_eq!(events.len(), 1);
    let json: serde_json::Value = serde_json::from_str(&events[0]).unwrap();
    assert_eq!(json["type"], "subagent_update");
    assert_eq!(json["subagent_id"], "sa_1234abcd");
    assert_eq!(json["name"], "explore");
    assert_eq!(json["agent_type"], "explore");
    assert_eq!(json["status"], "completed");
    assert_eq!(json["parent_call_id"], "call_spawn");
    assert_eq!(json["description"], "Summarize src/a");
    assert_eq!(json["turns"], 3);
    assert_eq!(json["tokens_in"], 120);
    assert_eq!(json["tokens_out"], 45);
    assert_eq!(json["elapsed_ms"], 1500);
    assert_eq!(json["steps_total"], 4);
    assert_eq!(json["result_excerpt"], "done result");
    assert!(
        json.get("error_excerpt").is_none(),
        "absent excerpt must be omitted, not null: {json}"
    );
}

#[test]
fn emit_subagent_update_omits_absent_excerpts_and_maps_error_excerpt() {
    use super::ProtocolSink;

    let emitter = std::sync::Arc::new(RecordingEmitter::default());
    let sink = ProtocolSink::with_emitter(emitter.clone());

    sink.emit_subagent_update(&SubagentUpdateEvent {
        subagent_id: "sa_running".to_string(),
        name: "explore".to_string(),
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
    });
    sink.emit_subagent_update(&SubagentUpdateEvent {
        subagent_id: "sa_failed".to_string(),
        name: "explore".to_string(),
        status: SubagentStatus::Failed,
        parent_call_id: None,
        description: None,
        turns: Some(1),
        tokens_in: None,
        tokens_out: None,
        elapsed_ms: Some(50),
        steps_total: None,
        result_excerpt: None,
        error_excerpt: Some("boom".to_string()),
        agent_type: None,
    });

    let events = emitter.events.lock().unwrap();
    assert_eq!(events.len(), 2);
    let running: serde_json::Value = serde_json::from_str(&events[0]).unwrap();
    assert!(running.get("result_excerpt").is_none(), "{running}");
    assert!(running.get("error_excerpt").is_none(), "{running}");
    assert!(!running.as_object().unwrap().values().any(serde_json::Value::is_null));
    let failed: serde_json::Value = serde_json::from_str(&events[1]).unwrap();
    assert_eq!(failed["error_excerpt"], "boom");
    assert!(failed.get("result_excerpt").is_none(), "{failed}");
}

#[test]
fn emit_subagent_step_maps_to_protocol_event_without_payloads() {
    use aion_protocol::events::StepStatus;

    use super::{ProtocolSink, SubagentStepEvent};

    let emitter = std::sync::Arc::new(RecordingEmitter::default());
    let sink = ProtocolSink::with_emitter(emitter.clone());

    sink.emit_subagent_step(&SubagentStepEvent {
        subagent_id: "sa_1234abcd".to_string(),
        run_seq: 2,
        step_index: 3,
        call_id: "call_read_1".to_string(),
        tool_name: "Read".to_string(),
        status: StepStatus::Done,
        elapsed_ms: Some(42),
    });

    let events = emitter.events.lock().unwrap();
    assert_eq!(events.len(), 1);
    let json: serde_json::Value = serde_json::from_str(&events[0]).unwrap();
    assert_eq!(json["type"], "subagent_step");
    assert_eq!(json["subagent_id"], "sa_1234abcd");
    assert_eq!(json["run_seq"], 2);
    assert_eq!(json["step_index"], 3);
    assert_eq!(json["call_id"], "call_read_1");
    assert_eq!(json["tool_name"], "Read");
    assert_eq!(json["status"], "done");
    assert_eq!(json["elapsed_ms"], 42);
    for forbidden in ["input", "output", "content", "text", "args", "thinking", "file_path"] {
        assert!(
            json.get(forbidden).is_none(),
            "subagent_step must not carry {forbidden}: {json}"
        );
    }
}

#[test]
fn emit_background_task_update_maps_to_protocol_event() {
    use aion_protocol::events::BackgroundTaskStatus;

    use super::{BackgroundTaskUpdateEvent, ProtocolSink};

    let emitter = std::sync::Arc::new(RecordingEmitter::default());
    let sink = ProtocolSink::with_emitter(emitter.clone());

    sink.emit_background_task_update(&BackgroundTaskUpdateEvent {
        task_id: "b0000001".to_string(),
        status: BackgroundTaskStatus::Completed,
        exit_code: Some(0),
        output_path: "logs/b0000001.log".to_string(),
        elapsed_ms: 4321,
    });

    let events = emitter.events.lock().unwrap();
    assert_eq!(events.len(), 1);
    let json: serde_json::Value = serde_json::from_str(&events[0]).unwrap();
    assert_eq!(json["type"], "background_task_update");
    assert_eq!(json["task_id"], "b0000001");
    assert_eq!(json["status"], "completed");
    assert_eq!(json["exit_code"], 0);
    assert_eq!(json["output_path"], "logs/b0000001.log");
    assert_eq!(json["elapsed_ms"], 4321);
    assert!(json.get("output").is_none(), "event must not carry task output");
}

#[test]
fn killed_background_update_omits_exit_code() {
    use aion_protocol::events::BackgroundTaskStatus;

    use super::{BackgroundTaskUpdateEvent, ProtocolSink};

    let emitter = std::sync::Arc::new(RecordingEmitter::default());
    let sink = ProtocolSink::with_emitter(emitter.clone());

    sink.emit_background_task_update(&BackgroundTaskUpdateEvent {
        task_id: "b0000002".to_string(),
        status: BackgroundTaskStatus::Killed,
        exit_code: None,
        output_path: "logs/b0000002.log".to_string(),
        elapsed_ms: 120,
    });

    let events = emitter.events.lock().unwrap();
    let json: serde_json::Value = serde_json::from_str(&events[0]).unwrap();
    assert_eq!(json["status"], "killed");
    assert!(json.get("exit_code").is_none());
}

#[test]
fn background_observer_forwards_tools_update_to_sink() {
    use std::path::PathBuf;

    use aion_tools::background::{BackgroundTaskObserver, BackgroundTaskStatus, BackgroundTaskUpdate};

    use super::ProtocolSink;
    use crate::output::{OutputSink, OutputSinkBackgroundObserver};

    let emitter = std::sync::Arc::new(RecordingEmitter::default());
    let sink: std::sync::Arc<dyn OutputSink> = std::sync::Arc::new(ProtocolSink::with_emitter(emitter.clone()));
    let observer = OutputSinkBackgroundObserver::new(sink);

    observer.on_background_task_update(&BackgroundTaskUpdate {
        task_id: "b0000003".to_string(),
        status: BackgroundTaskStatus::Failed,
        exit_code: Some(2),
        output_path: PathBuf::from("logs/b0000003.log"),
        elapsed_ms: 99,
    });

    let events = emitter.events.lock().unwrap();
    assert_eq!(events.len(), 1);
    let json: serde_json::Value = serde_json::from_str(&events[0]).unwrap();
    assert_eq!(json["type"], "background_task_update");
    assert_eq!(json["task_id"], "b0000003");
    assert_eq!(json["status"], "failed");
    assert_eq!(json["exit_code"], 2);
    assert_eq!(json["output_path"], "logs/b0000003.log");
}

#[test]
fn emit_hook_event_maps_to_protocol_event_without_payloads() {
    use aion_protocol::events::{HookEventAction, HookEventLevel};

    use super::{HookEventInfo, ProtocolSink};

    let emitter = std::sync::Arc::new(RecordingEmitter::default());
    let sink = ProtocolSink::with_emitter(emitter.clone());

    sink.emit_hook_event(&HookEventInfo {
        event: "post_tool_use".to_string(),
        hook: "fmt".to_string(),
        action: HookEventAction::Ran,
        level: HookEventLevel::Info,
        tool: Some("Edit".to_string()),
    });
    sink.emit_hook_event(&HookEventInfo {
        event: "turn_end".to_string(),
        hook: "end".to_string(),
        action: HookEventAction::TimedOut,
        level: HookEventLevel::Warn,
        tool: None,
    });

    let events = emitter.events.lock().unwrap();
    assert_eq!(events.len(), 2);
    let first: serde_json::Value = serde_json::from_str(&events[0]).unwrap();
    assert_eq!(first["type"], "hook_event");
    assert_eq!(first["event"], "post_tool_use");
    assert_eq!(first["hook"], "fmt");
    assert_eq!(first["action"], "ran");
    assert_eq!(first["level"], "info");
    assert_eq!(first["tool"], "Edit");

    let second: serde_json::Value = serde_json::from_str(&events[1]).unwrap();
    assert_eq!(second["event"], "turn_end");
    assert_eq!(second["action"], "timed_out");
    assert_eq!(second["level"], "warn");
    assert!(second.get("tool").is_none(), "tool must be omitted for non-tool events");
    for event in [&first, &second] {
        assert!(event.get("output").is_none());
        assert!(event.get("command").is_none());
    }
}

#[test]
fn hook_observer_forwards_config_notice_to_sink() {
    use aion_config::hooks::{HookAction, HookEvent, HookEventNotice, HookNoticeLevel, HookObserver};

    use super::{HookEventInfo, OutputSink, ProtocolSink};
    use crate::output::OutputSinkHookObserver;

    struct CaptureSink(std::sync::Mutex<Vec<HookEventInfo>>);
    impl OutputSink for CaptureSink {
        fn emit_text_delta(&self, _: &str, _: &str) {}
        fn emit_thinking(&self, _: &str, _: &str) {}
        fn emit_tool_call(&self, _: &str, _: &str, _: &str) {}
        fn emit_tool_result(&self, _: &str, _: &str, _: bool, _: &str) {}
        fn emit_stream_start(&self, _: &str) {}
        fn emit_stream_end(&self, _: &str, _: usize, _: u64, _: u64, _: u64, _: u64) {}
        fn emit_error(&self, _: &str) {}
        fn emit_info(&self, _: &str) {}
        fn emit_hook_event(&self, event: &HookEventInfo) {
            self.0.lock().unwrap().push(event.clone());
        }
    }

    let sink = std::sync::Arc::new(CaptureSink(std::sync::Mutex::new(Vec::new())));
    let observer = OutputSinkHookObserver::new(sink.clone());
    observer.on_hook_event(&HookEventNotice {
        event: HookEvent::PreToolUse,
        hook: "deny".to_string(),
        action: HookAction::Blocked,
        level: HookNoticeLevel::Warn,
        tool: Some("Bash".to_string()),
    });

    let captured = sink.0.lock().unwrap().clone();
    assert_eq!(captured.len(), 1);
    assert_eq!(captured[0].event, "pre_tool_use");
    assert_eq!(captured[0].hook, "deny");
    assert_eq!(captured[0].action, aion_protocol::events::HookEventAction::Blocked);
    assert_eq!(captured[0].level, aion_protocol::events::HookEventLevel::Warn);
    assert_eq!(captured[0].tool.as_deref(), Some("Bash"));

    // Keep ProtocolSink referenced so the import is exercised as well.
    let _sink: ProtocolSink = ProtocolSink::with_emitter(std::sync::Arc::new(RecordingEmitter::default()));
}

#[test]
fn emit_ready_uses_json_stream_protocol_version() {
    use aion_config::compat::ProviderCompat;

    let emitter = std::sync::Arc::new(RecordingEmitter::default());
    let sink = ProtocolSink::with_emitter(emitter.clone());

    sink.emit_ready(&ProviderCompat::default(), false, Some("sess-1".to_string()), "default");

    let events = emitter.events.lock().unwrap();
    assert_eq!(events.len(), 1);
    let json: serde_json::Value = serde_json::from_str(&events[0]).unwrap();
    assert_eq!(json["type"], "ready");
    assert_eq!(json["session_id"], "sess-1");
    assert_eq!(
        json["version"],
        aion_protocol::JSON_STREAM_PROTOCOL_VERSION,
        "ready.version must match the JSON stream protocol version constant"
    );
    assert_eq!(json["version"], "0.3.0");
}

#[test]
fn emit_info_keeps_legacy_wire_without_level() {
    let emitter = std::sync::Arc::new(RecordingEmitter::default());
    let sink = ProtocolSink::with_emitter(emitter.clone());

    sink.emit_info("legacy message");

    let events = emitter.events.lock().unwrap();
    assert_eq!(events.len(), 1);
    let json: serde_json::Value = serde_json::from_str(&events[0]).unwrap();
    assert_eq!(json["type"], "info");
    assert_eq!(json["msg_id"], "");
    assert_eq!(json["message"], "legacy message");
    assert!(
        json.get("level").is_none(),
        "emit_info must not add a level field: {json}"
    );
}

#[test]
fn emit_info_level_maps_to_optional_protocol_level() {
    use aion_protocol::events::InfoLevel;

    let emitter = std::sync::Arc::new(RecordingEmitter::default());
    let sink = ProtocolSink::with_emitter(emitter.clone());

    sink.emit_info_level(InfoLevel::Warning, "Cache full miss: TtlExpiry");
    sink.emit_info_level(InfoLevel::Info, "Cache: 80% hit rate");
    sink.emit_info_level(InfoLevel::Success, "done");

    let events = emitter.events.lock().unwrap();
    assert_eq!(events.len(), 3);
    let warning: serde_json::Value = serde_json::from_str(&events[0]).unwrap();
    assert_eq!(warning["type"], "info");
    assert_eq!(warning["level"], "warning");
    assert_eq!(warning["message"], "Cache full miss: TtlExpiry");
    let info: serde_json::Value = serde_json::from_str(&events[1]).unwrap();
    assert_eq!(info["type"], "info");
    assert_eq!(info["level"], "info");
    let success: serde_json::Value = serde_json::from_str(&events[2]).unwrap();
    assert_eq!(success["type"], "info");
    assert_eq!(success["level"], "success");
}

#[test]
fn emit_info_level_default_delegates_to_emit_info() {
    use std::sync::Arc;

    use aion_protocol::events::InfoLevel;

    struct LegacySink(std::sync::Mutex<Vec<String>>);
    impl OutputSink for LegacySink {
        fn emit_text_delta(&self, _: &str, _: &str) {}
        fn emit_thinking(&self, _: &str, _: &str) {}
        fn emit_tool_call(&self, _: &str, _: &str, _: &str) {}
        fn emit_tool_result(&self, _: &str, _: &str, _: bool, _: &str) {}
        fn emit_stream_start(&self, _: &str) {}
        fn emit_stream_end(&self, _: &str, _: usize, _: u64, _: u64, _: u64, _: u64) {}
        fn emit_error(&self, _: &str) {}
        fn emit_info(&self, msg: &str) {
            self.0.lock().unwrap().push(msg.to_string());
        }
    }

    let sink = Arc::new(LegacySink(std::sync::Mutex::new(Vec::new())));
    OutputSink::emit_info_level(sink.as_ref(), InfoLevel::Warning, "legacy fallback");

    assert_eq!(sink.0.lock().unwrap().as_slice(), ["legacy fallback"]);
}

#[test]
fn emit_subagent_update_maps_agent_type() {
    let emitter = std::sync::Arc::new(RecordingEmitter::default());
    let sink = ProtocolSink::with_emitter(emitter.clone());

    sink.emit_subagent_update(&SubagentUpdateEvent {
        subagent_id: "sa_type0001".to_string(),
        name: "scout".to_string(),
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
        agent_type: Some("explore".to_string()),
    });

    let events = emitter.events.lock().unwrap();
    assert_eq!(events.len(), 1);
    let json: serde_json::Value = serde_json::from_str(&events[0]).unwrap();
    assert_eq!(json["type"], "subagent_update");
    assert_eq!(json["agent_type"], "explore");
}

#[test]
fn emit_subagent_update_omits_absent_agent_type() {
    let emitter = std::sync::Arc::new(RecordingEmitter::default());
    let sink = ProtocolSink::with_emitter(emitter.clone());

    sink.emit_subagent_update(&SubagentUpdateEvent {
        subagent_id: "sa_legacy02".to_string(),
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
    });

    let events = emitter.events.lock().unwrap();
    assert_eq!(events.len(), 1);
    let json: serde_json::Value = serde_json::from_str(&events[0]).unwrap();
    assert!(
        json.get("agent_type").is_none(),
        "absent agent_type must be omitted: {json}"
    );
}
