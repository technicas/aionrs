mod common;

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use aion_agent::cancel::CancelFlag;
use aion_agent::engine::{AgentEngine, FinalizationFallback};
use aion_agent::error::AgentError;
use aion_agent::output::terminal::TerminalSink;
use aion_agent::output::{
    BackgroundTaskUpdateEvent, HookEventInfo, InfoLevel, OutputSink, SubagentStepEvent, SubagentUpdateEvent,
};
use aion_agent::session::SessionManager;
use aion_config::compact::CompactConfig;
use aion_config::hooks::HookDef;
use aion_protocol::events::ToolCategory;
use aion_providers::{LlmProvider, ProviderError};
use aion_tools::Tool;
use aion_tools::registry::ToolRegistry;
use aion_types::llm::{LlmEvent, LlmRequest};
use aion_types::message::{ContentBlock, Message, Role, StopReason, TokenUsage};
use aion_types::tool::ToolResult;
use async_trait::async_trait;
use serde_json::{Value, json};
use tempfile::tempdir;
use tokio::sync::{Notify, mpsc};

use common::{MockLlmProvider, MockTool, test_config};

// ---------------------------------------------------------------------------
// Helper: build a no-color OutputFormatter for silent test output
// ---------------------------------------------------------------------------
fn silent_output() -> Arc<dyn OutputSink> {
    Arc::new(TerminalSink::new(true))
}

fn tool_call_malformed_turn(id: &str, name: &str, input: Value) -> Vec<LlmEvent> {
    vec![
        LlmEvent::ToolUse {
            id: id.to_string(),
            name: name.to_string(),
            input,
            extra: None,
        },
        LlmEvent::Done {
            stop_reason: StopReason::ToolUse,
            usage: TokenUsage {
                input_tokens: 50,
                output_tokens: 20,
                cache_creation_tokens: 0,
                cache_read_tokens: 0,
            },
        },
    ]
}

fn tool_call_failure_turn(id: &str) -> Vec<LlmEvent> {
    vec![
        LlmEvent::ToolUse {
            id: id.to_string(),
            name: "mock_tool".to_string(),
            input: json!({}),
            extra: None,
        },
        LlmEvent::Done {
            stop_reason: StopReason::ToolUse,
            usage: TokenUsage::default(),
        },
    ]
}

#[derive(Default)]
struct RecordingOutputSink {
    tool_calls: Mutex<Vec<(String, String)>>,
    tool_results: Mutex<Vec<(String, String, bool)>>,
}

impl OutputSink for RecordingOutputSink {
    fn emit_text_delta(&self, _text: &str, _msg_id: &str) {}
    fn emit_thinking(&self, _text: &str, _msg_id: &str) {}

    fn emit_tool_call(&self, tool_use_id: &str, name: &str, _input: &str) {
        self.tool_calls
            .lock()
            .unwrap()
            .push((tool_use_id.to_owned(), name.to_owned()));
    }

    fn emit_tool_result(&self, tool_use_id: &str, name: &str, is_error: bool, _content: &str) {
        self.tool_results
            .lock()
            .unwrap()
            .push((tool_use_id.to_owned(), name.to_owned(), is_error));
    }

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
}

struct RecordingRequestProvider {
    requests: Arc<Mutex<Vec<Vec<Message>>>>,
    responses: Mutex<Vec<Vec<LlmEvent>>>,
}

impl RecordingRequestProvider {
    fn new(responses: Vec<Vec<LlmEvent>>) -> Self {
        Self {
            requests: Arc::new(Mutex::new(Vec::new())),
            responses: Mutex::new(responses),
        }
    }

    fn requests(&self) -> Arc<Mutex<Vec<Vec<Message>>>> {
        Arc::clone(&self.requests)
    }
}

#[async_trait]
impl LlmProvider for RecordingRequestProvider {
    async fn stream(&self, request: &LlmRequest) -> Result<mpsc::Receiver<LlmEvent>, ProviderError> {
        self.requests.lock().unwrap().push(request.messages.clone());
        let events = self.responses.lock().unwrap().remove(0);
        let (tx, rx) = mpsc::channel(64);
        tokio::spawn(async move {
            for event in events {
                let _ = tx.send(event).await;
            }
        });
        Ok(rx)
    }
}

#[derive(Debug, Clone)]
struct RecordedRequest {
    messages: Vec<Message>,
    tool_count: usize,
}

struct FullRecordingRequestProvider {
    requests: Arc<Mutex<Vec<RecordedRequest>>>,
    responses: Mutex<Vec<Vec<LlmEvent>>>,
}

impl FullRecordingRequestProvider {
    fn new(responses: Vec<Vec<LlmEvent>>) -> Self {
        Self {
            requests: Arc::new(Mutex::new(Vec::new())),
            responses: Mutex::new(responses),
        }
    }

    fn requests(&self) -> Arc<Mutex<Vec<RecordedRequest>>> {
        Arc::clone(&self.requests)
    }
}

#[async_trait]
impl LlmProvider for FullRecordingRequestProvider {
    async fn stream(&self, request: &LlmRequest) -> Result<mpsc::Receiver<LlmEvent>, ProviderError> {
        self.requests.lock().unwrap().push(RecordedRequest {
            messages: request.messages.clone(),
            tool_count: request.tools.len(),
        });
        let events = self.responses.lock().unwrap().remove(0);
        let (tx, rx) = mpsc::channel(64);
        tokio::spawn(async move {
            for event in events {
                let _ = tx.send(event).await;
            }
        });
        Ok(rx)
    }
}

fn contains_empty_assistant_message(messages: &[Message]) -> bool {
    messages
        .iter()
        .any(|message| message.role == Role::Assistant && message.content.is_empty())
}

// ---------------------------------------------------------------------------
// test_engine_text_response_ends_turn
//
// Verifies that when the LLM returns a pure text response the engine:
//   - captures the full text
//   - reports StopReason::EndTurn
//   - completes in a single turn
// ---------------------------------------------------------------------------
#[tokio::test]
async fn test_engine_text_response_ends_turn() {
    let provider = Arc::new(MockLlmProvider::with_text_response("Hello, world!"));
    let config = test_config();
    let registry = ToolRegistry::new();
    let output = silent_output();

    let mut engine = AgentEngine::new_with_provider(provider, config, registry, output, std::env::temp_dir());
    let result = engine.run("Hi", "").await.expect("engine should succeed");

    assert_eq!(result.text, "Hello, world!");
    assert_eq!(result.stop_reason, StopReason::EndTurn);
    assert_eq!(result.turns, 1);
    assert_eq!(result.finalization_fallback, None);
}

// ---------------------------------------------------------------------------
// test_engine_tool_use_executes_and_continues
//
// Verifies the agentic loop when the LLM first requests a tool then, after
// receiving the tool result, produces a final text answer.
//   - Turn 1: LLM emits ToolUse for "mock_tool"
//   - Turn 2: LLM emits TextDelta("Done") + EndTurn
//   - result.turns == 2 and result.text == "Done"
// ---------------------------------------------------------------------------
#[tokio::test]
async fn test_engine_tool_use_executes_and_continues() {
    let turn1 = vec![
        LlmEvent::ToolUse {
            id: "tool-1".to_string(),
            name: "mock_tool".to_string(),
            input: json!({}),
            extra: None,
        },
        LlmEvent::Done {
            stop_reason: StopReason::ToolUse,
            usage: TokenUsage {
                input_tokens: 80,
                output_tokens: 30,
                cache_creation_tokens: 0,
                cache_read_tokens: 0,
            },
        },
    ];
    let turn2 = vec![
        LlmEvent::TextDelta("Done".to_string()),
        LlmEvent::Done {
            stop_reason: StopReason::EndTurn,
            usage: TokenUsage {
                input_tokens: 100,
                output_tokens: 50,
                cache_creation_tokens: 0,
                cache_read_tokens: 0,
            },
        },
    ];

    let provider = Arc::new(MockLlmProvider::with_turns(vec![turn1, turn2]));
    let config = test_config();
    let mut registry = ToolRegistry::new();
    registry.register(Box::new(MockTool::new("mock_tool", "tool output", false)));
    let output = silent_output();

    let mut engine = AgentEngine::new_with_provider(provider, config, registry, output, std::env::temp_dir());
    let result = engine.run("Use the tool", "").await.expect("engine should succeed");

    assert_eq!(result.turns, 2);
    assert_eq!(result.text, "Done");
}

#[tokio::test]
async fn test_engine_round_trips_thinking_signature_into_tool_followup_request() {
    let provider = Arc::new(RecordingRequestProvider::new(vec![
        vec![
            LlmEvent::ThinkingDelta("need a tool".to_string()),
            LlmEvent::ThinkingSignature("sig-123".to_string()),
            LlmEvent::ToolUse {
                id: "call_1".to_string(),
                name: "mock_tool".to_string(),
                input: json!({}),
                extra: None,
            },
            LlmEvent::Done {
                stop_reason: StopReason::ToolUse,
                usage: TokenUsage::default(),
            },
        ],
        vec![
            LlmEvent::TextDelta("done".to_string()),
            LlmEvent::Done {
                stop_reason: StopReason::EndTurn,
                usage: TokenUsage::default(),
            },
        ],
    ]));
    let requests = provider.requests();

    let mut registry = ToolRegistry::new();
    registry.register(Box::new(MockTool::new("mock_tool", "tool result", false)));

    let mut engine =
        AgentEngine::new_with_provider(provider, test_config(), registry, silent_output(), std::env::temp_dir());

    let result = engine.run("use tool", "").await.expect("engine should succeed");

    assert_eq!(result.text, "done");
    let requests = requests.lock().unwrap();
    assert_eq!(requests.len(), 2);

    let followup_messages = &requests[1];
    let assistant_message = followup_messages
        .iter()
        .find(|message| message.role == Role::Assistant)
        .expect("assistant message should be present");

    match &assistant_message.content[0] {
        ContentBlock::Thinking { thinking, signature } => {
            assert_eq!(thinking, "need a tool");
            assert_eq!(signature.as_deref(), Some("sig-123"));
        }
        other => panic!("expected thinking block, got {other:?}"),
    }
}

