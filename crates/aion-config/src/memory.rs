use serde::{Deserialize, Serialize};

/// Persistent memory system configuration (`[memory]`).
///
/// Only the user-level config file may set `[memory.recall]`; project-level
/// `.aionrs.toml` values are ignored so a repository cannot change the
/// recall behavior it runs under.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct MemoryConfig {
    #[serde(default)]
    pub recall: MemoryRecallConfig,
}

/// Query-based memory recall settings (`[memory.recall]`).
///
/// Disabled by default: when `enabled` is false no side-query is issued and
/// no memory content is injected.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemoryRecallConfig {
    /// Whether the recall side-query may run. Default: false.
    #[serde(default)]
    pub enabled: bool,

    /// Maximum number of memory files injected per user turn. Range: 1..=10.
    #[serde(default = "default_max_selected")]
    pub max_selected: usize,

    /// Maximum number of candidate entries sent to the side-query (newest
    /// first). Range: 4..=200.
    #[serde(default = "default_max_candidates")]
    pub max_candidates: usize,

    /// Maximum characters of one memory body kept in the injected block.
    /// Range: 200..=8000.
    #[serde(default = "default_max_body_chars")]
    pub max_body_chars: usize,

    /// Maximum characters of the whole injected `<recalled_memories>` block.
    /// Range: 500..=20000.
    #[serde(default = "default_max_total_chars")]
    pub max_total_chars: usize,

    /// Side-query timeout in milliseconds. Range: 500..=30000.
    #[serde(default = "default_timeout_ms")]
    pub timeout_ms: u64,

    /// Maximum side-query calls per engine/session instance (0 = unlimited).
    /// Range: 0..=50.
    #[serde(default = "default_max_calls_per_session")]
    pub max_calls_per_session: u32,
}

impl Default for MemoryRecallConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            max_selected: default_max_selected(),
            max_candidates: default_max_candidates(),
            max_body_chars: default_max_body_chars(),
            max_total_chars: default_max_total_chars(),
            timeout_ms: default_timeout_ms(),
            max_calls_per_session: default_max_calls_per_session(),
        }
    }
}

impl MemoryRecallConfig {
    pub const MIN_MAX_SELECTED: usize = 1;
    pub const MAX_MAX_SELECTED: usize = 10;
    pub const MIN_MAX_CANDIDATES: usize = 4;
    pub const MAX_MAX_CANDIDATES: usize = 200;
    pub const MIN_MAX_BODY_CHARS: usize = 200;
    pub const MAX_MAX_BODY_CHARS: usize = 8_000;
    pub const MIN_MAX_TOTAL_CHARS: usize = 500;
    pub const MAX_MAX_TOTAL_CHARS: usize = 20_000;
    pub const MIN_TIMEOUT_MS: u64 = 500;
    pub const MAX_TIMEOUT_MS: u64 = 30_000;
    pub const MIN_MAX_CALLS_PER_SESSION: u32 = 0;
    pub const MAX_MAX_CALLS_PER_SESSION: u32 = 50;

    /// Clamp every field into its supported range, logging a warning for each
    /// value that had to be adjusted.
    pub fn clamped(mut self) -> Self {
        if !(Self::MIN_MAX_SELECTED..=Self::MAX_MAX_SELECTED).contains(&self.max_selected) {
            tracing::warn!(
                target: "aion_config",
                key = "memory.recall.max_selected",
                value = self.max_selected,
                min = Self::MIN_MAX_SELECTED,
                max = Self::MAX_MAX_SELECTED,
                "out-of-range memory recall setting clamped"
            );
            self.max_selected = self.max_selected.clamp(Self::MIN_MAX_SELECTED, Self::MAX_MAX_SELECTED);
        }
        if !(Self::MIN_MAX_CANDIDATES..=Self::MAX_MAX_CANDIDATES).contains(&self.max_candidates) {
            tracing::warn!(
                target: "aion_config",
                key = "memory.recall.max_candidates",
                value = self.max_candidates,
                min = Self::MIN_MAX_CANDIDATES,
                max = Self::MAX_MAX_CANDIDATES,
                "out-of-range memory recall setting clamped"
            );
            self.max_candidates = self
                .max_candidates
                .clamp(Self::MIN_MAX_CANDIDATES, Self::MAX_MAX_CANDIDATES);
        }
        if !(Self::MIN_MAX_BODY_CHARS..=Self::MAX_MAX_BODY_CHARS).contains(&self.max_body_chars) {
            tracing::warn!(
                target: "aion_config",
                key = "memory.recall.max_body_chars",
                value = self.max_body_chars,
                min = Self::MIN_MAX_BODY_CHARS,
                max = Self::MAX_MAX_BODY_CHARS,
                "out-of-range memory recall setting clamped"
            );
            self.max_body_chars = self
                .max_body_chars
                .clamp(Self::MIN_MAX_BODY_CHARS, Self::MAX_MAX_BODY_CHARS);
        }
        if !(Self::MIN_MAX_TOTAL_CHARS..=Self::MAX_MAX_TOTAL_CHARS).contains(&self.max_total_chars) {
            tracing::warn!(
                target: "aion_config",
                key = "memory.recall.max_total_chars",
                value = self.max_total_chars,
                min = Self::MIN_MAX_TOTAL_CHARS,
                max = Self::MAX_MAX_TOTAL_CHARS,
                "out-of-range memory recall setting clamped"
            );
            self.max_total_chars = self
                .max_total_chars
                .clamp(Self::MIN_MAX_TOTAL_CHARS, Self::MAX_MAX_TOTAL_CHARS);
        }
        if !(Self::MIN_TIMEOUT_MS..=Self::MAX_TIMEOUT_MS).contains(&self.timeout_ms) {
            tracing::warn!(
                target: "aion_config",
                key = "memory.recall.timeout_ms",
                value = self.timeout_ms,
                min = Self::MIN_TIMEOUT_MS,
                max = Self::MAX_TIMEOUT_MS,
                "out-of-range memory recall setting clamped"
            );
            self.timeout_ms = self.timeout_ms.clamp(Self::MIN_TIMEOUT_MS, Self::MAX_TIMEOUT_MS);
        }
        if !(Self::MIN_MAX_CALLS_PER_SESSION..=Self::MAX_MAX_CALLS_PER_SESSION).contains(&self.max_calls_per_session) {
            tracing::warn!(
                target: "aion_config",
                key = "memory.recall.max_calls_per_session",
                value = self.max_calls_per_session,
                min = Self::MIN_MAX_CALLS_PER_SESSION,
                max = Self::MAX_MAX_CALLS_PER_SESSION,
                "out-of-range memory recall setting clamped"
            );
            self.max_calls_per_session = self
                .max_calls_per_session
                .clamp(Self::MIN_MAX_CALLS_PER_SESSION, Self::MAX_MAX_CALLS_PER_SESSION);
        }
        self
    }
}

/// Clamp recall settings defensively when read from a resolved config.
impl MemoryConfig {
    pub fn clamped(mut self) -> Self {
        self.recall = self.recall.clamped();
        self
    }
}

fn default_max_selected() -> usize {
    5
}
fn default_max_candidates() -> usize {
    50
}
fn default_max_body_chars() -> usize {
    2_000
}
fn default_max_total_chars() -> usize {
    8_000
}
fn default_timeout_ms() -> u64 {
    5_000
}
fn default_max_calls_per_session() -> u32 {
    12
}

#[cfg(test)]
#[path = "memory_test.rs"]
mod memory_test;
