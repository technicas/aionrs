//! Engine integration tests for query-based memory recall (P5-1385 / p1370).
//!
//! Exercises the full `AgentEngine::run()` loop with a recording mock
//! provider: recall side-query shape, prepend injection, deduplication across
//! runs and `Memory` tool reads, failure degradation, and the default-off
//! gate.

mod common;

use std::collections::VecDeque;
use std::fs;
use std::path::Path;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use serde_json::json;
use tempfile::TempDir;
use tokio::sync::mpsc;

use aion_agent::engine::{AgentEngine, TurnOrigin};
use aion_agent::memory_tool::MemoryTool;
use aion_agent::output::OutputSink;
use aion_providers::{LlmProvider, ProviderError};
use aion_tools::registry::ToolRegistry;
use aion_types::llm::{LlmEvent, LlmRequest};
use aion_types::message::{ContentBlock, Role, StopReason, TokenUsage};

use common::test_config;

// ── Helpers ────────────────────────────────────────────────────────────────

enum Turn {
    Events(Vec<LlmEvent>),
    Error,
}

struct RecordingProvider {
    turns: Mutex<VecDeque<Turn>>,
    requests: Mutex<Vec<LlmRequest>>,
}

impl RecordingProvider {
    fn new(turns: Vec<Turn>) -> Self {
        Self {
            turns: Mutex::new(VecDeque::from(turns)),
            requests: Mutex::new(Vec::new()),
        }
    }

    fn requests(&self) -> Vec<LlmRequest> {
        self.requests.lock().unwrap().clone()
    }
}

#[async_trait]
impl LlmProvider for RecordingProvider {
    async fn stream(&self, request: &LlmRequest) -> Result<mpsc::Receiver<LlmEvent>, ProviderError> {
        self.requests.lock().unwrap().push(request.clone());
        let turn = self
            .turns
            .lock()
            .unwrap()
            .pop_front()
            .expect("provider: no queued turn for this call");
        match turn {
            Turn::Error => Err(ProviderError::Connection("mock recall failure".to_string())),
            Turn::Events(events) => {
                let (tx, rx) = mpsc::channel(64);
                tokio::spawn(async move {
                    for event in events {
                        let _ = tx.send(event).await;
                    }
                });
                Ok(rx)
            }
        }
    }
}

#[derive(Default)]
struct RecordingSink {
    stream_starts: Mutex<Vec<String>>,
    infos: Mutex<Vec<String>>,
}

impl OutputSink for RecordingSink {
    fn emit_text_delta(&self, _: &str, _: &str) {}
    fn emit_thinking(&self, _: &str, _: &str) {}
    fn emit_tool_call(&self, _: &str, _: &str, _: &str) {}
    fn emit_tool_result(&self, _: &str, _: &str, _: bool, _: &str) {}
    fn emit_stream_start(&self, msg_id: &str) {
        self.stream_starts.lock().unwrap().push(msg_id.to_string());
    }
    fn emit_stream_end(&self, _: &str, _: usize, _: u64, _: u64, _: u64, _: u64) {}
    fn emit_error(&self, _: &str) {}
    fn emit_info(&self, msg: &str) {
        self.infos.lock().unwrap().push(msg.to_string());
    }
}

fn reply_turn(text: &str, input_tokens: u64, output_tokens: u64) -> Turn {
    Turn::Events(vec![
        LlmEvent::TextDelta(text.to_string()),
        LlmEvent::Done {
            stop_reason: StopReason::EndTurn,
            usage: TokenUsage {
                input_tokens,
                output_tokens,
                ..Default::default()
            },
        },
    ])
}

fn recall_turn(selected: &[&str], input_tokens: u64) -> Turn {
    let reply = serde_json::json!({ "selected": selected }).to_string();
    Turn::Events(vec![
        LlmEvent::TextDelta(reply),
        LlmEvent::Done {
            stop_reason: StopReason::EndTurn,
            usage: TokenUsage {
                input_tokens,
                output_tokens: 12,
                ..Default::default()
            },
        },
    ])
}

fn tool_turn(calls: Vec<(&str, &str, serde_json::Value)>) -> Turn {
    let mut events = Vec::new();
    for (id, name, input) in calls {
        events.push(LlmEvent::ToolUse {
            id: id.to_string(),
            name: name.to_string(),
            input,
            extra: None,
        });
    }
    events.push(LlmEvent::Done {
        stop_reason: StopReason::ToolUse,
        usage: TokenUsage {
            input_tokens: 90,
            output_tokens: 20,
            ..Default::default()
        },
    });
    Turn::Events(events)
}

