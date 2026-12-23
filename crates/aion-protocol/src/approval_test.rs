use super::*;

#[cfg(test)]
mod tests {
    use super::*;

    // --- SessionMode: default mode ---

    #[test]
    fn default_mode_does_not_auto_approve_any_category() {
        let mgr = ToolApprovalManager::new();
        assert!(!mgr.is_auto_approved("info"));
        assert!(!mgr.is_auto_approved("edit"));
        assert!(!mgr.is_auto_approved("exec"));
        assert!(!mgr.is_auto_approved("mcp"));
    }

    #[test]
    fn default_mode_current_mode_string() {
        let mgr = ToolApprovalManager::new();
        assert_eq!(mgr.current_mode(), "default");
    }

    // --- SessionMode: auto_edit mode ---

    #[test]
    fn auto_edit_mode_approves_info_and_edit() {
        let mgr = ToolApprovalManager::new();
        mgr.set_mode(SessionMode::AutoEdit);
        assert!(mgr.is_auto_approved("info"));
        assert!(mgr.is_auto_approved("edit"));
    }

    #[test]
    fn auto_edit_mode_requires_approval_for_exec_and_mcp() {
        let mgr = ToolApprovalManager::new();
        mgr.set_mode(SessionMode::AutoEdit);
        assert!(!mgr.is_auto_approved("exec"));
        assert!(!mgr.is_auto_approved("mcp"));
    }

    #[test]
    fn auto_edit_mode_current_mode_string() {
        let mgr = ToolApprovalManager::new();
        mgr.set_mode(SessionMode::AutoEdit);
        assert_eq!(mgr.current_mode(), "auto_edit");
    }

    // --- SessionMode: yolo mode ---

    #[test]
    fn yolo_mode_approves_all_categories() {
        let mgr = ToolApprovalManager::new();
        mgr.set_mode(SessionMode::Yolo);
        assert!(mgr.is_auto_approved("info"));
        assert!(mgr.is_auto_approved("edit"));
        assert!(mgr.is_auto_approved("exec"));
        assert!(mgr.is_auto_approved("mcp"));
    }

    #[test]
    fn yolo_mode_current_mode_string() {
        let mgr = ToolApprovalManager::new();
        mgr.set_mode(SessionMode::Yolo);
        assert_eq!(mgr.current_mode(), "yolo");
    }

    // --- Mode switching ---

    #[test]
    fn switching_mode_changes_approval_behavior() {
        let mgr = ToolApprovalManager::new();

        // Start in default
        assert!(!mgr.is_auto_approved("edit"));

        // Switch to auto_edit
        mgr.set_mode(SessionMode::AutoEdit);
        assert!(mgr.is_auto_approved("edit"));
        assert!(!mgr.is_auto_approved("exec"));

        // Switch to yolo
        mgr.set_mode(SessionMode::Yolo);
        assert!(mgr.is_auto_approved("exec"));

        // Switch back to default
        mgr.set_mode(SessionMode::Default);
        assert!(!mgr.is_auto_approved("edit"));
        assert!(!mgr.is_auto_approved("exec"));
    }

    // --- Mode + user "always" approval coexistence ---

    #[test]
    fn user_always_approval_persists_across_mode_changes() {
        let mgr = ToolApprovalManager::new();

        // User manually approves "exec" category with "always"
        mgr.add_auto_approve("exec");
        assert!(mgr.is_auto_approved("exec"));

        // Switch to auto_edit: exec still approved via user "always"
        mgr.set_mode(SessionMode::AutoEdit);
        assert!(mgr.is_auto_approved("exec"));
        assert!(mgr.is_auto_approved("info")); // from mode

        // Switch back to default: exec still approved via user "always"
        mgr.set_mode(SessionMode::Default);
        assert!(mgr.is_auto_approved("exec"));
        assert!(!mgr.is_auto_approved("info")); // mode no longer provides this
    }
}

#[cfg(test)]
mod explicit_approval_tests {
    use super::*;

