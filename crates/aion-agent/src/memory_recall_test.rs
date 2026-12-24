use std::collections::HashSet;
use std::fs;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use aion_config::memory::MemoryRecallConfig;
use aion_providers::error::ProviderError;
use aion_providers::provider::LlmProvider;
use aion_types::llm::{LlmEvent, LlmRequest};
use aion_types::message::{ContentBlock, Message, Role, StopReason, TokenUsage};
use tempfile::TempDir;
use tokio::sync::mpsc;

use super::*;
use crate::cancel::CancelFlag;

// ── Helpers ─────────────────────────────────────────────────────────────────

fn write_memory_file(dir: &Path, filename: &str, description: &str, body: &str, mtime_secs: u64) {
    let name = filename.trim_end_matches(".md").replace('_', " ");
    let content = format!("---\nname: {name}\ndescription: {description}\ntype: project\n---\n\n{body}");
    let path = dir.join(filename);
    fs::write(&path, content).expect("write memory file");
    let file = fs::File::options().write(true).open(&path).expect("open memory file");
    file.set_modified(SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000 + mtime_secs))
        .expect("set mtime");
}

fn memory_dir_with(names: &[&str]) -> TempDir {
    let dir = TempDir::new().expect("temp dir");
    for (index, filename) in names.iter().enumerate() {
        write_memory_file(
            dir.path(),
            filename,
            &format!("description for {filename}"),
            &format!("body of {filename}"),
            60 + index as u64,
        );
    }
    dir
}

fn enabled_config() -> MemoryRecallConfig {
    MemoryRecallConfig {
        enabled: true,
        ..Default::default()
    }
}

fn reply_events(text: &str) -> Vec<LlmEvent> {
    vec![
        LlmEvent::TextDelta(text.to_string()),
        LlmEvent::Done {
            stop_reason: StopReason::EndTurn,
            usage: TokenUsage {
                input_tokens: 4_321,
                output_tokens: 12,
                ..Default::default()
            },
        },
    ]
}

enum MockBehavior {
    Events(Vec<LlmEvent>),
    Error,
    Delayed { delay_ms: u64, events: Vec<LlmEvent> },
    Hang,
}

struct MockProvider {
    behavior: MockBehavior,
    calls: Mutex<Vec<LlmRequest>>,
}

impl MockProvider {
    fn reply(text: &str) -> Self {
        Self {
            behavior: MockBehavior::Events(reply_events(text)),
            calls: Mutex::new(Vec::new()),
        }
    }

    fn events(events: Vec<LlmEvent>) -> Self {
        Self {
            behavior: MockBehavior::Events(events),
            calls: Mutex::new(Vec::new()),
        }
    }

    fn error() -> Self {
        Self {
            behavior: MockBehavior::Error,
            calls: Mutex::new(Vec::new()),
        }
    }

    fn delayed(delay_ms: u64, text: &str) -> Self {
        Self {
            behavior: MockBehavior::Delayed {
                delay_ms,
                events: reply_events(text),
            },
            calls: Mutex::new(Vec::new()),
        }
    }

    fn hang() -> Self {
        Self {
            behavior: MockBehavior::Hang,
            calls: Mutex::new(Vec::new()),
        }
    }

    fn calls(&self) -> Vec<LlmRequest> {
        self.calls.lock().unwrap().clone()
    }
}

#[async_trait::async_trait]
impl LlmProvider for MockProvider {
    async fn stream(&self, request: &LlmRequest) -> Result<mpsc::Receiver<LlmEvent>, ProviderError> {
        self.calls.lock().unwrap().push(request.clone());
        let (tx, rx) = mpsc::channel(16);
        match &self.behavior {
            MockBehavior::Error => return Err(ProviderError::Connection("mock failure".to_string())),
            MockBehavior::Events(events) => {
                let events = events.clone();
                tokio::spawn(async move {
                    for event in events {
                        let _ = tx.send(event).await;
                    }
                });
            }
            MockBehavior::Delayed { delay_ms, events } => {
                let delay = *delay_ms;
                let events = events.clone();
                tokio::spawn(async move {
                    tokio::time::sleep(Duration::from_millis(delay)).await;
                    for event in events {
                        let _ = tx.send(event).await;
                    }
                });
            }
            MockBehavior::Hang => {
                tokio::spawn(async move {
                    let _keep = tx;
                    tokio::time::sleep(Duration::from_secs(60)).await;
                });
            }
        }
        Ok(rx)
    }
}

