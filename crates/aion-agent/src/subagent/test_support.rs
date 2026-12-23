use std::collections::VecDeque;
use std::sync::{Arc, Mutex, PoisonError};

use async_trait::async_trait;
use tokio::sync::mpsc;

use aion_config::config::{CliArgs, Config};
use aion_config::subagent::SubagentConfig as SubagentSettings;
use aion_providers::{LlmProvider, ProviderError};
use aion_types::llm::{LlmEvent, LlmRequest};
use aion_types::message::{ContentBlock, Message, StopReason, TokenUsage};

use crate::output::{OutputSink, SubagentStepEvent, SubagentUpdateEvent};
use crate::spawner::{AgentSpawner, SubAgentConfig};
use crate::tool_policy::ToolPolicy;

use super::manager::SubagentManager;
use super::notifier::SubagentNotifier;

/// One scripted provider response used by `ScriptedProvider`.
#[derive(Debug, Clone)]
pub(crate) enum Script {
    /// Emit `TextDelta(text)` then `Done` (usage 10 in / 5 out, one turn).
    Text(String),
    /// Emit `TextDelta("working")` and hold the stream open until released.
    Block,
    /// Emit one tool call then `Done` with `stop_reason = ToolUse`.
    ToolUse {
        id: String,
        name: String,
        input: serde_json::Value,
    },
    /// Emit `LlmEvent::Error(message)`.
    Error(String),
}

#[derive(Debug, Clone)]
pub(crate) struct RecordedRequest {
    pub(crate) messages: Vec<Message>,
}

impl RecordedRequest {
    pub(crate) fn all_text(&self) -> String {
        let mut out = String::new();
        for message in &self.messages {
            for block in &message.content {
                match block {
                    ContentBlock::Text { text } => {
                        out.push_str(text);
                        out.push('\n');
                    }
                    ContentBlock::ToolResult { content, .. } => {
                        out.push_str(content);
                        out.push('\n');
                    }
                    _ => {}
                }
            }
        }
        out
    }
}

pub(crate) struct ScriptedProvider {
    scripts: Mutex<VecDeque<Script>>,
    fallback: Mutex<Script>,
    requests: Mutex<Vec<RecordedRequest>>,
    held: Mutex<Vec<mpsc::Sender<LlmEvent>>>,
}

impl ScriptedProvider {
    pub(crate) fn new(scripts: Vec<Script>) -> Self {
        Self {
            scripts: Mutex::new(scripts.into()),
            fallback: Mutex::new(Script::Text("ok".to_string())),
            requests: Mutex::new(Vec::new()),
            held: Mutex::new(Vec::new()),
        }
    }

    pub(crate) fn with_fallback(scripts: Vec<Script>, fallback: Script) -> Self {
        let provider = Self::new(scripts);
        *provider.fallback.lock().unwrap_or_else(PoisonError::into_inner) = fallback;
        provider
    }

    pub(crate) fn always_text(text: &str) -> Self {
        Self::with_fallback(Vec::new(), Script::Text(text.to_string()))
    }

    pub(crate) fn release_all(&self) {
        let senders: Vec<mpsc::Sender<LlmEvent>> = {
            let mut held = self.held.lock().unwrap_or_else(PoisonError::into_inner);
            held.drain(..).collect()
        };
        for tx in senders {
            if tx.try_send(LlmEvent::TextDelta(" released".to_string())).is_err() {
                // Receiver already dropped (e.g. interrupted run).
                continue;
            }
            if tx
                .try_send(LlmEvent::Done {
                    stop_reason: StopReason::EndTurn,
                    usage: TokenUsage {
                        input_tokens: 20,
                        output_tokens: 8,
                        ..TokenUsage::default()
                    },
                })
                .is_err()
            {
                // Channel closed between sends; nothing left to do in tests.
            }
        }
    }

    pub(crate) fn request_count(&self) -> usize {
        self.requests.lock().unwrap_or_else(PoisonError::into_inner).len()
    }

    pub(crate) fn requests(&self) -> Vec<RecordedRequest> {
        self.requests.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }
}

#[async_trait]
impl LlmProvider for ScriptedProvider {
    async fn stream(&self, request: &LlmRequest) -> Result<mpsc::Receiver<LlmEvent>, ProviderError> {
        self.requests
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(RecordedRequest {
                messages: request.messages.clone(),
            });

        let script = {
            let mut scripts = self.scripts.lock().unwrap_or_else(PoisonError::into_inner);
            match scripts.pop_front() {
                Some(script) => script,
                None => self.fallback.lock().unwrap_or_else(PoisonError::into_inner).clone(),
            }
        };

        let (tx, rx) = mpsc::channel(16);
        match script {
            Script::Text(text) => {
                if tx.try_send(LlmEvent::TextDelta(text)).is_err() {
                    return Err(ProviderError::Connection("test stream channel closed".to_string()));
                }
                if tx
                    .try_send(LlmEvent::Done {
                        stop_reason: StopReason::EndTurn,
                        usage: TokenUsage {
                            input_tokens: 10,
                            output_tokens: 5,
                            ..TokenUsage::default()
                        },
                    })
                    .is_err()
                {
                    return Err(ProviderError::Connection("test stream channel closed".to_string()));
                }
            }
            Script::Block => {
                if tx.try_send(LlmEvent::TextDelta("working".to_string())).is_err() {
                    return Err(ProviderError::Connection("test stream channel closed".to_string()));
                }
                self.held.lock().unwrap_or_else(PoisonError::into_inner).push(tx);
            }
            Script::ToolUse { id, name, input } => {
                if tx
                    .try_send(LlmEvent::ToolUse {
                        id,
                        name,
                        input,
                        extra: None,
                    })
                    .is_err()
                {
                    return Err(ProviderError::Connection("test stream channel closed".to_string()));
                }
                if tx
                    .try_send(LlmEvent::Done {
                        stop_reason: StopReason::ToolUse,
                        usage: TokenUsage {
                            input_tokens: 10,
                            output_tokens: 5,
                            ..TokenUsage::default()
                        },
                    })
                    .is_err()
                {
                    return Err(ProviderError::Connection("test stream channel closed".to_string()));
                }
            }
            Script::Error(message) => {
                if tx.try_send(LlmEvent::Error(message)).is_err() {
                    return Err(ProviderError::Connection("test stream channel closed".to_string()));
                }
            }
        }
        Ok(rx)
    }
}

