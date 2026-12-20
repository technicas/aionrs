use std::sync::Arc;

use tokio::sync::mpsc::UnboundedReceiver;

use aion_types::message::ContentBlock;

use crate::engine::AgentEngine;
use crate::error::AgentError;
use crate::output::OutputSink;

use super::state::{SubagentCommand, SubagentEntry};

/// Driver loop owning one long-lived background sub-agent engine.
///
/// Each `Run` executes the engine on the supplied blocks, then drains any
/// queued `SendMessage` turns. Cooperative cancellation (via the shared
/// `CancelFlag`) makes the engine return [`AgentError::Interrupted`] at a safe
/// boundary; the driver then closes dangling `tool_use` blocks through
/// `abort_current_turn` so the history stays reusable for resume.
pub(crate) async fn run_driver(
    entry: Arc<SubagentEntry>,
    mut engine: AgentEngine,
    mut cmd_rx: UnboundedReceiver<SubagentCommand>,
    output: Arc<dyn OutputSink>,
) {
    loop {
        let Some(command) = cmd_rx.recv().await else {
            close_entry(&entry, &output);
            return;
        };
        match command {
            SubagentCommand::Run { blocks, msg_id } => {
                engine
                    .run_subagent_start_hooks(Some(&entry.id), &entry.name, "background")
                    .await;
                let mut current = Some((blocks, msg_id));
                loop {
                    if entry.is_close_requested() {
                        engine.abort_current_turn("Subagent closed");
                        engine
                            .run_subagent_stop_hooks(
                                Some(&entry.id),
                                &entry.name,
                                "background",
                                "closed",
                                Some(entry.snapshot().turns),
                            )
                            .await;
                        close_entry(&entry, &output);
                        return;
                    }
                    let (blocks, msg_id) = match current.take() {
                        Some(next) => next,
                        None => match entry.pop_pending_message() {
                            Some(message) => (vec![ContentBlock::Text { text: message }], next_run_msg_id(&entry.id)),
                            None => break,
                        },
                    };
                    entry.begin_driver_run();
                    output.emit_subagent_update(&entry.update_event());

                    let outcome = engine.run_with_blocks(blocks, &msg_id).await;

                    if entry.is_close_requested() {
                        engine.abort_current_turn("Subagent closed");
                        engine
                            .run_subagent_stop_hooks(
                                Some(&entry.id),
                                &entry.name,
                                "background",
                                "closed",
                                Some(entry.snapshot().turns),
                            )
                            .await;
                        close_entry(&entry, &output);
                        return;
                    }

                    match outcome {
                        Ok(result) => {
                            let had_pending = entry.finish_success(result);
                            if had_pending {
                                continue;
                            }
                            let snapshot = entry.snapshot();
                            tracing::info!(
                                target: "aion_agent",
                                subagent_id = %entry.id,
                                status = %snapshot.status,
                                turns = snapshot.turns,
                                tokens_in = snapshot.input_tokens,
                                tokens_out = snapshot.output_tokens,
                                elapsed_ms = snapshot.elapsed_ms,
                                "subagent finished"
                            );
                            engine
                                .run_subagent_stop_hooks(
                                    Some(&entry.id),
                                    &entry.name,
                                    "background",
                                    "completed",
                                    Some(snapshot.turns),
                                )
                                .await;
                            output.emit_subagent_update(&entry.update_event());
                            break;
                        }
                        Err(AgentError::Interrupted) => {
                            engine.abort_current_turn("Subagent interrupted");
                            entry.finish_interrupted();
                            tracing::info!(target: "aion_agent", subagent_id = %entry.id, "subagent interrupted");
                            engine
                                .run_subagent_stop_hooks(
                                    Some(&entry.id),
                                    &entry.name,
                                    "background",
                                    "interrupted",
                                    Some(entry.snapshot().turns),
                                )
                                .await;
                            output.emit_subagent_update(&entry.update_event());
                            break;
                        }
                        Err(err) => {
                            engine.abort_current_turn("Subagent failed");
                            entry.finish_failed(err.to_string());
                            tracing::warn!(target: "aion_agent", subagent_id = %entry.id, error = %err, "subagent failed");
                            engine
                                .run_subagent_stop_hooks(
                                    Some(&entry.id),
                                    &entry.name,
                                    "background",
                                    "failed",
                                    Some(entry.snapshot().turns),
                                )
                                .await;
                            output.emit_subagent_update(&entry.update_event());
                            break;
                        }
                    }
                }
            }
            SubagentCommand::Close => {
                engine.abort_current_turn("Subagent closed");
                close_entry(&entry, &output);
                return;
            }
        }
    }
}

fn close_entry(entry: &SubagentEntry, output: &Arc<dyn OutputSink>) {
    if entry.finish_closed() {
        output.emit_subagent_update(&entry.update_event());
        tracing::info!(target: "aion_agent", subagent_id = %entry.id, "subagent closed");
    }
}

pub(crate) fn next_run_msg_id(subagent_id: &str) -> String {
    format!("subagent-{subagent_id}")
}
