use std::sync::Arc;

use async_trait::async_trait;

use aion_mcp::elicitation::ElicitationHandler;
use aion_protocol::elicitation::{ElicitationManager, ElicitationOutcome, ElicitationRequest};
use aion_protocol::events::ProtocolEvent;
use aion_protocol::writer::ProtocolEmitter;

/// Bridges MCP server `elicitation/create` requests to the host UI.
///
/// Emits `ProtocolEvent::ElicitationRequest` and waits until the host answers
/// through [`ElicitationManager::answer`]. Hosts that do not handle the event
/// should not install this handler, so MCP servers never see the elicitation
/// capability.
pub struct EmitterElicitationHandler {
    manager: Arc<ElicitationManager>,
    writer: Arc<dyn ProtocolEmitter>,
}

impl EmitterElicitationHandler {
    pub fn new(manager: Arc<ElicitationManager>, writer: Arc<dyn ProtocolEmitter>) -> Self {
        Self { manager, writer }
    }
}

/// Removes the pending request when the awaiting future is dropped (RAII).
struct PendingGuard<'a> {
    manager: &'a ElicitationManager,
    request_id: String,
    armed: bool,
}

impl Drop for PendingGuard<'_> {
    fn drop(&mut self) {
        if self.armed {
            self.manager.drop_pending(&self.request_id);
        }
    }
}

#[async_trait]
impl ElicitationHandler for EmitterElicitationHandler {
    async fn elicit(&self, request: ElicitationRequest) -> ElicitationOutcome {
        let (request_id, rx) = self.manager.request_outcome();
        let mut guard = PendingGuard {
            manager: &self.manager,
            request_id: request_id.clone(),
            armed: true,
        };

        let event = ProtocolEvent::ElicitationRequest {
            request_id: request_id.clone(),
            server: request.server,
            message: request.message,
            requested_schema: request.requested_schema,
        };
        if let Err(e) = self.writer.emit(&event) {
            tracing::warn!(
                target: "aion_agent",
                request_id = %request_id,
                error = %e,
                "failed to emit elicitation request"
            );
            return ElicitationOutcome::cancel();
        }

        match rx.await {
            Ok(outcome) => {
                guard.armed = false;
                outcome
            }
            Err(_) => {
                guard.armed = false;
                ElicitationOutcome::cancel()
            }
        }
    }
}

#[cfg(test)]
#[path = "elicitation_test.rs"]
mod elicitation_test;
