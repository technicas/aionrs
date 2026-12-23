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
    assert_eq!(message.matches("[Background task notifications").count(), 1);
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

// --- Background command terminal notifications (P5-1196) ---

use aion_protocol::events::BackgroundTaskStatus;

fn background_notice(task_id: &str, status: BackgroundTaskStatus, exit_code: Option<i32>) -> BackgroundNotice {
    BackgroundNotice {
        task_id: task_id.to_string(),
        status,
        exit_code,
        output_path: format!("C:/tmp/aionrs-bg/{task_id}.log"),
        elapsed_ms: 12_345,
    }
}

fn background_notifier() -> SubagentNotifier {
    SubagentNotifier::new(true, 1000).with_background_notifications(true)
}

#[test]
fn background_completed_notice_renders_terminal_fields_without_output_body() {
    let notifier = background_notifier();
    notifier.push_background(background_notice("b0000003", BackgroundTaskStatus::Completed, Some(0)));
    let message = notifier.drain_message().expect("notice should drain");
    assert!(message.contains("automatic notices, not user requests"), "{message}");
    assert!(message.contains("- b0000003: completed | exit=0"), "{message}");
    assert!(message.contains("output=C:/tmp/aionrs-bg/b0000003.log"), "{message}");
    assert!(message.contains("elapsed=12.3s"), "{message}");
    assert!(message.contains("BashOutput"), "{message}");
    assert!(message.contains("ListBackgroundTasks"), "{message}");
    assert!(
        !message.contains("result:"),
        "background notices carry no output body: {message}"
    );
}

#[test]
fn background_failed_and_killed_notices_render_status_and_exit() {
    let notifier = background_notifier();
    notifier.push_background(background_notice("b0000004", BackgroundTaskStatus::Failed, Some(3)));
    notifier.push_background(background_notice("b0000005", BackgroundTaskStatus::Killed, None));
    let message = notifier.drain_message().expect("notices should drain");
    assert!(message.contains("- b0000004: failed | exit=3"), "{message}");
    assert!(message.contains("- b0000005: killed | exit=-"), "{message}");
}

#[test]
fn background_ack_removes_queued_notice_and_suppresses_late_arrival() {
    let notifier = background_notifier();
    notifier.push_background(background_notice("b0000006", BackgroundTaskStatus::Completed, Some(0)));
    notifier.ack_background("b0000006");
    assert_eq!(notifier.pending_len(), 0);
    assert!(notifier.drain_message().is_none());

    notifier.push_background(background_notice("b0000006", BackgroundTaskStatus::Completed, Some(0)));
    assert_eq!(notifier.pending_len(), 0, "late push after ack must be suppressed");

    // Ack for one task must not suppress a different task.
    notifier.push_background(background_notice("b0000007", BackgroundTaskStatus::Completed, Some(0)));
    assert_eq!(notifier.pending_len(), 1);
}

#[test]
fn background_ack_before_push_suppresses_notice() {
    let notifier = background_notifier();
    notifier.ack_background("b0000008");
    notifier.push_background(background_notice("b0000008", BackgroundTaskStatus::Failed, Some(1)));
    assert_eq!(notifier.pending_len(), 0);
    assert!(notifier.drain_message().is_none());
}

#[test]
fn background_notifications_disabled_by_default_in_plain_constructor_and_toggleable() {
    let plain = SubagentNotifier::new(true, 1000);
    plain.push_background(background_notice("b0000009", BackgroundTaskStatus::Completed, Some(0)));
    assert_eq!(plain.pending_len(), 0);

    let enabled = plain.with_background_notifications(true);
    enabled.push_background(background_notice("b0000009", BackgroundTaskStatus::Completed, Some(0)));
    assert_eq!(enabled.pending_len(), 1);
}

#[test]
fn settings_reads_notify_background_tasks_independently_of_notify_parent() {
    let settings = SubagentSettings {
        notify_parent: false,
        notify_background_tasks: true,
        ..Default::default()
    };
    let notifier = SubagentNotifier::from_settings(&settings);
    notifier.push(notice("sa_1", "worker", 1, NoticeStatus::Completed, "nope"));
    notifier.push_background(background_notice("b000000a", BackgroundTaskStatus::Completed, Some(0)));
    assert_eq!(notifier.pending_len(), 1, "only the background notice is queued");

    let disabled = SubagentSettings {
        notify_parent: true,
        notify_background_tasks: false,
        ..Default::default()
    };
    let notifier = SubagentNotifier::from_settings(&disabled);
    notifier.push_background(background_notice("b000000b", BackgroundTaskStatus::Completed, Some(0)));
    assert_eq!(notifier.pending_len(), 0);
}

