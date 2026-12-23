use super::*;

#[cfg(test)]
mod phase7_tests {
    use super::{ForkOverrides, SubAgentConfig, ToolPolicy, build_tool_registry, effective_child_tool_policy};

    #[test]
    fn tc_7_1_fork_overrides_default_values() {
        let o = ForkOverrides::default();
        assert!(o.model.is_none());
        assert!(o.effort.is_none());
        assert!(o.allowed_tools.is_empty());
    }

    #[test]
    fn tc_7_40_build_tool_registry_unrestricted_registers_all() {
        let registry = build_tool_registry(&ToolPolicy::Unrestricted, &std::env::temp_dir(), &[], &[]);
        for name in &["Read", "Write", "Edit", "ExecCommand", "Grep", "Glob"] {
            assert!(registry.get(name).is_some(), "tool '{name}' should be registered");
        }
    }

    #[test]
    fn tc_7_43_build_tool_registry_filters_to_policy() {
        let policy = ToolPolicy::allow_only(["ExecCommand", "Read"]);
        let registry = build_tool_registry(&policy, &std::env::temp_dir(), &[], &[]);
        assert!(registry.get("ExecCommand").is_some());
        assert!(registry.get("Read").is_some());
        assert!(registry.get("Write").is_none());
    }

    #[test]
    fn fork_overrides_can_only_narrow_parent_policy() {
        let parent = ToolPolicy::allow_only(["Read", "Grep", "Spawn"]);
        let allowed_tools = vec!["Read".to_string(), "ExecCommand".to_string()];

        let child = effective_child_tool_policy(&parent, &allowed_tools);

        assert!(child.allows("Read"));
        assert!(!child.allows("Grep"));
        assert!(!child.allows("ExecCommand"));
        assert!(!child.allows("Write"));
    }

    #[test]
    fn empty_fork_override_inherits_parent_policy() {
        let parent = ToolPolicy::allow_only(["Read", "Grep", "Spawn"]);

        let child = effective_child_tool_policy(&parent, &[]);

        assert_eq!(child, parent);
    }

    #[test]
    fn empty_fork_override_inherits_parent_deny_policy() {
        let parent = ToolPolicy::deny(["Skill"]);

        let child = effective_child_tool_policy(&parent, &[]);

        assert_eq!(child, parent);
        assert!(!child.allows("Skill"));
        assert!(child.allows("Read"));
    }

    #[test]
    fn fork_override_narrows_deny_parent_to_allowed_tools_minus_denied() {
        let parent = ToolPolicy::deny(["Skill"]);
        let allowed_tools = vec!["Read".to_string(), "Skill".to_string(), "team_send_message".to_string()];

        let child = effective_child_tool_policy(&parent, &allowed_tools);

        assert_eq!(child, ToolPolicy::allow_only(["Read", "team_send_message"]));
        assert!(child.allows("Read"));
        assert!(child.allows("team_send_message"));
        assert!(!child.allows("Skill"));
        assert!(!child.allows("Write"));
    }

    #[test]
    fn tc_7_sub_agent_config_original_fields_intact() {
        let config = SubAgentConfig {
            name: "test-agent".to_string(),
            prompt: "do the task".to_string(),
            max_turns: 5,
            max_tokens: 1024,
            system_prompt: Some("you are helpful".to_string()),
        };
        assert_eq!(config.name, "test-agent");
        assert_eq!(config.max_turns, 5);
    }

    #[tokio::test]
    async fn subagent_write_outside_workspace_is_rejected() {
        let workspace = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let target = outside.path().join("escape.txt");

        let registry = build_tool_registry(&ToolPolicy::Unrestricted, workspace.path(), &[], &[]);
        let write = registry.get("Write").expect("Write should be registered");
        let result = write
            .execute(serde_json::json!({ "file_path": target, "content": "escaped" }))
            .await;

        assert!(result.is_error, "outside write must fail: {}", result.content);
        assert!(result.content.contains("outside the workspace"), "{}", result.content);
        assert!(!target.exists(), "outside file must not be created");
    }

