use std::sync::{Arc, Mutex};

use serde_json::{Value, json};

use aion_protocol::events::ToolCategory;
use aion_types::tool::ToolResult;

use super::*;

fn shared_board() -> Arc<Mutex<TaskBoard>> {
    Arc::new(Mutex::new(TaskBoard::new()))
}

fn create_tool(board: &Arc<Mutex<TaskBoard>>) -> TaskCreateTool {
    TaskCreateTool::new(Arc::clone(board))
}

fn update_tool(board: &Arc<Mutex<TaskBoard>>) -> TaskUpdateTool {
    TaskUpdateTool::new(Arc::clone(board))
}

fn list_tool(board: &Arc<Mutex<TaskBoard>>) -> TaskListTool {
    TaskListTool::new(Arc::clone(board))
}

fn create(board: &mut TaskBoard, subject: &str) -> TaskItem {
    board
        .create(subject, None, None, &[], None)
        .expect("create should succeed")
}

fn set_status(board: &mut TaskBoard, id: &str, status: TaskStatus) {
    board
        .update(
            id,
            TaskPatch {
                status: Some(status),
                ..TaskPatch::default()
            },
        )
        .expect("status update should succeed");
}

#[test]
fn create_assigns_incrementing_ids_and_pending_status() {
    let mut board = TaskBoard::new();
    let first = create(&mut board, "first task");
    let second = create(&mut board, "second task");
    assert_eq!(first.id, "t1");
    assert_eq!(second.id, "t2");
    assert_eq!(first.status, TaskStatus::Pending);
    assert_eq!(second.status, TaskStatus::Pending);
    assert!(first.blocked_by.is_empty());
    assert!(first.owner.is_none());
    assert!(first.description.is_none());
    assert!(first.metadata.is_none());
    assert!(first.created_at > 0);
}

#[test]
fn create_validates_subject_length_and_emptiness() {
    let mut board = TaskBoard::new();
    assert!(
        board
            .create("   ", None, None, &[], None)
            .unwrap_err()
            .contains("must not be empty")
    );
    let too_long = "x".repeat(MAX_SUBJECT_CHARS + 1);
    assert!(
        board
            .create(&too_long, None, None, &[], None)
            .unwrap_err()
            .contains("exceeds 200 characters")
    );
    let exact = "y".repeat(MAX_SUBJECT_CHARS);
    let task = board.create(&exact, None, None, &[], None).ok().unwrap();
    assert_eq!(task.subject.chars().count(), MAX_SUBJECT_CHARS);
    // Subject is trimmed on creation.
    let trimmed = create(&mut board, "  padded  ");
    assert_eq!(trimmed.subject, "padded");

    let long_description = "d".repeat(MAX_DESCRIPTION_CHARS + 1);
    assert!(
        board
            .create("task", Some(&long_description), None, &[], None)
            .unwrap_err()
            .contains("description exceeds 2000 characters")
    );
    let long_owner = "o".repeat(MAX_OWNER_CHARS + 1);
    assert!(
        board
            .create("task", None, Some(&long_owner), &[], None)
            .unwrap_err()
            .contains("owner exceeds 80 characters")
    );
}

#[test]
fn create_rejects_unknown_or_self_dependency() {
    let mut board = TaskBoard::new();
    create(&mut board, "existing");
    let unknown = board
        .create("depends on ghost", None, None, &["t9".to_string()], None)
        .unwrap_err();
    assert!(unknown.contains("unknown task: t9"), "{unknown}");
    let self_dep = board
        .create("depends on itself", None, None, &["t2".to_string()], None)
        .unwrap_err();
    assert!(self_dep.contains("cannot depend on itself"), "{self_dep}");
    let empty_entry = board
        .create("blank dep", None, None, &["  ".to_string()], None)
        .unwrap_err();
    assert!(empty_entry.contains("non-empty task ids"), "{empty_entry}");
}

#[test]
fn create_rejects_duplicate_dependency() {
    let mut board = TaskBoard::new();
    create(&mut board, "dependency");
    let task = board
        .create("dedupe", None, None, &["t1".to_string(), "t1".to_string()], None)
        .unwrap();
    assert_eq!(task.blocked_by, vec!["t1".to_string()]);
}

