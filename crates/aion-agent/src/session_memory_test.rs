use std::fs;

use aion_config::session_memory::SessionMemoryConfig;
use aion_types::message::{ContentBlock, Message, Role};
use tempfile::TempDir;

use super::*;

fn text_message(role: Role, text: &str) -> Message {
    Message::new(role, vec![ContentBlock::Text { text: text.to_string() }])
}

fn big_text_message(role: Role, chars: usize) -> Message {
    text_message(role, &"x".repeat(chars))
}

fn enabled_config() -> SessionMemoryConfig {
    SessionMemoryConfig {
        enabled: true,
        ..Default::default()
    }
}

fn long_notes(chars: usize) -> String {
    "N".repeat(chars)
}

// ── State ───────────────────────────────────────────────────────────────────

#[test]
fn state_defaults_and_loaded_file_clamp_cursor() {
    let mut state = SessionMemoryState::default();
    assert!(state.notes_view().is_none());
    state.record_tool_calls(3);
    state.record_tool_calls(5);
    assert_eq!(state.tool_calls_since_update, 8);
    assert_eq!(state.tool_calls_total, 8);

    let file = SessionMemoryFile {
        version: SESSION_MEMORY_VERSION,
        updated_at: Utc::now(),
        covered_through: 99,
        tool_calls_at_update: 12,
        notes: "notes body".to_string(),
    };
    state.apply_loaded(file, 10);
    assert_eq!(state.covered_through, 10, "cursor clamps to the history length");
    assert_eq!(state.notes, "notes body");
    assert_eq!(state.tool_calls_since_update, 0);
    assert_eq!(state.tool_calls_total, 12);
}

#[test]
fn reset_after_compaction_clears_notes_and_cursor() {
    let mut state = SessionMemoryState {
        notes: "old notes".to_string(),
        covered_through: 50,
        tool_calls_since_update: 7,
        tool_calls_total: 30,
        updates_used: 4,
        in_flight: None,
    };
    state.reset_after_compaction(2);
    assert!(state.notes.is_empty());
    assert_eq!(state.covered_through, 2);
    assert_eq!(state.tool_calls_since_update, 0);
    assert_eq!(state.updates_used, 4, "session call budget is not refunded");
}

// ── File IO ─────────────────────────────────────────────────────────────────

#[test]
fn persist_load_and_clear_roundtrip() {
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("sessions").join("s1").join("session_memory.json");
    assert_eq!(load_session_memory_file(&path).unwrap(), None);

    let file = SessionMemoryFile {
        version: SESSION_MEMORY_VERSION,
        updated_at: Utc::now(),
        covered_through: 12,
        tool_calls_at_update: 9,
        notes: "## Task\nkeep going".to_string(),
    };
    persist_session_memory_file(&path, &file).expect("persist");
    let loaded = load_session_memory_file(&path).unwrap().expect("file exists");
    assert_eq!(loaded, file);
    assert!(
        !path.with_extension("json.tmp").exists(),
        "tmp file must be renamed away"
    );

    clear_session_memory_file(&path).expect("clear");
    assert!(!path.exists());
    clear_session_memory_file(&path).expect("clearing a missing file is fine");
}

#[test]
fn corrupt_notes_file_reports_parse_error() {
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("session_memory.json");
    fs::write(&path, "{not json").unwrap();
    assert_eq!(load_session_memory_file(&path), Err("parse_error"));
}

// ── Transcript rendering ───────────────────────────────────────────────────

#[test]
fn render_transcript_labels_roles_truncates_tools_and_skips_thinking() {
    let messages = vec![
        text_message(Role::User, "please run the build"),
        Message::new(
            Role::Assistant,
            vec![
                ContentBlock::Thinking {
                    thinking: "secret reasoning".to_string(),
                    signature: None,
                },
                ContentBlock::ToolUse {
                    id: "t1".to_string(),
                    name: "ExecCommand".to_string(),
                    input: serde_json::json!({"cmd": "cargo build"}),
                    extra: None,
                },
            ],
        ),
        Message::new(
            Role::User,
            vec![ContentBlock::ToolResult {
                tool_use_id: "t1".to_string(),
                content: "r".repeat(500),
                is_error: false,
            }],
        ),
    ];
    let transcript = render_transcript(&messages, 120);
    assert!(transcript.contains("[user] please run the build"), "{transcript}");
    assert!(transcript.contains("[tool_use: ExecCommand]"), "{transcript}");
    assert!(transcript.contains("[tool_result: ExecCommand] "), "{transcript}");
    assert!(!transcript.contains("secret reasoning"), "thinking must be skipped");
    let tool_line = transcript
        .lines()
        .find(|line| line.starts_with("[tool_result:"))
        .unwrap();
    let prefix = "[tool_result: ExecCommand] ";
    assert_eq!(tool_line[prefix.len()..].chars().count(), 120);
}

