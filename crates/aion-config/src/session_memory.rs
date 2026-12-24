use serde::{Deserialize, Serialize};

/// Background session-memory extraction and compaction settings
/// (`[session_memory]`).
///
/// Only the user-level config file may set `[session_memory]`; project-level
/// `.aionrs.toml` values are ignored. Disabled by default: when `enabled` is
/// false no extraction runs, no notes file is touched, and compaction uses the
/// full conversation history as before.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionMemoryConfig {
    /// Whether background notes extraction may run. Default: false.
    #[serde(default)]
    pub enabled: bool,

    /// Whether fresh session notes may be used as the compaction input
    /// (autocompact and manual `/compact`). Default: true.
    #[serde(default = "default_use_for_compaction")]
    pub use_for_compaction: bool,

    /// Tool calls accumulated since the previous update needed to trigger one
    /// extraction. Range: 1..=50.
    #[serde(default = "default_update_every_tool_calls")]
    pub update_every_tool_calls: usize,

    /// Minimum new messages since the previous update. Range: 1..=50.
    #[serde(default = "default_min_new_messages")]
    pub min_new_messages: usize,

    /// Maximum characters of the rendered incremental transcript. Range:
    /// 2000..=80000.
    #[serde(default = "default_max_transcript_chars")]
    pub max_transcript_chars: usize,

    /// Maximum characters kept from a single tool result in the transcript.
    /// Range: 200..=4000.
    #[serde(default = "default_max_tool_result_chars")]
    pub max_tool_result_chars: usize,

    /// Target notes length requested by the extraction prompt. Range:
    /// 500..=8000.
    #[serde(default = "default_target_note_chars")]
    pub target_note_chars: usize,

    /// Hard cap on the stored notes; longer replies are truncated. Range:
    /// 1000..=12000; raised to at least `target_note_chars` when smaller.
    #[serde(default = "default_max_note_chars")]
    pub max_note_chars: usize,

    /// Extraction side-query timeout in milliseconds. Range: 5000..=180000.
    #[serde(default = "default_extract_timeout_ms")]
    pub extract_timeout_ms: u64,

    /// Maximum extraction calls per engine/session instance (0 = unlimited).
    /// Range: 0..=100.
    #[serde(default = "default_max_updates_per_session")]
    pub max_updates_per_session: u32,

    /// Lower bound of recent-tail tokens kept for the notes-based compaction
    /// input. Range: 1000..=60000.
    #[serde(default = "default_compact_keep_recent_tokens")]
    pub compact_keep_recent_tokens: usize,

    /// Hard upper bound of recent-tail tokens. Range: 2000..=120000; raised
    /// to at least `compact_keep_recent_tokens` when smaller.
    #[serde(default = "default_compact_keep_recent_max_tokens")]
    pub compact_keep_recent_max_tokens: usize,

    /// Minimum number of recent text messages kept in the tail. Range: 0..=20.
    #[serde(default = "default_min_keep_text_messages")]
    pub min_keep_text_messages: usize,

    /// Freshness bound: maximum messages between the notes cursor and the
    /// current history length. Range: 0..=200.
    #[serde(default = "default_max_uncovered_messages")]
    pub max_uncovered_messages: usize,
}

impl Default for SessionMemoryConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            use_for_compaction: default_use_for_compaction(),
            update_every_tool_calls: default_update_every_tool_calls(),
            min_new_messages: default_min_new_messages(),
            max_transcript_chars: default_max_transcript_chars(),
            max_tool_result_chars: default_max_tool_result_chars(),
            target_note_chars: default_target_note_chars(),
            max_note_chars: default_max_note_chars(),
            extract_timeout_ms: default_extract_timeout_ms(),
            max_updates_per_session: default_max_updates_per_session(),
            compact_keep_recent_tokens: default_compact_keep_recent_tokens(),
            compact_keep_recent_max_tokens: default_compact_keep_recent_max_tokens(),
            min_keep_text_messages: default_min_keep_text_messages(),
            max_uncovered_messages: default_max_uncovered_messages(),
        }
    }
}