#[derive(Default)]
pub(crate) struct RecordingSink {
    updates: Mutex<Vec<SubagentUpdateEvent>>,
    steps: Mutex<Vec<SubagentStepEvent>>,
}

impl RecordingSink {
    pub(crate) fn updates(&self) -> Vec<SubagentUpdateEvent> {
        self.updates.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }

    pub(crate) fn steps(&self) -> Vec<SubagentStepEvent> {
        self.steps.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }
}

impl OutputSink for RecordingSink {
    fn emit_text_delta(&self, _text: &str, _msg_id: &str) {}
    fn emit_thinking(&self, _text: &str, _msg_id: &str) {}
    fn emit_tool_call(&self, _tool_use_id: &str, _name: &str, _input: &str) {}
    fn emit_tool_result(&self, _tool_use_id: &str, _name: &str, _is_error: bool, _content: &str) {}
    fn emit_stream_start(&self, _msg_id: &str) {}
    fn emit_stream_end(
        &self,
        _msg_id: &str,
        _turns: usize,
        _input_tokens: u64,
        _output_tokens: u64,
        _cache_creation_tokens: u64,
        _cache_read_tokens: u64,
    ) {
    }
    fn emit_error(&self, _msg: &str) {}
    fn emit_info(&self, _msg: &str) {}
    fn emit_subagent_update(&self, event: &SubagentUpdateEvent) {
        self.updates
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(event.clone());
    }
    fn emit_subagent_step(&self, event: &SubagentStepEvent) {
        self.steps
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(event.clone());
    }
}

pub(crate) fn test_config() -> Config {
    let mut config = Config::resolve(&CliArgs {
        provider: Some("anthropic".to_string()),
        api_key: Some("sk-test".to_string()),
        base_url: None,
        model: Some("test-model".to_string()),
        max_tokens: Some(4096),
        thinking: None,
        thinking_budget: None,
        max_turns: Some(10),
        max_tool_call_malformed_turns: Some(3),
        max_tool_call_failure_turns: Some(3),
        system_prompt: Some("You are a test assistant.".to_string()),
        profile: None,
        auto_approve: true,
        project_dir: None,
    })
    .expect("test config should resolve");
    config.session.enabled = false;
    config.tools.auto_approve = true;
    config.subagent = SubagentSettings::default();
    config
}

pub(crate) struct Fixture {
    pub(crate) provider: Arc<ScriptedProvider>,
    pub(crate) spawner: Arc<AgentSpawner>,
    pub(crate) manager: Arc<SubagentManager>,
    pub(crate) notifier: Arc<SubagentNotifier>,
    pub(crate) sink: Arc<RecordingSink>,
    pub(crate) _workspace: tempfile::TempDir,
}

pub(crate) fn fixture(scripts: Vec<Script>, config: Config) -> Fixture {
    let workspace = tempfile::tempdir().expect("tempdir");
    let provider = Arc::new(ScriptedProvider::new(scripts));
    let sink = Arc::new(RecordingSink::default());
    let notifier = Arc::new(SubagentNotifier::from_settings(&config.subagent));
    let spawner = Arc::new(AgentSpawner::new(
        provider.clone(),
        config,
        workspace.path().to_path_buf(),
        ToolPolicy::Unrestricted,
    ));
    let manager = Arc::new(SubagentManager::new_with_notifier(
        spawner.clone(),
        sink.clone(),
        Arc::clone(&notifier),
    ));
    Fixture {
        provider,
        spawner,
        manager,
        notifier,
        sink,
        _workspace: workspace,
    }
}

pub(crate) fn task(name: &str, prompt: &str) -> SubAgentConfig {
    SubAgentConfig {
        name: name.to_string(),
        prompt: prompt.to_string(),
        max_turns: 5,
        max_tokens: 1024,
        system_prompt: None,
        agent_type: None,
    }
}

pub(crate) async fn wait_for_requests(provider: &Arc<ScriptedProvider>, count: usize) {
    for _ in 0..200 {
        if provider.request_count() >= count {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
    panic!(
        "provider did not receive {count} request(s); got {}",
        provider.request_count()
    );
}
