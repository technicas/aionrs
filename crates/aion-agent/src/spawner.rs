use std::path::{Path, PathBuf};
use std::sync::Arc;

use async_trait::async_trait;

use aion_config::config::Config;
use aion_config::subagent::{ApprovalChannelMode, ApprovalFallbackMode, SubagentLimits};
use aion_protocol::ToolApprovalManager;
use aion_protocol::writer::ProtocolEmitter;
use aion_providers::LlmProvider;
use aion_tools::edit::EditTool;
use aion_tools::exec_command::ExecCommandTool;
use aion_tools::glob::GlobTool;
use aion_tools::grep::GrepTool;
use aion_tools::read::ReadTool;
use aion_tools::registry::ToolRegistry;
use aion_tools::write::WriteTool;
use aion_types::message::TokenUsage;

use crate::engine::AgentEngine;
use crate::output::OutputSink;
use crate::output::null_sink::NullSink;
use crate::spawn_tool::SpawnTool;
use crate::subagent::agents::{AgentProfile, AgentRegistry};
use crate::subagent::approval::{
    DiscardProtocolEmitter, SubagentApprovalChannel, SubagentApprovalHandle, SubagentOriginEmitter,
};
use crate::subagent::fork::{ForkSnapshot, fork_denied_tools};
use crate::tool_policy::ToolPolicy;

// Re-export from aion-types — single source of truth
pub use aion_types::spawner::{ForkOverrides, Spawner, SubAgentConfig, SubAgentResult};

/// Spawns independent child agents that share the parent's LLM provider.
///
/// Sub-agents use a [`NullSink`] so their streaming output is silently
/// discarded.  Results are collected via `engine.run()` and returned to the
/// parent which emits them as a single `tool_result` event — matching the
/// Claude Code pattern where only the parent writes to stdout.
///
/// Children inherit the parent's runtime tool policy. Fork overrides can
/// further narrow that policy, but cannot restore tools denied to the parent.
pub struct AgentSpawner {
    provider: Arc<dyn LlmProvider>,
    base_config: Config,
    cwd: PathBuf,
    runtime_env: Vec<(String, String)>,
    tool_policy: ToolPolicy,
    approval_handle: SubagentApprovalHandle,
    agents: Arc<AgentRegistry>,
}

/// Resolved setup for one child engine: type profile, narrowed policy,
/// effective prompt/model/limits.
pub(crate) struct ChildSpec {
    /// Resolved profile name; `None` is the untyped `general` behavior.
    pub(crate) agent_type: Option<String>,
    pub(crate) profile: Option<AgentProfile>,
    pub(crate) tool_policy: ToolPolicy,
    pub(crate) max_turns: usize,
    pub(crate) max_tokens: u32,
    pub(crate) model: Option<String>,
    /// Role-augmented prompt; `None` inherits the parent prompt as-is.
    pub(crate) system_prompt: Option<String>,
}

/// Approval routing chosen for one child engine.
enum ChildApproval {
    /// Legacy silent auto-approval.
    AutoApprove,
    /// Bubble approval requests to the parent channel.
    Inherit(SubagentApprovalChannel),
    /// No parent channel and fail-closed fallback configured.
    Deny,
}

impl AgentSpawner {
    pub fn new(provider: Arc<dyn LlmProvider>, config: Config, cwd: PathBuf, tool_policy: ToolPolicy) -> Self {
        Self::new_with_env(provider, config, cwd, Vec::new(), tool_policy)
    }

    pub fn new_with_env(
        provider: Arc<dyn LlmProvider>,
        config: Config,
        cwd: PathBuf,
        runtime_env: Vec<(String, String)>,
        tool_policy: ToolPolicy,
    ) -> Self {
        Self {
            provider,
            base_config: config,
            cwd,
            runtime_env,
            tool_policy,
            approval_handle: SubagentApprovalHandle::new(),
            agents: Arc::new(AgentRegistry::builtin()),
        }
    }