#[test]
fn update_rejects_unknown_id() {
    let mut board = TaskBoard::new();
    let error = board
        .update(
            "t9",
            TaskPatch {
                status: Some(TaskStatus::Completed),
                ..TaskPatch::default()
            },
        )
        .unwrap_err();
    assert_eq!(error, "Task t9 not found");
}

#[test]
fn update_rejects_deleted_task() {
    let mut board = TaskBoard::new();
    create(&mut board, "discarded");
    set_status(&mut board, "t1", TaskStatus::Deleted);
    let error = board
        .update(
            "t1",
            TaskPatch {
                status: Some(TaskStatus::Pending),
                ..TaskPatch::default()
            },
        )
        .unwrap_err();
    assert!(
        error.contains("Task t1 is deleted; create a new task instead"),
        "{error}"
    );
    let revive = board
        .update(
            "t1",
            TaskPatch {
                subject: Some("revived".to_string()),
                ..TaskPatch::default()
            },
        )
        .unwrap_err();
    assert!(revive.contains("is deleted"), "{revive}");
}

#[test]
fn update_rejects_empty_patch() {
    let mut board = TaskBoard::new();
    create(&mut board, "task");
    let error = board.update("t1", TaskPatch::default()).unwrap_err();
    assert!(error.contains("No fields to update"), "{error}");
}

#[test]
fn update_detects_self_and_multi_hop_cycles() {
    let mut board = TaskBoard::new();
    create(&mut board, "one");
    board.create("two", None, None, &["t1".to_string()], None).unwrap();
    let self_error = board
        .update(
            "t1",
            TaskPatch {
                blocked_by: Some(vec!["t1".to_string()]),
                ..TaskPatch::default()
            },
        )
        .unwrap_err();
    assert!(self_error.contains("cannot depend on itself"), "{self_error}");

    let two_hop = board
        .update(
            "t1",
            TaskPatch {
                blocked_by: Some(vec!["t2".to_string()]),
                ..TaskPatch::default()
            },
        )
        .unwrap_err();
    assert!(two_hop.contains("would create a cycle: t1 -> t2 -> t1"), "{two_hop}");

    board.create("three", None, None, &["t2".to_string()], None).unwrap();
    let multi_hop = board
        .update(
            "t1",
            TaskPatch {
                blocked_by: Some(vec!["t3".to_string()]),
                ..TaskPatch::default()
            },
        )
        .unwrap_err();
    assert!(
        multi_hop.contains("would create a cycle: t1 -> t3 -> t2 -> t1"),
        "{multi_hop}"
    );
    // The rejected update left the board unchanged.
    assert!(
        board
            .tasks()
            .iter()
            .find(|task| task.id == "t1")
            .unwrap()
            .blocked_by
            .is_empty()
    );
}

#[test]
fn update_replaces_blocked_by_and_recomputes_blocked() {
    let mut board = TaskBoard::new();
    create(&mut board, "first");
    create(&mut board, "second");
    board.create("third", None, None, &["t1".to_string()], None).unwrap();
    assert!(board.is_blocked(&board.list(&TaskListFilter::default())[2]));

    let replaced = board
        .update(
            "t3",
            TaskPatch {
                blocked_by: Some(vec!["t2".to_string()]),
                ..TaskPatch::default()
            },
        )
        .unwrap();
    assert_eq!(replaced.blocked_by, vec!["t2".to_string()]);
    assert!(board.is_blocked(&replaced));

    set_status(&mut board, "t2", TaskStatus::Completed);
    let unblocked = board.list(&TaskListFilter::default()).pop().unwrap();
    assert_eq!(unblocked.blocked_by, vec!["t2".to_string()]);
    assert!(!board.is_blocked(&unblocked));

    // Reopening a dependency blocks dependents again.
    set_status(&mut board, "t2", TaskStatus::InProgress);
    let reblocked = board.list(&TaskListFilter::default()).pop().unwrap();
    assert!(board.is_blocked(&reblocked));

    let cleared = board
        .update(
            "t3",
            TaskPatch {
                blocked_by: Some(Vec::new()),
                ..TaskPatch::default()
            },
        )
        .unwrap();
    assert!(cleared.blocked_by.is_empty());
    assert!(!board.is_blocked(&cleared));
}

