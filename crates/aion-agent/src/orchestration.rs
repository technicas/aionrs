use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};

use crate::confirm::{ConfirmResult, ToolConfirmer};
use crate::plan::approval::{PlanSubmitContext, normalize_feedback, resolve_plan};
use crate::plan::tools::EXIT_PLAN_MODE_TOOL_NAME;
use aion_config::hooks::{HookContext, HookEngine, HookEvent, HookOutcome, hook_stdout_injection};
use aion_protocol::events::{OutputType, ProtocolEvent, ToolCategory, ToolInfo, ToolStatus};
use aion_protocol::writer::ProtocolEmitter;
use aion_protocol::{
    AskOutcome, PlanApprovalManager, PlanDecision, QuestionManager, ToolApprovalManager, ToolApprovalResult,
};
use aion_types::message::ContentBlock;
use aion_types::skill_types::{ContextModifier, PlanModeTransition};
use aion_types::tool::ToolResult;

use aion_tools::CancelWait;
use aion_tools::ask_user_question::{ASK_USER_QUESTION_TOOL_NAME, validate_questions};
use aion_tools::registry::ToolRegistry;
use aion_tools::task_board::{TASK_CREATE_TOOL_NAME, TASK_UPDATE_TOOL_NAME};

use crate::engine::log_hook_outcome;

/// The combined output of a tool execution batch: protocol content blocks
/// paired with per-call context modifiers (None for non-skill tools).
pub struct ToolCallOutcome {
    pub results: Vec<ContentBlock>,
    pub modifiers: Vec<Option<ContextModifier>>,
    pub follow_up_blocks: Vec<ContentBlock>,
    /// Call ids for ExitPlanMode submissions that emitted `PlanSubmitted`
    /// (their ordinary tool_call/tool_result output is suppressed).
    pub plan_submitted_ids: Vec<String>,
}

impl std::ops::Deref for ToolCallOutcome {
    type Target = Vec<ContentBlock>;
    fn deref(&self) -> &Self::Target {
        &self.results
    }
}

impl std::ops::DerefMut for ToolCallOutcome {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.results
    }
}

/// Partition tool calls and execute them with optional confirmation and hooks
pub async fn execute_tool_calls(
    registry: &ToolRegistry,
    tool_calls: &[ContentBlock],
    confirmer: &Arc<Mutex<ToolConfirmer>>,
    hooks: Option<&mut HookEngine>,
    compaction_level: aion_compact::CompactLevel,
    toon_enabled: bool,
) -> Result<ToolCallOutcome, ExecutionControl> {
    execute_tool_calls_with_cancel(
        registry,
        tool_calls,
        confirmer,
        hooks,
        compaction_level,
        toon_enabled,
        None,
    )
    .await
}

/// Like [`execute_tool_calls`], but forwards an optional cooperative
/// cancellation view so waiting tools can stop early.
pub async fn execute_tool_calls_with_cancel(
    registry: &ToolRegistry,
    tool_calls: &[ContentBlock],
    confirmer: &Arc<Mutex<ToolConfirmer>>,
    mut hooks: Option<&mut HookEngine>,
    compaction_level: aion_compact::CompactLevel,
    toon_enabled: bool,
    cancel: Option<&dyn CancelWait>,
) -> Result<ToolCallOutcome, ExecutionControl> {
    let mut results = Vec::new();
    let mut modifiers = Vec::new();
    let mut follow_up_blocks = Vec::new();

    for batch in partition(registry, tool_calls) {
        if batch.is_concurrent {
            // For concurrent batch, confirm all first, then execute approved ones.
            // Concurrent tools are never SkillTool (is_concurrency_safe=false for Skill),
            // so no skill hooks merging is needed here.
            let mut approved = Vec::new();
            let hooks_shared: Option<&HookEngine> = hooks.as_deref();
            for call in &batch.calls {
                match confirm_call(registry, confirmer, call, hooks_shared).await? {
                    Some(denied) => {
                        results.push(denied);
                        modifiers.push(None);
                    }
                    None => approved.push(call),
                }
            }
            let futures: Vec<_> = approved
                .iter()
                .map(|call| {
                    execute_single_with_cancel(registry, call, hooks_shared, compaction_level, toon_enabled, cancel)
                })
                .collect();
            let batch_results = futures::future::join_all(futures).await;
            for (block, modifier, blocks) in batch_results {
                results.push(block);
                modifiers.push(modifier);
                follow_up_blocks.extend(blocks);
            }
        } else {
            for call in &batch.calls {
                match confirm_call(registry, confirmer, call, hooks.as_deref()).await? {
                    Some(denied) => {
                        results.push(denied);
                        modifiers.push(None);
                    }
                    None => {
                        // Reborrow as shared for execute_single, then reclaim mut for merge.
                        let block;
                        let modifier;
                        let blocks;
                        {
                            let hooks_shared: Option<&HookEngine> = hooks.as_deref();
                            (block, modifier, blocks) = execute_single_with_cancel(
                                registry,
                                call,
                                hooks_shared,
                                compaction_level,
                                toon_enabled,
                                cancel,
                            )
                            .await;
                        }
                        // Merge skill hooks after a successful sequential execution.
                        if !block_is_error(&block) {
                            maybe_merge_skill_hooks(registry, call, hooks.as_deref_mut());
                        }
                        results.push(block);
                        modifiers.push(modifier);
                        follow_up_blocks.extend(blocks);
                    }
                }
            }
        }
    }

    Ok(ToolCallOutcome {
        results,
        modifiers,
        follow_up_blocks,
        plan_submitted_ids: Vec::new(),
    })
}

