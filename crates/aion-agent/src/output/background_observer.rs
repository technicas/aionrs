use std::sync::Arc;

use aion_tools::background::{BackgroundTaskObserver, BackgroundTaskUpdate};

use super::{BackgroundTaskUpdateEvent, OutputSink};
use crate::subagent::notifier::{BackgroundNotice, SubagentNotifier};

/// Bridges `aion-tools` background task terminal updates to the engine
/// [`OutputSink`] (protocol sink emits `background_task_update`; terminal and
/// null sinks ignore it by default).
pub struct OutputSinkBackgroundObserver {
    sink: Arc<dyn OutputSink>,
}

impl OutputSinkBackgroundObserver {
    pub fn new(sink: Arc<dyn OutputSink>) -> Self {
        Self { sink }
    }
}

impl BackgroundTaskObserver for OutputSinkBackgroundObserver {
    fn on_background_task_update(&self, update: &BackgroundTaskUpdate) {
        self.sink.emit_background_task_update(&BackgroundTaskUpdateEvent {
            task_id: update.task_id.clone(),
            status: update.status,
            exit_code: update.exit_code,
            output_path: update.output_path.to_string_lossy().into_owned(),
            elapsed_ms: update.elapsed_ms,
        });
    }
}

/// Forwards background task terminal updates to both the host [`OutputSink`]
/// and the model-facing notification queue, and acknowledges tasks whose
/// terminal state a tool already returned to the model.
pub(crate) struct FanoutBackgroundObserver {
    sink: Arc<dyn OutputSink>,
    notifier: Arc<SubagentNotifier>,
}

impl FanoutBackgroundObserver {
    pub(crate) fn new(sink: Arc<dyn OutputSink>, notifier: Arc<SubagentNotifier>) -> Self {
        Self { sink, notifier }
    }
}

impl BackgroundTaskObserver for FanoutBackgroundObserver {
    fn on_background_task_update(&self, update: &BackgroundTaskUpdate) {
        self.sink.emit_background_task_update(&BackgroundTaskUpdateEvent {
            task_id: update.task_id.clone(),
            status: update.status,
            exit_code: update.exit_code,
            output_path: update.output_path.to_string_lossy().into_owned(),
            elapsed_ms: update.elapsed_ms,
        });
        self.notifier.push_background(BackgroundNotice {
            task_id: update.task_id.clone(),
            status: update.status,
            exit_code: update.exit_code,
            output_path: update.output_path.to_string_lossy().into_owned(),
            elapsed_ms: update.elapsed_ms,
        });
    }

    fn on_background_task_observed(&self, task_id: &str) {
        self.notifier.ack_background(task_id);
    }
}

#[cfg(test)]
#[path = "background_observer_test.rs"]
mod background_observer_test;
