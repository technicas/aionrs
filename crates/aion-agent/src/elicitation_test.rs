use std::io;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{Value, json};

use aion_mcp::elicitation::ElicitationHandler;
use aion_protocol::elicitation::{ElicitationAction, ElicitationManager, ElicitationOutcome, ElicitationRequest};
use aion_protocol::events::ProtocolEvent;
use aion_protocol::writer::ProtocolEmitter;

use super::EmitterElicitationHandler;

#[derive(Default)]
struct RecordingEmitter {
    events: Mutex<Vec<Value>>,
    fail: bool,
}

impl RecordingEmitter {
    fn events(&self) -> Vec<Value> {
        self.events.lock().unwrap().clone()
    }
}

impl ProtocolEmitter for RecordingEmitter {
    fn emit(&self, event: &ProtocolEvent) -> io::Result<()> {
        if self.fail {
            return Err(io::Error::other("emit failed"));
        }
        self.events.lock().unwrap().push(serde_json::to_value(event).unwrap());
        Ok(())
    }
}

#[tokio::test]
async fn emits_event_and_returns_host_answer() {
    let manager = Arc::new(ElicitationManager::new());
    let emitter = Arc::new(RecordingEmitter::default());
    let handler = EmitterElicitationHandler::new(Arc::clone(&manager), emitter.clone());

    let request = ElicitationRequest {
        server: "aionui-cua".into(),
        message: "Allow CUA to control Notepad?".into(),
        requested_schema: json!({"type": "object"}),
    };

    let mut fut = Box::pin(handler.elicit(request));
    tokio::select! {
        _ = &mut fut => panic!("elicit must wait for the host answer"),
        _ = tokio::time::sleep(Duration::from_millis(60)) => {}
    }

    let events = emitter.events();
    assert_eq!(events.len(), 1);
    assert_eq!(events[0]["type"], "elicitation_request");
    assert_eq!(events[0]["server"], "aionui-cua");
    assert_eq!(events[0]["message"], "Allow CUA to control Notepad?");
    assert_eq!(events[0]["requested_schema"]["type"], "object");
    let request_id = events[0]["request_id"].as_str().unwrap().to_string();
    assert!(manager.has_pending(&request_id));

    assert!(manager.answer(&request_id, ElicitationOutcome::accept(json!({"allow": true}))));
    let outcome = fut.await;
    assert_eq!(outcome.action, ElicitationAction::Accept);
    assert_eq!(outcome.content, Some(json!({"allow": true})));
    assert!(!manager.has_pending(&request_id));
}

#[tokio::test]
async fn emit_failure_returns_cancel_without_leaving_pending() {
    let manager = Arc::new(ElicitationManager::new());
    let emitter = Arc::new(RecordingEmitter {
        fail: true,
        ..Default::default()
    });
    let handler = EmitterElicitationHandler::new(Arc::clone(&manager), emitter);

    let outcome = handler
        .elicit(ElicitationRequest {
            server: "srv".into(),
            message: "Allow?".into(),
            requested_schema: json!({}),
        })
        .await;
    assert_eq!(outcome.action, ElicitationAction::Cancel);
    assert!(outcome.content.is_none());
}
