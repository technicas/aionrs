use std::time::Duration;

use aion_config::config::Config;
use aion_config::subagent::SubagentConfig as SubagentSettings;
use aion_protocol::events::SubagentStatus;

use super::super::test_support::{Script, fixture, task, test_config, wait_for_requests};
use super::*;

#[tokio::test]
async fn background_spawn_runs_to_completed_and_emits_updates() {
    let fx = fixture(vec![Script::Block], test_config());
    let snapshot = fx
        .manager
        .start_background(task("worker", "summarize src/a"), Some("call_spawn".to_string()))
        .unwrap();

    assert!(snapshot.id.starts_with("sa_"), "unexpected id: {}", snapshot.id);
    assert_eq!(snapshot.id.len(), "sa_".len() + 8);
    assert_eq!(snapshot.name, "worker");
    assert_eq!(snapshot.status, SubagentStatus::Running);

    wait_for_requests(&fx.provider, 1).await;
    let running = fx.manager.list(false);
    assert_eq!(running.len(), 1);
    assert_eq!(running[0].id, snapshot.id);
    assert_eq!(running[0].status, SubagentStatus::Running);

    fx.provider.release_all();
    let done = fx
        .manager
        .wait(Some(vec![snapshot.id.clone()]), false, Duration::from_secs(5))
        .await
        .unwrap();
    assert_eq!(done.len(), 1);
    assert_eq!(done[0].status, SubagentStatus::Completed);
    assert_eq!(done[0].result_text.as_deref(), Some("working released"));
    assert_eq!(done[0].turns, 1);
    assert_eq!(done[0].input_tokens, 20);
    assert_eq!(done[0].output_tokens, 8);

    let updates = fx.sink.updates();
    let statuses: Vec<SubagentStatus> = updates.iter().map(|update| update.status).collect();
    assert_eq!(statuses, vec![SubagentStatus::Running, SubagentStatus::Completed]);
    assert_eq!(updates[0].subagent_id, snapshot.id);
    assert_eq!(updates[0].parent_call_id.as_deref(), Some("call_spawn"));
    assert_eq!(updates[0].description.as_deref(), Some("summarize src/a"));
    assert_eq!(updates[1].turns, Some(1));
    assert_eq!(updates[1].tokens_in, Some(20));
    assert_eq!(updates[1].tokens_out, Some(8));

    fx.manager.close_all_and_wait().await;
}

#[tokio::test]
async fn send_message_while_running_queues_next_turn_and_keeps_history() {
    let fx = fixture(
        vec![Script::Block, Script::Text("second reply".to_string())],
        test_config(),
    );
    let snapshot = fx.manager.start_background(task("worker", "first task"), None).unwrap();
    wait_for_requests(&fx.provider, 1).await;

    assert_eq!(
        fx.manager.send_message(&snapshot.id, "follow up").unwrap(),
        SendOutcome::Queued
    );

    fx.provider.release_all();
    let done = fx
        .manager
        .wait(Some(vec![snapshot.id.clone()]), false, Duration::from_secs(5))
        .await
        .unwrap();
    assert_eq!(done[0].status, SubagentStatus::Completed);
    assert_eq!(done[0].result_text.as_deref(), Some("second reply"));
    assert_eq!(done[0].turns, 2, "turns should accumulate across queued turns");

    let requests = fx.provider.requests();
    assert_eq!(requests.len(), 2);
    let second = requests[1].all_text();
    assert!(second.contains("first task"), "missing first prompt: {second}");
    assert!(second.contains("working released"), "missing first reply: {second}");
    assert!(second.contains("follow up"), "missing queued message: {second}");

    fx.manager.close_all_and_wait().await;
}

#[tokio::test]
async fn send_message_to_completed_starts_new_turn_with_history() {
    let fx = fixture(
        vec![
            Script::Text("first reply".to_string()),
            Script::Text("second reply".to_string()),
        ],
        test_config(),
    );
    let snapshot = fx.manager.start_background(task("worker", "do work"), None).unwrap();
    let first = fx
        .manager
        .wait(Some(vec![snapshot.id.clone()]), false, Duration::from_secs(5))
        .await
        .unwrap();
    assert_eq!(first[0].status, SubagentStatus::Completed);
    assert_eq!(first[0].result_text.as_deref(), Some("first reply"));

    assert_eq!(
        fx.manager.send_message(&snapshot.id, "another thing").unwrap(),
        SendOutcome::Resumed
    );
    let second = fx
        .manager
        .wait(Some(vec![snapshot.id.clone()]), false, Duration::from_secs(5))
        .await
        .unwrap();
    assert_eq!(second[0].status, SubagentStatus::Completed);
    assert_eq!(second[0].result_text.as_deref(), Some("second reply"));
    assert_eq!(second[0].turns, 2);

    let requests = fx.provider.requests();
    assert_eq!(requests.len(), 2);
    let text = requests[1].all_text();
    assert!(text.contains("do work"), "missing original prompt: {text}");
    assert!(text.contains("first reply"), "missing prior assistant reply: {text}");
    assert!(text.contains("another thing"), "missing new message: {text}");

    fx.manager.close_all_and_wait().await;
}

