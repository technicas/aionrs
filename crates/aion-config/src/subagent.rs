use serde::{Deserialize, Serialize};

/// Configuration for session-scoped sub-agents (`Spawn` and the background
/// lifecycle tools).
///
/// Only the user-level config file may set `[subagent]`; project-level
/// `.aionrs.toml` values are ignored so a repository cannot widen the limits
/// it runs under. Out-of-range values are clamped to the documented bounds.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SubagentConfig {
    /// Maximum sub-agents allowed to run simultaneously (background running
    /// entries plus the tasks of a foreground `Spawn` call). Range: 1..=16.
    #[serde(default = "default_max_parallel")]
    pub max_parallel: usize,

    /// Default maximum model turns per sub-agent run. Range: 1..=1000.
    #[serde(default = "default_max_turns")]
    pub max_turns: usize,

    /// Default output token limit per sub-agent response. Range: 256..=32768.
    #[serde(default = "default_max_output_tokens")]
    pub max_output_tokens: u32,

    /// Maximum retained sub-agent entries per session (includes completed,
    /// failed, and interrupted entries; closed entries do not count).
    /// Range: 1..=128.
    #[serde(default = "default_max_total")]
    pub max_total: usize,
}

impl Default for SubagentConfig {
    fn default() -> Self {
        Self {
            max_parallel: default_max_parallel(),
            max_turns: default_max_turns(),
            max_output_tokens: default_max_output_tokens(),
            max_total: default_max_total(),
        }
    }
}

impl SubagentConfig {
    pub const MIN_MAX_PARALLEL: usize = 1;
    pub const MAX_MAX_PARALLEL: usize = 16;
    pub const MIN_MAX_TURNS: usize = 1;
    pub const MAX_MAX_TURNS: usize = 1000;
    pub const MIN_MAX_OUTPUT_TOKENS: u32 = 256;
    pub const MAX_MAX_OUTPUT_TOKENS: u32 = 32768;
    pub const MIN_MAX_TOTAL: usize = 1;
    pub const MAX_MAX_TOTAL: usize = 128;

    /// Clamp every field into its supported range, logging a warning for each
    /// value that had to be adjusted.
    pub fn clamped(mut self) -> Self {
        if !(Self::MIN_MAX_PARALLEL..=Self::MAX_MAX_PARALLEL).contains(&self.max_parallel) {
            tracing::warn!(
                target: "aion_config",
                configured = self.max_parallel,
                min = Self::MIN_MAX_PARALLEL,
                max = Self::MAX_MAX_PARALLEL,
                "[subagent] max_parallel out of range; clamped"
            );
            self.max_parallel = self.max_parallel.clamp(Self::MIN_MAX_PARALLEL, Self::MAX_MAX_PARALLEL);
        }
        if !(Self::MIN_MAX_TURNS..=Self::MAX_MAX_TURNS).contains(&self.max_turns) {
            tracing::warn!(
                target: "aion_config",
                configured = self.max_turns,
                min = Self::MIN_MAX_TURNS,
                max = Self::MAX_MAX_TURNS,
                "[subagent] max_turns out of range; clamped"
            );
            self.max_turns = self.max_turns.clamp(Self::MIN_MAX_TURNS, Self::MAX_MAX_TURNS);
        }
        if !(Self::MIN_MAX_OUTPUT_TOKENS..=Self::MAX_MAX_OUTPUT_TOKENS).contains(&self.max_output_tokens) {
            tracing::warn!(
                target: "aion_config",
                configured = self.max_output_tokens,
                min = Self::MIN_MAX_OUTPUT_TOKENS,
                max = Self::MAX_MAX_OUTPUT_TOKENS,
                "[subagent] max_output_tokens out of range; clamped"
            );
            self.max_output_tokens = self
                .max_output_tokens
                .clamp(Self::MIN_MAX_OUTPUT_TOKENS, Self::MAX_MAX_OUTPUT_TOKENS);
        }
        if !(Self::MIN_MAX_TOTAL..=Self::MAX_MAX_TOTAL).contains(&self.max_total) {
            tracing::warn!(
                target: "aion_config",
                configured = self.max_total,
                min = Self::MIN_MAX_TOTAL,
                max = Self::MAX_MAX_TOTAL,
                "[subagent] max_total out of range; clamped"
            );
            self.max_total = self.max_total.clamp(Self::MIN_MAX_TOTAL, Self::MAX_MAX_TOTAL);
        }
        self
    }
}

fn default_max_parallel() -> usize {
    5
}

fn default_max_turns() -> usize {
    200
}

fn default_max_output_tokens() -> u32 {
    4096
}

fn default_max_total() -> usize {
    32
}

/// Effective sub-agent limits consumed by the runtime.
///
/// Values are clamped defensively so a programmatically-constructed
/// [`SubagentConfig`] can never bypass the supported bounds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SubagentLimits {
    pub max_parallel: usize,
    pub max_turns: usize,
    pub max_output_tokens: u32,
    pub max_total: usize,
}

impl From<&SubagentConfig> for SubagentLimits {
    fn from(config: &SubagentConfig) -> Self {
        Self {
            max_parallel: config
                .max_parallel
                .clamp(SubagentConfig::MIN_MAX_PARALLEL, SubagentConfig::MAX_MAX_PARALLEL),
            max_turns: config
                .max_turns
                .clamp(SubagentConfig::MIN_MAX_TURNS, SubagentConfig::MAX_MAX_TURNS),
            max_output_tokens: config.max_output_tokens.clamp(
                SubagentConfig::MIN_MAX_OUTPUT_TOKENS,
                SubagentConfig::MAX_MAX_OUTPUT_TOKENS,
            ),
            max_total: config
                .max_total
                .clamp(SubagentConfig::MIN_MAX_TOTAL, SubagentConfig::MAX_MAX_TOTAL),
        }
    }
}

#[cfg(test)]
#[path = "subagent_test.rs"]
mod subagent_test;