/// Signal that the user wants to abort
#[derive(Debug)]
pub enum ExecutionControl {
    Quit,
}

/// Confirm a single tool call. Returns Ok(Some(result)) if denied, Ok(None) if approved, Err if quit.
///
/// When the confirmer would actually prompt the user, `permission_request`
/// hooks run first. They can only deny (non-zero exit, timeout or execution
/// failure all fail closed); they can never auto-approve.
async fn confirm_call(
    registry: &ToolRegistry,
    confirmer: &Arc<Mutex<ToolConfirmer>>,
    call: &ContentBlock,
    hooks: Option<&HookEngine>,
) -> Result<Option<ContentBlock>, ExecutionControl> {
    let ContentBlock::ToolUse { id, name, input, .. } = call else {
        return Ok(None);
    };

    let category = registry.get(name).map(|t| t.category()).unwrap_or(ToolCategory::Exec);
    let force_prompt = registry
        .get(name)
        .map(|tool| tool.requires_explicit_approval())
        .unwrap_or(false);
    let needs_confirmation = confirmer
        .lock()
        .unwrap()
        .needs_confirmation_with_policy(name, force_prompt);
    if needs_confirmation && let Some(hook_engine) = hooks {
        let ctx = HookContext::tool(name, input).with_permission_category(&category.to_string());
        match hook_engine.run_event(HookEvent::PermissionRequest, &ctx).await {
            HookOutcome::Completed { .. } => {}
            HookOutcome::Blocked { hook, output } => {
                let reason = format!("Blocked by hook '{hook}': {output}");
                run_permission_denied_hooks(hooks, name, input, category, "permission_request_hook", &reason).await;
                return Ok(Some(denied_tool_result(id, &reason)));
            }
            HookOutcome::Failed { hook, error, .. } => {
                let reason = format!("Permission hook '{hook}' failed: {error}");
                run_permission_denied_hooks(hooks, name, input, category, "permission_request_hook", &reason).await;
                return Ok(Some(denied_tool_result(id, &reason)));
            }
        }
    }

    let input_display = serde_json::to_string(input).unwrap_or_default();
    let result =
        confirmer
            .lock()
            .unwrap()
            .check_with_policy(name, &truncate_display(&input_display, 200), force_prompt);

    match result {
        ConfirmResult::Approved => Ok(None),
        ConfirmResult::Denied => {
            run_permission_denied_hooks(hooks, name, input, category, "user", "Tool execution denied by user").await;
            Ok(Some(ContentBlock::ToolResult {
                tool_use_id: id.clone(),
                content: "Tool execution denied by user".to_string(),
                is_error: true,
            }))
        }
        ConfirmResult::Quit => Err(ExecutionControl::Quit),
    }
}

fn denied_tool_result(tool_use_id: &str, reason: &str) -> ContentBlock {
    ContentBlock::ToolResult {
        tool_use_id: tool_use_id.to_string(),
        content: format!("Tool denied: {reason}"),
        is_error: true,
    }
}

/// Run `permission_denied` hooks for a rejected call. Advisory only: the
/// denial result is already decided and cannot be changed by hook output.
async fn run_permission_denied_hooks(
    hooks: Option<&HookEngine>,
    tool_name: &str,
    input: &serde_json::Value,
    category: ToolCategory,
    source: &str,
    reason: &str,
) {
    let Some(hook_engine) = hooks else {
        return;
    };
    if !hook_engine.has_event_hooks(HookEvent::PermissionDenied) {
        return;
    }
    let ctx = HookContext::permission_denied(tool_name, input, &category.to_string(), source, reason);
    let outcome = hook_engine.run_event(HookEvent::PermissionDenied, &ctx).await;
    log_hook_outcome(HookEvent::PermissionDenied, outcome);
}

/// Fields parsed best-effort from a solo task-board summary line:
/// `<Verb> <id> | <status> | owner=<owner> | blocked_by=[...] | blocked=<bool> | <subject>`.
struct ParsedTaskSummary {
    id: String,
    status: String,
    owner: String,
    blocked_by: String,
    blocked: String,
    subject: String,
}

