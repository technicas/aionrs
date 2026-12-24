use std::collections::HashMap;
use std::path::Path;

use aion_config::shell::{ResolvedShell, default_shell, render_shell_prompt};
use aion_memory::prompt::build_memory_prompt_minimal;
use aion_skills::prompt::format_skills_within_budget;
use aion_skills::types::SkillMetadata;
use aion_types::message::{ContentBlock, Message, Role};

use crate::agents_md;
use crate::plan::prompt as plan_prompt;
use crate::tool_policy::ToolPolicy;

/// Session-scoped cache for system prompt sections.
///
/// Each section (intro, tool guidance, AGENTS.md, memory, skills) is cached
/// independently. The `joined` field holds the pre-joined full prompt string
/// and is invalidated whenever any section changes.
pub struct SystemPromptCache {
    /// Cached section strings, keyed by section name.
    pub(crate) sections: HashMap<&'static str, String>,
    /// Pre-joined full prompt. Invalidated on any section change.
    pub(crate) joined: Option<String>,
    /// Track last plan_mode_active value to detect changes.
    pub(crate) last_plan_mode: bool,
    /// Track last toon_enabled value to detect changes.
    pub(crate) last_toon_enabled: bool,
    /// Track shell prompt text to invalidate intro when shell resolution changes.
    pub(crate) last_shell_prompt: Option<String>,
    /// Track runtime tool authorization to keep guidance and skill reminders aligned.
    pub(crate) last_tool_policy: ToolPolicy,
    /// Track whether the host opted out of the aionrs skills reminder section.
    pub(crate) last_skills_prompt: bool,
}

impl SystemPromptCache {
    pub fn new() -> Self {
        Self {
            sections: HashMap::new(),
            joined: None,
            last_plan_mode: false,
            last_toon_enabled: false,
            last_shell_prompt: None,
            last_tool_policy: ToolPolicy::default(),
            last_skills_prompt: true,
        }
    }

    /// Invalidate a specific section by name.
    pub fn invalidate(&mut self, section: &str) {
        self.sections.remove(section);
        self.joined = None;
    }

    /// Invalidate all cached sections (e.g., on /compact).
    pub fn invalidate_all(&mut self) {
        self.sections.clear();
        self.joined = None;
    }
}

impl Default for SystemPromptCache {
    fn default() -> Self {
        Self::new()
    }
}

/// Return the tool-usage guidance section for the system prompt.
///
/// For unrestricted or deny-only agents this includes the full cross-tool
/// guidance: `Deny` excludes named tools but leaves the rest of the tool
/// surface intact. For allow-list agents it only names tools authorized by the
/// runtime policy.
fn tool_usage_guidance(tool_policy: &ToolPolicy) -> String {
    if matches!(tool_policy, ToolPolicy::Unrestricted | ToolPolicy::Deny(_)) {
        return "\
# Using your tools
 - Do NOT use ExecCommand when a dedicated tool is available. Using dedicated tools \
allows the user to better understand and review your work:
   - File search: Glob (not find or ls)
   - Content search: Grep (not grep or rg)
   - Read files: Read (not cat, head, or tail)
   - Edit files: Edit (not sed or awk)
   - Write files: Write (not echo redirection or cat with heredoc)
 - You can call multiple tools in a single response. If there are no \
dependencies between them, make all independent calls in parallel. \
However, if one call depends on a previous result, run them sequentially.
 - Prefer Edit over Write for modifying existing files — Edit sends only \
the diff, which is easier to review.
 - Always Read a file before editing it.
 - Some tools are deferred — only their names are visible. Before calling \
a deferred tool, use ToolSearch to load its full schema first."
            .to_string();
    }

    let mut guidance = vec!["# Using your tools".to_string()];
    let dedicated_tools = [
        ("Glob", "File search: Glob"),
        ("Grep", "Content search: Grep"),
        ("Read", "Read files: Read"),
        ("Edit", "Edit files: Edit"),
        ("Write", "Write files: Write"),
    ]
    .into_iter()
    .filter_map(|(name, text)| tool_policy.allows(name).then_some(text))
    .collect::<Vec<_>>();

    if !dedicated_tools.is_empty() {
        guidance.push(" - Use the available dedicated workspace tools when they fit the task:".to_string());
        guidance.extend(dedicated_tools.into_iter().map(|tool| format!("   - {tool}")));
    }

    guidance.push(
        " - You can call multiple tools in a single response. If there are no dependencies between them, make all independent calls in parallel. However, if one call depends on a previous result, run them sequentially."
            .to_string(),
    );

    if tool_policy.allows("Edit") && tool_policy.allows("Write") {
        guidance.push(
            " - Prefer Edit over Write for modifying existing files — Edit sends only the diff, which is easier to review."
                .to_string(),
        );
    }
    if tool_policy.allows("Read") && tool_policy.allows("Edit") {
        guidance.push(" - Always Read a file before editing it.".to_string());
    }
    if tool_policy.allows("ToolSearch") {
        guidance.push(
            " - Some tools are deferred — only their names are visible. Before calling a deferred tool, use ToolSearch to load its full schema first."
                .to_string(),
        );
    }

    guidance.join("\n")
}

