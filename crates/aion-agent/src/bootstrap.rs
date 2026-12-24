use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex, RwLock};

use aion_config::config::{Config, McpServerConfig};
use aion_config::shell::{ResolvedShell, resolve_shell_config};
use aion_mcp::elicitation::ElicitationHandler;
use aion_mcp::manager::McpManager;
use aion_mcp::resources_tools::{
    LIST_MCP_RESOURCES_TOOL_NAME, ListMcpResourcesTool, READ_MCP_RESOURCE_TOOL_NAME, ReadMcpResourceTool,
    ResourceServerCatalog,
};
use aion_mcp::tool_proxy::register_mcp_tools;
use aion_memory::paths::{ENTRYPOINT_NAME, auto_memory_dir, ensure_memory_dir};
use aion_protocol::{PlanApprovalManager, QuestionManager};
use aion_providers::{LlmProvider, create_provider};
use aion_skills::loader::{load_all_skills, load_skills_from_roots};
use aion_skills::permissions::SkillPermissionChecker;
use aion_skills::types::SkillMetadata;
use aion_tools::apply_patch::ApplyPatchTool;
use aion_tools::ask_user_question::AskUserQuestionTool;
use aion_tools::background::BackgroundTaskManager;
use aion_tools::background_tools::{BashOutputTool, KillShellTool, ListBackgroundTasksTool};
use aion_tools::edit::EditTool;
use aion_tools::exec_command::ExecCommandTool;
use aion_tools::file_cache::FileStateCache;
use aion_tools::glob::GlobTool;
use aion_tools::grep::GrepTool;
use aion_tools::lsp::{EditDiagnosticsProvider, LspService, LspTool};
use aion_tools::monitor::{MONITOR_TOOL_NAME, MonitorTool};
use aion_tools::read::ReadTool;
use aion_tools::registry::ToolRegistry;
use aion_tools::task_board::{
    TASK_CREATE_TOOL_NAME, TASK_LIST_TOOL_NAME, TASK_UPDATE_TOOL_NAME, TaskBoard, TaskCreateTool, TaskListTool,
    TaskUpdateTool,
};
use aion_tools::todo_write::TodoWriteTool;
use aion_tools::tool_search::ToolSearchTool;
use aion_tools::view_image::ViewImageTool;
use aion_tools::write::WriteTool;
use anyhow::Result;
use tracing::info;

use crate::context::{SystemPromptCache, build_system_prompt_with_shell_and_tool_policy};
use crate::context_usage::PromptUsage;
use crate::engine::AgentEngine;
use crate::memory_tool::MemoryTool;
use crate::output::{FanoutBackgroundObserver, OutputSink};
use crate::plan::tools::{EnterPlanModeTool, ExitPlanModeTool};
use crate::session::Session;
use crate::skill_tool::SkillTool;
use crate::spawn_tool::SpawnTool;
use crate::spawner::AgentSpawner;
use crate::subagent::agents::AgentRegistry;
use crate::subagent::approval::SubagentApprovalHandle;
use crate::subagent::fork::ForkSnapshot;
use crate::subagent::{
    CloseAgentTool, InterruptAgentTool, ListAgentsTool, ResumeAgentTool, SUBAGENT_TOOL_NAMES, SendMessageTool,
    SubagentManager, SubagentNotifier, WaitAgentTool,
};
use crate::task_tools::{TASK_OUTPUT_TOOL_NAME, TASK_STOP_TOOL_NAME, TaskOutputTool, TaskStopTool};
use crate::tool_policy::ToolPolicy;

/// Built-in task tool names reserved against MCP tool-name collisions: the
/// solo task board (`TaskCreate`/`TaskUpdate`/`TaskList`), the unified
/// background task entries (`TaskOutput`/`TaskStop`) and the background
/// command stream monitor (`Monitor`).
pub const RESERVED_TASK_TOOL_NAMES: &[&str] = &[
    TASK_CREATE_TOOL_NAME,
    TASK_UPDATE_TOOL_NAME,
    TASK_LIST_TOOL_NAME,
    TASK_OUTPUT_TOOL_NAME,
    TASK_STOP_TOOL_NAME,
    MONITOR_TOOL_NAME,
];