    #[tokio::test]
    async fn always_scope_on_force_prompt_call_does_not_persist_category() {
        let mgr = ToolApprovalManager::new();
        let rx = mgr.request_approval_with_policy("call_cua", &ToolCategory::Mcp, true);
        mgr.approve("call_cua", ApprovalScope::Always);
        assert!(matches!(rx.await, Ok(ToolApprovalResult::Approved)));
        assert!(
            !mgr.is_auto_approved("mcp"),
            "force-prompt call must not persist mcp auto-approval"
        );
    }

    #[tokio::test]
    async fn always_scope_on_normal_call_still_persists_category() {
        let mgr = ToolApprovalManager::new();
        let rx = mgr.request_approval_with_policy("call_normal", &ToolCategory::Mcp, false);
        mgr.approve("call_normal", ApprovalScope::Always);
        assert!(matches!(rx.await, Ok(ToolApprovalResult::Approved)));
        assert!(mgr.is_auto_approved("mcp"));
    }

    #[tokio::test]
    async fn deny_all_resolves_requests_immediately_as_denied() {
        let mgr = ToolApprovalManager::new();
        mgr.set_deny_all(true);
        let rx = mgr.request_approval_with_policy("call_denied", &ToolCategory::Edit, false);
        match rx.await {
            Ok(ToolApprovalResult::Denied { reason }) => {
                assert!(reason.contains("denied"), "{reason}");
            }
            _ => panic!("deny_all must resolve as Denied"),
        }
        // No pending entry left behind by a deny-all request.
        mgr.approve("call_denied", ApprovalScope::Once);

        mgr.set_deny_all(false);
        let rx = mgr.request_approval_with_policy("call_allowed", &ToolCategory::Edit, false);
        mgr.approve("call_allowed", ApprovalScope::Once);
        assert!(matches!(rx.await, Ok(ToolApprovalResult::Approved)));
    }

    #[tokio::test]
    async fn try_request_rejects_duplicate_without_overwriting_pending() {
        let mgr = ToolApprovalManager::new();
        let first = mgr
            .try_request_approval_with_policy("call_dup", &ToolCategory::Edit, false)
            .expect("first request should register");
        let second = mgr.try_request_approval_with_policy("call_dup", &ToolCategory::Edit, true);
        assert!(matches!(second, Err(DuplicateApproval)));

        // The original pending request and its oneshot survive and resolve.
        mgr.approve("call_dup", ApprovalScope::Once);
        assert!(matches!(first.await, Ok(ToolApprovalResult::Approved)));
        // Duplicate did not register anything: resolving the id again is a no-op.
        mgr.resolve(
            "call_dup",
            ToolApprovalResult::Denied {
                reason: "late".to_string(),
            },
        );
    }

    #[tokio::test]
    async fn try_request_deny_all_still_returns_ok_and_denied() {
        let mgr = ToolApprovalManager::new();
        mgr.set_deny_all(true);
        let rx = mgr
            .try_request_approval_with_policy("call_deny_all", &ToolCategory::Exec, false)
            .expect("deny_all must not be reported as duplicate");
        match rx.await {
            Ok(ToolApprovalResult::Denied { reason }) => assert!(reason.contains("denied"), "{reason}"),
            _ => panic!("deny_all must resolve as Denied"),
        }
    }

    #[tokio::test]
    async fn legacy_request_with_policy_does_not_overwrite_pending() {
        let mgr = ToolApprovalManager::new();
        let first = mgr.request_approval_with_policy("call_legacy_dup", &ToolCategory::Edit, false);
        let second = mgr.request_approval_with_policy("call_legacy_dup", &ToolCategory::Edit, false);
        match second.await {
            Ok(ToolApprovalResult::Denied { reason }) => {
                assert!(reason.contains("duplicate call_id"), "{reason}");
            }
            _ => panic!("duplicate legacy request must resolve as Denied"),
        }

        mgr.approve("call_legacy_dup", ApprovalScope::Once);
        assert!(matches!(first.await, Ok(ToolApprovalResult::Approved)));
    }
}
