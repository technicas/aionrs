use aion_config::subagent::SubagentConfig as SubagentSettings;

use super::*;

fn notice(id: &str, name: &str, run_seq: u64, status: NoticeStatus, excerpt: &str) -> SubagentNotice {
    SubagentNotice {
        subagent_id: id.to_string(),
        name: name.to_string(),
        run_seq,
        status,
        turns: 2,
        tokens_in: 120,
        tokens_out: 45,
        elapsed_ms: 1_250,
        excerpt: excerpt.to_string(),
    }
}

#[test]
fn single_completed_notice_message_has_required_fields_and_auto_disclaimer() {
    let notifier = SubagentNotifier::new(true, 1000);
    notifier.push(notice(
        "sa_1",
        "worker",
        1,
        NoticeStatus::Completed,
        "found three results",
    ));
    let message = notifier.drain_message().expect("notice should drain");
    assert!(message.contains("automatic"), "{message}");
    assert!(message.contains("not user request"), "{message}");
    assert!(message.contains("worker"), "{message}");
    assert!(message.contains("sa_1"), "{message}");
    assert!(message.contains("completed"), "{message}");
    assert!(message.contains("turns=2"), "{message}");
    assert!(message.contains("tokens=120 in / 45 out"), "{message}");
    assert!(message.contains("elapsed=1.2s"), "{message}");
    assert!(message.contains("result: found three results"), "{message}");
    assert!(message.contains("ListAgents"), "{message}");
    assert!(message.contains("WaitAgent"), "{message}");
}

#[test]
fn failed_notice_includes_error_excerpt() {
    let notifier = SubagentNotifier::new(true, 1000);
    notifier.push(notice("sa_2", "broken", 1, NoticeStatus::Failed, "provider timeout"));
    let message = notifier.drain_message().expect("notice should drain");
    assert!(message.contains("failed"), "{message}");
    assert!(message.contains("error: provider timeout"), "{message}");
    assert!(!message.contains("result:"), "{message}");
}

#[test]
fn multiple_notices_merge_into_one_message_in_queue_order() {
    let notifier = SubagentNotifier::new(true, 1000);
    notifier.push(notice("sa_a", "alpha", 1, NoticeStatus::Completed, "first body"));
    notifier.push(notice("sa_b", "beta", 2, NoticeStatus::Failed, "second body"));
    let message = notifier.drain_message().expect("notices should drain");
    let alpha = message.find("alpha").expect("alpha line");
    let beta = message.find("beta").expect("beta line");
    assert!(alpha < beta, "notices must keep queue order: {message}");
    assert_eq!(message.matches("[Background subagent notifications").count(), 1);
    assert!(notifier.drain_message().is_none(), "queue must be empty after drain");
}

#[test]
fn excerpt_truncated_to_configured_char_limit() {
    let notifier = SubagentNotifier::new(true, 10);
    let long = "abcdefghijklmnopqrstuvwxyz";
    let mut notice = notice("sa_3", "worker", 1, NoticeStatus::Completed, "");
    notice.excerpt = long.to_string();
    notifier.push(notice);
    let drained = notifier.drain();
    assert_eq!(drained.len(), 1);
    assert_eq!(drained[0].excerpt.chars().count(), 10, "{:?}", drained[0].excerpt);
    assert!(drained[0].excerpt.ends_with('…'), "{:?}", drained[0].excerpt);
    assert!(drained[0].excerpt.starts_with("abcdefghi"));
}

#[test]
fn queue_is_bounded_to_16_and_drops_oldest_with_counter() {
    let notifier = SubagentNotifier::new(true, 1000);
    for index in 0..20 {
        notifier.push(notice(
            &format!("sa_{index}"),
            &format!("worker-{index}"),
            1,
            NoticeStatus::Completed,
            "body",
        ));
    }
    assert_eq!(notifier.pending_len(), MAX_PENDING_NOTICES);
    assert_eq!(notifier.dropped_count(), 4);
    let message = notifier.drain_message().expect("notices should drain");
    assert!(!message.contains("sa_0"), "oldest notice must be dropped: {message}");
    assert!(!message.contains("sa_3"), "oldest notices must be dropped: {message}");
    assert!(message.contains("sa_4"), "newer notices must remain: {message}");
    assert!(message.contains("sa_19"), "{message}");
}