    /// Share the parent engine's approval channel slot so children created
    /// later see the manager/writer the host attaches after bootstrap.
    pub(crate) fn with_approval_handle(mut self, handle: SubagentApprovalHandle) -> Self {
        self.approval_handle = handle;
        self
    }

    /// Install the session's agent registry (built-in types plus validated
    /// user-defined `[agents]` profiles).
    pub(crate) fn with_agents(mut self, agents: Arc<AgentRegistry>) -> Self {
        self.agents = agents;
        self
    }

    /// Registry used to resolve `subagent_type` values.
    pub fn agent_registry(&self) -> &AgentRegistry {
        &self.agents
    }

    /// Resolve the type profile and the effective child setup for one task.
    /// A profile can only narrow the parent policy; read-only profiles force
    /// `Write`/`Edit`/`ExecCommand` out of the registry and out of the policy.
    pub(crate) fn resolve_child_spec(&self, sub: &SubAgentConfig) -> Result<ChildSpec, String> {
        let profile = self.agents.resolve_selection(sub.agent_type.as_deref())?.cloned();
        if profile.as_ref().is_some_and(|profile| profile.is_fork) {
            return Err("fork agents require the fork path".to_string());
        }
        // `None` = inherit the parent policy; `Some` (including an explicit
        // empty list) = strict intersection with the profile allow-list.
        let allow = profile.as_ref().and_then(|profile| profile.tools.as_deref());
        let mut deny: Vec<String> = self.denied_subagent_tools().into_iter().map(str::to_string).collect();
        if let Some(profile) = &profile {
            for tool in &profile.deny_tools {
                if !deny.contains(tool) {
                    deny.push(tool.clone());
                }
            }
        }
        let tool_policy = effective_child_tool_policy(&self.tool_policy, allow).denying(deny);
        let role_section = profile.as_ref().and_then(|profile| profile.prompt_section.as_deref());
        let system_prompt = match role_section {
            Some(section) => {
                let base = sub
                    .system_prompt
                    .clone()
                    .or_else(|| self.base_config.system_prompt.clone())
                    .unwrap_or_default();
                let base = base.trim_end();
                Some(if base.is_empty() {
                    section.to_string()
                } else {
                    format!("{base}\n\n{section}")
                })
            }
            None => sub.system_prompt.clone(),
        };
        let agent_type = profile.as_ref().map(|profile| profile.name.clone());
        let model = profile.as_ref().and_then(|profile| profile.model.clone());
        Ok(ChildSpec {
            agent_type,
            profile,
            tool_policy,
            max_turns: sub.max_turns,
            max_tokens: sub.max_tokens,
            model,
            system_prompt,
        })
    }

    fn resolve_child_approval(&self, name: &str) -> ChildApproval {
        if self.base_config.subagent.approval_channel == ApprovalChannelMode::AutoApprove {
            return ChildApproval::AutoApprove;
        }
        if let Some(channel) = self.approval_handle.current() {
            tracing::info!(
                target: "aion_agent",
                subagent = %name,
                "subagent inherits parent approval channel"
            );
            return ChildApproval::Inherit(channel);
        }
        match self.base_config.subagent.approval_fallback {
            ApprovalFallbackMode::AutoApprove => ChildApproval::AutoApprove,
            ApprovalFallbackMode::Deny => {
                tracing::info!(
                    target: "aion_agent",
                    subagent = %name,
                    "subagent approval fallback deny (no parent channel)"
                );
                ChildApproval::Deny
            }
        }
    }

    /// Adjust the child config's auto-approve flag before engine construction.
    fn apply_child_approval_to_config(&self, approval: &ChildApproval, config: &mut Config) {
        match approval {
            ChildApproval::AutoApprove => config.tools.auto_approve = true,
            // Inherit keeps the parent's configured auto_approve value.
            ChildApproval::Inherit(_) => {}
            ChildApproval::Deny => config.tools.auto_approve = false,
        }
    }

