use super::*;

#[test]
fn defaults_are_disabled_and_match_spec() {
    let cfg = SessionMemoryConfig::default();
    assert!(!cfg.enabled);
    assert!(cfg.use_for_compaction);
    assert_eq!(cfg.update_every_tool_calls, 8);
    assert_eq!(cfg.min_new_messages, 4);
    assert_eq!(cfg.max_transcript_chars, 24_000);
    assert_eq!(cfg.max_tool_result_chars, 1_500);
    assert_eq!(cfg.target_note_chars, 4_000);
    assert_eq!(cfg.max_note_chars, 6_000);
    assert_eq!(cfg.extract_timeout_ms, 60_000);
    assert_eq!(cfg.max_updates_per_session, 20);
    assert_eq!(cfg.compact_keep_recent_tokens, 12_000);
    assert_eq!(cfg.compact_keep_recent_max_tokens, 20_000);
    assert_eq!(cfg.min_keep_text_messages, 2);
    assert_eq!(cfg.max_uncovered_messages, 40);
}

#[test]
fn deserializes_partial_table_with_defaults() {
    let cfg: SessionMemoryConfig = toml::from_str("enabled = true\nupdate_every_tool_calls = 5\n").unwrap();
    assert!(cfg.enabled);
    assert_eq!(cfg.update_every_tool_calls, 5);
    assert_eq!(cfg.min_new_messages, 4);
    assert_eq!(cfg.max_note_chars, 6_000);
    assert_eq!(cfg.max_uncovered_messages, 40);
}

#[test]
fn absent_table_uses_defaults() {
    let cfg: SessionMemoryConfig = toml::from_str("").unwrap();
    assert_eq!(cfg, SessionMemoryConfig::default());
    assert!(!cfg.enabled);
}

#[test]
fn clamped_low_values_are_raised() {
    let cfg = SessionMemoryConfig {
        enabled: true,
        use_for_compaction: true,
        update_every_tool_calls: 0,
        min_new_messages: 0,
        max_transcript_chars: 10,
        max_tool_result_chars: 1,
        target_note_chars: 10,
        max_note_chars: 10,
        extract_timeout_ms: 10,
        max_updates_per_session: 200,
        compact_keep_recent_tokens: 10,
        compact_keep_recent_max_tokens: 10,
        min_keep_text_messages: 99,
        max_uncovered_messages: 999,
    }
    .clamped();
    assert_eq!(
        cfg.update_every_tool_calls,
        SessionMemoryConfig::MIN_UPDATE_EVERY_TOOL_CALLS
    );
    assert_eq!(cfg.min_new_messages, SessionMemoryConfig::MIN_MIN_NEW_MESSAGES);
    assert_eq!(cfg.max_transcript_chars, SessionMemoryConfig::MIN_MAX_TRANSCRIPT_CHARS);
    assert_eq!(
        cfg.max_tool_result_chars,
        SessionMemoryConfig::MIN_MAX_TOOL_RESULT_CHARS
    );
    assert_eq!(cfg.target_note_chars, SessionMemoryConfig::MIN_TARGET_NOTE_CHARS);
    assert_eq!(cfg.max_note_chars, SessionMemoryConfig::MIN_MAX_NOTE_CHARS);
    assert_eq!(cfg.extract_timeout_ms, SessionMemoryConfig::MIN_EXTRACT_TIMEOUT_MS);
    assert_eq!(
        cfg.max_updates_per_session,
        SessionMemoryConfig::MAX_MAX_UPDATES_PER_SESSION
    );
    assert_eq!(
        cfg.compact_keep_recent_tokens,
        SessionMemoryConfig::MIN_COMPACT_KEEP_RECENT_TOKENS
    );
    assert_eq!(
        cfg.compact_keep_recent_max_tokens,
        SessionMemoryConfig::MIN_COMPACT_KEEP_RECENT_MAX_TOKENS
    );
    assert_eq!(
        cfg.min_keep_text_messages,
        SessionMemoryConfig::MAX_MIN_KEEP_TEXT_MESSAGES
    );
    assert_eq!(
        cfg.max_uncovered_messages,
        SessionMemoryConfig::MAX_MAX_UNCOVERED_MESSAGES
    );
}

