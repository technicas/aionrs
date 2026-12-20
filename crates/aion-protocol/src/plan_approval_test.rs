use super::*;

#[cfg(test)]
mod tests {
    use tokio::sync::oneshot;

    use super::*;

    #[tokio::test]
    async fn decide_approved_resolves_and_reports_delivery() {
        let mgr = PlanApprovalManager::new();
        let rx = mgr.request_decision("plan_1");
        assert!(mgr.has_pending("plan_1"));

        assert!(mgr.decide("plan_1", PlanDecision::Approved));
        assert!(!mgr.has_pending("plan_1"));
        assert_eq!(rx.await.unwrap(), PlanDecision::Approved);
    }

    #[tokio::test]
    async fn decide_rejected_carries_feedback() {
        let mgr = PlanApprovalManager::new();
        let rx = mgr.request_decision("plan_2");
        let decision = PlanDecision::Rejected {
            feedback: Some("add tests".into()),
        };

        assert!(mgr.decide("plan_2", decision.clone()));
        assert_eq!(rx.await.unwrap(), decision);
    }

    #[tokio::test]
    async fn decide_rejected_without_feedback() {
        let mgr = PlanApprovalManager::new();
        let rx = mgr.request_decision("plan_3");

        assert!(mgr.decide("plan_3", PlanDecision::Rejected { feedback: None }));
        assert_eq!(rx.await.unwrap(), PlanDecision::Rejected { feedback: None });
    }

    #[test]
    fn decide_unknown_returns_false() {
        let mgr = PlanApprovalManager::new();
        assert!(!mgr.decide("missing", PlanDecision::Approved));
        assert!(!mgr.has_pending("missing"));
    }

    #[test]
    fn duplicate_decide_only_delivers_once() {
        let mgr = PlanApprovalManager::new();
        let _rx = mgr.request_decision("plan_1");
        assert!(mgr.decide("plan_1", PlanDecision::Approved));
        assert!(!mgr.decide("plan_1", PlanDecision::Rejected { feedback: None }));
    }

    #[tokio::test]
    async fn cancel_resolves_cancelled() {
        let mgr = PlanApprovalManager::new();
        let rx = mgr.request_decision("plan_4");

        mgr.cancel("plan_4");
        assert!(!mgr.has_pending("plan_4"));
        assert_eq!(rx.await.unwrap(), PlanDecision::Cancelled);
    }

    #[test]
    fn cancel_unknown_is_noop() {
        PlanApprovalManager::new().cancel("nope");
    }

    #[tokio::test]
    async fn cancel_all_resolves_every_pending_request() {
        let mgr = PlanApprovalManager::new();
        let rx1 = mgr.request_decision("a");
        let rx2 = mgr.request_decision("b");

        mgr.cancel_all();

        assert!(!mgr.has_pending("a"));
        assert!(!mgr.has_pending("b"));
        assert_eq!(rx1.await.unwrap(), PlanDecision::Cancelled);
        assert_eq!(rx2.await.unwrap(), PlanDecision::Cancelled);
    }

    #[test]
    fn drop_pending_removes_without_deciding() {
        let mgr = PlanApprovalManager::new();
        let _rx = mgr.request_decision("plan_5");
        assert!(mgr.has_pending("plan_5"));

        mgr.drop_pending("plan_5");

        assert!(!mgr.has_pending("plan_5"));
        assert!(!mgr.decide("plan_5", PlanDecision::Approved));
    }

    #[test]
    fn drop_pending_unknown_is_noop() {
        PlanApprovalManager::new().drop_pending("missing");
    }

    #[tokio::test]
    async fn replacing_pending_request_invalidates_previous_receiver() {
        let mgr = PlanApprovalManager::new();
        let first = mgr.request_decision("same");
        let second = mgr.request_decision("same");

        assert!(mgr.decide("same", PlanDecision::Approved));

        assert!(matches!(first.await, Err(oneshot::error::RecvError { .. })));
        assert_eq!(second.await.unwrap(), PlanDecision::Approved);
    }

    #[test]
    fn manager_and_decision_are_send() {
        fn assert_send<T: Send>() {}
        assert_send::<PlanApprovalManager>();
        assert_send::<PlanDecision>();
    }
}