/// Result of bootstrapping an agent engine with all features initialized.
pub struct BootstrapResult {
    // Fully initialized runtime.
    pub engine: AgentEngine,

    // Shared provider dependency created or reused during bootstrap.
    pub provider: Arc<dyn LlmProvider>,

    // MCP runtime state discovered during bootstrap.
    pub mcp_managers: Vec<Arc<McpManager>>,
    pub has_mcp: bool,

    // Session-scoped background sub-agent manager.
    pub subagent_manager: Arc<SubagentManager>,
}

/// How the skill roots stored in `extra_skill_dirs` are interpreted.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
enum SkillDirMode {
    /// Each root is a project root containing `.aionrs/skills`.
    #[default]
    ProjectRoots,
    /// Each root is itself a skills root directly containing `{name}/SKILL.md`.
    /// Implies isolation and excludes bundled skills.
    DirectRoots,
}

/// Builder for creating a fully-initialized `AgentEngine`.
///
/// Encapsulates the complete initialization pipeline so all consumers
/// (CLI, backend, sub-agents) get consistent behavior:
///
/// - System prompt always includes model identity, working directory, date
/// - Tool usage guidance is always injected
/// - AGENTS.md is loaded from the workspace hierarchy
/// - Skills, MCP, plan mode, spawn are enabled based on `Config` fields
pub struct AgentBootstrap {
    // Bootstrap configuration.
    config: Config,
    workspace: PathBuf,
    extra_skill_dirs: Vec<PathBuf>,
    skill_dir_mode: SkillDirMode,
    isolate_skill_dirs: bool,
    include_skills_prompt: bool,
    memory_dir: Option<PathBuf>,
    ask_manager: Option<Arc<QuestionManager>>,
    plan_approval_manager: Option<Arc<PlanApprovalManager>>,
    elicitation_handler: Option<Arc<dyn ElicitationHandler>>,

    // Output integration.
    output: Arc<dyn OutputSink>,

    // Optional externally supplied runtime state.
    provider: Option<Arc<dyn LlmProvider>>,
    resume_session: Option<Session>,
    runtime_env: Vec<(String, String)>,
    tool_policy: ToolPolicy,
    subagent_approval_handle: SubagentApprovalHandle,
}

struct BootstrapEnvironment {
    // Workspace context.
    workspace: PathBuf,

    // Prompt context.
    resolved_shell: ResolvedShell,
    memory_dir: Option<PathBuf>,
}

#[derive(Default)]
struct McpBootstrap {
    // Active manager used for MCP-backed skills.
    manager: Option<Arc<McpManager>>,

    // Managers retained by the caller for lifecycle ownership.
    managers: Vec<Arc<McpManager>>,
}

impl McpBootstrap {
    fn has_mcp(&self) -> bool {
        self.manager.is_some()
    }
}

impl AgentBootstrap {
    pub fn new(config: Config, workspace: impl Into<String>, output: Arc<dyn OutputSink>) -> Self {
        Self {
            config,
            workspace: PathBuf::from(workspace.into()),
            extra_skill_dirs: Vec::new(),
            skill_dir_mode: SkillDirMode::ProjectRoots,
            isolate_skill_dirs: false,
            include_skills_prompt: true,
            memory_dir: None,
            ask_manager: None,
            plan_approval_manager: None,
            elicitation_handler: None,
            output,
            provider: None,
            resume_session: None,
            runtime_env: Vec::new(),
            tool_policy: ToolPolicy::default(),
            subagent_approval_handle: SubagentApprovalHandle::new(),
        }
    }

    /// Use a pre-created provider instead of creating one from config.
    pub fn provider(mut self, provider: Arc<dyn LlmProvider>) -> Self {
        self.provider = Some(provider);
        self
    }

