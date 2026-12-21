use std::sync::Arc;

use aion_protocol::events::SubagentStatus;
use aion_types::message::{StopReason, TokenUsage};
use tokio::sync::{mpsc, watch};

use crate::cancel::CancelFlag;
use crate::engine::AgentResult;
use crate::spawner::SubAgentConfig;

use super::{SendDecision, SubagentCommand, SubagentEntry, prompt_preview};

fn make_entry() -> (Arc<SubagentEntry>, mpsc::UnboundedReceiver<SubagentCommand>) {
    let config = SubAgentConfig {
        name: "worker".to_string(),
        prompt: "line one\nline two".to_string(),
        max_turns: 5,
        max_tokens: 1024,
        system_prompt: None,
    };
    let (cmd_tx, cmd_rx) = mpsc::unbounded_channel();
    let (updates_tx, _) = watch::channel(0u64);
    let entry = Arc::new(SubagentEntry::new(
        "sa_test0001".to_string(),
        0,
        &config,
        Some("call_1".to_string()),
        Arc::new(CancelFlag::new()),
        cmd_tx,
        Arc::new(updates_tx),
    ));
    (entry, cmd_rx)
}

fn result(text: &str, turns: usize) -> AgentResult {
    AgentResult {
        text: text.to_string(),
        stop_reason: StopReason::EndTurn,
        usage: TokenUsage {
            input_tokens: 10,
            output_tokens: 5,
            ..TokenUsage::default()
        },
        turns,
    }
}

#[test]
fn prompt_preview_collapses_whitespace_and_caps_at_80_chars() {
    assert_eq!(prompt_preview("line one\n\n  line two"), "line one line two");
    let long = "a".repeat(120);
    let preview = prompt_preview(&long);
    assert_eq!(preview.chars().count(), 80);
    assert!(preview.chars().all(|ch| ch == 'a'));
}

#[test]
fn finish_success_keeps_running_while_messages_are_queued() {
    let (entry, _rx) = make_entry();
    assert_eq!(entry.snapshot().status, SubagentStatus::Running);

    assert!(matches!(entry.decide_send("queued".to_string()), SendDecision::Queued));

    let continue_running = entry.finish_success(result("first", 2));
    assert!(continue_running, "queued message must keep the entry running");
    let snapshot = entry.snapshot();
    assert_eq!(snapshot.status, SubagentStatus::Running);
    assert!(snapshot.result_text.is_none());
    assert_eq!(snapshot.turns, 2);
    assert_eq!(entry.pop_pending_message().as_deref(), Some("queued"));
    assert!(entry.pop_pending_message().is_none());

    let continue_running = entry.finish_success(result("second", 1));
    assert!(!continue_running);
    let snapshot = entry.snapshot();
    assert_eq!(snapshot.status, SubagentStatus::Completed);
    assert_eq!(snapshot.result_text.as_deref(), Some("second"));
    assert_eq!(snapshot.turns, 3);
    assert_eq!(snapshot.input_tokens, 10);
    assert_eq!(snapshot.output_tokens, 5);
}

#[test]
fn update_event_carries_entry_metadata_and_totals() {
    let (entry, _rx) = make_entry();
    entry.finish_success(result("done", 4));
    let event = entry.update_event();
    assert_eq!(event.subagent_id, "sa_test0001");
    assert_eq!(event.name, "worker");
    assert_eq!(event.status, SubagentStatus::Completed);
    assert_eq!(event.parent_call_id.as_deref(), Some("call_1"));
    assert_eq!(event.description.as_deref(), Some("line one line two"));
    assert_eq!(event.turns, Some(4));
    assert_eq!(event.tokens_in, Some(10));
    assert_eq!(event.tokens_out, Some(5));
    assert!(event.elapsed_ms.is_some());
}

