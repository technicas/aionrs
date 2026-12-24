use std::sync::{Arc, RwLock, Weak};

use async_trait::async_trait;
use serde_json::{Value, json};

use aion_config::subagent::{SubagentConfig as SubagentSettings, SubagentLimits};
use aion_protocol::events::ToolCategory;
use aion_tools::{Tool, ToolExecutionOutput, truncate_utf8};
use aion_types::tool::{JsonSchema, ToolResult};

use crate::spawner::{AgentSpawner, SubAgentConfig};
use crate::subagent::SubagentManager;
use crate::subagent::agents::{AGENT_TYPE_FORK, AgentProfile, AgentRegistry};
use crate::subagent::fork::ForkSnapshot;

pub struct SpawnTool {
    spawner: Arc<AgentSpawner>,
    manager: Option<Arc<SubagentManager>>,
    limits: SubagentLimits,
    description: String,
    /// Parent engine's published fork snapshot slot (set by bootstrap). Held as
    /// a weak reference so the tool does not form a strong cycle with the
    /// snapshot's cloned tool registry; the engine keeps the only strong handle.
    fork_slot: Option<Weak<RwLock<Option<ForkSnapshot>>>>,
    /// True on the guard instance installed in a fork engine's tool registry:
    /// its definition stays identical to the parent's Spawn tool, but any call
    /// is rejected without touching the parent manager.
    restricted: bool,
}

impl SpawnTool {
    pub fn new(spawner: Arc<AgentSpawner>) -> Self {
        let limits = spawner.subagent_limits();
        Self {
            spawner,
            manager: None,
            limits,
            description: build_description(&limits),
            fork_slot: None,
            restricted: false,
        }
    }

    /// Attach the session sub-agent manager used by `run_in_background`.
    pub fn with_manager(mut self, manager: Arc<SubagentManager>) -> Self {
        self.manager = Some(manager);
        self
    }

    /// Attach the shared slot the parent engine publishes fork snapshots to.
    pub(crate) fn with_fork_slot(mut self, slot: Arc<RwLock<Option<ForkSnapshot>>>) -> Self {
        self.fork_slot = Some(Arc::downgrade(&slot));
        self
    }

    /// Build the restricted guard instance used inside forked sub-agents: same
    /// name, description and schema, but no manager, no fork slot, and every
    /// call is rejected.
    pub(crate) fn fork_restricted(mut self) -> Self {
        self.restricted = true;
        self
    }

