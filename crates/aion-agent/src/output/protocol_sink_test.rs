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
    });

    let events = emitter.events.lock().unwrap();
    assert_eq!(events.len(), 1);
    let json: serde_json::Value = serde_json::from_str(&events[0]).unwrap();
    assert_eq!(json["type"], "subagent_update");
    assert_eq!(json["subagent_id"], "sa_1234abcd");
    assert_eq!(json["name"], "explore");
    assert_eq!(json["status"], "completed");
    assert_eq!(json["parent_call_id"], "call_spawn");
    assert_eq!(json["description"], "Summarize src/a");
    assert_eq!(json["turns"], 3);
    assert_eq!(json["tokens_in"], 120);
    assert_eq!(json["tokens_out"], 45);
    assert_eq!(json["elapsed_ms"], 1500);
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
