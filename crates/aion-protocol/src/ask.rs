use std::collections::HashMap;
use std::sync::Mutex;

use serde::{Deserialize, Serialize};
use tokio::sync::oneshot;

/// One answered question: the question text as asked plus the selected labels.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QuestionAnswer {
    pub question: String,
    pub labels: Vec<String>,
}

/// Outcome delivered to the engine awaiting an `AskUserQuestion` call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AskOutcome {
    /// The host delivered answers for every question.
    Answered(Vec<QuestionAnswer>),
    /// The user dismissed/declined the question card.
    Declined,
    /// The host cancelled the pending question (stop / kill / disconnect).
    Cancelled,
}

/// Host interaction manager for `AskUserQuestion`.
///
/// Mirrors `ToolApprovalManager` (oneshot per pending call id) but stays
/// independent from approval policy: answers ride their own channel and never
/// consult auto-approve/allow-list state.
pub struct QuestionManager {
    pending: Mutex<HashMap<String, oneshot::Sender<AskOutcome>>>,
}

impl QuestionManager {
    pub fn new() -> Self {
        Self {
            pending: Mutex::new(HashMap::new()),
        }
    }

    /// Register a pending question for `call_id` and return the receiver the
    /// engine awaits. A duplicate registration replaces the previous sender
    /// (the older receiver resolves to `Err`).
    pub fn request_answer(&self, call_id: &str) -> oneshot::Receiver<AskOutcome> {
        let (tx, rx) = oneshot::channel();
        if let Ok(mut pending) = self.pending.lock() {
            pending.insert(call_id.to_string(), tx);
        }
        rx
    }

    /// Deliver an answer for `call_id`.
    ///
    /// `Some(answers)` resolves the pending request as `Answered`,
    /// `None` resolves it as `Declined`. Returns `false` when no request is
    /// pending for that id.
    pub fn answer(&self, call_id: &str, answers: Option<Vec<QuestionAnswer>>) -> bool {
        let Some(tx) = self.pending.lock().ok().and_then(|mut pending| pending.remove(call_id)) else {
            return false;
        };
        let outcome = match answers {
            Some(answers) => AskOutcome::Answered(answers),
            None => AskOutcome::Declined,
        };
        let _ = tx.send(outcome);
        true
    }

    /// Resolve one pending request as `Cancelled`.
    pub fn cancel(&self, call_id: &str) {
        if let Some(tx) = self.pending.lock().ok().and_then(|mut pending| pending.remove(call_id)) {
            let _ = tx.send(AskOutcome::Cancelled);
        }
    }

    /// Resolve every pending request as `Cancelled` and clear the table.
    pub fn cancel_all(&self) {
        let pending: Vec<_> = match self.pending.lock() {
            Ok(mut map) => map.drain().map(|(_, tx)| tx).collect(),
            Err(_) => Vec::new(),
        };
        for tx in pending {
            let _ = tx.send(AskOutcome::Cancelled);
        }
    }

    /// Remove a pending request without resolving it (RAII cleanup when the
    /// awaiting future is dropped).
    pub fn drop_pending(&self, call_id: &str) {
        if let Ok(mut pending) = self.pending.lock() {
            pending.remove(call_id);
        }
    }

    /// Whether a request is currently pending for `call_id`.
    pub fn has_pending(&self, call_id: &str) -> bool {
        self.pending
            .lock()
            .map(|pending| pending.contains_key(call_id))
            .unwrap_or(false)
    }
}

impl Default for QuestionManager {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
#[path = "ask_test.rs"]
mod ask_test;