fn parse_task_summary_line(content: &str, verb: &str) -> Option<ParsedTaskSummary> {
    let line = content.lines().next()?.trim();
    let rest = line.strip_prefix(verb)?.strip_prefix(' ')?;
    let mut head = rest.splitn(3, " | ");
    let id = head.next()?.trim().to_string();
    let status = head.next()?.trim().to_string();
    let tail = head.next()?;
    let mut tail_parts = tail.splitn(3, " | ");
    let owner = tail_parts.next()?.strip_prefix("owner=")?.to_string();
    let raw_blocked_by = tail_parts
        .next()?
        .strip_prefix("blocked_by=[")?
        .strip_suffix(']')?
        .to_string();
    // The summary line renders an empty dependency list as `-`.
    let blocked_by = if raw_blocked_by == "-" {
        String::new()
    } else {
        raw_blocked_by
    };
    let blocked_and_subject = tail_parts.next()?;
    let (blocked_part, subject) = blocked_and_subject.split_once(" | ")?;
    let blocked = blocked_part.strip_prefix("blocked=")?.to_string();
    Some(ParsedTaskSummary {
        id,
        status,
        owner,
        blocked_by,
        blocked,
        subject: subject.to_string(),
    })
}

/// Run `task_created` / `task_completed` hooks after a successful solo
/// task-board tool call. Advisory only; parsing is best-effort and never
/// changes the tool result.
async fn run_task_hooks(hook_engine: &HookEngine, tool_name: &str, input: &serde_json::Value, content: &str) {
    match tool_name {
        TASK_CREATE_TOOL_NAME => {
            if !hook_engine.has_event_hooks(HookEvent::TaskCreated) {
                return;
            }
            let Some(parsed) = parse_task_summary_line(content, "Created") else {
                tracing::debug!(
                    target: "aion_agent",
                    tool = tool_name,
                    "skipping task_created hook: unrecognized task summary line"
                );
                return;
            };
            let ctx = HookContext::task_created(
                &parsed.id,
                &parsed.status,
                &parsed.subject,
                &parsed.owner,
                parsed.blocked == "true",
                &parsed.blocked_by,
                None,
            );
            let outcome = hook_engine.run_event(HookEvent::TaskCreated, &ctx).await;
            log_hook_outcome(HookEvent::TaskCreated, outcome);
        }
        TASK_UPDATE_TOOL_NAME => {
            if !hook_engine.has_event_hooks(HookEvent::TaskCompleted) {
                return;
            }
            if input.get("status").and_then(|value| value.as_str()) != Some("completed") {
                return;
            }
            let Some(parsed) = parse_task_summary_line(content, "Updated") else {
                tracing::debug!(
                    target: "aion_agent",
                    tool = tool_name,
                    "skipping task_completed hook: unrecognized task summary line"
                );
                return;
            };
            let task_id = input
                .get("task_id")
                .and_then(|value| value.as_str())
                .map(str::trim)
                .filter(|id| !id.is_empty())
                .unwrap_or(parsed.id.as_str());
            let ctx = HookContext::task_completed(task_id, &parsed.status, &parsed.subject, &parsed.owner, None);
            let outcome = hook_engine.run_event(HookEvent::TaskCompleted, &ctx).await;
            log_hook_outcome(HookEvent::TaskCompleted, outcome);
        }
        _ => {}
    }
}

#[cfg_attr(not(test), allow(dead_code))]
async fn execute_single(
    registry: &ToolRegistry,
    call: &ContentBlock,
    hooks: Option<&HookEngine>,
    compaction_level: aion_compact::CompactLevel,
    toon_enabled: bool,
) -> (ContentBlock, Option<ContextModifier>, Vec<ContentBlock>) {
    execute_single_with_cancel(registry, call, hooks, compaction_level, toon_enabled, None).await
}