    /// Resume from a previously saved session.
    pub fn resume(mut self, session: Session) -> Self {
        self.resume_session = Some(session);
        self
    }

    /// Inject process environment for tools/hooks/MCP subprocesses owned by this engine.
    pub fn runtime_env(mut self, runtime_env: Vec<(String, String)>) -> Self {
        self.runtime_env = runtime_env;
        self
    }

    /// Restrict which registered tools can be advertised and executed.
    pub fn tool_policy(mut self, tool_policy: ToolPolicy) -> Self {
        self.tool_policy = tool_policy;
        self
    }

    /// Add extra directories to scan for skills.
    ///
    /// Each directory is interpreted as a project root containing
    /// `.aionrs/skills`.
    ///
    /// Shares the directory list with [`Self::isolated_skill_dirs`] and
    /// [`Self::skill_roots`]: the last call to any of them wins for the
    /// directory list. This method does not change whether discovery is
    /// isolated; if `isolated_skill_dirs` was called earlier, isolation stays
    /// enabled and only the roots are replaced.
    pub fn extra_skill_dirs(mut self, dirs: Vec<PathBuf>) -> Self {
        self.extra_skill_dirs = dirs;
        self.skill_dir_mode = SkillDirMode::ProjectRoots;
        self
    }

    /// Discover skills only from the supplied directories and bundled skills.
    ///
    /// Each directory is interpreted as a project root containing
    /// `.aionrs/skills`.
    ///
    /// Shares the directory list with [`Self::extra_skill_dirs`] and
    /// [`Self::skill_roots`]: this method replaces any directories set earlier
    /// and enables isolation. A later call to `extra_skill_dirs` replaces the
    /// roots but keeps isolation on.
    ///
    /// Hosts whose skill tree is a plain skills root (for example
    /// `{view}/skills/{name}/SKILL.md`) should use [`Self::skill_roots`]
    /// instead.
    pub fn isolated_skill_dirs(mut self, dirs: Vec<PathBuf>) -> Self {
        self.extra_skill_dirs = dirs;
        self.skill_dir_mode = SkillDirMode::ProjectRoots;
        self.isolate_skill_dirs = true;
        self
    }

    /// Discover skills only from the supplied plain skills roots.
    ///
    /// Each directory is itself a skills root directly containing
    /// `{name}/SKILL.md` (nested directories are namespaced with `:`, like
    /// `db:migrate`), not a project root wrapping `.aionrs/skills`. Discovery
    /// is isolated: user-level, project-level, legacy, MCP, and bundled skills
    /// are all excluded. Roots are scanned in order; the first root wins on a
    /// name collision.
    ///
    /// Shares the directory list with [`Self::extra_skill_dirs`] and
    /// [`Self::isolated_skill_dirs`] (last call wins) and enables isolation.
    /// Direct-root mode with zero loaded skills does not register the `Skill`
    /// tool, so a host never advertises an empty skill registry.
    pub fn skill_roots(mut self, roots: Vec<PathBuf>) -> Self {
        self.extra_skill_dirs = roots;
        self.skill_dir_mode = SkillDirMode::DirectRoots;
        self.isolate_skill_dirs = true;
        self
    }

    /// Whether aionrs appends its own available-skills reminder to the system
    /// prompt. Defaults to `true`.
    ///
    /// Set to `false` when the host owns the skill index (for example it
    /// already injects its own index into the custom system prompt); the
    /// native `Skill` tool stays registered and callable.
    pub fn skills_prompt(mut self, enabled: bool) -> Self {
        self.include_skills_prompt = enabled;
        self
    }

    /// Override the root directory of the persistent memory system.
    ///
    /// When unset, `Config.memory_dir` is used, and when that is also unset the
    /// directory is derived from the workspace via `auto_memory_dir`.
    pub fn memory_dir(mut self, memory_dir: Option<PathBuf>) -> Self {
        self.memory_dir = memory_dir;
        self
    }