impl SessionMemoryConfig {
    pub const MIN_UPDATE_EVERY_TOOL_CALLS: usize = 1;
    pub const MAX_UPDATE_EVERY_TOOL_CALLS: usize = 50;
    pub const MIN_MIN_NEW_MESSAGES: usize = 1;
    pub const MAX_MIN_NEW_MESSAGES: usize = 50;
    pub const MIN_MAX_TRANSCRIPT_CHARS: usize = 2_000;
    pub const MAX_MAX_TRANSCRIPT_CHARS: usize = 80_000;
    pub const MIN_MAX_TOOL_RESULT_CHARS: usize = 200;
    pub const MAX_MAX_TOOL_RESULT_CHARS: usize = 4_000;
    pub const MIN_TARGET_NOTE_CHARS: usize = 500;
    pub const MAX_TARGET_NOTE_CHARS: usize = 8_000;
    pub const MIN_MAX_NOTE_CHARS: usize = 1_000;
    pub const MAX_MAX_NOTE_CHARS: usize = 12_000;
    pub const MIN_EXTRACT_TIMEOUT_MS: u64 = 5_000;
    pub const MAX_EXTRACT_TIMEOUT_MS: u64 = 180_000;
    pub const MIN_MAX_UPDATES_PER_SESSION: u32 = 0;
    pub const MAX_MAX_UPDATES_PER_SESSION: u32 = 100;
    pub const MIN_COMPACT_KEEP_RECENT_TOKENS: usize = 1_000;
    pub const MAX_COMPACT_KEEP_RECENT_TOKENS: usize = 60_000;
    pub const MIN_COMPACT_KEEP_RECENT_MAX_TOKENS: usize = 2_000;
    pub const MAX_COMPACT_KEEP_RECENT_MAX_TOKENS: usize = 120_000;
    pub const MIN_MIN_KEEP_TEXT_MESSAGES: usize = 0;
    pub const MAX_MIN_KEEP_TEXT_MESSAGES: usize = 20;
    pub const MIN_MAX_UNCOVERED_MESSAGES: usize = 0;
    pub const MAX_MAX_UNCOVERED_MESSAGES: usize = 200;