#[test]
fn mixed_subagent_and_background_notices_merge_in_queue_order() {
    let notifier = background_notifier();
    notifier.push(notice("sa_a", "alpha", 1, NoticeStatus::Completed, "sub body"));
    notifier.push_background(background_notice("b000000c", BackgroundTaskStatus::Completed, Some(0)));
    notifier.push(notice("sa_b", "beta", 1, NoticeStatus::Failed, "sub error"));
    let message = notifier.drain_message().expect("notices should drain");
    assert_eq!(message.matches("[Background task notifications").count(), 1);
    let alpha = message.find("alpha").expect("alpha line");
    let background = message.find("b000000c").expect("background line");
    let beta = message.find("beta").expect("beta line");
    assert!(
        alpha < background && background < beta,
        "queue order must be kept: {message}"
    );
    assert!(message.contains("result: sub body"), "{message}");
    assert!(message.contains("error: sub error"), "{message}");
}

#[test]
fn drain_returns_subagent_notices_and_keeps_background_notices_queued() {
    let notifier = background_notifier();
    notifier.push(notice("sa_only", "only", 1, NoticeStatus::Completed, "sub"));
    notifier.push_background(background_notice("b000000d", BackgroundTaskStatus::Completed, Some(0)));
    let subagents = notifier.drain();
    assert_eq!(subagents.len(), 1);
    assert_eq!(subagents[0].subagent_id, "sa_only");
    assert_eq!(notifier.pending_len(), 1, "background notice must stay queued");

    let message = notifier.drain_message().expect("background notice drains");
    assert!(message.contains("b000000d"), "{message}");
    assert!(!message.contains("sa_only"), "{message}");
}

#[test]
fn background_notices_share_queue_bound_and_drop_oldest() {
    let notifier = background_notifier();
    for index in 0..20 {
        notifier.push_background(background_notice(
            &format!("b{index:07x}"),
            BackgroundTaskStatus::Completed,
            Some(0),
        ));
    }
    assert_eq!(notifier.pending_len(), MAX_PENDING_NOTICES);
    assert_eq!(notifier.dropped_count(), 4);
    let message = notifier.drain_message().expect("notices should drain");
    assert!(!message.contains("b0000000"), "{message}");
    assert!(!message.contains("b0000003"), "{message}");
    assert!(message.contains("b0000004"), "{message}");
    assert!(message.contains("b0000013"), "{message}");
}

#[test]
fn background_notice_message_keeps_all_metadata_lines_within_cap() {
    let notifier = background_notifier();
    for index in 0..16 {
        notifier.push_background(background_notice(
            &format!("b{:07x}", index + 0x100),
            BackgroundTaskStatus::Completed,
            Some(0),
        ));
    }
    let message = notifier.drain_message().expect("notices should drain");
    assert!(
        message.len() <= MAX_NOTICE_MESSAGE_BYTES,
        "message is {} bytes, cap is {MAX_NOTICE_MESSAGE_BYTES}",
        message.len()
    );
    assert!(message.contains("automatic notices, not user requests"), "{message}");
    for index in 0..16 {
        assert!(
            message.contains(&format!("b{:07x}", index + 0x100)),
            "missing notice {index}"
        );
    }
}

#[test]
fn oversized_background_metadata_falls_back_to_capped_summary() {
    let notifier = background_notifier();
    for index in 0..16 {
        let mut background = background_notice(
            &format!("b{:07x}", index + 0x200),
            BackgroundTaskStatus::Completed,
            Some(0),
        );
        background.output_path = format!("C:/{}/task.log", "very-long-directory-name/".repeat(20));
        notifier.push_background(background);
    }
    let message = notifier.drain_message().expect("notices should drain");
    assert!(
        message.len() <= MAX_NOTICE_MESSAGE_BYTES,
        "message is {} bytes, cap is {MAX_NOTICE_MESSAGE_BYTES}",
        message.len()
    );
    assert!(message.contains("automatic notices, not user requests"), "{message}");
    assert!(message.contains("notification(s) omitted"), "{message}");
    assert!(message.contains("BashOutput"), "{message}");
}

#[test]
fn notice_footer_mentions_unified_task_entry() {
    let notifier = background_notifier();
    notifier.push_background(background_notice("b0000009", BackgroundTaskStatus::Completed, Some(0)));
    let message = notifier.drain_message().expect("notice should drain");
    assert!(message.contains("TaskOutput"), "{message}");
    assert!(message.contains("TaskStop"), "{message}");
    // Legacy tool names remain listed for compatibility.
    assert!(message.contains("BashOutput"), "{message}");
    assert!(message.contains("ListBackgroundTasks"), "{message}");
    assert!(message.contains("WaitAgent"), "{message}");
}
