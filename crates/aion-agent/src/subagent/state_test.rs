use std::sync::Arc;
use std::sync::atomic::AtomicU64;
use std::time::Duration;

use aion_protocol::events::SubagentStatus;
use aion_types::message::{StopReason, TokenUsage};
use tokio::sync::{mpsc, watch};

use crate::cancel::CancelFlag;
use crate::engine::AgentResult;
use crate::spawner::SubAgentConfig;

use crate::output::null_sink::NullSink;

use super::super::steps::SubagentStepTracker;
use super::{SendDecision, SubagentCommand, SubagentEntry, prompt_preview};

fn make_entry() -> (Arc<SubagentEntry>, mpsc::UnboundedReceiver<SubagentCommand>) {
    let config = SubAgentConfig {
        name: "worker".to_string(),
        prompt: "line one\nline two".to_string(),
        max_turns: 5,
        max_tokens: 1024,
        system_prompt: None,
        agent_type: None,
    };
    let (cmd_tx, cmd_rx) = mpsc::unbounded_channel();
    let (updates_tx, _) = watch::channel(0u64);
    let run_seq = Arc::new(AtomicU64::new(1));
    let tracker = Arc::new(SubagentStepTracker::new(
        "sa_test0001".to_string(),
        Arc::new(NullSink),
        Arc::clone(&run_seq),
        Duration::from_millis(250),
    ));
    let entry = Arc::new(SubagentEntry::new(
        "sa_test0001".to_string(),
        0,
        &config,
        None,
        Some("call_1".to_string()),
        Arc::new(CancelFlag::new()),
        cmd_tx,
        Arc::new(updates_tx),
        Arc::new(SubagentNotifier::new(true, 1000)),
        run_seq,
        tracker,
    ));
    (entry, cmd_rx)
}