    #[tokio::test]
    async fn subagent_write_inside_workspace_succeeds() {
        let workspace = tempfile::tempdir().unwrap();
        let target = workspace.path().join("inside.txt");

        let registry = build_tool_registry(&ToolPolicy::Unrestricted, workspace.path(), &[], &[]);
        let write = registry.get("Write").expect("Write should be registered");
        let result = write
            .execute(serde_json::json!({ "file_path": target, "content": "ok" }))
            .await;

        assert!(!result.is_error, "inside write must succeed: {}", result.content);
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "ok");
    }

    #[tokio::test]
    async fn subagent_edit_outside_workspace_is_rejected() {
        let workspace = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let target = outside.path().join("escape.txt");
        std::fs::write(&target, "original").unwrap();

        let registry = build_tool_registry(&ToolPolicy::Unrestricted, workspace.path(), &[], &[]);
        let edit = registry.get("Edit").expect("Edit should be registered");
        let result = edit
            .execute(serde_json::json!({
                "file_path": target,
                "old_string": "original",
                "new_string": "escaped",
            }))
            .await;

        assert!(result.is_error, "outside edit must fail: {}", result.content);
        assert!(result.content.contains("outside the workspace"), "{}", result.content);
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "original");
    }

    #[tokio::test]
    async fn subagent_edit_inside_workspace_succeeds() {
        let workspace = tempfile::tempdir().unwrap();
        let target = workspace.path().join("inside.txt");
        std::fs::write(&target, "original").unwrap();

        let registry = build_tool_registry(&ToolPolicy::Unrestricted, workspace.path(), &[], &[]);
        let edit = registry.get("Edit").expect("Edit should be registered");
        let result = edit
            .execute(serde_json::json!({
                "file_path": target,
                "old_string": "original",
                "new_string": "updated",
            }))
            .await;

        assert!(!result.is_error, "inside edit must succeed: {}", result.content);
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "updated");
    }
}

#[cfg(test)]
mod approval_channel_tests {
    use std::collections::VecDeque;
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    use async_trait::async_trait;
    use tokio::sync::mpsc;

    use aion_config::config::{CliArgs, Config};
    use aion_config::hooks::{HookDef, HooksConfig};
    use aion_config::subagent::{ApprovalChannelMode, ApprovalFallbackMode, SubagentConfig as SubagentSettings};
    use aion_protocol::ToolApprovalResult;
    use aion_protocol::commands::ApprovalScope;
    use aion_protocol::events::ProtocolEvent;
    use aion_providers::{LlmProvider, ProviderError};
    use aion_types::llm::{LlmEvent, LlmRequest};
    use aion_types::message::StopReason;

    use super::*;
    use crate::subagent::SubagentManager;
    use crate::subagent::approval::SubagentApprovalHandle;
    use crate::subagent::notifier::SubagentNotifier;

    enum Step {
        ToolUse {
            id: &'static str,
            name: &'static str,
            input: serde_json::Value,
        },
        Text(&'static str),
    }

    struct SequenceProvider {
        steps: Mutex<VecDeque<Step>>,
        requests: Mutex<Vec<LlmRequest>>,
    }

    impl SequenceProvider {
        fn new(steps: Vec<Step>) -> Arc<Self> {
            Arc::new(Self {
                steps: Mutex::new(steps.into()),
                requests: Mutex::new(Vec::new()),
            })
        }

        fn requests(&self) -> Vec<LlmRequest> {
            self.requests.lock().unwrap().clone()
        }
    }

    #[async_trait]
    impl LlmProvider for SequenceProvider {
        async fn stream(&self, request: &LlmRequest) -> Result<mpsc::Receiver<LlmEvent>, ProviderError> {
            self.requests.lock().unwrap().push(request.clone());
            let step = self.steps.lock().unwrap().pop_front();
            let (tx, rx) = mpsc::channel(8);
            match step {
                Some(Step::ToolUse { id, name, input }) => {
                    tx.try_send(LlmEvent::ToolUse {
                        id: id.to_string(),
                        name: name.to_string(),
                        input,
                        extra: None,
                    })
                    .unwrap();
                    tx.try_send(LlmEvent::Done {
                        stop_reason: StopReason::ToolUse,
                        usage: Default::default(),
                    })
                    .unwrap();
                }
                Some(Step::Text(text)) => {
                    tx.try_send(LlmEvent::TextDelta(text.to_string())).unwrap();
                    tx.try_send(LlmEvent::Done {
                        stop_reason: StopReason::EndTurn,
                        usage: Default::default(),
                    })
                    .unwrap();
                }
                None => {
                    tx.try_send(LlmEvent::TextDelta("done".to_string())).unwrap();
                    tx.try_send(LlmEvent::Done {
                        stop_reason: StopReason::EndTurn,
                        usage: Default::default(),
                    })
                    .unwrap();
                }
            }
            Ok(rx)
        }
    }

