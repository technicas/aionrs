use serde_json::json;

use aion_protocol::events::ToolCategory;
use aion_tools::Tool;

use super::super::test_support::{Script, fixture, task, test_config, wait_for_requests};
use super::*;
use crate::spawn_tool::SpawnTool;

#[test]
fn tool_metadata_matches_contract() {
    let fx = fixture(vec![], test_config());
    let manager = fx.manager.clone();

    let list = ListAgentsTool::new(manager.clone());
    assert_eq!(list.name(), "ListAgents");
    assert_eq!(list.category(), ToolCategory::Info);
    assert!(list.is_deferred());
    assert!(list.is_concurrency_safe(&json!({})));

    let send = SendMessageTool::new(manager.clone());
    assert_eq!(send.name(), "SendMessage");
    assert_eq!(send.category(), ToolCategory::Exec);
    assert!(send.is_deferred());
    assert!(!send.is_concurrency_safe(&json!({})));

    let wait = WaitAgentTool::new(manager.clone());
    assert_eq!(wait.name(), "WaitAgent");
    assert_eq!(wait.category(), ToolCategory::Exec);
    assert!(wait.is_deferred());
    assert!(!wait.is_concurrency_safe(&json!({})));

    let interrupt = InterruptAgentTool::new(manager.clone());
    assert_eq!(interrupt.name(), "InterruptAgent");
    assert_eq!(interrupt.category(), ToolCategory::Exec);
    assert!(interrupt.is_deferred());

    let resume = ResumeAgentTool::new(manager.clone());
    assert_eq!(resume.name(), "ResumeAgent");
    assert_eq!(resume.category(), ToolCategory::Exec);
    assert!(resume.is_deferred());

    let close = CloseAgentTool::new(manager);
    assert_eq!(close.name(), "CloseAgent");
    assert_eq!(close.category(), ToolCategory::Exec);
    assert!(close.is_deferred());

    assert_eq!(
        SUBAGENT_TOOL_NAMES,
        &[
            "ListAgents",
            "SendMessage",
            "WaitAgent",
            "InterruptAgent",
            "ResumeAgent",
            "CloseAgent"
        ]
    );
}

#[tokio::test]
async fn list_agents_formats_entries_and_hides_closed() {
    let fx = fixture(vec![Script::Block], test_config());
    let tool = ListAgentsTool::new(fx.manager.clone());

    let empty = tool.execute(json!({})).await;
    assert!(!empty.is_error);
    assert_eq!(empty.content, "No subagents");

    let snapshot = fx
        .manager
        .start_background(task("worker", "summarize src/a"), None)
        .unwrap();
    wait_for_requests(&fx.provider, 1).await;

    let listed = tool.execute(json!({})).await;
    assert!(!listed.is_error, "{}", listed.content);
    let line = listed.content.lines().next().expect("one agent line");
    let columns: Vec<&str> = line.split(" | ").collect();
    assert_eq!(columns.len(), 8, "unexpected columns: {line}");
    assert_eq!(columns[0], snapshot.id);
    assert_eq!(columns[1], "worker");
    assert_eq!(columns[2], "general");
    assert_eq!(columns[3], "running");
    assert_eq!(columns[4], "0");
    assert_eq!(columns[5], "0/0");
    assert!(columns[6].ends_with("ms"), "elapsed column: {}", columns[6]);
    assert_eq!(columns[7], "summarize src/a");

    let invalid = tool.execute(json!({ "include_closed": "yes" })).await;
    assert!(invalid.is_error);
    assert!(invalid.content.contains("boolean"), "{}", invalid.content);

    fx.manager.close(&snapshot.id).await.unwrap();
    let hidden = tool.execute(json!({})).await;
    assert_eq!(hidden.content, "No subagents");
    let shown = tool.execute(json!({ "include_closed": true })).await;
    assert!(shown.content.contains(&snapshot.id), "{}", shown.content);
    assert!(shown.content.contains("closed"), "{}", shown.content);
}