    async fn execute_inner(&self, input: Value, parent_call_id: Option<&str>) -> ToolResult {
        if self.restricted {
            return ToolResult {
                content:
                    "Spawn is not available to forked sub-agents; complete the task directly and return your result."
                        .to_string(),
                is_error: true,
            };
        }
        let tasks = match parse_tasks(&input, &self.limits, self.spawner.agent_registry()) {
            Ok(tasks) => tasks,
            Err(e) => {
                return ToolResult {
                    content: e,
                    is_error: true,
                };
            }
        };

        if tasks.is_empty() {
            return ToolResult {
                content: "No tasks provided".to_string(),
                is_error: true,
            };
        }

        let run_in_background = match parse_run_in_background(&input) {
            Ok(value) => value,
            Err(e) => {
                return ToolResult {
                    content: e,
                    is_error: true,
                };
            }
        };

        // Forks inherit the parent engine state, so they can only run through
        // the background SubagentManager path with a published snapshot.
        let has_fork = tasks
            .iter()
            .any(|task| task.agent_type.as_deref() == Some(AGENT_TYPE_FORK));
        let explicit_foreground = matches!(input.get("run_in_background"), Some(Value::Bool(false)));
        let fork_context = if has_fork {
            if explicit_foreground {
                return ToolResult {
                    content: "fork sub-agents must run in the background (run_in_background=true)".to_string(),
                    is_error: true,
                };
            }
            if self.manager.is_none() {
                return ToolResult {
                    content: "Fork sub-agents require background support".to_string(),
                    is_error: true,
                };
            }
            let snapshot = self
                .fork_slot
                .as_ref()
                .and_then(Weak::upgrade)
                .and_then(|slot| slot.read().ok().and_then(|guard| guard.clone()));
            let Some(snapshot) = snapshot else {
                return ToolResult {
                    content: "fork is only available from a live parent context".to_string(),
                    is_error: true,
                };
            };
            Some(Arc::new(snapshot))
        } else {
            None
        };
        let run_in_background = run_in_background || has_fork;

        let running = self
            .manager
            .as_ref()
            .map(|manager| manager.running_count())
            .unwrap_or(0);
        let parallel_total = running + tasks.len();
        if parallel_total > self.limits.max_parallel {
            return ToolResult {
                content: format!(
                    "Too many sub-agents: {} (max {})",
                    parallel_total, self.limits.max_parallel
                ),
                is_error: true,
            };
        }

        if run_in_background {
            let Some(manager) = self.manager.as_ref() else {
                return ToolResult {
                    content: "Background sub-agents are not available in this runtime".to_string(),
                    is_error: true,
                };
            };
            return match manager.start_background_batch(tasks, parent_call_id.map(str::to_string), fork_context) {
                Ok(snapshots) => {
                    let lines: Vec<String> = snapshots
                        .iter()
                        .map(|snapshot| match &snapshot.agent_type {
                            Some(agent_type) => {
                                format!("Started subagent {} ({}) [{}]", snapshot.id, snapshot.name, agent_type)
                            }
                            None => format!("Started subagent {} ({})", snapshot.id, snapshot.name),
                        })
                        .collect();
                    ToolResult {
                        content: lines.join("\n"),
                        is_error: false,
                    }
                }
                Err(e) => ToolResult {
                    content: e,
                    is_error: true,
                },
            };
        }

        let agent_types: Vec<Option<String>> = tasks.iter().map(|task| task.agent_type.clone()).collect();
        let results = self.spawner.spawn_parallel(tasks).await;

        let output: Vec<String> = results
            .iter()
            .zip(agent_types)
            .map(|(r, agent_type)| {
                let status = if r.is_error { "ERROR" } else { "OK" };
                let header = match agent_type {
                    Some(agent_type) => format!("## {} [{}] [{}]", r.name, agent_type, status),
                    None => format!("## {} [{}]", r.name, status),
                };
                format!(
                    "{header}\n{}\n[turns: {} | tokens: {} in / {} out]",
                    r.text, r.turns, r.usage.input_tokens, r.usage.output_tokens
                )
            })
            .collect();

        let all_error = results.iter().all(|r| r.is_error);

        ToolResult {
            content: output.join("\n\n---\n\n"),
            is_error: all_error,
        }
    }
}

fn build_description(limits: &SubagentLimits) -> String {
    format!(
        "Spawn one or more sub-agents to handle tasks in parallel. \
         Each sub-agent starts with a fresh conversation context and its own tool access.\n\n\
         - Maximum {} sub-agents per call.\n\
         - Each sub-agent runs up to {} model turns with a {} token output limit \
         (override per task with max_turns / max_output_tokens).\n\
         - Optional subagent_type (alias: agent), per task or as a top-level default: \
         \"explore\" for read-only investigation (Read/Grep/Glob), \"verifier\" for read-only \
         independent verification, \"general\" (default) for a general-purpose worker, \
         \"fork\" for a background sub-agent that inherits the parent conversation context, \
         rendered system prompt, tools and model (always runs in the background and cannot \
         spawn or manage other sub-agents or background tasks; use it when the sub-task needs \
         the existing conversation context, and prefer a fresh self-contained briefing when it \
         does not), or a configured agent name. An unknown type fails the whole call without \
         starting any sub-agent.\n\
         - Every prompt must be a self-contained briefing: the goal, relevant file paths and \
         line references, constraints, and the expected output. Understand the problem and \
         decide the approach yourself first — do not delegate the thinking.\n\
         - Use for independent, parallelizable tasks (e.g., searching different modules, \
         running separate analyses).\n\
         - Do NOT use for tasks that need shared state or sequential coordination.\n\
         - Run in the foreground (default) when you need the result to continue. Set \
         run_in_background=true only when you have independent work to do while the sub-agent \
         runs. Background sub-agents notify the parent automatically when they complete or \
         fail; do not poll, sleep, read their output, or invent a result — wait for the \
         notice, or read/wait with TaskOutput (task_id, wait_ms) or WaitAgent.\n\
         - Manage background tasks with TaskOutput (read/wait) and TaskStop (interrupt; pass \
         permanent=true to close and release the slot). ListAgents, SendMessage, WaitAgent, \
         InterruptAgent, ResumeAgent, and CloseAgent remain available. Reading a result \
         synchronously suppresses the duplicate notice.\n\
         - When new work overlaps with an existing sub-agent's context, continue it with \
         SendMessage or ResumeAgent instead of spawning a fresh sub-agent.\n\
         - Sub-agents return evidence and summaries; read, check, and synthesize their \
         results yourself before reporting.",
        limits.max_parallel, limits.max_turns, limits.max_output_tokens
    )
}