async fn execute_single_with_cancel(
    registry: &ToolRegistry,
    call: &ContentBlock,
    hooks: Option<&HookEngine>,
    compaction_level: aion_compact::CompactLevel,
    toon_enabled: bool,
    cancel: Option<&dyn CancelWait>,
) -> (ContentBlock, Option<ContextModifier>, Vec<ContentBlock>) {
    let ContentBlock::ToolUse { id, name, input, .. } = call else {
        unreachable!("execute_single called with non-ToolUse block")
    };

    let start = std::time::Instant::now();
    tracing::info!(target: "aion_agent", tool = %name, call_id = %id, "tool execution started");

    // Run pre-tool-use hooks
    if let Some(hook_engine) = hooks
        && let Err(e) = hook_engine.run_pre_tool_use(name, input).await
    {
        let category = registry.get(name).map(|t| t.category()).unwrap_or(ToolCategory::Exec);
        run_permission_denied_hooks(
            Some(hook_engine),
            name,
            input,
            category,
            "pre_tool_use_hook",
            &e.to_string(),
        )
        .await;
        return (
            ContentBlock::ToolResult {
                tool_use_id: id.clone(),
                content: format!("Blocked by hook: {}", e),
                is_error: true,
            },
            None,
            Vec::new(),
        );
    }

    let (result, modifier, mut follow_up_blocks) = match registry.get(name) {
        Some(tool) => {
            let max_size = tool.max_result_size();
            let execution = tool.execute_with_call_id_and_cancel(input.clone(), id, cancel).await;
            let r = execution.result;
            let modifier = if r.is_error {
                None
            } else {
                tool.context_modifier_for(input)
            };
            let follow_up_blocks = if r.is_error {
                Vec::new()
            } else {
                execution.follow_up_blocks
            };
            let error_content = if r.is_error && tool.is_deferred() {
                maybe_append_deferred_hint(&r.content, tool.input_schema(), input)
            } else {
                r.content.clone()
            };
            let content = truncate_result(&error_content, max_size);
            let content = aion_compact::compact_output(&content, compaction_level);
            let content = if toon_enabled {
                aion_compact::compact_output_toon(&content)
            } else {
                content
            };
            (
                ToolResult {
                    content,
                    is_error: r.is_error,
                },
                modifier,
                follow_up_blocks,
            )
        }
        None => (
            ToolResult {
                content: format!("Unknown tool: {}", name),
                is_error: true,
            },
            None,
            Vec::new(),
        ),
    };

    // Run post-tool-use hooks: success → post_tool_use, failure → post_tool_use_failure.
    if let Some(hook_engine) = hooks {
        if result.is_error {
            let ctx = HookContext::tool(name, input).with_tool_output(&result.content);
            if let HookOutcome::Completed { messages } =
                hook_engine.run_event(HookEvent::PostToolUseFailure, &ctx).await
            {
                for msg in messages {
                    tracing::info!(
                        target: "aion_agent",
                        hook_message = %msg.formatted(),
                        "post-tool-use-failure hook output"
                    );
                }
            }
        } else {
            // Successful tools: collect post_tool_use output and inject any
            // stdout as extra context for the next model request (the tool
            // result itself is unchanged). `post_tool_use_failure` stdout is
            // logged only and is not injected.
            let ctx = HookContext::tool(name, input).with_tool_output(&result.content);
            if let HookOutcome::Completed { messages } = hook_engine.run_event(HookEvent::PostToolUse, &ctx).await {
                for msg in &messages {
                    tracing::info!(target: "aion_agent", hook_message = %msg.formatted(), "post-tool-use hook output");
                }
                let injected = hook_stdout_injection(&messages);
                if !injected.is_empty() {
                    follow_up_blocks.push(ContentBlock::Text { text: injected });
                }
            }
            // Domain task-board events run after the generic post_tool_use
            // hook. They are advisory; the tool result is already final.
            run_task_hooks(hook_engine, name, input, &result.content).await;
        }
    }

    let duration_ms = start.elapsed().as_millis() as u64;
    tracing::info!(target: "aion_agent", duration_ms, success = !result.is_error, "tool execution completed");

    (
        ContentBlock::ToolResult {
            tool_use_id: id.clone(),
            content: result.content,
            is_error: result.is_error,
        },
        modifier,
        follow_up_blocks,
    )
}

/// Cleans up a pending approval request if the execution future is dropped
/// while waiting (for example a background sub-agent is interrupted during an
/// approval prompt). Removes the pending entry and emits `ToolCancelled` so a
/// host confirmation card does not stay dangling.
struct ApprovalWaitGuard<'a> {
    approval_manager: &'a ToolApprovalManager,
    writer: &'a Arc<dyn ProtocolEmitter>,
    msg_id: &'a str,
    call_id: &'a str,
    armed: bool,
}

impl Drop for ApprovalWaitGuard<'_> {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        self.approval_manager.drop_pending(self.call_id);
        let _ = self.writer.emit(&ProtocolEvent::ToolCancelled {
            msg_id: self.msg_id.to_string(),
            call_id: self.call_id.to_string(),
            reason: "approval cancelled".to_string(),
        });
    }
}

/// Execute tool calls with JSON stream protocol approval flow
#[cfg_attr(not(test), allow(dead_code))]
#[allow(clippy::too_many_arguments)]
pub(crate) async fn execute_tool_calls_with_approval(
    registry: &ToolRegistry,
    tool_calls: &[ContentBlock],
    approval_manager: &Arc<ToolApprovalManager>,
    ask_manager: Option<&Arc<QuestionManager>>,
    plan_ctx: Option<&PlanSubmitContext>,
    writer: &Arc<dyn ProtocolEmitter>,
    msg_id: &str,
    auto_approve: bool,
    allow_list: &[String],
    hooks: Option<&mut HookEngine>,
    compaction_level: aion_compact::CompactLevel,
    toon_enabled: bool,
) -> Result<ToolCallOutcome, ExecutionControl> {
    execute_tool_calls_with_approval_cancel(
        registry,
        tool_calls,
        approval_manager,
        ask_manager,
        plan_ctx,
        writer,
        msg_id,
        auto_approve,
        allow_list,
        hooks,
        compaction_level,
        toon_enabled,
        None,
    )
    .await
}

