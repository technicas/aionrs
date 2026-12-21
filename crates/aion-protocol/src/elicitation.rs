use std::collections::HashMap;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::sync::oneshot;

/// Action of an MCP elicitation response (MCP `elicitation/create`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ElicitationAction {
    Accept,
    Decline,
    Cancel,
}

/// Outcome delivered to the MCP client awaiting an elicitation.
#[derive(Debug, Clone, PartialEq)]
pub struct ElicitationOutcome {
    pub action: ElicitationAction,
    /// Submitted form content for `Accept`; absent otherwise.
    pub content: Option<Value>,
}

impl ElicitationOutcome {
    pub fn accept(content: Value) -> Self {
        Self {
            action: ElicitationAction::Accept,
            content: Some(content),
        }
    }

    pub fn decline() -> Self {
        Self {
            action: ElicitationAction::Decline,
            content: None,
        }
    }

    pub fn cancel() -> Self {
        Self {
            action: ElicitationAction::Cancel,
            content: None,
        }
    }

    /// Build an outcome from a host answer action plus optional form content.
    /// `Accept` without content defaults to an empty object.
    pub fn from_action(action: ElicitationAction, content: Option<Value>) -> Self {
        match action {
            ElicitationAction::Accept => Self::accept(content.unwrap_or_else(|| serde_json::json!({}))),
            ElicitationAction::Decline => Self::decline(),
            ElicitationAction::Cancel => Self::cancel(),
        }
    }
}

/// An MCP server request asking the user for input (`elicitation/create`).
#[derive(Debug, Clone, PartialEq)]
pub struct ElicitationRequest {
    /// MCP server that issued the request.
    pub server: String,
    pub message: String,
    pub requested_schema: Value,
}

/// Host interaction manager for MCP elicitation requests.
///
/// Mirrors `QuestionManager`: a oneshot per pending request id, independent
/// from tool approval policy. The host answers with `answer()` or cancels
/// all pending requests on stop/disconnect.
pub struct ElicitationManager {
    pending: Mutex<HashMap<String, oneshot::Sender<ElicitationOutcome>>>,
    next_id: AtomicU64,
}

impl ElicitationManager {
    pub fn new() -> Self {
        Self {
            pending: Mutex::new(HashMap::new()),
            next_id: AtomicU64::new(1),
        }
    }

    /// Register a new pending elicitation and return its host-visible request
    /// id plus the receiver the MCP client awaits.
    pub fn request_outcome(&self) -> (String, oneshot::Receiver<ElicitationOutcome>) {
        let (tx, rx) = oneshot::channel();
        let request_id = format!("elicit-{}", self.next_id.fetch_add(1, Ordering::Relaxed));
        if let Ok(mut pending) = self.pending.lock() {
            pending.insert(request_id.clone(), tx);
        }
        (request_id, rx)
    }

    /// Deliver the host answer for `request_id`. Returns `false` when no
    /// request is pending for that id.
    pub fn answer(&self, request_id: &str, outcome: ElicitationOutcome) -> bool {
        let Some(tx) = self
            .pending
            .lock()
            .ok()
            .and_then(|mut pending| pending.remove(request_id))
        else {
            return false;
        };
        let _ = tx.send(outcome);
        true
    }

    /// Resolve one pending request as `Cancel`.
    pub fn cancel(&self, request_id: &str) {
        if let Some(tx) = self
            .pending
            .lock()
            .ok()
            .and_then(|mut pending| pending.remove(request_id))
        {
            let _ = tx.send(ElicitationOutcome::cancel());
        }
    }

    /// Resolve every pending request as `Cancel` and clear the table.
    pub fn cancel_all(&self) {
        let pending: Vec<_> = match self.pending.lock() {
            Ok(mut map) => map.drain().map(|(_, tx)| tx).collect(),
            Err(_) => Vec::new(),
        };
        for tx in pending {
            let _ = tx.send(ElicitationOutcome::cancel());
        }
    }

    /// Remove a pending request without resolving it (RAII cleanup when the
    /// awaiting future is dropped).
    pub fn drop_pending(&self, request_id: &str) {
        if let Ok(mut pending) = self.pending.lock() {
            pending.remove(request_id);
        }
    }

    /// Whether a request is currently pending for `request_id`.
    pub fn has_pending(&self, request_id: &str) -> bool {
        self.pending
            .lock()
            .map(|pending| pending.contains_key(request_id))
            .unwrap_or(false)
    }
}

impl Default for ElicitationManager {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
#[path = "elicitation_test.rs"]
mod elicitation_test;
