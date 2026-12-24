use std::collections::{BTreeSet, HashMap};
use std::mem::replace;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, RwLock};

use crate::cache_diagnostics::{CacheBreakDetector, CacheDiagnostic, CacheStats};
use crate::cancel::CancelFlag;
use crate::commands::{CommandContext, CommandRegistry, CommandResult, SlashCommand, default_registry};
use crate::compact::auto::{
    CompactError, autocompact, autocompact_with_notes, compact_failure_reason, extract_compact_metadata,
    should_autocompact,
};
use crate::compact::emergency::is_at_emergency_limit;
use crate::compact::estimate::{estimate_tokens_from_tool_image, estimate_tokens_from_tool_result};
use crate::compact::micro::{microcompact, should_microcompact};
use crate::compact::state::CompactState;
use crate::confirm::ToolConfirmer;
use crate::context_usage::{
    ContextState, ContextStatus, PromptUsage, estimate_content_tokens, estimate_messages_tokens, estimate_text_tokens,
    estimate_tool_definitions_tokens,
};
use crate::error::AgentError;
use crate::memory_recall::{
    MemoryRecallContext, MemoryRecallState, SkipReason, log_skip, query_text, recall_for_request,
};
use crate::memory_tool::MEMORY_TOOL_NAME;
use crate::orchestration::{ExecutionControl, execute_tool_calls_with_approval_cancel, execute_tool_calls_with_cancel};
use crate::output::{InfoLevel, OutputSink, OutputSinkHookObserver};
use crate::plan::approval::PlanSubmitContext;
use crate::plan::prompt::plan_mode_instructions;
use crate::plan::state::PlanState;
use crate::plan::tools::EXIT_PLAN_MODE_TOOL_NAME;
use crate::session::{Session, SessionManager};
use crate::session_memory::{self, PolledUpdate, SessionMemoryFile, SessionMemoryRuntime};
use crate::stream::StreamOutcome;
use crate::subagent::SubagentNotifier;
use crate::subagent::approval::SubagentApprovalHandle;
use crate::subagent::fork::{ForkSnapshot, history_for_fork};
use crate::tool_call::{
    DEFAULT_MAX_TOOL_CALL_FAILURE, DEFAULT_MAX_TOOL_CALL_MALFORMED, DeniedToolCall, ToolCallDenialReason,
    ToolCallFailureFingerprint, ToolCallMalformedFingerprint, merge_tool_results, tool_call_failure_fingerprint,
    tool_call_malformed_fingerprint, tool_call_malformed_reason,
};
use crate::tool_policy::ToolPolicy;
use crate::turn::{FinalizationReason, ToolLoopWarning, TurnGuardAction, TurnGuards, TurnKind, TurnOutcome};
use aion_compact::CompactLevel;
use aion_config::compact::CompactConfig;
use aion_config::compat::ProviderCompat;
use aion_config::config::Config;
use aion_config::hooks::{HookContext, HookEngine, HookEvent, HookOutcome, HookOutputMessage};
use aion_protocol::events::ToolCategory;
use aion_protocol::writer::ProtocolEmitter;
use aion_protocol::{PlanApprovalManager, QuestionManager, ToolApprovalManager};
use aion_providers::provider::{LlmProvider, create_provider};
use aion_tools::ask_user_question::ASK_USER_QUESTION_TOOL_NAME;
use aion_tools::registry::ToolRegistry;
use aion_types::llm::{LlmEvent, LlmRequest, ThinkingConfig};
use aion_types::message::{ContentBlock, ImageInputCapability, Message, Role, StopReason, TokenUsage};
use aion_types::skill_types::{ContextModifier, PlanModeTransition, effort_to_string};
use aion_types::tool::ToolDef;
use anyhow::{Error as AnyhowError, Result as AnyhowResult};
use chrono::Utc;
use serde_json::{Value, to_string};
use tokio::sync::mpsc::Receiver;
use tracing::{Instrument, debug, error, info, info_span, warn};
use uuid::Uuid;

/// Reason an [`AgentResult::text`] is a synthetic fallback rather than
/// model-produced output.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FinalizationFallback {
    TurnBudget,
    ToolFailure,
    MaxTokens,
    EmptyFinal,
}

impl From<FinalizationReason> for FinalizationFallback {
    fn from(reason: FinalizationReason) -> Self {
        match reason {
            FinalizationReason::TurnBudget => Self::TurnBudget,
            FinalizationReason::ToolFailure => Self::ToolFailure,
            FinalizationReason::MaxTokens => Self::MaxTokens,
            FinalizationReason::EmptyFinal => Self::EmptyFinal,
        }
    }
}

#[derive(Debug)]
pub struct AgentResult {
    pub text: String,
    pub stop_reason: StopReason,
    pub usage: TokenUsage,
    pub turns: usize,
    /// Set when `text` came from the finalization fallback path instead of a
    /// valid model answer. Hosts must not treat such text as a real answer.
    pub finalization_fallback: Option<FinalizationFallback>,
}

/// Result of a side-effect-free single-turn
/// [`AgentEngine::run_ephemeral_prompt`] call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EphemeralReply {
    /// Full visible assistant text produced by the provider.
    pub text: String,
    /// `true` when the turn did not end as a clean final text answer: the
    /// model returned tool calls (which are never executed) or the stream
    /// ended with a non-`EndTurn` stop reason (e.g. `MaxTokens`). An empty
    /// clean `EndTurn` reply keeps `is_error == false`. Provider errors are
    /// returned as `Err` instead of a reply.
    pub is_error: bool,
}

/// Corrective prompt injected before the single tool-enabled retry that
/// follows an empty final response. Some models put the intended tool call
/// (or the whole answer) inside reasoning content; a normal turn with tools
/// still available lets them recover, unlike the tool-less finalization path.
const EMPTY_FINAL_RETRY_PROMPT: &str = "The previous response contained no visible answer text. Respond again now: provide the answer as visible text, or issue the intended tool call as a proper tool call. Do not leave the answer or tool calls inside reasoning.";

/// Corrective prompt injected before the single tool-enabled retry that
/// follows a MaxTokens truncation that produced no visible answer text and no
/// tool calls (reasoning-only output spent the whole output budget). Entering
/// the tool-less finalization turn directly made models explain that they were
/// forbidden from calling tools and end without delivering the work; a normal
/// turn with tools available lets them emit the intended tool call or answer.
const MAX_TOKENS_REASONING_RETRY_PROMPT: &str = "The previous response hit the token limit while producing reasoning only, with no visible answer and no tool call. Continue the task now with tools available: issue the intended tool call as a proper tool call, or provide a concise visible answer. Do not put tool calls or the entire answer inside reasoning.";

/// Who initiated the NEXT run. Default: `User` (host UI / IM / CLI input).
///
/// Hosts that inject system turns (for example team auto-continue or mailbox
/// wake-ups) mark them `System` so per-turn side features such as memory
/// recall can skip them.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum TurnOrigin {
    #[default]
    User,
    System,
}

pub struct AgentEngine {
    // Provider request configuration.
    /// Shared LLM provider used to issue model requests.
    provider: Arc<dyn LlmProvider>,
    /// Resolved provider compatibility and capability settings.
    compat: ProviderCompat,
    /// Optional provider-neutral thinking configuration for model requests.
    thinking: Option<ThinkingConfig>,
    /// Base system prompt sent with each model request.
    system_prompt: String,
    /// Active model identifier used for provider requests.
    model: String,
    /// Persisted reasoning effort, updated by skill context modifiers.
    /// Carried into each model turn's LlmRequest.reasoning_effort.
    reasoning_effort: Option<String>,

    // Conversation and run state.
    /// Conversation history used to build the next provider request.
    messages: Vec<Message>,
    /// Cumulative token usage across the active session/run.
    total_usage: TokenUsage,
    /// Output message ID for the currently streaming run.
    msg_id: String,
    /// Turn id for the NEXT run, supplied by the host (e.g. AionCore passes
    /// its conversation-layer turn id so DB rows and session messages share
    /// one anchor). Consumed by `run_inner`; when absent a fresh id is minted.
    pending_turn_id: Option<String>,
    /// Origin of the NEXT run, supplied by the host for system-generated
    /// turns (team auto-continue / mailbox wake-ups). Consumed once at the
    /// public run entry points; unset defaults to [`TurnOrigin::User`].
    pending_turn_origin: Option<TurnOrigin>,
    /// Turn id of the current (or most recently finished) run. Stamped on
    /// every message appended via `push_history`, including late
    /// `abort_current_turn` tool results.
    current_turn_id: Option<String>,
    /// Maximum output tokens requested from the provider per turn.
    max_tokens: Option<u32>,
    /// Optional cap on counted model turns within a single run.
    max_turns_per_run: Option<usize>,
    /// Consecutive malformed tool-call round limit before aborting.
    max_tool_call_malformed_turns: usize,
    /// Consecutive failed tool-call round limit before aborting.
    max_tool_call_failure_turns: usize,

    // Tool execution policy.
    /// Registry of tools available to the engine.
    tools: ToolRegistry,
    /// Runtime authorization applied to tool advertisement and execution.
    tool_policy: ToolPolicy,
    /// Shared tool confirmer used for approval policy decisions.
    confirmer: Arc<Mutex<ToolConfirmer>>,
    /// Tool names currently allowed without additional approval.
    allow_list: Vec<String>,
    /// Optional hook engine for lifecycle and tool hooks.
    hooks: Option<HookEngine>,

    // Session persistence.
    /// Optional session manager used when persistence is enabled.
    session_manager: Option<SessionManager>,
    /// Active session record updated as the conversation progresses.
    current_session: Option<Session>,

    // Output and host protocol integration.
    /// Sink for user-visible and host-visible output events.
    output: Arc<dyn OutputSink>,
    /// Optional host approval manager for JSON stream tool approvals.
    approval_manager: Option<Arc<ToolApprovalManager>>,
    /// Shared runtime slot that lets spawned sub-agents read the parent's
    /// approval channel after the host attaches it.
    subagent_approval: SubagentApprovalHandle,
    /// Optional host question manager for the `AskUserQuestion` tool.
    ask_manager: Option<Arc<QuestionManager>>,
    /// Optional host manager for `ExitPlanMode` plan approvals.
    plan_approval_manager: Option<Arc<PlanApprovalManager>>,
    /// Workspace root used to resolve plan files for ExitPlanMode.
    workspace: PathBuf,
    /// Absolute plan directory (`config.plan.plan_directory` resolved against workspace).
    plan_directory: PathBuf,
    /// Optional protocol emitter used to send structured host events.
    protocol_writer: Option<Arc<dyn ProtocolEmitter>>,
    /// Optional cooperative cancellation flag (used by background sub-agents).
    cancel_flag: Option<Arc<CancelFlag>>,
    /// Optional queue of background sub-agent completion notices injected at
    /// the start of a run and before every model turn.
    subagent_notifier: Option<Arc<SubagentNotifier>>,
    /// Optional shared slot where the engine publishes a fork snapshot at the
    /// start of each tool round; `None` disables publishing (sub-agent engines).
    fork_snapshot_slot: Option<Arc<RwLock<Option<ForkSnapshot>>>>,
    /// Tool names rejected at execution time for forked sub-agents while the
    /// advertised tool definitions stay identical to the parent request.
    fork_denied_tools: BTreeSet<String>,

    // Compaction and plan-mode state.
    /// Static compaction thresholds, flags, and sizing configuration.
    compact_config: CompactConfig,
    /// Runtime context-size and compaction circuit-breaker state.
    compact_state: CompactState,
    /// Persisted usage, source, and successful compaction counters.
    context_state: ContextState,
    /// Estimated category metadata for the system prompt.
    prompt_usage: PromptUsage,
    /// Active compaction strategy level.
    compact_level: CompactLevel,
    /// Whether TOON-formatted compaction output is enabled.
    toon_enabled: bool,
    /// Runtime plan mode state and restoration data.
    plan_state: PlanState,
    /// Shared flag read by EnterPlanMode/ExitPlanMode tools to validate transitions.
    /// Updated by the engine when processing PlanModeTransition modifiers.
    plan_active_flag: Option<Arc<AtomicBool>>,

    // Diagnostics and command handling.
    /// Prompt cache break detector for diagnostics.
    cache_detector: CacheBreakDetector,
    /// Query-based memory recall: config, memory directory, and session state.
    memory_recall: MemoryRecallContext,
    /// Background session-memory notes: config and runtime state.
    session_memory: SessionMemoryRuntime,
    /// Slash command registry used before normal model execution.
    commands: CommandRegistry,
}

impl Drop for AgentEngine {
    /// Clear the published fork snapshot so a dropped engine never leaves its
    /// last snapshot (full message history and tool registry) alive through a
    /// slot handle that outlives it.
    fn drop(&mut self) {
        let Some(slot) = self.fork_snapshot_slot.as_ref() else {
            return;
        };
        match slot.write() {
            Ok(mut guard) => *guard = None,
            Err(poisoned) => *poisoned.into_inner() = None,
        }
    }
}

/// Maximum time `run_session_end_hooks` waits for advisory `session_end`
/// hooks so process exit is never blocked indefinitely.
pub const SESSION_END_GRACE_MS: u64 = 3_000;

impl AgentEngine {
    pub fn new(config: Config, tools: ToolRegistry, output: Arc<dyn OutputSink>, cwd: PathBuf) -> Self {
        let provider = create_provider(&config);
        Self::new_with_provider(provider, config, tools, output, cwd)
    }

    /// Create an engine with an externally-provided provider (for sub-agent sharing)
    pub fn new_with_provider(
        provider: Arc<dyn LlmProvider>,
        config: Config,
        tools: ToolRegistry,
        output: Arc<dyn OutputSink>,
        cwd: PathBuf,
    ) -> Self {
        Self::new_with_provider_and_env(provider, config, tools, output, cwd, Vec::new())
    }