#[tokio::test]
async fn duplicate_tool_names_emit_distinct_tool_use_ids() {
    let turn1 = vec![
        LlmEvent::ToolUse {
            id: "call_a".to_string(),
            name: "Glob".to_string(),
            input: json!({"pattern": "*.rs"}),
            extra: None,
        },
        LlmEvent::ToolUse {
            id: "call_b".to_string(),
            name: "Glob".to_string(),
            input: json!({"pattern": "*.toml"}),
            extra: None,
        },
        LlmEvent::Done {
            stop_reason: StopReason::ToolUse,
            usage: TokenUsage {
                input_tokens: 80,
                output_tokens: 30,
                cache_creation_tokens: 0,
                cache_read_tokens: 0,
            },
        },
    ];
    let turn2 = vec![
        LlmEvent::TextDelta("Done".to_string()),
        LlmEvent::Done {
            stop_reason: StopReason::EndTurn,
            usage: TokenUsage {
                input_tokens: 100,
                output_tokens: 50,
                cache_creation_tokens: 0,
                cache_read_tokens: 0,
            },
        },
    ];

    let provider = Arc::new(MockLlmProvider::with_turns(vec![turn1, turn2]));
    let config = test_config();
    let mut registry = ToolRegistry::new();
    registry.register(Box::new(MockTool::new("Glob", "tool output", false)));
    let output = Arc::new(RecordingOutputSink::default());

    let mut engine = AgentEngine::new_with_provider(provider, config, registry, output.clone(), std::env::temp_dir());
    let result = engine.run("Use Glob twice", "").await.expect("engine should succeed");

    assert_eq!(result.text, "Done");
    assert_eq!(
        *output.tool_calls.lock().unwrap(),
        vec![
            ("call_a".to_string(), "Glob".to_string()),
            ("call_b".to_string(), "Glob".to_string()),
        ]
    );
    assert_eq!(
        *output.tool_results.lock().unwrap(),
        vec![
            ("call_a".to_string(), "Glob".to_string(), false),
            ("call_b".to_string(), "Glob".to_string(), false),
        ]
    );
}

// ---------------------------------------------------------------------------
// test_engine_max_tokens_handling
//
// Verifies that a MaxTokens stop reason triggers one tool-disabled
// continuation request and accumulates usage from both model calls.
// ---------------------------------------------------------------------------
#[tokio::test]
async fn test_engine_max_tokens_handling() {
    let provider = Arc::new(FullRecordingRequestProvider::new(vec![
        vec![
            LlmEvent::TextDelta("partial ".to_string()),
            LlmEvent::Done {
                stop_reason: StopReason::MaxTokens,
                usage: TokenUsage {
                    input_tokens: 200,
                    output_tokens: 100,
                    cache_creation_tokens: 0,
                    cache_read_tokens: 0,
                },
            },
        ],
        vec![
            LlmEvent::TextDelta("finished".to_string()),
            LlmEvent::Done {
                stop_reason: StopReason::EndTurn,
                usage: TokenUsage {
                    input_tokens: 20,
                    output_tokens: 10,
                    cache_creation_tokens: 0,
                    cache_read_tokens: 0,
                },
            },
        ],
    ]));
    let requests = provider.requests();

    let config = test_config();
    let mut registry = ToolRegistry::new();
    registry.register(Box::new(MockTool::new("mock_tool", "tool output", false)));
    let output = silent_output();

    let mut engine = AgentEngine::new_with_provider(provider, config, registry, output, std::env::temp_dir());
    let result = engine
        .run("Give me a long answer", "")
        .await
        .expect("engine should succeed");

    assert_eq!(result.stop_reason, StopReason::EndTurn);
    assert_eq!(result.text, "partial finished");
    assert_eq!(result.turns, 1);
    assert_eq!(result.usage.input_tokens, 220);
    assert_eq!(result.usage.output_tokens, 110);

    let recorded = requests.lock().unwrap();
    assert_eq!(recorded.len(), 2);
    assert_eq!(recorded[1].tool_count, 0);
    let last_message = recorded[1]
        .messages
        .last()
        .expect("finalization request should include control prompt");
    assert_eq!(last_message.role, Role::User);
    assert!(
        matches!(
            &last_message.content[..],
            [ContentBlock::Text { text }] if text.contains("previous response was cut off")
        ),
        "finalization prompt should explain the max tokens continuation"
    );
}

#[tokio::test]
async fn empty_final_gets_one_visible_answer_nudge() {
    let provider = Arc::new(FullRecordingRequestProvider::new(vec![
        vec![LlmEvent::Done {
            stop_reason: StopReason::EndTurn,
            usage: TokenUsage::default(),
        }],
        vec![
            LlmEvent::TextDelta("Visible answer".to_string()),
            LlmEvent::Done {
                stop_reason: StopReason::EndTurn,
                usage: TokenUsage::default(),
            },
        ],
    ]));
    let requests = provider.requests();

    let config = test_config();
    let mut registry = ToolRegistry::new();
    registry.register(Box::new(MockTool::new("mock_tool", "tool output", false)));
    let output = silent_output();

    let mut engine = AgentEngine::new_with_provider(provider, config, registry, output, std::env::temp_dir());
    let result = engine.run("Answer visibly", "").await.expect("engine should succeed");

    assert_eq!(result.text, "Visible answer");
    assert_eq!(result.stop_reason, StopReason::EndTurn);
    // The nudge retry runs as a counted normal turn.
    assert_eq!(result.turns, 2);

    let recorded = requests.lock().unwrap();
    assert_eq!(recorded.len(), 2);
    // The first retry keeps tools available so a model that hid its tool
    // call in reasoning can re-issue it properly.
    assert_eq!(recorded[1].tool_count, 1);
    assert!(
        !contains_empty_assistant_message(&recorded[1].messages),
        "empty-final retry request must not include empty assistant content"
    );
    let last_message = recorded[1]
        .messages
        .last()
        .expect("retry request should include the corrective prompt");
    assert_eq!(last_message.role, Role::User);
    assert!(
        matches!(
            &last_message.content[..],
            [ContentBlock::Text { text }] if text.contains("visible answer text")
        ),
        "empty-final retry prompt should ask for visible answer text"
    );
}

#[tokio::test]
async fn empty_final_retry_can_recover_through_a_tool_call() {
    // Reproduces the reasoning-only turn: the model "answers" with thinking
    // content only (e.g. a tool call written into reasoning), then uses the
    // tool-enabled retry to issue the real tool call and finish the task.
    let provider = Arc::new(FullRecordingRequestProvider::new(vec![
        vec![
            LlmEvent::ThinkingDelta("{\"tool\":\"mock_tool\"}".to_string()),
            LlmEvent::Done {
                stop_reason: StopReason::EndTurn,
                usage: TokenUsage::default(),
            },
        ],
        vec![
            LlmEvent::ToolUse {
                id: "call-1".to_string(),
                name: "mock_tool".to_string(),
                input: json!({}),
                extra: None,
            },
            LlmEvent::Done {
                stop_reason: StopReason::ToolUse,
                usage: TokenUsage::default(),
            },
        ],
        vec![
            LlmEvent::TextDelta("Recovered answer".to_string()),
            LlmEvent::Done {
                stop_reason: StopReason::EndTurn,
                usage: TokenUsage::default(),
            },
        ],
    ]));
    let requests = provider.requests();

    let config = test_config();
    let mut registry = ToolRegistry::new();
    registry.register(Box::new(MockTool::new("mock_tool", "tool output", false)));
    let output = silent_output();

    let mut engine = AgentEngine::new_with_provider(provider, config, registry, output, std::env::temp_dir());
    let result = engine.run("Do the task", "").await.expect("engine should succeed");

    assert_eq!(result.text, "Recovered answer");
    assert_eq!(result.stop_reason, StopReason::EndTurn);

    let recorded = requests.lock().unwrap();
    assert_eq!(recorded.len(), 3);
    assert_eq!(
        recorded[1].tool_count, 1,
        "retry after the reasoning-only turn must keep tools available"
    );
}

#[tokio::test]
async fn empty_final_falls_back_after_one_empty_retry() {
    let dir = tempdir().expect("tempdir should be created");
    // Empty normal turn, empty tool-enabled retry, then an empty tool-less
    // finalization turn — the run must still fall back to visible text.
    let provider = Arc::new(FullRecordingRequestProvider::new(vec![
        vec![LlmEvent::Done {
            stop_reason: StopReason::EndTurn,
            usage: TokenUsage::default(),
        }],
        vec![LlmEvent::Done {
            stop_reason: StopReason::EndTurn,
            usage: TokenUsage::default(),
        }],
        vec![LlmEvent::Done {
            stop_reason: StopReason::EndTurn,
            usage: TokenUsage::default(),
        }],
    ]));
    let requests = provider.requests();

    let mut config = test_config();
    config.session.enabled = true;
    config.session.directory = dir.path().to_string_lossy().into_owned();
    let registry = ToolRegistry::new();
    let output = silent_output();

    let mut engine = AgentEngine::new_with_provider(provider, config, registry, output, std::env::temp_dir());
    engine
        .init_session("test-provider", "/tmp", None)
        .expect("init_session should succeed");
    let result = engine
        .run("Answer visibly", "")
        .await
        .expect("engine should fall back successfully");

    assert_eq!(result.stop_reason, StopReason::EndTurn);
    assert_eq!(result.turns, 2);
    assert!(result.text.contains("finished without visible answer text"));
    assert_eq!(result.finalization_fallback, Some(FinalizationFallback::EmptyFinal));

    let recorded = requests.lock().unwrap();
    assert_eq!(recorded.len(), 3);
    assert_eq!(
        recorded[2].tool_count, 0,
        "final finalization turn after the retry must disable tools"
    );
    drop(recorded);

    let session = SessionManager::new(dir.path().to_path_buf(), 10)
        .load("latest")
        .expect("session should be loadable");
    assert!(
        !contains_empty_assistant_message(&session.messages),
        "empty finalization fallback must not persist empty assistant content"
    );

    let last_message = session
        .messages
        .last()
        .expect("fallback assistant message should be persisted");
    assert_eq!(last_message.role, Role::Assistant);
    assert!(
        matches!(
            &last_message.content[..],
            [ContentBlock::Text { text }] if text == &result.text
        ),
        "fallback assistant message should be text-only"
    );
}