#[tokio::test]
async fn wait_agent_formats_completed_results_and_truncates_long_text() {
    let fx = fixture(
        vec![
            Script::Text("short result".to_string()),
            Script::Text("z".repeat(WAIT_RESULT_MAX_CHARS + 500)),
        ],
        test_config(),
    );
    let tool = WaitAgentTool::new(fx.manager.clone());

    let first = fx.manager.start_background(task("worker", "p1"), None).unwrap();
    let waited = tool.execute(json!({ "ids": [first.id], "timeout_ms": 2000 })).await;
    assert!(!waited.is_error, "{}", waited.content);
    assert!(waited.content.contains(&first.id), "{}", waited.content);
    assert!(waited.content.contains("completed"), "{}", waited.content);
    assert!(waited.content.contains("turns=1"), "{}", waited.content);
    assert!(waited.content.contains("tokens=10/5"), "{}", waited.content);
    assert!(waited.content.contains("short result"), "{}", waited.content);

    let second = fx.manager.start_background(task("long", "p2"), None).unwrap();
    let waited = tool.execute(json!({ "ids": [second.id], "timeout_ms": 2000 })).await;
    assert!(!waited.is_error, "{}", waited.content);
    assert!(waited.content.contains("[truncated]"), "{}", waited.content);
    assert!(waited.content.contains("completed"), "{}", waited.content);

    fx.manager.close_all_and_wait().await;
}

#[tokio::test]
async fn wait_agent_validates_arguments() {
    let fx = fixture(vec![], test_config());
    let tool = WaitAgentTool::new(fx.manager.clone());

    let both = tool.execute(json!({ "ids": ["sa_x"], "all": true })).await;
    assert!(both.is_error);
    assert!(both.content.contains("either 'ids' or 'all'"), "{}", both.content);

    let too_large = tool.execute(json!({ "timeout_ms": WAIT_MAX_TIMEOUT_MS + 1 })).await;
    assert!(too_large.is_error);
    assert!(too_large.content.contains("timeout_ms"), "{}", too_large.content);

    let negative = tool.execute(json!({ "timeout_ms": -1 })).await;
    assert!(negative.is_error);
    assert!(negative.content.contains("timeout_ms"), "{}", negative.content);

    let bad_ids = tool.execute(json!({ "ids": "sa_x" })).await;
    assert!(bad_ids.is_error);
    assert!(bad_ids.content.contains("'ids'"), "{}", bad_ids.content);

    let empty_ids = tool.execute(json!({ "ids": [] })).await;
    assert!(empty_ids.is_error);
    assert!(empty_ids.content.contains("must not be empty"), "{}", empty_ids.content);

    let unknown = tool.execute(json!({ "ids": ["sa_missing"], "timeout_ms": 0 })).await;
    assert!(unknown.is_error);
    assert!(unknown.content.contains("Unknown subagent"), "{}", unknown.content);

    let nothing = tool.execute(json!({ "timeout_ms": 0 })).await;
    assert!(!nothing.is_error);
    assert_eq!(nothing.content, "No subagents to wait for");
}