/// Return the solo task board guidance section when all three board tools are
/// authorized. Omitted for restricted policies that hide any of them.
fn task_board_guidance(tool_policy: &ToolPolicy) -> String {
    if !(tool_policy.allows("TaskCreate") && tool_policy.allows("TaskUpdate") && tool_policy.allows("TaskList")) {
        return String::new();
    }
    "\
# Task board
 - For multi-step or non-trivial work (several files, dependencies, or parallel steps), track \
progress with TaskCreate, TaskUpdate, and TaskList so the user can see what is planned and what \
remains. Skip the board for a single small change, a pure question, or a one-off lookup.
 - Mark a task in_progress when you start it (prefer one at a time) and completed only when the \
work is actually finished and checked. If a check fails or only part of the work is done, leave it \
in_progress; use deleted for work you abandon.
 - Record dependencies with blocked_by using ids that already exist. owner is an optional free \
label (for example main or a sub-agent name).
 - The board is only a progress list for this session: it does not edit files, run commands, or \
replace the real work and verification. Do not keep both TodoWrite and the task board for the same \
list; prefer the task board for multi-step work.
 - This board is private to the solo session. In a team conversation use the shared \
team_task_create, team_task_update, and team_task_list tools instead, and do not maintain both."
        .to_string()
}

/// Sentence pointing at the right background task tools for the current policy.
fn background_task_tools_hint(tool_policy: &ToolPolicy) -> &'static str {
    match (tool_policy.allows("TaskOutput"), tool_policy.allows("TaskStop")) {
        (true, true) => {
            "To read, wait for, or stop a background task, use TaskOutput (task_id, wait_ms) or TaskStop (task_id)."
        }
        (true, false) => "To read or wait for a background task, use TaskOutput (task_id, wait_ms).",
        (false, true) => "To stop a background task, use TaskStop (task_id).",
        (false, false) => {
            "To read, wait for, or stop a background task, use the legacy tools (BashOutput, WaitAgent, \
KillShell, InterruptAgent, CloseAgent)."
        }
    }
}

/// Return guidance for long-running commands: auto-background, the sleep
/// guard and `Monitor`. Omitted when the policy exposes none of the related
/// tools; `Monitor` is only named when the runtime policy allows it.
fn background_command_guidance(tool_policy: &ToolPolicy) -> String {
    let has_exec = tool_policy.allows("ExecCommand");
    let has_task_output = tool_policy.allows("TaskOutput");
    let has_bash_output = tool_policy.allows("BashOutput");
    let has_monitor = tool_policy.allows("Monitor");
    if !(has_exec || has_task_output || has_bash_output || has_monitor) {
        return String::new();
    }
    let mut lines = vec!["# Background commands".to_string()];
    if has_exec {
        lines.push(
            " - Prefer ExecCommand with run_in_background=true for long-running commands (builds, tests, dev \
servers): it returns a task ID immediately and notifies you automatically when it finishes."
                .to_string(),
        );
        lines.push(
            " - A foreground ExecCommand without an explicit timeout is moved to the background automatically \
after a short grace period; an explicit timeout is enforced strictly and is never promoted."
                .to_string(),
        );
        lines.push(
            " - Do not wait with sleep, Start-Sleep, or `timeout /t` in the foreground: long foreground sleeps \
are rejected with guidance. Use run_in_background=true for long work and keep only short delays in the \
foreground."
                .to_string(),
        );
    }
    let mut waiters: Vec<&str> = Vec::new();
    if has_task_output {
        waiters.push("TaskOutput (task_id, wait_ms)");
    } else if has_bash_output {
        waiters.push("BashOutput (bash_id, wait)");
    }
    if has_monitor {
        waiters.push(
            "Monitor (task_id, until, lines, timeout_ms) to wait for a line matching a pattern or a batch of new lines",
        );
    }
    if !waiters.is_empty() {
        lines.push(format!(
            " - Wait for background output with {}; do not poll or sleep in a loop.",
            waiters.join(" or ")
        ));
    }
    lines.join("\n")
}