/// Like [`execute_tool_calls_with_approval`], but forwards an optional
/// cooperative cancellation view so waiting tools can stop early.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn execute_tool_calls_with_approval_cancel(
    registry: &ToolRegistry,
    tool_calls: &[ContentBlock],
    approval_manager: &Arc<ToolApprovalManager>,
    ask_manager: Option<&Arc<QuestionManager>>,
    plan_ctx: Option<&PlanSubmitContext>,
    writer: &Arc<dyn ProtocolEmitter>,
    msg_id: &str,
    auto_approve: bool,
    allow_list: &[String],
    mut hooks: Option<&mut HookEngine>,
    compaction_level: aion_compact::CompactLevel,
    toon_enabled: bool,
    cancel: Option<&dyn CancelWait>,
) -> Result<ToolCallOutcome, ExecutionControl> {
    let mut results = Vec::new();
    let mut modifiers = Vec::new();
    let mut follow_up_blocks = Vec::new();
    let mut plan_submitted_ids = Vec::new();

    for call in tool_calls {
        let ContentBlock::ToolUse { id, name, input, .. } = call else {
            continue;
        };

        // Structured user questions are intercepted before approval: the host
        // QuestionManager owns the wait, and approval policy (auto-approve /
        // allow-list / session mode) must not skip or deny the prompt.
        if name == ASK_USER_QUESTION_TOOL_NAME
            && let Some(ask_manager) = ask_manager
        {
            let result = handle_ask_user_question(ask_manager, writer, msg_id, id, input).await?;
            results.push(result);
            modifiers.push(None);
            continue;
        }

        // ExitPlanMode submissions wait for an explicit user decision through
        // the host PlanApprovalManager (never auto-approved). Without a
        // manager (terminal CLI / old hosts) the tool falls through to its
        // legacy immediate-exit behaviour.
        if name == EXIT_PLAN_MODE_TOOL_NAME
            && let Some(plan_ctx) = plan_ctx
            && plan_ctx.plan_active.load(Ordering::Acquire)
        {
            let (result, modifier, submitted) = handle_exit_plan_mode(plan_ctx, writer, msg_id, id, input).await?;
            if submitted {
                plan_submitted_ids.push(id.clone());
            }
            results.push(result);
            modifiers.push(modifier);
            continue;
        }

        let tool = registry.get(name);
        let category = tool.map(|t| t.category()).unwrap_or(ToolCategory::Exec);
        let description = tool.map(|t| t.describe(input)).unwrap_or_default();

        // Check if approval is needed. Tools that require explicit approval
        // (for example CUA MCP tools) bypass auto-approve, the allow list,
        // session-mode auto-approval (YOLO/AutoEdit) and "always" grants.
        let requires_explicit_approval = tool.map(|t| t.requires_explicit_approval()).unwrap_or(false);
        let needs_approval = requires_explicit_approval
            || (!auto_approve
                && !allow_list.contains(&name.to_string())
                && !approval_manager.is_auto_approved(&category.to_string()));

        if needs_approval {
            // permission_request hooks run before the approval request is
            // emitted. They may only deny (fail-closed); auto-approve and
            // allow-list paths never reach this branch.
            if let Some(hook_engine) = hooks.as_deref() {
                let ctx = HookContext::tool(name, input).with_permission_category(&category.to_string());
                let denied_reason = match hook_engine.run_event(HookEvent::PermissionRequest, &ctx).await {
                    HookOutcome::Completed { .. } => None,
                    HookOutcome::Blocked { hook, output } => Some(format!("Blocked by hook '{hook}': {output}")),
                    HookOutcome::Failed { hook, error, .. } => {
                        Some(format!("Permission hook '{hook}' failed: {error}"))
                    }
                };
                if let Some(reason) = denied_reason {
                    run_permission_denied_hooks(
                        hooks.as_deref(),
                        name,
                        input,
                        category,
                        "permission_request_hook",
                        &reason,
                    )
                    .await;
                    if writer
                        .emit(&ProtocolEvent::ToolCancelled {
                            msg_id: msg_id.to_string(),
                            call_id: id.clone(),
                            reason: reason.clone(),
                        })
                        .is_err()
                    {
                        tracing::debug!(
                            target: "aion_agent",
                            call_id = %id,
                            "failed to emit ToolCancelled for permission hook denial"
                        );
                    }
                    results.push(denied_tool_result(id, &reason));
                    modifiers.push(None);
                    continue;
                }
            }

            // Reserve the pending approval slot before announcing it: a
            // duplicate call_id must not replace the existing oneshot, must
            // not emit a second ToolRequest (or a ToolCancelled that would
            // clear the first request's confirmation), and must report an
            // explicit tool error to the caller instead of waiting.
            let rx = match approval_manager.try_request_approval_with_policy(id, &category, requires_explicit_approval)
            {
                Ok(rx) => rx,
                Err(_) => {
                    let reason = format!(
                        "duplicate call_id '{}': an approval for this call is already pending",
                        id
                    );
                    tracing::warn!(
                        target: "aion_agent",
                        call_id = %id,
                        tool = %name,
                        "duplicate approval call_id rejected without emitting a new request"
                    );
                    results.push(denied_tool_result(id, &reason));
                    modifiers.push(None);
                    continue;
                }
            };

            // Emit tool_request and wait for approval
            let _ = writer.emit(&ProtocolEvent::ToolRequest {
                msg_id: msg_id.to_string(),
                call_id: id.clone(),
                tool: ToolInfo {
                    name: name.clone(),
                    category,
                    args: input.clone(),
                    description,
                },
            });

            let mut wait_guard = ApprovalWaitGuard {
                approval_manager: approval_manager.as_ref(),
                writer,
                msg_id,
                call_id: id,
                armed: true,
            };
            let approval = rx.await;
            wait_guard.armed = false;
            match approval {
                Ok(ToolApprovalResult::Approved) => { /* continue to execute */ }
                Ok(ToolApprovalResult::Denied { reason }) => {
                    run_permission_denied_hooks(hooks.as_deref(), name, input, category, "approval", &reason).await;
                    let _ = writer.emit(&ProtocolEvent::ToolCancelled {
                        msg_id: msg_id.to_string(),
                        call_id: id.clone(),
                        reason: reason.clone(),
                    });
                    results.push(ContentBlock::ToolResult {
                        tool_use_id: id.clone(),
                        content: format!("Tool denied: {reason}"),
                        is_error: true,
                    });
                    modifiers.push(None);
                    continue;
                }
                Err(_) => {
                    // Channel dropped — client disconnected
                    return Err(ExecutionControl::Quit);
                }
            }
        }

        // Emit tool_running
        let _ = writer.emit(&ProtocolEvent::ToolRunning {
            msg_id: msg_id.to_string(),
            call_id: id.clone(),
            tool_name: name.clone(),
        });

        // Execute the tool (reborrow as shared for execute_single, then reclaim mut for merge).
        let result;
        let modifier;
        let blocks;
        {
            let hooks_shared: Option<&HookEngine> = hooks.as_deref();
            (result, modifier, blocks) =
                execute_single_with_cancel(registry, call, hooks_shared, compaction_level, toon_enabled, cancel).await;
        }

        // Emit tool_result event
        if let ContentBlock::ToolResult { content, is_error, .. } = &result {
            let status = if *is_error {
                ToolStatus::Error
            } else {
                ToolStatus::Success
            };
            let _ = writer.emit(&ProtocolEvent::ToolResult {
                msg_id: msg_id.to_string(),
                call_id: id.clone(),
                tool_name: name.clone(),
                status,
                output: content.clone(),
                output_type: OutputType::Text,
                metadata: None,
            });
        }

        // Merge skill hooks after a successful execution.
        if !block_is_error(&result) {
            maybe_merge_skill_hooks(registry, call, hooks.as_deref_mut());
        }

        results.push(result);
        modifiers.push(modifier);
        follow_up_blocks.extend(blocks);
    }

    Ok(ToolCallOutcome {
        results,
        modifiers,
        follow_up_blocks,
        plan_submitted_ids,
    })
}