#[tokio::test]
async fn lifecycle_tools_report_expected_outputs() {
    let fx = fixture(
        vec![
            Script::Block,
            Script::Block,
            Script::Text("resumed done".to_string()),
            Script::Text("sent reply".to_string()),
        ],
        test_config(),
    );
    let send = SendMessageTool::new(fx.manager.clone());
    let wait = WaitAgentTool::new(fx.manager.clone());
    let interrupt = InterruptAgentTool::new(fx.manager.clone());
    let resume = ResumeAgentTool::new(fx.manager.clone());
    let close = CloseAgentTool::new(fx.manager.clone());

    // A message sent to a running sub-agent is accepted and queued.
    let queued_agent = fx.manager.start_background(task("worker-a", "long"), None).unwrap();
    wait_for_requests(&fx.provider, 1).await;
    let queued = send
        .execute(json!({ "id": queued_agent.id, "message": "queued message" }))
        .await;
    assert!(!queued.is_error, "{}", queued.content);
    assert!(queued.content.starts_with("accepted:"), "{}", queued.content);
    fx.manager.close(&queued_agent.id).await.unwrap();

    let snapshot = fx.manager.start_background(task("worker", "long"), None).unwrap();
    wait_for_requests(&fx.provider, 2).await;

    let interrupted = interrupt.execute(json!({ "id": snapshot.id })).await;
    assert!(!interrupted.is_error, "{}", interrupted.content);
    assert_eq!(interrupted.content, "interrupted");

    let again = interrupt.execute(json!({ "id": snapshot.id })).await;
    assert!(!again.is_error);
    assert_eq!(again.content, "was interrupted");

    let resumed = resume.execute(json!({ "id": snapshot.id })).await;
    assert!(!resumed.is_error, "{}", resumed.content);
    assert_eq!(resumed.content, "resumed: new turn started");

    let waited = wait.execute(json!({ "ids": [snapshot.id], "timeout_ms": 3000 })).await;
    assert!(!waited.is_error, "{}", waited.content);
    assert!(waited.content.contains("completed"), "{}", waited.content);
    assert!(waited.content.contains("resumed done"), "{}", waited.content);

    let sent = send.execute(json!({ "id": snapshot.id, "message": "more work" })).await;
    assert!(!sent.is_error, "{}", sent.content);
    assert_eq!(sent.content, "resumed: new turn started");
    let waited = wait.execute(json!({ "ids": [snapshot.id], "timeout_ms": 3000 })).await;
    assert!(!waited.is_error, "{}", waited.content);
    assert!(waited.content.contains("sent reply"), "{}", waited.content);

    let after = interrupt.execute(json!({ "id": snapshot.id })).await;
    assert!(!after.is_error);
    assert_eq!(after.content, "was completed");

    let closed = close.execute(json!({ "id": snapshot.id })).await;
    assert!(!closed.is_error, "{}", closed.content);
    assert_eq!(closed.content, "closed");
    let closed_again = close.execute(json!({ "id": snapshot.id })).await;
    assert!(!closed_again.is_error);
    assert_eq!(closed_again.content, "was closed");

    let rejected = send.execute(json!({ "id": snapshot.id, "message": "too late" })).await;
    assert!(rejected.is_error);
    assert!(rejected.content.contains("closed"), "{}", rejected.content);
}

#[tokio::test]
async fn send_message_tool_validates_input() {
    let fx = fixture(vec![], test_config());
    let send = SendMessageTool::new(fx.manager.clone());

    let missing_id = send.execute(json!({ "message": "hi" })).await;
    assert!(missing_id.is_error);
    assert!(missing_id.content.contains("'id'"), "{}", missing_id.content);

    let missing_message = send.execute(json!({ "id": "sa_x" })).await;
    assert!(missing_message.is_error);
    assert!(
        missing_message.content.contains("'message'"),
        "{}",
        missing_message.content
    );

    let wrong_type = send.execute(json!({ "id": "sa_x", "message": 5 })).await;
    assert!(wrong_type.is_error);
    assert!(wrong_type.content.contains("'message'"), "{}", wrong_type.content);

    let unknown = send.execute(json!({ "id": "sa_missing", "message": "hi" })).await;
    assert!(unknown.is_error);
    assert!(unknown.content.contains("Unknown subagent"), "{}", unknown.content);
}

