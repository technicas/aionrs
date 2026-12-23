mod background_observer;
mod formatter;
mod hook_observer;
pub mod null_sink;
pub mod protocol_sink;
mod sink;
pub mod terminal;

pub(crate) use background_observer::FanoutBackgroundObserver;
pub use background_observer::OutputSinkBackgroundObserver;
pub use formatter::OutputFormatter;
pub use hook_observer::OutputSinkHookObserver;
pub use sink::{
    BackgroundTaskUpdateEvent, HookEventInfo, InfoLevel, OutputSink, SubagentStepEvent, SubagentUpdateEvent,
};
