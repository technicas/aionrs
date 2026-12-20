use aion_protocol::{AskOutcome, QuestionAnswer, QuestionManager};

use super::deliver_answer;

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
