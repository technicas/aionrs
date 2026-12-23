use std::io;
use std::sync::{Arc, Mutex, PoisonError};

use aion_protocol::ToolApprovalManager;
use aion_protocol::events::{ProtocolEvent, ToolInfo};
use aion_protocol::writer::ProtocolEmitter;

/// Parent approval channel shared with sub-agents: the host approval manager
/// plus the protocol emitter used to surface requests.
#[derive(Clone)]
pub(crate) struct SubagentApprovalChannel {
    pub(crate) approval_manager: Arc<ToolApprovalManager>,
    pub(crate) writer: Arc<dyn ProtocolEmitter>,
}

/// Runtime-updated slot for the parent approval channel.
///
/// Hosts may attach the approval manager and protocol writer after the engine
/// has been bootstrapped (and after background sub-agents can be spawned), so
/// the spawner reads this handle when it creates a child engine instead of
/// snapshotting the channel at construction time.
#[derive(Clone, Default)]
pub(crate) struct SubagentApprovalHandle {
    inner: Arc<Mutex<Option<SubagentApprovalChannel>>>,
}

impl SubagentApprovalHandle {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    pub(crate) fn current(&self) -> Option<SubagentApprovalChannel> {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }

    /// Store the channel when both parts are present; otherwise clear it.
    pub(crate) fn publish(
        &self,
        approval_manager: Option<&Arc<ToolApprovalManager>>,
        writer: Option<&Arc<dyn ProtocolEmitter>>,
    ) {
        let mut slot = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        *slot = match (approval_manager, writer) {
            (Some(manager), Some(writer)) => Some(SubagentApprovalChannel {
                approval_manager: Arc::clone(manager),
                writer: Arc::clone(writer),
            }),
            _ => None,
        };
    }
}

/// Wraps a shared protocol emitter and labels `ToolRequest` descriptions with
/// the originating sub-agent name so host confirmation prompts identify where
/// the request came from. `call_id` and every other event pass through as-is.
pub(crate) struct SubagentOriginEmitter {
    inner: Arc<dyn ProtocolEmitter>,
    label: String,
}

impl SubagentOriginEmitter {
    pub(crate) fn new(inner: Arc<dyn ProtocolEmitter>, name: &str) -> Self {
        Self {
            inner,
            label: format!("[subagent {name}] "),
        }
    }
}

impl ProtocolEmitter for SubagentOriginEmitter {
    fn emit(&self, event: &ProtocolEvent) -> io::Result<()> {
        match event {
            ProtocolEvent::ToolRequest { msg_id, call_id, tool } => {
                let prefixed = ProtocolEvent::ToolRequest {
                    msg_id: msg_id.clone(),
                    call_id: call_id.clone(),
                    tool: ToolInfo {
                        name: tool.name.clone(),
                        category: tool.category,
                        args: tool.args.clone(),
                        description: format!("{}{}", self.label, tool.description),
                    },
                };
                self.inner.emit(&prefixed)
            }
            other => self.inner.emit(other),
        }
    }
}

/// Protocol emitter that drops every event. Used by the `deny` fallback so a
/// sub-agent can reuse the approval flow without emitting host events.
pub(crate) struct DiscardProtocolEmitter;

impl ProtocolEmitter for DiscardProtocolEmitter {
    fn emit(&self, _event: &ProtocolEvent) -> io::Result<()> {
        Ok(())
    }
}

#[cfg(test)]
#[path = "approval_test.rs"]
mod approval_test;