#[test]
fn delta_transcript_keeps_newest_chars_and_marks_omission() {
    let messages = vec![
        text_message(Role::User, &"a".repeat(200)),
        text_message(Role::Assistant, &"b".repeat(200)),
        text_message(Role::User, &"c".repeat(200)),
    ];
    assert_eq!(render_delta_transcript(&messages, 3, 100, 100), "");
    let full = render_delta_transcript(&messages, 1, 10_000, 100);
    assert!(full.contains("[assistant]"), "{full}");
    assert!(!full.contains("[user] aaa"), "{full}");

    let limited = render_delta_transcript(&messages, 0, 60, 100);
    assert!(limited.starts_with(TRANSCRIPT_OMITTED_MARKER), "{limited}");
    let kept = limited.strip_prefix(TRANSCRIPT_OMITTED_MARKER).unwrap();
    assert_eq!(kept.chars().count(), 60);
    assert!(kept.ends_with(&"c".repeat(50)), "newest text must survive: {kept}");
}

// ── Extraction request / reply ─────────────────────────────────────────────

#[test]
fn extract_request_is_lightweight_and_contains_no_history_objects() {
    let config = enabled_config();
    let request = build_extract_request("m", "old notes here", "NEW TRANSCRIPT", &config);
    assert_eq!(request.model, "m");
    assert!(request.tools.is_empty());
    assert_eq!(request.max_tokens, Some(EXTRACT_MAX_TOKENS));
    assert!(request.thinking.is_none());
    assert!(request.reasoning_effort.is_none());
    assert!(!request.system.contains("NEW TRANSCRIPT"));
    assert!(!request.system.contains("old notes here"));
    assert!(request.system.contains("4000"), "target note chars in system prompt");
    assert_eq!(request.messages.len(), 1);
    assert_eq!(request.messages[0].role, Role::User);
    let ContentBlock::Text { text } = &request.messages[0].content[0] else {
        panic!("expected text");
    };
    assert!(text.contains("## Current notes\nold notes here"), "{text}");
    assert!(text.contains("## New transcript\nNEW TRANSCRIPT"), "{text}");

    let empty_request = build_extract_request("m", "   ", "T", &config);
    let ContentBlock::Text { text } = &empty_request.messages[0].content[0] else {
        panic!("expected text");
    };
    assert!(text.contains("## Current notes\n(empty)"), "{text}");
}

#[test]
fn parse_notes_reply_strips_fences_and_rejects_empty() {
    assert_eq!(
        parse_notes_reply("  ## Task\nDo the thing\n", 6_000).unwrap(),
        ParsedNotes {
            text: "## Task\nDo the thing".to_string(),
            truncated: false,
        }
    );
    assert_eq!(
        parse_notes_reply("```markdown\n## Task\nFenced\n```", 6_000).unwrap(),
        ParsedNotes {
            text: "## Task\nFenced".to_string(),
            truncated: false,
        }
    );
    assert_eq!(parse_notes_reply("   \n\t", 6_000).unwrap_err().reason, "empty_reply");
    assert_eq!(parse_notes_reply("```\n```", 6_000).unwrap_err().reason, "empty_reply");
}

#[test]
fn parse_notes_reply_truncates_on_char_boundary() {
    let long = "你好🙂".repeat(100); // 300 chars
    let parsed = parse_notes_reply(&long, 200).unwrap();
    assert!(parsed.truncated);
    assert!(parsed.text.ends_with(NOTES_TRUNCATED_SUFFIX), "{}", parsed.text);
    let kept = parsed.text.strip_suffix(NOTES_TRUNCATED_SUFFIX).unwrap();
    assert_eq!(kept.chars().count(), 200);
    assert!(kept.chars().all(|ch| ch == '你' || ch == '好' || ch == '🙂'));
}

// ── Gates ──────────────────────────────────────────────────────────────────

#[test]
fn update_skip_reason_covers_every_gate() {
    let config = enabled_config();
    assert_eq!(
        update_skip_reason(&SessionMemoryConfig::default(), false, 99, 99, 0, false),
        Some("disabled")
    );
    assert_eq!(update_skip_reason(&config, true, 99, 99, 0, false), Some("in_flight"));
    assert_eq!(
        update_skip_reason(&config, false, 7, 99, 0, false),
        Some("below_threshold")
    );
    assert_eq!(
        update_skip_reason(&config, false, 8, 3, 0, false),
        Some("few_new_messages")
    );
    assert_eq!(update_skip_reason(&config, false, 8, 4, 20, false), Some("call_budget"));
    assert_eq!(update_skip_reason(&config, false, 8, 4, 0, true), Some("cancelled"));
    assert_eq!(update_skip_reason(&config, false, 8, 4, 0, false), None);

    let unlimited = SessionMemoryConfig {
        max_updates_per_session: 0,
        ..enabled_config()
    };
    assert_eq!(update_skip_reason(&unlimited, false, 8, 4, 9_999, false), None);
}

