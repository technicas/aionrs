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