/// Removes a pending question registration when the awaiting future is
/// dropped (for example when the host cancels by dropping the run future).
struct PendingQuestionGuard {
    manager: Arc<QuestionManager>,
    call_id: String,
}

impl Drop for PendingQuestionGuard {
    fn drop(&mut self) {
        self.manager.drop_pending(&self.call_id);
    }
}

/// Removes a pending plan approval registration when the awaiting future is
/// dropped.
struct PendingPlanGuard {
    manager: Arc<PlanApprovalManager>,
    call_id: String,
}

impl Drop for PendingPlanGuard {
    fn drop(&mut self) {
        self.manager.drop_pending(&self.call_id);
    }
}

/// Validate and emit a `PlanSubmitted` event, then wait for the host's plan
/// decision through `PlanApprovalManager`.
///
/// Approved → JSON `{"approved":true,...}` plus an `Exit` context modifier
/// carrying the plan text.
/// Rejected / Cancelled → JSON `{"approved":false,...}` with no modifier
/// (the agent stays in Plan Mode; `is_error=false` avoids the tool-failure
/// circuit breaker).
/// Invalid/missing plan → error ToolResult without emitting an event.
/// Channel dropped → `ExecutionControl::Quit` (same as approval).
async fn handle_exit_plan_mode(
    plan_ctx: &PlanSubmitContext,
    writer: &Arc<dyn ProtocolEmitter>,
    msg_id: &str,
    call_id: &str,
    input: &serde_json::Value,
) -> Result<(ContentBlock, Option<ContextModifier>, bool), ExecutionControl> {
    let resolved = match resolve_plan(input, plan_ctx) {
        Ok(resolved) => resolved,
        Err(message) => {
            return Ok((
                ContentBlock::ToolResult {
                    tool_use_id: call_id.to_string(),
                    content: format!("ExitPlanMode: {message}"),
                    is_error: true,
                },
                None,
                false,
            ));
        }
    };

    // Register before emitting so a fast host cannot decide before the pending
    // entry exists.
    let rx = plan_ctx.manager.request_decision(call_id);
    let _guard = PendingPlanGuard {
        manager: Arc::clone(&plan_ctx.manager),
        call_id: call_id.to_string(),
    };

    let _ = writer.emit(&ProtocolEvent::PlanSubmitted {
        msg_id: msg_id.to_string(),
        call_id: call_id.to_string(),
        plan: resolved.plan.clone(),
        plan_path: resolved.plan_path.clone(),
    });

    match rx.await {
        Ok(PlanDecision::Approved) => {
            let payload = serde_json::json!({
                "approved": true,
                "message": "Plan approved. You may now proceed with implementation."
            });
            let modifier = ContextModifier {
                plan_mode_transition: Some(PlanModeTransition::Exit {
                    plan_content: Some(resolved.plan),
                }),
                ..Default::default()
            };
            Ok((
                ContentBlock::ToolResult {
                    tool_use_id: call_id.to_string(),
                    content: payload.to_string(),
                    is_error: false,
                },
                Some(modifier),
                true,
            ))
        }
        Ok(PlanDecision::Rejected { feedback }) => {
            let feedback = normalize_feedback(feedback);
            let payload = serde_json::json!({
                "approved": false,
                "feedback": feedback,
                "message": "The user rejected the plan. Revise the plan and call ExitPlanMode again."
            });
            Ok((
                ContentBlock::ToolResult {
                    tool_use_id: call_id.to_string(),
                    content: payload.to_string(),
                    is_error: false,
                },
                None,
                true,
            ))
        }
        Ok(PlanDecision::Cancelled) => {
            let payload = serde_json::json!({
                "approved": false,
                "reason": "cancelled",
                "message": "Plan approval was cancelled. Revise or resubmit the plan."
            });
            Ok((
                ContentBlock::ToolResult {
                    tool_use_id: call_id.to_string(),
                    content: payload.to_string(),
                    is_error: false,
                },
                None,
                true,
            ))
        }
        Err(_) => Err(ExecutionControl::Quit),
    }
}