    /// Attach the approval manager and writer to the child engine.
    fn attach_child_approval(&self, approval: &ChildApproval, engine: &mut AgentEngine, name: &str) {
        match approval {
            ChildApproval::AutoApprove => {}
            ChildApproval::Inherit(channel) => {
                engine.set_approval_manager(Arc::clone(&channel.approval_manager));
                let writer: Arc<dyn ProtocolEmitter> =
                    Arc::new(SubagentOriginEmitter::new(Arc::clone(&channel.writer), name));
                engine.set_protocol_writer(writer);
            }
            ChildApproval::Deny => {
                let manager = Arc::new(ToolApprovalManager::new());
                manager.set_deny_all(true);
                engine.set_approval_manager(manager);
                engine.set_protocol_writer(Arc::new(DiscardProtocolEmitter));
            }
        }
    }

    /// Spawn a single sub-agent and wait for result.
    pub async fn spawn_one(&self, sub_config: SubAgentConfig) -> SubAgentResult {
        let spec = match self.resolve_child_spec(&sub_config) {
            Ok(spec) => spec,
            Err(error) => {
                return SubAgentResult {
                    name: sub_config.name,
                    text: format!("Sub-agent error: {error}"),
                    usage: TokenUsage::default(),
                    turns: 0,
                    is_error: true,
                };
            }
        };
        let mut config = self.base_config.clone();
        // Sub-agents and forks have no memory directory and must not trigger
        // query-based memory recall.
        config.memory_dir = None;
        config.max_turns = Some(spec.max_turns);
        config.max_tokens = Some(spec.max_tokens);
        if let Some(model) = spec.model.clone() {
            config.model = model;
        }
        if let Some(sp) = spec.system_prompt.clone() {
            config.system_prompt = Some(sp);
        }
        config.session.enabled = false;
        let approval = self.resolve_child_approval(&sub_config.name);
        self.apply_child_approval_to_config(&approval, &mut config);

        let read_only = spec.profile.as_ref().is_some_and(|profile| profile.read_only);
        tracing::info!(
            target: "aion_agent",
            cwd = %self.cwd.display(),
            agent_type = spec.agent_type.as_deref().unwrap_or("general"),
            read_only,
            "sub-agent spawned with workspace cwd"
        );

        let child_policy = spec.tool_policy.clone();
        let tools = build_tool_registry(
            &child_policy,
            &self.cwd,
            &self.runtime_env,
            &self.base_config.tools.write_allow_paths,
            self.base_config.tools.exec_sleep_guard_ms,
        );
        let output: Arc<dyn OutputSink> = Arc::new(NullSink);
        let mut engine = AgentEngine::new_with_provider_and_env(
            self.provider.clone(),
            config,
            tools,
            output,
            self.cwd.clone(),
            self.runtime_env.clone(),
        );
        self.attach_child_approval(&approval, &mut engine, &sub_config.name);
        engine.set_tool_policy(child_policy);
        engine
            .run_subagent_start_hooks(None, &sub_config.name, "foreground")
            .await;

        let outcome = engine.run(&sub_config.prompt, "").await;
        let (status, turns) = match &outcome {
            Ok(result) => ("completed", Some(result.turns)),
            Err(_) => ("failed", None),
        };
        engine
            .run_subagent_stop_hooks(None, &sub_config.name, "foreground", status, turns)
            .await;

        match outcome {
            Ok(result) => SubAgentResult {
                name: sub_config.name,
                text: result.text,
                usage: result.usage,
                turns: result.turns,
                is_error: false,
            },
            Err(e) => SubAgentResult {
                name: sub_config.name,
                text: format!("Sub-agent error: {}", e),
                usage: TokenUsage::default(),
                turns: 0,
                is_error: true,
            },
        }
    }

    /// Spawn multiple sub-agents in parallel.
    pub async fn spawn_parallel(&self, sub_configs: Vec<SubAgentConfig>) -> Vec<SubAgentResult> {
        let futures: Vec<_> = sub_configs
            .into_iter()
            .map(|config| {
                let spawner = self.clone_for_spawn();
                tokio::spawn(async move { spawner.spawn_one(config).await })
            })
            .collect();

        let mut results = Vec::new();
        for future in futures {
            match future.await {
                Ok(result) => results.push(result),
                Err(e) => results.push(SubAgentResult {
                    name: "unknown".to_string(),
                    text: format!("Task join error: {}", e),
                    usage: TokenUsage::default(),
                    turns: 0,
                    is_error: true,
                }),
            }
        }
        results
    }