#[tokio::test]
async fn empty_final_fallback_keeps_wire_text_unchanged() {
    #[derive(Default)]
    struct FallbackSink {
        text_deltas: Mutex<Vec<String>>,
        errors: Mutex<Vec<String>>,
    }
    impl OutputSink for FallbackSink {
        fn emit_text_delta(&self, text: &str, _msg_id: &str) {
            self.text_deltas.lock().unwrap().push(text.to_string());
        }
        fn emit_thinking(&self, _: &str, _: &str) {}
        fn emit_tool_call(&self, _: &str, _: &str, _: &str) {}
        fn emit_tool_result(&self, _: &str, _: &str, _: bool, _: &str) {}
        fn emit_stream_start(&self, _: &str) {}
        fn emit_stream_end(&self, _: &str, _: usize, _: u64, _: u64, _: u64, _: u64) {}
        fn emit_error(&self, msg: &str) {
            self.errors.lock().unwrap().push(msg.to_string());
        }
        fn emit_info(&self, _: &str) {}
    }

    let empty_turn = || {
        vec![LlmEvent::Done {
            stop_reason: StopReason::EndTurn,
            usage: TokenUsage::default(),
        }]
    };
    let provider = Arc::new(FullRecordingRequestProvider::new(vec![
        empty_turn(),
        empty_turn(),
        empty_turn(),
    ]));
    let output = Arc::new(FallbackSink::default());

    let mut engine = AgentEngine::new_with_provider(
        provider,
        test_config(),
        ToolRegistry::new(),
        output.clone(),
        std::env::temp_dir(),
    );
    let result = engine
        .run("Answer visibly", "")
        .await
        .expect("engine should fall back successfully");

    assert_eq!(result.finalization_fallback, Some(FinalizationFallback::EmptyFinal));
    assert!(
        output.text_deltas.lock().unwrap().is_empty(),
        "synthetic fallback must not be emitted as streamed text"
    );
    assert_eq!(
        output.errors.lock().unwrap().as_slice(),
        ["The model finished without visible answer text after one retry."],
        "fallback must still surface only through the error channel"
    );
    assert!(
        result
            .text
            .starts_with("The model finished without visible answer text"),
        "AgentResult.text must keep the existing fallback text"
    );
}

#[tokio::test]
async fn turn_budget_finalization_failure_marks_fallback() {
    let provider = Arc::new(FullRecordingRequestProvider::new(vec![
        tool_call_failure_turn("tool-1"),
        vec![LlmEvent::Done {
            stop_reason: StopReason::EndTurn,
            usage: TokenUsage::default(),
        }],
    ]));

    let mut config = test_config();
    config.max_turns = Some(1);

    let mut registry = ToolRegistry::new();
    registry.register(Box::new(MockTool::new("mock_tool", "tool output", false)));

    let mut engine = AgentEngine::new_with_provider(provider, config, registry, silent_output(), std::env::temp_dir());
    let result = engine
        .run("Reach the turn budget", "")
        .await
        .expect("engine should fall back gracefully");

    assert_eq!(result.stop_reason, StopReason::MaxTurns);
    assert_eq!(result.finalization_fallback, Some(FinalizationFallback::TurnBudget));
    assert!(
        result
            .text
            .contains("turn budget before the model produced a final answer")
    );
}

#[tokio::test]
async fn tool_failure_finalization_failure_marks_fallback() {
    let provider = Arc::new(FullRecordingRequestProvider::new(vec![
        tool_call_failure_turn("tool-1"),
        vec![LlmEvent::Done {
            stop_reason: StopReason::EndTurn,
            usage: TokenUsage::default(),
        }],
    ]));

    let mut config = test_config();
    config.max_tool_call_failure_turns = Some(1);

    let mut registry = ToolRegistry::new();
    registry.register(Box::new(MockTool::new("mock_tool", "permission denied", true)));

    let mut engine = AgentEngine::new_with_provider(provider, config, registry, silent_output(), std::env::temp_dir());
    let result = engine
        .run("Keep failing a tool", "")
        .await
        .expect("engine should fall back gracefully");

    assert_eq!(result.stop_reason, StopReason::MaxTurns);
    assert_eq!(result.finalization_fallback, Some(FinalizationFallback::ToolFailure));
    assert!(
        result
            .text
            .contains("Tool execution repeatedly failed without making progress")
    );
}

#[derive(Default)]
struct CapturedLogs {
    events: Mutex<Vec<CapturedLogEvent>>,
}

struct CapturedLogEvent {
    level: String,
    fields: std::collections::HashMap<String, String>,
}

#[derive(Default)]
struct FieldCollector {
    fields: std::collections::HashMap<String, String>,
}

impl tracing::field::Visit for FieldCollector {
    fn record_str(&mut self, field: &tracing::field::Field, value: &str) {
        self.fields.insert(field.name().to_string(), value.to_string());
    }

    fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
        self.fields.insert(
            field.name().to_string(),
            format!("{value:?}").trim_matches('"').to_string(),
        );
    }

    fn record_u64(&mut self, field: &tracing::field::Field, value: u64) {
        self.fields.insert(field.name().to_string(), value.to_string());
    }

    fn record_i64(&mut self, field: &tracing::field::Field, value: i64) {
        self.fields.insert(field.name().to_string(), value.to_string());
    }

    fn record_bool(&mut self, field: &tracing::field::Field, value: bool) {
        self.fields.insert(field.name().to_string(), value.to_string());
    }
}

impl tracing::Subscriber for CapturedLogs {
    fn register_callsite(&self, _metadata: &'static tracing::Metadata<'static>) -> tracing::subscriber::Interest {
        // Tests run in parallel on multiple threads with thread-local
        // subscribers, so never cache interest globally.
        tracing::subscriber::Interest::sometimes()
    }

    fn enabled(&self, _metadata: &tracing::Metadata<'_>) -> bool {
        true
    }

    fn new_span(&self, _span: &tracing::span::Attributes<'_>) -> tracing::span::Id {
        tracing::span::Id::from_u64(1)
    }

