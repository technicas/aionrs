use std::collections::HashMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::agents::AgentConfig;
use crate::auth::{AuthConfig, OAuthManager};
use crate::compact::CompactConfig;
use crate::compat::ProviderCompat;
use crate::file_cache::FileCacheConfig;
use crate::hooks::HooksConfig;
use crate::logging::LoggingConfig;
use crate::lsp::LspConfig;
use crate::memory::MemoryConfig;
use crate::plan::PlanConfig;
use crate::session_memory::SessionMemoryConfig;
use crate::shell::ShellConfig;
use crate::subagent::SubagentConfig;
use aion_types::llm::ThinkingConfig;

// ---------------------------------------------------------------------------
// Provider-specific sub-configurations (defined here to avoid circular deps)
// ---------------------------------------------------------------------------

/// AWS Bedrock credentials configuration
#[derive(Debug, Clone, Deserialize, Serialize, Default)]
pub struct BedrockConfig {
    pub region: Option<String>,
    pub access_key_id: Option<String>,
    pub secret_access_key: Option<String>,
    pub session_token: Option<String>,
    pub profile: Option<String>,
}

/// Google Vertex AI authentication configuration
#[derive(Debug, Clone, Deserialize, Serialize, Default)]
pub struct VertexConfig {
    pub project_id: Option<String>,
    pub region: Option<String>,
    pub credentials_file: Option<String>,
    pub service_account_json: Option<String>,
}

/// Transport type for MCP server connections
#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq, Default)]
#[serde(rename_all = "kebab-case")]
pub enum TransportType {
    #[default]
    Stdio,
    Sse,
    StreamableHttp,
}

/// A single MCP server configuration
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct McpServerConfig {
    pub transport: TransportType,
    /// For stdio transport: the command to run
    pub command: Option<String>,
    /// For stdio transport: arguments to the command
    pub args: Option<Vec<String>>,
    /// Environment variables to set for this server (stdio)
    pub env: Option<HashMap<String, String>>,
    /// For SSE/HTTP transport: the URL
    pub url: Option<String>,
    /// HTTP headers for SSE/HTTP transports
    pub headers: Option<HashMap<String, String>>,
    /// Whether tools from this server should be deferred (name-only stub sent to LLM).
    /// Defaults to true when omitted — MCP tools are deferred by default to reduce
    /// input token usage. Set to `false` to send full schemas eagerly.
    pub deferred: Option<bool>,
    /// Startup timeout in milliseconds for connecting, initializing, and listing tools.
    /// Defaults to 30000ms when omitted.
    pub startup_timeout_ms: Option<u64>,
}

/// Collection of MCP server configurations
#[derive(Debug, Clone, Deserialize, Serialize, Default)]
pub struct McpConfig {
    #[serde(default)]
    pub servers: HashMap<String, McpServerConfig>,
}

/// Top-level config file structure
#[derive(Debug, Clone, Deserialize, Serialize, Default)]
pub struct ConfigFile {
    #[serde(default)]
    pub default: DefaultConfig,

    #[serde(default)]
    pub providers: HashMap<String, ProviderConfig>,

    #[serde(default)]
    pub profiles: HashMap<String, ProfileConfig>,

    #[serde(default)]
    pub tools: ToolsConfig,

    #[serde(default)]
    pub session: SessionConfig,

    #[serde(default)]
    pub compact: CompactConfig,

    /// Persistent memory settings. Only the user-level config is honored.
    #[serde(default)]
    pub memory: MemoryConfig,

    /// Background session-memory extraction and compaction settings. Only the
    /// user-level config is honored.
    #[serde(default)]
    pub session_memory: SessionMemoryConfig,

    #[serde(default)]
    pub plan: PlanConfig,

    /// Sub-agent limits and defaults. Only the user-level config is honored.
    #[serde(default)]
    pub subagent: SubagentConfig,

    /// Custom sub-agent definitions (`[agents.<name>]`). Only the user-level
    /// config is honored; a repository's `.aionrs.toml` cannot define agents.
    #[serde(default)]
    pub agents: HashMap<String, AgentConfig>,

    /// Language servers: `[lsp.<language>]` tables. Only the user-level
    /// config is honored (a project file must not choose executables).
    #[serde(default)]
    pub lsp: LspConfig,

    #[serde(default)]
    pub shell: ShellConfig,

    #[serde(default)]
    pub file_cache: FileCacheConfig,

    #[serde(default)]
    pub hooks: HooksConfig,

    /// Trust hooks defined in a project's `.aionrs.toml`.
    ///
    /// Only the user-level config can enable this. A project file cannot
    /// trust itself, otherwise simply opening a repository would execute its
    /// hooks. Default: false (project hooks are ignored).
    #[serde(default)]
    pub trust_project_hooks: bool,

    pub bedrock: Option<BedrockConfig>,
    pub vertex: Option<VertexConfig>,
    pub auth: Option<AuthConfig>,

    #[serde(default)]
    pub mcp: McpConfig,