#[test]
fn completed_and_deleted_and_missing_dependencies_unblock() {
    let mut board = TaskBoard::new();
    create(&mut board, "dependency");
    board
        .create("dependent", None, None, &["t1".to_string()], None)
        .unwrap();
    set_status(&mut board, "t1", TaskStatus::Completed);
    let dependent = board.tasks().iter().find(|task| task.id == "t2").unwrap();
    assert!(!board.is_blocked(dependent));

    create(&mut board, "to delete");
    board
        .create("waiting on deleted", None, None, &["t3".to_string()], None)
        .unwrap();
    set_status(&mut board, "t3", TaskStatus::Deleted);
    let waiting = board.tasks().iter().find(|task| task.id == "t4").unwrap();
    assert_eq!(waiting.blocked_by, vec!["t3".to_string()]);
    assert!(!board.is_blocked(waiting));

    let orphan = TaskItem {
        id: "t99".to_string(),
        subject: "missing dependency".to_string(),
        description: None,
        status: TaskStatus::Pending,
        owner: None,
        blocked_by: vec!["t404".to_string()],
        metadata: None,
        created_at: 0,
        updated_at: 0,
    };
    assert!(!board.is_blocked(&orphan));
}

#[test]
fn list_filters_owner_status_and_hides_deleted_by_default() {
    let mut board = TaskBoard::new();
    board.create("main pending", None, Some("main"), &[], None).unwrap();
    board.create("worker active", None, Some("worker"), &[], None).unwrap();
    board.create("unowned done", None, None, &[], None).unwrap();
    board.create("gone", None, Some("main"), &[], None).unwrap();
    set_status(&mut board, "t2", TaskStatus::InProgress);
    set_status(&mut board, "t3", TaskStatus::Completed);
    set_status(&mut board, "t4", TaskStatus::Deleted);

    let default_ids: Vec<String> = board
        .list(&TaskListFilter::default())
        .into_iter()
        .map(|task| task.id)
        .collect();
    assert_eq!(default_ids, vec!["t1", "t2", "t3"]);

    let with_deleted = board.list(&TaskListFilter {
        include_deleted: true,
        ..TaskListFilter::default()
    });
    assert_eq!(with_deleted.len(), 4);

    let owner_main = board.list(&TaskListFilter {
        owner: Some("main".to_string()),
        ..TaskListFilter::default()
    });
    assert_eq!(owner_main.len(), 1);
    assert_eq!(owner_main[0].id, "t1");

    let completed = board.list(&TaskListFilter {
        statuses: vec![TaskStatus::Completed],
        ..TaskListFilter::default()
    });
    assert_eq!(completed.len(), 1);
    assert_eq!(completed[0].id, "t3");

    let pending_or_active = board.list(&TaskListFilter {
        statuses: vec![TaskStatus::Pending, TaskStatus::InProgress],
        ..TaskListFilter::default()
    });
    assert_eq!(
        pending_or_active
            .iter()
            .map(|task| task.id.as_str())
            .collect::<Vec<_>>(),
        vec!["t1", "t2"]
    );

    let deleted_only = board.list(&TaskListFilter {
        statuses: vec![TaskStatus::Deleted],
        ..TaskListFilter::default()
    });
    assert!(deleted_only.is_empty(), "deleted hidden unless include_deleted");

    let limited = board.list(&TaskListFilter {
        limit: Some(2),
        ..TaskListFilter::default()
    });
    assert_eq!(
        limited.iter().map(|task| task.id.as_str()).collect::<Vec<_>>(),
        vec!["t1", "t2"]
    );
}

#[test]
fn list_orders_by_numeric_id() {
    let mut board = TaskBoard::new();
    for index in 0..11 {
        create(&mut board, &format!("task {index}"));
    }
    let ids: Vec<String> = board
        .list(&TaskListFilter::default())
        .into_iter()
        .map(|task| task.id)
        .collect();
    let expected: Vec<String> = (1..=11).map(|n| format!("t{n}")).collect();
    assert_eq!(ids, expected);
}

#[test]
fn board_limit_enforced_at_max_tasks() {
    let mut board = TaskBoard::new();
    for index in 0..MAX_TASKS {
        create(&mut board, &format!("task {index}"));
    }
    let full = board.create("one too many", None, None, &[], None).unwrap_err();
    assert_eq!(full, "Task board is full (max 64); delete finished tasks");

    // Deleting a task frees a slot, and ids are never reused.
    set_status(&mut board, "t1", TaskStatus::Deleted);
    let replacement = board.create("replacement", None, None, &[], None).unwrap();
    assert_eq!(replacement.id, "t65");
}