#[test]
fn clamped_high_values_are_lowered() {
    let cfg = SessionMemoryConfig {
        enabled: true,
        use_for_compaction: false,
        update_every_tool_calls: 9_999,
        min_new_messages: 9_999,
        max_transcript_chars: 9_999_999,
        max_tool_result_chars: 9_999_999,
        target_note_chars: 9_999_999,
        max_note_chars: 9_999_999,
        extract_timeout_ms: 9_999_999,
        max_updates_per_session: 9_999,
        compact_keep_recent_tokens: 9_999_999,
        compact_keep_recent_max_tokens: 9_999_999,
        min_keep_text_messages: 9_999,
        max_uncovered_messages: 9_999,
    }
    .clamped();
    assert_eq!(
        cfg.update_every_tool_calls,
        SessionMemoryConfig::MAX_UPDATE_EVERY_TOOL_CALLS
    );
    assert_eq!(cfg.min_new_messages, SessionMemoryConfig::MAX_MIN_NEW_MESSAGES);
    assert_eq!(cfg.max_transcript_chars, SessionMemoryConfig::MAX_MAX_TRANSCRIPT_CHARS);
    assert_eq!(
        cfg.max_tool_result_chars,
        SessionMemoryConfig::MAX_MAX_TOOL_RESULT_CHARS
    );
    assert_eq!(cfg.target_note_chars, SessionMemoryConfig::MAX_TARGET_NOTE_CHARS);
    assert_eq!(cfg.max_note_chars, SessionMemoryConfig::MAX_MAX_NOTE_CHARS);
    assert_eq!(cfg.extract_timeout_ms, SessionMemoryConfig::MAX_EXTRACT_TIMEOUT_MS);
    assert_eq!(
        cfg.max_updates_per_session,
        SessionMemoryConfig::MAX_MAX_UPDATES_PER_SESSION
    );
    assert_eq!(
        cfg.compact_keep_recent_tokens,
        SessionMemoryConfig::MAX_COMPACT_KEEP_RECENT_TOKENS
    );
    assert_eq!(
        cfg.compact_keep_recent_max_tokens,
        SessionMemoryConfig::MAX_COMPACT_KEEP_RECENT_MAX_TOKENS
    );
    assert_eq!(
        cfg.min_keep_text_messages,
        SessionMemoryConfig::MAX_MIN_KEEP_TEXT_MESSAGES
    );
    assert_eq!(
        cfg.max_uncovered_messages,
        SessionMemoryConfig::MAX_MAX_UNCOVERED_MESSAGES
    );
}

#[test]
fn related_bounds_are_raised_to_keep_their_order() {
    let close = SessionMemoryConfig {
        enabled: true,
        target_note_chars: 5_000,
        max_note_chars: 2_000,
        compact_keep_recent_tokens: 20_000,
        compact_keep_recent_max_tokens: 5_000,
        ..Default::default()
    }
    .clamped();
    assert_eq!(close.max_note_chars, 5_000);
    assert_eq!(close.compact_keep_recent_max_tokens, 20_000);
}

#[test]
fn in_range_values_are_unchanged() {
    let cfg = SessionMemoryConfig {
        enabled: true,
        ..Default::default()
    };
    assert_eq!(cfg.clone().clamped(), cfg);
}

#[test]
fn project_session_memory_settings_are_ignored() {
    use crate::config::{ConfigFile, merge_config_files};

    let global = ConfigFile {
        session_memory: SessionMemoryConfig {
            enabled: true,
            update_every_tool_calls: 4,
            ..Default::default()
        },
        ..Default::default()
    };
    let project = ConfigFile {
        session_memory: SessionMemoryConfig {
            enabled: false,
            update_every_tool_calls: 9,
            ..Default::default()
        },
        ..Default::default()
    };
    let merged = merge_config_files(global.clone(), project);
    assert_eq!(merged.session_memory, global.session_memory);
    assert!(merged.session_memory.enabled);
    assert_eq!(merged.session_memory.update_every_tool_calls, 4);
}