fn write_memory(dir: &Path, filename: &str, description: &str, body: &str) {
    let name = filename.trim_end_matches(".md").replace('_', " ");
    let content = format!("---\nname: {name}\ndescription: {description}\ntype: project\n---\n\n{body}");
    fs::write(dir.join(filename), content).expect("write memory file");
}

fn memory_dir(names: &[&str]) -> TempDir {
    let dir = TempDir::new().expect("temp dir");
    for filename in names {
        write_memory(
            dir.path(),
            filename,
            &format!("description of {filename}"),
            &format!("body of {filename}"),
        );
    }
    dir
}

fn build_engine(
    provider: Arc<RecordingProvider>,
    dir: &Path,
    registry: ToolRegistry,
    output: Arc<RecordingSink>,
    enabled: bool,
) -> AgentEngine {
    let mut config = test_config();
    config.memory_dir = Some(dir.to_path_buf());
    config.memory.recall.enabled = enabled;
    AgentEngine::new_with_provider(provider, config, registry, output, std::env::temp_dir())
}

fn last_user_text(request: &LlmRequest) -> String {
    let message = request
        .messages
        .iter()
        .rev()
        .find(|message| message.role == Role::User)
        .expect("request has a user message");
    message
        .content
        .iter()
        .filter_map(|block| match block {
            ContentBlock::Text { text } => Some(text.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn candidate_text(request: &LlmRequest) -> String {
    let ContentBlock::Text { text } = &request.messages[0].content[0] else {
        panic!("recall request must carry one text block");
    };
    text.clone()
}

// ── Tests ──────────────────────────────────────────────────────────────────

#[tokio::test]
async fn recall_first_run_injects_selected_memories_and_keeps_usage_clean() {
    let dir = memory_dir(&["feedback_x.md", "project_y.md", "project_z.md"]);
    let provider = Arc::new(RecordingProvider::new(vec![
        recall_turn(&["feedback_x.md"], 4_321),
        reply_turn("Main done", 100, 50),
    ]));
    let sink = Arc::new(RecordingSink::default());
    let mut engine = build_engine(provider.clone(), dir.path(), ToolRegistry::new(), sink.clone(), true);

    let result = engine
        .run("Please check how our tests handle the database", "msg-1")
        .await
        .expect("run succeeds");
    assert_eq!(result.text, "Main done");
    assert_eq!(result.usage.input_tokens, 100, "recall usage must not be counted");
    assert_eq!(result.usage.output_tokens, 50);

    let requests = provider.requests();
    assert_eq!(requests.len(), 2, "one recall side-query then one main request");

    let recall = &requests[0];
    assert!(recall.tools.is_empty(), "recall request must not advertise tools");
    assert_eq!(recall.messages.len(), 1, "recall request must carry no history");
    assert_eq!(recall.messages[0].role, Role::User);
    assert_eq!(recall.max_tokens, Some(128));
    assert!(recall.thinking.is_none());
    assert!(
        !recall.system.contains("Please check how our tests handle the database"),
        "recall system prompt must not contain the user query"
    );
    let recall_text = candidate_text(recall);
    assert!(recall_text.contains("feedback_x.md"), "{recall_text}");
    assert!(recall_text.contains("description of feedback_x.md"), "{recall_text}");
    assert!(
        !recall_text.contains("body of feedback_x.md"),
        "bodies are not sent to the side-query"
    );

    let main_request = &requests[1];
    let last_user = main_request
        .messages
        .iter()
        .rev()
        .find(|message| message.role == Role::User)
        .expect("main request user message");
    assert_eq!(
        last_user.content.len(),
        2,
        "recalled block is prepended before the user text"
    );
    let ContentBlock::Text { text: recalled } = &last_user.content[0] else {
        panic!("first block must be the recalled text block");
    };
    assert!(recalled.starts_with("<recalled_memories>\n"), "{recalled}");
    assert!(recalled.contains("### feedback_x.md —"), "{recalled}");
    assert!(recalled.contains("body of feedback_x.md"), "{recalled}");
    assert!(recalled.contains("(1 of 3 candidates;"), "{recalled}");
    assert!(recalled.ends_with("</recalled_memories>"), "{recalled}");
    let ContentBlock::Text { text: original } = &last_user.content[1] else {
        panic!("second block must be the original user text");
    };
    assert_eq!(original, "Please check how our tests handle the database");

    assert!(
        sink.infos.lock().unwrap().is_empty(),
        "recall must not emit output events: {:?}",
        sink.infos.lock().unwrap()
    );
    assert_eq!(
        sink.stream_starts.lock().unwrap().len(),
        1,
        "only the main stream starts"
    );
}

#[tokio::test]
async fn recall_skips_when_fewer_than_two_unshown_candidates_remain() {
    let dir = memory_dir(&["feedback_x.md", "project_y.md"]);
    let provider = Arc::new(RecordingProvider::new(vec![
        recall_turn(&["feedback_x.md"], 1_000),
        reply_turn("first", 100, 10),
        reply_turn("second", 110, 11),
    ]));
    let sink = Arc::new(RecordingSink::default());
    let mut engine = build_engine(provider.clone(), dir.path(), ToolRegistry::new(), sink, true);

    let first = engine
        .run("Please check how our tests handle the database", "msg-1")
        .await
        .expect("first run");
    assert_eq!(first.text, "first");
    let second = engine
        .run("Please check how our tests handle the database", "msg-2")
        .await
        .expect("second run");
    assert_eq!(second.text, "second");

    let requests = provider.requests();
    assert_eq!(
        requests.len(),
        3,
        "second run has only one remaining candidate and must not call recall"
    );
    let second_main = &requests[2];
    let last_user = second_main
        .messages
        .iter()
        .rev()
        .find(|message| message.role == Role::User)
        .expect("user message");
    assert_eq!(last_user.content.len(), 1, "no recalled block on the second run");
    assert!(!last_user_text(second_main).contains("<recalled_memories>"));
    assert_eq!(
        last_user_text(second_main),
        "Please check how our tests handle the database"
    );
}

#[tokio::test]
async fn recall_dedupes_memories_read_with_memory_tool_and_not_list() {
    let dir = memory_dir(&["feedback_x.md", "project_y.md", "project_z.md", "project_w.md"]);
    let mut registry = ToolRegistry::new();
    registry.register(Box::new(MemoryTool::new(dir.path().to_path_buf())));
    let provider = Arc::new(RecordingProvider::new(vec![
        // Run 1: recall selects feedback_x.md; main turn lists and reads project_y.md.
        recall_turn(&["feedback_x.md"], 1_000),
        tool_turn(vec![
            ("t1", "Memory", json!({"action": "list"})),
            ("t2", "Memory", json!({"action": "read", "filename": "project_y.md"})),
        ]),
        reply_turn("Done with tools", 120, 30),
        // Run 2: recall sees only the unshown files; then the main turn answers.
        recall_turn(&["project_z.md"], 1_100),
        reply_turn("Second", 130, 40),
    ]));
    let sink = Arc::new(RecordingSink::default());
    let mut engine = build_engine(provider.clone(), dir.path(), registry, sink, true);

    let first = engine
        .run("Please check how our tests handle the database", "msg-1")
        .await
        .expect("first run");
    assert_eq!(first.text, "Done with tools");

    let second = engine
        .run("Please check how our tests handle the database again", "msg-2")
        .await
        .expect("second run");
    assert_eq!(second.text, "Second");

    let requests = provider.requests();
    assert_eq!(requests.len(), 5, "3 calls for run 1, recall + main for run 2");
    let second_recall = &requests[3];
    let candidates = candidate_text(second_recall);
    assert!(
        !candidates.contains("feedback_x.md"),
        "injected memory must be excluded: {candidates}"
    );
    assert!(
        !candidates.contains("project_y.md"),
        "Memory read file must be excluded: {candidates}"
    );
    assert!(
        candidates.contains("project_z.md"),
        "Memory list must not mark files as shown: {candidates}"
    );
    assert!(candidates.contains("project_w.md"), "{candidates}");

    let second_main = &requests[4];
    let block = last_user_text(second_main);
    assert!(block.contains("<recalled_memories>"), "{block}");
    assert!(block.contains("(1 of 2 candidates;"), "{block}");
    assert!(block.contains("### project_z.md —"), "{block}");
    assert!(block.contains("body of project_z.md"), "{block}");
}

#[tokio::test]
async fn recall_failure_does_not_inject_or_fail_the_run() {
    let dir = memory_dir(&["feedback_x.md", "project_y.md", "project_z.md"]);
    let provider = Arc::new(RecordingProvider::new(vec![
        Turn::Error,
        reply_turn("Done after failure", 100, 50),
    ]));
    let sink = Arc::new(RecordingSink::default());
    let mut engine = build_engine(provider.clone(), dir.path(), ToolRegistry::new(), sink.clone(), true);

    let result = engine
        .run("Please check how our tests handle the database", "msg-1")
        .await
        .expect("run succeeds despite recall failure");
    assert_eq!(result.text, "Done after failure");
    assert_eq!(result.usage.input_tokens, 100);

    let requests = provider.requests();
    assert_eq!(requests.len(), 2);
    let main_request = &requests[1];
    let last_user = main_request
        .messages
        .iter()
        .rev()
        .find(|message| message.role == Role::User)
        .expect("user message");
    assert_eq!(last_user.content.len(), 1);
    assert_eq!(
        last_user_text(main_request),
        "Please check how our tests handle the database"
    );
    assert!(!last_user_text(main_request).contains("<recalled_memories>"));
    assert!(sink.infos.lock().unwrap().is_empty());
}

#[tokio::test]
async fn recall_is_off_by_default() {
    let dir = memory_dir(&["feedback_x.md", "project_y.md", "project_z.md"]);
    let provider = Arc::new(RecordingProvider::new(vec![reply_turn("Plain", 77, 10)]));
    let sink = Arc::new(RecordingSink::default());
    let mut engine = build_engine(provider.clone(), dir.path(), ToolRegistry::new(), sink, false);

    let result = engine
        .run("Please check how our tests handle the database", "msg-1")
        .await
        .expect("run succeeds");
    assert_eq!(result.text, "Plain");
    assert_eq!(result.usage.input_tokens, 77);
    let requests = provider.requests();
    assert_eq!(requests.len(), 1, "disabled recall must not issue a side-query");
    let last_user = requests[0]
        .messages
        .iter()
        .rev()
        .find(|message| message.role == Role::User)
        .expect("user message");
    assert_eq!(last_user.content.len(), 1);
    assert!(!last_user_text(&requests[0]).contains("<recalled_memories>"));
}

#[tokio::test]
async fn recall_is_skipped_for_system_turn_origin() {
    let dir = memory_dir(&["feedback_x.md", "project_y.md", "project_z.md"]);
    let provider = Arc::new(RecordingProvider::new(vec![reply_turn("Plain", 100, 10)]));
    let sink = Arc::new(RecordingSink::default());
    let mut engine = build_engine(provider.clone(), dir.path(), ToolRegistry::new(), sink, true);

    engine.set_next_turn_origin(TurnOrigin::System);
    let result = engine
        .run("Please check how our tests handle the database", "msg-1")
        .await
        .expect("run succeeds");
    assert_eq!(result.text, "Plain");
    let requests = provider.requests();
    assert_eq!(
        requests.len(),
        1,
        "system-origin turn must not issue a recall side-query"
    );
    let last_user = requests[0]
        .messages
        .iter()
        .rev()
        .find(|message| message.role == Role::User)
        .expect("user message");
    assert_eq!(last_user.content.len(), 1);
    assert!(!last_user_text(&requests[0]).contains("<recalled_memories>"));
}

#[tokio::test]
async fn recall_runs_for_explicit_user_turn_origin() {
    let dir = memory_dir(&["feedback_x.md", "project_y.md", "project_z.md"]);
    let provider = Arc::new(RecordingProvider::new(vec![
        recall_turn(&["feedback_x.md"], 1_000),
        reply_turn("Main", 100, 10),
    ]));
    let sink = Arc::new(RecordingSink::default());
    let mut engine = build_engine(provider.clone(), dir.path(), ToolRegistry::new(), sink, true);

    engine.set_next_turn_origin(TurnOrigin::User);
    let result = engine
        .run("Please check how our tests handle the database", "msg-1")
        .await
        .expect("run succeeds");
    assert_eq!(result.text, "Main");
    let requests = provider.requests();
    assert_eq!(requests.len(), 2, "user-origin turn triggers recall");
    assert!(requests[0].tools.is_empty());
    let main_user = requests[1]
        .messages
        .iter()
        .rev()
        .find(|message| message.role == Role::User)
        .expect("main user message");
    assert_eq!(main_user.content.len(), 2);
    let ContentBlock::Text { text } = &main_user.content[0] else {
        panic!("expected recalled block first");
    };
    assert!(text.starts_with("<recalled_memories>"), "{text}");
}

#[tokio::test]
async fn turn_origin_is_consumed_once() {
    let dir = memory_dir(&["feedback_x.md", "project_y.md", "project_z.md"]);
    let provider = Arc::new(RecordingProvider::new(vec![
        reply_turn("First", 100, 10),
        recall_turn(&["feedback_x.md"], 1_000),
        reply_turn("Second", 110, 11),
    ]));
    let sink = Arc::new(RecordingSink::default());
    let mut engine = build_engine(provider.clone(), dir.path(), ToolRegistry::new(), sink, true);

    engine.set_next_turn_origin(TurnOrigin::System);
    let first = engine
        .run("Please check how our tests handle the database", "msg-1")
        .await
        .expect("first run");
    assert_eq!(first.text, "First");
    assert_eq!(provider.requests().len(), 1, "system turn skipped recall");

    let second = engine
        .run("Please check how our tests handle the database again", "msg-2")
        .await
        .expect("second run");
    assert_eq!(second.text, "Second");
    let requests = provider.requests();
    assert_eq!(requests.len(), 3, "origin resets to User for the next run");
    assert!(requests[1].tools.is_empty(), "second run starts with a recall request");
    assert_eq!(requests[1].messages.len(), 1);
    let second_main = &requests[2];
    let user = second_main
        .messages
        .iter()
        .rev()
        .find(|message| message.role == Role::User)
        .expect("user message");
    assert_eq!(user.content.len(), 2);
    assert!(last_user_text(second_main).starts_with("<recalled_memories>"));
}

#[tokio::test]
async fn turn_origin_overwritten_to_user_before_run() {
    let dir = memory_dir(&["feedback_x.md", "project_y.md", "project_z.md"]);
    let provider = Arc::new(RecordingProvider::new(vec![
        recall_turn(&["feedback_x.md"], 1_000),
        reply_turn("Main", 100, 10),
    ]));
    let sink = Arc::new(RecordingSink::default());
    let mut engine = build_engine(provider.clone(), dir.path(), ToolRegistry::new(), sink, true);

    engine.set_next_turn_origin(TurnOrigin::System);
    engine.set_next_turn_origin(TurnOrigin::User);
    let result = engine
        .run("Please check how our tests handle the database", "msg-1")
        .await
        .expect("run succeeds");
    assert_eq!(result.text, "Main");
    let requests = provider.requests();
    assert_eq!(
        requests.len(),
        2,
        "the later User origin must overwrite the earlier System origin so recall runs"
    );
    assert!(requests[0].tools.is_empty(), "recall side-query must run");
    let main_user = requests[1]
        .messages
        .iter()
        .rev()
        .find(|message| message.role == Role::User)
        .expect("main user message");
    assert_eq!(main_user.content.len(), 2);
    let ContentBlock::Text { text } = &main_user.content[0] else {
        panic!("expected recalled block first");
    };
    assert!(text.starts_with("<recalled_memories>"), "{text}");
}

#[tokio::test]
async fn turn_origin_is_cleared_on_command_turn() {
    let dir = memory_dir(&["feedback_x.md", "project_y.md", "project_z.md"]);
    let provider = Arc::new(RecordingProvider::new(vec![
        recall_turn(&["feedback_x.md"], 1_000),
        reply_turn("After help", 100, 10),
    ]));
    let sink = Arc::new(RecordingSink::default());
    let mut engine = build_engine(provider.clone(), dir.path(), ToolRegistry::new(), sink, true);

    engine.set_next_turn_origin(TurnOrigin::System);
    engine.run("/help", "msg-cmd").await.expect("help command");
    assert!(
        provider.requests().is_empty(),
        "slash command must not reach the provider"
    );

    let result = engine
        .run("Please check how our tests handle the database", "msg-1")
        .await
        .expect("run succeeds");
    assert_eq!(result.text, "After help");
    let requests = provider.requests();
    assert_eq!(
        requests.len(),
        2,
        "command turn consumed the System origin; next run is User and recalls"
    );
    assert!(requests[0].tools.is_empty());
    let user = requests[1]
        .messages
        .iter()
        .rev()
        .find(|message| message.role == Role::User)
        .expect("user message");
    assert_eq!(user.content.len(), 2);
    assert!(last_user_text(&requests[1]).starts_with("<recalled_memories>"));
}

#[tokio::test]
async fn recall_short_query_is_skipped_without_provider_call() {
    let dir = memory_dir(&["feedback_x.md", "project_y.md", "project_z.md"]);
    let provider = Arc::new(RecordingProvider::new(vec![reply_turn("Plain reply", 60, 5)]));
    let sink = Arc::new(RecordingSink::default());
    let mut engine = build_engine(provider.clone(), dir.path(), ToolRegistry::new(), sink, true);

    let result = engine.run("继续", "msg-1").await.expect("run succeeds");
    assert_eq!(result.text, "Plain reply");
    assert_eq!(provider.requests().len(), 1, "short query must not trigger recall");
}