/// Validate and emit an `AskUserQuestion` event, then wait for the host's
/// answer through `QuestionManager`.
///
/// Answered → JSON `{"answers":[...]}` (`is_error=false`).
/// Declined / Cancelled → JSON `{"declined":true,"reason":...}`
/// (`is_error=false`, so the tool-failure circuit breaker is not tripped).
/// Invalid input → error ToolResult without emitting an event.
/// Channel dropped → `ExecutionControl::Quit` (same as approval).
async fn handle_ask_user_question(
    ask_manager: &Arc<QuestionManager>,
    writer: &Arc<dyn ProtocolEmitter>,
    msg_id: &str,
    call_id: &str,
    input: &serde_json::Value,
) -> Result<ContentBlock, ExecutionControl> {
    let questions = match validate_questions(input) {
        Ok(questions) => questions,
        Err(message) => {
            return Ok(ContentBlock::ToolResult {
                tool_use_id: call_id.to_string(),
                content: format!("Invalid AskUserQuestion input: {message}"),
                is_error: true,
            });
        }
    };

    // Register before emitting so a fast host cannot answer before the
    // pending entry exists.
    let rx = ask_manager.request_answer(call_id);
    let _guard = PendingQuestionGuard {
        manager: Arc::clone(ask_manager),
        call_id: call_id.to_string(),
    };

    let questions_value = serde_json::to_value(&questions).unwrap_or_else(|_| input.clone());
    let _ = writer.emit(&ProtocolEvent::AskUserQuestion {
        msg_id: msg_id.to_string(),
        call_id: call_id.to_string(),
        questions: questions_value,
    });

    match rx.await {
        Ok(AskOutcome::Answered(answers)) => {
            let payload = serde_json::json!({ "answers": answers });
            Ok(ContentBlock::ToolResult {
                tool_use_id: call_id.to_string(),
                content: payload.to_string(),
                is_error: false,
            })
        }
        Ok(AskOutcome::Declined) => {
            let payload = serde_json::json!({
                "declined": true,
                "reason": "user_declined",
                "message": "User declined to answer the question card. Continue with your best judgment, or ask in plain text."
            });
            Ok(ContentBlock::ToolResult {
                tool_use_id: call_id.to_string(),
                content: payload.to_string(),
                is_error: false,
            })
        }
        Ok(AskOutcome::Cancelled) => {
            let payload = serde_json::json!({
                "declined": true,
                "reason": "cancelled",
                "message": "Question cancelled."
            });
            Ok(ContentBlock::ToolResult {
                tool_use_id: call_id.to_string(),
                content: payload.to_string(),
                is_error: false,
            })
        }
        Err(_) => Err(ExecutionControl::Quit),
    }
}