    /// Effective `[subagent]` limits from the base config.
    pub fn subagent_limits(&self) -> SubagentLimits {
        SubagentLimits::from(&self.base_config.subagent)
    }

    /// Build a long-lived engine for a background sub-agent.
    ///
    /// Mirrors `spawn_one`'s child setup (session disabled, auto-approve,
    /// narrowed policy, six-tool registry, NullSink) but keeps the engine
    /// alive across multiple runs and wires cooperative cancellation. The
    /// caller resolves [`ChildSpec`] up front so unknown types fail the whole
    /// batch before any entry starts.
    pub(crate) fn build_background_engine(
        &self,
        sub_config: &SubAgentConfig,
        spec: &ChildSpec,
        cancel: Arc<crate::cancel::CancelFlag>,
        output: Arc<dyn OutputSink>,
    ) -> AgentEngine {
        let mut config = self.base_config.clone();
        // Sub-agents and forks have no memory directory and must not trigger
        // query-based memory recall.
        config.memory_dir = None;
        config.max_turns = Some(spec.max_turns);
        config.max_tokens = Some(spec.max_tokens);
        if let Some(model) = spec.model.clone() {
            config.model = model;
        }
        if let Some(sp) = spec.system_prompt.clone() {
            config.system_prompt = Some(sp);
        }
        config.session.enabled = false;
        let approval = self.resolve_child_approval(&sub_config.name);
        self.apply_child_approval_to_config(&approval, &mut config);

        let child_policy = spec.tool_policy.clone();
        let tools = build_tool_registry(
            &child_policy,
            &self.cwd,
            &self.runtime_env,
            &self.base_config.tools.write_allow_paths,
            self.base_config.tools.exec_sleep_guard_ms,
        );
        let mut engine = AgentEngine::new_with_provider_and_env(
            self.provider.clone(),
            config,
            tools,
            output,
            self.cwd.clone(),
            self.runtime_env.clone(),
        );
        self.attach_child_approval(&approval, &mut engine, &sub_config.name);
        engine.set_tool_policy(child_policy);
        engine.set_cancel_flag(cancel);
        engine
    }

