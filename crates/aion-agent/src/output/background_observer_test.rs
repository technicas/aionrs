use super::*;

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::sync::Mutex;

    use aion_protocol::events::BackgroundTaskStatus;
    use aion_tools::background::{BackgroundTaskObserver, BackgroundTaskUpdate};

    use super::*;

    #[derive(Default)]
    struct RecordingSink {
        updates: Mutex<Vec<BackgroundTaskUpdateEvent>>,
    }

    impl RecordingSink {
        fn updates(&self) -> Vec<BackgroundTaskUpdateEvent> {
            self.updates.lock().unwrap().clone()
        }
    }

    impl OutputSink for RecordingSink {
        fn emit_text_delta(&self, _: &str, _: &str) {}
        fn emit_thinking(&self, _: &str, _: &str) {}
        fn emit_tool_call(&self, _: &str, _: &str, _: &str) {}
        fn emit_tool_result(&self, _: &str, _: &str, _: bool, _: &str) {}
        fn emit_stream_start(&self, _: &str) {}
        fn emit_stream_end(&self, _: &str, _: usize, _: u64, _: u64, _: u64, _: u64) {}
        fn emit_error(&self, _: &str) {}
        fn emit_info(&self, _: &str) {}

        fn emit_background_task_update(&self, event: &BackgroundTaskUpdateEvent) {
            self.updates.lock().unwrap().push(event.clone());
        }
    }

    fn update(task_id: &str, status: BackgroundTaskStatus, exit_code: Option<i32>) -> BackgroundTaskUpdate {
        BackgroundTaskUpdate {
            task_id: task_id.to_string(),
            status,
            exit_code,
            output_path: PathBuf::from(format!("C:/tmp/aionrs-bg/{task_id}.log")),
            elapsed_ms: 2_345,
        }
    }

    fn fanout(background_enabled: bool) -> (Arc<RecordingSink>, Arc<SubagentNotifier>, FanoutBackgroundObserver) {
        let sink = Arc::new(RecordingSink::default());
        let notifier = Arc::new(SubagentNotifier::new(true, 1000).with_background_notifications(background_enabled));
        let observer = FanoutBackgroundObserver::new(Arc::clone(&sink) as Arc<dyn OutputSink>, Arc::clone(&notifier));
        (sink, notifier, observer)
    }

    #[test]
    fn terminal_update_forwards_to_sink_and_notifier() {
        let (sink, notifier, observer) = fanout(true);
        observer.on_background_task_update(&update("b0000003", BackgroundTaskStatus::Completed, Some(0)));

        let events = sink.updates();
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].task_id, "b0000003");
        assert_eq!(events[0].status, BackgroundTaskStatus::Completed);
        assert_eq!(events[0].exit_code, Some(0));
        assert_eq!(events[0].output_path, "C:/tmp/aionrs-bg/b0000003.log");
        assert_eq!(events[0].elapsed_ms, 2_345);

        let message = notifier.drain_message().expect("notice should be queued");
        assert!(message.contains("b0000003: completed | exit=0"), "{message}");
        assert!(message.contains("output=C:/tmp/aionrs-bg/b0000003.log"), "{message}");
    }

    #[test]
    fn observed_task_acknowledges_and_suppresses_notice() {
        let (sink, notifier, observer) = fanout(true);
        observer.on_background_task_update(&update("b0000004", BackgroundTaskStatus::Failed, Some(3)));
        assert_eq!(notifier.pending_len(), 1);

        observer.on_background_task_observed("b0000004");
        assert_eq!(notifier.pending_len(), 0);
        assert!(notifier.drain_message().is_none());
        assert_eq!(sink.updates().len(), 1, "host sink event is unaffected by ack");

        // Late update for an already-observed task is not queued as a notice.
        observer.on_background_task_update(&update("b0000004", BackgroundTaskStatus::Failed, Some(3)));
        assert_eq!(notifier.pending_len(), 0);
        assert_eq!(sink.updates().len(), 2, "host sink still receives the event");
    }

    #[test]
    fn observed_before_update_does_not_suppress_other_tasks() {
        let (_sink, notifier, observer) = fanout(true);
        observer.on_background_task_observed("b0000005");
        observer.on_background_task_update(&update("b0000005", BackgroundTaskStatus::Killed, None));
        observer.on_background_task_update(&update("b0000006", BackgroundTaskStatus::Completed, Some(0)));

        let message = notifier.drain_message().expect("other task still notifies");
        assert!(!message.contains("b0000005"), "{message}");
        assert!(message.contains("b0000006: completed | exit=0"), "{message}");
    }

    #[test]
    fn disabled_background_notifications_still_forward_to_sink() {
        let (sink, notifier, observer) = fanout(false);
        observer.on_background_task_update(&update("b0000007", BackgroundTaskStatus::Completed, Some(0)));
        assert_eq!(sink.updates().len(), 1);
        assert_eq!(notifier.pending_len(), 0);
        assert!(notifier.drain_message().is_none());
    }
}