    pub fn new_with_provider_and_env(
        provider: Arc<dyn LlmProvider>,
        config: Config,
        tools: ToolRegistry,
        output: Arc<dyn OutputSink>,
        cwd: PathBuf,
        runtime_env: Vec<(String, String)>,
    ) -> Self {
        let system_prompt = config.system_prompt.clone().unwrap_or_default();
        let confirmer = ToolConfirmer::new(config.tools.auto_approve, config.tools.allow_list.clone());

        let session_manager = if config.session.enabled {
            Some(SessionManager::new(
                config.session.directory.clone().into(),
                config.session.max_sessions,
            ))
        } else {
            None
        };

        let allow_list = config.tools.allow_list.clone();
        let compact_config = config.compact.clone();

        let prompt_usage = PromptUsage::from_system_prompt(&system_prompt);
        let plan_directory = resolve_plan_directory(&cwd, &config.plan.plan_directory);
        let workspace = cwd.clone();
        let mut engine = Self {
            provider,
            model: config.model,
            max_tokens: config.max_tokens,
            thinking: config.thinking,
            compat: config.compat.clone(),
            system_prompt,
            reasoning_effort: None,
            messages: Vec::new(),
            total_usage: TokenUsage::default(),
            msg_id: String::new(),
            pending_turn_id: None,
            pending_turn_origin: None,
            current_turn_id: None,
            max_turns_per_run: config.max_turns,
            max_tool_call_malformed_turns: config
                .max_tool_call_malformed_turns
                .unwrap_or(DEFAULT_MAX_TOOL_CALL_MALFORMED),
            max_tool_call_failure_turns: config
                .max_tool_call_failure_turns
                .unwrap_or(DEFAULT_MAX_TOOL_CALL_FAILURE),
            tools,
            tool_policy: ToolPolicy::default(),
            confirmer: Arc::new(Mutex::new(confirmer)),
            allow_list,
            hooks: Some(
                HookEngine::new_with_env(config.hooks.clone(), cwd.clone(), runtime_env)
                    .with_observer(Arc::new(OutputSinkHookObserver::new(Arc::clone(&output)))),
            ),
            session_manager,
            current_session: None,
            output,
            approval_manager: None,
            subagent_approval: SubagentApprovalHandle::new(),
            ask_manager: None,
            plan_approval_manager: None,
            workspace,
            plan_directory,
            protocol_writer: None,
            cancel_flag: None,
            subagent_notifier: None,
            fork_snapshot_slot: None,
            fork_denied_tools: BTreeSet::new(),
            compact_config,
            compact_state: CompactState::new(),
            context_state: ContextState::default(),
            prompt_usage,
            compact_level: config.compact.compaction,
            toon_enabled: config.compact.toon,
            plan_state: PlanState::default(),
            plan_active_flag: None,
            cache_detector: CacheBreakDetector::new(),
            memory_recall: MemoryRecallContext {
                config: config.memory.recall.clone(),
                memory_dir: config.memory_dir.clone(),
                state: MemoryRecallState::default(),
            },
            session_memory: SessionMemoryRuntime {
                config: config.session_memory.clone(),
                state: Default::default(),
            },
            commands: default_registry(),
        };
        engine.refresh_local_context_estimate();
        engine
    }

    /// Create from a resumed session
    pub fn resume(
        config: Config,
        tools: ToolRegistry,
        output: Arc<dyn OutputSink>,
        session: Session,
        cwd: PathBuf,
    ) -> Self {
        let provider = create_provider(&config);
        Self::resume_with_provider(provider, config, tools, output, session, cwd)
    }

    /// Create from a resumed session with an externally-provided provider
    pub fn resume_with_provider(
        provider: Arc<dyn LlmProvider>,
        config: Config,
        tools: ToolRegistry,
        output: Arc<dyn OutputSink>,
        session: Session,
        cwd: PathBuf,
    ) -> Self {
        Self::resume_with_provider_and_env(provider, config, tools, output, session, cwd, Vec::new())
    }

    pub fn resume_with_provider_and_env(
        provider: Arc<dyn LlmProvider>,
        config: Config,
        tools: ToolRegistry,
        output: Arc<dyn OutputSink>,
        session: Session,
        cwd: PathBuf,
        runtime_env: Vec<(String, String)>,
    ) -> Self {
        let system_prompt = config.system_prompt.clone().unwrap_or_default();
        let confirmer = ToolConfirmer::new(config.tools.auto_approve, config.tools.allow_list.clone());

        let session_manager = if config.session.enabled {
            Some(SessionManager::new(
                config.session.directory.clone().into(),
                config.session.max_sessions,
            ))
        } else {
            None
        };

        let allow_list = config.tools.allow_list.clone();
        let compact_config = config.compact.clone();

        let prompt_usage = PromptUsage::from_system_prompt(&system_prompt);
        let context_state = session.context_state.clone();
        let mut compact_state = CompactState::new();
        compact_state.last_input_tokens = context_state.context_usage;
        let plan_directory = resolve_plan_directory(&cwd, &config.plan.plan_directory);
        let workspace = cwd.clone();
        let mut engine = Self {
            provider,
            model: config.model.clone(),
            max_tokens: config.max_tokens,
            thinking: config.thinking,
            compat: config.compat.clone(),
            system_prompt,
            reasoning_effort: None,
            messages: session.messages.clone(),
            total_usage: session.total_usage.clone(),
            msg_id: String::new(),
            pending_turn_id: None,
            pending_turn_origin: None,
            current_turn_id: None,
            max_turns_per_run: config.max_turns,
            max_tool_call_malformed_turns: config
                .max_tool_call_malformed_turns
                .unwrap_or(DEFAULT_MAX_TOOL_CALL_MALFORMED),
            max_tool_call_failure_turns: config
                .max_tool_call_failure_turns
                .unwrap_or(DEFAULT_MAX_TOOL_CALL_FAILURE),
            tools,
            tool_policy: ToolPolicy::default(),
            confirmer: Arc::new(Mutex::new(confirmer)),
            allow_list,
            hooks: Some(
                HookEngine::new_with_env(config.hooks.clone(), cwd, runtime_env)
                    .with_observer(Arc::new(OutputSinkHookObserver::new(Arc::clone(&output)))),
            ),
            session_manager,
            current_session: Some(session),
            output,
            approval_manager: None,
            subagent_approval: SubagentApprovalHandle::new(),
            ask_manager: None,
            plan_approval_manager: None,
            workspace,
            plan_directory,
            protocol_writer: None,
            cancel_flag: None,
            subagent_notifier: None,
            fork_snapshot_slot: None,
            fork_denied_tools: BTreeSet::new(),
            compact_config,
            compact_state,
            context_state,
            prompt_usage,
            compact_level: config.compact.compaction,
            toon_enabled: config.compact.toon,
            plan_state: PlanState::default(),
            plan_active_flag: None,
            cache_detector: CacheBreakDetector::new(),
            memory_recall: MemoryRecallContext {
                config: config.memory.recall.clone(),
                memory_dir: config.memory_dir.clone(),
                state: MemoryRecallState::default(),
            },
            session_memory: SessionMemoryRuntime {
                config: config.session_memory.clone(),
                state: Default::default(),
            },
            commands: default_registry(),
        };
        engine.memory_recall.state.rebuild_from_messages(&engine.messages);
        engine.load_session_memory_from_disk();
        if engine.context_state.context_usage == 0 {
            engine.refresh_local_context_estimate();
        }
        engine
    }

    pub fn compaction_level(&self) -> CompactLevel {
        self.compact_level
    }

    /// Get a reference to the shared provider
    pub fn provider(&self) -> &Arc<dyn LlmProvider> {
        &self.provider
    }

    /// Get a reference to the resolved compat settings
    pub fn compat(&self) -> &ProviderCompat {
        &self.compat
    }

    pub fn tool_names(&self) -> Vec<String> {
        self.tools.tool_names()
    }

    pub fn registry_mut(&mut self) -> &mut ToolRegistry {
        &mut self.tools
    }

    /// Replace the runtime authorization policy for registered tools.
    pub(crate) fn set_tool_policy(&mut self, tool_policy: ToolPolicy) {
        let changed = self.tool_policy != tool_policy;
        self.tool_policy = tool_policy;
        if changed {
            self.refresh_local_context_estimate();
        }
    }

    /// Replace bootstrap-derived prompt category metadata.
    pub(crate) fn set_prompt_usage(&mut self, prompt_usage: PromptUsage) {
        self.prompt_usage = prompt_usage;
    }

    /// Set the resolved memory directory used by query-based recall.
    pub(crate) fn set_memory_recall_dir(&mut self, memory_dir: Option<PathBuf>) {
        self.memory_recall.memory_dir = memory_dir;
    }

    /// Get the current session ID (if sessions are enabled and initialized)
    pub fn current_session_id(&self) -> Option<String> {
        self.current_session.as_ref().map(|s| s.id.clone())
    }

    /// Return the current context accounting status for SDK hosts.
    pub fn context_status(&self) -> ContextStatus {
        ContextStatus {
            schema_version: self.context_state.schema_version,
            model: self.model.clone(),
            context_window: self.compact_config.context_window as u64,
            context_usage: self.context_state.context_usage,
            source: self.context_state.source,
            compact_count: self.context_state.compact_count,
            microcompact_count: self.context_state.microcompact_count,
            updated_at: self.context_state.updated_at,
        }
    }

    /// Get a reference to the output sink
    pub fn output(&self) -> &dyn OutputSink {
        self.output.as_ref()
    }

    pub fn set_approval_manager(&mut self, mgr: Arc<ToolApprovalManager>) {
        self.approval_manager = Some(mgr);
        self.publish_subagent_approval_channel();
    }

    /// Share the parent approval channel with sub-agents spawned by this
    /// engine's runtime. The channel becomes available once both an approval
    /// manager and a protocol writer are attached.
    pub(crate) fn set_subagent_approval_handle(&mut self, handle: SubagentApprovalHandle) {
        self.subagent_approval = handle;
        self.publish_subagent_approval_channel();
    }

    fn publish_subagent_approval_channel(&self) {
        self.subagent_approval
            .publish(self.approval_manager.as_ref(), self.protocol_writer.as_ref());
    }

    pub fn set_ask_manager(&mut self, mgr: Arc<QuestionManager>) {
        self.ask_manager = Some(mgr);
    }

    pub fn set_plan_approval_manager(&mut self, mgr: Arc<PlanApprovalManager>) {
        self.plan_approval_manager = Some(mgr);
    }

    pub fn set_protocol_writer(&mut self, writer: Arc<dyn ProtocolEmitter>) {
        self.protocol_writer = Some(writer);
        self.publish_subagent_approval_channel();
    }

    /// Attach a cooperative cancellation flag. The engine checks it at safe
    /// boundaries (stream wait, turn start, tool-round start) and returns
    /// [`AgentError::Interrupted`] when it is set.
    pub fn set_cancel_flag(&mut self, flag: Arc<CancelFlag>) {
        self.cancel_flag = Some(flag);
    }

    /// Attach the background sub-agent completion notifier shared with the
    /// sub-agent runtime. Pending notices are drained into synthetic user
    /// messages at the start of a run and before every model turn.
    pub(crate) fn set_subagent_notifier(&mut self, notifier: Arc<SubagentNotifier>) {
        self.subagent_notifier = Some(notifier);
    }

    /// Install the shared slot where this (parent) engine publishes a fork
    /// snapshot at the start of each tool round.
    pub(crate) fn set_fork_snapshot_slot(&mut self, slot: Arc<RwLock<Option<ForkSnapshot>>>) {
        self.fork_snapshot_slot = Some(slot);
    }

    /// Reject the given tool names at execution time. Used by forked
    /// sub-agents: tool definitions stay identical to the parent request so
    /// the prompt-cache prefix matches, while denied calls fail without side
    /// effects.
    pub(crate) fn set_fork_denied_tools(&mut self, denied: BTreeSet<String>) {
        self.fork_denied_tools = denied;
    }

    /// Seed a forked engine with the parent's completed conversation history.
    pub fn seed_fork_context(&mut self, messages: Vec<Message>) {
        self.messages = messages;
        self.memory_recall.state.rebuild_from_messages(&self.messages);
        self.refresh_local_context_estimate();
        self.compact_state.last_input_tokens = self.context_state.context_usage;
    }

    /// Publish a snapshot of the current context for `subagent_type: "fork"`.
    /// No-op when no slot is installed (sub-agent engines).
    pub(crate) fn publish_fork_snapshot(&self) {
        let Some(slot) = self.fork_snapshot_slot.as_ref() else {
            return;
        };
        let snapshot = ForkSnapshot {
            system_prompt: self.system_prompt.clone(),
            messages: history_for_fork(&self.messages),
            model: self.model.clone(),
            tool_policy: self.tool_policy.clone(),
            tools: self.tools.clone(),
            max_tokens: self.max_tokens,
            thinking: self.thinking.clone(),
            compat: self.compat.clone(),
            parent_context_usage: self.context_state.context_usage,
        };
        match slot.write() {
            Ok(mut guard) => *guard = Some(snapshot),
            Err(poisoned) => *poisoned.into_inner() = Some(snapshot),
        }
    }

    fn drain_subagent_notice_message(&mut self) -> Option<String> {
        self.subagent_notifier.as_ref()?.drain_message()
    }

    /// Prepend pending completion notices to the first user message of a run.
    async fn inject_subagent_notices_at_run_start(&mut self, content_blocks: &mut Vec<ContentBlock>) {
        if let Some(text) = self.drain_subagent_notice_message() {
            self.run_notification_hooks("background_notice", &text).await;
            content_blocks.insert(0, ContentBlock::Text { text });
            info!(target: "aion_agent", "injected background task notifications at run start");
        }
    }

    /// Append pending completion notices as a synthetic user message at a turn
    /// boundary so the next model call observes them without interrupting the
    /// current stream or tool round.
    async fn inject_subagent_notices_at_boundary(&mut self) {
        let Some(text) = self.drain_subagent_notice_message() else {
            return;
        };
        self.run_notification_hooks("background_notice", &text).await;
        let blocks = vec![ContentBlock::Text { text }];
        let added_tokens = estimate_content_tokens(&blocks);
        self.push_history(Role::User, blocks);
        self.record_local_context_addition(added_tokens);
        self.save_session();
        info!(target: "aion_agent", "injected background task notifications at turn boundary");
    }