    /// Build a long-lived engine for a context-fork background sub-agent.
    ///
    /// Inherits the parent's rendered system prompt, completed history, tool
    /// set (shared instances, with `ExecCommand` replaced by a no-background
    /// instance), tool policy and model. Fork-denied tools stay advertised but
    /// are rejected at execution time by the engine.
    pub(crate) fn build_fork_engine(
        &self,
        sub_config: &SubAgentConfig,
        snapshot: &ForkSnapshot,
        cancel: Arc<crate::cancel::CancelFlag>,
        output: Arc<dyn OutputSink>,
    ) -> AgentEngine {
        let mut config = self.base_config.clone();
        // Sub-agents and forks have no memory directory and must not trigger
        // query-based memory recall.
        config.memory_dir = None;
        config.system_prompt = Some(snapshot.system_prompt.clone());
        config.model = snapshot.model.clone();
        config.max_turns = Some(sub_config.max_turns);
        // Inherit the parent's runtime generation parameters so the fork's
        // requests match the parent snapshot; fall back to the task limit when
        // the parent has no explicit max_tokens.
        config.max_tokens = snapshot.max_tokens.or(Some(sub_config.max_tokens));
        config.thinking = snapshot.thinking.clone();
        config.compat = snapshot.compat.clone();
        config.session.enabled = false;
        let approval = self.resolve_child_approval(&sub_config.name);
        self.apply_child_approval_to_config(&approval, &mut config);
        tracing::info!(
            target: "aion_agent",
            name = %sub_config.name,
            inherited_messages = snapshot.messages.len(),
            parent_context_usage = snapshot.parent_context_usage,
            "building fork sub-agent engine"
        );

        let mut tools = snapshot.tools.clone();
        // The parent's ExecCommand instance is bound to the parent background
        // task manager; replace it with a foreground-only instance that keeps
        // the same schema/description and explicit-approval flag. If the parent
        // registry has no ExecCommand, the fork must not gain one either.
        if tools.get("ExecCommand").is_some() {
            tools.insert_or_replace(Box::new(
                ExecCommandTool::new_with_env(self.cwd.clone(), self.runtime_env.clone())
                    .with_explicit_approval(self.base_config.tools.exec_command_requires_explicit_approval)
                    .with_sleep_guard_ms(self.base_config.tools.exec_sleep_guard_ms),
            ));
        }
        // The shared SpawnTool holds the parent SubagentManager and fork slot.
        // Replace it with a restricted guard instance: identical definition
        // (keeps the cached tool prefix intact) but no manager/slot, and every
        // call fails without touching the parent manager.
        if tools.get("Spawn").is_some() {
            let fork_spawner = Arc::new(self.clone_for_spawn());
            tools.insert_or_replace(Box::new(SpawnTool::new(fork_spawner).fork_restricted()));
        }
        let mut engine = AgentEngine::new_with_provider_and_env(
            self.provider.clone(),
            config,
            tools,
            output,
            self.cwd.clone(),
            self.runtime_env.clone(),
        );
        engine.set_tool_policy(snapshot.tool_policy.clone());
        engine.set_fork_denied_tools(fork_denied_tools(
            self.base_config.tools.exec_command_requires_explicit_approval,
        ));
        engine.seed_fork_context(snapshot.messages.clone());
        self.attach_child_approval(&approval, &mut engine, &sub_config.name);
        engine.set_cancel_flag(cancel);
        engine
    }

    /// Tools sub-agents must not use because they need an interactive approval
    /// channel that sub-agents do not have. With
    /// `exec_command_requires_explicit_approval` enabled, `ExecCommand` is
    /// denied fail-closed (a background sub-agent cannot be prompted, and
    /// inheriting auto-approval would let `Spawn` bypass the switch).
    fn denied_subagent_tools(&self) -> Vec<&'static str> {
        if self.base_config.tools.exec_command_requires_explicit_approval {
            vec!["ExecCommand"]
        } else {
            Vec::new()
        }
    }

    fn clone_for_spawn(&self) -> Self {
        Self {
            provider: self.provider.clone(),
            base_config: self.base_config.clone(),
            cwd: self.cwd.clone(),
            runtime_env: self.runtime_env.clone(),
            tool_policy: self.tool_policy.clone(),
            approval_handle: self.approval_handle.clone(),
            agents: Arc::clone(&self.agents),
        }
    }
}