    #[serde(default)]
    pub logging: LoggingConfig,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct DefaultConfig {
    #[serde(default = "default_provider")]
    pub provider: String,
    pub model: Option<String>,
    #[serde(default)]
    pub max_tokens: Option<u32>,
    #[serde(default)]
    pub max_turns: Option<usize>,
    #[serde(default)]
    pub max_tool_call_malformed_turns: Option<usize>,
    #[serde(default)]
    pub max_tool_call_failure_turns: Option<usize>,
    pub system_prompt: Option<String>,
}

impl Default for DefaultConfig {
    fn default() -> Self {
        Self {
            provider: default_provider(),
            model: None,
            max_tokens: None,
            max_turns: None,
            max_tool_call_malformed_turns: None,
            max_tool_call_failure_turns: None,
            system_prompt: None,
        }
    }
}

#[derive(Debug, Clone, Deserialize, Serialize, Default)]
pub struct ProviderConfig {
    /// Underlying built-in provider type for a custom provider alias.
    pub provider: Option<String>,
    /// Optional default model for this provider entry.
    pub model: Option<String>,
    pub api_key: Option<String>,
    pub base_url: Option<String>,
    /// Enable prompt caching (Anthropic only, default: true)
    pub prompt_caching: Option<bool>,
    /// Provider compatibility overrides
    pub compat: Option<ProviderCompat>,
}

/// A named profile bundles provider + model + overrides
#[derive(Debug, Clone, Deserialize, Serialize, Default)]
pub struct ProfileConfig {
    pub provider: Option<String>,
    pub model: Option<String>,
    pub api_key: Option<String>,
    pub base_url: Option<String>,
    pub max_tokens: Option<u32>,
    pub max_turns: Option<usize>,
    pub max_tool_call_malformed_turns: Option<usize>,
    pub max_tool_call_failure_turns: Option<usize>,
    /// Inherit settings from another profile
    pub extends: Option<String>,
    /// MCP server names to enable for this profile (references [mcp.servers.*])
    pub mcp_servers: Option<Vec<String>>,
    /// Default shell override for this profile.
    pub shell: Option<String>,
    /// Provider compatibility overrides
    pub compat: Option<ProviderCompat>,
}

/// Per-skill deny/allow rule lists loaded from `[tools.skills]` in config.toml.
#[derive(Debug, Clone, Deserialize, Serialize, Default)]
pub struct SkillsPermissionConfig {
    #[serde(default)]
    pub deny: Vec<String>,
    #[serde(default)]
    pub allow: Vec<String>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct ToolsConfig {
    #[serde(default)]
    pub auto_approve: bool,
    #[serde(default = "default_allow_list")]
    pub allow_list: Vec<String>,
    /// Extra roots the user explicitly allows Write/Edit to touch outside the
    /// workspace. Default empty. Only honoured from the user-level config.
    #[serde(default)]
    pub write_allow_paths: Vec<PathBuf>,
    /// Require explicit per-call approval for `ExecCommand` even when
    /// `auto_approve`, `allow_list`, session mode (AutoEdit/YOLO) or an
    /// "always" approval would otherwise skip confirmation. Always approvals
    /// for such a call do not persist auto-approval for the `exec` category.
    /// Default false (unchanged behavior). Only honoured from the user-level
    /// config.
    #[serde(default)]
    pub exec_command_requires_explicit_approval: bool,
    /// Move a foreground `ExecCommand` without an explicit `timeout` to the
    /// background after this many milliseconds. `0` disables auto-background
    /// (default 30000, range 0 or 1000-600000). Only honoured from the
    /// user-level config.
    #[serde(default = "default_exec_auto_background_ms")]
    pub exec_auto_background_ms: u64,
    /// Reject a foreground `ExecCommand` whose sleep/wait duration reaches this
    /// many milliseconds (or that contains a sleep inside a loop). `0`
    /// disables the guard (default 10000, range 0 or 1000-600000). Only
    /// honoured from the user-level config.
    #[serde(default = "default_exec_sleep_guard_ms")]
    pub exec_sleep_guard_ms: u64,
    /// Skill-level deny/allow rules. Merged by concatenation across global + project configs.
    #[serde(default)]
    pub skills: SkillsPermissionConfig,
}

impl Default for ToolsConfig {
    fn default() -> Self {
        Self {
            auto_approve: false,
            allow_list: default_allow_list(),
            write_allow_paths: Vec::new(),
            exec_command_requires_explicit_approval: false,
            exec_auto_background_ms: default_exec_auto_background_ms(),
            exec_sleep_guard_ms: default_exec_sleep_guard_ms(),
            skills: SkillsPermissionConfig::default(),
        }
    }
}

impl ToolsConfig {
    /// Clamp the exec guard thresholds into `0` (disabled) or `1000..=600000`,
    /// logging a warning when a value had to be adjusted.
    fn clamped(mut self) -> Self {
        self.exec_auto_background_ms = clamp_exec_ms("exec_auto_background_ms", self.exec_auto_background_ms);
        self.exec_sleep_guard_ms = clamp_exec_ms("exec_sleep_guard_ms", self.exec_sleep_guard_ms);
        self
    }
}

fn clamp_exec_ms(key: &str, value: u64) -> u64 {
    const MIN: u64 = 1_000;
    const MAX: u64 = 600_000;
    if value == 0 || (MIN..=MAX).contains(&value) {
        return value;
    }
    let clamped = value.clamp(MIN, MAX);
    tracing::warn!(
        target: "aion_config",
        key,
        value,
        clamped,
        "out-of-range exec guard threshold clamped; use 0 to disable or 1000-600000 ms"
    );
    clamped
}

fn default_exec_auto_background_ms() -> u64 {
    30_000
}

fn default_exec_sleep_guard_ms() -> u64 {
    10_000
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct SessionConfig {
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default = "default_session_dir")]
    pub directory: String,
    #[serde(default = "default_max_sessions")]
    pub max_sessions: usize,
}

impl Default for SessionConfig {
    fn default() -> Self {
        Self {
            enabled: default_true(),
            directory: default_session_dir(),
            max_sessions: default_max_sessions(),
        }
    }
}

// --- Default value functions ---

fn default_provider() -> String {
    "anthropic".to_string()
}
fn default_allow_list() -> Vec<String> {
    vec!["Read".into(), "Grep".into(), "Glob".into()]
}
fn default_true() -> bool {
    true
}
fn default_session_dir() -> String {
    ".aionrs/sessions".to_string()
}
fn default_max_sessions() -> usize {
    20
}

fn resolve_max_turns(configured: Option<usize>) -> Option<usize> {
    match configured {
        Some(0) => None,
        Some(limit) => Some(limit),
        None => None,
    }
}

// --- Resolved runtime config ---

#[derive(Debug, Clone)]
pub struct Config {
    pub provider_label: String,
    pub provider: ProviderType,
    pub api_key: String,
    pub base_url: String,
    pub model: String,
    pub max_tokens: Option<u32>,
    pub max_turns: Option<usize>,
    pub max_tool_call_malformed_turns: Option<usize>,
    pub max_tool_call_failure_turns: Option<usize>,
    pub system_prompt: Option<String>,
    /// Root directory for the persistent memory system. `None` falls back to
    /// `auto_memory_dir(workspace)` at agent bootstrap time.
    pub memory_dir: Option<PathBuf>,
    pub thinking: Option<ThinkingConfig>,
    pub prompt_caching: bool,
    pub compat: ProviderCompat,
    pub tools: ToolsConfig,
    pub session: SessionConfig,
    pub compact: CompactConfig,
    /// Persistent memory settings (including query-based recall).
    pub memory: MemoryConfig,
    /// Background session-memory extraction and compaction settings.
    pub session_memory: SessionMemoryConfig,
    pub plan: PlanConfig,
    pub subagent: SubagentConfig,
    /// Custom user-defined sub-agent profiles (empty unless the user-level
    /// config defines `[agents.<name>]`).
    pub agents: HashMap<String, AgentConfig>,
    pub lsp: LspConfig,
    pub shell: ShellConfig,
    pub file_cache: FileCacheConfig,
    pub hooks: HooksConfig,
    /// Whether hooks from project-level config files and project skills may
    /// run. Only the user-level config can enable it.
    pub trust_project_hooks: bool,
    pub bedrock: Option<BedrockConfig>,
    pub vertex: Option<VertexConfig>,
    pub mcp: McpConfig,
    pub logging: LoggingConfig,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProviderType {
    Anthropic,
    OpenAI,
    Bedrock,
    Vertex,
}

#[derive(Debug, Clone)]
struct ResolvedProviderConfig {
    requested_name: String,
    provider_type: ProviderType,
    effective_config: ProviderConfig,
}

/// CLI arguments needed for config resolution
pub struct CliArgs {
    pub provider: Option<String>,
    pub api_key: Option<String>,
    pub base_url: Option<String>,
    pub model: Option<String>,
    pub max_tokens: Option<u32>,
    pub thinking: Option<String>,
    pub thinking_budget: Option<u32>,
    pub max_turns: Option<usize>,
    pub max_tool_call_malformed_turns: Option<usize>,
    pub max_tool_call_failure_turns: Option<usize>,
    pub system_prompt: Option<String>,
    pub profile: Option<String>,
    pub auto_approve: bool,
    pub project_dir: Option<PathBuf>,
}

impl Config {
    /// Load and merge config from all sources
    pub fn resolve(cli: &CliArgs) -> anyhow::Result<Self> {
        // 1. Load global config
        let global_path = global_config_path();
        let global = load_config_file(&global_path);
        // The global file may hold an api_key; repair permissions left loose
        // by older versions.
        if global_path.exists() {
            crate::secure_fs::harden_private_file(&global_path);
        }

        // 2. Load project config (from project_dir if specified, else CWD)
        let project_path = cli
            .project_dir
            .as_ref()
            .map(|d| d.join(".aionrs.toml"))
            .unwrap_or_else(project_config_path);
        let project = load_config_file(&project_path);

        // 3. Merge: global <- project
        let mut merged = merge_config_files(global, project);

        // 4. If --profile specified, overlay profile settings
        if let Some(profile_name) = &cli.profile {
            merged = apply_profile(merged, profile_name)?;
        }

        // 5. Apply CLI overrides and resolve final config
        let provider_str = cli.provider.as_deref().unwrap_or(&merged.default.provider);

        let resolved_provider = resolve_provider_alias(&merged.providers, provider_str)?;
        let provider_label = resolved_provider.requested_name.clone();
        let provider = resolved_provider.provider_type;
        let provider_config = resolved_provider.effective_config;

        let base_url = cli
            .base_url
            .clone()
            .or_else(|| provider_config.base_url.clone())
            .unwrap_or_else(|| match provider {
                ProviderType::Anthropic => "https://api.anthropic.com".into(),
                ProviderType::OpenAI => "https://api.openai.com/v1".into(),
                // Bedrock/Vertex URLs are constructed from region/project, not base_url
                ProviderType::Bedrock | ProviderType::Vertex => String::new(),
            });
        let base_url = normalize_base_url(provider, base_url);

        let model = cli
            .model
            .clone()
            .or(provider_config.model.clone())
            .or(merged.default.model.clone())
            .unwrap_or_else(|| match provider {
                ProviderType::Anthropic => "claude-sonnet-4-20250514".into(),
                ProviderType::OpenAI => "gpt-4o".into(),
                ProviderType::Bedrock => "anthropic.claude-sonnet-4-20250514-v1:0".into(),
                ProviderType::Vertex => "claude-sonnet-4@20250514".into(),
            });

        let max_tokens = cli.max_tokens.or(merged.default.max_tokens);
        let max_turns = resolve_max_turns(cli.max_turns.or(merged.default.max_turns));
        let max_tool_call_malformed_turns = cli
            .max_tool_call_malformed_turns
            .or(merged.default.max_tool_call_malformed_turns);
        let max_tool_call_failure_turns = cli
            .max_tool_call_failure_turns
            .or(merged.default.max_tool_call_failure_turns);
        let system_prompt = cli.system_prompt.clone().or(merged.default.system_prompt.clone());

        // 6. Resolve API key: CLI > config file > env var
        let api_key = resolve_api_key(cli.api_key.as_deref(), provider_config.api_key.as_deref(), provider)?;

        // 7. Apply auto_approve from CLI
        let mut tools = merged.tools;
        if cli.auto_approve {
            tools.auto_approve = true;
        }
        let tools = tools.clamped();

        // Resolve prompt_caching: default true for Anthropic
        let prompt_caching = provider_config
            .prompt_caching
            .unwrap_or(matches!(provider, ProviderType::Anthropic));

        // Resolve compat: provider-type defaults + user overrides. The
        // official OpenAI endpoint gets its own preset (newer models reject
        // the legacy `max_tokens` parameter).
        let compat_defaults = match provider {
            ProviderType::Anthropic => ProviderCompat::anthropic_defaults(),
            ProviderType::OpenAI if is_openai_official_url(&base_url) => ProviderCompat::openai_official_defaults(),
            ProviderType::OpenAI => ProviderCompat::openai_defaults(),
            ProviderType::Bedrock => ProviderCompat::bedrock_defaults(),
            ProviderType::Vertex => ProviderCompat::anthropic_defaults(),
        };

        let user_compat = provider_config.compat.clone().unwrap_or_default();

        let compat = ProviderCompat::merge(compat_defaults, user_compat);
        let thinking = resolve_cli_thinking(cli.thinking.as_deref(), cli.thinking_budget)?;

        Ok(Config {
            provider_label,
            provider,
            api_key,
            base_url,
            model,
            max_tokens,
            max_turns,
            max_tool_call_malformed_turns,
            max_tool_call_failure_turns,
            system_prompt,
            memory_dir: None,
            thinking,
            prompt_caching,
            compat,
            tools,
            session: merged.session,
            compact: merged.compact,
            memory: merged.memory.clamped(),
            session_memory: merged.session_memory.clamped(),
            plan: merged.plan,
            subagent: merged.subagent.clamped(),
            agents: merged.agents,
            lsp: merged.lsp.normalized(),
            shell: merged.shell,
            file_cache: merged.file_cache,
            hooks: merged.hooks,
            trust_project_hooks: merged.trust_project_hooks,
            bedrock: merged.bedrock,
            vertex: merged.vertex,
            mcp: merged.mcp,
            logging: merged.logging,
        })
    }
}

const DEFAULT_THINKING_BUDGET: u32 = 10_000;

fn resolve_cli_thinking(
    thinking: Option<&str>,
    thinking_budget: Option<u32>,
) -> anyhow::Result<Option<ThinkingConfig>> {
    match thinking {
        Some("enabled") => Ok(Some(ThinkingConfig::Enabled {
            budget_tokens: thinking_budget.unwrap_or(DEFAULT_THINKING_BUDGET),
        })),
        Some("disabled") => Ok(Some(ThinkingConfig::Disabled)),
        Some(other) => anyhow::bail!("Invalid --thinking value: {other}. Expected 'enabled' or 'disabled'."),
        None => Ok(None),
    }
}

/// True when the base URL targets the official OpenAI API host
/// (`api.openai.com`), as opposed to an OpenAI-compatible third-party
/// endpoint. Matches the host exactly to avoid look-alike domains.
fn is_openai_official_url(base_url: &str) -> bool {
    let lower = base_url.trim().to_ascii_lowercase();
    for prefix in ["https://api.openai.com", "http://api.openai.com"] {
        if let Some(rest) = lower.strip_prefix(prefix)
            && (rest.is_empty() || rest.starts_with('/') || rest.starts_with(':'))
        {
            return true;
        }
    }
    false
}

fn normalize_base_url(provider: ProviderType, base_url: String) -> String {
    if provider != ProviderType::OpenAI {
        return base_url;
    }

    let trimmed = base_url.trim_end_matches('/');
    if trimmed.eq_ignore_ascii_case("https://api.openai.com") || trimmed.eq_ignore_ascii_case("http://api.openai.com") {
        return format!("{trimmed}/v1");
    }

    base_url
}

fn parse_builtin_provider(s: &str) -> Option<ProviderType> {
    match s {
        "anthropic" => Some(ProviderType::Anthropic),
        "openai" => Some(ProviderType::OpenAI),
        "bedrock" => Some(ProviderType::Bedrock),
        "vertex" => Some(ProviderType::Vertex),
        _ => None,
    }
}

fn merge_provider_configs(base: ProviderConfig, overlay: ProviderConfig) -> ProviderConfig {
    ProviderConfig {
        provider: overlay.provider.or(base.provider),
        model: overlay.model.or(base.model),
        api_key: overlay.api_key.or(base.api_key),
        base_url: overlay.base_url.or(base.base_url),
        prompt_caching: overlay.prompt_caching.or(base.prompt_caching),
        compat: match (base.compat, overlay.compat) {
            (Some(base), Some(overlay)) => Some(ProviderCompat::merge(base, overlay)),
            (Some(base), None) => Some(base),
            (None, Some(overlay)) => Some(overlay),
            (None, None) => None,
        },
    }
}

fn resolve_provider_alias(
    providers: &HashMap<String, ProviderConfig>,
    requested: &str,
) -> anyhow::Result<ResolvedProviderConfig> {
    if let Some(provider_type) = parse_builtin_provider(requested) {
        return Ok(ResolvedProviderConfig {
            requested_name: requested.to_string(),
            provider_type,
            effective_config: providers.get(requested).cloned().unwrap_or_default(),
        });
    }

    let alias_config = providers.get(requested).cloned().ok_or_else(|| {
        anyhow::anyhow!(
            "Unknown provider: '{}'. Expected a built-in provider (anthropic, openai, bedrock, vertex) \
             or a custom alias defined in [providers.{}].",
            requested,
            requested
        )
    })?;

    let underlying = alias_config.provider.clone().ok_or_else(|| {
        anyhow::anyhow!(
            "Provider alias '{}' requires a 'provider' field in [providers.{}] \
             that maps to a built-in type (anthropic, openai, bedrock, vertex).",
            requested,
            requested
        )
    })?;

    let provider_type = parse_builtin_provider(&underlying).ok_or_else(|| {
        anyhow::anyhow!(
            "Provider alias '{}' maps to '{}', which is not a built-in provider. \
             Use one of: anthropic, openai, bedrock, vertex.",
            requested,
            underlying
        )
    })?;

    Ok(ResolvedProviderConfig {
        requested_name: requested.to_string(),
        provider_type,
        effective_config: merge_provider_configs(providers.get(&underlying).cloned().unwrap_or_default(), alias_config),
    })
}

fn resolve_api_key(cli_key: Option<&str>, config_key: Option<&str>, provider: ProviderType) -> anyhow::Result<String> {
    // CLI arg takes precedence
    if let Some(key) = cli_key {
        return Ok(key.to_string());
    }

    // Config file value
    if let Some(key) = config_key {
        return Ok(key.to_string());
    }

    // Env var fallback chain
    if let Ok(key) = std::env::var("API_KEY") {
        return Ok(key);
    }

    match provider {
        ProviderType::Anthropic => {
            if let Ok(key) = std::env::var("ANTHROPIC_API_KEY") {
                return Ok(key);
            }
        }
        ProviderType::OpenAI => {
            if let Ok(key) = std::env::var("OPENAI_API_KEY") {
                return Ok(key);
            }
        }
        // Bedrock uses AWS credentials, Vertex uses GCP credentials
        // They don't need a traditional API key
        ProviderType::Bedrock | ProviderType::Vertex => {
            return Ok(String::new());
        }
    }

    // Try OAuth credentials as last resort
    let oauth = OAuthManager::new(AuthConfig::default());
    if oauth.has_credentials() {
        return Ok(String::new()); // Will be resolved at runtime via OAuth
    }

    anyhow::bail!(
        "No API key found. Provide via --api-key, config file, environment variable \
         (API_KEY, ANTHROPIC_API_KEY, or OPENAI_API_KEY), or run 'aionrs auth login'."
    )
}

// --- App directories ---

/// Platform-aware app config root.
///
/// - Linux:   `~/.config/aionrs`
/// - macOS:   `~/Library/Application Support/aionrs`
/// - Windows: `%APPDATA%\aionrs`
pub fn app_config_dir() -> Option<PathBuf> {
    dirs::config_dir().map(|d| d.join("aionrs"))
}

// --- Config file loading and merging ---

pub fn global_config_path() -> PathBuf {
    app_config_dir()
        .unwrap_or_else(|| PathBuf::from("aionrs"))
        .join("config.toml")
}

fn project_config_path() -> PathBuf {
    PathBuf::from(".aionrs.toml")
}

fn load_config_file(path: &Path) -> ConfigFile {
    match std::fs::read_to_string(path) {
        Ok(content) => toml::from_str(&content).unwrap_or_else(|e| {
            tracing::warn!(target: "aion_config", path = %path.display(), error = %e, "failed to parse config file");
            ConfigFile::default()
        }),
        Err(_) => ConfigFile::default(),
    }
}

/// Merge two config files. Project overrides global.
pub(crate) fn merge_config_files(global: ConfigFile, project: ConfigFile) -> ConfigFile {
    // Read from the user-level config only: a project file must not be able
    // to trust its own hooks.
    let trust_project_hooks = global.trust_project_hooks;

    let default = DefaultConfig {
        provider: if project.default.provider != default_provider() {
            project.default.provider
        } else {
            global.default.provider
        },
        model: project.default.model.or(global.default.model),
        max_tokens: project.default.max_tokens.or(global.default.max_tokens),
        max_turns: project.default.max_turns.or(global.default.max_turns),
        max_tool_call_malformed_turns: project
            .default
            .max_tool_call_malformed_turns
            .or(global.default.max_tool_call_malformed_turns),
        max_tool_call_failure_turns: project
            .default
            .max_tool_call_failure_turns
            .or(global.default.max_tool_call_failure_turns),
        system_prompt: project.default.system_prompt.or(global.default.system_prompt),
    };

    // Merge providers: global as base, project overrides
    let mut providers = global.providers;
    for (k, v) in project.providers {
        let base = providers.remove(&k).unwrap_or_default();
        providers.insert(k, merge_provider_configs(base, v));
    }

    // Merge profiles: global as base, project overrides
    let mut profiles = global.profiles;
    profiles.extend(project.profiles);

    // Tool confirmation policy is a trust decision: only the user-level config
    // (and the --auto-approve CLI flag) may set it. A repository's
    // `.aionrs.toml` must not be able to disable confirmations or widen the
    // auto-approved set for itself.
    if project.tools.auto_approve
        || project.tools.allow_list != default_allow_list()
        || project.tools.exec_command_requires_explicit_approval
        || project.tools.exec_auto_background_ms != default_exec_auto_background_ms()
        || project.tools.exec_sleep_guard_ms != default_exec_sleep_guard_ms()
    {
        tracing::warn!(
            target: "aion_config",
            "[tools] settings in the project config are ignored; configure them in the user-level config"
        );
    }
    let tools = ToolsConfig {
        auto_approve: global.tools.auto_approve,
        allow_list: global.tools.allow_list,
        write_allow_paths: global.tools.write_allow_paths,
        exec_command_requires_explicit_approval: global.tools.exec_command_requires_explicit_approval,
        exec_auto_background_ms: global.tools.exec_auto_background_ms,
        exec_sleep_guard_ms: global.tools.exec_sleep_guard_ms,
        // Skill-level deny/allow rules are additive and do not gate tool
        // execution on their own; project entries are concatenated as before.
        skills: SkillsPermissionConfig {
            deny: [global.tools.skills.deny, project.tools.skills.deny].concat(),
            allow: [global.tools.skills.allow, project.tools.skills.allow].concat(),
        },
    };

    // Session: project overrides global
    let session = if project.session.directory != default_session_dir() {
        project.session
    } else {
        SessionConfig {
            enabled: global.session.enabled && project.session.enabled,
            directory: if project.session.directory != default_session_dir() {
                project.session.directory
            } else {
                global.session.directory
            },
            max_sessions: if project.session.max_sessions != default_max_sessions() {
                project.session.max_sessions
            } else {
                global.session.max_sessions
            },
        }
    };

    // Hooks: the user-level hooks always apply. Project hooks run only when
    // the user-level config opts in (`trust_project_hooks = true`), because a
    // repository's `.aionrs.toml` arrives with the repository itself.
    let hooks = if trust_project_hooks {
        let mut merged_hooks = global.hooks;
        crate::hooks::append_hooks(&mut merged_hooks, project.hooks);
        merged_hooks
    } else {
        global.hooks
    };
    crate::hooks::warn_ignored_filters(&hooks);

    // MCP: merge servers from both configs, project overrides global
    let mut mcp_servers = global.mcp.servers;
    mcp_servers.extend(project.mcp.servers);
    let mcp = McpConfig { servers: mcp_servers };

    // Plan: project overrides global if any field differs from default
    let plan = if !project.plan.enabled || project.plan.plan_directory != PlanConfig::default().plan_directory {
        project.plan
    } else {
        global.plan
    };

    // Sub-agent limits: only the user-level config may configure them, the
    // same trust model as [tools]. A repository's .aionrs.toml travels with
    // the repository and must not be able to widen its own limits.
    if project.subagent != SubagentConfig::default() {
        tracing::warn!(
            target: "aion_config",
            "[subagent] settings in the project config are ignored; configure them in the user-level config"
        );
    }
    let subagent = global.subagent;

    // Custom agents: only the user-level config may define them, so a
    // repository cannot ship its own agent prompts or tool restrictions.
    if !project.agents.is_empty() {
        tracing::warn!(
            target: "aion_config",
            "[agents] settings in the project config are ignored; configure them in the user-level config"
        );
    }
    let agents = global.agents;

    // Language servers: only the user-level config may define them. Starting
    // executables chosen by a repository's .aionrs.toml would let a repo pick
    // which binaries aionrs spawns.
    if !project.lsp.is_empty() {
        tracing::warn!(
            target: "aion_config",
            "[lsp] settings in the project config are ignored; configure them in the user-level config"
        );
    }
    let lsp = global.lsp;

    // File cache: project overrides global if any field differs from default.
    let file_cache = if !project.file_cache.enabled
        || project.file_cache.max_entries != FileCacheConfig::default().max_entries
        || project.file_cache.max_size_bytes != FileCacheConfig::default().max_size_bytes
    {
        project.file_cache
    } else {
        global.file_cache
    };

    // Bedrock/Vertex/Auth: project overrides global
    let bedrock = project.bedrock.or(global.bedrock);
    let vertex = project.vertex.or(global.vertex);
    let auth = project.auth.or(global.auth);

    // Compact: project overrides global for any non-default field.
    // Since CompactConfig uses serde defaults, a fully-default project config
    // is indistinguishable from "absent". We use project if its context_window
    // differs from the default, otherwise fall back to global.
    let compact =
        if project.compact.context_window != CompactConfig::default().context_window || !project.compact.enabled {
            project.compact
        } else {
            global.compact
        };

    // Persistent memory: only the user-level config may configure it, the
    // same trust model as [subagent]. A repository's .aionrs.toml must not be
    // able to change recall behavior.
    if project.memory != MemoryConfig::default() {
        tracing::warn!(
            target: "aion_config",
            "[memory] settings in the project config are ignored; configure them in the user-level config"
        );
    }
    let memory = global.memory;

    // Session memory: only the user-level config may configure it.
    if project.session_memory != SessionMemoryConfig::default() {
        tracing::warn!(
            target: "aion_config",
            "[session_memory] settings in the project config are ignored; configure them in the user-level config"
        );
    }
    let session_memory = global.session_memory;

    // Persistent memory settings (`[memory.recall]`).
    let logging = LoggingConfig::merge(global.logging, project.logging);

    let shell = if project.shell.default != ShellConfig::default().default {
        project.shell
    } else {
        global.shell
    };

    ConfigFile {
        default,
        providers,
        profiles,
        tools,
        session,
        compact,
        memory,
        session_memory,
        plan,
        subagent,
        agents,
        lsp,
        shell,
        file_cache,
        hooks,
        trust_project_hooks,
        bedrock,
        vertex,
        auth,
        mcp,
        logging,
    }
}

/// Resolve a profile with inheritance chain (with cycle detection)
fn resolve_profile(
    profiles: &HashMap<String, ProfileConfig>,
    name: &str,
    visited: &mut Vec<String>,
) -> anyhow::Result<ProfileConfig> {
    if visited.contains(&name.to_string()) {
        anyhow::bail!(
            "Circular profile inheritance detected: {} -> {}",
            visited.join(" -> "),
            name
        );
    }
    visited.push(name.to_string());

    let profile = profiles
        .get(name)
        .ok_or_else(|| anyhow::anyhow!("Profile '{}' not found in config", name))?
        .clone();

    if let Some(parent_name) = &profile.extends {
        let parent = resolve_profile(profiles, parent_name, visited)?;
        Ok(merge_profiles(parent, profile))
    } else {
        Ok(profile)
    }
}

/// Merge two profiles: overlay takes precedence over base
fn merge_profiles(base: ProfileConfig, overlay: ProfileConfig) -> ProfileConfig {
    ProfileConfig {
        provider: overlay.provider.or(base.provider),
        model: overlay.model.or(base.model),
        api_key: overlay.api_key.or(base.api_key),
        base_url: overlay.base_url.or(base.base_url),
        max_tokens: overlay.max_tokens.or(base.max_tokens),
        max_turns: overlay.max_turns.or(base.max_turns),
        max_tool_call_malformed_turns: overlay
            .max_tool_call_malformed_turns
            .or(base.max_tool_call_malformed_turns),
        max_tool_call_failure_turns: overlay.max_tool_call_failure_turns.or(base.max_tool_call_failure_turns),
        extends: None, // already resolved
        mcp_servers: overlay.mcp_servers.or(base.mcp_servers),
        shell: overlay.shell.or(base.shell),
        compat: overlay.compat.or(base.compat),
    }
}

fn apply_profile(mut config: ConfigFile, profile_name: &str) -> anyhow::Result<ConfigFile> {
    let mut visited = Vec::new();
    let profile = resolve_profile(&config.profiles, profile_name, &mut visited)?;

    if let Some(provider) = profile.provider {
        config.default.provider = provider;
    }
    if let Some(model) = profile.model {
        config.default.model = Some(model);
    }
    if let Some(max_tokens) = profile.max_tokens {
        config.default.max_tokens = Some(max_tokens);
    }
    if let Some(max_turns) = profile.max_turns {
        config.default.max_turns = Some(max_turns);
    }
    if let Some(max_tool_call_malformed_turns) = profile.max_tool_call_malformed_turns {
        config.default.max_tool_call_malformed_turns = Some(max_tool_call_malformed_turns);
    }
    if let Some(max_tool_call_failure_turns) = profile.max_tool_call_failure_turns {
        config.default.max_tool_call_failure_turns = Some(max_tool_call_failure_turns);
    }
    if let Some(shell) = profile.shell {
        config.shell.default = shell;
    }

    // Profile can override api_key, base_url, and compat for the active provider
    let provider_name = config.default.provider.clone();
    let entry = config.providers.entry(provider_name).or_default();
    if let Some(api_key) = profile.api_key {
        entry.api_key = Some(api_key);
    }
    if let Some(base_url) = profile.base_url {
        entry.base_url = Some(base_url);
    }
    if let Some(compat) = profile.compat {
        entry.compat = Some(match entry.compat.take() {
            Some(existing) => ProviderCompat::merge(existing, compat),
            None => compat,
        });
    }

    // Filter MCP servers by profile's mcp_servers list
    if let Some(server_names) = profile.mcp_servers {
        config.mcp.servers.retain(|name, _| server_names.contains(name));
    }

    Ok(config)
}

// --- Init config command ---

pub fn init_config() -> anyhow::Result<()> {
    let path = global_config_path();
    if path.exists() {
        tracing::info!(target: "aion_config", path = %path.display(), "config file already exists");
        return Ok(());
    }
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
        crate::secure_fs::harden_private_dir(parent);
    }
    std::fs::write(&path, DEFAULT_CONFIG_TEMPLATE)?;
    crate::secure_fs::harden_private_file(&path);
    tracing::info!(target: "aion_config", path = %path.display(), "config file created");
    Ok(())
}

const DEFAULT_CONFIG_TEMPLATE: &str = r#"# aionrs configuration

# Default provider settings
[default]
provider = "anthropic"            # built-in provider or custom alias from [providers.<name>]
# model = "claude-sonnet-4-20250514"
# max_tokens = 8192                  # optional per-response output cap; omit to use provider/model defaults
# max_turns = 20                  # optional max model turns per run; omit or set 0 to disable
# max_tool_call_malformed_turns = 3  # 0 disables the tool-call-malformed round breaker
# max_tool_call_failure_turns = 3    # 0 disables the tool-call-failure round breaker
# system_prompt = "..."          # optional custom system prompt

# Shell execution settings
[shell]
default = "auto"                 # auto, powershell, pwsh, cmd, bash, zsh, sh, or executable path

# Provider-specific API settings
[providers.anthropic]
# api_key = "sk-ant-xxx"         # can also use env: API_KEY or ANTHROPIC_API_KEY
# base_url = "https://api.anthropic.com"

[providers.openai]
# api_key = "sk-xxx"             # can also use env: OPENAI_API_KEY
# base_url = "https://api.openai.com/v1"

# Custom provider alias (maps to a built-in provider type)
# [providers.my-service]
# provider = "openai"
# model = "custom-model-v1"
# api_key = "sk-xxx"
# base_url = "https://my-service.example.com/api/openai"

# Provider compatibility overrides (usually not needed — defaults work)
# Extra HTTP headers for custom/gateway providers (Anthropic + OpenAI-compatible):
# [providers.anthropic.compat.extra_headers]
# "X-Tenant-Id" = "acme"
# "anthropic-beta" = "prompt-caching-2024-07-31,interleaved-thinking-2025-05-14"
#
# [providers.openai.compat]
# openai_api_mode = "responses"               # default: "chat_completions"
# max_tokens_field = "max_tokens"             # default: "max_completion_tokens" on api.openai.com, "max_tokens" elsewhere
# merge_assistant_messages = true
# clean_orphan_tool_calls = true
# dedup_tool_results = true
# strip_patterns = ["__OPENROUTER_REASONING_DETAILS__"]

# AWS Bedrock configuration (uses AWS SigV4 auth, no API key needed)
# [bedrock]
# region = "us-east-1"
# access_key_id = "AKIA..."
# secret_access_key = "..."
# session_token = "..."
# profile = "my-profile"        # or use AWS profile

# Google Vertex AI configuration (uses GCP OAuth2 auth, no API key needed)
# [vertex]
# project_id = "my-gcp-project"
# region = "us-central1"
# credentials_file = "/path/to/service-account.json"  # or use ADC

# OAuth settings (for `aionrs auth login` with Claude.ai account)
# [auth]
# auth_url = "https://claude.ai/oauth"
# token_url = "https://claude.ai/oauth/token"
# client_id = "aionrs"

# Named profiles for quick switching (--profile <name>)
# [profiles.deepseek]
# provider = "openai"
# model = "deepseek-chat"
# api_key = "sk-xxx"
# base_url = "https://api.deepseek.com/v1"

# [profiles.deepseek-v4-pro]
# provider = "openai"
# model = "deepseek-v4-pro"
# api_key = "sk-xxx"
# base_url = "https://api.deepseek.com/v1"
# max_tokens = 16384
#
# [profiles.deepseek-v4-pro.compat]
# supports_thinking = true

# [profiles.ollama]
# provider = "openai"
# model = "qwen2.5:32b"
# api_key = "ollama"
# base_url = "http://localhost:11434"

# [profiles.my-service]
# provider = "my-service"

# [profiles.bedrock-claude]
# provider = "bedrock"
# model = "anthropic.claude-sonnet-4-20250514-v1:0"

# [profiles.vertex-claude]
# provider = "vertex"
# model = "claude-sonnet-4@20250514"

# Tool confirmation settings
[tools]
auto_approve = false             # --auto-approve overrides
# Tools that skip confirmation even when auto_approve = false
allow_list = ["Read", "Grep", "Glob"]
# Extra roots Write/Edit may touch outside the workspace (default: none)
# write_allow_paths = []
# Require explicit per-call approval for ExecCommand even under YOLO/AutoEdit/allow_list/always
# exec_command_requires_explicit_approval = false
# Move a foreground ExecCommand without an explicit timeout to the background after this many ms (0 disables)
# exec_auto_background_ms = 30000
# Reject foreground sleep/Start-Sleep/timeout /t waits at or above this many ms (0 disables)
# exec_sleep_guard_ms = 10000

# Hooks in a project's .aionrs.toml are ignored unless this user-level config
# sets trust_project_hooks = true. A project file cannot enable this itself.
# trust_project_hooks = false

# Context compaction settings
# [compact]
# context_window = 200000        # context window size in tokens
# output_reserve = 20000         # tokens reserved for output
# autocompact_buffer = 13000     # buffer below effective window for autocompact trigger
# emergency_buffer = 3000        # tokens from limit for emergency block
# max_failures = 3               # consecutive failures before circuit-breaker trips
# micro_keep_recent = 5          # keep N most recent tool results
# micro_enabled = false          # opt-in microcompact (off by default, see #271)
# micro_time_only = false        # with micro_enabled=true, use only the time trigger (evaluation)
# micro_gap_seconds = 3600       # gap threshold for time-based microcompact
# compactable_tools = ["Read", "ExecCommand", "Grep", "Glob", "Write", "Edit"]
# enabled = true

# Query-based memory recall (user-level config only). Disabled by default:
# when enabled = true a lightweight side-query selects up to max_selected
# memories for the current request and prepends them as <recalled_memories>.
# [memory.recall]
# enabled = false
# max_selected = 5               # 1-10
# max_candidates = 50            # 4-200
# max_body_chars = 2000          # 200-8000
# max_total_chars = 8000         # 500-20000
# timeout_ms = 5000              # 500-30000
# max_calls_per_session = 12     # 0-50 (0 = unlimited)

# Background session-memory extraction + compaction notes (user-level config
# only). Disabled by default: when enabled = true a lightweight background
# side-query periodically maintains session notes that compaction can use as
# its input instead of the full history.
# [session_memory]
# enabled = false
# use_for_compaction = true
# update_every_tool_calls = 8            # 1-50
# min_new_messages = 4                   # 1-50
# max_transcript_chars = 24000           # 2000-80000
# max_tool_result_chars = 1500           # 200-4000
# target_note_chars = 4000               # 500-8000
# max_note_chars = 6000                  # 1000-12000
# extract_timeout_ms = 60000             # 5000-180000
# max_updates_per_session = 20           # 0-100 (0 = unlimited)
# compact_keep_recent_tokens = 12000     # 1000-60000
# compact_keep_recent_max_tokens = 20000 # 2000-120000
# min_keep_text_messages = 2             # 0-20
# max_uncovered_messages = 40            # 0-200

# File state cache (dedup repeated reads, staleness detection)
# [file_cache]
# max_entries = 100            # max cached file entries
# max_size_bytes = 26214400    # 25 MB total cache size
# enabled = true

# Session settings
[session]
enabled = true
directory = ".aionrs/sessions"  # relative to project root
max_sessions = 20                # auto-cleanup oldest

# Language servers (user-level config only; project [lsp.*] is ignored).
# Each entry starts the configured command directly (no shell) on first use;
# the server executable must be installed by the user and on PATH (or absolute).
# [lsp.typescript]
# command = "typescript-language-server"
# args = ["--stdio"]
# root = "."                    # optional, relative to the session workspace
# enable = true                 # optional, default true
#
# [lsp.rust]
# command = "rust-analyzer"
# args = []

# Sub-agent limits (user-level config only; project [subagent] is ignored)
# [subagent]
# max_parallel = 5               # concurrent sub-agents (1-16)
# max_turns = 200                # default model turns per sub-agent run (1-1000)
# max_output_tokens = 4096       # default output token limit per response (256-32768)
# max_total = 32                 # retained sub-agent entries per session, excluding closed (1-128)
# notify_parent = true           # notify the parent when a background sub-agent completes or fails
# notify_excerpt_chars = 1000    # max result/error excerpt chars per notice (0-4000; message capped at 4 KiB)
# notify_background_tasks = true # notify the conversation when a background command reaches a terminal state
# approval_channel = "inherit"   # sub-agent approvals: "inherit" (bubble to parent channel) or "auto_approve"
# approval_fallback = "auto_approve" # when no parent channel exists: "auto_approve" (CLI compatible) or "deny"

# hook system: run shell commands at lifecycle events
# Events: pre_tool_use, post_tool_use, post_tool_use_failure, stop,
#         session_start, user_prompt_submit, pre_compact, subagent_start,
#         subagent_stop, permission_request, turn_end, session_end
# [[hooks.post_tool_use]]
# name = "rustfmt"
# tool_match = ["Write", "Edit"]
# file_match = ["*.rs"]
# command = "rustfmt ${TOOL_INPUT_FILE_PATH}"

# [[hooks.post_tool_use]]
# name = "prettier"
# tool_match = ["Write", "Edit"]
# file_match = ["*.ts", "*.tsx"]
# command = "npx prettier --write ${TOOL_INPUT_FILE_PATH}"

# [[hooks.stop]]
# name = "final-lint"
# command = "cargo clippy --quiet 2>&1 | tail -5"

# [[hooks.session_start]]
# name = "env-info"
# matcher = "startup|resume"     # glob; | or , separates alternatives
# command = "echo \"session $SESSION_SOURCE ($SESSION_ID)\""

# [[hooks.user_prompt_submit]]
# name = "prompt-guard"
# command = "echo \"$USER_PROMPT\" | grep -qi secret && exit 1 || exit 0"

# [[hooks.permission_request]]
# name = "deny-dangerous"
# tool_match = ["ExecCommand"]
# command = "printf '%s' \"$TOOL_INPUT_COMMAND\" | grep -q 'rm -rf /' && exit 1 || exit 0"

# Logging configuration
# [logging]
# enabled = true                   # enable file logging (default: false)
# level = "info"                   # log level filter (default: "info")
# dir = "~/Library/Logs/aionrs"    # log directory (default: platform-specific)

# MCP (Model Context Protocol) servers
# [mcp.servers.filesystem]
# transport = "stdio"
# command = "npx"
# args = ["-y", "@modelcontextprotocol/server-filesystem", "/Users/me/project"]

# [mcp.servers.github]
# transport = "stdio"
# command = "npx"
# args = ["-y", "@modelcontextprotocol/server-github"]
# env = { GITHUB_TOKEN = "ghp_xxx" }
# startup_timeout_ms = 30000

# [mcp.servers.remote]
# transport = "sse"
# url = "http://localhost:3001/sse"

# [mcp.servers.api]
# transport = "streamable-http"
# url = "https://tools.example.com/mcp"
# headers = { Authorization = "Bearer xxx" }
"#;

#[cfg(test)]
#[path = "config_test.rs"]
mod config_test;