    pub fn clear_cancel_flag(&mut self) {
        self.cancel_flag = None;
    }

    /// Run the optional query-based memory recall side-query for this user
    /// turn and prepend the rendered `<recalled_memories>` block when one is
    /// produced. Never fails the turn and never emits output events.
    ///
    /// System-origin turns (host-injected auto-continue / mailbox wake-ups)
    /// skip recall entirely: no side-query, no call-budget, shown-set or
    /// cooldown consumption.
    async fn maybe_recall_memory(&mut self, query: &str, content_blocks: &mut Vec<ContentBlock>, origin: TurnOrigin) {
        if origin != TurnOrigin::User {
            log_skip(SkipReason::NonUserOrigin);
            return;
        }
        let provider = Arc::clone(&self.provider);
        let cancel = self.cancel_flag.clone();
        let Some(block) = recall_for_request(
            provider.as_ref(),
            &self.model,
            self.memory_recall.memory_dir.as_deref(),
            &self.memory_recall.config,
            &mut self.memory_recall.state,
            query,
            cancel.as_deref(),
        )
        .await
        else {
            return;
        };
        content_blocks.insert(0, ContentBlock::Text { text: block });
    }

    /// Mark memories the model read successfully with the `Memory` tool as
    /// already shown so they are not recalled again in this conversation.
    fn record_memory_reads(&mut self, tool_calls: &[ContentBlock], tool_results: &[ContentBlock]) {
        let mut read_filenames: HashMap<&str, String> = HashMap::new();
        for call in tool_calls {
            let ContentBlock::ToolUse { id, name, input, .. } = call else {
                continue;
            };
            if name != MEMORY_TOOL_NAME {
                continue;
            }
            if input.get("action").and_then(Value::as_str) != Some("read") {
                continue;
            }
            let Some(filename) = input.get("filename").and_then(Value::as_str) else {
                continue;
            };
            let filename = filename.trim();
            if !filename.is_empty() {
                read_filenames.insert(id.as_str(), filename.to_string());
            }
        }
        if read_filenames.is_empty() {
            return;
        }
        for result in tool_results {
            let ContentBlock::ToolResult {
                tool_use_id, is_error, ..
            } = result
            else {
                continue;
            };
            if *is_error {
                continue;
            }
            if let Some(filename) = read_filenames.get(tool_use_id.as_str()) {
                self.memory_recall.state.mark_shown(filename);
            }
        }
    }

    fn session_memory_path(&self) -> Option<PathBuf> {
        let manager = self.session_manager.as_ref()?;
        let session = self.current_session.as_ref()?;
        Some(manager.session_memory_path(&session.id))
    }

    fn load_session_memory_from_disk(&mut self) {
        if !self.session_memory.config.enabled {
            return;
        }
        let Some(path) = self.session_memory_path() else {
            return;
        };
        match session_memory::load_session_memory_file(&path) {
            Ok(Some(file)) => {
                if file.covered_through <= self.messages.len() {
                    let covered = file.covered_through;
                    let notes_chars = file.notes.chars().count();
                    self.session_memory.state.apply_loaded(file, self.messages.len());
                    info!(
                        target: "aion_agent",
                        notes_chars,
                        covered_through = covered,
                        "session memory loaded"
                    );
                } else {
                    debug!(
                        target: "aion_agent",
                        covered_through = file.covered_through,
                        history_messages = self.messages.len(),
                        "session memory stale cursor ignored"
                    );
                }
            }
            Ok(None) => {}
            Err(reason) => warn!(target: "aion_agent", reason, "session memory load failed"),
        }
    }

    fn reset_session_memory_after_compaction(&mut self, messages_len: usize) {
        if !self.session_memory.config.enabled {
            return;
        }
        self.session_memory.state.reset_after_compaction(messages_len);
        if let Some(path) = self.session_memory_path()
            && let Err(reason) = session_memory::clear_session_memory_file(&path)
        {
            warn!(target: "aion_agent", reason, "session memory persist failed");
        }
        info!(
            target: "aion_agent",
            covered_through = messages_len,
            "session memory reset after compaction"
        );
    }

    /// Collect a finished background notes extraction (non-blocking) and
    /// persist it when it succeeded.
    fn poll_session_memory_update(&mut self) {
        if !self.session_memory.config.enabled || self.session_memory.state.in_flight.is_none() {
            return;
        }
        let Some(path) = self.session_memory_path() else {
            self.session_memory.state.cancel_in_flight();
            return;
        };
        match session_memory::poll_extract(&mut self.session_memory.state) {
            PolledUpdate::Pending => {}
            PolledUpdate::Updated {
                parsed,
                duration_ms,
                covered_through,
                tool_calls_at_update,
            } => {
                let file = SessionMemoryFile {
                    version: session_memory::SESSION_MEMORY_VERSION,
                    updated_at: Utc::now(),
                    covered_through,
                    tool_calls_at_update,
                    notes: parsed.text.clone(),
                };
                if let Err(reason) = session_memory::persist_session_memory_file(&path, &file) {
                    warn!(target: "aion_agent", reason, "session memory persist failed");
                }
                self.session_memory.state.notes = parsed.text.clone();
                self.session_memory.state.covered_through = covered_through;
                let updates_used = self.session_memory.state.updates_used;
                session_memory::log_updated(duration_ms, &parsed, covered_through, updates_used);
            }
            PolledUpdate::Failed { reason, duration_ms } => {
                session_memory::log_failed(reason, duration_ms);
            }
        }
    }

    /// Schedule a background notes extraction when the gates allow it.
    fn maybe_schedule_session_memory_update(&mut self) {
        if !self.session_memory.config.enabled {
            return;
        }
        let new_messages = self
            .messages
            .len()
            .saturating_sub(self.session_memory.state.covered_through);
        if let Some(reason) = session_memory::update_skip_reason(
            &self.session_memory.config,
            self.session_memory.state.in_flight.is_some(),
            self.session_memory.state.tool_calls_since_update,
            new_messages,
            self.session_memory.state.updates_used,
            self.is_cancelled(),
        ) {
            session_memory::log_skipped(reason);
            return;
        }
        if self.session_memory_path().is_none() {
            session_memory::log_skipped("no_session");
            return;
        }
        let covered = self.session_memory.state.covered_through.min(self.messages.len());
        let transcript = session_memory::render_delta_transcript(
            &self.messages,
            covered,
            self.session_memory.config.max_transcript_chars,
            self.session_memory.config.max_tool_result_chars,
        );
        if transcript.trim().is_empty() {
            session_memory::log_skipped("empty_delta");
            return;
        }
        let config = self.session_memory.config.clone();
        let request =
            session_memory::build_extract_request(&self.model, &self.session_memory.state.notes, &transcript, &config);
        let covered_through = self.messages.len();
        let tool_calls_total = self.session_memory.state.tool_calls_total;
        self.session_memory.state.updates_used = self.session_memory.state.updates_used.saturating_add(1);
        self.session_memory.state.tool_calls_since_update = 0;
        let in_flight = session_memory::spawn_extract(
            Arc::clone(&self.provider),
            request,
            config.extract_timeout_ms,
            config.max_note_chars,
            covered_through,
            tool_calls_total,
        );
        self.session_memory.state.in_flight = Some(in_flight);
        info!(
            target: "aion_agent",
            tool_calls_total,
            covered_through,
            delta_messages = covered_through.saturating_sub(covered),
            delta_chars = transcript.chars().count(),
            updates_used = self.session_memory.state.updates_used,
            "session memory update scheduled"
        );
    }

    fn is_cancelled(&self) -> bool {
        self.cancel_flag.as_ref().is_some_and(|flag| flag.is_cancelled())
    }

    /// Set the initial reasoning effort override (used by sub-agents spawned with an effort override).
    pub fn set_initial_reasoning_effort(&mut self, effort: Option<String>) {
        self.reasoning_effort = effort;
    }

    /// Set the shared plan-mode active flag.
    ///
    /// This flag is shared with EnterPlanMode/ExitPlanMode tools so they can
    /// validate transitions (e.g. reject double-entry).  The engine updates
    /// the flag when processing `PlanModeTransition` context modifiers.
    pub fn set_plan_active_flag(&mut self, flag: Arc<AtomicBool>) {
        self.plan_active_flag = Some(flag);
    }
}

impl AgentEngine {
    /// Run the agent loop with plain user input.
    ///
    /// This entry point is text-only: the input is wrapped in a single
    /// `ContentBlock::Text` and no markers are parsed. Slash commands are
    /// intercepted before any LLM call.
    pub async fn run(&mut self, user_input: &str, msg_id: &str) -> Result<AgentResult, AgentError> {
        // Consume the pending origin before any early return (slash commands).
        let turn_origin = self.pending_turn_origin.take().unwrap_or_default();
        // Slash command interception — before any LLM call.
        if let Some(result) = self.handle_command(user_input).await? {
            return Ok(result);
        }
        let blocks = vec![ContentBlock::Text {
            text: user_input.to_string(),
        }];
        self.run_with_blocks_with_origin(blocks, msg_id, turn_origin).await
    }

    /// Run the agent loop with structured content blocks.
    ///
    /// This is the host-integration entry point for multimodal input such as
    /// text and images. A single text block containing a recognized slash
    /// command is handled locally; multimodal inputs are never interpreted as
    /// commands.
    pub async fn run_with_blocks(
        &mut self,
        content_blocks: Vec<ContentBlock>,
        msg_id: &str,
    ) -> Result<AgentResult, AgentError> {
        let turn_origin = self.pending_turn_origin.take().unwrap_or_default();
        self.run_with_blocks_with_origin(content_blocks, msg_id, turn_origin)
            .await
    }

    async fn run_with_blocks_with_origin(
        &mut self,
        content_blocks: Vec<ContentBlock>,
        msg_id: &str,
        turn_origin: TurnOrigin,
    ) -> Result<AgentResult, AgentError> {
        let command_input = match content_blocks.as_slice() {
            [ContentBlock::Text { text }] => Some(text.clone()),
            _ => None,
        };
        if let Some(input) = command_input
            && let Some(result) = self.handle_command(&input).await?
        {
            return Ok(result);
        }

        let session_id = self.current_session.as_ref().map(|s| s.id.clone()).unwrap_or_default();
        let span = info_span!(
            target: "aion_agent",
            "agent_run",
            session_id = %session_id,
            msg_id = %msg_id,
        );
        let result = self
            .run_inner(content_blocks, msg_id, turn_origin)
            .instrument(span)
            .await;
        if matches!(result, Err(AgentError::Interrupted)) {
            self.session_memory.state.cancel_in_flight();
        }
        self.poll_session_memory_update();
        self.emit_turn_end_hooks(&result).await;
        result
    }

    /// Run one tool-less provider turn over a copy of the current context plus
    /// a temporary user `prompt`, without side effects.
    ///
    /// Intended for host-internal "invisible" consultations (for example
    /// asking the model whether to compact context). This method:
    ///
    /// - sends the current system prompt and a clone of the current history
    ///   with `prompt` appended as a temporary user message, and **no tools**;
    /// - consumes a single provider stream without calling any [`OutputSink`]
    ///   method (no Start/Text/Thinking/Tool/Info/Error/End callbacks);
    /// - never mutates history, session state or session files,
    ///   `total_usage`, `context_state`, turn ids, `msg_id` or cache
    ///   diagnostics state;
    /// - skips `run_compaction`, hooks (`user_prompt_submit`, `pre_compact`,
    ///   `turn_end`, ...), sub-agent notices, finalization and retry paths;
    /// - ignores tool calls instead of executing them.
    ///
    /// `prompt` is not parsed as a slash command. Provider and stream errors
    /// are returned as `Err`; see [`EphemeralReply::is_error`] for non-final
    /// model replies.
    ///
    /// Cancellation is independent of [`set_cancel_flag`](Self::set_cancel_flag):
    /// this method uses a fresh private flag and is cancelled by dropping the
    /// future. Use
    /// [`run_ephemeral_prompt_with_cancel`](Self::run_ephemeral_prompt_with_cancel)
    /// to cancel cooperatively from another task without touching the shared
    /// engine cancel flag.
    pub async fn run_ephemeral_prompt(&mut self, prompt: &str) -> Result<EphemeralReply, AgentError> {
        let cancel = CancelFlag::new();
        self.run_ephemeral_prompt_with_cancel(prompt, &cancel).await
    }

    /// Cancelable variant of
    /// [`run_ephemeral_prompt`](Self::run_ephemeral_prompt).
    ///
    /// The supplied `cancel` flag is independent of the engine-wide cancel
    /// flag. Setting it before the call returns [`AgentError::Interrupted`]
    /// without contacting the provider; setting it while the provider stream
    /// is open drops the stream and returns [`AgentError::Interrupted`].
    pub async fn run_ephemeral_prompt_with_cancel(
        &mut self,
        prompt: &str,
        cancel: &CancelFlag,
    ) -> Result<EphemeralReply, AgentError> {
        if cancel.is_cancelled() {
            return Err(AgentError::Interrupted);
        }
        let request = self.build_ephemeral_request(prompt);
        let mut rx = self.start_ephemeral_stream(&request, cancel).await?;
        let mut text = String::new();
        let mut tool_call_count = 0usize;
        let mut stop_reason = StopReason::EndTurn;
        while let Some(event) = self.next_ephemeral_event(&mut rx, cancel).await? {
            match event {
                LlmEvent::TextDelta(delta) => text.push_str(&delta),
                LlmEvent::ToolUse { .. } => tool_call_count += 1,
                LlmEvent::ThinkingDelta(_) | LlmEvent::ThinkingSignature(_) | LlmEvent::ProviderItem { .. } => {}
                LlmEvent::Done { stop_reason: sr, .. } => stop_reason = sr,
                LlmEvent::Error(message) => return Err(AgentError::ApiError(message)),
            }
        }
        let is_error = tool_call_count > 0 || stop_reason != StopReason::EndTurn;
        debug!(
            target: "aion_agent",
            prompt_bytes = prompt.len(),
            reply_bytes = text.len(),
            stop_reason = ?stop_reason,
            tool_call_count,
            is_error,
            "ephemeral prompt completed"
        );
        Ok(EphemeralReply { text, is_error })
    }