#[test]
fn metadata_accepts_object_and_rejects_non_object() {
    let mut board = TaskBoard::new();
    let task = board
        .create(
            "with metadata",
            None,
            None,
            &[],
            Some(json!({"priority": "high", "estimate": 3})),
        )
        .unwrap();
    assert_eq!(task.metadata, Some(json!({"priority": "high", "estimate": 3})));

    let non_object = board
        .create("array metadata", None, None, &[], Some(json!([1, 2, 3])))
        .unwrap_err();
    assert!(non_object.contains("metadata must be a JSON object"), "{non_object}");

    let oversized = board
        .create(
            "huge metadata",
            None,
            None,
            &[],
            Some(json!({"blob": "x".repeat(MAX_METADATA_BYTES)})),
        )
        .unwrap_err();
    assert!(oversized.contains("metadata exceeds 4096 bytes"), "{oversized}");

    let cleared = board
        .update(
            "t1",
            TaskPatch {
                metadata: Some(None),
                ..TaskPatch::default()
            },
        )
        .unwrap();
    assert!(cleared.metadata.is_none());
}

#[test]
fn owner_and_description_can_be_cleared() {
    let mut board = TaskBoard::new();
    board
        .create("owned", Some("details"), Some("worker-a"), &[], None)
        .unwrap();
    let cleared = board
        .update(
            "t1",
            TaskPatch {
                owner: Some(None),
                description: Some(Some("   ".to_string())),
                ..TaskPatch::default()
            },
        )
        .unwrap();
    assert!(cleared.owner.is_none());
    assert!(cleared.description.is_none());

    let reset = board
        .update(
            "t1",
            TaskPatch {
                owner: Some(Some("main".to_string())),
                description: Some(Some("new details".to_string())),
                ..TaskPatch::default()
            },
        )
        .unwrap();
    assert_eq!(reset.owner.as_deref(), Some("main"));
    assert_eq!(reset.description.as_deref(), Some("new details"));
    assert!(reset.updated_at >= reset.created_at);
}

#[test]
fn task_status_serializes_as_snake_case() {
    assert_eq!(
        serde_json::to_value(TaskStatus::InProgress).unwrap(),
        json!("in_progress")
    );
    assert_eq!(TaskStatus::parse("deleted").unwrap(), TaskStatus::Deleted);
    assert!(
        TaskStatus::parse("done")
            .unwrap_err()
            .contains("pending, in_progress, completed, deleted")
    );
}

// ---------------------------------------------------------------------------
// Tool-level tests
// ---------------------------------------------------------------------------

fn ok(result: ToolResult) -> String {
    assert!(!result.is_error, "unexpected tool error: {}", result.content);
    result.content
}

fn err(result: ToolResult) -> String {
    assert!(result.is_error, "expected tool error, got: {}", result.content);
    result.content
}

#[tokio::test]
async fn task_create_returns_created_line_and_blocks_over_limit() {
    let board = shared_board();
    let create = create_tool(&board);
    let created = ok(create.execute(json!({"subject": "design task board"})).await);
    assert_eq!(
        created,
        "Created t1 | pending | owner=- | blocked_by=[-] | blocked=false | design task board"
    );

    let with_fields = ok(create
        .execute(json!({
            "subject": "  implement tools ",
            "description": "details",
            "owner": "worker-a",
            "blocked_by": ["t1"],
            "metadata": {"k": "v"}
        }))
        .await);
    assert_eq!(
        with_fields,
        "Created t2 | pending | owner=worker-a | blocked_by=[t1] | blocked=true | implement tools"
    );

    for index in 2..MAX_TASKS {
        ok(create.execute(json!({"subject": format!("filler {index}")})).await);
    }
    let full = err(create.execute(json!({"subject": "too many"})).await);
    assert!(
        full.contains("Task board is full (max 64); delete finished tasks"),
        "{full}"
    );
}

