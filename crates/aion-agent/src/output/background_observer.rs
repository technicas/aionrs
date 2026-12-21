use std::sync::Arc;

use aion_tools::background::{BackgroundTaskObserver, BackgroundTaskUpdate};

use super::{BackgroundTaskUpdateEvent, OutputSink};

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
