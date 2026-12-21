use std::sync::Arc;
use std::time::Duration;

use tokio::sync::mpsc::UnboundedReceiver;

use aion_protocol::events::SubagentStatus;
use aion_types::message::ContentBlock;

use crate::engine::AgentEngine;
use crate::error::AgentError;
use crate::output::OutputSink;

use super::state::{SubagentCommand, SubagentEntry};
use super::steps::SubagentStepTracker;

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
    tracker: Arc<SubagentStepTracker>,
) {
    loop {
        let Some(command) = cmd_rx.recv().await else {
            close_entry(&entry, &output, &tracker);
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
                        close_entry(&entry, &output, &tracker);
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

                    // BUG-175: the engine only checks cancellation at turn /
                    // stream boundaries, so a run blocked inside a long tool
                    // (e.g. ExecCommand) ignored `cancel.cancel()` until the
                    // tool returned. Race the run against cancellation and drop
                    // the engine future when cancelled: dropping it drops the
                    // in-flight tool future, whose containment terminates the
                    // child process tree (see aion-process CommandRunner).
                    let outcome = {
                        let run = engine.run_with_blocks(blocks, &msg_id);
                        tokio::pin!(run);
                        tokio::select! {
                            result = &mut run => Some(result),
                            _ = entry.cancel.cancelled() => None,
                        }
                    };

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
                        close_entry(&entry, &output, &tracker);
                        return;
                    }

                    let Some(outcome) = outcome else {
                        // Cancelled mid-run (cooperative interrupt): the engine
                        // future was dropped, so take the same path as the
                        // engine's own `AgentError::Interrupted` result.
                        engine.abort_current_turn("Subagent interrupted");
                        entry.finish_interrupted();
                        tracker.flush();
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
                    };
                    let outcome = outcome;

                    match outcome {
                        Ok(result) => {
                            let had_pending = entry.finish_success(result);
                            tracker.flush();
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
                            tracker.flush();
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
                            tracker.flush();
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
                close_entry(&entry, &output, &tracker);
                return;
            }
        }
    }
}

fn close_entry(entry: &SubagentEntry, output: &Arc<dyn OutputSink>, tracker: &SubagentStepTracker) {
    tracker.flush();
    if entry.finish_closed() {
        output.emit_subagent_update(&entry.update_event());
        tracing::info!(target: "aion_agent", subagent_id = %entry.id, "subagent closed");
    }
}

/// Periodically flush batched step events while the sub-agent is running, and
/// flush once more when the entry reaches a terminal state.
pub(crate) async fn run_step_flusher(tracker: Arc<SubagentStepTracker>, entry: Arc<SubagentEntry>, interval: Duration) {
    let mut updates = entry.subscribe_updates();
    loop {
        if entry.status() != SubagentStatus::Running {
            tracker.flush();
            break;
        }
        tokio::select! {
            _ = tokio::time::sleep(interval) => {
                tracker.flush();
            }
            changed = updates.changed() => {
                if changed.is_err() {
                    tracker.flush();
                    break;
                }
            }
        }
    }
}

pub(crate) fn next_run_msg_id(subagent_id: &str) -> String {
    format!("subagent-{subagent_id}")
}