#[tokio::test]
async fn task_create_validates_parameter_types() {
    let board = shared_board();
    let create = create_tool(&board);
    assert!(err(create.execute(json!({})).await).contains("Missing required parameter: subject"));
    assert!(err(create.execute(json!({"subject": 7})).await).contains("'subject' must be a string"));
    assert!(err(create.execute(json!({"subject": "x", "blocked_by": "t1"})).await).contains("array of strings"));
    assert!(err(create.execute(json!({"subject": "x", "blocked_by": [1]})).await).contains("array of strings"));
    assert!(err(create.execute(json!({"subject": "x", "metadata": [1]})).await).contains("JSON object"));
    assert!(err(create.execute(json!({"subject": "x", "owner": 5})).await).contains("'owner' must be a string"));
    assert!(
        err(create.execute(json!({"subject": "x", "description": 5})).await).contains("'description' must be a string")
    );
    assert!(
        board.lock().unwrap().tasks().is_empty(),
        "invalid calls must not create tasks"
    );
}

#[tokio::test]
async fn task_update_schema_validation_errors_are_tool_errors() {
    let board = shared_board();
    let update = update_tool(&board);
    ok(create_tool(&board).execute(json!({"subject": "first"})).await);

    assert!(err(update.execute(json!({})).await).contains("Missing required parameter: task_id"));
    assert!(err(update.execute(json!({"task_id": ""})).await).contains("must not be empty"));
    assert!(err(update.execute(json!({"task_id": 3})).await).contains("'task_id' must be a string"));
    assert!(err(update.execute(json!({"task_id": "t9", "status": "completed"})).await).contains("Task t9 not found"));
    assert!(err(update.execute(json!({"task_id": "t1", "status": "done"})).await).contains("status 'done' is invalid"));
    assert!(err(update.execute(json!({"task_id": "t1", "status": 1})).await).contains("'status' must be a string"));
    assert!(err(update.execute(json!({"task_id": "t1"})).await).contains("No fields to update"));
    assert!(err(update.execute(json!({"task_id": "t1", "blocked_by": ["t404"]})).await).contains("unknown task: t404"));
    assert!(
        err(update.execute(json!({"task_id": "t1", "metadata": "text"})).await)
            .contains("'metadata' must be a JSON object or null")
    );
    assert!(
        err(update.execute(json!({"task_id": "t1", "subject": "   "})).await).contains("subject must not be empty")
    );
    assert!(
        err(update.execute(json!({"task_id": "t1", "description": 4})).await)
            .contains("'description' must be a string or null")
    );

    let updated = ok(update
        .execute(json!({
            "task_id": "t1",
            "status": "completed",
            "owner": "main",
            "description": "accepted",
            "metadata": {"done": true}
        }))
        .await);
    assert_eq!(
        updated,
        "Updated t1 | completed | owner=main | blocked_by=[-] | blocked=false | first"
    );
    let cleared = ok(update
        .execute(json!({"task_id": "t1", "owner": null, "description": null, "metadata": null}))
        .await);
    assert_eq!(
        cleared,
        "Updated t1 | completed | owner=- | blocked_by=[-] | blocked=false | first"
    );
}

#[tokio::test]
async fn task_list_empty_board_message() {
    let board = shared_board();
    let list = list_tool(&board);
    assert_eq!(ok(list.execute(json!({})).await), "No tasks.");
    ok(create_tool(&board).execute(json!({"subject": "only task"})).await);
    assert_eq!(
        ok(list.execute(json!({"status": "completed"})).await),
        "No tasks.",
        "filtered empty result uses the same empty message"
    );
}