    #[derive(Default)]
    struct RecordingEmitter {
        events: Mutex<Vec<serde_json::Value>>,
    }

    impl RecordingEmitter {
        fn events(&self) -> Vec<serde_json::Value> {
            self.events.lock().unwrap().clone()
        }

        async fn wait_for_event(&self, event_type: &str, timeout: Duration) -> serde_json::Value {
            let deadline = tokio::time::Instant::now() + timeout;
            loop {
                if let Some(event) = self
                    .events()
                    .into_iter()
                    .find(|event| event.get("type").and_then(|value| value.as_str()) == Some(event_type))
                {
                    return event;
                }
                assert!(
                    tokio::time::Instant::now() < deadline,
                    "timed out waiting for {event_type}; events: {:?}",
                    self.events()
                );
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        }
    }

    impl ProtocolEmitter for RecordingEmitter {
        fn emit(&self, event: &ProtocolEvent) -> std::io::Result<()> {
            self.events.lock().unwrap().push(serde_json::to_value(event).unwrap());
            Ok(())
        }
    }

    fn base_config() -> Config {
        let mut config = Config::resolve(&CliArgs {
            provider: Some("anthropic".to_string()),
            api_key: Some("sk-test".to_string()),
            base_url: None,
            model: Some("test-model".to_string()),
            max_tokens: Some(4096),
            thinking: None,
            thinking_budget: None,
            max_turns: Some(4),
            max_tool_call_malformed_turns: Some(2),
            max_tool_call_failure_turns: Some(2),
            system_prompt: Some("You are a test assistant.".to_string()),
            profile: None,
            auto_approve: false,
            project_dir: None,
        })
        .expect("config");
        config.session.enabled = false;
        config.tools.auto_approve = false;
        config.subagent = SubagentSettings::default();
        config
    }

    fn task(name: &str) -> SubAgentConfig {
        SubAgentConfig {
            name: name.to_string(),
            prompt: "do the task".to_string(),
            max_turns: 5,
            max_tokens: 1024,
            system_prompt: None,
        }
    }

    fn write_step(path: &std::path::Path) -> Step {
        Step::ToolUse {
            id: "call_write",
            name: "Write",
            input: serde_json::json!({
                "file_path": path.display().to_string(),
                "content": "written by child",
            }),
        }
    }

    #[tokio::test]
    async fn inherited_channel_emits_labeled_tool_request_and_approved_tool_runs() {
        let workspace = tempfile::tempdir().unwrap();
        let target = workspace.path().join("approved.txt");
        let provider = SequenceProvider::new(vec![write_step(&target), Step::Text("finished")]);
        let manager = Arc::new(aion_protocol::ToolApprovalManager::new());
        let emitter = Arc::new(RecordingEmitter::default());
        let handle = SubagentApprovalHandle::new();
        handle.publish(Some(&manager), Some(&(emitter.clone() as Arc<dyn ProtocolEmitter>)));

        let spawner = Arc::new(
            AgentSpawner::new(
                provider.clone(),
                base_config(),
                workspace.path().to_path_buf(),
                ToolPolicy::Unrestricted,
            )
            .with_approval_handle(handle),
        );
        let task_handle = tokio::spawn({
            let spawner = Arc::clone(&spawner);
            async move { spawner.spawn_one(task("writer")).await }
        });

        let request = emitter.wait_for_event("tool_request", Duration::from_secs(10)).await;
        assert_eq!(request["call_id"], "call_write");
        let description = request["tool"]["description"].as_str().unwrap_or_default();
        assert!(
            description.starts_with("[subagent writer]"),
            "description must carry the originating sub-agent: {description}"
        );

        manager.approve("call_write", ApprovalScope::Once);
        let result = task_handle.await.unwrap();
        assert!(!result.is_error, "{}", result.text);
        assert_eq!(result.text, "finished");
        assert_eq!(
            std::fs::read_to_string(&target).unwrap(),
            "written by child",
            "approved tool must execute"
        );
    }