#[async_trait]
impl Tool for SpawnTool {
    fn name(&self) -> &str {
        "Spawn"
    }

    fn description(&self) -> &str {
        &self.description
    }

    fn input_schema(&self) -> JsonSchema {
        let max_turns = self.limits.max_turns;
        let min_output_tokens = SubagentSettings::MIN_MAX_OUTPUT_TOKENS;
        let max_output_tokens = self.limits.max_output_tokens;
        json!({
            "type": "object",
            "properties": {
                "tasks": {
                    "type": "array",
                    "description": "List of tasks for sub-agents to execute in parallel",
                    "items": {
                        "type": "object",
                        "properties": {
                            "name": {
                                "type": "string",
                                "description": "Short descriptive name for the task"
                            },
                            "prompt": {
                                "type": "string",
                                "description": "Self-contained briefing for the sub-agent: goal, relevant file paths and line references, constraints, and expected output"
                            },
                            "max_turns": {
                                "type": "integer",
                                "minimum": 1,
                                "maximum": max_turns,
                                "description": "Optional max model turns for this task"
                            },
                            "max_output_tokens": {
                                "type": "integer",
                                "minimum": min_output_tokens,
                                "maximum": max_output_tokens,
                                "description": "Optional output token limit for this task"
                            },
                            "subagent_type": {
                                "type": "string",
                                "description": "Optional sub-agent type: 'explore' (read-only investigation: Read/Grep/Glob), 'verifier' (read-only verification), 'general' (default general-purpose worker), 'fork' (inherits parent context/prompt/tools/model; always background, no nested spawning), or a configured agent name. Per-task value overrides the top-level value."
                            },
                            "agent": {
                                "type": "string",
                                "description": "Alias for subagent_type."
                            }
                        },
                        "required": ["name", "prompt"]
                    }
                },
                "subagent_type": {
                    "type": "string",
                    "description": "Default sub-agent type for tasks that do not set their own: 'explore', 'verifier', 'general', 'fork', or a configured agent name."
                },
                "agent": {
                    "type": "string",
                    "description": "Alias for subagent_type."
                },
                "run_in_background": {
                    "type": "boolean",
                    "description": "Start sub-agents in the background and return their ids immediately (default false)"
                }
            },
            "required": ["tasks"]
        })
    }

    fn is_concurrency_safe(&self, _input: &Value) -> bool {
        false // manages its own concurrency
    }

    fn is_deferred(&self) -> bool {
        true
    }

    async fn execute(&self, input: Value) -> ToolResult {
        self.execute_inner(input, None).await
    }

    async fn execute_with_call_id(&self, input: Value, call_id: &str) -> ToolExecutionOutput {
        self.execute_inner(input, Some(call_id)).await.into()
    }

    fn category(&self) -> ToolCategory {
        ToolCategory::Exec
    }

    fn describe(&self, input: &Value) -> String {
        let task = input
            .get("tasks")
            .and_then(|value| value.as_array())
            .and_then(|tasks| tasks.first())
            .and_then(|task| task.get("name"))
            .and_then(|value| value.as_str())
            .or_else(|| input.get("task").and_then(|value| value.as_str()))
            .unwrap_or("sub-agent");
        format!("Spawn: {}", truncate_utf8(task, 80))
    }
}