    /// Build the request for an ephemeral prompt: current system prompt and
    /// history clone plus a temporary user message, with no tools. Does not
    /// touch cache diagnostics or any engine state.
    fn build_ephemeral_request(&self, prompt: &str) -> LlmRequest {
        let image_input = self.compat.image_input();
        let system = if self.plan_state.is_active {
            format!("{}\n\n{}", self.system_prompt, plan_mode_instructions())
        } else {
            self.system_prompt.clone()
        };
        let mut messages = self.messages.clone();
        messages.push(Message::now(
            Role::User,
            vec![ContentBlock::Text {
                text: prompt.to_string(),
            }],
        ));
        project_image_input(&mut messages, image_input, &self.model);
        LlmRequest {
            model: self.model.clone(),
            system,
            messages,
            tools: Vec::new(),
            max_tokens: self.max_tokens,
            thinking: self.thinking.clone(),
            reasoning_effort: self.reasoning_effort.clone(),
        }
    }

    async fn start_ephemeral_stream(
        &self,
        request: &LlmRequest,
        cancel: &CancelFlag,
    ) -> Result<Receiver<LlmEvent>, AgentError> {
        if cancel.is_cancelled() {
            return Err(AgentError::Interrupted);
        }
        tokio::select! {
            biased;
            _ = cancel.cancelled() => Err(AgentError::Interrupted),
            result = self.provider.stream(request) => Ok(result?),
        }
    }

    async fn next_ephemeral_event(
        &self,
        rx: &mut Receiver<LlmEvent>,
        cancel: &CancelFlag,
    ) -> Result<Option<LlmEvent>, AgentError> {
        if cancel.is_cancelled() {
            return Err(AgentError::Interrupted);
        }
        tokio::select! {
            biased;
            _ = cancel.cancelled() => Err(AgentError::Interrupted),
            event = rx.recv() => Ok(event),
        }
    }

    /// Rebuild the `ToolSearch` deferred-tool catalog from the current
    /// registry (respecting the engine tool policy). Called after dynamic
    /// `AddMcpServer` connections register new (possibly deferred) tools such
    /// as the MCP resource tools.
    pub fn refresh_tool_search_defs(&mut self) {
        let exists = self
            .tools
            .to_tool_defs_filtered(|tool| tool.name() == "ToolSearch")
            .is_empty();
        if exists {
            return;
        }
        let defs = self
            .tools
            .to_tool_defs_filtered(|tool| tool.name() != "ToolSearch" && self.tool_policy.allows(tool.name()));
        self.tools
            .insert_or_replace(Box::new(aion_tools::tool_search::ToolSearchTool::new(defs)));
    }

    /// Set the turn id for the NEXT run. Hosts that mint their own turn ids
    /// (e.g. AionCore) pass them in so the session-side anchor matches their
    /// message store; without a pending id the engine mints one per run.
    pub fn set_next_turn_id(&mut self, turn_id: Option<String>) {
        self.pending_turn_id = turn_id;
    }

    /// Mark the origin of the NEXT run. Consumed once at the public run entry
    /// points (`run` / `run_with_blocks`) and reset afterwards; when unset the
    /// run is treated as [`TurnOrigin::User`].
    pub fn set_next_turn_origin(&mut self, origin: TurnOrigin) {
        self.pending_turn_origin = Some(origin);
    }

    /// Turn id of the current (or most recently finished) run.
    pub fn current_turn_id(&self) -> Option<&str> {
        self.current_turn_id.as_deref()
    }

    /// Append a message to the conversation history, stamped with the
    /// current run's turn id (the session-side fork anchor).
    fn push_history(&mut self, role: Role, content: Vec<ContentBlock>) {
        let mut message = Message::now(role, content);
        message.turn_id = self.current_turn_id.clone();
        self.messages.push(message);
    }

    async fn run_inner(
        &mut self,
        mut content_blocks: Vec<ContentBlock>,
        msg_id: &str,
        turn_origin: TurnOrigin,
    ) -> Result<AgentResult, AgentError> {
        self.msg_id = msg_id.to_string();
        self.current_turn_id = Some(
            self.pending_turn_id
                .take()
                .unwrap_or_else(|| Uuid::now_v7().to_string()),
        );
        let recall_query = query_text(&content_blocks);
        self.apply_user_prompt_hooks(&mut content_blocks).await?;
        self.inject_subagent_notices_at_run_start(&mut content_blocks).await;
        self.maybe_recall_memory(&recall_query, &mut content_blocks, turn_origin)
            .await;
        self.output.emit_stream_start(msg_id);

        let user_tokens = estimate_content_tokens(&content_blocks);
        self.push_history(Role::User, content_blocks);
        self.record_local_context_addition(user_tokens);
        self.save_session();

        let mut guards = TurnGuards::new(
            self.max_turns_per_run,
            self.max_tool_call_malformed_turns,
            self.max_tool_call_failure_turns,
        );
        loop {
            if self.is_cancelled() {
                self.save_session();
                return Err(AgentError::Interrupted);
            }
            self.inject_subagent_notices_at_boundary().await;
            if let Some(limit) = guards.turn_budget_reached() {
                self.save_session();
                let message = format!(
                    "Stopped after reaching the turn budget (max_turns={limit}); the task did not converge. Try adjusting the request or retrying."
                );
                warn!(target: "aion_agent", limit, "stopping agent run at turn budget");
                self.output.emit_error(&message);
                return Ok(AgentResult {
                    text: String::new(),
                    stop_reason: StopReason::MaxTurns,
                    usage: self.total_usage.clone(),
                    turns: guards.counted_turns(),
                    finalization_fallback: None,
                });
            }

            let outcome = self.run_turn(TurnKind::Normal).await?;
            guards.record_counted_turn();

            let tool_calls = match TurnOutcome::from_stream(outcome) {
                TurnOutcome::ToolRound(outcome) => {
                    let assistant_content = build_assistant_content(&outcome);
                    self.push_history(Role::Assistant, assistant_content);
                    self.save_session();
                    outcome.tool_calls
                }
                TurnOutcome::Final(outcome) => {
                    let assistant_content = build_assistant_content(&outcome);
                    self.push_history(Role::Assistant, assistant_content);
                    self.save_session();
                    return Ok(AgentResult {
                        text: outcome.assistant_text,
                        stop_reason: outcome.stop_reason,
                        usage: self.total_usage.clone(),
                        turns: guards.counted_turns(),
                        finalization_fallback: None,
                    });
                }
                TurnOutcome::Truncated(outcome) => {
                    let has_visible_text = !outcome.assistant_text.trim().is_empty();
                    if !has_visible_text {
                        // Reasoning-only truncation (BUG-168): no visible answer
                        // and no tool call, so going straight to the tool-less
                        // finalization turn makes the model explain why it did
                        // not use tools and end empty-handed. Retry once as a
                        // normal turn with tools available, mirroring the
                        // EmptyFinal recovery path.
                        let retry_allowed = guards.allow_max_tokens_reasoning_retry();
                        warn!(
                            target: "aion_agent",
                            stop_reason = ?outcome.stop_reason,
                            assistant_text_bytes = outcome.assistant_text.len(),
                            thinking_text_bytes = outcome.thinking_text.len(),
                            tool_call_count = outcome.tool_calls.len(),
                            retried = !retry_allowed,
                            retry_available = retry_allowed,
                            "provider turn hit the token limit with reasoning only"
                        );
                        if retry_allowed {
                            info!(
                                target: "aion_agent",
                                turns = guards.counted_turns(),
                                assistant_text_bytes = outcome.assistant_text.len(),
                                thinking_text_bytes = outcome.thinking_text.len(),
                                tool_call_count = outcome.tool_calls.len(),
                                "retrying a reasoning-only max-tokens turn once with tools enabled"
                            );
                            let retry_blocks = vec![ContentBlock::Text {
                                text: MAX_TOKENS_REASONING_RETRY_PROMPT.to_string(),
                            }];
                            self.record_local_context_addition(estimate_content_tokens(&retry_blocks));
                            self.push_history(Role::User, retry_blocks);
                            self.save_session();
                            continue;
                        }
                        // Retry spent: fall through to the tool-less
                        // finalization turn. The reasoning-only assistant turn
                        // is not persisted (same as the EmptyFinal retry path):
                        // replaying a full reasoning dump adds no deliverable
                        // and would re-fill the context window.
                        return self
                            .finalize_once(
                                FinalizationReason::MaxTokens,
                                String::new(),
                                guards.counted_turns(),
                                StopReason::MaxTokens,
                            )
                            .await;
                    }
                    let assistant_content = build_assistant_content(&outcome);
                    self.push_history(Role::Assistant, assistant_content);
                    self.save_session();
                    return self
                        .finalize_once(
                            FinalizationReason::MaxTokens,
                            outcome.assistant_text,
                            guards.counted_turns(),
                            StopReason::MaxTokens,
                        )
                        .await;
                }
                TurnOutcome::EmptyFinal(outcome) => {
                    let retry_allowed = guards.allow_empty_final_retry();
                    warn!(
                        target: "aion_agent",
                        stop_reason = ?outcome.stop_reason,
                        assistant_text_bytes = outcome.assistant_text.len(),
                        thinking_text_bytes = outcome.thinking_text.len(),
                        tool_call_count = outcome.tool_calls.len(),
                        retried = !retry_allowed,
                        retry_available = retry_allowed,
                        "provider turn produced no valid final answer"
                    );
                    if !retry_allowed {
                        return self
                            .finalize_once(
                                FinalizationReason::EmptyFinal,
                                outcome.assistant_text,
                                guards.counted_turns(),
                                StopReason::EndTurn,
                            )
                            .await;
                    }

                    // First retry runs as a normal turn with tools available,
                    // so a model that hid its tool call in reasoning can
                    // re-issue it properly instead of being forced into a
                    // tool-less finalization answer.
                    info!(
                        target: "aion_agent",
                        turns = guards.counted_turns(),
                        assistant_text_bytes = outcome.assistant_text.len(),
                        thinking_text_bytes = outcome.thinking_text.len(),
                        tool_call_count = outcome.tool_calls.len(),
                        "retrying an empty final turn once with the retry prompt"
                    );
                    let retry_blocks = vec![ContentBlock::Text {
                        text: EMPTY_FINAL_RETRY_PROMPT.to_string(),
                    }];
                    self.record_local_context_addition(estimate_content_tokens(&retry_blocks));
                    self.push_history(Role::User, retry_blocks);
                    self.save_session();
                    continue;
                }
            };

            // need to execute tool calls before the next turn
            let ToolRoundOutput {
                mut tool_results,
                tool_modifiers,
                follow_up_blocks,
                tool_call_malformed_fingerprint,
                tool_call_failure_fingerprint,
                all_tool_results_error,
                plan_submitted_ids,
            } = self.execute_tool_round(&tool_calls).await?;
            self.record_memory_reads(&tool_calls, &tool_results);

            // Apply any context modifiers from skill executions before the next turn.
            self.apply_context_modifiers(&tool_modifiers);

            let guard_action = guards.after_tool_round(
                tool_call_malformed_fingerprint,
                tool_call_failure_fingerprint,
                all_tool_results_error,
            );
            if let TurnGuardAction::Warn(warning) = guard_action {
                append_tool_loop_warning(&mut tool_results, warning);
            }

            self.emit_tool_results(&tool_calls, &tool_results, &plan_submitted_ids);
            self.record_tool_context_estimate(&tool_results, &follow_up_blocks);

            self.push_history(Role::User, tool_results);
            if !follow_up_blocks.is_empty() {
                self.push_history(Role::User, follow_up_blocks);
            }

            // Save session after each tool round.
            self.save_session();
            if self.session_memory.config.enabled {
                self.session_memory.state.record_tool_calls(tool_calls.len());
            }
            self.poll_session_memory_update();
            self.maybe_schedule_session_memory_update();

            match guard_action {
                TurnGuardAction::Continue | TurnGuardAction::Warn(_) => {}
                TurnGuardAction::Finalize(reason) => {
                    return self
                        .finalize_once(reason, String::new(), guards.counted_turns(), StopReason::MaxTurns)
                        .await;
                }
                TurnGuardAction::Stop(err) => return Err(err),
            }
        }
    }

    /// Build the next provider request, applying plan-mode tool/system filtering
    /// and recording the prompt state for cache diagnostics.
    fn build_request(&mut self, kind: TurnKind) -> LlmRequest {
        let image_input = self.compat.image_input();
        let tools = self.tool_definitions_for_turn(kind);

        // Build system prompt: append plan mode instructions when active
        let system = if self.plan_state.is_active {
            format!("{}\n\n{}", self.system_prompt, plan_mode_instructions())
        } else {
            self.system_prompt.clone()
        };

        // Record prompt state for cache diagnostics
        self.cache_detector.record_request(&system, &tools);

        let mut messages = self.messages.clone();
        if let Some(prompt) = kind.control_prompt() {
            messages.push(Message::now(
                Role::User,
                vec![ContentBlock::Text {
                    text: prompt.to_string(),
                }],
            ));
        }
        project_image_input(&mut messages, image_input, &self.model);

        LlmRequest {
            model: self.model.clone(),
            system,
            messages,
            tools,
            max_tokens: self.max_tokens,
            thinking: self.thinking.clone(),
            reasoning_effort: self.reasoning_effort.clone(),
        }
    }

