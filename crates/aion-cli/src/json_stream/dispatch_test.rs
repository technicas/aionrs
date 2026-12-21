use aion_protocol::{
    AskOutcome, ElicitationAction, ElicitationManager, ElicitationOutcome, PlanApprovalManager, PlanDecision,
    QuestionAnswer, QuestionManager,
};

use super::{deliver_answer, deliver_elicitation, deliver_plan_decision};

#[tokio::test]
async fn delivers_answers_to_pending_question() {
    let mgr = QuestionManager::new();
    let rx = mgr.request_answer("call_ask");
    let answers = vec![QuestionAnswer {
        question: "Which DB?".into(),
        labels: vec!["PostgreSQL".into()],
    }];

    assert!(deliver_answer(&mgr, "call_ask", Some(answers.clone()), false));
    assert_eq!(rx.await.unwrap(), AskOutcome::Answered(answers));
}

#[tokio::test]
async fn explicit_decline_resolves_declined() {
    let mgr = QuestionManager::new();
    let rx = mgr.request_answer("call_ask");

    assert!(deliver_answer(&mgr, "call_ask", None, true));
    assert_eq!(rx.await.unwrap(), AskOutcome::Declined);
}

#[tokio::test]
async fn missing_or_empty_answers_resolve_declined() {
    let mgr = QuestionManager::new();
    let rx1 = mgr.request_answer("a");
    assert!(deliver_answer(&mgr, "a", None, false));
    assert_eq!(rx1.await.unwrap(), AskOutcome::Declined);

    let rx2 = mgr.request_answer("b");
    assert!(deliver_answer(&mgr, "b", Some(Vec::new()), false));
    assert_eq!(rx2.await.unwrap(), AskOutcome::Declined);
}

#[tokio::test]
async fn decline_wins_even_if_answers_are_present() {
    let mgr = QuestionManager::new();
    let rx = mgr.request_answer("call_ask");
    let answers = vec![QuestionAnswer {
        question: "Q".into(),
        labels: vec!["A".into()],
    }];

    assert!(deliver_answer(&mgr, "call_ask", Some(answers), true));
    assert_eq!(rx.await.unwrap(), AskOutcome::Declined);
}

#[test]
fn unknown_call_id_returns_false() {
    let mgr = QuestionManager::new();
    assert!(!deliver_answer(&mgr, "missing", None, true));
    assert!(!deliver_answer(&mgr, "missing", None, false));
}

#[tokio::test]
async fn delivers_plan_approval_decision() {
    let mgr = PlanApprovalManager::new();
    let rx = mgr.request_decision("plan_1");

    assert!(deliver_plan_decision(&mgr, "plan_1", true, Some("ignored".into())).unwrap());
    assert_eq!(rx.await.unwrap(), PlanDecision::Approved);
}

#[tokio::test]
async fn delivers_plan_rejection_with_trimmed_feedback() {
    let mgr = PlanApprovalManager::new();
    let rx = mgr.request_decision("plan_2");

    assert!(deliver_plan_decision(&mgr, "plan_2", false, Some("  add tests  ".into())).unwrap());
    assert_eq!(
        rx.await.unwrap(),
        PlanDecision::Rejected {
            feedback: Some("add tests".into())
        }
    );
}

#[tokio::test]
async fn plan_rejection_without_feedback_resolves_rejected_none() {
    let mgr = PlanApprovalManager::new();
    let rx = mgr.request_decision("plan_3");

    assert!(deliver_plan_decision(&mgr, "plan_3", false, Some("   ".into())).unwrap());
    assert_eq!(rx.await.unwrap(), PlanDecision::Rejected { feedback: None });
}

#[tokio::test]
async fn plan_rejection_feedback_over_limit_is_rejected_without_deciding() {
    let mgr = PlanApprovalManager::new();
    let _rx = mgr.request_decision("plan_4");
    let too_long = "x".repeat(aion_protocol::MAX_PLAN_FEEDBACK_CHARS + 1);

    let err = deliver_plan_decision(&mgr, "plan_4", false, Some(too_long)).unwrap_err();
    assert!(err.contains("feedback exceeds"), "{err}");
    assert!(
        mgr.has_pending("plan_4"),
        "oversized feedback must not consume the pending request"
    );
}

#[test]
fn unknown_plan_call_id_returns_false() {
    let mgr = PlanApprovalManager::new();
    assert!(!deliver_plan_decision(&mgr, "missing", true, None).unwrap());
    assert!(!deliver_plan_decision(&mgr, "missing", false, None).unwrap());
}

#[tokio::test]
async fn delivers_elicitation_answer_to_pending_request() {
    let mgr = ElicitationManager::new();
    let (request_id, rx) = mgr.request_outcome();
    let outcome = ElicitationOutcome::from_action(ElicitationAction::Accept, None);

    assert!(deliver_elicitation(&mgr, &request_id, outcome));
    let received = rx.await.unwrap();
    assert_eq!(received.action, ElicitationAction::Accept);
    assert_eq!(received.content.unwrap().to_string(), "{}");
}

#[test]
fn unknown_elicitation_request_id_returns_false() {
    let mgr = ElicitationManager::new();
    assert!(!deliver_elicitation(
        &mgr,
        "elicit-missing",
        ElicitationOutcome::decline()
    ));
}