fn parse_tasks(input: &Value, limits: &SubagentLimits, agents: &AgentRegistry) -> Result<Vec<SubAgentConfig>, String> {
    let tasks_arr = input["tasks"].as_array().ok_or("Missing or invalid 'tasks' array")?;
    let top_type = select_type_name(input)?;

    let mut configs = Vec::new();
    for task in tasks_arr {
        let name = task["name"]
            .as_str()
            .ok_or("Each task must have a 'name' string")?
            .to_string();
        let prompt = task["prompt"]
            .as_str()
            .ok_or("Each task must have a 'prompt' string")?
            .to_string();
        let task_type = select_type_name(task)?;
        let profile = agents.resolve_selection(task_type.or(top_type))?;
        let agent_type = profile.map(|profile| profile.name.clone());
        let max_turns = parse_task_max_turns(task, limits, profile)?;
        let max_tokens = parse_task_max_output_tokens(task, limits, profile)?;

        configs.push(SubAgentConfig {
            name,
            prompt,
            max_turns,
            max_tokens,
            system_prompt: None,
            agent_type,
        });
    }

    Ok(configs)
}

fn parse_type_field<'a>(value: &'a Value, key: &str) -> Result<Option<&'a str>, String> {
    match value.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(text)) => {
            let trimmed = text.trim();
            if trimmed.is_empty() {
                Ok(None)
            } else {
                Ok(Some(trimmed))
            }
        }
        Some(_) => Err(format!("'{key}' must be a string")),
    }
}

/// Read `subagent_type` and its `agent` alias at one level, rejecting a
/// disagreement and treating an empty string as unspecified.
fn select_type_name(value: &Value) -> Result<Option<&str>, String> {
    let primary = parse_type_field(value, "subagent_type")?;
    let alias = parse_type_field(value, "agent")?;
    match (primary, alias) {
        (Some(primary), Some(alias)) => {
            if !primary.eq_ignore_ascii_case(alias) {
                return Err("'subagent_type' and 'agent' disagree".to_string());
            }
            Ok(Some(primary))
        }
        (Some(primary), None) => Ok(Some(primary)),
        (None, Some(alias)) => Ok(Some(alias)),
        (None, None) => Ok(None),
    }
}

fn parse_task_max_turns(
    task: &Value,
    limits: &SubagentLimits,
    profile: Option<&AgentProfile>,
) -> Result<usize, String> {
    match task.get("max_turns") {
        None | Some(Value::Null) => Ok(profile
            .map(|profile| profile.default_max_turns(limits))
            .unwrap_or(limits.max_turns)),
        Some(value) => match value.as_u64() {
            Some(turns) if (1..=limits.max_turns as u64).contains(&turns) => Ok(turns as usize),
            _ => Err(format!(
                "Task 'max_turns' must be an integer between 1 and {}",
                limits.max_turns
            )),
        },
    }
}

fn parse_task_max_output_tokens(
    task: &Value,
    limits: &SubagentLimits,
    profile: Option<&AgentProfile>,
) -> Result<u32, String> {
    let min = SubagentSettings::MIN_MAX_OUTPUT_TOKENS;
    match task.get("max_output_tokens") {
        None | Some(Value::Null) => Ok(profile
            .map(|profile| profile.default_max_output_tokens(limits))
            .unwrap_or(limits.max_output_tokens)),
        Some(value) => match value.as_u64() {
            Some(tokens) if (u64::from(min)..=u64::from(limits.max_output_tokens)).contains(&tokens) => {
                Ok(tokens as u32)
            }
            _ => Err(format!(
                "Task 'max_output_tokens' must be an integer between {} and {}",
                min, limits.max_output_tokens
            )),
        },
    }
}

fn parse_run_in_background(input: &Value) -> Result<bool, String> {
    match input.get("run_in_background") {
        None | Some(Value::Null) => Ok(false),
        Some(Value::Bool(value)) => Ok(*value),
        Some(_) => Err("'run_in_background' must be a boolean".to_string()),
    }
}

#[cfg(test)]
#[path = "spawn_tool_test.rs"]
mod spawn_tool_test;