#[tokio::test]
async fn resume_and_close_tools_validate_input() {
    let fx = fixture(vec![], test_config());
    let resume = ResumeAgentTool::new(fx.manager.clone());
    let close = CloseAgentTool::new(fx.manager.clone());
    let interrupt = InterruptAgentTool::new(fx.manager.clone());

    let no_id = resume.execute(json!({})).await;
    assert!(no_id.is_error);
    assert!(no_id.content.contains("'id'"), "{}", no_id.content);

    let bad_message = resume.execute(json!({ "id": "sa_x", "message": 7 })).await;
    assert!(bad_message.is_error);
    assert!(bad_message.content.contains("'message'"), "{}", bad_message.content);

    let unknown_resume = resume.execute(json!({ "id": "sa_missing" })).await;
    assert!(unknown_resume.is_error);
    assert!(
        unknown_resume.content.contains("Unknown subagent"),
        "{}",
        unknown_resume.content
    );

    let unknown_close = close.execute(json!({ "id": "sa_missing" })).await;
    assert!(unknown_close.is_error);
    assert!(
        unknown_close.content.contains("Unknown subagent"),
        "{}",
        unknown_close.content
    );

    let unknown_interrupt = interrupt.execute(json!({ "id": "sa_missing" })).await;
    assert!(unknown_interrupt.is_error);
    assert!(
        unknown_interrupt.content.contains("Unknown subagent"),
        "{}",
        unknown_interrupt.content
    );
}

#[tokio::test]
async fn spawn_foreground_output_is_byte_identical() {
    let fx = fixture(
        vec![Script::Text("ok".to_string()), Script::Text("ok".to_string())],
        test_config(),
    );
    let tool = SpawnTool::new(fx.spawner.clone());

    let result = tool
        .execute(json!({
            "tasks": [
                { "name": "a", "prompt": "p1" },
                { "name": "b", "prompt": "p2" }
            ]
        }))
        .await;

    assert!(!result.is_error, "{}", result.content);
    assert_eq!(
        result.content,
        "## a [OK]\nok\n[turns: 1 | tokens: 10 in / 5 out]\n\n---\n\n## b [OK]\nok\n[turns: 1 | tokens: 10 in / 5 out]"
    );
}

#[tokio::test]
async fn spawn_foreground_limits_include_running_background_agents() {
    let mut config = test_config();
    config.subagent.max_parallel = 2;
    let fx = fixture(vec![Script::Block], config);
    let tool = SpawnTool::new(fx.spawner.clone()).with_manager(fx.manager.clone());

    let started = tool
        .execute(json!({
            "run_in_background": true,
            "tasks": [{ "name": "bg", "prompt": "p" }]
        }))
        .await;
    assert!(!started.is_error, "{}", started.content);
    assert!(
        started.content.starts_with("Started subagent sa_"),
        "{}",
        started.content
    );
    wait_for_requests(&fx.provider, 1).await;

    let foreground = tool
        .execute(json!({
            "tasks": [
                { "name": "a", "prompt": "p1" },
                { "name": "b", "prompt": "p2" }
            ]
        }))
        .await;
    assert!(foreground.is_error);
    assert_eq!(foreground.content, "Too many sub-agents: 3 (max 2)");

    fx.manager.close_all_and_wait().await;
}

#[tokio::test]
async fn spawn_background_starts_agents_and_reports_ids() {
    let fx = fixture(vec![Script::Block, Script::Block], test_config());
    let tool = SpawnTool::new(fx.spawner.clone()).with_manager(fx.manager.clone());

    let result = tool
        .execute(json!({
            "run_in_background": true,
            "tasks": [
                { "name": "alpha", "prompt": "p1", "max_turns": 3, "max_output_tokens": 512 },
                { "name": "beta", "prompt": "p2" }
            ]
        }))
        .await;
    assert!(!result.is_error, "{}", result.content);
    let lines: Vec<&str> = result.content.lines().collect();
    assert_eq!(lines.len(), 2, "{}", result.content);
    let alpha_id = lines[0]
        .strip_prefix("Started subagent ")
        .and_then(|rest| rest.strip_suffix(" (alpha)"))
        .expect("first line format");
    let beta_id = lines[1]
        .strip_prefix("Started subagent ")
        .and_then(|rest| rest.strip_suffix(" (beta)"))
        .expect("second line format");
    assert!(alpha_id.starts_with("sa_"));
    assert!(beta_id.starts_with("sa_"));
    assert_ne!(alpha_id, beta_id);

    wait_for_requests(&fx.provider, 2).await;
    let listed = fx.manager.list(false);
    assert_eq!(listed.len(), 2);
    assert_eq!(listed[0].name, "alpha");
    assert_eq!(listed[1].name, "beta");

    fx.manager.close_all_and_wait().await;
}