    fn tool_definitions_for_turn(&self, kind: TurnKind) -> Vec<ToolDef> {
        let image_input = self.compat.image_input();
        if kind.disable_tools() {
            Vec::new()
        } else if self.plan_state.is_active {
            self.tools.to_tool_defs_filtered(|tool| {
                self.tool_policy.allows(tool.name())
                    && (!tool.requires_image_input() || image_input.supports_images())
                    && tool.category() == ToolCategory::Info
                    && tool.name() != "EnterPlanMode"
            })
        } else {
            self.tools.to_tool_defs_filtered(|tool| {
                self.tool_policy.allows(tool.name())
                    && (!tool.requires_image_input() || image_input.supports_images())
                    && tool.name() != "ExitPlanMode"
            })
        }
    }

    /// Classify, execute and re-merge one model turn's tool calls.
    ///
    /// Malformed calls get synthetic error results; the rest are executed via
    /// the approval (JSON stream) or interactive (terminal) path. Results and
    /// skill modifiers are interleaved back into the original call order.
    ///
    /// A `Quit` from tool execution is surfaced as `AgentError::UserAborted`
    /// after saving the session.
    async fn execute_tool_round(&mut self, tool_calls: &[ContentBlock]) -> Result<ToolRoundOutput, AgentError> {
        self.publish_fork_snapshot();
        if self.is_cancelled() {
            // The assistant tool_use message is already in history; the
            // caller is expected to run `abort_current_turn` after this error
            // so the pending tool_use blocks get synthetic results.
            self.save_session();
            return Err(AgentError::Interrupted);
        }
        let tool_call_malformed_reasons: Vec<_> = tool_calls
            .iter()
            .map(|call| {
                let ContentBlock::ToolUse { id, name, .. } = call else {
                    return None;
                };
                tool_call_malformed_reason(id, name)
            })
            .collect();
        let tool_call_malformed_fingerprint = tool_call_malformed_fingerprint(tool_calls, &tool_call_malformed_reasons);
        let denied_tool_calls: Vec<_> = tool_calls
            .iter()
            .zip(&tool_call_malformed_reasons)
            .map(|(call, malformed_reason)| {
                if malformed_reason.is_some() {
                    return None;
                }
                let ContentBlock::ToolUse { name, input, .. } = call else {
                    return None;
                };
                if !self.tool_policy.allows(name) {
                    return Some(DeniedToolCall {
                        name: name.clone(),
                        reason: ToolCallDenialReason::Policy,
                    });
                }
                if self.fork_denied_tools.contains(name) {
                    return Some(DeniedToolCall {
                        name: name.clone(),
                        reason: ToolCallDenialReason::ForkRestricted,
                    });
                }
                // Plan mode only advertises read-only info tools (minus
                // EnterPlanMode). Reject anything else at execution time too,
                // so an unadvertised call (e.g. Spawn/fork) cannot bypass the
                // plan-mode boundary.
                if self.plan_state.is_active
                    && let Some(tool) = self.tools.get(name)
                    && (tool.category() != ToolCategory::Info || name == "EnterPlanMode")
                {
                    return Some(DeniedToolCall {
                        name: name.clone(),
                        reason: ToolCallDenialReason::PlanModeRestricted,
                    });
                }
                let capability_denied = self.tools.get(name).is_some_and(|tool| {
                    tool.requires_image_input_for(input) && !self.compat.image_input().supports_images()
                });
                capability_denied.then(|| DeniedToolCall {
                    name: name.clone(),
                    reason: ToolCallDenialReason::ImageUnsupported,
                })
            })
            .collect();
        let executable_tool_calls: Vec<_> = tool_calls
            .iter()
            .zip(&tool_call_malformed_reasons)
            .zip(&denied_tool_calls)
            .filter(|((_, malformed_reason), denied_call)| malformed_reason.is_none() && denied_call.is_none())
            .map(|((call, _), _)| call.clone())
            .collect();

        let plan_ctx = match (&self.plan_approval_manager, &self.plan_active_flag) {
            (Some(manager), Some(flag)) => Some(PlanSubmitContext {
                manager: Arc::clone(manager),
                workspace: self.workspace.clone(),
                plan_directory: self.plan_directory.clone(),
                session_id: self.current_session.as_ref().map(|session| session.id.clone()),
                plan_active: Arc::clone(flag),
            }),
            _ => None,
        };

        let cancel_flag = self.cancel_flag.clone();
        let cancel_view: Option<&dyn aion_tools::CancelWait> =
            cancel_flag.as_deref().map(|flag| flag as &dyn aion_tools::CancelWait);

        let (executable_results, executable_modifiers, follow_up_blocks, plan_submitted_ids) =
            if executable_tool_calls.is_empty() {
                (Vec::new(), Vec::new(), Vec::new(), Vec::new())
            } else if let Some(ref approval_mgr) = self.approval_manager {
                // JSON stream mode: use protocol-based approval
                let writer = self
                    .protocol_writer
                    .as_ref()
                    .expect("protocol writer required for approval");
                let auto_approve = self.confirmer.lock().unwrap().is_auto_approve();
                match execute_tool_calls_with_approval_cancel(
                    &self.tools,
                    &executable_tool_calls,
                    approval_mgr,
                    self.ask_manager.as_ref(),
                    plan_ctx.as_ref(),
                    writer,
                    &self.msg_id,
                    auto_approve,
                    &self.allow_list,
                    self.hooks.as_mut(),
                    self.compact_level,
                    self.toon_enabled,
                    cancel_view,
                )
                .await
                {
                    Ok(o) => (o.results, o.modifiers, o.follow_up_blocks, o.plan_submitted_ids),
                    Err(ExecutionControl::Quit) => {
                        self.save_session();
                        return Err(AgentError::UserAborted);
                    }
                }
            } else {
                // Terminal mode: use interactive confirmation
                match execute_tool_calls_with_cancel(
                    &self.tools,
                    &executable_tool_calls,
                    &self.confirmer,
                    self.hooks.as_mut(),
                    self.compact_level,
                    self.toon_enabled,
                    cancel_view,
                )
                .await
                {
                    Ok(o) => (o.results, o.modifiers, o.follow_up_blocks, Vec::new()),
                    Err(ExecutionControl::Quit) => {
                        self.save_session();
                        return Err(AgentError::UserAborted);
                    }
                }
            };

        let (tool_results, tool_modifiers) = merge_tool_results(
            tool_calls,
            &tool_call_malformed_reasons,
            &denied_tool_calls,
            executable_results,
            executable_modifiers,
        );

        let failed_tool_calls: Vec<_> = tool_calls
            .iter()
            .zip(&tool_call_malformed_reasons)
            .zip(&tool_results)
            .filter(|((_, malformed_reason), result)| {
                malformed_reason.is_none() && matches!(result, ContentBlock::ToolResult { is_error: true, .. })
            })
            .map(|((call, _), _)| call.clone())
            .collect();
        let tool_call_failure_fingerprint = tool_call_failure_fingerprint(&failed_tool_calls);
        let all_tool_results_error = tool_call_failure_fingerprint.is_some()
            && tool_results
                .iter()
                .all(|result| matches!(result, ContentBlock::ToolResult { is_error: true, .. }));

        Ok(ToolRoundOutput {
            tool_results,
            tool_modifiers,
            follow_up_blocks,
            tool_call_malformed_fingerprint,
            tool_call_failure_fingerprint,
            all_tool_results_error,
            plan_submitted_ids,
        })
    }

    /// Whether a tool's generic call/result output is replaced by a dedicated
    /// host event channel (AskUserQuestion / ExitPlanMode with plan approval).
    fn suppresses_generic_tool_output(&self, name: &str) -> bool {
        (name == ASK_USER_QUESTION_TOOL_NAME && self.ask_manager.is_some())
            || (name == EXIT_PLAN_MODE_TOOL_NAME && self.plan_approval_manager.is_some())
    }

    /// Emit each tool result to the output sink, resolving the tool name from
    /// the originating `tool_calls` for display and logging.
    fn emit_tool_results(
        &self,
        tool_calls: &[ContentBlock],
        tool_results: &[ContentBlock],
        plan_submitted_ids: &[String],
    ) {
        for result in tool_results {
            if let ContentBlock::ToolResult {
                tool_use_id,
                content,
                is_error,
            } = result
            {
                let tool_name = tool_calls
                    .iter()
                    .find_map(|c| {
                        if let ContentBlock::ToolUse { id, name, .. } = c
                            && id == tool_use_id
                        {
                            return Some(name.as_str());
                        }
                        None
                    })
                    .unwrap_or("unknown");
                let status = if *is_error { "error" } else { "completed" };
                // AskUserQuestion answers ride the ask event channel; keep
                // them out of the generic tool-result stream.
                if tool_name == ASK_USER_QUESTION_TOOL_NAME && self.ask_manager.is_some() {
                    continue;
                }
                // ExitPlanMode is surfaced via PlanSubmitted; suppress its
                // ordinary tool row for submitted calls. Non-submitted calls
                // (e.g. invalid/missing plan) had their tool_call deferred in
                // consume_stream, so emit call + result here to keep the error
                // visible to the host.
                if tool_name == EXIT_PLAN_MODE_TOOL_NAME && self.plan_approval_manager.is_some() {
                    if plan_submitted_ids.iter().any(|submitted| submitted == tool_use_id) {
                        continue;
                    }
                    let input = tool_calls
                        .iter()
                        .find_map(|call| match call {
                            ContentBlock::ToolUse { id, input, .. } if id == tool_use_id => {
                                Some(to_string(input).unwrap_or_default())
                            }
                            _ => None,
                        })
                        .unwrap_or_default();
                    self.output.emit_tool_call(tool_use_id, tool_name, &input);
                }
                if tool_use_id.trim().is_empty() {
                    error!(
                        target: "aion_agent",
                        tool = %tool_name,
                        status,
                        "tool result has empty tool_use_id"
                    );
                } else {
                    debug!(
                        target: "aion_agent",
                        tool_use_id = %tool_use_id,
                        tool = %tool_name,
                        status,
                        "tool result emitted"
                    );
                }
                self.output.emit_tool_result(tool_use_id, tool_name, *is_error, content);
            }
        }
    }

    /// Open the provider stream, racing stream creation against cancellation.
    async fn start_provider_stream(&self, request: &LlmRequest) -> Result<Receiver<LlmEvent>, AgentError> {
        let Some(cancel) = self.cancel_flag.as_ref() else {
            return Ok(self.provider.stream(request).await?);
        };
        if cancel.is_cancelled() {
            return Err(AgentError::Interrupted);
        }
        tokio::select! {
            biased;
            _ = cancel.cancelled() => Err(AgentError::Interrupted),
            result = self.provider.stream(request) => Ok(result?),
        }
    }

    /// Receive the next provider event, racing against cancellation so a
    /// cancelled stream drops its receiver promptly.
    async fn next_stream_event(&self, rx: &mut Receiver<LlmEvent>) -> Result<Option<LlmEvent>, AgentError> {
        let Some(cancel) = self.cancel_flag.as_ref() else {
            return Ok(rx.recv().await);
        };
        if cancel.is_cancelled() {
            return Err(AgentError::Interrupted);
        }
        tokio::select! {
            biased;
            _ = cancel.cancelled() => Err(AgentError::Interrupted),
            event = rx.recv() => Ok(event),
        }
    }

    async fn run_turn(&mut self, kind: TurnKind) -> Result<StreamOutcome, AgentError> {
        let span = info_span!(
            target: "aion_agent",
            "llm_generation",
            generation_phase = kind.diagnostic_phase(),
            tools_disabled = kind.disable_tools(),
        );
        async {
            // Collect a finished session-notes update before compaction checks,
            // so a fresh notes file can be used by the upcoming summary call.
            self.poll_session_memory_update();
            // Run multi-level compaction before each API call.
            // On the first model turn context_tokens is 0 so neither
            // autocompact nor emergency will fire.
            self.run_compaction().await?;
            let request = self.build_request(kind);
            let mut rx = self.start_provider_stream(&request).await?;
            let outcome = self.consume_stream(&mut rx).await?;
            let has_provider_usage = self.record_turn_usage(&outcome.usage);
            if !has_provider_usage {
                let assistant_content = build_assistant_content(&outcome);
                self.record_local_context_addition(estimate_content_tokens(&assistant_content));
            }
            Ok(outcome)
        }
        .instrument(span)
        .await
    }

    async fn finalize_once(
        &mut self,
        reason: FinalizationReason,
        prefix_text: String,
        counted_turns: usize,
        fallback_stop_reason: StopReason,
    ) -> Result<AgentResult, AgentError> {
        info!(
            target: "aion_agent",
            finalization_reason = ?reason,
            prefix_text_bytes = prefix_text.len(),
            counted_turns,
            "starting a finalization turn"
        );
        let outcome = self.run_turn(TurnKind::Finalization(reason)).await?;
        let combined_text = format!("{}{}", prefix_text, outcome.assistant_text);
        let is_success = outcome.tool_calls.is_empty()
            && outcome.stop_reason == StopReason::EndTurn
            && !outcome.assistant_text.trim().is_empty();
        info!(
            target: "aion_agent",
            finalization_reason = ?reason,
            is_success,
            assistant_text_bytes = outcome.assistant_text.len(),
            combined_text_bytes = combined_text.len(),
            stop_reason = ?outcome.stop_reason,
            turns = counted_turns,
            "finalization turn completed"
        );

        if is_success {
            let assistant_content = build_assistant_content(&outcome);
            self.push_history(Role::Assistant, assistant_content);
            self.save_session();
            return Ok(AgentResult {
                text: combined_text,
                stop_reason: StopReason::EndTurn,
                usage: self.total_usage.clone(),
                turns: counted_turns,
                finalization_fallback: None,
            });
        }

        let fallback = reason.fallback_prompt();
        let fallback_emitted = combined_text.trim().is_empty();
        let fallback_text = if fallback_emitted {
            fallback.to_string()
        } else {
            combined_text
        };
        warn!(
            target: "aion_agent",
            finalization_reason = ?reason,
            stop_reason = ?outcome.stop_reason,
            assistant_text_bytes = outcome.assistant_text.len(),
            thinking_text_bytes = outcome.thinking_text.len(),
            tool_call_count = outcome.tool_calls.len(),
            fallback_emitted,
            fallback_text_bytes = fallback_text.len(),
            prefix_text_bytes = prefix_text.len(),
            retry_available = false,
            "provider finalization did not produce a valid final answer"
        );
        self.output.emit_error(fallback);

        self.push_history(
            Role::Assistant,
            vec![ContentBlock::Text {
                text: fallback_text.clone(),
            }],
        );
        self.save_session();
        Ok(AgentResult {
            text: fallback_text,
            stop_reason: fallback_stop_reason,
            usage: self.total_usage.clone(),
            turns: counted_turns,
            finalization_fallback: Some(reason.into()),
        })
    }

