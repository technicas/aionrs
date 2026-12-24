//! Engine integration tests for background session-memory extraction
//! (P5-1392 / p1386). Uses a routing mock provider: side-queries (no tools,
//! single user message) get a scripted notes reply; main turns get scripted
//! tool-use / final replies.

mod common;

use std::collections::VecDeque;
use std::fs;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use serde_json::json;
use tempfile::TempDir;
use tokio::sync::{Notify, mpsc};

use aion_agent::engine::AgentEngine;
use aion_agent::output::OutputSink;
use aion_agent::session::SessionManager;
use aion_providers::{LlmProvider, ProviderError};
use aion_tools::registry::ToolRegistry;
use aion_types::llm::{LlmEvent, LlmRequest};
use aion_types::message::{ContentBlock, StopReason, TokenUsage};

use common::{MockTool, test_config};

enum Turn {
    Events(Vec<LlmEvent>),
    Delayed { delay_ms: u64, events: Vec<LlmEvent> },
}

struct RoutingProvider {
    main_turns: Mutex<VecDeque<Turn>>,
    extraction_reply: String,
    extraction_usage: TokenUsage,
    /// When set, the side-query reply waits for this gate before streaming.
    extraction_gate: Option<Arc<Notify>>,
    /// When set, notified after the side-query stream has been closed (the
    /// sender is dropped), i.e. the extraction task can now finish parsing.
    extraction_done: Option<Arc<Notify>>,
    /// When set, summary requests on the session-notes path fail with
    /// `ProviderError::PromptTooLong`.
    ptl_on_notes_summary: bool,
    requests: Mutex<Vec<LlmRequest>>,
}

impl RoutingProvider {
    fn new(main_turns: Vec<Turn>, extraction_reply: &str) -> Self {
        Self {
            main_turns: Mutex::new(VecDeque::from(main_turns)),
            extraction_reply: extraction_reply.to_string(),
            extraction_usage: TokenUsage {
                input_tokens: 7_777,
                output_tokens: 55,
                ..Default::default()
            },
            extraction_gate: None,
            extraction_done: None,
            ptl_on_notes_summary: false,
            requests: Mutex::new(Vec::new()),
        }
    }

    fn with_extraction_gate(mut self, gate: Arc<Notify>) -> Self {
        self.extraction_gate = Some(gate);
        self
    }

    fn with_extraction_done(mut self, done: Arc<Notify>) -> Self {
        self.extraction_done = Some(done);
        self
    }

    fn with_notes_summary_ptl(mut self) -> Self {
        self.ptl_on_notes_summary = true;
        self
    }

    fn requests(&self) -> Vec<LlmRequest> {
        self.requests.lock().unwrap().clone()
    }
}

fn is_side_query(request: &LlmRequest) -> bool {
    request.tools.is_empty() && request.messages.len() == 1
}

#[async_trait]
impl LlmProvider for RoutingProvider {
    async fn stream(&self, request: &LlmRequest) -> Result<mpsc::Receiver<LlmEvent>, ProviderError> {
        self.requests.lock().unwrap().push(request.clone());
        let (tx, rx) = mpsc::channel(64);
        if is_side_query(request) {
            assert!(
                request.system.contains("session notes"),
                "unexpected side-query: {}",
                request.system
            );
            let events = vec![
                LlmEvent::TextDelta(self.extraction_reply.clone()),
                LlmEvent::Done {
                    stop_reason: StopReason::EndTurn,
                    usage: self.extraction_usage.clone(),
                },
            ];
            let gate = self.extraction_gate.clone();
            let done = self.extraction_done.clone();
            tokio::spawn(async move {
                if let Some(gate) = gate {
                    gate.notified().await;
                }
                for event in events {
                    let _ = tx.send(event).await;
                }
                drop(tx);
                if let Some(done) = done {
                    done.notify_one();
                }
            });
            return Ok(rx);
        }
        if self.ptl_on_notes_summary
            && request
                .messages
                .first()
                .is_some_and(|message| message_text(message).contains("Session notes covering"))
        {
            return Err(ProviderError::PromptTooLong(
                "scripted notes-path prompt too long".to_string(),
            ));
        }
        let turn = self
            .main_turns
            .lock()
            .unwrap()
            .pop_front()
            .expect("provider: no queued main turn");
        let (delay_ms, events) = match turn {
            Turn::Events(events) => (0u64, events),
            Turn::Delayed { delay_ms, events } => (delay_ms, events),
        };
        tokio::spawn(async move {
            if delay_ms > 0 {
                tokio::time::sleep(Duration::from_millis(delay_ms)).await;
            }
            for event in events {
                let _ = tx.send(event).await;
            }
        });
        Ok(rx)
    }
}

#[derive(Default)]
struct RecordingSink {
    infos: Mutex<Vec<String>>,
    stream_starts: Mutex<usize>,
}

