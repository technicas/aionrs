use std::collections::HashMap;
use std::collections::HashSet;
use std::collections::hash_map::Entry;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};

use tokio::sync::oneshot;

use crate::commands::{ApprovalScope, SessionMode};
use crate::events::ToolCategory;

/// Result of a tool approval request
pub enum ToolApprovalResult {
    Approved,
    Denied { reason: String },
}

/// Returned when an approval request reuses a `call_id` that already has a
/// pending request. The existing pending request is left untouched.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DuplicateApproval;

impl std::fmt::Display for DuplicateApproval {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("an approval request for this call_id is already pending")
    }
}

impl std::error::Error for DuplicateApproval {}

struct PendingApproval {
    tx: oneshot::Sender<ToolApprovalResult>,
    category: String,
    /// When true, an `ApprovalScope::Always` approval for this call must not
    /// persist auto-approval for the category (REQ-052: CUA tools).
    force_prompt: bool,
}

/// Manages pending tool approval requests using oneshot channels.
///
/// Each pending request also stores its tool category so a client approval with
/// `ApprovalScope::Always` can persist auto-approval for future requests in the
/// same category.
///
/// Also holds the current `SessionMode` which determines which tool categories
/// are auto-approved based on the active approval policy.
pub struct ToolApprovalManager {
    pending: Mutex<HashMap<String, PendingApproval>>,
    auto_approved: Mutex<HashSet<String>>,
    session_mode: Mutex<SessionMode>,
    /// When true every approval request fails closed immediately. Used by
    /// runtimes without an interactive approval channel that choose to deny
    /// instead of auto-approving.
    deny_all: AtomicBool,
}

impl ToolApprovalManager {
    pub fn new() -> Self {
        Self {
            pending: Mutex::new(HashMap::new()),
            auto_approved: Mutex::new(HashSet::new()),
            session_mode: Mutex::new(SessionMode::Default),
            deny_all: AtomicBool::new(false),
        }
    }

    /// Make every subsequent approval request resolve immediately as denied.
    pub fn set_deny_all(&self, deny: bool) {
        self.deny_all.store(deny, Ordering::Release);
    }

    pub fn request_approval(&self, call_id: &str, category: &ToolCategory) -> oneshot::Receiver<ToolApprovalResult> {
        self.request_approval_with_policy(call_id, category, false)
    }

    /// Like [`Self::request_approval`], but records whether this call is
    /// exempt from blanket/category approvals. When `force_prompt` is true, an
    /// `ApprovalScope::Always` approval resolves only this call and does not
    /// add the category to `auto_approved`.
    ///
    /// A duplicate `call_id` resolves immediately as denied instead of
    /// replacing the existing pending request; callers that need to tell the
    /// duplicate apart should use [`Self::try_request_approval_with_policy`].
    pub fn request_approval_with_policy(
        &self,
        call_id: &str,
        category: &ToolCategory,
        force_prompt: bool,
    ) -> oneshot::Receiver<ToolApprovalResult> {
        match self.try_request_approval_with_policy(call_id, category, force_prompt) {
            Ok(rx) => rx,
            Err(_) => denied_receiver(format!(
                "duplicate call_id '{call_id}': an approval for this call is already pending"
            )),
        }
    }

    /// Like [`Self::request_approval_with_policy`], but reports a duplicate
    /// `call_id` as [`DuplicateApproval`] without touching the existing
    /// pending request or its oneshot sender. `deny_all` still resolves the
    /// new request immediately as denied and returns `Ok`.
    pub fn try_request_approval_with_policy(
        &self,
        call_id: &str,
        category: &ToolCategory,
        force_prompt: bool,
    ) -> Result<oneshot::Receiver<ToolApprovalResult>, DuplicateApproval> {
        let (tx, rx) = oneshot::channel();
        if self.deny_all.load(Ordering::Acquire) {
            let _ = tx.send(ToolApprovalResult::Denied {
                reason: "approval channel unavailable; denied by fallback policy".to_string(),
            });
            return Ok(rx);
        }
        match self.pending.lock() {
            Ok(mut pending) => match pending.entry(call_id.to_string()) {
                Entry::Vacant(slot) => {
                    slot.insert(PendingApproval {
                        tx,
                        category: category.to_string(),
                        force_prompt,
                    });
                    Ok(rx)
                }
                Entry::Occupied(_) => Err(DuplicateApproval),
            },
            // Preserve prior behavior for a poisoned lock: return a receiver
            // whose sender is dropped.
            Err(_) => Ok(rx),
        }
    }

    pub fn approve(&self, call_id: &str, scope: ApprovalScope) {
        let pending = self.pending.lock().ok().and_then(|mut pending| pending.remove(call_id));

        if let Some(pending) = pending {
            if matches!(scope, ApprovalScope::Always) && !pending.force_prompt {
                self.add_auto_approve(&pending.category);
            }
            let _ = pending.tx.send(ToolApprovalResult::Approved);
        }
    }

    pub fn resolve(&self, call_id: &str, result: ToolApprovalResult) {
        if let Some(pending) = self.pending.lock().ok().and_then(|mut pending| pending.remove(call_id)) {
            let _ = pending.tx.send(result);
        }
    }

    pub fn is_auto_approved(&self, category: &str) -> bool {
        // Check session mode first
        let mode_approved = self
            .session_mode
            .lock()
            .map(|mode| match *mode {
                SessionMode::Yolo => true,
                SessionMode::AutoEdit => category == "info" || category == "edit",
                SessionMode::Default => false,
            })
            .unwrap_or(false);

        if mode_approved {
            return true;
        }

        // Fall back to per-category "always" approvals
        self.auto_approved
            .lock()
            .map(|auto| auto.contains(category))
            .unwrap_or(false)
    }

    /// Set the session approval mode. Takes effect immediately.
    pub fn set_mode(&self, mode: SessionMode) {
        if let Ok(mut current) = self.session_mode.lock() {
            *current = mode;
        }
    }

    /// Return the current session mode as a string for capability reporting.
    pub fn current_mode(&self) -> String {
        self.session_mode
            .lock()
            .map(|mode| match *mode {
                SessionMode::Default => "default",
                SessionMode::AutoEdit => "auto_edit",
                SessionMode::Yolo => "yolo",
            })
            .unwrap_or("default")
            .to_string()
    }

    pub fn drop_pending(&self, call_id: &str) {
        if let Ok(mut pending) = self.pending.lock() {
            pending.remove(call_id);
        }
    }

    pub fn add_auto_approve(&self, category: &str) {
        if let Ok(mut auto) = self.auto_approved.lock() {
            auto.insert(category.to_string());
        }
    }
}

impl Default for ToolApprovalManager {
    fn default() -> Self {
        Self::new()
    }
}

fn denied_receiver(reason: String) -> oneshot::Receiver<ToolApprovalResult> {
    let (tx, rx) = oneshot::channel();
    let _ = tx.send(ToolApprovalResult::Denied { reason });
    rx
}

#[cfg(test)]
#[path = "approval_test.rs"]
mod approval_test;