#[test]
fn notes_fallback_reason_reports_disabled_missing_and_stale() {
    let config = enabled_config();
    let notes = SessionNotes {
        notes: long_notes(500),
        covered_through: 10,
    };
    assert_eq!(
        notes_fallback_reason(&SessionMemoryConfig::default(), Some(&notes), 20),
        Some("disabled")
    );
    let no_use = SessionMemoryConfig {
        use_for_compaction: false,
        ..enabled_config()
    };
    assert_eq!(notes_fallback_reason(&no_use, Some(&notes), 20), Some("disabled"));
    assert_eq!(notes_fallback_reason(&config, None, 20), Some("no_notes"));
    let short = SessionNotes {
        notes: "tiny".to_string(),
        covered_through: 10,
    };
    assert_eq!(notes_fallback_reason(&config, Some(&short), 20), Some("no_notes"));
    assert_eq!(
        notes_fallback_reason(&config, Some(&notes), 51),
        Some("stale"),
        "10 + max_uncovered(40) < 51"
    );
    assert_eq!(notes_fallback_reason(&config, Some(&notes), 50), None);
    let ahead = SessionNotes {
        notes: long_notes(500),
        covered_through: 25,
    };
    assert_eq!(notes_fallback_reason(&config, Some(&ahead), 20), Some("stale"));
}

#[test]
fn select_recent_tail_respects_thresholds_and_min_text_messages() {
    let config = SessionMemoryConfig {
        compact_keep_recent_tokens: 1_000,
        compact_keep_recent_max_tokens: 3_000,
        min_keep_text_messages: 2,
        ..enabled_config()
    };
    // Each 4,000-char text is ~1,000 tokens (4 chars/token).
    let messages = vec![
        big_text_message(Role::User, 4_000),
        big_text_message(Role::Assistant, 4_000),
        big_text_message(Role::User, 4_000),
        big_text_message(Role::Assistant, 4_000),
    ];
    let selected = select_recent_tail(&messages, &config).expect("tail selected");
    assert_eq!(selected.start, 2);
    assert_eq!(selected.messages.len(), 2);
    assert!(selected.tokens >= 1_000);
    assert!(
        selected.messages[0]
            .content
            .iter()
            .all(|b| matches!(b, ContentBlock::Text { .. }))
    );

    let short = vec![
        big_text_message(Role::User, 4_000),
        big_text_message(Role::Assistant, 4_000),
    ];
    assert!(
        select_recent_tail(&short, &config).is_none(),
        "2 messages is not enough history"
    );

    let tight = SessionMemoryConfig {
        compact_keep_recent_tokens: 1_000,
        compact_keep_recent_max_tokens: 1_500,
        min_keep_text_messages: 2,
        ..enabled_config()
    };
    let tokens = vec![
        big_text_message(Role::User, 3_200),
        big_text_message(Role::Assistant, 3_200),
        big_text_message(Role::User, 3_200),
    ];
    assert!(
        select_recent_tail(&tokens, &tight).is_none(),
        "hard cap prevents reaching the text-message minimum"
    );
}

#[test]
fn select_recent_tail_does_not_count_boundary_or_tool_messages_as_text() {
    let config = SessionMemoryConfig {
        compact_keep_recent_tokens: 200,
        compact_keep_recent_max_tokens: 5_000,
        min_keep_text_messages: 2,
        ..enabled_config()
    };
    let messages = vec![
        text_message(Role::User, &format!("[Conversation compacted]\n{}", "b".repeat(800))),
        Message::new(
            Role::User,
            vec![ContentBlock::ToolResult {
                tool_use_id: "t1".to_string(),
                content: "r".repeat(800),
                is_error: false,
            }],
        ),
        big_text_message(Role::User, 400),
    ];
    assert!(
        select_recent_tail(&messages, &config).is_none(),
        "boundary and tool-result messages are not text messages"
    );
    let mut with_text = messages;
    with_text.push(big_text_message(Role::Assistant, 400));
    let selected = select_recent_tail(&with_text, &config).expect("two text messages at the tail");
    assert_eq!(selected.messages.len(), 2);
}

#[test]
fn select_notes_input_distinguishes_reasons() {
    let config = enabled_config();
    let messages = vec![
        big_text_message(Role::User, 4_000),
        big_text_message(Role::Assistant, 4_000),
        big_text_message(Role::User, 4_000),
    ];
    assert_eq!(select_notes_input(&config, None, &messages).err(), Some("no_notes"));
    let notes = SessionNotes {
        notes: long_notes(500),
        covered_through: 1,
    };
    assert_eq!(
        select_notes_input(&config, Some(&notes), &messages).err(),
        Some("short_history")
    );

    let long_config = SessionMemoryConfig {
        compact_keep_recent_tokens: 1_000,
        compact_keep_recent_max_tokens: 3_000,
        ..enabled_config()
    };
    let (selected_notes, tail) = match select_notes_input(&long_config, Some(&notes), &messages) {
        Ok(value) => value,
        Err(reason) => panic!("notes input should be selected, got {reason}"),
    };
    assert_eq!(selected_notes, long_notes(500));
    assert!(!tail.messages.is_empty());
    assert_eq!(tail.start, messages.len() - tail.messages.len());
    assert!(tail.tokens > 0);
}
