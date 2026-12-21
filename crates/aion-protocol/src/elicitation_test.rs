use super::*;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn request_outcome_issues_unique_ids() {
        let mgr = ElicitationManager::new();
        let (first, _rx1) = mgr.request_outcome();
        let (second, _rx2) = mgr.request_outcome();
        assert_ne!(first, second);
        assert!(mgr.has_pending(&first));
        assert!(mgr.has_pending(&second));
    }

    #[tokio::test]
    async fn answer_delivers_outcome_to_awaiting_receiver() {
        let mgr = ElicitationManager::new();
        let (id, rx) = mgr.request_outcome();
        assert!(mgr.answer(&id, ElicitationOutcome::accept(serde_json::json!({"ok": true}))));
        assert!(!mgr.has_pending(&id));
        let outcome = rx.await.unwrap();
        assert_eq!(outcome.action, ElicitationAction::Accept);
        assert_eq!(outcome.content, Some(serde_json::json!({"ok": true})));
    }

    #[test]
    fn answer_unknown_id_returns_false() {
        let mgr = ElicitationManager::new();
        assert!(!mgr.answer("elicit-missing", ElicitationOutcome::decline()));
    }

    #[tokio::test]
    async fn cancel_all_resolves_every_pending_request_as_cancel() {
        let mgr = ElicitationManager::new();
        let (id1, rx1) = mgr.request_outcome();
        let (id2, rx2) = mgr.request_outcome();
        mgr.cancel_all();
        assert!(!mgr.has_pending(&id1));
        assert!(!mgr.has_pending(&id2));
        assert_eq!(rx1.await.unwrap().action, ElicitationAction::Cancel);
        assert_eq!(rx2.await.unwrap().action, ElicitationAction::Cancel);
    }

    #[test]
    fn action_serializes_as_snake_case() {
        assert_eq!(serde_json::to_string(&ElicitationAction::Accept).unwrap(), "\"accept\"");
        assert_eq!(
            serde_json::to_string(&ElicitationAction::Decline).unwrap(),
            "\"decline\""
        );
        assert_eq!(serde_json::to_string(&ElicitationAction::Cancel).unwrap(), "\"cancel\"");
        assert_eq!(
            serde_json::from_str::<ElicitationAction>("\"accept\"").unwrap(),
            ElicitationAction::Accept
        );
    }
}