    fn record(&self, _span: &tracing::span::Id, _values: &tracing::span::Record<'_>) {}

    fn record_follows_from(&self, _span: &tracing::span::Id, _follows: &tracing::span::Id) {}

    fn event(&self, event: &tracing::Event<'_>) {
        let mut collector = FieldCollector::default();
        event.record(&mut collector);
        self.events.lock().unwrap().push(CapturedLogEvent {
            level: event.metadata().level().to_string(),
            fields: collector.fields,
        });
    }

    fn enter(&self, _span: &tracing::span::Id) {}

    fn exit(&self, _span: &tracing::span::Id) {}
}

#[tokio::test]
async fn finalization_failure_warn_logs_fallback_fields() {
    let empty_turn = || {
        vec![LlmEvent::Done {
            stop_reason: StopReason::EndTurn,
            usage: TokenUsage::default(),
        }]
    };
    let provider = Arc::new(FullRecordingRequestProvider::new(vec![
        empty_turn(),
        empty_turn(),
        empty_turn(),
    ]));
    let logs = Arc::new(CapturedLogs::default());

    let mut engine = AgentEngine::new_with_provider(
        provider,
        test_config(),
        ToolRegistry::new(),
        silent_output(),
        std::env::temp_dir(),
    );
    let guard = tracing::subscriber::set_default(logs.clone());
    let result = engine
        .run("Answer visibly", "")
        .await
        .expect("engine should fall back successfully");
    drop(guard);

    assert_eq!(result.finalization_fallback, Some(FinalizationFallback::EmptyFinal));
    let events = logs.events.lock().unwrap();
    let warn = events
        .iter()
        .find(|event| {
            event.level == "WARN"
                && event
                    .fields
                    .get("message")
                    .is_some_and(|message| message == "provider finalization did not produce a valid final answer")
        })
        .expect("finalization failure warn should be captured");
    assert_eq!(warn.fields.get("fallback_emitted").map(String::as_str), Some("true"));
    let expected_bytes = result.text.len().to_string();
    assert_eq!(
        warn.fields.get("fallback_text_bytes").map(String::as_str),
        Some(expected_bytes.as_str())
    );
    assert_eq!(warn.fields.get("prefix_text_bytes").map(String::as_str), Some("0"));
    assert_eq!(warn.fields.get("retry_available").map(String::as_str), Some("false"));

    let empty_final_warn = events
        .iter()
        .find(|event| {
            event.level == "WARN"
                && event
                    .fields
                    .get("message")
                    .is_some_and(|message| message == "provider turn produced no valid final answer")
        })
        .expect("empty-final warn should be captured");
    assert!(
        empty_final_warn.fields.contains_key("retry_available"),
        "empty-final warn must expose retry_available: {:?}",
        empty_final_warn.fields
    );
}

#[tokio::test]
async fn finalization_failure_warn_logs_prefix_fallback_fields() {
    let provider = Arc::new(FullRecordingRequestProvider::new(vec![
        vec![
            LlmEvent::TextDelta("partial ".to_string()),
            LlmEvent::Done {
                stop_reason: StopReason::MaxTokens,
                usage: TokenUsage::default(),
            },
        ],
        vec![
            LlmEvent::ToolUse {
                id: "bad-tool".to_string(),
                name: "mock_tool".to_string(),
                input: json!({}),
                extra: None,
            },
            LlmEvent::Done {
                stop_reason: StopReason::ToolUse,
                usage: TokenUsage::default(),
            },
        ],
    ]));
    let logs = Arc::new(CapturedLogs::default());
    let mut registry = ToolRegistry::new();
    registry.register(Box::new(MockTool::new("mock_tool", "tool output", false)));

    let mut engine =
        AgentEngine::new_with_provider(provider, test_config(), registry, silent_output(), std::env::temp_dir());
    let guard = tracing::subscriber::set_default(logs.clone());
    let result = engine
        .run("Give me a long answer", "")
        .await
        .expect("engine should fall back successfully");
    drop(guard);

    assert_eq!(result.finalization_fallback, Some(FinalizationFallback::MaxTokens));
    assert_eq!(result.text, "partial ");
    let events = logs.events.lock().unwrap();
    let warn = events
        .iter()
        .find(|event| {
            event.level == "WARN"
                && event
                    .fields
                    .get("message")
                    .is_some_and(|message| message == "provider finalization did not produce a valid final answer")
        })
        .expect("finalization failure warn should be captured");
    assert_eq!(warn.fields.get("fallback_emitted").map(String::as_str), Some("false"));
    assert_eq!(warn.fields.get("prefix_text_bytes").map(String::as_str), Some("8"));
    assert_eq!(warn.fields.get("fallback_text_bytes").map(String::as_str), Some("8"));
    assert_eq!(warn.fields.get("retry_available").map(String::as_str), Some("false"));
}

#[tokio::test]
async fn max_tokens_reasoning_only_retries_once_with_tools_enabled() {
    // BUG-168: a turn whose entire output budget was reasoning (MaxTokens,
    // empty visible text, no tool call) must retry as a normal turn with tools
    // available instead of going straight to the tool-less finalization turn.
    let provider = Arc::new(FullRecordingRequestProvider::new(vec![
        vec![
            LlmEvent::ThinkingDelta("reasoning that consumed the whole output budget".to_string()),
            LlmEvent::Done {
                stop_reason: StopReason::MaxTokens,
                usage: TokenUsage::default(),
            },
        ],
        vec![
            LlmEvent::ToolUse {
                id: "call-1".to_string(),
                name: "mock_tool".to_string(),
                input: json!({}),
                extra: None,
            },
            LlmEvent::Done {
                stop_reason: StopReason::ToolUse,
                usage: TokenUsage::default(),
            },
        ],
        vec![
            LlmEvent::TextDelta("Recovered answer".to_string()),
            LlmEvent::Done {
                stop_reason: StopReason::EndTurn,
                usage: TokenUsage::default(),
            },
        ],
    ]));
    let requests = provider.requests();

    let config = test_config();
    let mut registry = ToolRegistry::new();
    registry.register(Box::new(MockTool::new("mock_tool", "tool output", false)));
    let output = silent_output();

    let mut engine = AgentEngine::new_with_provider(provider, config, registry, output, std::env::temp_dir());
    let result = engine
        .run("Implement the page", "")
        .await
        .expect("engine should succeed");

    assert_eq!(result.text, "Recovered answer");
    assert_eq!(result.stop_reason, StopReason::EndTurn);
    assert_eq!(result.finalization_fallback, None);
    assert_eq!(
        result.turns, 3,
        "initial truncated turn + tool-enabled retry + post-tool answer turn"
    );

    let recorded = requests.lock().unwrap();
    assert_eq!(recorded.len(), 3);
    assert!(recorded[0].tool_count > 0, "normal request should include tools");
    assert_eq!(
        recorded[1].tool_count, 1,
        "reasoning-only MaxTokens retry must keep tools available"
    );
    let retry_message = recorded[1]
        .messages
        .last()
        .expect("retry request should include the continuation prompt");
    assert_eq!(retry_message.role, Role::User);
    assert!(
        matches!(
            &retry_message.content[..],
            [ContentBlock::Text { text }]
                if text.contains("token limit while producing reasoning only")
                    && text.contains("tools available")
        ),
        "reasoning-only retry prompt should ask to continue with tools"
    );
    assert!(
        !matches!(
            &retry_message.content[..],
            [ContentBlock::Text { text }] if text.contains("Do not call any tools")
        ),
        "the tool-enabled retry must not carry the tool-less finalization prompt"
    );
    assert!(
        !contains_empty_assistant_message(&recorded[1].messages),
        "reasoning-only assistant turn must not be persisted as empty assistant content"
    );
}

#[tokio::test]
async fn max_tokens_reasoning_only_retry_is_bounded_to_one_attempt() {
    // Two reasoning-only MaxTokens turns in a row: only the first gets the
    // tool-enabled retry; the second falls back to the tool-less finalization
    // turn (three provider requests total, no infinite retry loop).
    let dir = tempdir().expect("tempdir should be created");
    let provider = Arc::new(FullRecordingRequestProvider::new(vec![
        vec![
            LlmEvent::ThinkingDelta("first reasoning-only budget burn".to_string()),
            LlmEvent::Done {
                stop_reason: StopReason::MaxTokens,
                usage: TokenUsage::default(),
            },
        ],
        vec![
            LlmEvent::ThinkingDelta("second reasoning-only budget burn".to_string()),
            LlmEvent::Done {
                stop_reason: StopReason::MaxTokens,
                usage: TokenUsage::default(),
            },
        ],
        vec![
            LlmEvent::TextDelta("Final visible summary".to_string()),
            LlmEvent::Done {
                stop_reason: StopReason::EndTurn,
                usage: TokenUsage::default(),
            },
        ],
    ]));
    let requests = provider.requests();

    let mut config = test_config();
    config.session.enabled = true;
    config.session.directory = dir.path().to_string_lossy().into_owned();
    let mut registry = ToolRegistry::new();
    registry.register(Box::new(MockTool::new("mock_tool", "tool output", false)));
    let output = silent_output();

    let mut engine = AgentEngine::new_with_provider(provider, config, registry, output, std::env::temp_dir());
    engine
        .init_session("test-provider", "/tmp", None)
        .expect("init_session should succeed");
    let result = engine
        .run("Implement the page", "")
        .await
        .expect("engine should fall back successfully");

    assert_eq!(result.text, "Final visible summary");
    assert_eq!(result.stop_reason, StopReason::EndTurn);
    assert_eq!(result.turns, 2, "truncated turn + one retry");

    let recorded = requests.lock().unwrap();
    assert_eq!(recorded.len(), 3);
    assert_eq!(recorded[1].tool_count, 1, "the single retry keeps tools available");
    assert_eq!(
        recorded[2].tool_count, 0,
        "after the retry is spent, finalization disables tools"
    );
    let finalization_message = recorded[2]
        .messages
        .last()
        .expect("finalization request should include the control prompt");
    assert!(
        matches!(
            &finalization_message.content[..],
            [ContentBlock::Text { text }]
                if text.contains("previous response was cut off")
                    && text.contains("Do not call any tools")
        ),
        "the finalization turn should keep the existing MaxTokens prompt"
    );
    drop(recorded);

    let session = SessionManager::new(dir.path().to_path_buf(), 10)
        .load("latest")
        .expect("session should be loadable");
    assert!(
        !contains_empty_assistant_message(&session.messages),
        "reasoning-only assistant turns must not persist empty assistant content"
    );
}

#[tokio::test]
async fn max_tokens_continuation_does_not_increment_reported_turns() {
    let provider = Arc::new(MockLlmProvider::with_turns(vec![
        vec![
            LlmEvent::TextDelta("partial ".to_string()),
            LlmEvent::Done {
                stop_reason: StopReason::MaxTokens,
                usage: TokenUsage::default(),
            },
        ],
        vec![
            LlmEvent::TextDelta("finished".to_string()),
            LlmEvent::Done {
                stop_reason: StopReason::EndTurn,
                usage: TokenUsage::default(),
            },
        ],
    ]));
    let mut config = test_config();
    config.max_turns = Some(1);
    let registry = ToolRegistry::new();
    let output = silent_output();

    let mut engine = AgentEngine::new_with_provider(provider, config, registry, output, std::env::temp_dir());
    let result = engine
        .run("Give me a long answer", "")
        .await
        .expect("engine should succeed");

    assert_eq!(result.text, "partial finished");
    assert_eq!(result.stop_reason, StopReason::EndTurn);
    assert_eq!(result.turns, 1);
}

#[tokio::test]
async fn max_tokens_finalization_tool_call_falls_back_without_persisting_tool_use() {
    let dir = tempdir().expect("tempdir should be created");
    let provider = Arc::new(FullRecordingRequestProvider::new(vec![
        vec![
            LlmEvent::TextDelta("partial ".to_string()),
            LlmEvent::Done {
                stop_reason: StopReason::MaxTokens,
                usage: TokenUsage::default(),
            },
        ],
        vec![
            LlmEvent::ToolUse {
                id: "bad-tool".to_string(),
                name: "mock_tool".to_string(),
                input: json!({}),
                extra: None,
            },
            LlmEvent::Done {
                stop_reason: StopReason::ToolUse,
                usage: TokenUsage::default(),
            },
        ],
    ]));
    let requests = provider.requests();

    let mut config = test_config();
    config.session.enabled = true;
    config.session.directory = dir.path().to_string_lossy().into_owned();

    let mut registry = ToolRegistry::new();
    registry.register(Box::new(MockTool::new("mock_tool", "tool output", false)));

    let mut engine = AgentEngine::new_with_provider(provider, config, registry, silent_output(), std::env::temp_dir());
    engine
        .init_session("test-provider", "/tmp", None)
        .expect("init_session should succeed");

    let result = engine
        .run("Give me a long answer", "")
        .await
        .expect("engine should fall back successfully");

    assert_eq!(result.stop_reason, StopReason::MaxTokens);
    assert_eq!(result.turns, 1);
    assert_eq!(result.finalization_fallback, Some(FinalizationFallback::MaxTokens));
    assert!(
        !result.text.trim().is_empty(),
        "fallback result text should be non-empty"
    );

    let recorded = requests.lock().unwrap();
    assert_eq!(recorded.len(), 2);
    assert!(
        recorded[0].tool_count > 0,
        "normal request should include registered tools"
    );
    assert_eq!(recorded[1].tool_count, 0);
    drop(recorded);

    let session = SessionManager::new(dir.path().to_path_buf(), 10)
        .load("latest")
        .expect("session should be loadable");
    assert!(
        !session.messages.iter().any(|message| {
            message.role == Role::Assistant
                && message
                    .content
                    .iter()
                    .any(|block| matches!(block, ContentBlock::ToolUse { id, .. } if id == "bad-tool"))
        }),
        "invalid finalization tool call must not be persisted"
    );
    assert!(
        !session
            .messages
            .iter()
            .flat_map(|message| &message.content)
            .any(|block| matches!(
                block,
                ContentBlock::Text { text } if text.contains("previous response was cut off")
            )),
        "temporary finalization control prompt must not be persisted"
    );

    let last_message = session
        .messages
        .last()
        .expect("fallback assistant message should be persisted");
    assert_eq!(last_message.role, Role::Assistant);
    assert!(
        matches!(
            &last_message.content[..],
            [ContentBlock::Text { text }] if text == &result.text
        ),
        "fallback assistant message should be text-only"
    );
}

// ---------------------------------------------------------------------------
// test_engine_message_accumulation
//
// Verifies that consecutive calls to `run` accumulate messages across turns.
// Session persistence is used to observe the messages externally since
// engine.messages is private.
//
// After two independent `run` calls the persisted session must contain
// exactly 4 messages: [user, assistant, user, assistant].
// ---------------------------------------------------------------------------
#[tokio::test]
async fn test_engine_message_accumulation() {
    let dir = tempdir().expect("tempdir should be created");

    // Provider needs two responses (one per run() call)
    let provider = Arc::new(MockLlmProvider::with_turns(vec![
        vec![
            LlmEvent::TextDelta("Response 1".to_string()),
            LlmEvent::Done {
                stop_reason: StopReason::EndTurn,
                usage: TokenUsage {
                    input_tokens: 10,
                    output_tokens: 5,
                    cache_creation_tokens: 0,
                    cache_read_tokens: 0,
                },
            },
        ],
        vec![
            LlmEvent::TextDelta("Response 2".to_string()),
            LlmEvent::Done {
                stop_reason: StopReason::EndTurn,
                usage: TokenUsage {
                    input_tokens: 10,
                    output_tokens: 5,
                    cache_creation_tokens: 0,
                    cache_read_tokens: 0,
                },
            },
        ],
    ]));

    let mut config = test_config();
    config.session.enabled = true;
    config.session.directory = dir.path().to_string_lossy().into_owned();

    let registry = ToolRegistry::new();
    let output = silent_output();

    let mut engine = AgentEngine::new_with_provider(provider, config.clone(), registry, output, std::env::temp_dir());

    // Initialize session so save_session() has a session to persist
    engine
        .init_session("test-provider", "/tmp", None)
        .expect("init_session should succeed");

    engine.run("First message", "").await.expect("first run should succeed");
    engine
        .run("Second message", "")
        .await
        .expect("second run should succeed");

    // Load the persisted session and count accumulated messages
    let session_manager = SessionManager::new(dir.path().to_path_buf(), 10);
    let session = session_manager.load("latest").expect("session should be loadable");

    // Expected layout: user, assistant, user, assistant
    assert_eq!(
        session.messages.len(),
        4,
        "expected 4 messages (user+assistant for each run), got {}",
        session.messages.len()
    );
}

// ---------------------------------------------------------------------------
// test_engine_token_usage_tracking
//
// Verifies that token usage is accumulated correctly across multiple turns.
//   - Turn 1: ToolUse with usage(80 in, 30 out)
//   - Turn 2: EndTurn  with usage(100 in, 50 out)
//   - Expected total: input=180, output=80
// ---------------------------------------------------------------------------
#[tokio::test]
async fn test_engine_token_usage_tracking() {
    let turn1 = vec![
        LlmEvent::ToolUse {
            id: "tool-1".to_string(),
            name: "mock_tool".to_string(),
            input: json!({}),
            extra: None,
        },
        LlmEvent::Done {
            stop_reason: StopReason::ToolUse,
            usage: TokenUsage {
                input_tokens: 80,
                output_tokens: 30,
                cache_creation_tokens: 0,
                cache_read_tokens: 0,
            },
        },
    ];
    let turn2 = vec![
        LlmEvent::TextDelta("Final answer".to_string()),
        LlmEvent::Done {
            stop_reason: StopReason::EndTurn,
            usage: TokenUsage {
                input_tokens: 100,
                output_tokens: 50,
                cache_creation_tokens: 0,
                cache_read_tokens: 0,
            },
        },
    ];

    let provider = Arc::new(MockLlmProvider::with_turns(vec![turn1, turn2]));
    let config = test_config();
    let mut registry = ToolRegistry::new();
    registry.register(Box::new(MockTool::new("mock_tool", "result", false)));
    let output = silent_output();

    let mut engine = AgentEngine::new_with_provider(provider, config, registry, output, std::env::temp_dir());
    let result = engine.run("Do work", "").await.expect("engine should succeed");

    assert_eq!(
        result.usage.input_tokens, 180,
        "input tokens should accumulate across turns"
    );
    assert_eq!(
        result.usage.output_tokens, 80,
        "output tokens should accumulate across turns"
    );
}

// ---------------------------------------------------------------------------
// test_engine_max_turns_runs_one_grace_finalization
//
// Verifies that exhausting max_turns after a tool round gets one tool-disabled
// finalization request before falling back to StopReason::MaxTurns.
// ---------------------------------------------------------------------------
#[tokio::test]
async fn test_engine_max_turns_runs_one_grace_finalization() {
    let provider = Arc::new(FullRecordingRequestProvider::new(vec![
        vec![
            LlmEvent::ToolUse {
                id: "tool-1".to_string(),
                name: "mock_tool".to_string(),
                input: json!({}),
                extra: None,
            },
            LlmEvent::Done {
                stop_reason: StopReason::ToolUse,
                usage: TokenUsage {
                    input_tokens: 50,
                    output_tokens: 20,
                    cache_creation_tokens: 0,
                    cache_read_tokens: 0,
                },
            },
        ],
        vec![
            LlmEvent::TextDelta("Final from existing tool result".to_string()),
            LlmEvent::Done {
                stop_reason: StopReason::EndTurn,
                usage: TokenUsage {
                    input_tokens: 10,
                    output_tokens: 5,
                    cache_creation_tokens: 0,
                    cache_read_tokens: 0,
                },
            },
        ],
    ]));
    let requests = provider.requests();

    let mut config = test_config();
    config.max_turns = Some(1);

    let mut registry = ToolRegistry::new();
    registry.register(Box::new(MockTool::new("mock_tool", "result", false)));
    let output = silent_output();

    let mut engine = AgentEngine::new_with_provider(provider, config, registry, output, std::env::temp_dir());
    let result = engine
        .run("Keep calling tools", "")
        .await
        .expect("engine should succeed with grace finalization");

    assert_eq!(result.stop_reason, StopReason::EndTurn);
    assert_eq!(result.text, "Final from existing tool result");
    assert_eq!(result.turns, 1);

    let recorded = requests.lock().unwrap();
    assert_eq!(recorded.len(), 2);
    assert!(
        recorded[0].tool_count > 0,
        "normal request should include registered tools"
    );
    assert_eq!(recorded[1].tool_count, 0);
    let last_message = recorded[1]
        .messages
        .last()
        .expect("grace finalization request should include control prompt");
    assert_eq!(last_message.role, Role::User);
    assert!(
        matches!(
            &last_message.content[..],
            [ContentBlock::Text { text }] if text.contains("Do not call any more tools")
        ),
        "grace finalization prompt should forbid more tool calls"
    );
}

#[tokio::test]
async fn finalization_requests_can_be_asserted_without_tools() {
    let provider = Arc::new(FullRecordingRequestProvider::new(vec![vec![
        LlmEvent::TextDelta("done".to_string()),
        LlmEvent::Done {
            stop_reason: StopReason::EndTurn,
            usage: TokenUsage::default(),
        },
    ]]));
    let requests = provider.requests();

    let mut engine = AgentEngine::new_with_provider(
        provider,
        test_config(),
        ToolRegistry::new(),
        silent_output(),
        std::env::temp_dir(),
    );
    let result = engine
        .run("Say done", "")
        .await
        .expect("engine should return the final text");

    assert_eq!(result.text, "done");
    let recorded = requests.lock().unwrap();
    assert_eq!(recorded.len(), 1);
    assert_eq!(recorded[0].tool_count, 0);
    assert_eq!(recorded[0].messages.len(), 1);
}

#[tokio::test]
async fn repeated_tool_call_failure_turns_finalize_without_more_tools() {
    let provider = Arc::new(FullRecordingRequestProvider::new(vec![
        tool_call_failure_turn("tool-1"),
        tool_call_failure_turn("tool-2"),
        tool_call_failure_turn("tool-3"),
        vec![
            LlmEvent::TextDelta("The tool is blocked by permission settings.".to_string()),
            LlmEvent::Done {
                stop_reason: StopReason::EndTurn,
                usage: TokenUsage::default(),
            },
        ],
    ]));
    let requests = provider.requests();

    let mut config = test_config();
    config.max_turns = Some(10);

    let mut registry = ToolRegistry::new();
    registry.register(Box::new(MockTool::new("mock_tool", "permission denied", true)));

    let mut engine = AgentEngine::new_with_provider(provider, config, registry, silent_output(), std::env::temp_dir());
    let result = engine
        .run("keep retrying a failing tool", "")
        .await
        .expect("engine should finalize repeated tool-call-failure loops");

    assert_eq!(result.stop_reason, StopReason::EndTurn);
    assert_eq!(result.text, "The tool is blocked by permission settings.");
    assert_eq!(result.turns, 3);

    let recorded = requests.lock().unwrap();
    assert_eq!(recorded.len(), 4);
    assert!(recorded[..3].iter().all(|request| request.tool_count > 0));
    assert_eq!(recorded[3].tool_count, 0);
    assert!(recorded[3].messages.iter().any(|message| {
        message.content.iter().any(|block| {
            matches!(
                block,
                ContentBlock::ToolResult { content, is_error: true, .. }
                    if content.contains("permission denied")
            )
        })
    }));
}

#[tokio::test]
async fn repeated_tool_call_failure_threshold_one_finalizes_immediately() {
    let provider = Arc::new(FullRecordingRequestProvider::new(vec![
        tool_call_failure_turn("tool-1"),
        vec![
            LlmEvent::TextDelta("The tool failed because permission was denied.".to_string()),
            LlmEvent::Done {
                stop_reason: StopReason::EndTurn,
                usage: TokenUsage::default(),
            },
        ],
    ]));
    let requests = provider.requests();

    let mut config = test_config();
    config.max_turns = Some(10);
    config.max_tool_call_failure_turns = Some(1);

    let mut registry = ToolRegistry::new();
    registry.register(Box::new(MockTool::new("mock_tool", "permission denied", true)));

    let mut engine = AgentEngine::new_with_provider(provider, config, registry, silent_output(), std::env::temp_dir());
    let result = engine
        .run("keep retrying a failing tool", "")
        .await
        .expect("engine should finalize repeated tool-call-failure loops");

    assert_eq!(result.stop_reason, StopReason::EndTurn);
    assert_eq!(result.text, "The tool failed because permission was denied.");
    assert_eq!(result.turns, 1);

    let recorded = requests.lock().unwrap();
    assert_eq!(recorded.len(), 2);
    assert!(recorded[0].tool_count > 0);
    assert_eq!(recorded[1].tool_count, 0);
}

#[tokio::test]
async fn repeated_tool_call_failure_disabled_runs_grace_finalization() {
    let provider = Arc::new(FullRecordingRequestProvider::new(vec![
        tool_call_failure_turn("tool-1"),
        tool_call_failure_turn("tool-2"),
        vec![
            LlmEvent::TextDelta("Final after tool-call failures".to_string()),
            LlmEvent::Done {
                stop_reason: StopReason::EndTurn,
                usage: TokenUsage::default(),
            },
        ],
    ]));
    let requests = provider.requests();

    let mut config = test_config();
    config.max_turns = Some(2);
    config.max_tool_call_failure_turns = Some(0);

    let mut registry = ToolRegistry::new();
    registry.register(Box::new(MockTool::new("mock_tool", "permission denied", true)));

    let mut engine = AgentEngine::new_with_provider(provider, config, registry, silent_output(), std::env::temp_dir());
    let result = engine
        .run("keep retrying a failing tool", "")
        .await
        .expect("engine should stop cleanly");

    assert_eq!(result.stop_reason, StopReason::EndTurn);
    assert_eq!(result.text, "Final after tool-call failures");
    assert_eq!(result.turns, 2);

    let recorded = requests.lock().unwrap();
    assert_eq!(recorded.len(), 3);
    assert!(
        recorded[0].tool_count > 0,
        "normal requests should include registered tools"
    );
    assert_eq!(recorded[2].tool_count, 0);
    let last_message = recorded[2]
        .messages
        .last()
        .expect("grace finalization request should include control prompt");
    assert_eq!(last_message.role, Role::User);
    assert!(
        matches!(
            &last_message.content[..],
            [ContentBlock::Text { text }] if text.contains("Do not call any more tools")
        ),
        "grace finalization prompt should forbid more tool calls"
    );
}

#[tokio::test]
async fn repeated_tool_call_malformed_stops_on_default_third_turn() {
    let dir = tempdir().expect("tempdir should be created");
    let provider = Arc::new(RecordingRequestProvider::new(vec![
        tool_call_malformed_turn("bad", "", json!({})),
        tool_call_malformed_turn("bad", "", json!({})),
        tool_call_malformed_turn("bad", "", json!({})),
        vec![
            LlmEvent::TextDelta("should not be requested".to_string()),
            LlmEvent::Done {
                stop_reason: StopReason::EndTurn,
                usage: TokenUsage::default(),
            },
        ],
    ]));
    let requests = provider.requests();

    let mut config = test_config();
    config.max_tool_call_malformed_turns = None;
    config.session.enabled = true;
    config.session.directory = dir.path().to_string_lossy().into_owned();

    let mut engine = AgentEngine::new_with_provider(
        provider,
        config,
        ToolRegistry::new(),
        silent_output(),
        std::env::temp_dir(),
    );
    engine
        .init_session("test-provider", "/tmp", None)
        .expect("init_session should succeed");

    let err = engine
        .run("repeat malformed", "")
        .await
        .expect_err("engine should surface repeated tool-call-malformed loop");

    assert!(matches!(err, AgentError::ToolCallMalformed { count: 3, limit: 3 }));
    assert_eq!(
        requests.lock().unwrap().len(),
        3,
        "fourth provider request must not be sent"
    );

    let session = SessionManager::new(dir.path().to_path_buf(), 10)
        .load("latest")
        .expect("session should be loadable");
    let tool_uses = session
        .messages
        .iter()
        .flat_map(|message| &message.content)
        .filter(|block| matches!(block, ContentBlock::ToolUse { .. }))
        .count();
    let tool_results: Vec<_> = session
        .messages
        .iter()
        .flat_map(|message| &message.content)
        .filter_map(|block| {
            let ContentBlock::ToolResult {
                tool_use_id,
                content,
                is_error,
            } = block
            else {
                return None;
            };
            Some((tool_use_id, content, is_error))
        })
        .collect();

    assert_eq!(tool_uses, 3);
    assert_eq!(tool_results.len(), 3);
    assert!(
        tool_results.iter().all(|(id, content, is_error)| {
            id.as_str() == "bad" && **is_error && content.contains("Malformed tool call: empty function name")
        }),
        "tool-call malformed uses should have paired synthetic error results"
    );
}

#[tokio::test]
async fn repeated_tool_call_malformed_threshold_one_stops_immediately() {
    let provider = Arc::new(RecordingRequestProvider::new(vec![
        tool_call_malformed_turn("bad", "", json!({})),
        tool_call_malformed_turn("bad", "", json!({})),
    ]));
    let requests = provider.requests();

    let mut config = test_config();
    config.max_tool_call_malformed_turns = Some(1);

    let mut engine = AgentEngine::new_with_provider(
        provider,
        config,
        ToolRegistry::new(),
        silent_output(),
        std::env::temp_dir(),
    );
    let err = engine
        .run("repeat malformed", "")
        .await
        .expect_err("engine should surface repeated tool-call-malformed loop");

    assert!(matches!(err, AgentError::ToolCallMalformed { count: 1, limit: 1 }));
    assert_eq!(requests.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn repeated_tool_call_malformed_disabled_runs_grace_finalization() {
    let provider = Arc::new(FullRecordingRequestProvider::new(vec![
        tool_call_malformed_turn("bad", "", json!({})),
        tool_call_malformed_turn("bad", "", json!({})),
        vec![
            LlmEvent::TextDelta("Final after malformed attempts".to_string()),
            LlmEvent::Done {
                stop_reason: StopReason::EndTurn,
                usage: TokenUsage::default(),
            },
        ],
    ]));
    let requests = provider.requests();

    let mut config = test_config();
    config.max_tool_call_malformed_turns = Some(0);
    config.max_turns = Some(2);

    let mut registry = ToolRegistry::new();
    registry.register(Box::new(MockTool::new("mock_tool", "unused", false)));

    let mut engine = AgentEngine::new_with_provider(provider, config, registry, silent_output(), std::env::temp_dir());
    let result = engine
        .run("repeat malformed", "")
        .await
        .expect("engine should stop cleanly");

    assert_eq!(result.stop_reason, StopReason::EndTurn);
    assert_eq!(result.text, "Final after malformed attempts");
    assert_eq!(result.turns, 2);

    let recorded = requests.lock().unwrap();
    assert_eq!(recorded.len(), 3);
    assert!(
        recorded[0].tool_count > 0,
        "normal requests should include registered tools"
    );
    assert_eq!(recorded[2].tool_count, 0);
    let last_message = recorded[2]
        .messages
        .last()
        .expect("grace finalization request should include control prompt");
    assert_eq!(last_message.role, Role::User);
    assert!(
        matches!(
            &last_message.content[..],
            [ContentBlock::Text { text }] if text.contains("Do not call any more tools")
        ),
        "grace finalization prompt should forbid more tool calls"
    );
}

#[tokio::test]
async fn mixed_valid_and_tool_call_malformed_calls_do_not_trip_breaker() {
    let mixed_turn = || {
        vec![
            LlmEvent::ToolUse {
                id: "bad".to_string(),
                name: "".to_string(),
                input: json!({}),
                extra: None,
            },
            LlmEvent::ToolUse {
                id: "ok".to_string(),
                name: "mock_tool".to_string(),
                input: json!({}),
                extra: None,
            },
            LlmEvent::Done {
                stop_reason: StopReason::ToolUse,
                usage: TokenUsage::default(),
            },
        ]
    };
    let provider = Arc::new(RecordingRequestProvider::new(vec![
        mixed_turn(),
        mixed_turn(),
        vec![
            LlmEvent::TextDelta("done".to_string()),
            LlmEvent::Done {
                stop_reason: StopReason::EndTurn,
                usage: TokenUsage::default(),
            },
        ],
    ]));
    let requests = provider.requests();

    let mut config = test_config();
    config.max_tool_call_malformed_turns = Some(1);
    let output = Arc::new(RecordingOutputSink::default());
    let mut registry = ToolRegistry::new();
    registry.register(Box::new(MockTool::new("mock_tool", "tool output", false)));

    let mut engine = AgentEngine::new_with_provider(provider, config, registry, output.clone(), std::env::temp_dir());
    let result = engine
        .run("mixed tool calls", "")
        .await
        .expect("engine should reach final text");

    assert_eq!(result.text, "done");
    assert_eq!(result.turns, 3);
    assert_eq!(requests.lock().unwrap().len(), 3);
    assert_eq!(
        *output.tool_results.lock().unwrap(),
        vec![
            ("bad".to_string(), "".to_string(), true),
            ("ok".to_string(), "mock_tool".to_string(), false),
            ("bad".to_string(), "".to_string(), true),
            ("ok".to_string(), "mock_tool".to_string(), false),
        ]
    );
}

// ---------------------------------------------------------------------------
// test_engine_api_error_handling
//
// Verifies that an LlmEvent::Error propagates as AgentError::ApiError with
// the original error message intact.
// ---------------------------------------------------------------------------
#[tokio::test]
async fn test_engine_api_error_handling() {
    let events = vec![LlmEvent::Error("test error".to_string())];

    let provider = Arc::new(MockLlmProvider::with_events(events));
    let config = test_config();
    let registry = ToolRegistry::new();
    let output = silent_output();

    let mut engine = AgentEngine::new_with_provider(provider, config, registry, output, std::env::temp_dir());
    let err = engine
        .run("Hello", "")
        .await
        .map(|_| panic!("expected error, got Ok"))
        .unwrap_err();

    match err {
        AgentError::ApiError(msg) => assert_eq!(msg, "test error"),
        other => panic!("expected ApiError(\"test error\"), got: {:?}", other),
    }
}

// ---------------------------------------------------------------------------
// Ephemeral prompt (BUG-037 Phase 2): side-effect-free single-turn consult
// ---------------------------------------------------------------------------

#[derive(Default)]
struct EphemeralSink {
    events: Mutex<Vec<String>>,
}

impl EphemeralSink {
    fn clear(&self) {
        self.events.lock().unwrap().clear();
    }

    fn snapshot(&self) -> Vec<String> {
        self.events.lock().unwrap().clone()
    }
}

impl OutputSink for EphemeralSink {
    fn emit_text_delta(&self, text: &str, _msg_id: &str) {
        self.events.lock().unwrap().push(format!("text_delta:{text}"));
    }

    fn emit_thinking(&self, _text: &str, _msg_id: &str) {
        self.events.lock().unwrap().push("thinking".to_string());
    }

    fn emit_tool_call(&self, _tool_use_id: &str, name: &str, _input: &str) {
        self.events.lock().unwrap().push(format!("tool_call:{name}"));
    }

    fn emit_tool_result(&self, _tool_use_id: &str, name: &str, _is_error: bool, _content: &str) {
        self.events.lock().unwrap().push(format!("tool_result:{name}"));
    }

    fn emit_stream_start(&self, _msg_id: &str) {
        self.events.lock().unwrap().push("stream_start".to_string());
    }

    fn emit_stream_end(&self, _msg_id: &str, _: usize, _: u64, _: u64, _: u64, _: u64) {
        self.events.lock().unwrap().push("stream_end".to_string());
    }

    fn emit_error(&self, msg: &str) {
        self.events.lock().unwrap().push(format!("error:{msg}"));
    }

    fn emit_info(&self, msg: &str) {
        self.events.lock().unwrap().push(format!("info:{msg}"));
    }

    fn emit_info_level(&self, level: InfoLevel, msg: &str) {
        self.events.lock().unwrap().push(format!("info_level:{level:?}:{msg}"));
    }

    fn emit_subagent_update(&self, _event: &SubagentUpdateEvent) {
        self.events.lock().unwrap().push("subagent_update".to_string());
    }

    fn emit_subagent_step(&self, _event: &SubagentStepEvent) {
        self.events.lock().unwrap().push("subagent_step".to_string());
    }

    fn emit_background_task_update(&self, _event: &BackgroundTaskUpdateEvent) {
        self.events.lock().unwrap().push("background_task_update".to_string());
    }

    fn emit_hook_event(&self, _event: &HookEventInfo) {
        self.events.lock().unwrap().push("hook_event".to_string());
    }
}

struct CountingTool {
    executions: Arc<AtomicUsize>,
}

#[async_trait]
impl Tool for CountingTool {
    fn name(&self) -> &str {
        "count_tool"
    }

    fn description(&self) -> &str {
        "Counting mock tool"
    }

    fn input_schema(&self) -> Value {
        json!({"type": "object"})
    }

    fn category(&self) -> ToolCategory {
        ToolCategory::Info
    }

    fn is_concurrency_safe(&self, _input: &Value) -> bool {
        true
    }

    async fn execute(&self, _input: Value) -> ToolResult {
        self.executions.fetch_add(1, Ordering::SeqCst);
        ToolResult {
            content: "tool ran".to_string(),
            is_error: false,
        }
    }
}

struct StreamErrorProvider {
    calls: AtomicUsize,
    api_error: Option<&'static str>,
}

#[async_trait]
impl LlmProvider for StreamErrorProvider {
    async fn stream(&self, _request: &LlmRequest) -> Result<mpsc::Receiver<LlmEvent>, ProviderError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        if let Some(message) = self.api_error {
            let (tx, rx) = mpsc::channel(4);
            let _ = tx.send(LlmEvent::Error(message.to_string())).await;
            return Ok(rx);
        }
        Err(ProviderError::Connection("stream down".to_string()))
    }
}

struct BlockingStreamProvider {
    started: Arc<Notify>,
}

#[async_trait]
impl LlmProvider for BlockingStreamProvider {
    async fn stream(&self, _request: &LlmRequest) -> Result<mpsc::Receiver<LlmEvent>, ProviderError> {
        let (tx, rx) = mpsc::channel(4);
        self.started.notify_one();
        tokio::spawn(async move {
            let _ = tx.send(LlmEvent::TextDelta("partial".to_string())).await;
            tokio::time::sleep(std::time::Duration::from_secs(60)).await;
        });
        Ok(rx)
    }
}

fn collect_files(dir: &Path, files: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir).expect("directory should be readable") {
        let path = entry.expect("directory entry should be readable").path();
        if path.is_dir() {
            collect_files(&path, files);
        } else if path.is_file() {
            files.push(path);
        }
    }
}

fn session_files(dir: &Path) -> Vec<(PathBuf, Vec<u8>)> {
    let mut files = Vec::new();
    collect_files(dir, &mut files);
    files.sort();
    files
        .into_iter()
        .map(|path| {
            let bytes = std::fs::read(&path).expect("session file should be readable");
            (path, bytes)
        })
        .collect()
}

fn context_status_tuple(
    status: &aion_agent::context_usage::ContextStatus,
) -> (u32, String, u64, u64, String, u64, u64) {
    (
        status.schema_version,
        status.model.clone(),
        status.context_window,
        status.context_usage,
        format!("{:?}", status.source),
        status.compact_count,
        status.microcompact_count,
    )
}

#[tokio::test]
async fn ephemeral_prompt_has_no_side_effects_and_returns_text() {
    let dir = tempdir().expect("tempdir should be created");
    let provider = Arc::new(FullRecordingRequestProvider::new(vec![
        vec![
            LlmEvent::TextDelta("first answer".to_string()),
            LlmEvent::Done {
                stop_reason: StopReason::EndTurn,
                usage: TokenUsage {
                    input_tokens: 100,
                    output_tokens: 50,
                    ..Default::default()
                },
            },
        ],
        vec![
            LlmEvent::ThinkingDelta("hidden reasoning".to_string()),
            LlmEvent::TextDelta("CONSULT_".to_string()),
            LlmEvent::TextDelta("REPLY".to_string()),
            LlmEvent::Done {
                stop_reason: StopReason::EndTurn,
                usage: TokenUsage {
                    input_tokens: 999,
                    output_tokens: 888,
                    ..Default::default()
                },
            },
        ],
        vec![
            LlmEvent::TextDelta("second answer".to_string()),
            LlmEvent::Done {
                stop_reason: StopReason::EndTurn,
                usage: TokenUsage {
                    input_tokens: 7,
                    output_tokens: 3,
                    ..Default::default()
                },
            },
        ],
    ]));
    let requests = provider.requests();

    let mut config = test_config();
    config.session.enabled = true;
    config.session.directory = dir.path().to_string_lossy().into_owned();
    config.hooks.turn_end = vec![HookDef {
        name: "trace-turn-end".to_string(),
        tool_match: vec![],
        file_match: vec![],
        matcher: None,
        command: "exit 0".to_string(),
        timeout_ms: 5_000,
    }];
    let mut registry = ToolRegistry::new();
    registry.register(Box::new(MockTool::new("mock_tool", "tool output", false)));
    let sink = Arc::new(EphemeralSink::default());

    let mut engine = AgentEngine::new_with_provider(provider, config, registry, sink.clone(), dir.path().to_path_buf());
    engine
        .init_session("test-provider", "/tmp", None)
        .expect("init_session should succeed");
    let first = engine
        .run("seed the history", "m1")
        .await
        .expect("seed run should succeed");
    assert_eq!(first.text, "first answer");

    let turn_id_before = engine.current_turn_id().map(str::to_string);
    let status_before = context_status_tuple(&engine.context_status());
    let files_before = session_files(dir.path());
    assert!(!files_before.is_empty(), "seed run should persist a session file");
    sink.clear();

    let reply = engine
        .run_ephemeral_prompt("consult prompt")
        .await
        .expect("ephemeral prompt should succeed");

    assert_eq!(reply.text, "CONSULT_REPLY");
    assert!(!reply.is_error);
    assert!(
        sink.snapshot().is_empty(),
        "ephemeral prompt must not call any sink method: {:?}",
        sink.snapshot()
    );
    assert_eq!(
        engine.current_turn_id().map(str::to_string),
        turn_id_before,
        "ephemeral prompt must not change the current turn id"
    );
    assert_eq!(
        context_status_tuple(&engine.context_status()),
        status_before,
        "ephemeral prompt must not change context/usage state"
    );
    assert_eq!(
        session_files(dir.path()),
        files_before,
        "ephemeral prompt must not rewrite the session file"
    );

    {
        let recorded = requests.lock().unwrap();
        assert_eq!(
            recorded.len(),
            2,
            "ephemeral prompt must issue exactly one provider request (no compaction or retry)"
        );
        assert_eq!(recorded[0].tool_count, 1, "normal turn advertises registered tools");
        assert_eq!(recorded[1].tool_count, 0, "ephemeral request must advertise no tools");
        assert_eq!(
            recorded[1].messages.len(),
            3,
            "ephemeral request must be the seeded history (user + assistant) plus one prompt message"
        );
        assert_eq!(recorded[1].messages[0].role, Role::User);
        assert_eq!(recorded[1].messages[1].role, Role::Assistant);
        let last = recorded[1].messages.last().expect("ephemeral prompt message");
        assert_eq!(last.role, Role::User);
        assert!(
            matches!(&last.content[..], [ContentBlock::Text { text }] if text == "consult prompt"),
            "ephemeral request must append the prompt as a user message"
        );
    }

    let second = engine
        .run("next prompt", "m2")
        .await
        .expect("second run should succeed");
    assert_eq!(second.text, "second answer");
    assert_eq!(
        second.usage.input_tokens, 107,
        "ephemeral usage must not be added to total_usage"
    );
    assert_eq!(
        second.usage.output_tokens, 53,
        "ephemeral usage must not be added to total_usage"
    );

    {
        let recorded = requests.lock().unwrap();
        assert_eq!(recorded.len(), 3);
        assert!(
            recorded[2].messages.iter().all(|message| {
                message.content.iter().all(|block| {
                    !matches!(
                        block,
                        ContentBlock::Text { text }
                            if text.contains("consult prompt") || text.contains("CONSULT_REPLY")
                    )
                })
            }),
            "ephemeral prompt/reply must never enter conversation history"
        );
    }
    let session = SessionManager::new(dir.path().to_path_buf(), 10)
        .load("latest")
        .expect("session should be loadable");
    let serialized = serde_json::to_string(&session).expect("session should serialize");
    assert!(!serialized.contains("consult prompt"));
    assert!(!serialized.contains("CONSULT_REPLY"));
}

#[tokio::test]
async fn ephemeral_prompt_does_not_run_hooks() {
    let dir = tempdir().expect("tempdir should be created");
    let mut seed_config = test_config();
    seed_config.session.enabled = true;
    seed_config.session.directory = dir.path().to_string_lossy().into_owned();
    let seed_provider = Arc::new(FullRecordingRequestProvider::new(vec![vec![
        LlmEvent::TextDelta("seed answer".to_string()),
        LlmEvent::Done {
            stop_reason: StopReason::EndTurn,
            usage: TokenUsage::default(),
        },
    ]]));
    let mut seed_engine = AgentEngine::new_with_provider(
        seed_provider,
        seed_config,
        ToolRegistry::new(),
        Arc::new(EphemeralSink::default()),
        dir.path().to_path_buf(),
    );
    seed_engine
        .init_session("test-provider", "/tmp", None)
        .expect("init_session should succeed");
    seed_engine.run("seed", "m1").await.expect("seed run should succeed");
    let session = SessionManager::new(dir.path().to_path_buf(), 10)
        .load("latest")
        .expect("session should be loadable");

    let provider = Arc::new(FullRecordingRequestProvider::new(vec![vec![
        LlmEvent::TextDelta("hook-free reply".to_string()),
        LlmEvent::Done {
            stop_reason: StopReason::EndTurn,
            usage: TokenUsage::default(),
        },
    ]]));
    let mut config = test_config();
    config.session.enabled = true;
    config.session.directory = dir.path().to_string_lossy().into_owned();
    config.hooks.user_prompt_submit = vec![HookDef {
        name: "block-prompt".to_string(),
        tool_match: vec![],
        file_match: vec![],
        matcher: None,
        command: "exit 1".to_string(),
        timeout_ms: 5_000,
    }];
    config.hooks.turn_end = vec![HookDef {
        name: "trace-turn-end".to_string(),
        tool_match: vec![],
        file_match: vec![],
        matcher: None,
        command: "exit 0".to_string(),
        timeout_ms: 5_000,
    }];
    config.hooks.pre_compact = vec![HookDef {
        name: "block-compact".to_string(),
        tool_match: vec![],
        file_match: vec![],
        matcher: None,
        command: "exit 1".to_string(),
        timeout_ms: 5_000,
    }];
    let sink = Arc::new(EphemeralSink::default());
    let mut engine = AgentEngine::resume_with_provider(
        provider,
        config,
        ToolRegistry::new(),
        sink.clone(),
        session,
        dir.path().to_path_buf(),
    );
    let reply = engine
        .run_ephemeral_prompt("consult")
        .await
        .expect("ephemeral prompt must bypass user_prompt_submit hooks");
    assert_eq!(reply.text, "hook-free reply");
    assert!(
        sink.snapshot().is_empty(),
        "hooks must not emit hook events during ephemeral prompt: {:?}",
        sink.snapshot()
    );
}

#[tokio::test]
async fn ephemeral_prompt_cancellation_is_isolated_and_propagates_interrupted() {
    let err_provider = Arc::new(StreamErrorProvider {
        calls: AtomicUsize::new(0),
        api_error: None,
    });
    let mut engine = AgentEngine::new_with_provider(
        err_provider.clone(),
        test_config(),
        ToolRegistry::new(),
        Arc::new(EphemeralSink::default()),
        std::env::temp_dir(),
    );
    let cancel = CancelFlag::new();
    cancel.cancel();
    let result = engine.run_ephemeral_prompt_with_cancel("consult", &cancel).await;
    assert!(
        matches!(result, Err(AgentError::Interrupted)),
        "pre-cancelled ephemeral prompt must return Interrupted"
    );
    assert_eq!(
        err_provider.calls.load(Ordering::SeqCst),
        0,
        "a pre-cancelled ephemeral prompt must not call the provider"
    );

    let started = Arc::new(Notify::new());
    let slow_provider = Arc::new(BlockingStreamProvider {
        started: started.clone(),
    });
    let mut engine = AgentEngine::new_with_provider(
        slow_provider,
        test_config(),
        ToolRegistry::new(),
        Arc::new(EphemeralSink::default()),
        std::env::temp_dir(),
    );
    let cancel = Arc::new(CancelFlag::new());
    let cancel_task = {
        let started = started.clone();
        let cancel = cancel.clone();
        async move {
            started.notified().await;
            cancel.cancel();
        }
    };
    let (result, _) = tokio::join!(
        engine.run_ephemeral_prompt_with_cancel("consult", cancel.as_ref()),
        cancel_task
    );
    assert!(
        matches!(result, Err(AgentError::Interrupted)),
        "in-flight cancel must return Interrupted"
    );

    let provider = Arc::new(FullRecordingRequestProvider::new(vec![vec![
        LlmEvent::TextDelta("still answers".to_string()),
        LlmEvent::Done {
            stop_reason: StopReason::EndTurn,
            usage: TokenUsage::default(),
        },
    ]]));
    let mut engine = AgentEngine::new_with_provider(
        provider,
        test_config(),
        ToolRegistry::new(),
        Arc::new(EphemeralSink::default()),
        std::env::temp_dir(),
    );
    let shared = Arc::new(CancelFlag::new());
    shared.cancel();
    engine.set_cancel_flag(shared);
    let reply = engine
        .run_ephemeral_prompt("consult")
        .await
        .expect("ephemeral prompt must not share the engine cancel flag");
    assert_eq!(reply.text, "still answers");
    assert!(
        matches!(engine.run("normal", "m1").await, Err(AgentError::Interrupted)),
        "the shared engine cancel flag must still cancel normal runs"
    );
}

#[tokio::test]
async fn ephemeral_prompt_propagates_provider_errors_without_side_effects() {
    let provider = Arc::new(StreamErrorProvider {
        calls: AtomicUsize::new(0),
        api_error: None,
    });
    let mut engine = AgentEngine::new_with_provider(
        provider.clone(),
        test_config(),
        ToolRegistry::new(),
        Arc::new(EphemeralSink::default()),
        std::env::temp_dir(),
    );
    let status_before = context_status_tuple(&engine.context_status());
    let err = engine
        .run_ephemeral_prompt("consult")
        .await
        .expect_err("provider stream error must propagate");
    match err {
        AgentError::Provider(ProviderError::Connection(message)) => assert_eq!(message, "stream down"),
        other => panic!("expected Provider(Connection), got: {:?}", other),
    }
    assert_eq!(provider.calls.load(Ordering::SeqCst), 1);
    assert_eq!(context_status_tuple(&engine.context_status()), status_before);

    let api_provider = Arc::new(StreamErrorProvider {
        calls: AtomicUsize::new(0),
        api_error: Some("api boom"),
    });
    let mut engine = AgentEngine::new_with_provider(
        api_provider.clone(),
        test_config(),
        ToolRegistry::new(),
        Arc::new(EphemeralSink::default()),
        std::env::temp_dir(),
    );
    let err = engine
        .run_ephemeral_prompt("consult")
        .await
        .expect_err("provider LlmEvent::Error must propagate");
    match err {
        AgentError::ApiError(message) => assert_eq!(message, "api boom"),
        other => panic!("expected ApiError, got: {:?}", other),
    }
    assert_eq!(api_provider.calls.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn ephemeral_prompt_skips_compaction_and_emergency_checks() {
    let provider = Arc::new(FullRecordingRequestProvider::new(vec![
        vec![
            LlmEvent::TextDelta("answer".to_string()),
            LlmEvent::Done {
                stop_reason: StopReason::EndTurn,
                usage: TokenUsage {
                    input_tokens: 5000,
                    output_tokens: 100,
                    ..Default::default()
                },
            },
        ],
        vec![
            LlmEvent::TextDelta("consult".to_string()),
            LlmEvent::Done {
                stop_reason: StopReason::EndTurn,
                usage: TokenUsage {
                    input_tokens: 10,
                    output_tokens: 10,
                    ..Default::default()
                },
            },
        ],
    ]));
    let requests = provider.requests();
    let mut config = test_config();
    config.compact = CompactConfig {
        context_window: 1000,
        output_reserve: 0,
        autocompact_buffer: 0,
        emergency_buffer: 0,
        ..CompactConfig::default()
    };
    let sink = Arc::new(EphemeralSink::default());
    let mut engine = AgentEngine::new_with_provider(
        provider,
        config,
        ToolRegistry::new(),
        sink.clone(),
        std::env::temp_dir(),
    );
    engine
        .run("seed", "m1")
        .await
        .expect("first turn should succeed before context grows");
    let status_before = engine.context_status();
    assert!(
        status_before.context_usage >= 5100,
        "seed usage should exceed the tiny window: {}",
        status_before.context_usage
    );
    assert_eq!(status_before.compact_count, 0);
    sink.clear();

    let reply = engine
        .run_ephemeral_prompt("consult")
        .await
        .expect("ephemeral prompt must skip compaction and emergency checks");
    assert_eq!(reply.text, "consult");
    assert!(!reply.is_error);
    assert!(
        sink.snapshot().is_empty(),
        "no compaction diagnostics may be emitted: {:?}",
        sink.snapshot()
    );
    assert_eq!(
        requests.lock().unwrap().len(),
        2,
        "no summarization request may be issued"
    );
    let status_after = engine.context_status();
    assert_eq!(status_after.context_usage, status_before.context_usage);
    assert_eq!(status_after.compact_count, status_before.compact_count);
    assert_eq!(status_after.microcompact_count, status_before.microcompact_count);
}

#[tokio::test]
async fn ephemeral_prompt_ignores_tool_calls_and_marks_non_final_replies() {
    let executions = Arc::new(AtomicUsize::new(0));
    let provider = Arc::new(FullRecordingRequestProvider::new(vec![
        vec![
            LlmEvent::ToolUse {
                id: "call-1".to_string(),
                name: "count_tool".to_string(),
                input: json!({}),
                extra: None,
            },
            LlmEvent::Done {
                stop_reason: StopReason::ToolUse,
                usage: TokenUsage::default(),
            },
        ],
        vec![
            LlmEvent::TextDelta("cut off".to_string()),
            LlmEvent::Done {
                stop_reason: StopReason::MaxTokens,
                usage: TokenUsage::default(),
            },
        ],
        vec![LlmEvent::Done {
            stop_reason: StopReason::EndTurn,
            usage: TokenUsage::default(),
        }],
    ]));
    let requests = provider.requests();
    let mut registry = ToolRegistry::new();
    registry.register(Box::new(CountingTool {
        executions: executions.clone(),
    }));
    let sink = Arc::new(EphemeralSink::default());
    let mut engine =
        AgentEngine::new_with_provider(provider, test_config(), registry, sink.clone(), std::env::temp_dir());

    let tool_reply = engine
        .run_ephemeral_prompt("prompt 1")
        .await
        .expect("tool-call reply should still return");
    assert_eq!(tool_reply.text, "");
    assert!(tool_reply.is_error, "tool-call replies must be flagged as non-final");
    assert_eq!(
        executions.load(Ordering::SeqCst),
        0,
        "ephemeral prompt must never execute tools"
    );

    let truncated = engine
        .run_ephemeral_prompt("prompt 2")
        .await
        .expect("truncated reply should still return");
    assert_eq!(truncated.text, "cut off");
    assert!(truncated.is_error, "MaxTokens truncation must be flagged as non-final");

    let empty = engine
        .run_ephemeral_prompt("prompt 3")
        .await
        .expect("empty reply should still return");
    assert_eq!(empty.text, "");
    assert!(!empty.is_error, "empty EndTurn is still a clean (empty) reply");

    let recorded = requests.lock().unwrap();
    assert_eq!(recorded.len(), 3);
    assert!(
        recorded.iter().all(|request| request.tool_count == 0),
        "ephemeral requests must advertise no tools"
    );
    assert!(
        sink.snapshot().is_empty(),
        "no sink callbacks for any ephemeral reply: {:?}",
        sink.snapshot()
    );
}