/// If `call` is a Skill tool call that returned successfully, merge skill hooks into the engine.
fn merge_skill_hooks_into(engine: &mut HookEngine, registry: &ToolRegistry, call: &ContentBlock) {
    let ContentBlock::ToolUse { name, input, .. } = call else {
        return;
    };
    if name != "Skill" {
        return;
    }
    let Some(tool) = registry.get(name) else {
        return;
    };
    if let Some(skill_hooks) = tool.skill_hooks_for(input) {
        engine.merge_hooks(skill_hooks);
    }
}

fn maybe_merge_skill_hooks(registry: &ToolRegistry, call: &ContentBlock, hooks: Option<&mut HookEngine>) {
    if let Some(engine) = hooks {
        merge_skill_hooks_into(engine, registry, call);
    }
}

/// Returns true when a ContentBlock::ToolResult has is_error=true.
fn block_is_error(block: &ContentBlock) -> bool {
    matches!(block, ContentBlock::ToolResult { is_error: true, .. })
}

/// When a deferred tool fails AND the input is missing required fields from
/// its full schema, append a hint telling the LLM to call ToolSearch first.
/// If required fields are all present (or the schema has none), the original
/// error is returned unchanged — the failure is a runtime issue, not a
/// missing-schema problem.
fn maybe_append_deferred_hint(original_error: &str, schema: serde_json::Value, input: &serde_json::Value) -> String {
    let missing: Vec<&str> = schema["required"]
        .as_array()
        .map(|arr| {
            arr.iter()
                .filter_map(|v| v.as_str())
                .filter(|key| input.get(key).is_none())
                .collect()
        })
        .unwrap_or_default();

    if missing.is_empty() {
        return original_error.to_string();
    }

    format!(
        "{}\n\nThis is a deferred tool — its full parameter schema was not loaded. \
         Call ToolSearch to load the schema, then retry.",
        original_error
    )
}

fn truncate_result(content: &str, max_chars: usize) -> String {
    if content.len() <= max_chars {
        return content.to_string();
    }
    let half = max_chars / 2;
    // Find char boundaries to avoid panicking on multi-byte characters
    let head_end = content
        .char_indices()
        .nth(half)
        .map(|(i, _)| i)
        .unwrap_or(content.len());
    let tail_start = content.char_indices().rev().nth(half - 1).map(|(i, _)| i).unwrap_or(0);
    let head = &content[..head_end];
    let tail = &content[tail_start..];
    format!(
        "{}\n\n... [truncated {} chars] ...\n\n{}",
        head,
        content.len() - max_chars,
        tail
    )
}

fn truncate_display(s: &str, max: usize) -> String {
    if s.len() <= max {
        s.to_string()
    } else {
        // Find a char boundary to avoid panicking on multi-byte characters
        let end = s.char_indices().nth(max).map(|(i, _)| i).unwrap_or(s.len());
        format!("{}...", &s[..end])
    }
}

struct Batch<'a> {
    is_concurrent: bool,
    calls: Vec<&'a ContentBlock>,
}

fn partition<'a>(registry: &ToolRegistry, calls: &'a [ContentBlock]) -> Vec<Batch<'a>> {
    let mut batches: Vec<Batch<'a>> = Vec::new();

    for call in calls {
        let ContentBlock::ToolUse { name, input, .. } = call else {
            continue;
        };
        let is_safe = registry
            .get(name)
            .map(|t| t.is_concurrency_safe(input))
            .unwrap_or(false);

        match batches.last_mut() {
            Some(last) if last.is_concurrent && is_safe => {
                last.calls.push(call);
            }
            _ => {
                batches.push(Batch {
                    is_concurrent: is_safe,
                    calls: vec![call],
                });
            }
        }
    }

    batches
}

#[cfg(test)]
#[path = "orchestration_test.rs"]
mod orchestration_test;