#[async_trait]
impl Spawner for AgentSpawner {
    async fn spawn_fork(&self, sub_config: SubAgentConfig, overrides: ForkOverrides) -> SubAgentResult {
        let mut config = self.base_config.clone();
        // Sub-agents and forks have no memory directory and must not trigger
        // query-based memory recall.
        config.memory_dir = None;
        config.max_turns = Some(sub_config.max_turns);
        config.max_tokens = Some(sub_config.max_tokens);
        if let Some(sp) = sub_config.system_prompt.clone() {
            config.system_prompt = Some(sp);
        }
        config.session.enabled = false;
        let approval = self.resolve_child_approval(&sub_config.name);
        self.apply_child_approval_to_config(&approval, &mut config);
        if let Some(model) = overrides.model.clone() {
            config.model = model;
        }

        // Fork overrides treat an empty allowed_tools list as "inherit".
        let fork_allowed = (!overrides.allowed_tools.is_empty()).then_some(overrides.allowed_tools.as_slice());
        let child_policy =
            effective_child_tool_policy(&self.tool_policy, fork_allowed).denying(self.denied_subagent_tools());
        let tools = build_tool_registry(
            &child_policy,
            &self.cwd,
            &self.runtime_env,
            &self.base_config.tools.write_allow_paths,
            self.base_config.tools.exec_sleep_guard_ms,
        );
        let output: Arc<dyn OutputSink> = Arc::new(NullSink);
        let mut engine = AgentEngine::new_with_provider_and_env(
            self.provider.clone(),
            config,
            tools,
            output,
            self.cwd.clone(),
            self.runtime_env.clone(),
        );
        self.attach_child_approval(&approval, &mut engine, &sub_config.name);
        engine.set_initial_reasoning_effort(overrides.effort.clone());
        engine.set_tool_policy(child_policy);
        engine
            .run_subagent_start_hooks(None, &sub_config.name, "foreground")
            .await;

        let outcome = engine.run(&sub_config.prompt, "").await;
        let (status, turns) = match &outcome {
            Ok(result) => ("completed", Some(result.turns)),
            Err(_) => ("failed", None),
        };
        engine
            .run_subagent_stop_hooks(None, &sub_config.name, "foreground", status, turns)
            .await;

        match outcome {
            Ok(result) => SubAgentResult {
                name: sub_config.name,
                text: result.text,
                usage: result.usage,
                turns: result.turns,
                is_error: false,
            },
            Err(e) => SubAgentResult {
                name: sub_config.name,
                text: format!("Sub-agent error: {}", e),
                usage: TokenUsage::default(),
                turns: 0,
                is_error: true,
            },
        }
    }
}

fn effective_child_tool_policy(parent: &ToolPolicy, allowed_tools: Option<&[String]>) -> ToolPolicy {
    // `None` inherits the parent policy. `Some(list)` is a strict allow-list
    // intersection: an explicit empty list yields an empty policy (no tools)
    // and never falls back to the parent.
    let Some(allowed_tools) = allowed_tools else {
        return parent.clone();
    };

    match parent {
        // A deny-list parent grants everything except the denied names, so an
        // explicit child allow-list narrows to its entries minus the parent's
        // denied names. The result is represented as an allow-list; the denied
        // names are already excluded.
        ToolPolicy::Deny(denied) => ToolPolicy::allow_only(
            allowed_tools
                .iter()
                .filter(|tool_name| !denied.contains(*tool_name))
                .cloned(),
        ),
        ToolPolicy::Unrestricted | ToolPolicy::AllowOnly(_) => ToolPolicy::allow_only(
            allowed_tools
                .iter()
                .filter(|tool_name| parent.allows(tool_name))
                .cloned(),
        ),
    }
}

fn build_tool_registry(
    policy: &ToolPolicy,
    cwd: &Path,
    runtime_env: &[(String, String)],
    write_allow_paths: &[PathBuf],
    sleep_guard_ms: u64,
) -> ToolRegistry {
    let all_tools: Vec<(&str, Box<dyn aion_tools::Tool>)> = vec![
        ("Read", Box::new(ReadTool::new(None))),
        (
            "Write",
            Box::new(WriteTool::new_with_policy(
                None,
                cwd.to_path_buf(),
                write_allow_paths.to_vec(),
            )),
        ),
        (
            "Edit",
            Box::new(EditTool::new_with_policy(
                None,
                cwd.to_path_buf(),
                write_allow_paths.to_vec(),
            )),
        ),
        (
            "ExecCommand",
            Box::new(
                ExecCommandTool::new_with_env(cwd.to_path_buf(), runtime_env.to_vec())
                    .with_sleep_guard_ms(sleep_guard_ms),
            ),
        ),
        ("Grep", Box::new(GrepTool::new(cwd.to_path_buf()))),
        ("Glob", Box::new(GlobTool::new(cwd.to_path_buf()))),
    ];

    let mut registry = ToolRegistry::new();
    for (name, tool) in all_tools {
        if policy.allows(name) {
            registry.register(tool);
        }
    }
    registry
}

#[cfg(test)]
#[path = "spawner_test.rs"]
mod spawner_test;