#[tokio::test]
async fn send_and_resume_reject_closed_unknown_and_invalid_messages() {
    let fx = fixture(vec![], test_config());
    let error = fx.manager.send_message("sa_missing", "hi").unwrap_err();
    assert!(error.contains("Unknown subagent"), "{error}");

    let snapshot = fx.manager.start_background(task("worker", "p"), None).unwrap();
    fx.manager.close(&snapshot.id).await.unwrap();

    let error = fx.manager.send_message(&snapshot.id, "hi").unwrap_err();
    assert!(error.contains("closed"), "{error}");
    let error = fx.manager.resume(&snapshot.id, None).unwrap_err();
    assert!(error.contains("closed"), "{error}");

    let other = fx.manager.start_background(task("worker2", "p"), None).unwrap();
    let error = fx.manager.send_message(&other.id, "   ").unwrap_err();
    assert!(error.contains("must not be empty"), "{error}");
    let oversized = "x".repeat(MAX_MESSAGE_BYTES + 1);
    let error = fx.manager.send_message(&other.id, &oversized).unwrap_err();
    assert!(error.contains("exceeds"), "{error}");

    fx.manager.close_all_and_wait().await;
}

#[tokio::test]
async fn interrupt_stops_running_agent_and_resume_continues() {
    let fx = fixture(
        vec![Script::Block, Script::Text("resumed reply".to_string())],
        test_config(),
    );
    let snapshot = fx.manager.start_background(task("worker", "long task"), None).unwrap();
    wait_for_requests(&fx.provider, 1).await;

    let error = fx.manager.resume(&snapshot.id, Some("nudge")).unwrap_err();
    assert!(error.contains("still running"), "{error}");

    assert_eq!(
        fx.manager.interrupt(&snapshot.id).await.unwrap(),
        InterruptOutcome::Interrupted
    );
    let listed = fx.manager.list(false);
    assert_eq!(listed[0].status, SubagentStatus::Interrupted);
    assert!(listed[0].result_text.is_none());

    assert_eq!(
        fx.manager.interrupt(&snapshot.id).await.unwrap(),
        InterruptOutcome::Was(SubagentStatus::Interrupted)
    );

    assert_eq!(fx.manager.resume(&snapshot.id, None).unwrap(), ResumeOutcome::Resumed);
    let done = fx
        .manager
        .wait(Some(vec![snapshot.id.clone()]), false, Duration::from_secs(5))
        .await
        .unwrap();
    assert_eq!(done[0].status, SubagentStatus::Completed);
    assert_eq!(done[0].result_text.as_deref(), Some("resumed reply"));

    let requests = fx.provider.requests();
    assert_eq!(requests.len(), 2);
    let second = requests[1].all_text();
    assert!(second.contains("long task"), "missing original prompt: {second}");
    assert!(
        second.contains(DEFAULT_RESUME_PROMPT),
        "default resume prompt missing: {second}"
    );

    fx.manager.close_all_and_wait().await;
}

#[tokio::test]
async fn close_is_idempotent_and_releases_parallel_slot() {
    let mut config = test_config();
    config.subagent = SubagentSettings {
        max_parallel: 1,
        max_total: 2,
        ..SubagentSettings::default()
    };
    let fx = fixture(vec![Script::Block, Script::Block], config);

    let first = fx.manager.start_background(task("one", "p1"), None).unwrap();
    wait_for_requests(&fx.provider, 1).await;
    let error = fx.manager.start_background(task("two", "p2"), None).unwrap_err();
    assert_eq!(error, "Too many sub-agents: 2 (max 1)");

    let close = fx.manager.close(&first.id).await.unwrap();
    assert_eq!(
        close,
        CloseOutcome::Closed {
            prior: SubagentStatus::Running
        }
    );
    assert_eq!(fx.manager.list(false).len(), 0);
    let all = fx.manager.list(true);
    assert_eq!(all.len(), 1);
    assert_eq!(all[0].status, SubagentStatus::Closed);
    assert!(all[0].result_text.is_none());

    assert_eq!(fx.manager.close(&first.id).await.unwrap(), CloseOutcome::AlreadyClosed);

    let second = fx.manager.start_background(task("two", "p2"), None).unwrap();
    assert_eq!(second.status, SubagentStatus::Running);
    fx.manager.close_all_and_wait().await;

    let all = fx.manager.list(true);
    assert!(all.iter().all(|snapshot| snapshot.status == SubagentStatus::Closed));
    assert_eq!(fx.manager.running_count(), 0);
    assert_eq!(fx.manager.retained_count(), 0);
}

#[tokio::test]
async fn max_total_rejects_new_agents_until_one_is_closed() {
    let mut config = test_config();
    config.subagent = SubagentSettings {
        max_parallel: 5,
        max_total: 2,
        ..SubagentSettings::default()
    };
    let provider = std::sync::Arc::new(super::super::test_support::ScriptedProvider::always_text("ok"));
    let workspace = tempfile::tempdir().unwrap();
    let sink = std::sync::Arc::new(super::super::test_support::RecordingSink::default());
    let spawner = std::sync::Arc::new(crate::spawner::AgentSpawner::new(
        provider,
        config,
        workspace.path().to_path_buf(),
        crate::tool_policy::ToolPolicy::Unrestricted,
    ));
    let manager = SubagentManager::new(spawner, sink);

    let first = manager.start_background(task("one", "p1"), None).unwrap();
    let second = manager.start_background(task("two", "p2"), None).unwrap();
    manager
        .wait(
            Some(vec![first.id.clone(), second.id.clone()]),
            false,
            Duration::from_secs(5),
        )
        .await
        .unwrap();

    let error = manager.start_background(task("three", "p3"), None).unwrap_err();
    assert!(
        error.contains("Too many retained sub-agents: 3 (max_total 2)"),
        "{error}"
    );
    assert_eq!(manager.list(false).len(), 2);

    manager.close(&first.id).await.unwrap();
    let third = manager.start_background(task("three", "p3"), None).unwrap();
    let done = manager
        .wait(Some(vec![third.id.clone()]), false, Duration::from_secs(5))
        .await
        .unwrap();
    assert_eq!(done[0].status, SubagentStatus::Completed);
    manager.close_all_and_wait().await;
}

