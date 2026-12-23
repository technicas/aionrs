use serde::{Deserialize, Serialize};

/// How a sub-agent obtains tool approvals when the parent runtime exposes an
/// approval channel.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum ApprovalChannelMode {
    /// Bubble approval requests to the parent's approval channel when one is
    /// available; otherwise use `approval_fallback`. Default.
    #[default]
    Inherit,
    /// Always auto-approve sub-agent tool calls (the legacy behavior).
    AutoApprove,
}

/// Behavior when a sub-agent needs approval but no parent approval channel is
/// available (for example the terminal CLI or an older host).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum ApprovalFallbackMode {
    /// Keep the legacy auto-approve behavior so existing CLI usage works.
    #[default]
    AutoApprove,
    /// Fail closed: deny any tool call that would require approval.
    Deny,
}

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

    /// Notify the parent agent when a background sub-agent reaches a terminal
    /// `completed` or `failed` state. The notice is injected into the parent
    /// conversation at the next turn boundary (or the start of the next run)
    /// unless the parent already observed the result through a lifecycle tool.
    /// Default true.
    #[serde(default = "default_notify_parent")]
    pub notify_parent: bool,

    /// Maximum characters of the result or error excerpt included in a
    /// completion notice. Range: 0..=4000 (0 omits the excerpt). The rendered
    /// notice message is additionally capped at 4 KiB in total.
    #[serde(default = "default_notify_excerpt_chars")]
    pub notify_excerpt_chars: usize,

    /// Notify the conversation when a background `ExecCommand` task started
    /// with `run_in_background` reaches a terminal `completed`, `failed`, or
    /// `killed` state. The notice is injected at the next turn boundary or at
    /// the start of the next run unless a background tool has already returned
    /// the terminal state. Default true.
    #[serde(default = "default_notify_background_tasks")]
    pub notify_background_tasks: bool,

    /// Where sub-agent tool approvals go. `inherit` bubbles approval requests
    /// to the parent approval channel when one exists; `auto_approve` keeps
    /// the legacy silent auto-approval. Default `inherit`.
    #[serde(default)]
    pub approval_channel: ApprovalChannelMode,

    /// What a sub-agent does when approval is required but no parent approval
    /// channel exists. `auto_approve` keeps CLI compatibility; `deny` fails
    /// closed. Default `auto_approve`.
    #[serde(default)]
    pub approval_fallback: ApprovalFallbackMode,
}

impl Default for SubagentConfig {
    fn default() -> Self {
        Self {
            max_parallel: default_max_parallel(),
            max_turns: default_max_turns(),
            max_output_tokens: default_max_output_tokens(),
            max_total: default_max_total(),
            notify_parent: default_notify_parent(),
            notify_excerpt_chars: default_notify_excerpt_chars(),
            notify_background_tasks: default_notify_background_tasks(),
            approval_channel: ApprovalChannelMode::default(),
            approval_fallback: ApprovalFallbackMode::default(),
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
    pub const MIN_NOTIFY_EXCERPT_CHARS: usize = 0;
    pub const MAX_NOTIFY_EXCERPT_CHARS: usize = 4000;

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
        if !(Self::MIN_NOTIFY_EXCERPT_CHARS..=Self::MAX_NOTIFY_EXCERPT_CHARS).contains(&self.notify_excerpt_chars) {
            tracing::warn!(
                target: "aion_config",
                configured = self.notify_excerpt_chars,
                min = Self::MIN_NOTIFY_EXCERPT_CHARS,
                max = Self::MAX_NOTIFY_EXCERPT_CHARS,
                "[subagent] notify_excerpt_chars out of range; clamped"
            );
            self.notify_excerpt_chars = self
                .notify_excerpt_chars
                .clamp(Self::MIN_NOTIFY_EXCERPT_CHARS, Self::MAX_NOTIFY_EXCERPT_CHARS);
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

fn default_notify_parent() -> bool {
    true
}

fn default_notify_excerpt_chars() -> usize {
    1000
}

fn default_notify_background_tasks() -> bool {
    true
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