    /// Clamp every field into its supported range, logging a warning for each
    /// value that had to be adjusted.
    pub fn clamped(mut self) -> Self {
        self.update_every_tool_calls = clamp_usize(
            "update_every_tool_calls",
            self.update_every_tool_calls,
            Self::MIN_UPDATE_EVERY_TOOL_CALLS,
            Self::MAX_UPDATE_EVERY_TOOL_CALLS,
        );
        self.min_new_messages = clamp_usize(
            "min_new_messages",
            self.min_new_messages,
            Self::MIN_MIN_NEW_MESSAGES,
            Self::MAX_MIN_NEW_MESSAGES,
        );
        self.max_transcript_chars = clamp_usize(
            "max_transcript_chars",
            self.max_transcript_chars,
            Self::MIN_MAX_TRANSCRIPT_CHARS,
            Self::MAX_MAX_TRANSCRIPT_CHARS,
        );
        self.max_tool_result_chars = clamp_usize(
            "max_tool_result_chars",
            self.max_tool_result_chars,
            Self::MIN_MAX_TOOL_RESULT_CHARS,
            Self::MAX_MAX_TOOL_RESULT_CHARS,
        );
        self.target_note_chars = clamp_usize(
            "target_note_chars",
            self.target_note_chars,
            Self::MIN_TARGET_NOTE_CHARS,
            Self::MAX_TARGET_NOTE_CHARS,
        );
        self.max_note_chars = clamp_usize(
            "max_note_chars",
            self.max_note_chars,
            Self::MIN_MAX_NOTE_CHARS,
            Self::MAX_MAX_NOTE_CHARS,
        );
        if self.max_note_chars < self.target_note_chars {
            tracing::warn!(
                target: "aion_config",
                key = "session_memory.max_note_chars",
                value = self.max_note_chars,
                target_note_chars = self.target_note_chars,
                "max_note_chars is below target_note_chars; raised to target"
            );
            self.max_note_chars = self.target_note_chars.min(Self::MAX_MAX_NOTE_CHARS);
        }
        self.extract_timeout_ms = clamp_u64(
            "extract_timeout_ms",
            self.extract_timeout_ms,
            Self::MIN_EXTRACT_TIMEOUT_MS,
            Self::MAX_EXTRACT_TIMEOUT_MS,
        );
        self.max_updates_per_session = clamp_u32(
            "max_updates_per_session",
            self.max_updates_per_session,
            Self::MIN_MAX_UPDATES_PER_SESSION,
            Self::MAX_MAX_UPDATES_PER_SESSION,
        );
        self.compact_keep_recent_tokens = clamp_usize(
            "compact_keep_recent_tokens",
            self.compact_keep_recent_tokens,
            Self::MIN_COMPACT_KEEP_RECENT_TOKENS,
            Self::MAX_COMPACT_KEEP_RECENT_TOKENS,
        );
        self.compact_keep_recent_max_tokens = clamp_usize(
            "compact_keep_recent_max_tokens",
            self.compact_keep_recent_max_tokens,
            Self::MIN_COMPACT_KEEP_RECENT_MAX_TOKENS,
            Self::MAX_COMPACT_KEEP_RECENT_MAX_TOKENS,
        );
        if self.compact_keep_recent_max_tokens < self.compact_keep_recent_tokens {
            tracing::warn!(
                target: "aion_config",
                key = "session_memory.compact_keep_recent_max_tokens",
                value = self.compact_keep_recent_max_tokens,
                compact_keep_recent_tokens = self.compact_keep_recent_tokens,
                "compact_keep_recent_max_tokens is below compact_keep_recent_tokens; raised to the lower bound"
            );
            self.compact_keep_recent_max_tokens = self
                .compact_keep_recent_tokens
                .min(Self::MAX_COMPACT_KEEP_RECENT_MAX_TOKENS);
        }
        self.min_keep_text_messages = clamp_usize(
            "min_keep_text_messages",
            self.min_keep_text_messages,
            Self::MIN_MIN_KEEP_TEXT_MESSAGES,
            Self::MAX_MIN_KEEP_TEXT_MESSAGES,
        );
        self.max_uncovered_messages = clamp_usize(
            "max_uncovered_messages",
            self.max_uncovered_messages,
            Self::MIN_MAX_UNCOVERED_MESSAGES,
            Self::MAX_MAX_UNCOVERED_MESSAGES,
        );
        self
    }
}

fn clamp_usize(key: &str, value: usize, min: usize, max: usize) -> usize {
    if (min..=max).contains(&value) {
        return value;
    }
    let clamped = value.clamp(min, max);
    tracing::warn!(
        target: "aion_config",
        key,
        value,
        clamped,
        "out-of-range session memory setting clamped"
    );
    clamped
}

fn clamp_u64(key: &str, value: u64, min: u64, max: u64) -> u64 {
    if (min..=max).contains(&value) {
        return value;
    }
    let clamped = value.clamp(min, max);
    tracing::warn!(
        target: "aion_config",
        key,
        value,
        clamped,
        "out-of-range session memory setting clamped"
    );
    clamped
}

fn clamp_u32(key: &str, value: u32, min: u32, max: u32) -> u32 {
    if (min..=max).contains(&value) {
        return value;
    }
    let clamped = value.clamp(min, max);
    tracing::warn!(
        target: "aion_config",
        key,
        value,
        clamped,
        "out-of-range session memory setting clamped"
    );
    clamped
}

fn default_use_for_compaction() -> bool {
    true
}
fn default_update_every_tool_calls() -> usize {
    8
}
fn default_min_new_messages() -> usize {
    4
}
fn default_max_transcript_chars() -> usize {
    24_000
}
fn default_max_tool_result_chars() -> usize {
    1_500
}
fn default_target_note_chars() -> usize {
    4_000
}
fn default_max_note_chars() -> usize {
    6_000
}
fn default_extract_timeout_ms() -> u64 {
    60_000
}
fn default_max_updates_per_session() -> u32 {
    20
}
fn default_compact_keep_recent_tokens() -> usize {
    12_000
}
fn default_compact_keep_recent_max_tokens() -> usize {
    20_000
}
fn default_min_keep_text_messages() -> usize {
    2
}
fn default_max_uncovered_messages() -> usize {
    40
}

#[cfg(test)]
#[path = "session_memory_test.rs"]
mod session_memory_test;