fn make_typed_entry(agent_type: Option<&str>) -> (Arc<SubagentEntry>, mpsc::UnboundedReceiver<SubagentCommand>) {
    let config = SubAgentConfig {
        name: "worker".to_string(),
        prompt: "line one\nline two".to_string(),
        max_turns: 5,
        max_tokens: 1024,
        system_prompt: None,
        agent_type: agent_type.map(str::to_string),
    };
    let (cmd_tx, cmd_rx) = mpsc::unbounded_channel();
    let (updates_tx, _) = watch::channel(0u64);
    let run_seq = Arc::new(AtomicU64::new(1));
    let tracker = Arc::new(SubagentStepTracker::new(
        "sa_typed001".to_string(),
        Arc::new(NullSink),
        Arc::clone(&run_seq),
        Duration::from_millis(250),
    ));
    let entry = Arc::new(SubagentEntry::new(
        "sa_typed001".to_string(),
        0,
        &config,
        agent_type.map(str::to_string),
        Some("call_typed".to_string()),
        Arc::new(CancelFlag::new()),
        cmd_tx,
        Arc::new(updates_tx),
        Arc::new(SubagentNotifier::new(true, 1000)),
        run_seq,
        tracker,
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
        finalization_fallback: None,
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
fn update_event_includes_agent_type_for_typed_and_fork() {
    for (input, expected) in [
        (Some("explore"), "explore"),
        (Some("fork"), "fork"),
        (Some("custom-x"), "custom-x"),
    ] {
        let (entry, _rx) = make_typed_entry(input);
        let event = entry.update_event();
        assert_eq!(event.agent_type.as_deref(), Some(expected), "input {input:?}");
    }
}

#[test]
fn update_event_defaults_none_agent_type_to_general() {
    let (entry, _rx) = make_typed_entry(None);
    assert_eq!(entry.update_event().agent_type.as_deref(), Some("general"));
}

#[test]
fn update_event_keeps_agent_type_across_terminal_and_resume() {
    let (entry, _rx) = make_typed_entry(Some("fork"));
    assert_eq!(entry.update_event().agent_type.as_deref(), Some("fork"));
    assert!(!entry.finish_success(result("done", 1)));
    let completed = entry.update_event();
    assert_eq!(completed.status, SubagentStatus::Completed);
    assert_eq!(completed.agent_type.as_deref(), Some("fork"));
    assert!(entry.finish_closed());
    let closed = entry.update_event();
    assert_eq!(closed.status, SubagentStatus::Closed);
    assert_eq!(closed.agent_type.as_deref(), Some("fork"));

    let (entry, _rx) = make_typed_entry(Some("explore"));
    entry.finish_interrupted();
    assert_eq!(entry.update_event().agent_type.as_deref(), Some("explore"));
    entry.prepare_resume().unwrap();
    assert_eq!(entry.update_event().agent_type.as_deref(), Some("explore"));
    assert!(!entry.finish_success(result("resumed", 1)));
    let resumed = entry.update_event();
    assert_eq!(resumed.status, SubagentStatus::Completed);
    assert_eq!(resumed.agent_type.as_deref(), Some("explore"));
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

// ---------------------------------------------------------------------------
// Completion notices (REQ-049 phase 2a)
// ---------------------------------------------------------------------------

use super::super::notifier::SubagentNotifier;

fn make_entry_with_notifier() -> (
    Arc<SubagentEntry>,
    mpsc::UnboundedReceiver<SubagentCommand>,
    Arc<SubagentNotifier>,
) {
    let config = SubAgentConfig {
        name: "worker".to_string(),
        prompt: "task".to_string(),
        max_turns: 5,
        max_tokens: 1024,
        system_prompt: None,
        agent_type: None,
    };
    let (cmd_tx, cmd_rx) = mpsc::unbounded_channel();
    let (updates_tx, _) = watch::channel(0u64);
    let notifier = Arc::new(SubagentNotifier::new(true, 1000));
    let run_seq = Arc::new(AtomicU64::new(1));
    let tracker = Arc::new(SubagentStepTracker::new(
        "sa_test0002".to_string(),
        Arc::new(NullSink),
        Arc::clone(&run_seq),
        Duration::from_millis(250),
    ));
    let entry = Arc::new(SubagentEntry::new(
        "sa_test0002".to_string(),
        0,
        &config,
        None,
        None,
        Arc::new(CancelFlag::new()),
        cmd_tx,
        Arc::new(updates_tx),
        Arc::clone(&notifier),
        run_seq,
        tracker,
    ));
    (entry, cmd_rx, notifier)
}

#[test]
fn subagent_excerpt_collapses_whitespace_and_truncates_to_999_plus_ellipsis() {
    assert_eq!(
        super::super::state::subagent_excerpt("  hello\n\tworld\u{0007}  "),
        Some("hello world".to_string())
    );
    assert_eq!(super::super::state::subagent_excerpt("   \n\t  "), None);
    assert_eq!(super::super::state::subagent_excerpt(""), None);

    let long = "é".repeat(1_500);
    let excerpt = super::super::state::subagent_excerpt(&long).expect("long excerpt");
    assert_eq!(excerpt.chars().count(), 1_000, "excerpt cap is 1000 chars");
    assert!(excerpt.ends_with('…'));
    assert_eq!(excerpt.chars().take(999).collect::<String>(), "é".repeat(999));
}

#[test]
fn update_event_carries_result_excerpt_on_completion() {
    let (entry, _rx, _notifier) = make_entry_with_notifier();
    let running = entry.update_event();
    assert_eq!(running.result_excerpt, None, "running omits result excerpt");
    assert_eq!(running.error_excerpt, None, "running omits error excerpt");

    assert!(!entry.finish_success(result("  final   answer\nline 2  ", 2)));
    let completed = entry.update_event();
    assert_eq!(completed.status, SubagentStatus::Completed);
    assert_eq!(completed.result_excerpt.as_deref(), Some("final answer line 2"));
    assert_eq!(completed.error_excerpt, None);

    let (entry, _rx, _notifier) = make_entry_with_notifier();
    let _ = entry.finish_success(result("   \n\t ", 1));
    let blank = entry.update_event();
    assert_eq!(blank.status, SubagentStatus::Completed);
    assert_eq!(blank.result_excerpt, None, "whitespace-only result yields no excerpt");
    assert_eq!(blank.error_excerpt, None);
}

#[test]
fn update_event_carries_error_excerpt_on_failure_and_not_on_interrupted_or_closed() {
    let (entry, _rx, _notifier) = make_entry_with_notifier();
    entry.finish_failed("  provider\n exploded  ".to_string());
    let failed = entry.update_event();
    assert_eq!(failed.status, SubagentStatus::Failed);
    assert_eq!(failed.result_excerpt, None);
    assert_eq!(failed.error_excerpt.as_deref(), Some("provider exploded"));

    let (entry, _rx, _notifier) = make_entry_with_notifier();
    entry.finish_failed("   ".to_string());
    let failed_blank = entry.update_event();
    assert_eq!(failed_blank.error_excerpt, None, "blank error yields no excerpt");

    let (entry, _rx, _notifier) = make_entry_with_notifier();
    entry.finish_interrupted();
    let interrupted = entry.update_event();
    assert_eq!(interrupted.result_excerpt, None);
    assert_eq!(interrupted.error_excerpt, None);

    let (entry, _rx, _notifier) = make_entry_with_notifier();
    assert!(entry.finish_closed());
    let closed = entry.update_event();
    assert_eq!(closed.result_excerpt, None);
    assert_eq!(closed.error_excerpt, None);
}

#[test]
fn terminal_completion_pushes_notice_with_current_run_seq() {
    let (entry, _rx, notifier) = make_entry_with_notifier();
    assert_eq!(entry.run_seq(), 1);
    assert!(!entry.finish_success(result("answered", 3)));

    let notices = notifier.drain();
    assert_eq!(notices.len(), 1);
    assert_eq!(notices[0].subagent_id, "sa_test0002");
    assert_eq!(notices[0].run_seq, 1);
    assert_eq!(notices[0].excerpt, "answered");
    assert_eq!(notices[0].turns, 3);
    assert_eq!(notices[0].tokens_in, 10);
    assert_eq!(notices[0].tokens_out, 5);
}

#[test]
fn queued_continuation_does_not_push_intermediate_notice_or_bump_run_seq() {
    let (entry, _rx, notifier) = make_entry_with_notifier();
    assert!(matches!(
        entry.decide_send("next turn".to_string()),
        SendDecision::Queued
    ));

    assert!(
        entry.finish_success(result("intermediate", 1)),
        "queued message keeps running"
    );
    assert_eq!(entry.run_seq(), 1);
    assert!(notifier.drain().is_empty(), "intermediate turn must not notify");

    assert_eq!(entry.pop_pending_message().as_deref(), Some("next turn"));
    assert!(!entry.finish_success(result("final", 1)));
    let notices = notifier.drain();
    assert_eq!(notices.len(), 1);
    assert_eq!(notices[0].run_seq, 1);
    assert_eq!(notices[0].excerpt, "final");
}

#[test]
fn failed_terminal_pushes_failed_notice_and_interrupted_or_closed_push_none() {
    let (entry, _rx, notifier) = make_entry_with_notifier();
    entry.finish_failed("provider exploded".to_string());
    let notices = notifier.drain();
    assert_eq!(notices.len(), 1);
    assert_eq!(notices[0].status, super::super::notifier::NoticeStatus::Failed);
    assert_eq!(notices[0].excerpt, "provider exploded");

    let (interrupted, _rx, notifier) = make_entry_with_notifier();
    interrupted.finish_interrupted();
    assert!(notifier.drain().is_empty(), "interrupted must not notify");

    let (closed, _rx, notifier) = make_entry_with_notifier();
    assert!(closed.finish_closed());
    assert!(notifier.drain().is_empty(), "closed must not notify");
}

#[test]
fn new_run_from_terminal_state_bumps_run_seq() {
    let (entry, _rx, notifier) = make_entry_with_notifier();
    assert!(!entry.finish_success(result("first", 1)));
    assert_eq!(entry.run_seq(), 1);
    let _ = notifier.drain();

    assert!(matches!(entry.decide_send("again".to_string()), SendDecision::Start(_)));
    assert_eq!(entry.run_seq(), 2);
    assert!(!entry.finish_success(result("second", 1)));
    let notices = notifier.drain();
    assert_eq!(notices.len(), 1);
    assert_eq!(notices[0].run_seq, 2);
    assert_eq!(notices[0].excerpt, "second");
}