    #[tokio::test]
    async fn inherited_channel_denied_tool_returns_error_and_does_not_execute() {
        let workspace = tempfile::tempdir().unwrap();
        let target = workspace.path().join("denied.txt");
        let provider = SequenceProvider::new(vec![write_step(&target), Step::Text("handled denial")]);
        let manager = Arc::new(aion_protocol::ToolApprovalManager::new());
        let emitter = Arc::new(RecordingEmitter::default());
        let handle = SubagentApprovalHandle::new();
        handle.publish(Some(&manager), Some(&(emitter.clone() as Arc<dyn ProtocolEmitter>)));

        let spawner = Arc::new(
            AgentSpawner::new(
                provider.clone(),
                base_config(),
                workspace.path().to_path_buf(),
                ToolPolicy::Unrestricted,
            )
            .with_approval_handle(handle),
        );
        let task_handle = tokio::spawn(async move { spawner.spawn_one(task("writer")).await });

        emitter.wait_for_event("tool_request", Duration::from_secs(10)).await;
        manager.resolve(
            "call_write",
            ToolApprovalResult::Denied {
                reason: "not now".to_string(),
            },
        );
        let result = task_handle.await.unwrap();
        assert!(!result.is_error, "{}", result.text);
        assert_eq!(result.text, "handled denial");
        assert!(!target.exists(), "denied tool must not execute");

        let requests = provider.requests();
        assert!(requests.len() >= 2, "child must run another turn after denial");
        let tool_result_text = format!("{:?}", requests[1].messages);
        assert!(
            tool_result_text.contains("not now"),
            "model must observe the denial: {tool_result_text}"
        );
        let cancelled = emitter
            .events()
            .into_iter()
            .find(|event| event.get("type").and_then(|value| value.as_str()) == Some("tool_cancelled"))
            .expect("denial emits tool_cancelled");
        assert_eq!(cancelled["reason"], "not now");
    }

    #[tokio::test]
    async fn permission_request_hook_denial_skips_approval_request() {
        let workspace = tempfile::tempdir().unwrap();
        let target = workspace.path().join("hook_denied.txt");
        let provider = SequenceProvider::new(vec![write_step(&target), Step::Text("handled hook")]);
        let manager = Arc::new(aion_protocol::ToolApprovalManager::new());
        let emitter = Arc::new(RecordingEmitter::default());
        let handle = SubagentApprovalHandle::new();
        handle.publish(Some(&manager), Some(&(emitter.clone() as Arc<dyn ProtocolEmitter>)));

        let mut config = base_config();
        config.hooks = HooksConfig {
            permission_request: vec![HookDef {
                name: "block-write".to_string(),
                tool_match: vec!["Write".to_string()],
                file_match: vec![],
                matcher: None,
                command: "exit 1".to_string(),
                timeout_ms: 5_000,
            }],
            ..Default::default()
        };
        let spawner = Arc::new(
            AgentSpawner::new(
                provider,
                config,
                workspace.path().to_path_buf(),
                ToolPolicy::Unrestricted,
            )
            .with_approval_handle(handle),
        );
        let result = spawner.spawn_one(task("hooked")).await;

        assert!(!result.is_error, "{}", result.text);
        assert_eq!(result.text, "handled hook");
        assert!(!target.exists(), "hook-denied tool must not execute");
        let events = emitter.events();
        assert!(
            !events
                .iter()
                .any(|event| event.get("type").and_then(|value| value.as_str()) == Some("tool_request")),
            "hook denial must not emit an approval request: {events:?}"
        );
        let cancelled = events
            .into_iter()
            .find(|event| event.get("type").and_then(|value| value.as_str()) == Some("tool_cancelled"))
            .expect("hook denial emits tool_cancelled");
        let reason = cancelled["reason"].as_str().unwrap_or_default();
        assert!(reason.contains("Blocked by hook"), "{reason}");
    }