#[tokio::test]
async fn spawn_validates_background_flag_and_task_overrides() {
    let fx = fixture(vec![], test_config());
    let tool = SpawnTool::new(fx.spawner.clone());

    let bad_flag = tool
        .execute(json!({ "tasks": [{ "name": "a", "prompt": "p" }], "run_in_background": "yes" }))
        .await;
    assert!(bad_flag.is_error);
    assert!(bad_flag.content.contains("run_in_background"), "{}", bad_flag.content);

    let no_manager = tool
        .execute(json!({ "tasks": [{ "name": "a", "prompt": "p" }], "run_in_background": true }))
        .await;
    assert!(no_manager.is_error);
    assert!(no_manager.content.contains("not available"), "{}", no_manager.content);

    let zero_turns = tool
        .execute(json!({ "tasks": [{ "name": "a", "prompt": "p", "max_turns": 0 }] }))
        .await;
    assert!(zero_turns.is_error);
    assert!(zero_turns.content.contains("max_turns"), "{}", zero_turns.content);

    let too_many_turns = tool
        .execute(json!({ "tasks": [{ "name": "a", "prompt": "p", "max_turns": 201 }] }))
        .await;
    assert!(too_many_turns.is_error);
    assert!(
        too_many_turns.content.contains("max_turns"),
        "{}",
        too_many_turns.content
    );

    let few_tokens = tool
        .execute(json!({ "tasks": [{ "name": "a", "prompt": "p", "max_output_tokens": 255 }] }))
        .await;
    assert!(few_tokens.is_error);
    assert!(
        few_tokens.content.contains("max_output_tokens"),
        "{}",
        few_tokens.content
    );

    let many_tokens = tool
        .execute(json!({ "tasks": [{ "name": "a", "prompt": "p", "max_output_tokens": 4097 }] }))
        .await;
    assert!(many_tokens.is_error);
    assert!(
        many_tokens.content.contains("max_output_tokens"),
        "{}",
        many_tokens.content
    );
}

#[tokio::test]
async fn spawn_foreground_rejects_too_many_tasks() {
    let fx = fixture(vec![], test_config());
    let tool = SpawnTool::new(fx.spawner.clone());
    let tasks: Vec<serde_json::Value> = (0..6)
        .map(|index| json!({ "name": format!("t{index}"), "prompt": "p" }))
        .collect();

    let result = tool.execute(json!({ "tasks": tasks })).await;
    assert!(result.is_error);
    assert_eq!(result.content, "Too many sub-agents: 6 (max 5)");
}

#[tokio::test]
async fn spawn_describe_reads_tasks_array_name() {
    let fx = fixture(vec![], test_config());
    let tool = SpawnTool::new(fx.spawner.clone());

    let described = tool.describe(&json!({
        "tasks": [{ "name": "explore-code", "prompt": "p" }]
    }));
    assert_eq!(described, "Spawn: explore-code");

    let legacy = tool.describe(&json!({ "task": "legacy-task" }));
    assert_eq!(legacy, "Spawn: legacy-task");

    let fallback = tool.describe(&json!({}));
    assert_eq!(fallback, "Spawn: sub-agent");
}

#[test]
fn wait_timeout_defaults_to_30_seconds() {
    assert_eq!(parse_timeout_ms(&json!({})).unwrap(), 30_000);
    assert_eq!(parse_timeout_ms(&json!({ "timeout_ms": 0 })).unwrap(), 0);
    assert_eq!(parse_timeout_ms(&json!({ "timeout_ms": 30_000 })).unwrap(), 30_000);
    assert!(parse_timeout_ms(&json!({ "timeout_ms": 30_001 })).is_err());
}