#[test]
fn ack_removes_queued_notice_and_suppresses_late_arrival_for_same_run_seq() {
    let notifier = SubagentNotifier::new(true, 1000);
    notifier.push(notice("sa_1", "worker", 1, NoticeStatus::Completed, "done"));
    notifier.ack("sa_1", 1);
    assert_eq!(notifier.pending_len(), 0);
    assert!(notifier.drain_message().is_none());

    // Late push for the same (id, run_seq) is suppressed; a later run is not.
    notifier.push(notice("sa_1", "worker", 1, NoticeStatus::Completed, "done"));
    assert_eq!(notifier.pending_len(), 0);
    notifier.push(notice("sa_1", "worker", 2, NoticeStatus::Completed, "second run"));
    assert_eq!(notifier.pending_len(), 1);
}

#[test]
fn ack_old_run_seq_does_not_suppress_new_run_seq() {
    let notifier = SubagentNotifier::new(true, 1000);
    notifier.ack("sa_1", 1);
    notifier.push(notice("sa_1", "worker", 1, NoticeStatus::Completed, "old"));
    notifier.push(notice("sa_1", "worker", 2, NoticeStatus::Completed, "new"));
    let drained = notifier.drain();
    assert_eq!(drained.len(), 1);
    assert_eq!(drained[0].run_seq, 2);
    assert_eq!(drained[0].excerpt, "new");
}

#[test]
fn disabled_notifier_pushes_and_drains_nothing() {
    let notifier = SubagentNotifier::new(false, 1000);
    notifier.push(notice("sa_1", "worker", 1, NoticeStatus::Completed, "done"));
    assert_eq!(notifier.pending_len(), 0);
    assert!(notifier.drain_message().is_none());
}

#[test]
fn settings_constructor_reads_notify_fields() {
    let settings = SubagentSettings {
        notify_parent: false,
        notify_excerpt_chars: 12,
        ..Default::default()
    };
    let notifier = SubagentNotifier::from_settings(&settings);
    notifier.push(notice("sa_1", "worker", 1, NoticeStatus::Completed, "done"));
    assert!(notifier.drain_message().is_none());

    let enabled = SubagentSettings {
        notify_parent: true,
        notify_excerpt_chars: 4,
        ..Default::default()
    };
    let notifier = SubagentNotifier::from_settings(&enabled);
    notifier.push(notice("sa_2", "worker", 1, NoticeStatus::Completed, "abcdefgh"));
    let drained = notifier.drain();
    assert_eq!(drained[0].excerpt.chars().count(), 4);
}

#[test]
fn message_total_size_capped_at_4kib_with_truncated_excerpts() {
    let notifier = SubagentNotifier::new(true, 1000);
    let long = "中".repeat(1000);
    for index in 0..16 {
        notifier.push(notice(
            &format!("sa_{index}"),
            &format!("worker-{index}"),
            1,
            NoticeStatus::Completed,
            &long,
        ));
    }
    let message = notifier.drain_message().expect("notices should drain");
    assert!(
        message.len() <= MAX_NOTICE_MESSAGE_BYTES,
        "message is {} bytes, cap is {MAX_NOTICE_MESSAGE_BYTES}",
        message.len()
    );
    assert!(message.contains("not user request"), "{message}");
    for index in 0..16 {
        assert!(message.contains(&format!("sa_{index}")), "missing sa_{index}");
    }
    assert!(message.contains("ListAgents"), "{message}");
}

#[test]
fn zero_excerpt_chars_omits_excerpt_line() {
    let notifier = SubagentNotifier::new(true, 0);
    notifier.push(notice(
        "sa_1",
        "worker",
        1,
        NoticeStatus::Completed,
        "should not appear",
    ));
    let message = notifier.drain_message().expect("notice should drain");
    assert!(!message.contains("should not appear"), "{message}");
    assert!(!message.contains("result:"), "{message}");
    assert!(message.contains("sa_1"), "{message}");
}

#[test]
fn empty_drain_returns_none() {
    let notifier = SubagentNotifier::new(true, 1000);
    assert!(notifier.drain().is_empty());
    assert!(notifier.drain_message().is_none());
}
