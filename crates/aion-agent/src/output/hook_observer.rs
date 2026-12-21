use std::sync::Arc;

use aion_config::hooks::{HookEventNotice, HookObserver};
use aion_protocol::events::{HookEventAction, HookEventLevel};

use super::{HookEventInfo, OutputSink};

/// Bridges hook observations from the config-layer `HookEngine` to the engine
/// [`OutputSink`] (protocol sink emits `hook_event`; terminal and null sinks
/// ignore it by default).
pub struct OutputSinkHookObserver {
    sink: Arc<dyn OutputSink>,
}

impl OutputSinkHookObserver {
    pub fn new(sink: Arc<dyn OutputSink>) -> Self {
        Self { sink }
    }
}

fn map_action(action: aion_config::hooks::HookAction) -> HookEventAction {
    match action {
        aion_config::hooks::HookAction::Ran => HookEventAction::Ran,
        aion_config::hooks::HookAction::Blocked => HookEventAction::Blocked,
        aion_config::hooks::HookAction::Failed => HookEventAction::Failed,
        aion_config::hooks::HookAction::TimedOut => HookEventAction::TimedOut,
    }
}

fn map_level(level: aion_config::hooks::HookNoticeLevel) -> HookEventLevel {
    match level {
        aion_config::hooks::HookNoticeLevel::Info => HookEventLevel::Info,
        aion_config::hooks::HookNoticeLevel::Warn => HookEventLevel::Warn,
    }
}

impl HookObserver for OutputSinkHookObserver {
    fn on_hook_event(&self, notice: &HookEventNotice) {
        self.sink.emit_hook_event(&HookEventInfo {
            event: notice.event.as_str().to_string(),
            hook: notice.hook.clone(),
            action: map_action(notice.action),
            level: map_level(notice.level),
            tool: notice.tool.clone(),
        });
    }
}