#[tokio::test]
async fn task_list_renders_blocked_marker() {
    let board = shared_board();
    let create = create_tool(&board);
    let update = update_tool(&board);
    let list = list_tool(&board);
    ok(create
        .execute(json!({"subject": "design task board", "owner": "main"}))
        .await);
    ok(update.execute(json!({"task_id": "t1", "status": "in_progress"})).await);
    ok(create
        .execute(json!({"subject": "implement tools", "blocked_by": ["t1"]}))
        .await);
    ok(create
        .execute(json!({"subject": "research existing tools", "owner": "worker-a"}))
        .await);
    ok(update.execute(json!({"task_id": "t3", "status": "completed"})).await);

    assert_eq!(
        ok(list.execute(json!({})).await),
        "Tasks (3):\n\
- t1 | in_progress | owner=main | blocked_by=[-] | blocked=false | design task board\n\
- t2 | pending | owner=- | blocked_by=[t1] | blocked=true | implement tools\n\
- t3 | completed | owner=worker-a | blocked_by=[-] | blocked=false | research existing tools"
    );

    let pending = ok(list.execute(json!({"status": ["pending"]})).await);
    assert_eq!(
        pending,
        "Tasks (1):\n- t2 | pending | owner=- | blocked_by=[t1] | blocked=true | implement tools"
    );

    // Completing the dependency clears blocked on the next list.
    ok(update.execute(json!({"task_id": "t1", "status": "completed"})).await);
    let after = ok(list.execute(json!({"owner": "main"})).await);
    assert!(after.contains("blocked=false"), "{after}");

    // Deleted tasks are hidden by default and visible on request.
    ok(update.execute(json!({"task_id": "t2", "status": "deleted"})).await);
    let default = ok(list.execute(json!({})).await);
    assert_eq!(default.lines().count(), 3, "{default}");
    let shown = ok(list.execute(json!({"include_deleted": true})).await);
    assert!(shown.contains("- t2 | deleted |"), "{shown}");

    let limited = ok(list.execute(json!({"include_deleted": true, "limit": 2})).await);
    assert!(limited.starts_with("Tasks (2):"), "{limited}");
    assert!(!limited.contains("t3"), "{limited}");

    // Invalid filters are tool errors.
    assert!(err(list.execute(json!({"status": "bogus"})).await).contains("status 'bogus' is invalid"));
    assert!(err(list.execute(json!({"status": []})).await).contains("must not be empty"));
    assert!(err(list.execute(json!({"status": 5})).await).contains("status string or an array"));
    assert!(err(list.execute(json!({"include_deleted": "yes"})).await).contains("boolean"));
    assert!(err(list.execute(json!({"limit": 0})).await).contains("between 1 and 200"));
    assert!(err(list.execute(json!({"limit": 201})).await).contains("between 1 and 200"));
    assert!(err(list.execute(json!({"owner": 2})).await).contains("'owner' must be a string"));
}

#[test]
fn tool_descriptions_mention_team_task_boundary() {
    let board = shared_board();
    let create = create_tool(&board);
    let update = update_tool(&board);
    let list = list_tool(&board);

    for (name, description) in [
        ("TaskCreate", create.description()),
        ("TaskUpdate", update.description()),
        ("TaskList", list.description()),
    ] {
        assert!(
            description.to_ascii_lowercase().contains("solo"),
            "{name} should state solo scope: {description}"
        );
        assert!(
            description.contains("team_task_"),
            "{name} should point team conversations at team_task_*: {description}"
        );
    }
    assert!(create.description().contains("team_task_create"));
    assert!(update.description().contains("team_task_update"));
    assert!(list.description().contains("team_task_list"));
    assert!(create.description().contains("TodoWrite"));
    assert!(list.description().contains("ListBackgroundTasks"));
    assert!(list.description().contains("ListAgents"));
    assert!(update.description().contains("blocked_by"));
}

#[test]
fn category_is_info_and_not_deferred() {
    let board = shared_board();
    let create = create_tool(&board);
    let update = update_tool(&board);
    let list = list_tool(&board);

    assert_eq!(create.name(), "TaskCreate");
    assert_eq!(update.name(), "TaskUpdate");
    assert_eq!(list.name(), "TaskList");
    for tool in [&create as &dyn Tool, &update as &dyn Tool, &list as &dyn Tool] {
        assert_eq!(tool.category(), ToolCategory::Info, "{}", tool.name());
        assert!(!tool.is_deferred(), "{}", tool.name());
    }
    assert!(!create.is_concurrency_safe(&json!({})));
    assert!(!update.is_concurrency_safe(&json!({})));
    assert!(list.is_concurrency_safe(&json!({})));
    assert_eq!(TASK_BOARD_TOOL_NAMES, &["TaskCreate", "TaskUpdate", "TaskList"]);
    assert_eq!(
        create.describe(&json!({"subject": "short title"})),
        "TaskCreate: short title"
    );
    assert_eq!(update.describe(&json!({"task_id": "t7"})), "TaskUpdate: t7");

    let schema = Value::Object(create.input_schema().as_object().unwrap().clone());
    assert_eq!(schema["required"], json!(["subject"]));
    assert_eq!(schema["additionalProperties"], json!(false));
}