impl OutputSink for RecordingSink {
    fn emit_text_delta(&self, _: &str, _: &str) {}
    fn emit_thinking(&self, _: &str, _: &str) {}
    fn emit_tool_call(&self, _: &str, _: &str, _: &str) {}
    fn emit_tool_result(&self, _: &str, _: &str, _: bool, _: &str) {}
    fn emit_stream_start(&self, _: &str) {
        *self.stream_starts.lock().unwrap() += 1;
    }
    fn emit_stream_end(&self, _: &str, _: usize, _: u64, _: u64, _: u64, _: u64) {}
    fn emit_error(&self, _: &str) {}
    fn emit_info(&self, msg: &str) {
        self.infos.lock().unwrap().push(msg.to_string());
    }
}

fn tool_turn(index: usize) -> Turn {
    Turn::Events(vec![
        LlmEvent::ToolUse {
            id: format!("call-{index}"),
            name: "echo".to_string(),
            input: json!({"index": index}),
            extra: None,
        },
        LlmEvent::Done {
            stop_reason: StopReason::ToolUse,
            usage: TokenUsage {
                input_tokens: 100,
                output_tokens: 20,
                ..Default::default()
            },
        },
    ])
}

fn final_turn(text: &str, delay_ms: u64) -> Turn {
    let events = vec![
        LlmEvent::TextDelta(text.to_string()),
        LlmEvent::Done {
            stop_reason: StopReason::EndTurn,
            usage: TokenUsage {
                input_tokens: 300,
                output_tokens: 40,
                ..Default::default()
            },
        },
    ];
    if delay_ms > 0 {
        Turn::Delayed { delay_ms, events }
    } else {
        Turn::Events(events)
    }
}

fn eight_tool_turns() -> Vec<Turn> {
    (0..8).map(tool_turn).collect()
}

fn build_engine(
    provider: Arc<RoutingProvider>,
    session_dir: &Path,
    sink: Arc<RecordingSink>,
    enabled: bool,
) -> AgentEngine {
    build_engine_with(provider, session_dir, sink, enabled, |_| {})
}

fn build_engine_with(
    provider: Arc<RoutingProvider>,
    session_dir: &Path,
    sink: Arc<RecordingSink>,
    enabled: bool,
    tune: impl FnOnce(&mut aion_config::session_memory::SessionMemoryConfig),
) -> AgentEngine {
    let mut config = test_config();
    config.session.enabled = true;
    config.session.directory = session_dir.to_string_lossy().into_owned();
    config.session.max_sessions = 5;
    config.session_memory.enabled = enabled;
    config.session_memory.update_every_tool_calls = 8;
    config.session_memory.min_new_messages = 4;
    tune(&mut config.session_memory);
    let mut registry = ToolRegistry::new();
    registry.register(Box::new(MockTool::new("echo", "tool-ok", false)));
    let mut engine = AgentEngine::new_with_provider(provider, config, registry, sink, std::env::temp_dir());
    engine
        .init_session("test-provider", "/workspace", Some("sm-sess-1"))
        .unwrap();
    engine
}