    /// Drain one provider stream into a [`StreamOutcome`].
    ///
    /// Emits text/thinking/tool-call events to the output sink as they arrive
    /// and accumulates the assistant text, thinking block, tool calls, stop
    /// reason and usage for the caller. Returns early on `LlmEvent::Error`.
    async fn consume_stream(&self, rx: &mut Receiver<LlmEvent>) -> Result<StreamOutcome, AgentError> {
        let mut assistant_text = String::new();
        let mut thinking_text = String::new();
        let mut thinking_signature: Option<String> = None;
        let mut provider_items: Vec<ContentBlock> = Vec::new();
        let mut tool_calls: Vec<ContentBlock> = Vec::new();
        let mut stop_reason = StopReason::EndTurn;
        let mut usage = TokenUsage::default();

        while let Some(event) = self.next_stream_event(rx).await? {
            match event {
                LlmEvent::TextDelta(text) => {
                    self.output.emit_text_delta(&text, &self.msg_id);
                    assistant_text.push_str(&text);
                }
                LlmEvent::ToolUse { id, name, input, extra } => {
                    if id.trim().is_empty() {
                        error!(
                            target: "aion_agent",
                            tool = %name,
                            "provider emitted tool call with empty tool_use_id"
                        );
                    } else {
                        debug!(
                            target: "aion_agent",
                            tool_use_id = %id,
                            tool = %name,
                            "provider tool call received"
                        );
                    }
                    let input_str = to_string(&input).unwrap_or_default();
                    // AskUserQuestion is surfaced as a dedicated ask event by the
                    // host; ExitPlanMode is surfaced via PlanSubmitted when plan
                    // approval is enabled. Defer both out of the generic
                    // tool-call stream (ExitPlanMode non-submitted calls emit
                    // call+result together in emit_tool_results).
                    if !self.suppresses_generic_tool_output(&name) {
                        self.output.emit_tool_call(&id, &name, &input_str);
                    }
                    tool_calls.push(ContentBlock::ToolUse { id, name, input, extra });
                }
                LlmEvent::ThinkingDelta(text) => {
                    self.output.emit_thinking(&text, &self.msg_id);
                    thinking_text.push_str(&text);
                }
                LlmEvent::ThinkingSignature(signature) => {
                    thinking_signature = Some(signature);
                }
                LlmEvent::ProviderItem { provider, item } => {
                    provider_items.push(ContentBlock::ProviderItem { provider, item });
                }
                LlmEvent::Done {
                    stop_reason: sr,
                    usage: u,
                } => {
                    stop_reason = sr;
                    usage = u;
                }
                LlmEvent::Error(e) => {
                    return Err(AgentError::ApiError(e));
                }
            }
        }

        Ok(StreamOutcome {
            assistant_text,
            thinking_text,
            thinking_signature,
            provider_items,
            tool_calls,
            stop_reason,
            usage,
        })
    }

    /// Fold one turn's token usage into the running totals and replace the
    /// best-known context size with the provider's exact turn total.
    fn record_turn_usage(&mut self, turn_usage: &TokenUsage) -> bool {
        self.total_usage.input_tokens += turn_usage.input_tokens;
        self.total_usage.output_tokens += turn_usage.output_tokens;
        self.total_usage.cache_creation_tokens += turn_usage.cache_creation_tokens;
        self.total_usage.cache_read_tokens += turn_usage.cache_read_tokens;

        let context_usage = turn_usage.input_tokens.saturating_add(turn_usage.output_tokens);
        if context_usage == 0 {
            debug!(target: "aion_agent", "provider omitted turn usage; retaining local context projection");
            return false;
        }

        self.context_state.replace_with_provider_usage(context_usage);
        self.sync_compact_watermark();

        // Cache break detection
        let cache_stats = CacheStats {
            input_tokens: turn_usage.input_tokens,
            cache_read_tokens: turn_usage.cache_read_tokens,
            cache_creation_tokens: turn_usage.cache_creation_tokens,
        };
        if let Some(diagnostic) = self.cache_detector.check_response(cache_stats) {
            match &diagnostic {
                CacheDiagnostic::FullMiss { cause } => {
                    self.output
                        .emit_info_level(InfoLevel::Warning, &format!("Cache full miss: {cause:?}"));
                }
                CacheDiagnostic::PartialMiss { hit_rate, cause } => {
                    if self.compact_config.cache_diagnostics {
                        self.output.emit_info_level(
                            InfoLevel::Info,
                            &format!("Cache: {:.0}% hit rate (cause: {cause:?})", hit_rate * 100.0),
                        );
                    }
                }
                CacheDiagnostic::Healthy { hit_rate } => {
                    if self.compact_config.cache_diagnostics {
                        self.output
                            .emit_info_level(InfoLevel::Info, &format!("Cache: {:.0}% hit rate", hit_rate * 100.0));
                    }
                }
            }
        }
        true
    }

    /// Add content produced after the provider usage snapshot. Every final
    /// tool result is estimated once; tool-emitted images are counted because
    /// they are also sent in the next provider request.
    fn record_tool_context_estimate(&mut self, tool_results: &[ContentBlock], tool_images: &[ContentBlock]) {
        let tool_result_tokens = tool_results.iter().fold(0_u64, |total, result| {
            total.saturating_add(estimate_tokens_from_tool_result(result))
        });
        let tool_image_tokens = tool_images.iter().fold(0_u64, |total, image| {
            total.saturating_add(estimate_tokens_from_tool_image(image))
        });
        let added_tokens = tool_result_tokens.saturating_add(tool_image_tokens);

        self.record_local_context_addition(added_tokens);
        debug!(
            target: "aion_agent",
            tool_result_tokens,
            tool_image_tokens,
            context_tokens = self.compact_state.last_input_tokens,
            "tool results added to context token estimate"
        );
    }

    fn record_local_context_addition(&mut self, tokens: u64) {
        self.context_state.add_local_estimate(tokens);
        self.sync_compact_watermark();
    }

    fn sync_compact_watermark(&mut self) {
        self.compact_state.last_input_tokens = self.context_state.context_usage;
    }

    fn refresh_local_context_estimate(&mut self) {
        let tools = self.tool_definitions_for_turn(TurnKind::Normal);
        let dynamic_system_tokens = self.dynamic_system_tokens();
        let context_usage = self
            .prompt_usage
            .total_tokens()
            .saturating_add(dynamic_system_tokens)
            .saturating_add(estimate_tool_definitions_tokens(&tools))
            .saturating_add(estimate_messages_tokens(&self.messages));
        self.context_state.replace_with_local_estimate(context_usage);
        self.sync_compact_watermark();
    }

    fn dynamic_system_tokens(&self) -> u64 {
        if self.plan_state.is_active {
            estimate_text_tokens(plan_mode_instructions())
        } else {
            0
        }
    }

    /// Run the multi-level compaction pipeline before each API call.
    ///
    /// Execution order: microcompact → autocompact → emergency check.
    /// After a successful autocompact the emergency check is skipped
    /// because the context has been significantly reduced.
    async fn run_compaction(&mut self) -> Result<(), AgentError> {
        // Advisory pre_compact hooks fire whenever a compaction pass is about
        // to run (microcompact or autocompact). They can never block.
        let will_microcompact = should_microcompact(&self.messages, &self.compact_config);
        let will_autocompact = should_autocompact(self.compact_state.last_input_tokens, &self.compact_config)
            && !self.compact_state.is_circuit_broken(&self.compact_config);
        if will_microcompact || will_autocompact {
            self.run_pre_compact_hooks("auto", self.compact_state.last_input_tokens)
                .await;
        }
        let compact_tokens_before = self.compact_state.last_input_tokens;

        // 1. Microcompact (lightweight, no LLM call)
        if should_microcompact(&self.messages, &self.compact_config) {
            let result = microcompact(&mut self.messages, &self.compact_config);
            if result.cleared_count > 0 {
                self.output.emit_info(&format!(
                    "Microcompact: cleared {} tool results (~{} tokens freed)",
                    result.cleared_count, result.estimated_tokens_freed
                ));
                self.context_state.record_microcompact();
                self.sync_compact_watermark();
                self.save_session();
                self.memory_recall.state.rebuild_from_messages(&self.messages);
                let freed = result.estimated_tokens_freed as u64;
                let after = compact_tokens_before.saturating_sub(freed);
                self.run_post_compact_hooks("auto", "microcompact", compact_tokens_before, after, Some(freed), None)
                    .await;
            }
        }

        // 2. Autocompact (LLM summarization)
        let mut compacted = false;
        let should_compact = should_autocompact(self.compact_state.last_input_tokens, &self.compact_config);
        if should_compact {
            info!(target: "aion_agent", context_tokens = self.compact_state.last_input_tokens, "context compaction triggered");
            let threshold = if let Some(pct) = self.compact_config.autocompact_threshold_pct {
                let t = self.compact_config.context_window * pct as usize / 100;
                self.output.emit_info(&format!(
                    "Autocompact threshold: {} tokens ({}% of {})",
                    t, pct, self.compact_config.context_window
                ));
                t
            } else {
                self.compact_config
                    .context_window
                    .saturating_sub(self.compact_config.output_reserve)
                    .saturating_sub(self.compact_config.autocompact_buffer)
            };
            let _ = threshold;
        }
        if should_compact && !self.compact_state.is_circuit_broken(&self.compact_config) {
            let provider = Arc::clone(&self.provider);
            let mut compact_messages = self.messages.clone();
            project_image_input(&mut compact_messages, self.compat.image_input(), &self.model);
            let notes_view = self.session_memory.state.notes_view();
            let notes_input =
                session_memory::select_notes_input(&self.session_memory.config, notes_view.as_ref(), &compact_messages);
            let mut notes_used = false;
            let result = match notes_input {
                Ok((notes, tail)) => {
                    info!(
                        target: "aion_agent",
                        notes_chars = notes.chars().count(),
                        tail_messages = tail.messages.len(),
                        tail_start = tail.start,
                        tail_tokens = tail.tokens,
                        history_messages = compact_messages.len(),
                        "autocompact using session notes"
                    );
                    let mut tail_messages = tail.messages;
                    project_image_input(&mut tail_messages, self.compat.image_input(), &self.model);
                    match autocompact_with_notes(
                        provider.as_ref(),
                        &notes,
                        &tail_messages,
                        &compact_messages,
                        &self.model,
                        &self.compact_config,
                        &mut self.compact_state,
                    )
                    .await
                    {
                        Ok(result) => {
                            notes_used = true;
                            Ok(result)
                        }
                        Err(error) => {
                            warn!(
                                target: "aion_agent",
                                reason = compact_failure_reason(&error),
                                "autocompact session notes fallback"
                            );
                            autocompact(
                                provider.as_ref(),
                                &compact_messages,
                                &self.model,
                                &self.compact_config,
                                &mut self.compact_state,
                            )
                            .await
                        }
                    }
                }
                Err(reason) => {
                    if reason == "disabled" {
                        debug!(
                            target: "aion_agent",
                            reason,
                            "autocompact session notes fallback"
                        );
                    } else {
                        info!(
                            target: "aion_agent",
                            reason,
                            "autocompact session notes fallback"
                        );
                    }
                    autocompact(
                        provider.as_ref(),
                        &compact_messages,
                        &self.model,
                        &self.compact_config,
                        &mut self.compact_state,
                    )
                    .await
                }
            };
            match result {
                Ok(result) => {
                    let messages_summarized = result.messages_summarized;
                    let before_tokens = result.pre_compact_tokens;
                    let notes_suffix = if notes_used { " (session notes)" } else { "" };
                    self.output.emit_info(&format!(
                        "Autocompact: summarized {} messages ({} tokens → compact){}",
                        messages_summarized, before_tokens, notes_suffix
                    ));
                    self.messages = result.messages;
                    self.memory_recall.state.rebuild_from_messages(&self.messages);
                    self.context_state.record_compact();
                    self.refresh_local_context_estimate();
                    self.save_session();
                    let messages_len = self.messages.len();
                    self.reset_session_memory_after_compaction(messages_len);
                    compacted = true;
                    let after_tokens = self.context_state.context_usage;
                    self.run_post_compact_hooks(
                        "auto",
                        "autocompact",
                        before_tokens,
                        after_tokens,
                        None,
                        Some(messages_summarized),
                    )
                    .await;
                }
                Err(CompactError::CircuitBroken { .. }) => {
                    // Already tripped; logged at circuit-breaker level
                }
                Err(e) => {
                    self.output.emit_error(&format!("Autocompact failed: {}", e));
                }
            }
        } else if should_compact {
            self.output.emit_info(&format!(
                "Autocompact: skipped (circuit breaker tripped after {} consecutive failures, \
                 context_tokens={})",
                self.compact_state.consecutive_failures, self.compact_state.last_input_tokens
            ));
        } else if !self.compact_config.enabled {
            let threshold = if let Some(pct) = self.compact_config.autocompact_threshold_pct {
                self.compact_config.context_window * pct as usize / 100
            } else {
                self.compact_config
                    .context_window
                    .saturating_sub(self.compact_config.output_reserve)
                    .saturating_sub(self.compact_config.autocompact_buffer)
            };
            if self.compact_state.last_input_tokens as usize >= threshold {
                self.output.emit_info(&format!(
                    "Autocompact: disabled (compact.enabled=false, \
                     context_tokens={}, threshold={})",
                    self.compact_state.last_input_tokens, threshold
                ));
            }
        }

        // 3. Emergency check (skip if autocompact just succeeded)
        if !compacted && is_at_emergency_limit(self.compact_state.last_input_tokens, &self.compact_config) {
            return Err(AgentError::ContextTooLong {
                input_tokens: self.compact_state.last_input_tokens,
                limit: self
                    .compact_config
                    .context_window
                    .saturating_sub(self.compact_config.emergency_buffer),
            });
        }

        Ok(())
    }
}

