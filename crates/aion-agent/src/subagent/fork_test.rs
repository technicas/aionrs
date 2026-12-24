use aion_types::message::{ContentBlock, Message, Role};

use super::*;

fn text(role: Role, body: &str) -> Message {
    Message::new(role, vec![ContentBlock::Text { text: body.to_string() }])
}

fn tool_use_message(id: &str) -> Message {
    Message::new(
        Role::Assistant,
        vec![ContentBlock::ToolUse {
            id: id.to_string(),
            name: "Spawn".to_string(),
            input: serde_json::json!({}),
            extra: None,
        }],
    )
}

fn tool_result_message(id: &str) -> Message {
    Message::new(
        Role::User,
        vec![ContentBlock::ToolResult {
            tool_use_id: id.to_string(),
            content: "ok".to_string(),
            is_error: false,
        }],
    )
}

#[test]
fn history_for_fork_strips_trailing_assistant_message() {
    let messages = vec![
        text(Role::User, "first question"),
        text(Role::Assistant, "first answer"),
        text(Role::User, "second question"),
        // Current assistant batch that contains the in-flight Spawn call.
        tool_use_message("call_spawn"),
    ];
    let history = history_for_fork(&messages);
    assert_eq!(history.len(), 3);
    assert_eq!(history[2].role, Role::User);
    assert!(
        history
            .iter()
            .all(|message| !matches!(message.content.first(), Some(ContentBlock::ToolUse { .. }))),
        "trailing tool-use batch must be removed"
    );
}

#[test]
fn history_for_fork_keeps_completed_tool_pairs() {
    let messages = vec![
        text(Role::User, "run a tool"),
        tool_use_message("call_prev"),
        tool_result_message("call_prev"),
        text(Role::Assistant, "done with the tool"),
        text(Role::User, "now spawn a fork"),
        tool_use_message("call_spawn"),
    ];
    let history = history_for_fork(&messages);
    assert_eq!(history.len(), 5);
    assert!(matches!(
        history[1].content.first(),
        Some(ContentBlock::ToolUse { id, .. }) if id == "call_prev"
    ));
    assert!(matches!(
        history[2].content.first(),
        Some(ContentBlock::ToolResult { tool_use_id, .. }) if tool_use_id == "call_prev"
    ));
    assert_eq!(history.last().unwrap().role, Role::User);
    // The current Spawn batch is gone.
    assert!(!history.iter().any(
        |message| matches!(message.content.first(), Some(ContentBlock::ToolUse { id, .. }) if id == "call_spawn")
    ));
}

#[test]
fn history_for_fork_on_empty_or_user_tail() {
    assert!(history_for_fork(&[]).is_empty());

    let user_tail = vec![text(Role::User, "question"), text(Role::User, "another")];
    let history = history_for_fork(&user_tail);
    assert_eq!(history.len(), 2);

    let assistant_tail = vec![text(Role::User, "question"), text(Role::Assistant, "answer")];
    let history = history_for_fork(&assistant_tail);
    assert_eq!(history.len(), 1);
    assert_eq!(history[0].role, Role::User);

    // Original input is never mutated.
    assert_eq!(user_tail.len(), 2);
}

#[test]
fn fork_preamble_mentions_no_nesting_and_background() {
    let lower = FORK_PREAMBLE.to_ascii_lowercase();
    assert!(lower.contains("forked"));
    assert!(lower.contains("background"));
    assert!(lower.contains("cannot spawn"), "{FORK_PREAMBLE}");
    assert!(lower.contains("manage other sub-agents"), "{FORK_PREAMBLE}");
    assert!(lower.contains("conversation context"), "{FORK_PREAMBLE}");
    assert!(lower.contains("system prompt"), "{FORK_PREAMBLE}");
    assert!(lower.contains("tools"), "{FORK_PREAMBLE}");
    assert!(lower.contains("model"), "{FORK_PREAMBLE}");
    assert!(
        lower.contains("shell commands cannot be started in the background"),
        "{FORK_PREAMBLE}"
    );
}

#[test]
fn fork_denied_tools_covers_recursion_and_background() {
    let denied = fork_denied_tools(false);
    for expected in [
        "Spawn",
        "ListAgents",
        "SendMessage",
        "WaitAgent",
        "InterruptAgent",
        "ResumeAgent",
        "CloseAgent",
        "AskUserQuestion",
        "EnterPlanMode",
        "ExitPlanMode",
        "TaskOutput",
        "TaskStop",
        "BashOutput",
        "KillShell",
        "ListBackgroundTasks",
        "Monitor",
    ] {
        assert!(denied.contains(expected), "{expected} must be denied for forks");
        assert!(
            FORK_DENIED_TOOLS.contains(&expected),
            "{expected} missing from constant"
        );
    }
    for allowed in [
        "Read",
        "Write",
        "Edit",
        "ApplyPatch",
        "ExecCommand",
        "Grep",
        "Glob",
        "ViewImage",
        "Memory",
        "ToolSearch",
        "TaskCreate",
        "TaskUpdate",
        "TaskList",
        "TodoWrite",
        "Skill",
    ] {
        assert!(!denied.contains(allowed), "{allowed} must stay allowed for forks");
    }
    assert!(!denied.contains("ExecCommand"));
    assert!(
        fork_denied_tools(true).contains("ExecCommand"),
        "explicit ExecCommand approval denies ExecCommand for forks too"
    );
}