    /// Attach the host question manager for `AskUserQuestion`.
    ///
    /// The tool is only registered when this is set; interactive terminals
    /// and hosts without a question channel never advertise it.
    pub fn ask_manager(mut self, ask_manager: Arc<QuestionManager>) -> Self {
        self.ask_manager = Some(ask_manager);
        self
    }

    /// Attach the host plan approval manager for `ExitPlanMode`.
    ///
    /// When set, a valid `ExitPlanMode` call waits for the host's
    /// approve/reject decision instead of exiting immediately.
    pub fn plan_approval_manager(mut self, plan_approval_manager: Arc<PlanApprovalManager>) -> Self {
        self.plan_approval_manager = Some(plan_approval_manager);
        self
    }

    /// Attach the host handler for MCP `elicitation/create` requests.
    ///
    /// When set, MCP servers reached over stdio/SSE are told the client
    /// supports elicitation and their requests are bridged to the host.
    pub fn elicitation_handler(mut self, elicitation_handler: Arc<dyn ElicitationHandler>) -> Self {
        self.elicitation_handler = Some(elicitation_handler);
        self
    }

    /// Read-only access to the config (for session management before build).
    pub fn config(&self) -> &Config {
        &self.config
    }

    /// Build the fully-initialized engine.
    pub async fn build(mut self) -> Result<BootstrapResult> {
        let agents = Arc::new(
            AgentRegistry::from_config(&self.config)
                .map_err(|error| anyhow::anyhow!("Invalid [agents] configuration: {error}"))?,
        );
        let workspace = self.resolve_workspace_path();
        let provider = self.resolve_provider();
        let environment = self.resolve_environment(workspace)?;
        let notifier = Arc::new(SubagentNotifier::from_settings(&self.config.subagent));
        let task_board = Arc::new(Mutex::new(TaskBoard::new()));
        let fork_slot: Arc<RwLock<Option<ForkSnapshot>>> = Arc::new(RwLock::new(None));
        let (mut registry, background_tasks) = self.build_builtin_registry(
            &environment.workspace,
            environment.memory_dir.as_deref(),
            self.ask_manager.as_ref(),
            Arc::clone(&notifier),
        );

        let builtin_names = registry.tool_names();
        let mcp = self.connect_mcp(&mut registry, &builtin_names).await;

        let skills = self.load_skills(&environment.workspace, mcp.manager.as_deref()).await;
        let prompt_usage = self.configure_system_prompt(&environment, &skills);

        let subagent_manager = self.register_agent_tools(
            &mut registry,
            &provider,
            &environment.workspace,
            skills,
            Arc::clone(&notifier),
            self.subagent_approval_handle.clone(),
            agents,
            Arc::clone(&fork_slot),
        );
        self.register_task_tools(
            &mut registry,
            background_tasks,
            Arc::clone(&subagent_manager),
            task_board,
        );
        let plan_active_flag = self.register_plan_tools(&mut registry);
        self.register_tool_search(&mut registry);

        let has_mcp = mcp.has_mcp();
        let mcp_managers = mcp.managers;
        let memory_dir = environment.memory_dir.clone();
        let mut engine = self.into_engine(
            provider.clone(),
            registry,
            plan_active_flag,
            environment.workspace,
            prompt_usage,
            memory_dir,
        );
        engine.set_fork_snapshot_slot(fork_slot);
        engine.set_subagent_notifier(notifier);

        Ok(BootstrapResult {
            engine,
            provider,
            mcp_managers,
            has_mcp,
            subagent_manager,
        })
    }

    fn resolve_workspace_path(&self) -> PathBuf {
        info!(
            target: "aion_agent",
            workspace = %self.workspace.display(),
            "agent bootstrap: workspace cwd resolved",
        );

        self.workspace.clone()
    }

