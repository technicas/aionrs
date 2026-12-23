use super::*;

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use aion_protocol::events::ToolCategory;

    use super::*;

    #[derive(Default)]
    struct RecordingEmitter {
        events: Mutex<Vec<String>>,
    }

    impl RecordingEmitter {
        fn events(&self) -> Vec<String> {
            self.events.lock().unwrap().clone()
        }
    }

    impl ProtocolEmitter for RecordingEmitter {
        fn emit(&self, event: &ProtocolEvent) -> io::Result<()> {
            self.events.lock().unwrap().push(serde_json::to_string(event).unwrap());
            Ok(())
        }
    }

    #[test]
    fn handle_publishes_only_when_both_parts_are_present() {
        let handle = SubagentApprovalHandle::new();
        assert!(handle.current().is_none());

        let manager = Arc::new(ToolApprovalManager::new());
        let writer: Arc<dyn ProtocolEmitter> = Arc::new(RecordingEmitter::default());

        handle.publish(Some(&manager), None);
        assert!(handle.current().is_none(), "manager alone is not a channel");

        handle.publish(None, Some(&writer));
        assert!(handle.current().is_none(), "writer alone is not a channel");

        handle.publish(Some(&manager), Some(&writer));
        let channel = handle.current().expect("both parts form a channel");
        assert!(Arc::ptr_eq(&channel.approval_manager, &manager));

        // Clones observe updates made through the other handle.
        let clone = handle.clone();
        handle.publish(None, None);
        assert!(clone.current().is_none());
    }

    #[test]
    fn origin_emitter_prefixes_only_tool_request_description() {
        let inner = Arc::new(RecordingEmitter::default());
        let emitter = SubagentOriginEmitter::new(inner.clone(), "worker");

        emitter
            .emit(&ProtocolEvent::ToolRequest {
                msg_id: "m1".to_string(),
                call_id: "c1".to_string(),
                tool: ToolInfo {
                    name: "Edit".to_string(),
                    category: ToolCategory::Edit,
                    args: serde_json::json!({"file_path": "a.txt"}),
                    description: "Edit: a.txt".to_string(),
                },
            })
            .unwrap();
        emitter
            .emit(&ProtocolEvent::ToolRunning {
                msg_id: "m1".to_string(),
                call_id: "c1".to_string(),
                tool_name: "Edit".to_string(),
            })
            .unwrap();
        emitter
            .emit(&ProtocolEvent::ToolCancelled {
                msg_id: "m1".to_string(),
                call_id: "c1".to_string(),
                reason: "no".to_string(),
            })
            .unwrap();

        let events = inner.events();
        assert_eq!(events.len(), 3);
        assert!(events[0].contains("[subagent worker] Edit: a.txt"), "{}", events[0]);
        assert!(events[0].contains("\"call_id\":\"c1\""), "{}", events[0]);
        assert!(!events[1].contains("[subagent worker]"), "{}", events[1]);
        assert!(!events[2].contains("[subagent worker]"), "{}", events[2]);
    }

    #[test]
    fn discard_emitter_drops_events() {
        let emitter = DiscardProtocolEmitter;
        assert!(
            emitter
                .emit(&ProtocolEvent::ToolRunning {
                    msg_id: "m1".to_string(),
                    call_id: "c1".to_string(),
                    tool_name: "Edit".to_string(),
                })
                .is_ok()
        );
    }
}
