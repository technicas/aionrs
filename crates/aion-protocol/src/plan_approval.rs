use std::collections::HashMap;
use std::sync::Mutex;

use tokio::sync::oneshot;

/// Maximum accepted rejection feedback length in characters.
pub const MAX_PLAN_FEEDBACK_CHARS: usize = 2_000;

/// User/host decision for a submitted plan (`ExitPlanMode`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PlanDecision {
    /// The plan was approved; the agent may exit Plan Mode and implement.
    Approved,
    /// The plan was rejected (optionally with feedback); the agent stays in
    /// Plan Mode and should revise the plan.
    Rejected { feedback: Option<String> },
    /// The host cancelled the pending plan approval (stop / kill).
    Cancelled,
}

/// Host approval manager for `ExitPlanMode` plans.
///
/// Mirrors `QuestionManager` (oneshot per pending call id) but stays
/// independent from tool approval policy: plan approval is a product decision
/// and is never auto-approved.
pub struct PlanApprovalManager {
    pending: Mutex<HashMap<String, oneshot::Sender<PlanDecision>>>,
}

impl PlanApprovalManager {
    pub fn new() -> Self {
        Self {
            pending: Mutex::new(HashMap::new()),
        }
    }

    /// Register a pending plan approval for `call_id` and return the receiver
    /// the engine awaits.
    pub fn request_decision(&self, call_id: &str) -> oneshot::Receiver<PlanDecision> {
        let (tx, rx) = oneshot::channel();
        if let Ok(mut pending) = self.pending.lock() {
            pending.insert(call_id.to_string(), tx);
        }
        rx
    }

    /// Deliver a decision for `call_id`. Returns `false` when no request is
    /// pending for that id.
    pub fn decide(&self, call_id: &str, decision: PlanDecision) -> bool {
        let Some(tx) = self.pending.lock().ok().and_then(|mut pending| pending.remove(call_id)) else {
            return false;
        };
        let _ = tx.send(decision);
        true
    }

    /// Resolve one pending request as `Cancelled`.
    pub fn cancel(&self, call_id: &str) {
        if let Some(tx) = self.pending.lock().ok().and_then(|mut pending| pending.remove(call_id)) {
            let _ = tx.send(PlanDecision::Cancelled);
        }
    }

    /// Resolve every pending request as `Cancelled` and clear the table.
    pub fn cancel_all(&self) {
        let pending: Vec<_> = match self.pending.lock() {
            Ok(mut map) => map.drain().map(|(_, tx)| tx).collect(),
            Err(_) => Vec::new(),
        };
        for tx in pending {
            let _ = tx.send(PlanDecision::Cancelled);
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

impl Default for PlanApprovalManager {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
#[path = "plan_approval_test.rs"]
mod plan_approval_test;
