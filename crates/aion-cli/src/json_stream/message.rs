//! Handling of a single `Message` command in the JSON stream protocol.
//!
//! While the engine is running a message, the host may still send control
//! commands (tool approve/deny, mode/config updates, stop, ping) over the
//! same stdin channel. This module races the engine's run future against
//! that command stream and applies queued config/mode changes once the
//! response finishes.

use aion_agent::engine::AgentEngine;
use aion_protocol::ToolApprovalResult;
use aion_protocol::commands::ProtocolCommand;
use aion_protocol::events::ProtocolEvent;
use aion_protocol::writer::ProtocolEmitter;
use aion_types::message::ImageInputCapability;
use tokio::sync::mpsc::UnboundedReceiver;

use super::context::StreamContext;

/// Pending config fields queued via `SetConfig` while a message is in
/// flight.
struct PendingConfig {
    model: Option<String>,
    image_input: Option<ImageInputCapability>,
    thinking: Option<String>,
    thinking_budget: Option<u32>,
    effort: Option<String>,
    compaction: Option<String>,
}

/// Run the engine on `content`, racing it against control commands on
/// `cmd_rx`. Returns `true` if a `Stop` command was received while the
/// message was in flight (caller should end the session).
pub(super) async fn handle(
    msg_id: &str,
    content: &str,
    engine: &mut AgentEngine,
    cmd_rx: &mut UnboundedReceiver<ProtocolCommand>,
    ctx: &StreamContext,
) -> bool {
    let mut stopped = false;
    let mut pending_config: Option<PendingConfig> = None;
    let mut mode_changed = false;

    {
        let engine_fut = engine.run(content, msg_id);
        tokio::pin!(engine_fut);

        loop {
            tokio::select! {
                result = &mut engine_fut => {
                    match result {
                        Ok(result) => {
                            ctx.output.emit_stream_end(
                                msg_id,
                                result.turns,
                                result.usage.input_tokens,
                                result.usage.output_tokens,
                                result.usage.cache_creation_tokens,
                                result.usage.cache_read_tokens,
                            );
                        }
                        Err(e) => {
                            ctx.output.emit_error(&e.to_string());
                            ctx.output.emit_stream_end(msg_id, 0, 0, 0, 0, 0);
                        }
                    }
                    break;
                }
                Some(sub_cmd) = cmd_rx.recv() => {
                    match sub_cmd {
                        ProtocolCommand::ToolApprove { call_id, scope: _ } => {
                            ctx.approval_manager.resolve(&call_id, ToolApprovalResult::Approved);
                        }
                        ProtocolCommand::ToolDeny { call_id, reason } => {
                            ctx.approval_manager.resolve(&call_id, ToolApprovalResult::Denied { reason });
                        }
                        ProtocolCommand::AnswerQuestion {
                            call_id,
                            answers,
                            decline,
                        } => {
                            let delivered = super::dispatch::deliver_answer(&ctx.ask_manager, &call_id, answers, decline);
                            let message = if delivered {
                                format!("question answered: {call_id}")
                            } else {
                                format!("no pending question for call_id: {call_id}")
                            };
                            let _ = ctx.writer.emit(&ProtocolEvent::Info {
                                msg_id: String::new(),
                                message,
                                level: None,
                            });
                        }
                        ProtocolCommand::AnswerElicitation {
                            request_id,
                            action,
                            content,
                        } => {
                            let delivered = super::dispatch::deliver_elicitation(
                                &ctx.elicitation_manager,
                                &request_id,
                                aion_protocol::ElicitationOutcome::from_action(action, content),
                            );
                            super::dispatch::emit_elicitation_info(ctx, &request_id, delivered);
                        }
                        ProtocolCommand::DecidePlan {
                            call_id,
                            approved,
                            feedback,
                        } => {
                            let result =
                                super::dispatch::deliver_plan_decision(&ctx.plan_approval_manager, &call_id, approved, feedback);
                            let message = match result {
                                Ok(true) => format!("plan decision delivered: {call_id}"),
                                Ok(false) => format!("no pending plan approval for call_id: {call_id}"),
                                Err(error) => format!("plan decision rejected: {error}"),
                            };
                            let _ = ctx.writer.emit(&ProtocolEvent::Info {
                                msg_id: String::new(),
                                message,
                                level: None,
                            });
                        }
                        ProtocolCommand::Stop => {
                            ctx.ask_manager.cancel_all();
                            ctx.plan_approval_manager.cancel_all();
                            ctx.elicitation_manager.cancel_all();
                            stopped = true;
                            break;
                        }
                        ProtocolCommand::SetConfig {
                            model,
                            image_input,
                            thinking,
                            thinking_budget,
                            effort,
                            compaction,
                        } => {
                            pending_config = Some(PendingConfig {
                                model,
                                image_input,
                                thinking,
                                thinking_budget,
                                effort,
                                compaction,
                            });
                            let _ = ctx.writer.emit(&ProtocolEvent::Info {
                                msg_id: String::new(),
                                message: "set_config: queued, will apply after current response".to_string(),
                                level: None,
                            });
                        }
                        ProtocolCommand::SetMode { mode } => {
                            ctx.approval_manager.set_mode(mode);
                            mode_changed = true;
                            let _ = ctx.writer.emit(&ProtocolEvent::Info {
                                msg_id: String::new(),
                                message: format!("mode updated: {}", ctx.approval_manager.current_mode()),
                                level: None,
                            });
                        }
                        ProtocolCommand::Ping => {
                            let _ = ctx.writer.emit(&ProtocolEvent::Pong);
                        }
                        _ => {
                            tracing::debug!(target: "aion_protocol", "ignoring command during active message processing");
                        }
                    }
                }
            }
        }
    }

    if let Some(config) = pending_config.take() {
        let changes = engine.apply_config_update(
            config.model,
            config.image_input,
            config.thinking,
            config.thinking_budget,
            config.effort,
            config.compaction,
        );
        if !changes.is_empty() {
            let _ = ctx.writer.emit(&ProtocolEvent::Info {
                msg_id: String::new(),
                message: format!("config applied: {}", changes.join(", ")),
                level: None,
            });
        }
        ctx.protocol_sink
            .emit_config_changed(engine.compat(), ctx.has_mcp, &ctx.approval_manager.current_mode());
    } else if mode_changed {
        ctx.protocol_sink
            .emit_config_changed(engine.compat(), ctx.has_mcp, &ctx.approval_manager.current_mode());
    }

    stopped
}