fn header(filename: &str, description: &str) -> MemoryHeader {
    MemoryHeader {
        filename: filename.to_string(),
        file_path: Path::new("/memory").join(filename),
        mtime: chrono::DateTime::parse_from_rfc3339("2026-01-01T00:00:00Z")
            .unwrap()
            .with_timezone(&chrono::Utc),
        description: Some(description.to_string()),
        memory_type: Some(aion_memory::types::MemoryType::Project),
    }
}

fn entry(filename: &str, body: &str) -> RecalledEntry {
    RecalledEntry {
        filename: filename.to_string(),
        name: format!("name of {filename}"),
        memory_type: Some("project".to_string()),
        description: Some(format!("desc of {filename}")),
        body: body.to_string(),
    }
}

// ── Candidate set ───────────────────────────────────────────────────────────

#[test]
fn candidates_empty_or_missing_directory_yields_nothing() {
    let dir = TempDir::new().unwrap();
    let empty = candidates_for_recall(dir.path(), &HashSet::new(), 50).unwrap();
    assert_eq!(empty.scanned, 0);
    assert!(empty.candidates.is_empty());

    let missing = dir.path().join("does-not-exist");
    let none = candidates_for_recall(&missing, &HashSet::new(), 50).unwrap();
    assert_eq!(none.scanned, 0);
    assert!(none.candidates.is_empty());
}

#[test]
fn candidates_exclude_index_and_respect_order_shown_and_limit() {
    let dir = TempDir::new().unwrap();
    fs::write(dir.path().join("MEMORY.md"), "- [memo](feedback_x.md) — index\n").unwrap();
    for index in 0..36 {
        write_memory_file(
            dir.path(),
            &format!("project_item_{index:02}.md"),
            &format!("desc {index}"),
            "body",
            100 + index as u64 * 60,
        );
    }
    let all = candidates_for_recall(dir.path(), &HashSet::new(), 50).unwrap();
    assert_eq!(all.scanned, 36, "MEMORY.md must not be scanned as a memory");
    assert_eq!(all.candidates.len(), 36);
    assert_eq!(all.candidates[0].filename, "project_item_35.md", "newest first");
    assert_eq!(all.candidates[35].filename, "project_item_00.md");

    let capped = candidates_for_recall(dir.path(), &HashSet::new(), 10).unwrap();
    assert_eq!(capped.scanned, 36);
    assert_eq!(capped.candidates.len(), 10);
    assert_eq!(capped.candidates[0].filename, "project_item_35.md");
    assert_eq!(capped.candidates[9].filename, "project_item_26.md");

    let mut shown = HashSet::new();
    shown.insert("project_item_35.md".to_string());
    shown.insert("project_item_34.md".to_string());
    let filtered = candidates_for_recall(dir.path(), &shown, 50).unwrap();
    assert_eq!(filtered.scanned, 36);
    assert_eq!(filtered.candidates.len(), 34);
    assert!(
        filtered
            .candidates
            .iter()
            .all(|header| !shown.contains(&header.filename))
    );
    assert_eq!(filtered.candidates[0].filename, "project_item_33.md");
}

// ── Request body ────────────────────────────────────────────────────────────

#[test]
fn recall_request_is_lightweight_and_separates_system_from_query() {
    let candidates = vec![
        header("project_a.md", "first description"),
        header("feedback_b.md", "second"),
    ];
    let query = "Please explain the auth rewrite decision";
    let request = build_recall_request("test-model", &candidates, query, 5);
    assert_eq!(request.model, "test-model");
    assert!(
        !request.system.contains(query),
        "system must not contain the user query"
    );
    assert!(!request.system.contains("first description"));
    assert!(request.tools.is_empty(), "recall query must not advertise tools");
    assert_eq!(request.max_tokens, Some(RECALL_MAX_TOKENS));
    assert!(request.thinking.is_none());
    assert!(request.reasoning_effort.is_none());
    assert_eq!(request.messages.len(), 1);
    assert_eq!(request.messages[0].role, Role::User);
    let ContentBlock::Text { text } = &request.messages[0].content[0] else {
        panic!("expected a single text block");
    };
    assert!(
        text.contains("- [project] project_a.md (2026-01-01T00:00:00): first description"),
        "{text}"
    );
    assert!(
        text.contains("- [project] feedback_b.md (2026-01-01T00:00:00): second"),
        "{text}"
    );
    assert!(
        text.contains("## User request\nPlease explain the auth rewrite decision"),
        "{text}"
    );
    assert!(!text.contains("body of"), "{text}");
}