#[tokio::test]
async fn provider_error_marks_failed_and_send_message_can_retry() {
    let fx = fixture(
        vec![Script::Error("boom".to_string()), Script::Text("recovered".to_string())],
        test_config(),
    );
    let snapshot = fx
        .manager
        .start_background(task("worker", "fail please"), None)
        .unwrap();
    let failed = fx
        .manager
        .wait(Some(vec![snapshot.id.clone()]), false, Duration::from_secs(5))
        .await
        .unwrap();
    assert_eq!(failed[0].status, SubagentStatus::Failed);
    assert!(failed[0].result_text.is_none());
    assert!(
        failed[0].error.as_deref().unwrap_or("").contains("boom"),
        "unexpected error: {:?}",
        failed[0].error
    );

    assert_eq!(
        fx.manager.send_message(&snapshot.id, "try again").unwrap(),
        SendOutcome::Resumed
    );
    let done = fx
        .manager
        .wait(Some(vec![snapshot.id.clone()]), false, Duration::from_secs(5))
        .await
        .unwrap();
    assert_eq!(done[0].status, SubagentStatus::Completed);
    assert_eq!(done[0].result_text.as_deref(), Some("recovered"));
    assert!(done[0].error.is_none());

    fx.manager.close_all_and_wait().await;
}

#[tokio::test]
async fn wait_validates_targets_and_times_out_with_current_state() {
    let fx = fixture(vec![Script::Block], test_config());

    let error = fx
        .manager
        .wait(Some(vec!["missing".to_string()]), false, Duration::from_millis(0))
        .await
        .unwrap_err();
    assert!(error.contains("Unknown subagent"), "{error}");
    let error = fx
        .manager
        .wait(Some(Vec::new()), false, Duration::from_millis(0))
        .await
        .unwrap_err();
    assert!(error.contains("must not be empty"), "{error}");
    assert!(
        fx.manager
            .wait(None, false, Duration::from_millis(0))
            .await
            .unwrap()
            .is_empty()
    );

    let snapshot = fx.manager.start_background(task("worker", "wait"), None).unwrap();
    wait_for_requests(&fx.provider, 1).await;

    let error = fx
        .manager
        .wait(Some(vec![snapshot.id.clone()]), true, Duration::from_millis(0))
        .await
        .unwrap_err();
    assert!(error.contains("either 'ids' or 'all'"), "{error}");

    let timed = fx.manager.wait(None, false, Duration::from_millis(30)).await.unwrap();
    assert_eq!(timed.len(), 1);
    assert_eq!(timed[0].status, SubagentStatus::Running);

    fx.provider.release_all();
    let done = fx.manager.wait(None, true, Duration::from_secs(5)).await.unwrap();
    assert_eq!(done.len(), 1);
    assert_eq!(done[0].status, SubagentStatus::Completed);

    fx.manager.close_all_and_wait().await;
}

#[tokio::test]
async fn batch_start_validates_limits_before_creating_entries() {
    let mut config = test_config();
    config.subagent = SubagentSettings {
        max_parallel: 2,
        ..SubagentSettings::default()
    };
    let fx = fixture(vec![Script::Block, Script::Block], config);

    let error = fx
        .manager
        .start_background_batch(vec![task("a", "p"), task("b", "p"), task("c", "p")], None)
        .unwrap_err();
    assert_eq!(error, "Too many sub-agents: 3 (max 2)");
    assert!(fx.manager.list(true).is_empty(), "failed batch must not create entries");

    let started = fx
        .manager
        .start_background_batch(vec![task("a", "p"), task("b", "p")], None)
        .unwrap();
    assert_eq!(started.len(), 2);
    wait_for_requests(&fx.provider, 2).await;

    let error = fx.manager.start_background(task("c", "p"), None).unwrap_err();
    assert_eq!(error, "Too many sub-agents: 3 (max 2)");

    fx.manager.close_all_and_wait().await;
}

#[tokio::test]
async fn task_limits_are_validated_against_config() {
    let mut config = test_config();
    config.subagent = SubagentSettings {
        max_turns: 10,
        max_output_tokens: 512,
        ..SubagentSettings::default()
    };
    let fx = fixture(vec![], config);

    let mut bad_turns = task("a", "p");
    bad_turns.max_turns = 11;
    let error = fx.manager.start_background(bad_turns, None).unwrap_err();
    assert!(error.contains("max_turns for 'a' must be between 1 and 10"), "{error}");

    let mut too_few_tokens = task("a", "p");
    too_few_tokens.max_tokens = 255;
    let error = fx.manager.start_background(too_few_tokens, None).unwrap_err();
    assert!(
        error.contains("max_output_tokens for 'a' must be between 256 and 512"),
        "{error}"
    );

    let mut too_many_tokens = task("a", "p");
    too_many_tokens.max_tokens = 513;
    let error = fx.manager.start_background(too_many_tokens, None).unwrap_err();
    assert!(
        error.contains("max_output_tokens for 'a' must be between 256 and 512"),
        "{error}"
    );

    let mut ok = task("a", "p");
    ok.max_turns = 10;
    ok.max_tokens = 512;
    let snapshot = fx.manager.start_background(ok, None).unwrap();
    assert_eq!(snapshot.status, SubagentStatus::Running);
    fx.manager.close_all_and_wait().await;
}

#[test]
fn limits_are_clamped_when_config_is_out_of_range() {
    let mut config: Config = test_config();
    config.subagent = SubagentSettings {
        max_parallel: 0,
        max_turns: 5000,
        max_output_tokens: 1,
        max_total: 0,
        ..Default::default()
    };
    let fx = fixture(vec![], config);
    let limits = fx.manager.limits();
    assert_eq!(limits.max_parallel, 1);
    assert_eq!(limits.max_turns, 1000);
    assert_eq!(limits.max_output_tokens, 256);
    assert_eq!(limits.max_total, 1);
}