/// Return the delegation guidance section when sub-agents can be spawned.
///
/// The section is omitted for policies that hide `Spawn` (for example
/// read-only teammate tool sets), so restricted prompts keep only relevant
/// instructions.
fn delegation_guidance(tool_policy: &ToolPolicy) -> String {
    if !tool_policy.allows("Spawn") {
        return String::new();
    }
    format!(
        "\
# Delegating to sub-agents
 - Understand the problem and make the key decisions yourself before delegating. \
Never hand over the thinking: every prompt must be a self-contained briefing with the \
goal, relevant file paths and line references, constraints, and the expected output.
 - Delegate only work that is independent and parallelizable. Keep tasks that need \
shared state, sequential edits, or your own conversation context.
 - Run a sub-agent in the foreground when you need its result to continue. Use \
run_in_background only when you have independent work to do meanwhile.
 - Do not poll, sleep, read a background sub-agent's output, or invent its result. \
Wait for the automatic completion notice or call WaitAgent.
 - Background commands and background sub-agents notify you automatically when they finish. \
{hint}
 - Choose a sub-agent type with subagent_type: \"explore\" for read-only investigation \
(Read/Grep/Glob only), \"verifier\" for independent read-only verification, or omit it / use \
\"general\" for general implementation work that needs write or command tools.
 - Use subagent_type \"fork\" for a background sub-agent that inherits this conversation's \
context, rendered system prompt, tools, and model. A fork always runs in the background and \
cannot spawn or manage other sub-agents or background tasks; choose a fresh self-contained \
briefing (explore/verifier/general) or \"fork\" only when the sub-task genuinely needs the \
existing conversation context.
 - When new work overlaps with an existing sub-agent's context, continue that agent \
with SendMessage or ResumeAgent instead of spawning a fresh one.
 - Treat sub-agent replies as evidence and summaries. Read, check, and synthesize \
them yourself before reporting.",
        hint = background_task_tools_hint(tool_policy)
    )
}