fn project_image_input(messages: &mut [Message], capability: ImageInputCapability, model: &str) {
    for message in messages {
        let mut removed_image = false;
        message.content.retain(|block| {
            let ContentBlock::Image { image_url } = block else {
                return true;
            };

            if !capability.supports_images() {
                removed_image = true;
                return false;
            }
            if let Err(error) = image_url.validate() {
                warn!(
                    target: "aion_agent",
                    model,
                    error = %error,
                    "omitting invalid historical image from provider request"
                );
                removed_image = true;
                return false;
            }
            true
        });

        if removed_image {
            let text = match capability {
                ImageInputCapability::Supported => "[Image unavailable: the stored image payload is invalid.]",
                ImageInputCapability::Unsupported => "[Image omitted: the selected model does not support vision.]",
                ImageInputCapability::Unknown => {
                    "[Image omitted: image-input support is unknown for the selected model.]"
                }
            };
            message.content.push(ContentBlock::Text { text: text.to_owned() });
        }
    }
}

impl AgentEngine {
    /// Initialize a new session for this engine run
    pub fn init_session(&mut self, provider_name: &str, cwd: &str, session_id: Option<&str>) -> AnyhowResult<()> {
        if let Some(mgr) = &self.session_manager {
            let mut session = mgr.create(provider_name, &self.model, cwd, session_id)?;
            session.context_state = self.context_state.clone();
            mgr.save(&session)?;
            info!(target: "aion_agent", session_id = %session.id, provider = %provider_name, model = %self.model, "session started");
            self.current_session = Some(session);
        }
        Ok(())
    }

    /// Default thinking budget when "enabled" is requested without a specific budget.
    const DEFAULT_THINKING_BUDGET: u32 = 10_000;

    /// Apply a runtime config update received from the protocol layer.
    ///
    /// Returns a list of human-readable change descriptions for the Info event.
    /// Empty list means no fields were changed.
    pub fn apply_config_update(
        &mut self,
        model: Option<String>,
        image_input: Option<ImageInputCapability>,
        thinking: Option<String>,
        thinking_budget: Option<u32>,
        effort: Option<String>,
        compaction: Option<String>,
    ) -> Vec<String> {
        let mut changes = Vec::new();
        let model_changed = model.is_some();

        if let Some(new_model) = model {
            let old = replace(&mut self.model, new_model.clone());
            changes.push(format!("model: {old} → {new_model}"));
        }

        if let Some(new_capability) = image_input {
            let old = self.compat.image_input();
            self.compat.image_input = Some(new_capability);
            changes.push(format!("image input: {old:?} → {new_capability:?}"));
        } else if model_changed {
            let old = self.compat.image_input();
            self.compat.image_input = None;
            if old != ImageInputCapability::Unknown {
                changes.push(format!("image input: {old:?} → Unknown"));
            }
        }

        if let Some(thinking_str) = thinking {
            match thinking_str.as_str() {
                "enabled" => {
                    let budget = thinking_budget.unwrap_or(Self::DEFAULT_THINKING_BUDGET);
                    self.thinking = Some(ThinkingConfig::Enabled { budget_tokens: budget });
                    changes.push(format!("thinking: enabled (budget: {budget})"));
                }
                "disabled" => {
                    self.thinking = Some(ThinkingConfig::Disabled);
                    changes.push("thinking: disabled".to_string());
                }
                other => {
                    changes.push(format!("thinking: ignored invalid value \"{other}\""));
                }
            }
        } else if let Some(new_budget) = thinking_budget
            && let Some(ThinkingConfig::Enabled { budget_tokens }) = &mut self.thinking
        {
            *budget_tokens = new_budget;
            changes.push(format!("thinking budget: {new_budget}"));
        }

        if let Some(new_effort) = effort {
            if new_effort.is_empty() {
                self.reasoning_effort = None;
                changes.push("effort: cleared".to_string());
            } else if !self.compat.supports_effort() {
                changes.push("effort: not supported by current provider".to_string());
            } else {
                let levels = self.compat.effort_levels();
                if !levels.is_empty() && !levels.iter().any(|l| l == &new_effort) {
                    changes.push(format!(
                        "effort: invalid level \"{}\" (valid: {})",
                        new_effort,
                        levels.join(", ")
                    ));
                } else {
                    let old = self
                        .reasoning_effort
                        .replace(new_effort.clone())
                        .unwrap_or_else(|| "none".to_string());
                    changes.push(format!("effort: {old} → {new_effort}"));
                }
            }
        }

        if let Some(ref level_str) = compaction {
            match level_str.parse::<CompactLevel>() {
                Ok(new_level) => {
                    let old = self.compact_level.to_string();
                    self.compact_level = new_level;
                    changes.push(format!("compaction: {old} → {new_level}"));
                }
                Err(e) => {
                    changes.push(format!("compaction: invalid ({e})"));
                }
            }
        }

        changes
    }

    /// Handle a slash command. Returns `None` if input is not a recognized command.
    async fn handle_command(&mut self, input: &str) -> Result<Option<AgentResult>, AgentError> {
        let Some(command) = parse_command_input(input) else {
            return Ok(None);
        };
        if command.name == "compact" {
            // Collect a session-notes extraction that finished while the
            // engine was idle, so this manual compaction can use it before the
            // post-compaction reset discards it.
            self.poll_session_memory_update();
        }
        let compact_before_tokens = self.compact_state.last_input_tokens;
        if command.name == "compact" && self.messages.len() > 2 {
            self.run_pre_compact_hooks("manual", self.compact_state.last_input_tokens)
                .await;
        }
        let Some(result) = self.execute_command(command).await else {
            return Ok(None);
        };
        let succeeded = matches!(&result, Ok(CommandResult::Continue | CommandResult::ContextChanged));
        if succeeded && command.name == "clear" {
            self.run_session_start_hooks("clear").await;
        } else if succeeded && command.name == "compact" && matches!(&result, Ok(CommandResult::ContextChanged)) {
            self.run_session_start_hooks("compact").await;
        }

        match result {
            Ok(CommandResult::Continue) => {
                info!(command = command.display_name, "Slash command executed");
                Ok(Some(AgentResult {
                    text: String::new(),
                    stop_reason: StopReason::EndTurn,
                    usage: TokenUsage::default(),
                    turns: 0,
                    finalization_fallback: None,
                }))
            }
            Ok(CommandResult::ContextChanged) => {
                self.refresh_local_context_estimate();
                self.memory_recall.state.rebuild_from_messages(&self.messages);
                self.save_session();
                if command.name == "compact" {
                    let messages_summarized = self
                        .messages
                        .first()
                        .and_then(extract_compact_metadata)
                        .map(|metadata| metadata.messages_summarized);
                    let after_tokens = self.context_state.context_usage;
                    self.run_post_compact_hooks(
                        "manual",
                        "autocompact",
                        compact_before_tokens,
                        after_tokens,
                        None,
                        messages_summarized,
                    )
                    .await;
                }
                if command.name == "compact" || command.name == "clear" {
                    let messages_len = self.messages.len();
                    self.reset_session_memory_after_compaction(messages_len);
                }
                info!(
                    command = command.display_name,
                    "Slash command executed and context persisted"
                );
                Ok(Some(AgentResult {
                    text: String::new(),
                    stop_reason: StopReason::EndTurn,
                    usage: TokenUsage::default(),
                    turns: 0,
                    finalization_fallback: None,
                }))
            }
            Ok(CommandResult::Exit) => {
                info!(command = command.display_name, "Slash command executed: exit");
                Err(AgentError::UserAborted)
            }
            Err(e) => {
                error!(command = command.display_name, error = %e, "Slash command failed");
                Err(AgentError::ApiError(e.to_string()))
            }
        }
    }

    async fn execute_command(&mut self, command: ParsedSlashCommand<'_>) -> Option<Result<CommandResult, AnyhowError>> {
        let cmd = self.commands.find(command.name)?;
        let context_tools = self.tool_definitions_for_turn(TurnKind::Normal);
        let dynamic_system_tokens = self.dynamic_system_tokens();

        // We need to borrow self mutably for CommandContext while also
        // borrowing self.commands immutably (already done above via find()).
        // Use a raw pointer to break the borrow conflict — safe because
        // the command is not modified during execution.
        let cmd_ptr = cmd as *const dyn SlashCommand;
        let session_notes = self.session_memory.state.notes_view();

        let mut ctx = CommandContext {
            messages: &mut self.messages,
            compact_state: &mut self.compact_state,
            compact_config: &self.compact_config,
            provider: Arc::clone(&self.provider),
            model: &self.model,
            output: self.output.as_ref(),
            registry: &self.commands,
            context_state: &mut self.context_state,
            prompt_usage: &self.prompt_usage,
            context_tools: &context_tools,
            dynamic_system_tokens,
            session_memory_config: &self.session_memory.config,
            session_notes,
        };

        // SAFETY: cmd_ptr points to a command inside self.commands which is only
        // borrowed immutably and not mutated during execute().
        let result = unsafe { &*cmd_ptr }.execute(&mut ctx, command.args).await;
        Some(result)
    }

    /// Return metadata for all registered slash commands.
    pub fn slash_command_list(&self) -> Vec<(String, String)> {
        self.commands
            .all()
            .iter()
            .map(|cmd| (cmd.name().to_string(), cmd.description().to_string()))
            .collect()
    }

    /// Apply context modifiers collected from skill tool executions.
    fn apply_context_modifiers(&mut self, modifiers: &[Option<ContextModifier>]) {
        let mut request_shape_changed = false;
        for modifier in modifiers.iter().flatten() {
            if let Some(ref model) = modifier.model {
                self.model = model.clone();
            }
            if let Some(effort) = modifier.effort {
                self.reasoning_effort = Some(effort_to_string(effort));
            }
            for tool_name in &modifier.allowed_tools {
                if !self.allow_list.contains(tool_name) {
                    self.allow_list.push(tool_name.clone());
                }
                self.confirmer.lock().unwrap().add_to_allow_list(tool_name);
            }

            // Handle plan mode transitions
            if let Some(ref transition) = modifier.plan_mode_transition {
                match transition {
                    PlanModeTransition::Enter => {
                        self.plan_state.pre_plan_allow_list = self.allow_list.clone();
                        self.plan_state.is_active = true;
                        if let Some(ref flag) = self.plan_active_flag {
                            flag.store(true, Ordering::Release);
                        }
                        request_shape_changed = true;
                    }
                    PlanModeTransition::Exit { plan_content } => {
                        if let Some(content) = plan_content {
                            info!(
                                target: "aion_agent",
                                plan_chars = content.chars().count(),
                                "plan approved; exiting plan mode"
                            );
                        }
                        self.plan_state.is_active = false;
                        self.allow_list = self.plan_state.pre_plan_allow_list.clone();
                        if let Some(ref flag) = self.plan_active_flag {
                            flag.store(false, Ordering::Release);
                        }
                        request_shape_changed = true;
                    }
                }
            }
        }
        if request_shape_changed {
            self.refresh_local_context_estimate();
        }
    }

    fn save_session(&mut self) {
        if let (Some(mgr), Some(session)) = (&self.session_manager, &mut self.current_session) {
            session.messages = self.messages.clone();
            session.total_usage = self.total_usage.clone();
            session.context_state = self.context_state.clone();
            session.updated_at = Utc::now();
            if let Err(e) = mgr.save(session) {
                self.output.emit_error(&format!("Failed to save session: {}", e));
            }
        }
    }

    /// Close a partially recorded turn after the host cancels execution.
    ///
    /// Providers in the Anthropic family require every assistant `tool_use` to
    /// be followed immediately by user `tool_result` blocks. If the host drops
    /// `run()` while tools are executing, the assistant `tool_use` message may
    /// already be in memory without its matching results. Add synthetic error
    /// results so the next request can safely reuse this history.
    pub fn abort_current_turn(&mut self, reason: &str) {
        let Some(last_message) = self.messages.last() else {
            return;
        };
        if last_message.role != Role::Assistant {
            return;
        }

        let pending_results: Vec<_> = last_message
            .content
            .iter()
            .filter_map(|block| {
                let ContentBlock::ToolUse { id, name, .. } = block else {
                    return None;
                };
                Some((id.clone(), name.clone()))
            })
            .collect();

        if pending_results.is_empty() {
            return;
        }

        let result_blocks: Vec<ContentBlock> = pending_results
            .into_iter()
            .map(|(tool_use_id, name)| {
                info!(
                    target: "aion_agent",
                    tool_use_id = %tool_use_id,
                    tool = %name,
                    "closing pending tool_use after abort"
                );
                if !self.suppresses_generic_tool_output(&name) {
                    self.output.emit_tool_result(&tool_use_id, &name, true, reason);
                }
                ContentBlock::ToolResult {
                    tool_use_id,
                    content: reason.to_string(),
                    is_error: true,
                }
            })
            .collect();

        self.record_tool_context_estimate(&result_blocks, &[]);
        self.push_history(Role::User, result_blocks);
        self.save_session();
    }

