use async_trait::async_trait;

use super::{CommandContext, CommandResult, SlashCommand};
use crate::compact::auto::{self, compact_failure_reason};
use crate::session_memory::select_notes_input;
use aion_types::compact::{CompactMetadata, CompactTrigger};
use aion_types::message::ContentBlock;

pub struct CompactCommand;

#[async_trait]
impl SlashCommand for CompactCommand {
    fn name(&self) -> &str {
        "compact"
    }

    fn description(&self) -> &str {
        "Compress conversation context"
    }

    async fn execute(&self, ctx: &mut CommandContext<'_>, _args: &str) -> anyhow::Result<CommandResult> {
        if ctx.messages.len() <= 2 {
            ctx.output.emit_info("Context is already compact");
            return Ok(CommandResult::Continue);
        }

        // Reset circuit breaker — manual intent overrides protection
        ctx.compact_state.consecutive_failures = 0;

        let pre_tokens = ctx.compact_state.last_input_tokens;

        let notes_input = select_notes_input(ctx.session_memory_config, ctx.session_notes.as_ref(), ctx.messages);
        let mut notes_used = false;
        let compacted = match notes_input {
            Ok((notes, tail)) => match auto::autocompact_with_notes(
                ctx.provider.as_ref(),
                &notes,
                &tail.messages,
                ctx.messages,
                ctx.model,
                ctx.compact_config,
                ctx.compact_state,
            )
            .await
            {
                Ok(result) => {
                    notes_used = true;
                    Ok(result)
                }
                Err(error) => {
                    tracing::warn!(
                        target: "aion_agent",
                        reason = compact_failure_reason(&error),
                        "autocompact session notes fallback"
                    );
                    auto::autocompact(
                        ctx.provider.as_ref(),
                        ctx.messages,
                        ctx.model,
                        ctx.compact_config,
                        ctx.compact_state,
                    )
                    .await
                }
            },
            Err(reason) => {
                if reason == "disabled" {
                    tracing::debug!(
                        target: "aion_agent",
                        reason,
                        "autocompact session notes fallback"
                    );
                } else {
                    tracing::info!(
                        target: "aion_agent",
                        reason,
                        "autocompact session notes fallback"
                    );
                }
                auto::autocompact(
                    ctx.provider.as_ref(),
                    ctx.messages,
                    ctx.model,
                    ctx.compact_config,
                    ctx.compact_state,
                )
                .await
            }
        };

        match compacted {
            Ok(result) => {
                let msgs_summarized = result.messages_summarized;
                *ctx.messages = result.messages;

                if let Some(boundary) = ctx.messages.first_mut() {
                    for block in &mut boundary.content {
                        if let ContentBlock::Text { text } = block
                            && text.starts_with(auto::BOUNDARY_PREFIX)
                        {
                            let metadata = CompactMetadata {
                                trigger: CompactTrigger::Manual,
                                pre_compact_tokens: pre_tokens,
                                messages_summarized: msgs_summarized,
                                notes_used,
                            };
                            *text = format!(
                                "{}\n{}",
                                auto::BOUNDARY_PREFIX,
                                serde_json::to_string(&metadata).expect("metadata serialization cannot fail")
                            );
                        }
                    }
                }

                let notes_suffix = if notes_used { " (session notes)" } else { "" };
                ctx.output.emit_info(&format!(
                    "Context compacted: {}k → compact ({} messages summarized){notes_suffix}",
                    pre_tokens / 1000,
                    msgs_summarized
                ));
                ctx.context_state.record_compact();
                return Ok(CommandResult::ContextChanged);
            }
            Err(e) => {
                ctx.output.emit_error(&format!("Compact failed: {}", e));
            }
        }

        Ok(CommandResult::Continue)
    }
}

#[cfg(test)]
#[path = "compact_test.rs"]
mod compact_test;