    fn resolve_environment(&self, workspace_path: PathBuf) -> Result<BootstrapEnvironment> {
        let resolved_memory_dir = self
            .memory_dir
            .clone()
            .or_else(|| self.config.memory_dir.clone())
            .or_else(|| auto_memory_dir(&workspace_path));
        let memory_dir = resolved_memory_dir.and_then(|dir| match ensure_memory_dir(&dir) {
            Ok(()) => {
                info!(
                    target: "aion_agent",
                    memory_dir = %dir.display(),
                    "agent bootstrap: memory directory ready",
                );
                Some(dir)
            }
            Err(err) => {
                tracing::warn!(
                    target: "aion_agent",
                    memory_dir = %dir.display(),
                    error = %err,
                    "agent bootstrap: failed to create memory directory; memory disabled",
                );
                None
            }
        });
        Ok(BootstrapEnvironment {
            resolved_shell: resolve_shell_config(&self.config.shell)?,
            memory_dir,
            workspace: workspace_path,
        })
    }

    fn resolve_provider(&mut self) -> Arc<dyn LlmProvider> {
        self.provider.take().unwrap_or_else(|| create_provider(&self.config))
    }

    fn build_builtin_registry(
        &self,
        workspace_path: &Path,
        memory_dir: Option<&Path>,
        ask_manager: Option<&Arc<QuestionManager>>,
        notifier: Arc<SubagentNotifier>,
    ) -> (ToolRegistry, Arc<BackgroundTaskManager>) {
        let file_cache = self.build_file_cache();
        let mut registry = ToolRegistry::new();

        // REQ-054: LSP is configured via `[lsp.<language>]`. With no enabled
        // entry no service is created and no `LSP` tool is registered.
        let lsp_service: Option<Arc<LspService>> = self
            .config
            .lsp
            .has_enabled()
            .then(|| Arc::new(LspService::new(self.config.lsp.clone(), workspace_path.to_path_buf())));
        let lsp_provider: Option<Arc<dyn EditDiagnosticsProvider>> = lsp_service
            .as_ref()
            .map(|service| Arc::clone(service) as Arc<dyn EditDiagnosticsProvider>);

        registry.register(Box::new(ReadTool::new(file_cache.clone())));
        let mut write_tool = WriteTool::new_with_policy(
            file_cache.clone(),
            workspace_path.to_path_buf(),
            self.config.tools.write_allow_paths.clone(),
        );
        let mut edit_tool = EditTool::new_with_policy(
            file_cache.clone(),
            workspace_path.to_path_buf(),
            self.config.tools.write_allow_paths.clone(),
        );
        let mut apply_patch_tool = ApplyPatchTool::new_with_policy(
            file_cache,
            workspace_path.to_path_buf(),
            self.config.tools.write_allow_paths.clone(),
        );
        if let Some(provider) = &lsp_provider {
            write_tool = write_tool.with_edit_diagnostics(Arc::clone(provider));
            edit_tool = edit_tool.with_edit_diagnostics(Arc::clone(provider));
            apply_patch_tool = apply_patch_tool.with_edit_diagnostics(Arc::clone(provider));
        }
        registry.register(Box::new(write_tool));
        registry.register(Box::new(edit_tool));
        registry.register(Box::new(apply_patch_tool));
        let background_tasks = Arc::new(
            BackgroundTaskManager::with_temp_dir()
                .with_observer(Arc::new(FanoutBackgroundObserver::new(self.output.clone(), notifier))),
        );
        registry.register(Box::new(
            ExecCommandTool::new_with_background_tasks(
                workspace_path.to_path_buf(),
                self.runtime_env.clone(),
                Arc::clone(&background_tasks),
            )
            .with_explicit_approval(self.config.tools.exec_command_requires_explicit_approval)
            .with_auto_background_ms(self.config.tools.exec_auto_background_ms)
            .with_sleep_guard_ms(self.config.tools.exec_sleep_guard_ms),
        ));
        registry.register(Box::new(GrepTool::new(workspace_path.to_path_buf())));
        registry.register(Box::new(GlobTool::new(workspace_path.to_path_buf())));
        registry.register(Box::new(ViewImageTool::new()));
        registry.register(Box::new(TodoWriteTool::new()));
        registry.register(Box::new(BashOutputTool::new(Arc::clone(&background_tasks))));
        registry.register(Box::new(KillShellTool::new(Arc::clone(&background_tasks))));
        registry.register(Box::new(ListBackgroundTasksTool::new(Arc::clone(&background_tasks))));
        if let Some(memory_dir) = memory_dir {
            registry.register(Box::new(MemoryTool::new(memory_dir.to_path_buf())));
        }
        if ask_manager.is_some() {
            registry.register(Box::new(AskUserQuestionTool::new()));
        }
        if let Some(service) = lsp_service {
            registry.register(Box::new(LspTool::new(service)));
        }

        (registry, background_tasks)
    }