    /// Run `turn_end` hooks (advisory, non-blocking) for a finished run.
    ///
    /// Fires once per run that actually started a model turn:
    /// `completed` (normal result, including turn-budget/max-token endings),
    /// `interrupted` (cancelled run) or `failed` (provider/engine error).
    /// A prompt blocked by `user_prompt_submit` never starts a turn and does
    /// not fire `turn_end`; slash commands do not fire it either. `stop`
    /// remains the host-driven cancel/kill/delete hook.
    async fn emit_turn_end_hooks(&self, result: &Result<AgentResult, AgentError>) {
        let Some(hook_engine) = &self.hooks else {
            return;
        };
        let (status, turns, stop_failure) = match result {
            Ok(result) => ("completed", Some(result.turns), None),
            Err(AgentError::Interrupted) => (
                "interrupted",
                None,
                Some(("interrupted", AgentError::Interrupted.to_string())),
            ),
            Err(AgentError::UserPromptBlocked { .. }) => return,
            Err(error) => ("failed", None, Some((stop_error_kind(error), error.to_string()))),
        };
        let session_id = self.current_session.as_ref().map(|s| s.id.clone());
        if hook_engine.has_event_hooks(HookEvent::TurnEnd) {
            let ctx = HookContext::turn_end(status, turns, session_id.as_deref());
            let outcome = hook_engine.run_event(HookEvent::TurnEnd, &ctx).await;
            log_hook_outcome(HookEvent::TurnEnd, outcome);
        }
        if let Some((error_kind, error_message)) = stop_failure
            && hook_engine.has_event_hooks(HookEvent::StopFailure)
        {
            let ctx = HookContext::stop_failure(status, error_kind, &error_message, session_id.as_deref());
            let outcome = hook_engine.run_event(HookEvent::StopFailure, &ctx).await;
            log_hook_outcome(HookEvent::StopFailure, outcome);
        }
    }

    /// Run `session_end` hooks (advisory, non-blocking) when a session exits.
    ///
    /// Bounded by [`SESSION_END_GRACE_MS`]: hooks still running after the
    /// grace window are abandoned (their process tree is terminated) and a
    /// warning is logged, so exiting never blocks indefinitely. Hosts call
    /// this once at natural end / teardown with a reason such as `exit`.
    pub async fn run_session_end_hooks(&self, reason: &str) {
        let Some(hook_engine) = &self.hooks else {
            return;
        };
        if !hook_engine.has_event_hooks(HookEvent::SessionEnd) {
            return;
        }
        let session_id = self.current_session.as_ref().map(|s| s.id.clone());
        let ctx = HookContext::session_end(reason, session_id.as_deref());
        let grace = std::time::Duration::from_millis(SESSION_END_GRACE_MS);
        match tokio::time::timeout(grace, hook_engine.run_event(HookEvent::SessionEnd, &ctx)).await {
            Ok(outcome) => log_hook_outcome(HookEvent::SessionEnd, outcome),
            Err(_) => warn!(
                target: "aion_agent",
                hook_event = HookEvent::SessionEnd.as_str(),
                grace_ms = SESSION_END_GRACE_MS,
                "session_end hooks exceeded the grace window and were abandoned"
            ),
        }
    }

    /// Run stop hooks when the agent session ends
    pub async fn run_stop_hooks(&self) {
        if let Some(hook_engine) = &self.hooks {
            let messages = hook_engine.run_stop().await;
            for msg in messages {
                info!(target: "aion_agent", hook_message = %msg, "stop hook output");
            }
        }
    }

    /// Run `session_start` hooks (non-blocking). `source` is one of
    /// `startup`, `resume`, `clear`, `compact`.
    pub async fn run_session_start_hooks(&self, source: &str) {
        let Some(hook_engine) = &self.hooks else {
            return;
        };
        if !hook_engine.has_event_hooks(HookEvent::SessionStart) {
            return;
        }
        let session_id = self.current_session.as_ref().map(|s| s.id.clone());
        let ctx = HookContext::session_start(source, session_id.as_deref());
        let outcome = hook_engine.run_event(HookEvent::SessionStart, &ctx).await;
        log_hook_outcome(HookEvent::SessionStart, outcome);
    }

    /// Run `subagent_start` hooks (non-blocking). `mode` is `foreground` or
    /// `background`.
    pub async fn run_subagent_start_hooks(&self, id: Option<&str>, name: &str, mode: &str) {
        let Some(hook_engine) = &self.hooks else {
            return;
        };
        if !hook_engine.has_event_hooks(HookEvent::SubagentStart) {
            return;
        }
        let ctx = HookContext::subagent_start(id, name, mode);
        let outcome = hook_engine.run_event(HookEvent::SubagentStart, &ctx).await;
        log_hook_outcome(HookEvent::SubagentStart, outcome);
    }

    /// Run `subagent_stop` hooks (non-blocking). `status` is one of
    /// `completed`, `failed`, `interrupted`, `closed`.
    pub async fn run_subagent_stop_hooks(
        &self,
        id: Option<&str>,
        name: &str,
        mode: &str,
        status: &str,
        turns: Option<usize>,
    ) {
        let Some(hook_engine) = &self.hooks else {
            return;
        };
        if !hook_engine.has_event_hooks(HookEvent::SubagentStop) {
            return;
        }
        let ctx = HookContext::subagent_stop(id, name, mode, status, turns);
        let outcome = hook_engine.run_event(HookEvent::SubagentStop, &ctx).await;
        log_hook_outcome(HookEvent::SubagentStop, outcome);
    }

    async fn run_pre_compact_hooks(&self, trigger: &str, context_tokens: u64) {
        let Some(hook_engine) = &self.hooks else {
            return;
        };
        if !hook_engine.has_event_hooks(HookEvent::PreCompact) {
            return;
        }
        let session_id = self.current_session.as_ref().map(|s| s.id.clone());
        let ctx = HookContext::pre_compact(trigger, context_tokens, session_id.as_deref());
        let outcome = hook_engine.run_event(HookEvent::PreCompact, &ctx).await;
        log_hook_outcome(HookEvent::PreCompact, outcome);
    }

    /// Run `post_compact` hooks after a successful compaction. Advisory only:
    /// output is logged and never injected into the compacted messages.
    #[allow(clippy::too_many_arguments)]
    async fn run_post_compact_hooks(
        &self,
        trigger: &str,
        strategy: &str,
        before_tokens: u64,
        after_tokens: u64,
        freed_tokens: Option<u64>,
        messages_summarized: Option<usize>,
    ) {
        let Some(hook_engine) = &self.hooks else {
            return;
        };
        if !hook_engine.has_event_hooks(HookEvent::PostCompact) {
            return;
        }
        let session_id = self.current_session.as_ref().map(|s| s.id.clone());
        let ctx = HookContext::post_compact(
            trigger,
            strategy,
            before_tokens,
            after_tokens,
            freed_tokens,
            messages_summarized,
            session_id.as_deref(),
        );
        let outcome = hook_engine.run_event(HookEvent::PostCompact, &ctx).await;
        log_hook_outcome(HookEvent::PostCompact, outcome);
    }

    /// Run `notification` hooks when a pending background/sub-agent notice is
    /// injected into this engine's conversation. Advisory only; the notice is
    /// injected regardless of hook outcome and hook stdout is never injected.
    async fn run_notification_hooks(&self, notification_type: &str, text: &str) {
        let Some(hook_engine) = &self.hooks else {
            return;
        };
        if !hook_engine.has_event_hooks(HookEvent::Notification) {
            return;
        }
        let session_id = self.current_session.as_ref().map(|s| s.id.clone());
        let ctx = HookContext::notification(notification_type, text, session_id.as_deref());
        let outcome = hook_engine.run_event(HookEvent::Notification, &ctx).await;
        log_hook_outcome(HookEvent::Notification, outcome);
    }

    /// Run `user_prompt_submit` hooks before the user message enters history.
    ///
    /// A blocking hook returns [`AgentError::UserPromptBlocked`] and the turn
    /// never reaches the provider. Successful hooks may inject their stdout as
    /// extra context for this turn (capped at `MAX_HOOK_TEXT_BYTES`).
    async fn apply_user_prompt_hooks(&self, content_blocks: &mut Vec<ContentBlock>) -> Result<(), AgentError> {
        let Some(hook_engine) = &self.hooks else {
            return Ok(());
        };
        if !hook_engine.has_event_hooks(HookEvent::UserPromptSubmit) {
            return Ok(());
        }
        let prompt = collect_prompt_text(content_blocks);
        let session_id = self.current_session.as_ref().map(|s| s.id.clone());
        let ctx = HookContext::user_prompt(&prompt, session_id.as_deref());
        match hook_engine.run_event(HookEvent::UserPromptSubmit, &ctx).await {
            HookOutcome::Completed { messages } => {
                let injected = user_prompt_injection(&messages);
                let has_injection = !injected.is_empty();
                if has_injection {
                    content_blocks.push(ContentBlock::Text { text: injected });
                }
                info!(
                    target: "aion_agent",
                    hook_event = HookEvent::UserPromptSubmit.as_str(),
                    hooks = messages.len(),
                    injected = has_injection,
                    "user_prompt_submit hooks ran"
                );
                Ok(())
            }
            HookOutcome::Blocked { hook, output } => Err(AgentError::UserPromptBlocked { hook, reason: output }),
            HookOutcome::Failed { hook, error, .. } => Err(AgentError::UserPromptBlocked {
                hook,
                reason: error.to_string(),
            }),
        }
    }
}

/// Concatenate the text blocks of a user message for `USER_PROMPT`.
fn collect_prompt_text(blocks: &[ContentBlock]) -> String {
    let mut parts = Vec::new();
    for block in blocks {
        if let ContentBlock::Text { text } = block {
            parts.push(text.as_str());
        }
    }
    parts.join("\n\n")
}

/// Build the extra context block injected for `user_prompt_submit` stdout.
fn user_prompt_injection(messages: &[HookOutputMessage]) -> String {
    aion_config::hooks::hook_stdout_injection(messages)
}

/// Map an `AgentError` to the `STOP_ERROR_KIND` value used by `stop_failure`.
fn stop_error_kind(error: &AgentError) -> &'static str {
    match error {
        AgentError::Interrupted => "interrupted",
        AgentError::ApiError(_) => "api_error",
        AgentError::Provider(_) => "provider_error",
        AgentError::ContextTooLong { .. } => "context_too_long",
        AgentError::ToolCallMalformed { .. } => "tool_call_malformed",
        AgentError::ToolCallFailures { .. } => "tool_call_failures",
        AgentError::UserAborted => "user_aborted",
        AgentError::UserPromptBlocked { .. } => "other",
    }
}

/// Log the outcome of a non-blocking lifecycle hook run without echoing payloads.
pub(crate) fn log_hook_outcome(event: HookEvent, outcome: HookOutcome) {
    match outcome {
        HookOutcome::Completed { messages } => {
            for message in &messages {
                debug!(
                    target: "aion_agent",
                    hook_event = event.as_str(),
                    hook = %message.hook,
                    "hook output collected"
                );
            }
        }
        HookOutcome::Blocked { hook, output } => {
            warn!(
                target: "aion_agent",
                hook_event = event.as_str(),
                hook = %hook,
                output_bytes = output.len(),
                "hook blocked"
            );
        }
        HookOutcome::Failed { hook, error, timed_out } => {
            warn!(
                target: "aion_agent",
                hook_event = event.as_str(),
                hook = %hook,
                timed_out,
                error = %error,
                "hook failed"
            );
        }
    }
}

/// Result of running one model turn's tool calls: the per-call results and
/// skill modifiers (aligned 1:1 with the originating `tool_calls`), plus the
/// loop-guard signals derived from this round.
struct ToolRoundOutput {
    tool_results: Vec<ContentBlock>,
    tool_modifiers: Vec<Option<ContextModifier>>,
    follow_up_blocks: Vec<ContentBlock>,
    /// Call ids of ExitPlanMode submissions that emitted PlanSubmitted.
    plan_submitted_ids: Vec<String>,
    /// `Some` only when every tool call in the round was malformed; feeds the
    /// tool-call-malformed breaker.
    tool_call_malformed_fingerprint: Option<ToolCallMalformedFingerprint>,
    /// `Some` when at least one non-malformed tool call failed. The fingerprint
    /// contains only failed calls, so successful sibling calls do not reset the
    /// exact-call or cycle breakers.
    tool_call_failure_fingerprint: Option<ToolCallFailureFingerprint>,
    /// Whether the round had a non-malformed call and every result was an error.
    all_tool_results_error: bool,
}

fn resolve_plan_directory(workspace: &Path, configured: &str) -> PathBuf {
    let configured = Path::new(configured);
    if configured.is_absolute() {
        configured.to_path_buf()
    } else {
        workspace.join(configured)
    }
}

fn append_tool_loop_warning(tool_results: &mut [ContentBlock], warning: ToolLoopWarning) {
    let Some(content) = tool_results.iter_mut().rev().find_map(|result| {
        let ContentBlock::ToolResult {
            content,
            is_error: true,
            ..
        } = result
        else {
            return None;
        };
        Some(content)
    }) else {
        return;
    };

    content.push_str("\n\n");
    content.push_str(&warning.guidance());
}

/// Assemble the assistant message content blocks (thinking, text, tool calls)
/// from a completed [`StreamOutcome`], preserving the canonical block order.
fn build_assistant_content(outcome: &StreamOutcome) -> Vec<ContentBlock> {
    let mut content = outcome.provider_items.clone();
    if !outcome.thinking_text.is_empty() || outcome.thinking_signature.is_some() {
        content.push(ContentBlock::Thinking {
            thinking: outcome.thinking_text.clone(),
            signature: outcome.thinking_signature.clone(),
        });
    }
    if !outcome.assistant_text.is_empty() {
        content.push(ContentBlock::Text {
            text: outcome.assistant_text.clone(),
        });
    }
    content.extend(outcome.tool_calls.iter().cloned());
    content
}

#[derive(Debug, Clone, Copy)]
struct ParsedSlashCommand<'a> {
    display_name: &'a str,
    name: &'a str,
    args: &'a str,
}

fn parse_command_input(input: &str) -> Option<ParsedSlashCommand<'_>> {
    let input = input.trim();
    let display_name = input.split_whitespace().next().unwrap_or(input);
    let without_slash = input.strip_prefix('/')?;
    let (name, args) = match without_slash.split_once(|c: char| c.is_whitespace()) {
        Some((name, rest)) => (name, rest.trim()),
        None => (without_slash, ""),
    };

    Some(ParsedSlashCommand {
        display_name,
        name,
        args,
    })
}

#[cfg(test)]
#[path = "engine_test.rs"]
mod engine_test;