/// Return the verification gate section for agents that can change files or run commands.
fn verification_guidance(tool_policy: &ToolPolicy) -> String {
    let can_modify = tool_policy.allows("Edit") || tool_policy.allows("Write") || tool_policy.allows("ExecCommand");
    if !can_modify {
        return String::new();
    }
    "\
# Verifying your work
 - A non-trivial change — three or more files, a public API or protocol, configuration or \
infrastructure, or a data migration — needs an independent verification pass before you \
report completion. Spawn a fresh sub-agent with a focused verification prompt \
(prefer subagent_type: \"verifier\" for read-only checks; if tests must actually run, run the \
command yourself or use an agent allowed to execute commands and pass the output along), or run \
explicit independent checks; your own review alone does not count as verification.
 - Record the exact commands you ran and what they reported. Do not call work verified \
without the command output behind it.
 - If a check fails, fix the problem and re-run the check. Never report completion while a \
known check is failing.
 - Verification should inspect the actual diff and behavior, not just restate the plan.
 - Trivial single-file edits and read-only queries are exempt."
        .to_string()
}

/// Build the system prompt from config and environment.
///
/// Sections are assembled in this order:
/// 1. Base intro (role, model identity, working directory, date)
/// 2. Tool usage guidance (dedicated tools, parallel calls, etc.)
/// 3. Task board guidance (when the solo task board tools are available)
/// 4. Delegation guidance (when Spawn is available)
/// 5. Verification guidance (when file-writing or command tools are available)
/// 6. Custom prompt (user config)
/// 7. AGENTS.md (project instructions)
/// 8. Memory system prompt (behavioral instructions + MEMORY.md content)
/// 9. TOON format instructions (when enabled)
/// 10. Plan mode instructions (when active)
/// 11. Skills reminder (available skills listing)
///
/// Session-permanent sections (intro, tool guidance, custom prompt, AGENTS.md)
/// are cached in `cache.sections` and reused across calls. The `joined` field
/// caches the final concatenated result; it is returned on subsequent calls
/// unless a dynamic input such as plan mode or tool policy has changed.
#[allow(clippy::too_many_arguments)]
pub fn build_system_prompt(
    cache: &mut SystemPromptCache,
    custom_prompt: Option<&str>,
    cwd: &str,
    model: &str,
    skills: &[SkillMetadata],
    context_window_tokens: Option<usize>,
    memory_dir: Option<&Path>,
    plan_mode_active: bool,
    toon_enabled: bool,
) -> String {
    let shell = default_shell();
    build_system_prompt_with_shell(
        cache,
        custom_prompt,
        cwd,
        model,
        &shell,
        skills,
        context_window_tokens,
        memory_dir,
        plan_mode_active,
        toon_enabled,
    )
}

/// Build the system prompt with an already-resolved shell.
#[allow(clippy::too_many_arguments)]
pub fn build_system_prompt_with_shell(
    cache: &mut SystemPromptCache,
    custom_prompt: Option<&str>,
    cwd: &str,
    model: &str,
    shell: &ResolvedShell,
    skills: &[SkillMetadata],
    context_window_tokens: Option<usize>,
    memory_dir: Option<&Path>,
    plan_mode_active: bool,
    toon_enabled: bool,
) -> String {
    build_system_prompt_with_shell_and_tool_policy(
        cache,
        custom_prompt,
        cwd,
        model,
        shell,
        skills,
        context_window_tokens,
        memory_dir,
        plan_mode_active,
        toon_enabled,
        &ToolPolicy::Unrestricted,
        true,
    )
}

/// Build the system prompt while keeping tool guidance consistent with the
/// runtime authorization policy.
///
/// When `include_skills` is false the aionrs available-skills reminder section
/// is omitted (the host owns the skill index); `tool_policy` still controls
/// whether the `Skill` tool itself is advertised.
#[allow(clippy::too_many_arguments)]
pub(crate) fn build_system_prompt_with_shell_and_tool_policy(
    cache: &mut SystemPromptCache,
    custom_prompt: Option<&str>,
    cwd: &str,
    model: &str,
    shell: &ResolvedShell,
    skills: &[SkillMetadata],
    context_window_tokens: Option<usize>,
    memory_dir: Option<&Path>,
    plan_mode_active: bool,
    toon_enabled: bool,
    tool_policy: &ToolPolicy,
    include_skills: bool,
) -> String {
    if cache.last_tool_policy != *tool_policy {
        cache.invalidate("tool_guidance");
        cache.invalidate("background_exec");
        cache.invalidate("task_board");
        cache.invalidate("delegation");
        cache.invalidate("verification");
        cache.invalidate("skills");
        cache.last_tool_policy = tool_policy.clone();
    }
    if cache.last_skills_prompt != include_skills {
        cache.invalidate("skills");
        cache.last_skills_prompt = include_skills;
    }

    let shell_prompt = render_shell_prompt(shell);
    if cache.last_shell_prompt.as_deref() != Some(shell_prompt.as_str()) {
        cache.invalidate("intro");
        cache.last_shell_prompt = Some(shell_prompt.clone());
    }

    // Fast path: return cached joined result if nothing changed
    if let Some(ref joined) = cache.joined
        && cache.last_plan_mode == plan_mode_active
        && cache.last_toon_enabled == toon_enabled
    {
        return joined.clone();
    }

    let mut parts = Vec::new();

    // Section: intro (session permanent)
    let intro = cache.sections.entry("intro").or_insert_with(|| {
        format!(
            "You are an AI assistant that can use tools to help with tasks.\n\
             You are powered by the model {model}.\n\
             Working directory: {cwd}\n\
             Current date: {}\n\
             Operating system: {}\n\
             Architecture: {}\n\
             {}",
            chrono::Local::now().format("%Y-%m-%d"),
            std::env::consts::OS,
            std::env::consts::ARCH,
            shell_prompt
        )
    });
    parts.push(intro.clone());

    // Section: tool guidance (session permanent)
    let guidance = cache
        .sections
        .entry("tool_guidance")
        .or_insert_with(|| tool_usage_guidance(tool_policy));
    parts.push(guidance.clone());

    // Section: background command guidance (cached, tool-policy scoped)
    let background_exec = cache
        .sections
        .entry("background_exec")
        .or_insert_with(|| background_command_guidance(tool_policy));
    if !background_exec.is_empty() {
        parts.push(background_exec.clone());
    }

    // Section: task board guidance (cached, tool-policy scoped)
    let task_board = cache
        .sections
        .entry("task_board")
        .or_insert_with(|| task_board_guidance(tool_policy));
    if !task_board.is_empty() {
        parts.push(task_board.clone());
    }

    // Section: delegation guidance (cached, tool-policy scoped)
    let delegation = cache
        .sections
        .entry("delegation")
        .or_insert_with(|| delegation_guidance(tool_policy));
    if !delegation.is_empty() {
        parts.push(delegation.clone());
    }

    // Section: verification guidance (cached, tool-policy scoped)
    let verification = cache
        .sections
        .entry("verification")
        .or_insert_with(|| verification_guidance(tool_policy));
    if !verification.is_empty() {
        parts.push(verification.clone());
    }

    // Section: custom prompt (session permanent)
    if let Some(custom) = custom_prompt {
        let custom_cached = cache.sections.entry("custom").or_insert_with(|| custom.to_string());
        parts.push(custom_cached.clone());
    }

    // Section: AGENTS.md (session permanent, hierarchical)
    let agents_section = cache.sections.entry("agents_md").or_insert_with(|| {
        let files = agents_md::collect_agents_md(cwd);
        agents_md::format_agents_md_section(&files)
    });
    if !agents_section.is_empty() {
        parts.push(agents_section.clone());
    }

    // Section: memory (cached, event-invalidated)
    // Uses the minimal prompt to save ~2,500 tokens — omits full type taxonomy
    // and examples. The full instructions are available via build_memory_prompt().
    if let Some(dir) = memory_dir {
        let memory_section = cache
            .sections
            .entry("memory")
            .or_insert_with(|| build_memory_prompt_minimal(dir));
        if !memory_section.is_empty() {
            parts.push(memory_section.clone());
        }
    }

    // Section: TOON format instructions (session permanent once enabled)
    if toon_enabled {
        let toon_section = cache
            .sections
            .entry("toon")
            .or_insert_with(|| aion_compact::toon_format_instructions().to_string());
        parts.push(toon_section.clone());
    }

    // Section: plan mode (NOT cached — rebuilt every call when active)
    if plan_mode_active {
        parts.push(plan_prompt::plan_mode_instructions().to_string());
    }

    // Section: skills (cached, event-invalidated)
    let visible_skills: Vec<SkillMetadata> = if include_skills && tool_policy.allows("Skill") {
        skills.iter().filter(|s| !s.disable_model_invocation).cloned().collect()
    } else {
        Vec::new()
    };

    if !visible_skills.is_empty() {
        let skills_section = cache.sections.entry("skills").or_insert_with(|| {
            let listing = format_skills_within_budget(&visible_skills, context_window_tokens);
            if listing.is_empty() {
                String::new()
            } else {
                format!(
                    "<system-reminder>\nThe following skills are available for use with the Skill tool:\n\n{listing}\n</system-reminder>"
                )
            }
        });
        if !skills_section.is_empty() {
            parts.push(skills_section.clone());
        }
    }

    let joined = parts.join("\n\n");
    cache.joined = Some(joined.clone());
    cache.last_plan_mode = plan_mode_active;
    cache.last_toon_enabled = toon_enabled;
    joined
}

/// Compact old messages to reduce context size.
/// Keeps first message (user input) and last `keep_tail` messages,
/// replaces middle with a summary.
pub fn compact_messages(messages: &mut Vec<Message>, keep_tail: usize) {
    let min_messages = keep_tail + 2; // first + summary + tail
    if messages.len() <= min_messages {
        return;
    }

    let tail_start = messages.len() - keep_tail;
    let summarized_count = tail_start - 1;

    let summary_text = format!(
        "[Previous conversation summary: {} messages exchanged, \
         including tool calls and results. Key context preserved in recent messages.]",
        summarized_count
    );

    let summary_msg = Message::new(Role::User, vec![ContentBlock::Text { text: summary_text }]);

    let tail: Vec<Message> = messages.drain(tail_start..).collect();
    messages.truncate(1); // keep first message
    messages.push(summary_msg);
    messages.extend(tail);
}

#[cfg(test)]
#[path = "context_test.rs"]
mod context_test;