#[tokio::test]
async fn close_all_and_wait_stops_running_drivers_and_emits_closed() {
    let fx = fixture(vec![Script::Block], test_config());
    let snapshot = fx.manager.start_background(task("worker", "long"), None).unwrap();
    wait_for_requests(&fx.provider, 1).await;

    fx.manager.close_all_and_wait().await;

    let all = fx.manager.list(true);
    assert_eq!(all.len(), 1);
    assert_eq!(all[0].status, SubagentStatus::Closed);
    assert!(all[0].result_text.is_none());
    let updates = fx.sink.updates();
    assert!(
        updates
            .iter()
            .any(|update| update.subagent_id == snapshot.id && update.status == SubagentStatus::Closed),
        "closed update missing: {updates:?}"
    );
    assert_eq!(fx.manager.running_count(), 0);
    assert_eq!(fx.manager.retained_count(), 0);
}

#[tokio::test]
async fn close_all_interrupts_running_long_tool_and_terminates_process_tree() {
    use aion_config::shell::{ShellKind, default_shell};

    let marker_dir = tempfile::tempdir().unwrap();
    let started_marker = marker_dir.path().join("tool-started.txt");
    let finished_marker = marker_dir.path().join("tool-finished.txt");
    let started = started_marker.display();
    let finished = finished_marker.display();
    // The command starts a shell child that sleeps and then writes the finish
    // marker — mirroring the real bug (`pwsh -> powershell Start-Sleep`), so
    // killing only the direct child is not enough.
    let cmd = match default_shell().kind {
        ShellKind::PowerShell | ShellKind::Cmd => format!(
            "Set-Content -Path '{started}' -Value started; powershell -NoProfile -Command \"Start-Sleep -Seconds 3; Set-Content -Path '{finished}' -Value done\""
        ),
        _ => format!("touch '{started}'; sh -c \"sleep 3; touch '{finished}'\""),
    };

    let fx = fixture(
        vec![
            Script::ToolUse {
                id: "call_long".into(),
                name: "ExecCommand".into(),
                input: serde_json::json!({ "cmd": cmd, "timeout": 60_000 }),
            },
            Script::Text("done after tool".into()),
        ],
        test_config(),
    );
    let snapshot = fx
        .manager
        .start_background(task("worker", "run long tool"), None)
        .unwrap();

    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    while !started_marker.exists() {
        assert!(
            std::time::Instant::now() < deadline,
            "ExecCommand tool never started; marker {} missing",
            started_marker.display()
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    let close_started = std::time::Instant::now();
    fx.manager.close_all_and_wait().await;
    let elapsed = close_started.elapsed();
    // Generous bound for parallel test load; without the fix the call waits
    // for the child's 3s sleep (measured 3.3s before the fix).
    assert!(
        elapsed < Duration::from_millis(2500),
        "close_all_and_wait must interrupt the in-flight tool promptly, took {elapsed:?}"
    );

    let all = fx.manager.list(true);
    assert_eq!(all.len(), 1);
    assert_eq!(all[0].status, SubagentStatus::Closed);
    let updates = fx.sink.updates();
    assert!(
        updates
            .iter()
            .any(|update| update.subagent_id == snapshot.id && update.status == SubagentStatus::Closed),
        "closed update missing: {updates:?}"
    );

    // If the grandchild survived the cancellation it writes the finish marker
    // once its 3s sleep elapses.
    tokio::time::sleep(Duration::from_millis(3500)).await;
    assert!(
        !finished_marker.exists(),
        "the cancelled ExecCommand process tree must not keep running ({} exists)",
        finished_marker.display()
    );
}

#[tokio::test]
async fn background_subagent_emits_start_and_stop_hooks_with_env() {
    use aion_config::hooks::{HookDef, HooksConfig};
    use aion_config::shell::{ShellKind, default_shell};

    fn env_pair_marker(path: &std::path::Path, first: &str, second: &str) -> String {
        let p = path.display();
        match default_shell().kind {
            ShellKind::PowerShell => format!("Set-Content -Path '{p}' -Value \"$env:{first} $env:{second}\""),
            ShellKind::Cmd => format!("echo %{first}% %{second}%>\"{p}\""),
            _ => format!("printf '%s %s' \"${first}\" \"${second}\" > '{p}'"),
        }
    }

    fn hook(name: &str, command: &str) -> HookDef {
        HookDef {
            name: name.to_string(),
            tool_match: vec![],
            file_match: vec![],
            matcher: None,
            command: command.to_string(),
            timeout_ms: 5_000,
        }
    }

    async fn wait_marker(path: &std::path::Path) -> String {
        for _ in 0..2000 {
            // Set-Content creates the file before writing its value; skip
            // empty reads so a partially written marker is not returned.
            if let Ok(text) = std::fs::read_to_string(path) {
                let trimmed = text.trim().to_string();
                if !trimmed.is_empty() {
                    return trimmed;
                }
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        panic!("marker {} was not written", path.display());
    }

    let dir = tempfile::tempdir().unwrap();
    let start_marker = dir.path().join("subagent-start.txt");
    let stop_marker = dir.path().join("subagent-stop.txt");
    let mut config = test_config();
    config.hooks = HooksConfig {
        subagent_start: vec![hook(
            "start",
            &env_pair_marker(&start_marker, "SUBAGENT_NAME", "SUBAGENT_MODE"),
        )],
        subagent_stop: vec![hook(
            "stop",
            &env_pair_marker(&stop_marker, "SUBAGENT_STATUS", "SUBAGENT_TURNS"),
        )],
        ..Default::default()
    };
    let fx = fixture(vec![Script::Text("done".to_string())], config);

    let snapshot = fx.manager.start_background(task("worker", "do it"), None).unwrap();
    // Two shell hooks (start + stop) can take several seconds on a loaded
    // Windows host; wait() returns as soon as the run completes.
    let done = fx
        .manager
        .wait(Some(vec![snapshot.id.clone()]), false, Duration::from_secs(10))
        .await
        .unwrap();
    assert_eq!(done[0].status, SubagentStatus::Completed);

    assert_eq!(wait_marker(&start_marker).await, "worker background");
    assert_eq!(wait_marker(&stop_marker).await, "completed 1");
}

#[tokio::test]
async fn interrupt_discards_queued_messages_so_resume_runs_only_resume_message() {
    let fx = fixture(
        vec![Script::Block, Script::Text("resumed ok".to_string())],
        test_config(),
    );
    let snapshot = fx.manager.start_background(task("worker", "long task"), None).unwrap();
    wait_for_requests(&fx.provider, 1).await;

    assert_eq!(
        fx.manager.send_message(&snapshot.id, "stale queued question").unwrap(),
        SendOutcome::Queued
    );
    assert_eq!(
        fx.manager.interrupt(&snapshot.id).await.unwrap(),
        InterruptOutcome::Interrupted
    );

    assert_eq!(
        fx.manager
            .resume(&snapshot.id, Some("continue, answer ok only"))
            .unwrap(),
        ResumeOutcome::Resumed
    );
    let done = fx
        .manager
        .wait(Some(vec![snapshot.id.clone()]), false, Duration::from_secs(5))
        .await
        .unwrap();
    assert_eq!(done[0].status, SubagentStatus::Completed);
    assert_eq!(done[0].result_text.as_deref(), Some("resumed ok"));

    let requests = fx.provider.requests();
    assert_eq!(
        requests.len(),
        2,
        "stale queued message must not start an extra turn after resume"
    );
    let second = requests[1].all_text();
    assert!(
        second.contains("continue, answer ok only"),
        "missing resume message: {second}"
    );
    assert!(
        !second.contains("stale queued question"),
        "stale queued message leaked into the resume run: {second}"
    );

    fx.manager.close_all_and_wait().await;
}

// ---------------------------------------------------------------------------
// Completion notifications (REQ-049 phase 2a)
// ---------------------------------------------------------------------------

async fn wait_for_notice_count(notifier: &super::super::notifier::SubagentNotifier, expected: usize) {
    for _ in 0..400 {
        if notifier.pending_len() >= expected {
            return;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    panic!(
        "expected at least {expected} queued notice(s), got {}",
        notifier.pending_len()
    );
}

async fn wait_for_entry_status(manager: &SubagentManager, id: &str, status: SubagentStatus) {
    for _ in 0..400 {
        if manager.get_entry(id).expect("entry").status() == status {
            return;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    panic!("entry {id} never reached {status}");
}

#[tokio::test]
async fn completed_subagent_queues_notice_with_result_and_metadata() {
    let fx = fixture(vec![Script::Text("the result payload".to_string())], test_config());
    let snapshot = fx
        .manager
        .start_background(task("worker", "do work"), Some("call_spawn".to_string()))
        .unwrap();
    wait_for_notice_count(&fx.notifier, 1).await;

    let message = fx.notifier.drain_message().expect("completion notice");
    assert!(message.contains("worker"), "{message}");
    assert!(message.contains(&snapshot.id), "{message}");
    assert!(message.contains("completed"), "{message}");
    assert!(message.contains("turns=1"), "{message}");
    assert!(message.contains("tokens=10 in / 5 out"), "{message}");
    assert!(message.contains("result: the result payload"), "{message}");
    assert!(message.contains("automatic notices, not user requests"), "{message}");

    fx.manager.close_all_and_wait().await;
}

#[tokio::test]
async fn failed_subagent_queues_failed_notice_with_error_excerpt() {
    let fx = fixture(vec![Script::Error("upstream boom".to_string())], test_config());
    let snapshot = fx.manager.start_background(task("worker", "do work"), None).unwrap();
    wait_for_notice_count(&fx.notifier, 1).await;

    let message = fx.notifier.drain_message().expect("failure notice");
    assert!(message.contains("worker"), "{message}");
    assert!(message.contains(&snapshot.id), "{message}");
    assert!(message.contains("failed"), "{message}");
    assert!(message.contains("error:"), "{message}");
    assert!(message.contains("upstream boom"), "{message}");

    fx.manager.close_all_and_wait().await;
}

#[tokio::test]
async fn wait_acks_completed_notice_so_it_is_not_delivered_twice() {
    let fx = fixture(vec![Script::Text("done".to_string())], test_config());
    let snapshot = fx.manager.start_background(task("worker", "do work"), None).unwrap();
    let done = fx
        .manager
        .wait(Some(vec![snapshot.id.clone()]), false, Duration::from_secs(5))
        .await
        .unwrap();
    assert_eq!(done[0].status, SubagentStatus::Completed);

    assert_eq!(fx.notifier.pending_len(), 0, "WaitAgent must ack the terminal run");
    assert!(fx.notifier.drain_message().is_none());
    fx.manager.close_all_and_wait().await;
}

#[tokio::test]
async fn list_acks_terminal_notice() {
    let fx = fixture(vec![Script::Text("done".to_string())], test_config());
    let snapshot = fx.manager.start_background(task("worker", "do work"), None).unwrap();
    wait_for_entry_status(&fx.manager, &snapshot.id, SubagentStatus::Completed).await;
    wait_for_notice_count(&fx.notifier, 1).await;

    let listed = fx.manager.list(false);
    assert_eq!(listed[0].status, SubagentStatus::Completed);
    assert_eq!(fx.notifier.pending_len(), 0, "ListAgents must ack terminal entries");
    assert!(fx.notifier.drain_message().is_none());
    fx.manager.close_all_and_wait().await;
}

#[tokio::test]
async fn interrupted_run_does_not_notify_and_resumed_run_gets_new_run_seq() {
    let fx = fixture(
        vec![Script::Block, Script::Text("after resume".to_string())],
        test_config(),
    );
    let snapshot = fx.manager.start_background(task("worker", "long task"), None).unwrap();
    wait_for_requests(&fx.provider, 1).await;
    assert_eq!(
        fx.manager.interrupt(&snapshot.id).await.unwrap(),
        InterruptOutcome::Interrupted
    );
    assert_eq!(fx.notifier.pending_len(), 0, "interrupted runs must not notify");
    assert!(fx.notifier.drain_message().is_none());

    assert_eq!(
        fx.manager.resume(&snapshot.id, Some("continue")).unwrap(),
        ResumeOutcome::Resumed
    );
    wait_for_notice_count(&fx.notifier, 1).await;
    let notices = fx.notifier.drain();
    assert_eq!(notices.len(), 1);
    assert_eq!(notices[0].run_seq, 2, "resumed run must use a new run_seq");
    assert_eq!(notices[0].excerpt, "after resume");

    fx.manager.close_all_and_wait().await;
}

#[tokio::test]
async fn close_acks_queued_completion_notice() {
    let fx = fixture(vec![Script::Text("done".to_string())], test_config());
    let snapshot = fx.manager.start_background(task("worker", "do work"), None).unwrap();
    wait_for_entry_status(&fx.manager, &snapshot.id, SubagentStatus::Completed).await;
    wait_for_notice_count(&fx.notifier, 1).await;

    fx.manager.close(&snapshot.id).await.unwrap();
    assert_eq!(fx.notifier.pending_len(), 0, "CloseAgent must ack the observed run");
    assert!(fx.notifier.drain_message().is_none());
}

#[tokio::test]
async fn send_message_to_completed_starts_new_run_and_drops_stale_notice() {
    let fx = fixture(
        vec![
            Script::Text("first answer".to_string()),
            Script::Text("second answer".to_string()),
        ],
        test_config(),
    );
    let snapshot = fx.manager.start_background(task("worker", "do work"), None).unwrap();
    wait_for_entry_status(&fx.manager, &snapshot.id, SubagentStatus::Completed).await;
    wait_for_notice_count(&fx.notifier, 1).await;

    assert_eq!(
        fx.manager.send_message(&snapshot.id, "one more").unwrap(),
        SendOutcome::Resumed
    );
    assert_eq!(fx.notifier.pending_len(), 0, "starting a new run acks the old run");
    wait_for_notice_count(&fx.notifier, 1).await;
    let notices = fx.notifier.drain();
    assert_eq!(notices.len(), 1, "only the new run may notify");
    assert_eq!(notices[0].run_seq, 2);
    assert_eq!(notices[0].excerpt, "second answer");

    fx.manager.close_all_and_wait().await;
}

#[tokio::test]
async fn notify_parent_false_suppresses_notices() {
    let mut config = test_config();
    config.subagent.notify_parent = false;
    let fx = fixture(vec![Script::Text("done".to_string())], config);
    let snapshot = fx.manager.start_background(task("worker", "do work"), None).unwrap();
    wait_for_entry_status(&fx.manager, &snapshot.id, SubagentStatus::Completed).await;
    tokio::time::sleep(Duration::from_millis(30)).await;

    assert_eq!(fx.notifier.pending_len(), 0);
    assert!(fx.notifier.drain_message().is_none());
    fx.manager.close_all_and_wait().await;
}

#[tokio::test]
async fn close_all_and_interrupt_leave_no_queued_notices() {
    let fx = fixture(vec![Script::Block], test_config());
    let snapshot = fx.manager.start_background(task("worker", "long task"), None).unwrap();
    wait_for_requests(&fx.provider, 1).await;
    fx.manager.close_all_and_wait().await;
    assert_eq!(fx.notifier.pending_len(), 0);
    assert!(fx.notifier.drain_message().is_none());

    let fx = fixture(vec![Script::Block], test_config());
    let snapshot2 = fx
        .manager
        .start_background(task("worker-2", "long task"), None)
        .unwrap();
    wait_for_requests(&fx.provider, 1).await;
    assert_eq!(
        fx.manager.interrupt(&snapshot2.id).await.unwrap(),
        InterruptOutcome::Interrupted
    );
    assert!(fx.notifier.drain_message().is_none());
    let _ = snapshot;
    fx.manager.close_all_and_wait().await;
}

// ---------------------------------------------------------------------------
// Lightweight step events (REQ-049 phase 2b)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn background_subagent_emits_step_events_without_payloads() {
    use aion_protocol::events::StepStatus;
    use serde_json::json;

    let fx = fixture(
        vec![
            Script::ToolUse {
                id: "call_glob_1".to_string(),
                name: "Glob".to_string(),
                input: json!({"pattern": "*.secret_pattern"}),
            },
            Script::Text("all done".to_string()),
        ],
        test_config(),
    );
    let snapshot = fx
        .manager
        .start_background(task("worker", "explore src"), None)
        .unwrap();
    let done = fx
        .manager
        .wait(Some(vec![snapshot.id.clone()]), false, Duration::from_secs(5))
        .await
        .unwrap();
    assert_eq!(done[0].status, SubagentStatus::Completed);

    let steps = fx.sink.steps();
    assert_eq!(steps.len(), 1, "expected one tool step event: {steps:?}");
    let step = &steps[0];
    assert_eq!(step.subagent_id, snapshot.id);
    assert_eq!(step.run_seq, 1);
    assert_eq!(step.step_index, 1);
    assert_eq!(step.call_id, "call_glob_1");
    assert_eq!(step.tool_name, "Glob");
    assert_eq!(step.status, StepStatus::Done);
    assert!(step.elapsed_ms.is_some(), "completed step carries elapsed_ms");
    let debug = format!("{step:?}");
    for forbidden in ["*.secret_pattern", "all done", "explore src", "pattern"] {
        assert!(
            !debug.contains(forbidden),
            "step event must not carry payload {forbidden}: {debug}"
        );
    }

    let updates = fx.sink.updates();
    let last = updates.last().expect("terminal update");
    assert_eq!(last.steps_total, Some(1), "terminal update reports steps_total");

    fx.manager.close_all_and_wait().await;
}

#[tokio::test]
async fn background_subagent_step_cap_emits_30_and_tracks_steps_total() {
    use aion_protocol::events::StepStatus;
    use serde_json::json;

    let mut config = task("worker", "many steps");
    config.max_turns = 40;
    let mut scripts: Vec<Script> = (0..31)
        .map(|index| Script::ToolUse {
            id: format!("call_{index}"),
            name: "Glob".to_string(),
            input: json!({"pattern": "*.none"}),
        })
        .collect();
    scripts.push(Script::Text("finished".to_string()));
    let fx = fixture(scripts, test_config());
    let snapshot = fx.manager.start_background(config, None).unwrap();
    let done = fx
        .manager
        .wait(Some(vec![snapshot.id.clone()]), false, Duration::from_secs(5))
        .await
        .unwrap();
    assert_eq!(done[0].status, SubagentStatus::Completed);

    let steps = fx.sink.steps();
    let unique: std::collections::BTreeSet<u32> = steps.iter().map(|step| step.step_index).collect();
    assert_eq!(
        unique.into_iter().collect::<Vec<_>>(),
        (1..=30).collect::<Vec<_>>(),
        "only step indexes 1..=30 may be emitted: {steps:?}"
    );
    assert!(
        steps.iter().all(|step| step.status != StepStatus::Running),
        "all emitted steps for fast tools should be settled: {steps:?}"
    );
    assert!(
        !steps.iter().any(|step| step.call_id == "call_30"),
        "31st step must not emit an event"
    );

    let updates = fx.sink.updates();
    let last = updates.last().expect("terminal update");
    assert_eq!(last.status, SubagentStatus::Completed);
    assert_eq!(last.steps_total, Some(31), "steps_total counts all 31 steps");

    fx.manager.close_all_and_wait().await;
}

#[tokio::test]
async fn resumed_subagent_uses_new_run_seq_and_continues_step_index() {
    use aion_protocol::events::StepStatus;
    use serde_json::json;

    let fx = fixture(
        vec![
            Script::ToolUse {
                id: "call_first".to_string(),
                name: "Glob".to_string(),
                input: json!({"pattern": "*.a"}),
            },
            Script::Text("first done".to_string()),
            Script::ToolUse {
                id: "call_second".to_string(),
                name: "Grep".to_string(),
                input: json!({"pattern": "needle"}),
            },
            Script::Text("second done".to_string()),
        ],
        test_config(),
    );
    let snapshot = fx.manager.start_background(task("worker", "first task"), None).unwrap();
    let first = fx
        .manager
        .wait(Some(vec![snapshot.id.clone()]), false, Duration::from_secs(5))
        .await
        .unwrap();
    assert_eq!(first[0].status, SubagentStatus::Completed);

    assert_eq!(
        fx.manager.send_message(&snapshot.id, "continue").unwrap(),
        SendOutcome::Resumed
    );
    let second = fx
        .manager
        .wait(Some(vec![snapshot.id.clone()]), false, Duration::from_secs(5))
        .await
        .unwrap();
    assert_eq!(second[0].status, SubagentStatus::Completed);

    let steps = fx.sink.steps();
    assert_eq!(steps.len(), 2, "{steps:?}");
    assert_eq!(steps[0].call_id, "call_first");
    assert_eq!(steps[0].run_seq, 1);
    assert_eq!(steps[0].step_index, 1);
    assert_eq!(steps[0].status, StepStatus::Done);
    assert_eq!(steps[1].call_id, "call_second");
    assert_eq!(steps[1].run_seq, 2, "resumed run increments run_seq");
    assert_eq!(steps[1].step_index, 2, "step_index continues across runs");
    assert_eq!(steps[1].status, StepStatus::Done);

    let updates = fx.sink.updates();
    assert_eq!(updates.last().unwrap().steps_total, Some(2));
    fx.manager.close_all_and_wait().await;
}

#[tokio::test]
async fn running_subagent_flushes_batched_step_event_before_terminal() {
    use aion_protocol::events::StepStatus;
    use serde_json::json;

    let fx = fixture(
        vec![
            Script::ToolUse {
                id: "call_running".to_string(),
                name: "Glob".to_string(),
                input: json!({"pattern": "*.x"}),
            },
            Script::Block,
        ],
        test_config(),
    );
    let snapshot = fx.manager.start_background(task("worker", "long task"), None).unwrap();
    wait_for_requests(&fx.provider, 2).await;

    for _ in 0..200 {
        if !fx.sink.steps().is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    let steps = fx.sink.steps();
    assert_eq!(
        steps.len(),
        1,
        "batched step must flush while sub-agent is running: {steps:?}"
    );
    assert_eq!(steps[0].status, StepStatus::Done);
    assert_eq!(
        fx.manager.get_entry(&snapshot.id).expect("entry").status(),
        SubagentStatus::Running,
        "step event must be emitted before the terminal update"
    );

    fx.provider.release_all();
    let done = fx
        .manager
        .wait(Some(vec![snapshot.id.clone()]), false, Duration::from_secs(5))
        .await
        .unwrap();
    assert_eq!(done[0].status, SubagentStatus::Completed);
    fx.manager.close_all_and_wait().await;
}

#[tokio::test]
async fn foreground_spawn_does_not_emit_step_events() {
    use serde_json::json;

    let fx = fixture(
        vec![
            Script::ToolUse {
                id: "call_fg".to_string(),
                name: "Glob".to_string(),
                input: json!({"pattern": "*.fg"}),
            },
            Script::Text("foreground done".to_string()),
        ],
        test_config(),
    );
    let result = fx.spawner.spawn_one(task("fg", "foreground task")).await;
    assert!(!result.is_error, "foreground spawn should succeed: {}", result.text);
    assert!(
        fx.sink.steps().is_empty(),
        "foreground spawn must not forward step events: {:?}",
        fx.sink.steps()
    );
}

#[tokio::test]
async fn lifecycle_updates_carry_result_and_error_excerpts() {
    let fx = fixture(
        vec![Script::Text("final answer with details".to_string())],
        test_config(),
    );
    let snapshot = fx.manager.start_background(task("worker", "do work"), None).unwrap();
    let done = fx
        .manager
        .wait(Some(vec![snapshot.id.clone()]), false, Duration::from_secs(5))
        .await
        .unwrap();
    assert_eq!(done[0].status, SubagentStatus::Completed);
    let completed_update = fx
        .sink
        .updates()
        .into_iter()
        .rev()
        .find(|update| update.status == SubagentStatus::Completed)
        .expect("completed update");
    assert_eq!(
        completed_update.result_excerpt.as_deref(),
        Some("final answer with details")
    );
    assert_eq!(completed_update.error_excerpt, None);
    fx.manager.close_all_and_wait().await;

    let fx = fixture(vec![Script::Error("provider exploded".to_string())], test_config());
    fx.manager.start_background(task("worker", "do work"), None).unwrap();
    for _ in 0..400 {
        if fx
            .sink
            .updates()
            .iter()
            .any(|update| update.status == SubagentStatus::Failed)
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    let failed_update = fx
        .sink
        .updates()
        .into_iter()
        .rev()
        .find(|update| update.status == SubagentStatus::Failed)
        .expect("failed update");
    assert_eq!(failed_update.result_excerpt, None);
    assert!(
        failed_update
            .error_excerpt
            .as_deref()
            .is_some_and(|excerpt| excerpt.contains("provider exploded")),
        "failed update should carry error excerpt: {failed_update:?}"
    );
    fx.manager.close_all_and_wait().await;
}

#[tokio::test]
async fn background_batch_rejects_unknown_type_without_starting_any() {
    use crate::subagent::test_support::{fixture, task, test_config};
    let fx = fixture(vec![], test_config());
    let mut typed = task("explorer", "p");
    typed.agent_type = Some("explore".to_string());
    let mut unknown = task("bad", "p");
    unknown.agent_type = Some("researcher".to_string());

    let error = fx
        .manager
        .start_background_batch(vec![typed, unknown], None)
        .unwrap_err();
    assert!(error.contains("Unknown subagent_type 'researcher'"), "{error}");
    assert!(
        fx.manager.list(true).is_empty(),
        "no entry may be created for a rejected batch"
    );
    assert_eq!(fx.provider.request_count(), 0);
}

#[tokio::test]
async fn entry_and_snapshot_keep_agent_type() {
    use crate::subagent::test_support::{Script, fixture, task, test_config, wait_for_requests};
    let fx = fixture(
        vec![Script::Block, Script::Text("resumed done".to_string())],
        test_config(),
    );
    let mut config = task("explorer", "find things");
    config.agent_type = Some("explore".to_string());
    let snapshot = fx.manager.start_background(config, None).unwrap();
    assert_eq!(snapshot.agent_type.as_deref(), Some("explore"));
    wait_for_requests(&fx.provider, 1).await;

    let listed = fx.manager.list(false);
    assert_eq!(listed[0].agent_type.as_deref(), Some("explore"));

    // Interrupt, then SendMessage and resume reuse the same engine, so the
    // type stays attached across continuations.
    assert_eq!(
        fx.manager.interrupt(&snapshot.id).await.unwrap(),
        InterruptOutcome::Interrupted
    );
    assert_eq!(
        fx.manager.send_message(&snapshot.id, "keep going").unwrap(),
        SendOutcome::Resumed
    );
    wait_for_requests(&fx.provider, 2).await;
    let waited = fx
        .manager
        .wait(
            Some(vec![snapshot.id.clone()]),
            false,
            std::time::Duration::from_secs(3),
        )
        .await
        .unwrap();
    assert_eq!(waited[0].agent_type.as_deref(), Some("explore"));
    assert_eq!(waited[0].status, aion_protocol::events::SubagentStatus::Completed);
    assert_eq!(waited[0].result_text.as_deref(), Some("resumed done"));

    assert_eq!(fx.manager.resume(&snapshot.id, None).unwrap(), ResumeOutcome::Resumed);
    let waited = fx
        .manager
        .wait(
            Some(vec![snapshot.id.clone()]),
            false,
            std::time::Duration::from_secs(3),
        )
        .await
        .unwrap();
    assert_eq!(waited[0].agent_type.as_deref(), Some("explore"));

    fx.manager.close_all_and_wait().await;
}