    fn build_file_cache(&self) -> Option<Arc<RwLock<FileStateCache>>> {
        self.config
            .file_cache
            .enabled
            .then(|| Arc::new(RwLock::new(FileStateCache::new(&self.config.file_cache))))
    }

    async fn connect_mcp(&self, registry: &mut ToolRegistry, builtin_names: &[String]) -> McpBootstrap {
        let server_configs = self.mcp_servers_with_runtime_env();
        if server_configs.is_empty() {
            return McpBootstrap::default();
        }

        let manager =
            match McpManager::connect_all_with_elicitation(&server_configs, self.elicitation_handler.clone()).await {
                Ok(manager) => Arc::new(manager),
                Err(err) => {
                    self.output.emit_error(&format!("MCP initialization error: {err}"));
                    return McpBootstrap::default();
                }
            };

        register_mcp_resource_tools(registry, &manager);
        let reserved_names = self.reserved_mcp_names(builtin_names);
        register_mcp_tools(registry, &manager, &reserved_names, &server_configs);

        McpBootstrap {
            manager: Some(Arc::clone(&manager)),
            managers: vec![manager],
        }
    }

    /// Names that MCP tools may not take verbatim: built-in tools, the MCP
    /// resource tools, the sub-agent lifecycle tools and the task tools.
    fn reserved_mcp_names(&self, builtin_names: &[String]) -> Vec<String> {
        let mut reserved_names = builtin_names.to_vec();
        reserved_names.push(LIST_MCP_RESOURCES_TOOL_NAME.to_owned());
        reserved_names.push(READ_MCP_RESOURCE_TOOL_NAME.to_owned());
        for name in SUBAGENT_TOOL_NAMES {
            reserved_names.push((*name).to_owned());
        }
        for name in RESERVED_TASK_TOOL_NAMES {
            reserved_names.push((*name).to_owned());
        }
        reserved_names
    }

    fn mcp_servers_with_runtime_env(&self) -> HashMap<String, McpServerConfig> {
        let mut servers = self.config.mcp.servers.clone();
        if self.runtime_env.is_empty() {
            return servers;
        }

        for server in servers.values_mut() {
            let mut env: HashMap<String, String> = self.runtime_env.clone().into_iter().collect();
            if let Some(server_env) = server.env.take() {
                env.extend(server_env);
            }
            server.env = Some(env);
        }

        servers
    }

    async fn load_skills(&self, workspace: &Path, mcp_manager: Option<&McpManager>) -> Vec<SkillMetadata> {
        match self.skill_dir_mode {
            SkillDirMode::DirectRoots => load_skills_from_roots(&self.extra_skill_dirs).await,
            SkillDirMode::ProjectRoots => {
                load_all_skills(workspace, &self.extra_skill_dirs, self.isolate_skill_dirs, mcp_manager).await
            }
        }
    }

