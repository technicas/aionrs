use super::*;

#[cfg(test)]
mod tests {
    use tokio::sync::oneshot;

    use super::*;

    fn answers() -> Vec<QuestionAnswer> {
        vec![QuestionAnswer {
            question: "Which database?".into(),
            labels: vec!["PostgreSQL".into()],
        }]
    }

    fn assert_send<T: Send>() {}

    #[tokio::test]
    async fn answer_some_resolves_answered_and_reports_delivery() {
        let mgr = QuestionManager::new();
        let rx = mgr.request_answer("call_1");
        assert!(mgr.has_pending("call_1"));

        assert!(mgr.answer("call_1", Some(answers())));
        assert!(!mgr.has_pending("call_1"));
        assert_eq!(rx.await.unwrap(), AskOutcome::Answered(answers()));
    }

    #[tokio::test]
    async fn answer_none_resolves_declined() {
        let mgr = QuestionManager::new();
        let rx = mgr.request_answer("call_2");

        assert!(mgr.answer("call_2", None));
        assert_eq!(rx.await.unwrap(), AskOutcome::Declined);
    }

    #[test]
    fn answer_unknown_call_id_returns_false() {
        let mgr = QuestionManager::new();
        assert!(!mgr.answer("missing", Some(answers())));
        assert!(!mgr.answer("missing", None));
        assert!(!mgr.has_pending("missing"));
    }

    #[test]
    fn duplicate_answer_only_delivers_once() {
        let mgr = QuestionManager::new();
        let _rx = mgr.request_answer("call_1");
        assert!(mgr.answer("call_1", Some(answers())));
        assert!(!mgr.answer("call_1", Some(answers())));
    }

    #[tokio::test]
    async fn cancel_resolves_cancelled() {
        let mgr = QuestionManager::new();
        let rx = mgr.request_answer("call_3");

        mgr.cancel("call_3");
        assert!(!mgr.has_pending("call_3"));
        assert_eq!(rx.await.unwrap(), AskOutcome::Cancelled);
    }

    #[tokio::test]
    async fn cancel_unknown_is_noop() {
        let mgr = QuestionManager::new();
        mgr.cancel("nope");
    }

    #[tokio::test]
    async fn cancel_all_resolves_every_pending_request() {
        let mgr = QuestionManager::new();
        let rx1 = mgr.request_answer("a");
        let rx2 = mgr.request_answer("b");

        mgr.cancel_all();

        assert!(!mgr.has_pending("a"));
        assert!(!mgr.has_pending("b"));
        assert_eq!(rx1.await.unwrap(), AskOutcome::Cancelled);
        assert_eq!(rx2.await.unwrap(), AskOutcome::Cancelled);
    }

    #[test]
    fn drop_pending_removes_without_answering() {
        let mgr = QuestionManager::new();
        let _rx = mgr.request_answer("call_4");
        assert!(mgr.has_pending("call_4"));

        mgr.drop_pending("call_4");

        assert!(!mgr.has_pending("call_4"));
        assert!(!mgr.answer("call_4", None));
    }

    #[test]
    fn drop_pending_unknown_is_noop() {
        let mgr = QuestionManager::new();
        mgr.drop_pending("missing");
    }

    #[tokio::test]
    async fn replacing_pending_request_invalidates_previous_receiver() {
        let mgr = QuestionManager::new();
        let first = mgr.request_answer("same");
        let second = mgr.request_answer("same");

        assert!(mgr.answer("same", None));

        assert!(matches!(first.await, Err(oneshot::error::RecvError { .. })));
        assert_eq!(second.await.unwrap(), AskOutcome::Declined);
    }

    #[test]
    fn manager_and_answer_are_send() {
        assert_send::<QuestionManager>();
        assert_send::<AskOutcome>();
        assert_send::<QuestionAnswer>();
    }
}