async fn wait_for_file(path: &Path) -> String {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    loop {
        if let Ok(content) = fs::read_to_string(path) {
            return content;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "session memory file was not written: {}",
            path.display()
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

fn message_text(message: &aion_types::message::Message) -> String {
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

fn request_text(request: &LlmRequest) -> String {
    request
        .messages
        .iter()
        .flat_map(|message| &message.content)
        .filter_map(|block| match block {
            ContentBlock::Text { text } => Some(text.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n")
}

#[tokio::test]
async fn extraction_runs_after_eight_tool_calls_and_does_not_leak_to_main_context() {
    let session_dir = TempDir::new().unwrap();
    let mut turns = eight_tool_turns();
    turns.push(final_turn("FINAL_OK_MARKER", 80));
    let provider = Arc::new(RoutingProvider::new(
        turns,
        "## Task\nEXTRACTED_NOTES_MARKER keep working\n## Progress\n8 tool calls",
    ));
    let sink = Arc::new(RecordingSink::default());
    let mut engine = build_engine(provider.clone(), session_dir.path(), sink.clone(), true);

    let result = engine
        .run("FIRST_PROMPT_MARKER please do the long task", "msg-1")
        .await
        .expect("run succeeds");
    assert_eq!(result.text, "FINAL_OK_MARKER");

    let manager = SessionManager::new(session_dir.path().to_path_buf(), 5);
    let notes_path = manager.session_memory_path("sm-sess-1");
    let raw = wait_for_file(&notes_path).await;
    let file: serde_json::Value = serde_json::from_str(&raw).expect("notes json");
    assert_eq!(file["version"], 1);
    assert_eq!(file["covered_through"], 17, "1 user + 8 rounds of 2 messages");
    assert_eq!(file["tool_calls_at_update"], 8);
    let notes = file["notes"].as_str().expect("notes string");
    assert!(notes.contains("EXTRACTED_NOTES_MARKER"), "{notes}");

    let requests = provider.requests();
    let side_queries: Vec<&LlmRequest> = requests.iter().filter(|r| is_side_query(r)).collect();
    assert_eq!(side_queries.len(), 1, "exactly one extraction side-query");
    let extraction = side_queries[0];
    assert!(!extraction.system.contains("FIRST_PROMPT_MARKER"));
    let extraction_user = request_text(extraction);
    assert!(
        extraction_user.contains("## Current notes\n(empty)"),
        "{extraction_user}"
    );
    assert!(
        extraction_user.contains("[user] FIRST_PROMPT_MARKER"),
        "{extraction_user}"
    );
    assert!(
        extraction_user.contains("[tool_result: echo] tool-ok"),
        "{extraction_user}"
    );

    let main_requests: Vec<&LlmRequest> = requests.iter().filter(|r| !is_side_query(r)).collect();
    assert_eq!(main_requests.len(), 9, "8 tool turns + 1 final turn");
    for main in &main_requests {
        assert!(
            !request_text(main).contains("EXTRACTED_NOTES_MARKER"),
            "session notes must never be injected into the main context"
        );
    }

    assert_eq!(result.usage.input_tokens, 8 * 100 + 300, "extraction usage not counted");
    assert_eq!(result.usage.output_tokens, 8 * 20 + 40);
    assert!(
        sink.infos.lock().unwrap().is_empty(),
        "extraction must not emit info events: {:?}",
        sink.infos.lock().unwrap()
    );
    assert_eq!(*sink.stream_starts.lock().unwrap(), 1);
}

#[tokio::test]
async fn compact_command_uses_fresh_notes_and_resets_them() {
    let session_dir = TempDir::new().unwrap();
    let final_answer = format!("{}FINAL_ANSWER_MARKER", "y".repeat(8_000));
    let mut turns = eight_tool_turns();
    turns.push(final_turn(&final_answer, 80));
    let long_notes = format!(
        "## Task\nEXTRACTED_NOTES_MARKER keep working on the long implementation task\n## Progress\n8 tool calls done; the work is progressing steadily and the remaining steps are tracked below\n## Decisions\nkeep the notes concise and accurate; preserve the marker text for verification\n## Files\nnone changed in this test run; the summary should mention the verified progress and pending work\n## Open items\nnone; the task is on track. {}",
        "extra notes context ".repeat(8)
    );
    // Next main-looking request is the /compact summary call.
    let good_summary = "Primary request: long task with many tool calls. Key details: the transcript shows eight tool rounds, their outputs, and the final answer. Files touched: none in this test. Pending work: none; verify notes were used.";
    turns.push(Turn::Events(vec![
        LlmEvent::TextDelta(format!("<summary>{good_summary}</summary>")),
        LlmEvent::Done {
            stop_reason: StopReason::EndTurn,
            usage: TokenUsage {
                input_tokens: 500,
                output_tokens: 120,
                ..Default::default()
            },
        },
    ]));
    let provider = Arc::new(RoutingProvider::new(turns, &long_notes));
    let sink = Arc::new(RecordingSink::default());
    let mut engine = build_engine_with(provider.clone(), session_dir.path(), sink.clone(), true, |sm| {
        sm.compact_keep_recent_tokens = 1_000;
        sm.compact_keep_recent_max_tokens = 2_000;
        sm.min_keep_text_messages = 1;
    });

    let result = engine
        .run("FIRST_PROMPT_MARKER please do the long task", "msg-1")
        .await
        .expect("first run succeeds");
    assert_eq!(result.text, final_answer);

    let manager = SessionManager::new(session_dir.path().to_path_buf(), 5);
    let notes_path = manager.session_memory_path("sm-sess-1");
    wait_for_file(&notes_path).await;

    engine.run("/compact", "msg-compact").await.expect("/compact succeeds");

    let requests = provider.requests();
    let summary_request = requests
        .iter()
        .find(|request| request.system.contains("summarizing conversations"))
        .expect("compact summary request");
    let first_text = match &summary_request.messages[0].content[0] {
        ContentBlock::Text { text } => text.clone(),
        other => panic!("expected text, got {other:?}"),
    };
    assert!(first_text.contains("EXTRACTED_NOTES_MARKER"), "{first_text}");
    assert!(first_text.contains("Recent conversation tail:"), "{first_text}");
    let request_body = request_text(summary_request);
    assert!(
        !request_body.contains("FIRST_PROMPT_MARKER"),
        "early history must be excluded on the notes path: {request_body}"
    );
    assert!(request_body.contains("FINAL_ANSWER_MARKER"));

    let infos = sink.infos.lock().unwrap();
    assert!(
        infos
            .iter()
            .any(|msg| msg.contains("Context compacted:") && msg.contains("(session notes)")),
        "expected session-notes compaction info, got {infos:?}"
    );

    assert!(!notes_path.exists(), "notes file must be cleared after compaction");
    let session = manager.load("sm-sess-1").expect("session state");
    let ContentBlock::Text { text: boundary } = &session.messages[0].content[0] else {
        panic!("expected boundary text");
    };
    let json = boundary
        .strip_prefix("[Conversation compacted]\n")
        .expect("boundary prefix");
    let metadata: aion_types::compact::CompactMetadata = serde_json::from_str(json).expect("metadata json");
    assert!(metadata.notes_used, "manual compact must record notes_used=true");
    assert_eq!(session.messages.len(), 2);
}

#[tokio::test]
async fn autocompact_automatically_uses_fresh_notes() {
    let session_dir = TempDir::new().unwrap();
    let final_answer = format!("{}FINAL_ANSWER_MARKER", "y".repeat(8_000));
    let mut turns = eight_tool_turns();
    turns.push(Turn::Delayed {
        delay_ms: 80,
        events: vec![
            LlmEvent::TextDelta(final_answer.clone()),
            LlmEvent::Done {
                stop_reason: StopReason::EndTurn,
                usage: TokenUsage {
                    input_tokens: 170_000,
                    output_tokens: 40,
                    ..Default::default()
                },
            },
        ],
    });
    let good_summary = "Primary request: long task with many tool calls. Key details: the transcript shows eight tool rounds, their outputs, the notes block, and the final answer. Files touched: none in this test. Pending work: none; verify notes were used.";
    turns.push(Turn::Events(vec![
        LlmEvent::TextDelta(format!("<summary>{good_summary}</summary>")),
        LlmEvent::Done {
            stop_reason: StopReason::EndTurn,
            usage: TokenUsage {
                input_tokens: 500,
                output_tokens: 120,
                ..Default::default()
            },
        },
    ]));
    turns.push(final_turn("AFTER_COMPACT", 0));
    let long_notes = format!(
        "## Task\nEXTRACTED_NOTES_MARKER keep working on the long implementation task\n## Progress\n8 tool calls done; the work is progressing steadily and the remaining steps are tracked below\n## Decisions\nkeep the notes concise and accurate; preserve the marker text for verification\n## Files\nnone changed in this test run; the summary should mention the verified progress and pending work\n## Open items\nnone; the task is on track. {}",
        "extra notes context ".repeat(8)
    );
    let provider = Arc::new(RoutingProvider::new(turns, &long_notes));
    let sink = Arc::new(RecordingSink::default());
    let mut engine = build_engine_with(provider.clone(), session_dir.path(), sink.clone(), true, |sm| {
        sm.compact_keep_recent_tokens = 1_000;
        sm.compact_keep_recent_max_tokens = 4_000;
        sm.min_keep_text_messages = 1;
    });

    let first = engine
        .run("FIRST_PROMPT_MARKER please do the long task", "msg-1")
        .await
        .expect("first run");
    assert_eq!(first.text, final_answer);
    let manager = SessionManager::new(session_dir.path().to_path_buf(), 5);
    let notes_path = manager.session_memory_path("sm-sess-1");
    wait_for_file(&notes_path).await;

    let second = engine
        .run("SECOND_PROMPT_MARKER continue", "msg-2")
        .await
        .expect("second run");
    assert_eq!(second.text, "AFTER_COMPACT");

    let requests = provider.requests();
    let summary_request = requests
        .iter()
        .find(|request| request.system.contains("summarizing conversations"))
        .expect("autocompact summary request");
    let first_text = match &summary_request.messages[0].content[0] {
        ContentBlock::Text { text } => text.clone(),
        other => panic!("expected text, got {other:?}"),
    };
    assert!(first_text.contains("EXTRACTED_NOTES_MARKER"), "{first_text}");
    assert!(first_text.contains("Recent conversation tail:"), "{first_text}");
    let body = request_text(summary_request);
    assert!(!body.contains("FIRST_PROMPT_MARKER"), "early history excluded: {body}");
    assert!(body.contains("FINAL_ANSWER_MARKER"));
    let infos = sink.infos.lock().unwrap();
    assert!(
        infos
            .iter()
            .any(|msg| msg.contains("Autocompact: summarized") && msg.contains("(session notes)")),
        "expected auto notes compaction info, got {infos:?}"
    );
    assert!(!notes_path.exists(), "notes file cleared after autocompact");
    let session = manager.load("sm-sess-1").expect("session state");
    let ContentBlock::Text { text: boundary } = &session.messages[0].content[0] else {
        panic!("boundary");
    };
    let metadata: aion_types::compact::CompactMetadata = serde_json::from_str(
        boundary
            .strip_prefix("[Conversation compacted]\n")
            .expect("boundary prefix"),
    )
    .expect("metadata");
    assert!(metadata.notes_used);
}

#[tokio::test(flavor = "current_thread")]
async fn compact_command_polls_extraction_finished_while_idle() {
    let session_dir = TempDir::new().unwrap();
    let final_answer = format!("{}FINAL_ANSWER_MARKER", "y".repeat(8_000));
    let mut turns = eight_tool_turns();
    turns.push(final_turn(&final_answer, 0));
    let good_summary = "Primary request: long task with many tool calls. Key details: the transcript shows eight tool rounds, their outputs, and the final answer. Files touched: none in this test. Pending work: none; verify notes were used.";
    turns.push(Turn::Events(vec![
        LlmEvent::TextDelta(format!("<summary>{good_summary}</summary>")),
        LlmEvent::Done {
            stop_reason: StopReason::EndTurn,
            usage: TokenUsage {
                input_tokens: 500,
                output_tokens: 120,
                ..Default::default()
            },
        },
    ]));
    let long_notes = format!(
        "## Task\nEXTRACTED_NOTES_MARKER keep working on the long implementation task\n## Progress\n8 tool calls done; the work is progressing steadily and the remaining steps are tracked below\n## Decisions\nkeep the notes concise and accurate; preserve the marker text for verification\n## Files\nnone changed in this test run; the summary should mention the verified progress and pending work\n## Open items\nnone; the task is on track. {}",
        "extra notes context ".repeat(8)
    );
    let gate = Arc::new(Notify::new());
    let extraction_done = Arc::new(Notify::new());
    let provider = Arc::new(
        RoutingProvider::new(turns, &long_notes)
            .with_extraction_gate(Arc::clone(&gate))
            .with_extraction_done(Arc::clone(&extraction_done)),
    );
    let sink = Arc::new(RecordingSink::default());
    let mut engine = build_engine_with(provider.clone(), session_dir.path(), sink.clone(), true, |sm| {
        sm.compact_keep_recent_tokens = 1_000;
        sm.compact_keep_recent_max_tokens = 2_000;
        sm.min_keep_text_messages = 1;
    });

    let result = engine
        .run("FIRST_PROMPT_MARKER please do the long task", "msg-1")
        .await
        .expect("first run succeeds");
    assert_eq!(result.text, final_answer);

    let manager = SessionManager::new(session_dir.path().to_path_buf(), 5);
    let notes_path = manager.session_memory_path("sm-sess-1");
    assert!(
        !notes_path.exists(),
        "gated extraction must still be in flight when the first run returns"
    );
    let side_queries = provider.requests().iter().filter(|r| is_side_query(r)).count();
    assert_eq!(side_queries, 1, "extraction scheduled during the first run");

    // Let the background extraction finish while the engine is idle: its
    // result sits uncollected in the in-flight receiver. `extraction_done`
    // fires after the side-query sender is dropped; on the current-thread
    // runtime the yields let the spawned extraction task run its synchronous
    // parse + oneshot send before `/compact` starts.
    gate.notify_one();
    extraction_done.notified().await;
    tokio::task::yield_now().await;
    tokio::task::yield_now().await;
    assert!(
        !notes_path.exists(),
        "idle period does not poll, so the notes file is not written yet"
    );

    engine.run("/compact", "msg-compact").await.expect("/compact succeeds");

    let requests = provider.requests();
    let summary_request = requests
        .iter()
        .find(|request| request.system.contains("summarizing conversations"))
        .expect("compact summary request");
    let first_text = message_text(&summary_request.messages[0]);
    assert!(first_text.contains("EXTRACTED_NOTES_MARKER"), "{first_text}");
    assert!(first_text.contains("Recent conversation tail:"), "{first_text}");
    let request_body = request_text(summary_request);
    assert!(
        !request_body.contains("FIRST_PROMPT_MARKER"),
        "notes completed while idle must be collected before /compact: {request_body}"
    );
    assert!(request_body.contains("FINAL_ANSWER_MARKER"));

    let infos = sink.infos.lock().unwrap();
    assert!(
        infos
            .iter()
            .any(|msg| msg.contains("Context compacted:") && msg.contains("(session notes)")),
        "expected session-notes compaction info, got {infos:?}"
    );
    assert!(!notes_path.exists(), "notes file must be cleared after compaction");
    let session = manager.load("sm-sess-1").expect("session state");
    let ContentBlock::Text { text: boundary } = &session.messages[0].content[0] else {
        panic!("expected boundary text");
    };
    let metadata: aion_types::compact::CompactMetadata = serde_json::from_str(
        boundary
            .strip_prefix("[Conversation compacted]\n")
            .expect("boundary prefix"),
    )
    .expect("metadata json");
    assert!(metadata.notes_used, "manual compact must record notes_used=true");
    assert_eq!(session.messages.len(), 2);
}

#[tokio::test]
async fn autocompact_notes_path_ptl_exhaustion_falls_back_to_full_history() {
    let session_dir = TempDir::new().unwrap();
    let final_answer = format!("{}FINAL_ANSWER_MARKER", "y".repeat(8_000));
    let mut turns = eight_tool_turns();
    turns.push(Turn::Delayed {
        delay_ms: 80,
        events: vec![
            LlmEvent::TextDelta(final_answer.clone()),
            LlmEvent::Done {
                stop_reason: StopReason::EndTurn,
                usage: TokenUsage {
                    input_tokens: 170_000,
                    output_tokens: 40,
                    ..Default::default()
                },
            },
        ],
    });
    let good_summary = "Primary request: long task with many tool calls. Key details: the transcript shows eight tool rounds, their outputs, the notes block, and the final answer. Files touched: none in this test. Pending work: none; verify notes were used.";
    turns.push(Turn::Events(vec![
        LlmEvent::TextDelta(format!("<summary>{good_summary}</summary>")),
        LlmEvent::Done {
            stop_reason: StopReason::EndTurn,
            usage: TokenUsage {
                input_tokens: 500,
                output_tokens: 120,
                ..Default::default()
            },
        },
    ]));
    turns.push(final_turn("AFTER_COMPACT", 0));
    let long_notes = format!(
        "## Task\nEXTRACTED_NOTES_MARKER keep working on the long implementation task\n## Progress\n8 tool calls done; the work is progressing steadily and the remaining steps are tracked below\n## Decisions\nkeep the notes concise and accurate; preserve the marker text for verification\n## Files\nnone changed in this test run; the summary should mention the verified progress and pending work\n## Open items\nnone; the task is on track. {}",
        "extra notes context ".repeat(8)
    );
    let provider = Arc::new(RoutingProvider::new(turns, &long_notes).with_notes_summary_ptl());
    let sink = Arc::new(RecordingSink::default());
    let mut engine = build_engine_with(provider.clone(), session_dir.path(), sink.clone(), true, |sm| {
        sm.compact_keep_recent_tokens = 1_000;
        sm.compact_keep_recent_max_tokens = 4_000;
        sm.min_keep_text_messages = 1;
    });

    let first = engine
        .run("FIRST_PROMPT_MARKER please do the long task", "msg-1")
        .await
        .expect("first run");
    assert_eq!(first.text, final_answer);
    let manager = SessionManager::new(session_dir.path().to_path_buf(), 5);
    let notes_path = manager.session_memory_path("sm-sess-1");
    wait_for_file(&notes_path).await;

    let second = engine
        .run("SECOND_PROMPT_MARKER continue", "msg-2")
        .await
        .expect("second run");
    assert_eq!(second.text, "AFTER_COMPACT");

    let requests = provider.requests();
    let summary_requests: Vec<&LlmRequest> = requests
        .iter()
        .filter(|request| request.system.contains("summarizing conversations"))
        .collect();
    let notes_requests: Vec<&LlmRequest> = summary_requests
        .iter()
        .copied()
        .filter(|request| message_text(&request.messages[0]).starts_with("Session notes covering"))
        .collect();
    let full_requests: Vec<&LlmRequest> = summary_requests
        .iter()
        .copied()
        .filter(|request| !message_text(&request.messages[0]).starts_with("Session notes covering"))
        .collect();
    assert!(!notes_requests.is_empty(), "notes path must be attempted first");
    for request in &notes_requests {
        let first_text = message_text(&request.messages[0]);
        assert!(
            first_text.contains("EXTRACTED_NOTES_MARKER"),
            "notes must never be dropped during PTL retries: {first_text}"
        );
        assert!(first_text.contains("Recent conversation tail:"), "{first_text}");
        assert!(
            !request_text(request).contains("FIRST_PROMPT_MARKER"),
            "early history must stay excluded on the notes path"
        );
    }
    assert_eq!(full_requests.len(), 1, "exactly one full-history fallback request");
    assert!(
        request_text(full_requests[0]).contains("FIRST_PROMPT_MARKER"),
        "fallback must send the full history"
    );

    let infos = sink.infos.lock().unwrap();
    assert!(
        infos
            .iter()
            .any(|msg| msg.contains("Autocompact: summarized") && !msg.contains("(session notes)")),
        "expected full-history compaction info without notes suffix, got {infos:?}"
    );
    assert!(!notes_path.exists(), "notes file cleared after compaction");
    let session = manager.load("sm-sess-1").expect("session state");
    let ContentBlock::Text { text: boundary } = &session.messages[0].content[0] else {
        panic!("boundary");
    };
    let metadata: aion_types::compact::CompactMetadata = serde_json::from_str(
        boundary
            .strip_prefix("[Conversation compacted]\n")
            .expect("boundary prefix"),
    )
    .expect("metadata");
    assert!(
        !metadata.notes_used,
        "full-history fallback must record notes_used=false"
    );
}

#[tokio::test]
async fn extraction_is_off_by_default_and_writes_no_file() {
    let session_dir = TempDir::new().unwrap();
    let mut turns = eight_tool_turns();
    turns.push(final_turn("PLAIN_DONE", 0));
    let provider = Arc::new(RoutingProvider::new(turns, "## Task\nSHOULD_NOT_RUN"));
    let sink = Arc::new(RecordingSink::default());
    let mut engine = build_engine(provider.clone(), session_dir.path(), sink, false);

    let result = engine
        .run("FIRST_PROMPT_MARKER please do the long task", "msg-1")
        .await
        .expect("run succeeds");
    assert_eq!(result.text, "PLAIN_DONE");
    tokio::time::sleep(Duration::from_millis(100)).await;

    let manager = SessionManager::new(session_dir.path().to_path_buf(), 5);
    assert!(!manager.session_memory_path("sm-sess-1").exists());
    let requests = provider.requests();
    assert!(
        requests.iter().all(|r| !is_side_query(r)),
        "no side-query when disabled"
    );
    assert_eq!(requests.len(), 9);
}

// ── Log-level guards for the notes-path fallback (P2-6 / P5-1481) ───────────

const GUARD_SUMMARY_BODY: &str = "Primary request: verify the session-notes fallback log level. \
Key details: the summary request falls back to the full conversation history and still passes the quality check. \
Files touched: none in this test. Pending work: none; verify the fallback log event.";

fn summary_turn(summary_body: &str) -> Turn {
    Turn::Events(vec![
        LlmEvent::TextDelta(format!("<summary>{summary_body}</summary>")),
        LlmEvent::Done {
            stop_reason: StopReason::EndTurn,
            usage: TokenUsage {
                input_tokens: 500,
                output_tokens: 120,
                ..Default::default()
            },
        },
    ])
}

#[derive(Default)]
struct CapturedLogs {
    events: Mutex<Vec<CapturedLogEvent>>,
}

struct CapturedLogEvent {
    level: String,
    message: String,
    fields: std::collections::HashMap<String, String>,
}

#[derive(Default)]
struct FieldCollector {
    fields: std::collections::HashMap<String, String>,
}

impl tracing::field::Visit for FieldCollector {
    fn record_str(&mut self, field: &tracing::field::Field, value: &str) {
        self.fields.insert(field.name().to_string(), value.to_string());
    }

    fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
        self.fields.insert(
            field.name().to_string(),
            format!("{value:?}").trim_matches('"').to_string(),
        );
    }

    fn record_u64(&mut self, field: &tracing::field::Field, value: u64) {
        self.fields.insert(field.name().to_string(), value.to_string());
    }
}

impl tracing::Subscriber for CapturedLogs {
    fn register_callsite(&self, _metadata: &'static tracing::Metadata<'static>) -> tracing::subscriber::Interest {
        // Thread-local subscribers: never cache interest globally.
        tracing::subscriber::Interest::sometimes()
    }

    fn enabled(&self, _metadata: &tracing::Metadata<'_>) -> bool {
        true
    }

    fn new_span(&self, _span: &tracing::span::Attributes<'_>) -> tracing::span::Id {
        tracing::span::Id::from_u64(1)
    }

    fn record(&self, _span: &tracing::span::Id, _values: &tracing::span::Record<'_>) {}

    fn record_follows_from(&self, _span: &tracing::span::Id, _follows: &tracing::span::Id) {}

    fn event(&self, event: &tracing::Event<'_>) {
        let mut collector = FieldCollector::default();
        event.record(&mut collector);
        let message = collector.fields.get("message").cloned().unwrap_or_default();
        self.events.lock().unwrap().push(CapturedLogEvent {
            level: event.metadata().level().to_string(),
            message,
            fields: collector.fields,
        });
    }

    fn enter(&self, _span: &tracing::span::Id) {}

    fn exit(&self, _span: &tracing::span::Id) {}
}

impl CapturedLogs {
    /// `(LEVEL, reason)` pairs of every "autocompact session notes fallback" event.
    fn notes_fallback_events(&self) -> Vec<(String, String)> {
        self.events
            .lock()
            .unwrap()
            .iter()
            .filter(|event| event.message == "autocompact session notes fallback")
            .map(|event| {
                (
                    event.level.clone(),
                    event.fields.get("reason").cloned().unwrap_or_default(),
                )
            })
            .collect()
    }
}

fn boundary_metadata(session: &aion_agent::session::Session) -> aion_types::compact::CompactMetadata {
    let ContentBlock::Text { text } = &session.messages[0].content[0] else {
        panic!("expected boundary text");
    };
    serde_json::from_str(
        text.strip_prefix("[Conversation compacted]\n")
            .expect("boundary prefix"),
    )
    .expect("metadata json")
}

#[tokio::test(flavor = "current_thread")]
async fn compact_disabled_logs_notes_fallback_at_debug_level() {
    let session_dir = TempDir::new().unwrap();
    let mut turns = eight_tool_turns();
    turns.push(final_turn("FINAL_DISABLED", 0));
    turns.push(summary_turn(GUARD_SUMMARY_BODY));
    let provider = Arc::new(RoutingProvider::new(turns, "## Task\nSHOULD_NOT_RUN"));
    let sink = Arc::new(RecordingSink::default());
    let mut engine = build_engine(provider.clone(), session_dir.path(), sink, false);

    let logs = Arc::new(CapturedLogs::default());
    let guard = tracing::subscriber::set_default(logs.clone());
    engine
        .run("FIRST_PROMPT_MARKER please do the long task", "msg-1")
        .await
        .expect("first run succeeds");
    engine.run("/compact", "msg-2").await.expect("/compact succeeds");
    drop(guard);

    let fallback = logs.notes_fallback_events();
    assert!(
        !fallback
            .iter()
            .any(|(level, reason)| level == "INFO" && reason == "disabled"),
        "disabled notes fallback must not log at INFO: {fallback:?}"
    );
    assert!(
        fallback
            .iter()
            .any(|(level, reason)| level == "DEBUG" && reason == "disabled"),
        "disabled notes fallback must log at DEBUG: {fallback:?}"
    );
    assert!(
        provider.requests().iter().all(|r| !is_side_query(r)),
        "disabled session memory must not start an extraction side-query"
    );
    let session = SessionManager::new(session_dir.path().to_path_buf(), 5)
        .load("sm-sess-1")
        .expect("session state");
    assert_eq!(
        session.messages.len(),
        2,
        "/compact must still succeed via full history"
    );
    assert!(!boundary_metadata(&session).notes_used);
}

#[tokio::test(flavor = "current_thread")]
async fn compact_without_notes_logs_fallback_at_info_level() {
    let session_dir = TempDir::new().unwrap();
    let turns = vec![
        final_turn("FIRST ANSWER", 0),
        final_turn("SECOND ANSWER", 0),
        summary_turn(GUARD_SUMMARY_BODY),
    ];
    let provider = Arc::new(RoutingProvider::new(turns, "## Task\nSHOULD_NOT_RUN"));
    let sink = Arc::new(RecordingSink::default());
    let mut engine = build_engine(provider.clone(), session_dir.path(), sink, true);

    let logs = Arc::new(CapturedLogs::default());
    let guard = tracing::subscriber::set_default(logs.clone());
    engine
        .run("FIRST_PROMPT_MARKER first turn", "msg-1")
        .await
        .expect("first run succeeds");
    engine
        .run("SECOND_PROMPT_MARKER second turn", "msg-2")
        .await
        .expect("second run succeeds");
    engine.run("/compact", "msg-3").await.expect("/compact succeeds");
    drop(guard);

    let fallback = logs.notes_fallback_events();
    assert!(
        fallback
            .iter()
            .any(|(level, reason)| level == "INFO" && reason == "no_notes"),
        "missing notes must still log the fallback at INFO: {fallback:?}"
    );
    assert!(
        !fallback
            .iter()
            .any(|(level, reason)| level == "DEBUG" && reason == "no_notes"),
        "only the disabled reason is downgraded to DEBUG: {fallback:?}"
    );
    assert!(provider.requests().iter().all(|r| !is_side_query(r)));
    let session = SessionManager::new(session_dir.path().to_path_buf(), 5)
        .load("sm-sess-1")
        .expect("session state");
    assert_eq!(session.messages.len(), 2);
    assert!(!boundary_metadata(&session).notes_used);
}

#[tokio::test(flavor = "current_thread")]
async fn autocompact_disabled_logs_notes_fallback_at_debug_level() {
    let session_dir = TempDir::new().unwrap();
    let first_turn = Turn::Events(vec![
        LlmEvent::TextDelta("FIRST ANSWER".to_string()),
        LlmEvent::Done {
            stop_reason: StopReason::EndTurn,
            usage: TokenUsage {
                input_tokens: 170_000,
                output_tokens: 40,
                ..Default::default()
            },
        },
    ]);
    let turns = vec![
        first_turn,
        summary_turn(GUARD_SUMMARY_BODY),
        final_turn("AFTER_COMPACT", 0),
    ];
    let provider = Arc::new(RoutingProvider::new(turns, "## Task\nSHOULD_NOT_RUN"));
    let sink = Arc::new(RecordingSink::default());
    let mut engine = build_engine(provider.clone(), session_dir.path(), sink.clone(), false);

    let logs = Arc::new(CapturedLogs::default());
    let guard = tracing::subscriber::set_default(logs.clone());
    engine
        .run("FIRST_PROMPT_MARKER please do the long task", "msg-1")
        .await
        .expect("first run succeeds");
    let second = engine
        .run("SECOND_PROMPT_MARKER continue", "msg-2")
        .await
        .expect("second run succeeds");
    drop(guard);
    assert_eq!(second.text, "AFTER_COMPACT");

    let fallback = logs.notes_fallback_events();
    assert!(
        !fallback
            .iter()
            .any(|(level, reason)| level == "INFO" && reason == "disabled"),
        "disabled autocompact fallback must not log at INFO: {fallback:?}"
    );
    assert!(
        fallback
            .iter()
            .any(|(level, reason)| level == "DEBUG" && reason == "disabled"),
        "disabled autocompact fallback must log at DEBUG: {fallback:?}"
    );
    let infos = sink.infos.lock().unwrap();
    assert!(
        infos
            .iter()
            .any(|msg| msg.contains("Autocompact: summarized") && !msg.contains("(session notes)")),
        "full-history autocompact must not report session notes: {infos:?}"
    );
    let session = SessionManager::new(session_dir.path().to_path_buf(), 5)
        .load("sm-sess-1")
        .expect("session state");
    assert!(!boundary_metadata(&session).notes_used);
}