    fn configure_system_prompt(&mut self, environment: &BootstrapEnvironment, skills: &[SkillMetadata]) -> PromptUsage {
        let mut prompt_cache = SystemPromptCache::new();
        let workspace = self.workspace.to_string_lossy();
        let system_prompt = build_system_prompt_with_shell_and_tool_policy(
            &mut prompt_cache,
            self.config.system_prompt.as_deref(),
            &workspace,
            &self.config.model,
            &environment.resolved_shell,
            skills,
            None,
            environment.memory_dir.as_deref(),
            false,
            self.config.compact.toon,
            &self.tool_policy,
            self.include_skills_prompt,
        );
        let memory_prompt = prompt_cache.sections.get("memory").map(String::as_str);
        let skills_prompt = prompt_cache.sections.get("skills").map(String::as_str);
        let memory_files = if memory_prompt.is_some() {
            environment
                .memory_dir
                .as_ref()
                .map(|directory| directory.join(ENTRYPOINT_NAME))
                .filter(|path| path.is_file())
                .map(|path| path.display().to_string())
                .into_iter()
                .collect()
        } else {
            Vec::new()
        };
        let visible_skills = skills
            .iter()
            .filter(|skill| self.tool_policy.allows("Skill") && !skill.disable_model_invocation)
            .map(|skill| skill.name.clone())
            .collect();
        let prompt_usage = PromptUsage::from_sections(
            &system_prompt,
            memory_prompt,
            skills_prompt,
            memory_files,
            visible_skills,
        );
        self.config.system_prompt = Some(system_prompt);
        prompt_usage
    }

    #[allow(clippy::too_many_arguments)]
    fn register_agent_tools(
        &self,
        registry: &mut ToolRegistry,
        provider: &Arc<dyn LlmProvider>,
        workspace: &Path,
        skills: Vec<SkillMetadata>,
        notifier: Arc<SubagentNotifier>,
        approval_handle: SubagentApprovalHandle,
        agents: Arc<AgentRegistry>,
        fork_slot: Arc<RwLock<Option<ForkSnapshot>>>,
    ) -> Arc<SubagentManager> {
        let skill_tool_requested = self.tool_policy.allows("Skill");
        // Direct-root hosts supply the complete skill selection; when it is
        // empty, fail closed instead of advertising an empty `Skill` tool.
        let skill_tool_enabled =
            skill_tool_requested && !(self.skill_dir_mode == SkillDirMode::DirectRoots && skills.is_empty());
        info!(
            target: "aion_agent",
            skill_tool_enabled,
            skill_tool_requested,
            skill_dir_mode = ?self.skill_dir_mode,
            skill_roots = self.extra_skill_dirs.len(),
            skills_loaded = skills.len(),
            skills_prompt_enabled = self.include_skills_prompt,
            "agent bootstrap: agent tool registration",
        );
        if skill_tool_enabled {
            let skill_checker = SkillPermissionChecker::new(
                self.config.tools.skills.deny.clone(),
                self.config.tools.skills.allow.clone(),
                self.config.tools.auto_approve,
            );
            registry.register(Box::new(
                SkillTool::new(Arc::new(skills), self.workspace.to_path_buf(), skill_checker)
                    .with_trust_project_hooks(self.config.trust_project_hooks),
            ));
        }

        let spawner = Arc::new(
            AgentSpawner::new_with_env(
                Arc::clone(provider),
                self.config.clone(),
                workspace.to_path_buf(),
                self.runtime_env.clone(),
                self.tool_policy.clone(),
            )
            .with_approval_handle(approval_handle)
            .with_agents(agents),
        );
        let manager = Arc::new(SubagentManager::new_with_notifier(
            Arc::clone(&spawner),
            Arc::clone(&self.output),
            notifier,
        ));
        registry.register(Box::new(
            SpawnTool::new(Arc::clone(&spawner))
                .with_manager(Arc::clone(&manager))
                .with_fork_slot(fork_slot),
        ));
        registry.register(Box::new(ListAgentsTool::new(Arc::clone(&manager))));
        registry.register(Box::new(SendMessageTool::new(Arc::clone(&manager))));
        registry.register(Box::new(WaitAgentTool::new(Arc::clone(&manager))));
        registry.register(Box::new(InterruptAgentTool::new(Arc::clone(&manager))));
        registry.register(Box::new(ResumeAgentTool::new(Arc::clone(&manager))));
        registry.register(Box::new(CloseAgentTool::new(Arc::clone(&manager))));
        manager
    }