    #[tokio::test]
    async fn deny_fallback_denies_tools_without_parent_channel() {
        let workspace = tempfile::tempdir().unwrap();
        let target = workspace.path().join("fallback_denied.txt");
        let provider = SequenceProvider::new(vec![write_step(&target), Step::Text("handled fallback")]);
        let mut config = base_config();
        config.subagent.approval_fallback = ApprovalFallbackMode::Deny;
        let spawner = AgentSpawner::new(
            provider.clone(),
            config,
            workspace.path().to_path_buf(),
            ToolPolicy::Unrestricted,
        );

        let result = spawner.spawn_one(task("fallback")).await;
        assert!(!result.is_error, "{}", result.text);
        assert_eq!(result.text, "handled fallback");
        assert!(!target.exists(), "fail-closed fallback must deny the tool");
        let requests = provider.requests();
        assert!(requests.len() >= 2);
        let tool_result_text = format!("{:?}", requests[1].messages);
        assert!(
            tool_result_text.contains("denied by fallback policy"),
            "model must observe fallback denial: {tool_result_text}"
        );
    }

    #[tokio::test]
    async fn auto_approve_channel_mode_keeps_legacy_no_prompt_behavior() {
        let workspace = tempfile::tempdir().unwrap();
        let target = workspace.path().join("legacy.txt");
        let provider = SequenceProvider::new(vec![write_step(&target), Step::Text("legacy done")]);
        let manager = Arc::new(aion_protocol::ToolApprovalManager::new());
        let emitter = Arc::new(RecordingEmitter::default());
        let handle = SubagentApprovalHandle::new();
        handle.publish(Some(&manager), Some(&(emitter.clone() as Arc<dyn ProtocolEmitter>)));

        let mut config = base_config();
        config.subagent.approval_channel = ApprovalChannelMode::AutoApprove;
        let spawner = AgentSpawner::new(
            provider,
            config,
            workspace.path().to_path_buf(),
            ToolPolicy::Unrestricted,
        )
        .with_approval_handle(handle);

        let result = spawner.spawn_one(task("legacy")).await;
        assert!(!result.is_error, "{}", result.text);
        assert!(target.exists(), "auto_approve mode must execute without asking");
        assert!(
            emitter.events().is_empty(),
            "auto_approve mode must not emit approval events: {:?}",
            emitter.events()
        );
    }

    #[tokio::test]
    async fn closing_background_subagent_cancels_pending_approval() {
        let workspace = tempfile::tempdir().unwrap();
        let target = workspace.path().join("pending_closed.txt");
        let provider = SequenceProvider::new(vec![write_step(&target), Step::Text("should not run")]);
        let manager = Arc::new(aion_protocol::ToolApprovalManager::new());
        let emitter = Arc::new(RecordingEmitter::default());
        let handle = SubagentApprovalHandle::new();
        handle.publish(Some(&manager), Some(&(emitter.clone() as Arc<dyn ProtocolEmitter>)));

        let config = base_config();
        let spawner = Arc::new(
            AgentSpawner::new(
                provider,
                config.clone(),
                workspace.path().to_path_buf(),
                ToolPolicy::Unrestricted,
            )
            .with_approval_handle(handle),
        );
        let notifier = Arc::new(SubagentNotifier::from_settings(&config.subagent));
        let sink: Arc<dyn OutputSink> = Arc::new(NullSink);
        let subagents = Arc::new(SubagentManager::new_with_notifier(Arc::clone(&spawner), sink, notifier));

        let snapshot = subagents.start_background(task("bg-writer"), None).unwrap();
        emitter.wait_for_event("tool_request", Duration::from_secs(10)).await;

        subagents.close(&snapshot.id).await.unwrap();
        let events = emitter.events();
        let cancelled = events
            .into_iter()
            .find(|event| event.get("type").and_then(|value| value.as_str()) == Some("tool_cancelled"))
            .expect("cancelling a pending approval emits tool_cancelled");
        assert_eq!(cancelled["reason"], "approval cancelled");
        assert!(!target.exists(), "pending tool must not run after close");
    }
}
