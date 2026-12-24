use super::*;

#[test]
fn defaults_are_disabled_and_documented() {
    let cfg = MemoryRecallConfig::default();
    assert!(!cfg.enabled, "memory recall must be off by default");
    assert_eq!(cfg.max_selected, 5);
    assert_eq!(cfg.max_candidates, 50);
    assert_eq!(cfg.max_body_chars, 2_000);
    assert_eq!(cfg.max_total_chars, 8_000);
    assert_eq!(cfg.timeout_ms, 5_000);
    assert_eq!(cfg.max_calls_per_session, 12);
    assert_eq!(MemoryConfig::default().recall, cfg);
}

#[test]
fn deserializes_partial_recall_table_with_defaults() {
    let cfg: MemoryConfig = toml::from_str(
        r#"
[recall]
enabled = true
max_selected = 3
timeout_ms = 900
"#,
    )
    .expect("memory config parses");
    assert!(cfg.recall.enabled);
    assert_eq!(cfg.recall.max_selected, 3);
    assert_eq!(cfg.recall.timeout_ms, 900);
    assert_eq!(cfg.recall.max_candidates, 50);
    assert_eq!(cfg.recall.max_body_chars, 2_000);
    assert_eq!(cfg.recall.max_total_chars, 8_000);
    assert_eq!(cfg.recall.max_calls_per_session, 12);
}

#[test]
fn absent_memory_section_uses_defaults() {
    let cfg: MemoryConfig = toml::from_str("").expect("empty config parses");
    assert_eq!(cfg, MemoryConfig::default());
    assert!(!cfg.recall.enabled);
}

#[test]
fn clamped_brings_every_field_into_range() {
    let cfg = MemoryRecallConfig {
        enabled: true,
        max_selected: 0,
        max_candidates: 1,
        max_body_chars: 50,
        max_total_chars: 100,
        timeout_ms: 10,
        max_calls_per_session: 999,
    }
    .clamped();
    assert_eq!(cfg.max_selected, MemoryRecallConfig::MIN_MAX_SELECTED);
    assert_eq!(cfg.max_candidates, MemoryRecallConfig::MIN_MAX_CANDIDATES);
    assert_eq!(cfg.max_body_chars, MemoryRecallConfig::MIN_MAX_BODY_CHARS);
    assert_eq!(cfg.max_total_chars, MemoryRecallConfig::MIN_MAX_TOTAL_CHARS);
    assert_eq!(cfg.timeout_ms, MemoryRecallConfig::MIN_TIMEOUT_MS);
    assert_eq!(cfg.max_calls_per_session, MemoryRecallConfig::MAX_MAX_CALLS_PER_SESSION);

    let high = MemoryRecallConfig {
        enabled: true,
        max_selected: 99,
        max_candidates: 9_999,
        max_body_chars: 99_999,
        max_total_chars: 99_999,
        timeout_ms: 99_999,
        max_calls_per_session: 1_000,
    }
    .clamped();
    assert_eq!(high.max_selected, MemoryRecallConfig::MAX_MAX_SELECTED);
    assert_eq!(high.max_candidates, MemoryRecallConfig::MAX_MAX_CANDIDATES);
    assert_eq!(high.max_body_chars, MemoryRecallConfig::MAX_MAX_BODY_CHARS);
    assert_eq!(high.max_total_chars, MemoryRecallConfig::MAX_MAX_TOTAL_CHARS);
    assert_eq!(high.timeout_ms, MemoryRecallConfig::MAX_TIMEOUT_MS);
    assert_eq!(
        high.max_calls_per_session,
        MemoryRecallConfig::MAX_MAX_CALLS_PER_SESSION
    );
}

#[test]
fn in_range_values_are_unchanged() {
    let cfg = MemoryRecallConfig {
        enabled: true,
        max_selected: 10,
        max_candidates: 200,
        max_body_chars: 8_000,
        max_total_chars: 20_000,
        timeout_ms: 30_000,
        max_calls_per_session: 0,
    };
    assert_eq!(cfg.clone().clamped(), cfg);
}

#[test]
fn project_memory_settings_are_ignored_but_global_ones_apply() {
    use crate::config::{ConfigFile, merge_config_files};

    let global = ConfigFile {
        memory: MemoryConfig {
            recall: MemoryRecallConfig {
                enabled: true,
                max_selected: 3,
                ..Default::default()
            },
        },
        ..Default::default()
    };
    let project = ConfigFile {
        memory: MemoryConfig {
            recall: MemoryRecallConfig {
                enabled: false,
                max_selected: 9,
                ..Default::default()
            },
        },
        ..Default::default()
    };
    let merged = merge_config_files(global.clone(), project);
    assert_eq!(merged.memory, global.memory, "project [memory] must be ignored");
    assert!(merged.memory.recall.enabled);
    assert_eq!(merged.memory.recall.max_selected, 3);
}