    fn register_task_tools(
        &self,
        registry: &mut ToolRegistry,
        background_tasks: Arc<BackgroundTaskManager>,
        subagent_manager: Arc<SubagentManager>,
        task_board: Arc<Mutex<TaskBoard>>,
    ) {
        registry.register(Box::new(TaskCreateTool::new(Arc::clone(&task_board))));
        registry.register(Box::new(TaskUpdateTool::new(Arc::clone(&task_board))));
        registry.register(Box::new(TaskListTool::new(task_board)));
        registry.register(Box::new(TaskOutputTool::new(
            Arc::clone(&background_tasks),
            Arc::clone(&subagent_manager),
        )));
        registry.register(Box::new(MonitorTool::new(Arc::clone(&background_tasks))));
        registry.register(Box::new(TaskStopTool::new(background_tasks, subagent_manager)));
    }

    fn register_plan_tools(&self, registry: &mut ToolRegistry) -> Arc<AtomicBool> {
        let plan_active_flag = Arc::new(AtomicBool::new(false));

        if self.config.plan.enabled {
            registry.register(Box::new(EnterPlanModeTool::new(Arc::clone(&plan_active_flag))));
            registry.register(Box::new(ExitPlanModeTool::new(Arc::clone(&plan_active_flag))));
        }

        plan_active_flag
    }

    fn register_tool_search(&self, registry: &mut ToolRegistry) {
        let tool_defs_snapshot = registry.to_tool_defs_filtered(|tool| self.tool_policy.allows(tool.name()));
        registry.register(Box::new(ToolSearchTool::new(tool_defs_snapshot)));
    }

    fn into_engine(
        self,
        provider: Arc<dyn LlmProvider>,
        registry: ToolRegistry,
        plan_active_flag: Arc<AtomicBool>,
        workspace: PathBuf,
        prompt_usage: PromptUsage,
        memory_dir: Option<PathBuf>,
    ) -> AgentEngine {
        let runtime_env = self.runtime_env.clone();
        let ask_manager = self.ask_manager.clone();
        let plan_approval_manager = self.plan_approval_manager.clone();
        let approval_handle = self.subagent_approval_handle.clone();
        let mut engine = if let Some(session) = self.resume_session {
            AgentEngine::resume_with_provider_and_env(
                provider,
                self.config,
                registry,
                self.output,
                session,
                workspace,
                runtime_env,
            )
        } else {
            AgentEngine::new_with_provider_and_env(provider, self.config, registry, self.output, workspace, runtime_env)
        };
        engine.set_plan_active_flag(plan_active_flag);
        engine.set_tool_policy(self.tool_policy);
        engine.set_prompt_usage(prompt_usage);
        engine.set_memory_recall_dir(memory_dir);
        engine.set_subagent_approval_handle(approval_handle);
        if let Some(ask_manager) = ask_manager {
            engine.set_ask_manager(ask_manager);
        }
        if let Some(plan_approval_manager) = plan_approval_manager {
            engine.set_plan_approval_manager(plan_approval_manager);
        }
        engine
    }
}

#[cfg(test)]
#[path = "bootstrap_test.rs"]
mod bootstrap_test;

/// Register the built-in MCP resource tools. Their names are reserved against
/// MCP server tool collisions (same list passed to `register_mcp_tools`).
fn register_mcp_resource_tools(registry: &mut ToolRegistry, manager: &Arc<McpManager>) {
    let catalog = ResourceServerCatalog::new(Arc::clone(manager));
    registry.register(Box::new(ListMcpResourcesTool::with_catalog(catalog.clone())));
    registry.register(Box::new(ReadMcpResourceTool::with_catalog(catalog)));
}