#[test]
fn recall_request_truncates_long_candidate_lines() {
    let long_description = "d".repeat(400);
    let candidates = vec![header("project_long.md", &long_description)];
    let request = build_recall_request("m", &candidates, "query text", 5);
    let ContentBlock::Text { text } = &request.messages[0].content[0] else {
        panic!("expected text");
    };
    let candidate_line = text.lines().find(|line| line.starts_with("- [project]")).unwrap();
    assert_eq!(candidate_line.chars().count(), MAX_CANDIDATE_LINE_CHARS);
}

// ── Parsing and validation ──────────────────────────────────────────────────

fn allowed() -> Vec<String> {
    vec![
        "project_a.md".to_string(),
        "feedback_b.md".to_string(),
        "project_c.md".to_string(),
    ]
}

#[test]
fn parse_accepts_plain_fenced_and_surrounded_json() {
    let allowed = allowed();
    assert_eq!(
        parse_recall_reply(r#"{"selected":["project_a.md"]}"#, &allowed, 5),
        RecallParseOutcome::Selected(vec!["project_a.md".to_string()])
    );
    assert_eq!(
        parse_recall_reply("```json\n{\"selected\": [\"feedback_b.md\"]}\n```", &allowed, 5),
        RecallParseOutcome::Selected(vec!["feedback_b.md".to_string()])
    );
    assert_eq!(
        parse_recall_reply(
            "Sure! {\"selected\":[\"project_c.md\",\"project_a.md\"]} hope this helps",
            &allowed,
            5
        ),
        RecallParseOutcome::Selected(vec!["project_c.md".to_string(), "project_a.md".to_string()])
    );
}

#[test]
fn parse_falls_back_to_line_list() {
    let allowed = allowed();
    assert_eq!(
        parse_recall_reply("- project_a.md\n- feedback_b.md", &allowed, 5),
        RecallParseOutcome::Selected(vec!["project_a.md".to_string(), "feedback_b.md".to_string()])
    );
    assert_eq!(
        parse_recall_reply("feedback_b.md", &allowed, 5),
        RecallParseOutcome::Selected(vec!["feedback_b.md".to_string()])
    );
}

#[test]
fn parse_rejects_unparseable_or_malformed_replies() {
    let allowed = allowed();
    assert_eq!(parse_recall_reply("", &allowed, 5), RecallParseOutcome::ParseError);
    assert_eq!(
        parse_recall_reply("no relevant memories were found", &allowed, 5),
        RecallParseOutcome::ParseError
    );
    assert_eq!(
        parse_recall_reply(r#"{"selected":"project_a.md"}"#, &allowed, 5),
        RecallParseOutcome::ParseError
    );
    assert_eq!(
        parse_recall_reply(r#"{"other":["project_a.md"]}"#, &allowed, 5),
        RecallParseOutcome::ParseError
    );
    assert_eq!(
        parse_recall_reply("{\"selected\": [\"project_a.md\"]", &allowed, 5),
        RecallParseOutcome::ParseError
    );
}

#[test]
fn parse_empty_selection_is_selected_empty() {
    assert_eq!(
        parse_recall_reply(r#"{"selected":[]}"#, &allowed(), 5),
        RecallParseOutcome::Selected(Vec::new())
    );
}

#[test]
fn parse_dedupes_caps_and_enforces_whitelist() {
    let allowed = vec![
        "a.md".to_string(),
        "b.md".to_string(),
        "c.md".to_string(),
        "d.md".to_string(),
        "e.md".to_string(),
        "f.md".to_string(),
        "g.md".to_string(),
    ];
    assert_eq!(
        parse_recall_reply(r#"{"selected":["b.md","b.md","a.md"]}"#, &allowed, 5),
        RecallParseOutcome::Selected(vec!["b.md".to_string(), "a.md".to_string()])
    );
    assert_eq!(
        parse_recall_reply(
            r#"{"selected":["a.md","b.md","c.md","d.md","e.md","f.md","g.md"]}"#,
            &allowed,
            5
        ),
        RecallParseOutcome::Selected(vec![
            "a.md".to_string(),
            "b.md".to_string(),
            "c.md".to_string(),
            "d.md".to_string(),
            "e.md".to_string()
        ])
    );
    assert_eq!(
        parse_recall_reply(r#"{"selected":["unknown.md","a.md"]}"#, &allowed, 5),
        RecallParseOutcome::Selected(vec!["a.md".to_string()])
    );
    assert_eq!(
        parse_recall_reply(r#"{"selected":["A.MD"]}"#, &allowed, 5),
        RecallParseOutcome::NoValidSelection { raw_count: 1 }
    );
    assert_eq!(
        parse_recall_reply(r#"{"selected":["MEMORY.md"]}"#, &allowed, 5),
        RecallParseOutcome::NoValidSelection { raw_count: 1 }
    );
    assert_eq!(
        parse_recall_reply(r#"{"selected":["MEMORY.md","a.md"]}"#, &allowed, 5),
        RecallParseOutcome::Selected(vec!["a.md".to_string()])
    );
    assert_eq!(
        parse_recall_reply(r#"{"selected":["../a.md"]}"#, &allowed, 5),
        RecallParseOutcome::NoValidSelection { raw_count: 1 }
    );
}

// ── Injection formatting ────────────────────────────────────────────────────

#[test]
fn formatting_wraps_entries_and_header_counts() {
    let entries = vec![
        entry("project_a.md", "first body"),
        entry("feedback_b.md", "second body"),
    ];
    let formatted = format_recalled_memories(&entries, 4, 2_000, 8_000);
    let block = formatted.text.expect("block");
    assert!(block.starts_with("<recalled_memories>\n"), "{block}");
    assert!(block.ends_with("</recalled_memories>"), "{block}");
    assert!(block.contains("(2 of 4 candidates;"), "{block}");
    assert!(
        block.contains(
            "### project_a.md — name of project_a.md (project)\nDescription: desc of project_a.md\nfirst body"
        )
    );
    assert!(block.contains(
        "### feedback_b.md — name of feedback_b.md (project)\nDescription: desc of feedback_b.md\nsecond body"
    ));
    assert_eq!(
        formatted.injected,
        vec!["project_a.md".to_string(), "feedback_b.md".to_string()]
    );
    assert_eq!(formatted.dropped, 0);
}

#[test]
fn formatting_truncates_bodies_on_char_boundaries() {
    let body = "你好🙂".repeat(90); // 270 chars, multi-byte
    let entries = vec![entry("project_unicode.md", &body)];
    let formatted = format_recalled_memories(&entries, 1, 200, 8_000);
    let block = formatted.text.expect("block");
    assert!(block.contains(BODY_TRUNCATION_SUFFIX), "{block}");
    let prefix = block
        .split(
            "### project_unicode.md — name of project_unicode.md (project)\nDescription: desc of project_unicode.md\n",
        )
        .nth(1)
        .expect("entry body");
    let kept = prefix.split(BODY_TRUNCATION_SUFFIX).next().unwrap();
    assert_eq!(kept.chars().count(), 200);
    assert!(kept.chars().all(|ch| ch == '你' || ch == '好' || ch == '🙂'));
}

#[test]
fn formatting_drops_trailing_entries_when_over_total_budget() {
    let entries = vec![
        entry("a.md", &"a".repeat(150)),
        entry("b.md", &"b".repeat(150)),
        entry("c.md", &"c".repeat(150)),
    ];
    let two = format_recalled_memories(&entries[..2], 3, 2_000, 100_000)
        .text
        .expect("two-entry block");
    let limit = two.chars().count() + 5;
    let formatted = format_recalled_memories(&entries, 3, 2_000, limit);
    let block = formatted.text.expect("budgeted block");
    assert!(block.chars().count() <= limit);
    assert_eq!(formatted.injected, vec!["a.md".to_string(), "b.md".to_string()]);
    assert_eq!(formatted.dropped, 1);
    assert!(block.contains("(2 of 3 candidates;"), "{block}");
    assert!(!block.contains("c.md"), "{block}");
}

#[test]
fn formatting_returns_none_when_nothing_fits() {
    let entries = vec![entry("a.md", &"a".repeat(500))];
    let formatted = format_recalled_memories(&entries, 1, 2_000, 100);
    assert!(formatted.text.is_none());
    assert!(formatted.injected.is_empty());
    assert_eq!(formatted.dropped, 1);
}

// ── History rebuild ─────────────────────────────────────────────────────────

#[test]
fn parse_shown_rebuilds_filenames_from_history_blocks() {
    let history = vec![
        Message::new(
            Role::User,
            vec![
                ContentBlock::Text {
                    text: "<recalled_memories>\n(1 of 2 candidates)\n\n### project_a.md — Name (project)\nbody\n</recalled_memories>".to_string(),
                },
                ContentBlock::Text {
                    text: "user text".to_string(),
                },
            ],
        ),
        Message::new(
            Role::User,
            vec![ContentBlock::Text {
                text: "prefix <recalled_memories>\n### feedback_b.md — Other\nx\n</recalled_memories> suffix".to_string(),
            }],
        ),
        Message::new(
            Role::Assistant,
            vec![ContentBlock::Text {
                text: "no tags here".to_string(),
            }],
        ),
    ];
    let shown = parse_shown_from_messages(&history);
    assert_eq!(
        shown,
        ["project_a.md", "feedback_b.md"]
            .into_iter()
            .map(String::from)
            .collect()
    );

    let mut state = MemoryRecallState::default();
    state.rebuild_from_messages(&history);
    assert!(state.is_shown("project_a.md"));
    assert!(!state.is_shown("project_c.md"));
}

// ── End-to-end recall_for_request (mock provider) ──────────────────────────

#[tokio::test]
async fn recall_disabled_makes_no_provider_call() {
    let dir = memory_dir_with(&["project_a.md", "feedback_b.md", "project_c.md"]);
    let provider = MockProvider::reply(r#"{"selected":["project_a.md"]}"#);
    let mut state = MemoryRecallState::default();
    let result = recall_for_request(
        &provider,
        "m",
        Some(dir.path()),
        &MemoryRecallConfig::default(),
        &mut state,
        "a sufficiently long user query",
        None,
    )
    .await;
    assert!(result.is_none());
    assert!(provider.calls().is_empty());
    assert_eq!(state.calls(), 0);
}

#[tokio::test]
async fn recall_gates_skip_without_calling_provider() {
    let long_query = "please recall the project context for this work";

    // No memory directory.
    let provider = MockProvider::reply(r#"{"selected":["project_a.md"]}"#);
    let mut state = MemoryRecallState::default();
    let result = recall_for_request(&provider, "m", None, &enabled_config(), &mut state, long_query, None).await;
    assert!(result.is_none());
    assert!(provider.calls().is_empty());

    // Fewer than two candidates.
    let one = memory_dir_with(&["project_a.md"]);
    let result = recall_for_request(
        &provider,
        "m",
        Some(one.path()),
        &enabled_config(),
        &mut state,
        long_query,
        None,
    )
    .await;
    assert!(result.is_none());
    assert!(provider.calls().is_empty());

    // Short query.
    let three = memory_dir_with(&["project_a.md", "feedback_b.md", "project_c.md"]);
    let result = recall_for_request(
        &provider,
        "m",
        Some(three.path()),
        &enabled_config(),
        &mut state,
        "继续",
        None,
    )
    .await;
    assert!(result.is_none());
    assert!(provider.calls().is_empty());

    // Call budget exhausted.
    let mut budget_state = MemoryRecallState {
        calls: 1,
        ..Default::default()
    };
    let mut budget = enabled_config();
    budget.max_calls_per_session = 1;
    let result = recall_for_request(
        &provider,
        "m",
        Some(three.path()),
        &budget,
        &mut budget_state,
        long_query,
        None,
    )
    .await;
    assert!(result.is_none());
    assert!(provider.calls().is_empty());

    // Cancelled before the call.
    let cancel = CancelFlag::new();
    cancel.cancel();
    let result = recall_for_request(
        &provider,
        "m",
        Some(three.path()),
        &enabled_config(),
        &mut state,
        long_query,
        Some(&cancel),
    )
    .await;
    assert!(result.is_none());
    assert!(provider.calls().is_empty());
    assert_eq!(state.calls(), 0);
}

#[tokio::test]
async fn recall_all_shown_skips_without_call() {
    let dir = memory_dir_with(&["project_a.md", "feedback_b.md"]);
    let mut state = MemoryRecallState::default();
    state.mark_shown("project_a.md");
    state.mark_shown("feedback_b.md");
    let provider = MockProvider::reply(r#"{"selected":["project_a.md"]}"#);
    let result = recall_for_request(
        &provider,
        "m",
        Some(dir.path()),
        &enabled_config(),
        &mut state,
        "a sufficiently long user query",
        None,
    )
    .await;
    assert!(result.is_none());
    assert!(provider.calls().is_empty());
}

#[tokio::test]
async fn recall_cooldown_skips_and_counts_down() {
    let dir = memory_dir_with(&["project_a.md", "feedback_b.md", "project_c.md"]);
    let mut state = MemoryRecallState {
        cooldown_left: 2,
        ..Default::default()
    };
    let provider = MockProvider::reply(r#"{"selected":["project_a.md"]}"#);
    for expected_after in [1, 0] {
        let result = recall_for_request(
            &provider,
            "m",
            Some(dir.path()),
            &enabled_config(),
            &mut state,
            "a sufficiently long user query",
            None,
        )
        .await;
        assert!(result.is_none());
        assert_eq!(state.cooldown_left(), expected_after);
    }
    assert!(provider.calls().is_empty());
}

#[tokio::test]
async fn recall_injects_selected_memories_and_records_shown() {
    let dir = memory_dir_with(&["project_a.md", "feedback_b.md", "project_c.md", "project_d.md"]);
    let provider = MockProvider::reply(r#"{"selected":["feedback_b.md","project_a.md"]}"#);
    let mut state = MemoryRecallState::default();
    let block = recall_for_request(
        &provider,
        "m",
        Some(dir.path()),
        &enabled_config(),
        &mut state,
        "please recall the project context for this work",
        None,
    )
    .await
    .expect("block injected");
    assert!(block.contains("### feedback_b.md —"), "{block}");
    assert!(block.contains("### project_a.md —"), "{block}");
    assert!(block.contains("body of feedback_b.md"), "{block}");
    assert!(block.contains("(2 of 4 candidates;"), "{block}");
    assert!(state.is_shown("feedback_b.md"));
    assert!(state.is_shown("project_a.md"));
    assert!(!state.is_shown("project_c.md"));
    assert_eq!(state.calls(), 1);
    assert_eq!(state.cooldown_left(), 0);

    let calls = provider.calls();
    assert_eq!(calls.len(), 1);
    assert!(calls[0].tools.is_empty());
    // The next call must not offer the already-shown files again.
    let provider2 = MockProvider::reply(r#"{"selected":["project_c.md"]}"#);
    let block2 = recall_for_request(
        &provider2,
        "m",
        Some(dir.path()),
        &enabled_config(),
        &mut state,
        "please recall the project context for the next task",
        None,
    )
    .await
    .expect("second block injected");
    assert!(block2.contains("### project_c.md —"), "{block2}");
    let second_request = &provider2.calls()[0];
    let ContentBlock::Text { text: second_text } = &second_request.messages[0].content[0] else {
        panic!("expected text request");
    };
    assert!(second_text.contains("project_c.md"), "{second_text}");
    assert!(second_text.contains("project_d.md"), "{second_text}");
    assert!(!second_text.contains("project_a.md"), "{second_text}");
    assert!(!second_text.contains("feedback_b.md"), "{second_text}");
}

#[tokio::test]
async fn recall_empty_or_unparseable_reply_sets_cooldown() {
    let dir = memory_dir_with(&["project_a.md", "feedback_b.md", "project_c.md"]);
    let provider = MockProvider::reply(r#"{"selected":[]}"#);
    let mut state = MemoryRecallState::default();
    let result = recall_for_request(
        &provider,
        "m",
        Some(dir.path()),
        &enabled_config(),
        &mut state,
        "a sufficiently long user query",
        None,
    )
    .await;
    assert!(result.is_none());
    assert_eq!(state.cooldown_left(), EMPTY_SELECTION_COOLDOWN_TURNS);
    assert!(!state.is_shown("project_a.md"));
}

#[tokio::test]
async fn recall_handles_timeout_api_error_non_end_turn_and_cancel() {
    let dir = memory_dir_with(&["project_a.md", "feedback_b.md", "project_c.md"]);
    let query = "a sufficiently long user query";
    let mut short_timeout = enabled_config();
    short_timeout.timeout_ms = 20;

    // Timeout: provider delays past the configured limit.
    let slow = MockProvider::delayed(500, r#"{"selected":["project_a.md"]}"#);
    let mut state = MemoryRecallState::default();
    let result = recall_for_request(&slow, "m", Some(dir.path()), &short_timeout, &mut state, query, None).await;
    assert!(result.is_none());
    assert_eq!(state.calls(), 1);
    assert!(state.shown_is_empty());

    // API error.
    let failing = MockProvider::error();
    let mut state = MemoryRecallState::default();
    let result = recall_for_request(
        &failing,
        "m",
        Some(dir.path()),
        &enabled_config(),
        &mut state,
        query,
        None,
    )
    .await;
    assert!(result.is_none());
    assert!(state.shown_is_empty());

    // Non-EndTurn (MaxTokens) reply is discarded and counts as a parse error.
    let truncated = MockProvider::events(vec![
        LlmEvent::TextDelta("{\"selected\":[\"project_a.md\"]}".to_string()),
        LlmEvent::Done {
            stop_reason: StopReason::MaxTokens,
            usage: TokenUsage::default(),
        },
    ]);
    let mut state = MemoryRecallState::default();
    let result = recall_for_request(
        &truncated,
        "m",
        Some(dir.path()),
        &enabled_config(),
        &mut state,
        query,
        None,
    )
    .await;
    assert!(result.is_none());
    assert_eq!(state.cooldown_left(), EMPTY_SELECTION_COOLDOWN_TURNS);

    // Reply containing a tool call is discarded even with EndTurn.
    let tool_call = MockProvider::events(vec![
        LlmEvent::ToolUse {
            id: "t1".to_string(),
            name: "Memory".to_string(),
            input: serde_json::json!({"action":"read"}),
            extra: None,
        },
        LlmEvent::Done {
            stop_reason: StopReason::ToolUse,
            usage: TokenUsage::default(),
        },
    ]);
    let mut state = MemoryRecallState::default();
    let result = recall_for_request(
        &tool_call,
        "m",
        Some(dir.path()),
        &enabled_config(),
        &mut state,
        query,
        None,
    )
    .await;
    assert!(result.is_none());
    assert!(state.shown_is_empty());

    // Cancellation mid-wait.
    let hang = Arc::new(MockProvider::hang());
    let cancel = Arc::new(CancelFlag::new());
    let trigger = Arc::clone(&cancel);
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(30)).await;
        trigger.cancel();
    });
    let mut state = MemoryRecallState::default();
    let result = recall_for_request(
        hang.as_ref(),
        "m",
        Some(dir.path()),
        &enabled_config(),
        &mut state,
        query,
        Some(cancel.as_ref()),
    )
    .await;
    assert!(result.is_none());
    assert!(state.shown_is_empty());
}

#[tokio::test]
async fn recall_parse_error_and_invalid_selection_skip_without_shown() {
    let dir = memory_dir_with(&["project_a.md", "feedback_b.md", "project_c.md"]);
    for reply in [
        "sorry I cannot help with that",
        r#"{"selected":["not-a-candidate.md"]}"#,
    ] {
        let provider = MockProvider::reply(reply);
        let mut state = MemoryRecallState::default();
        let result = recall_for_request(
            &provider,
            "m",
            Some(dir.path()),
            &enabled_config(),
            &mut state,
            "a sufficiently long user query",
            None,
        )
        .await;
        assert!(result.is_none(), "reply {reply:?}");
        assert!(state.shown_is_empty());
        assert_eq!(state.cooldown_left(), EMPTY_SELECTION_COOLDOWN_TURNS);
    }
}

impl MemoryRecallState {
    fn shown_is_empty(&self) -> bool {
        self.shown.is_empty()
    }
}

#[test]
fn query_text_joins_text_blocks_and_ignores_other_blocks() {
    let blocks = vec![
        ContentBlock::Text {
            text: "first".to_string(),
        },
        ContentBlock::Image {
            image_url: aion_types::message::ImageUrl {
                url: "data:image/png;base64,AA==".to_string(),
            },
        },
        ContentBlock::Text {
            text: "second".to_string(),
        },
    ];
    assert_eq!(query_text(&blocks), "first\nsecond");
}