#[test]
fn decide_send_starts_new_run_from_terminal_and_rejects_closed() {
    let (entry, _rx) = make_entry();
    assert!(matches!(entry.decide_send("queued".to_string()), SendDecision::Queued));
    assert!(entry.finish_success(result("first", 1)));
    assert_eq!(entry.pop_pending_message().as_deref(), Some("queued"));
    assert!(!entry.finish_success(result("done", 1)));

    match entry.decide_send("next".to_string()) {
        SendDecision::Start(message) => assert_eq!(message, "next"),
        _ => panic!("terminal entry should start a new run"),
    }
    let snapshot = entry.snapshot();
    assert_eq!(snapshot.status, SubagentStatus::Running);
    assert!(snapshot.result_text.is_none());

    entry.finish_closed();
    assert_eq!(entry.snapshot().status, SubagentStatus::Closed);
    assert!(matches!(entry.decide_send("late".to_string()), SendDecision::Closed));
    assert!(entry.prepare_resume().is_err());
    assert!(!entry.finish_closed(), "second close must not report a transition");
}

#[test]
fn prepare_resume_rejects_running_and_resets_cancel_when_interrupted() {
    let (entry, _rx) = make_entry();
    let error = entry.prepare_resume().unwrap_err();
    assert!(error.contains("still running"), "{error}");

    entry.cancel.cancel();
    entry.finish_interrupted();
    assert_eq!(entry.snapshot().status, SubagentStatus::Interrupted);
    assert!(entry.cancel.is_cancelled());

    entry.prepare_resume().unwrap();
    assert_eq!(entry.snapshot().status, SubagentStatus::Running);
    assert!(!entry.cancel.is_cancelled(), "resume must clear a stale cancellation");
}

#[test]
fn interrupt_discards_queued_messages_so_resume_result_is_not_overwritten() {
    let (entry, _rx) = make_entry();
    assert!(matches!(
        entry.decide_send("stale queued question".to_string()),
        SendDecision::Queued
    ));

    entry.cancel.cancel();
    entry.finish_interrupted();
    assert_eq!(entry.snapshot().status, SubagentStatus::Interrupted);
    assert!(
        entry.pop_pending_message().is_none(),
        "interrupt must discard messages queued before it"
    );

    entry.prepare_resume().unwrap();
    assert!(
        entry.pop_pending_message().is_none(),
        "resume must not see a pre-interrupt queue"
    );
    // Only the resume turn runs: finish_success must settle as completed
    // instead of keeping the entry running for stale queued turns (BUG-177).
    assert!(!entry.finish_success(result("resume answer", 1)));
    let snapshot = entry.snapshot();
    assert_eq!(snapshot.status, SubagentStatus::Completed);
    assert_eq!(snapshot.result_text.as_deref(), Some("resume answer"));
    assert_eq!(snapshot.turns, 1);
}

#[test]
fn failure_discards_queued_messages_before_resume() {
    let (entry, _rx) = make_entry();
    assert!(matches!(
        entry.decide_send("queued before failure".to_string()),
        SendDecision::Queued
    ));

    entry.finish_failed("provider error".to_string());
    assert_eq!(entry.snapshot().status, SubagentStatus::Failed);
    assert!(
        entry.pop_pending_message().is_none(),
        "failure must discard messages queued before it"
    );

    entry.prepare_resume().unwrap();
    assert!(!entry.finish_success(result("after failure resume", 1)));
    let snapshot = entry.snapshot();
    assert_eq!(snapshot.status, SubagentStatus::Completed);
    assert_eq!(snapshot.result_text.as_deref(), Some("after failure resume"));
}

#[test]
fn messages_queued_while_resumed_run_is_running_still_drain() {
    let (entry, _rx) = make_entry();
    entry.cancel.cancel();
    entry.finish_interrupted();
    entry.prepare_resume().unwrap();

    assert!(matches!(
        entry.decide_send("new message during resume run".to_string()),
        SendDecision::Queued
    ));
    assert!(entry.finish_success(result("resume turn", 1)));
    assert_eq!(
        entry.pop_pending_message().as_deref(),
        Some("new message during resume run")
    );
    assert!(!entry.finish_success(result("queued turn", 1)));
    assert_eq!(entry.snapshot().result_text.as_deref(), Some("queued turn"));
}
