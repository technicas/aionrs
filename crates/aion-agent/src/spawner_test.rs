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
        let registry = build_tool_registry(&ToolPolicy::Unrestricted, &std::env::temp_dir(), &[], &[], 0);
        for name in &["Read", "Write", "Edit", "ExecCommand", "Grep", "Glob"] {
            assert!(registry.get(name).is_some(), "tool '{name}' should be registered");
        }
    }

    #[test]
    fn tc_7_43_build_tool_registry_filters_to_policy() {
        let policy = ToolPolicy::allow_only(["ExecCommand", "Read"]);
        let registry = build_tool_registry(&policy, &std::env::temp_dir(), &[], &[], 0);
        assert!(registry.get("ExecCommand").is_some());
        assert!(registry.get("Read").is_some());
        assert!(registry.get("Write").is_none());
    }

    #[test]
    fn fork_overrides_can_only_narrow_parent_policy() {
        let parent = ToolPolicy::allow_only(["Read", "Grep", "Spawn"]);
        let allowed_tools = vec!["Read".to_string(), "ExecCommand".to_string()];

        let child = effective_child_tool_policy(&parent, Some(&allowed_tools));

        assert!(child.allows("Read"));
        assert!(!child.allows("Grep"));
        assert!(!child.allows("ExecCommand"));
        assert!(!child.allows("Write"));
    }

    #[test]
    fn empty_fork_override_inherits_parent_policy() {
        let parent = ToolPolicy::allow_only(["Read", "Grep", "Spawn"]);

        let child = effective_child_tool_policy(&parent, None);

        assert_eq!(child, parent);
    }

    #[test]
    fn explicit_empty_allow_list_yields_empty_policy() {
        for parent in [
            ToolPolicy::Unrestricted,
            ToolPolicy::deny(["Skill"]),
            ToolPolicy::allow_only(["Read", "Grep"]),
        ] {
            let child = effective_child_tool_policy(&parent, Some(&[]));
            assert_eq!(child, ToolPolicy::allow_only(Vec::<String>::new()));
            for tool in ["Read", "Write", "Edit", "ExecCommand", "Grep", "Glob"] {
                assert!(!child.allows(tool), "empty allow-list must not allow {tool}");
            }
        }
    }

    #[test]
    fn empty_fork_override_inherits_parent_deny_policy() {
        let parent = ToolPolicy::deny(["Skill"]);

        let child = effective_child_tool_policy(&parent, None);

        assert_eq!(child, parent);
        assert!(!child.allows("Skill"));
        assert!(child.allows("Read"));
    }

    #[test]
    fn fork_override_narrows_deny_parent_to_allowed_tools_minus_denied() {
        let parent = ToolPolicy::deny(["Skill"]);
        let allowed_tools = vec!["Read".to_string(), "Skill".to_string(), "team_send_message".to_string()];

        let child = effective_child_tool_policy(&parent, Some(&allowed_tools));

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
            agent_type: None,
        };
        assert_eq!(config.name, "test-agent");
        assert_eq!(config.max_turns, 5);
    }

    #[tokio::test]
    async fn subagent_write_outside_workspace_is_rejected() {
        let workspace = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let target = outside.path().join("escape.txt");

        let registry = build_tool_registry(&ToolPolicy::Unrestricted, workspace.path(), &[], &[], 0);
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

        let registry = build_tool_registry(&ToolPolicy::Unrestricted, workspace.path(), &[], &[], 0);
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

        let registry = build_tool_registry(&ToolPolicy::Unrestricted, workspace.path(), &[], &[], 0);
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

        let registry = build_tool_registry(&ToolPolicy::Unrestricted, workspace.path(), &[], &[], 0);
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
            agent_type: None,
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

#[cfg(test)]
mod agent_profile_tests {
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    use async_trait::async_trait;
    use tokio::sync::mpsc;

    use aion_config::agents::AgentConfig;
    use aion_config::config::Config;
    use aion_config::subagent::SubagentConfig as SubagentSettings;
    use aion_config::subagent::SubagentLimits;
    use aion_providers::{LlmProvider, ProviderError};
    use aion_types::llm::{LlmEvent, LlmRequest};
    use aion_types::message::StopReason;

    use super::*;
    use crate::output::null_sink::NullSink;
    use crate::subagent::SubagentManager;
    use crate::subagent::agents::AgentRegistry;
    use crate::subagent::notifier::SubagentNotifier;
    use crate::subagent::test_support::test_config;

    struct RecordingProvider {
        requests: Mutex<Vec<LlmRequest>>,
    }

    impl RecordingProvider {
        fn new() -> Arc<Self> {
            Arc::new(Self {
                requests: Mutex::new(Vec::new()),
            })
        }

        fn requests(&self) -> Vec<LlmRequest> {
            self.requests.lock().unwrap().clone()
        }
    }

    #[async_trait]
    impl LlmProvider for RecordingProvider {
        async fn stream(&self, request: &LlmRequest) -> Result<mpsc::Receiver<LlmEvent>, ProviderError> {
            self.requests.lock().unwrap().push(request.clone());
            let (tx, rx) = mpsc::channel(4);
            tx.try_send(LlmEvent::TextDelta("done".to_string())).unwrap();
            tx.try_send(LlmEvent::Done {
                stop_reason: StopReason::EndTurn,
                usage: Default::default(),
            })
            .unwrap();
            Ok(rx)
        }
    }

    fn limits() -> SubagentLimits {
        let settings = SubagentSettings::default();
        SubagentLimits::from(&settings)
    }

    fn typed_task(agent_type: Option<&str>) -> SubAgentConfig {
        SubAgentConfig {
            name: "worker".to_string(),
            prompt: "do the task".to_string(),
            max_turns: 5,
            max_tokens: 1024,
            system_prompt: None,
            agent_type: agent_type.map(str::to_string),
        }
    }

    fn config_with_agent(name: &str, agent: AgentConfig) -> Config {
        let mut config = test_config();
        config.system_prompt = Some("PARENT PROMPT".to_string());
        config.agents.insert(name.to_string(), agent);
        config
    }

    fn make_spawner(config: Config, policy: ToolPolicy) -> AgentSpawner {
        AgentSpawner::new(RecordingProvider::new(), config, std::env::temp_dir(), policy)
    }

    fn make_spawner_with_provider(
        provider: Arc<RecordingProvider>,
        config: Config,
        policy: ToolPolicy,
    ) -> AgentSpawner {
        let agents = Arc::new(AgentRegistry::from_config(&config).expect("valid agent config"));
        AgentSpawner::new(provider, config, std::env::temp_dir(), policy).with_agents(agents)
    }

    fn tool_names(policy: &ToolPolicy) -> Vec<String> {
        let registry = build_tool_registry(policy, &std::env::temp_dir(), &[], &[], 0);
        let mut names = registry.tool_names();
        names.sort();
        names
    }

    #[test]
    fn explore_child_registers_only_read_grep_glob() {
        let registry = Arc::new(AgentRegistry::builtin());
        let spawner = make_spawner(test_config(), ToolPolicy::Unrestricted).with_agents(registry);
        let spec = spawner
            .resolve_child_spec(&typed_task(Some("explore")))
            .expect("explore spec");
        assert_eq!(spec.agent_type.as_deref(), Some("explore"));
        assert!(spec.profile.as_ref().is_some_and(|profile| profile.read_only));
        assert_eq!(tool_names(&spec.tool_policy), vec!["Glob", "Grep", "Read"]);
        for denied in ["Write", "Edit", "ExecCommand"] {
            assert!(!spec.tool_policy.allows(denied), "explore must not allow {denied}");
        }
    }

    #[test]
    fn verifier_child_is_read_only() {
        let registry = Arc::new(AgentRegistry::builtin());
        let spawner = make_spawner(test_config(), ToolPolicy::Unrestricted).with_agents(registry);
        let spec = spawner
            .resolve_child_spec(&typed_task(Some("verifier")))
            .expect("verifier spec");
        assert_eq!(spec.agent_type.as_deref(), Some("verifier"));
        assert_eq!(tool_names(&spec.tool_policy), vec!["Glob", "Grep", "Read"]);
        assert!(
            spec.system_prompt
                .as_deref()
                .is_some_and(|prompt| prompt.contains("Independent verification"))
        );
    }

    #[test]
    fn typed_policy_intersects_parent_allow_and_deny() {
        let registry = Arc::new(AgentRegistry::builtin());

        let parent = ToolPolicy::allow_only(["Read", "Grep", "Write", "Glob"]);
        let spawner = make_spawner(test_config(), parent).with_agents(Arc::clone(&registry));
        let spec = spawner.resolve_child_spec(&typed_task(Some("explore"))).unwrap();
        assert_eq!(tool_names(&spec.tool_policy), vec!["Glob", "Grep", "Read"]);

        let parent = ToolPolicy::deny(["Grep"]);
        let spawner = make_spawner(test_config(), parent).with_agents(registry);
        let spec = spawner.resolve_child_spec(&typed_task(Some("explore"))).unwrap();
        assert_eq!(tool_names(&spec.tool_policy), vec!["Glob", "Read"]);

        // Custom allow lists are still intersected with the parent policy.
        let config = config_with_agent(
            "fixer",
            AgentConfig {
                tools: Some(vec!["Read".to_string(), "Edit".to_string(), "Write".to_string()]),
                ..Default::default()
            },
        );
        let agents = Arc::new(AgentRegistry::from_config(&config).unwrap());
        let parent = ToolPolicy::deny(["Write", "Edit"]);
        let spawner = make_spawner(config, parent).with_agents(agents);
        let spec = spawner.resolve_child_spec(&typed_task(Some("fixer"))).unwrap();
        assert_eq!(tool_names(&spec.tool_policy), vec!["Read"]);
    }

    #[test]
    fn type_cannot_grant_tools_denied_by_parent() {
        let config = config_with_agent(
            "fixer",
            AgentConfig {
                tools: Some(vec![
                    "Read".to_string(),
                    "Write".to_string(),
                    "Edit".to_string(),
                    "ExecCommand".to_string(),
                ]),
                deny_tools: Some(vec!["ExecCommand".to_string()]),
                ..Default::default()
            },
        );
        let agents = Arc::new(AgentRegistry::from_config(&config).unwrap());
        let spawner = make_spawner(config, ToolPolicy::allow_only(["Read", "Edit"])).with_agents(agents);
        let spec = spawner.resolve_child_spec(&typed_task(Some("fixer"))).unwrap();
        assert!(spec.tool_policy.allows("Read"));
        assert!(spec.tool_policy.allows("Edit"));
        assert!(!spec.tool_policy.allows("Write"), "parent allow-list wins");
        assert!(!spec.tool_policy.allows("ExecCommand"), "custom deny_tools wins");
        assert_eq!(tool_names(&spec.tool_policy), vec!["Edit", "Read"]);
    }

    #[tokio::test]
    async fn typed_child_uses_type_model_override() {
        let config = config_with_agent(
            "fixer",
            AgentConfig {
                model: Some("override-model".to_string()),
                system_prompt: Some("FIXER ROLE PROMPT".to_string()),
                ..Default::default()
            },
        );
        let provider = RecordingProvider::new();
        let spawner = make_spawner_with_provider(Arc::clone(&provider), config, ToolPolicy::Unrestricted);
        let spec = spawner.resolve_child_spec(&typed_task(Some("fixer"))).unwrap();
        assert_eq!(spec.model.as_deref(), Some("override-model"));
        assert_eq!(spec.agent_type.as_deref(), Some("fixer"));

        let result = spawner.spawn_one(typed_task(Some("fixer"))).await;
        assert!(!result.is_error, "{}", result.text);
        let request = &provider.requests()[0];
        assert_eq!(request.model, "override-model");
        assert!(request.system.contains("PARENT PROMPT"), "{}", request.system);
        assert!(request.system.contains("FIXER ROLE PROMPT"), "{}", request.system);

        let builtin = AgentRegistry::builtin().resolve("explore").unwrap().clone();
        assert!(builtin.model.is_none(), "explore inherits the parent model");
    }

    #[test]
    fn typed_child_appends_role_prompt_to_parent_prompt() {
        let registry = Arc::new(AgentRegistry::builtin());
        let mut config = test_config();
        config.system_prompt = Some("PARENT PROMPT".to_string());
        let spawner = make_spawner(config, ToolPolicy::Unrestricted).with_agents(registry);

        let explore = spawner.resolve_child_spec(&typed_task(Some("explore"))).unwrap();
        let prompt = explore.system_prompt.as_deref().unwrap();
        assert!(prompt.starts_with("PARENT PROMPT\n\n"), "{prompt}");
        assert!(prompt.contains("# Read-only exploration"), "{prompt}");

        let custom = config_with_agent(
            "auditor",
            AgentConfig {
                read_only: Some(true),
                system_prompt: Some("AUDIT ONLY THE GIVEN FILES".to_string()),
                ..Default::default()
            },
        );
        let agents = Arc::new(AgentRegistry::from_config(&custom).unwrap());
        let spawner = make_spawner(custom, ToolPolicy::Unrestricted).with_agents(agents);
        let spec = spawner.resolve_child_spec(&typed_task(Some("auditor"))).unwrap();
        let prompt = spec.system_prompt.as_deref().unwrap();
        assert!(prompt.starts_with("PARENT PROMPT"), "{prompt}");
        assert!(prompt.contains("This agent is read-only:"), "{prompt}");
        assert!(prompt.contains("AUDIT ONLY THE GIVEN FILES"), "{prompt}");
    }

    #[test]
    fn typed_role_prompt_not_added_to_general() {
        let registry = Arc::new(AgentRegistry::builtin());
        let spawner = make_spawner(test_config(), ToolPolicy::Unrestricted).with_agents(registry);
        let general = spawner.resolve_child_spec(&typed_task(Some("general"))).unwrap();
        assert!(general.agent_type.is_none());
        assert!(general.profile.is_none());
        assert!(
            general.system_prompt.is_none(),
            "general inherits the parent prompt unchanged"
        );
    }

    #[test]
    fn general_child_matches_legacy_setup() {
        let spawner = make_spawner(test_config(), ToolPolicy::Unrestricted);
        let untyped = spawner.resolve_child_spec(&typed_task(None)).unwrap();
        let explicit = spawner.resolve_child_spec(&typed_task(Some("GENERAL"))).unwrap();
        for spec in [&untyped, &explicit] {
            assert!(spec.agent_type.is_none());
            assert!(spec.profile.is_none());
            assert!(spec.model.is_none());
            assert!(spec.system_prompt.is_none());
            assert_eq!(spec.max_turns, 5);
            assert_eq!(spec.max_tokens, 1024);
            assert_eq!(
                spec.tool_policy,
                effective_child_tool_policy(&ToolPolicy::Unrestricted, None)
            );
            assert_eq!(
                tool_names(&spec.tool_policy),
                vec!["Edit", "ExecCommand", "Glob", "Grep", "Read", "Write"]
            );
        }

        // Explicit approval for ExecCommand still removes it for every type.
        let mut config = test_config();
        config.tools.exec_command_requires_explicit_approval = true;
        let spawner = make_spawner(config, ToolPolicy::Unrestricted);
        let spec = spawner.resolve_child_spec(&typed_task(None)).unwrap();
        assert!(!spec.tool_policy.allows("ExecCommand"));
    }

    #[tokio::test]
    async fn background_engine_applies_type_profile_and_prompt() {
        let provider = RecordingProvider::new();
        let mut typed = test_config();
        typed.system_prompt = Some("PARENT PROMPT".to_string());
        let agents = Arc::new(AgentRegistry::builtin());
        let spawner = Arc::new(
            AgentSpawner::new(
                provider.clone(),
                typed.clone(),
                std::env::temp_dir(),
                ToolPolicy::Unrestricted,
            )
            .with_agents(agents),
        );
        let notifier = Arc::new(SubagentNotifier::from_settings(&typed.subagent));
        let sink: Arc<dyn OutputSink> = Arc::new(NullSink);
        let manager = Arc::new(SubagentManager::new_with_notifier(spawner, sink, notifier));

        let mut explore = typed_task(Some("explore"));
        explore.max_turns = 50;
        let snapshot = manager.start_background(explore, None).unwrap();
        assert_eq!(snapshot.agent_type.as_deref(), Some("explore"));

        let waited = manager
            .wait(Some(vec![snapshot.id.clone()]), false, Duration::from_secs(5))
            .await
            .unwrap();
        assert_eq!(waited[0].status, aion_protocol::events::SubagentStatus::Completed);
        assert_eq!(waited[0].agent_type.as_deref(), Some("explore"));

        let request = &provider.requests()[0];
        assert!(request.system.contains("PARENT PROMPT"), "{}", request.system);
        assert!(request.system.contains("# Read-only exploration"), "{}", request.system);
        let mut tool_names: Vec<&str> = request.tools.iter().map(|tool| tool.name.as_str()).collect();
        tool_names.sort();
        assert_eq!(tool_names, vec!["Glob", "Grep", "Read"]);
        manager.close_all_and_wait().await;
    }

    #[test]
    fn type_max_turns_default_applies_when_task_omits_it() {
        let registry = AgentRegistry::builtin();
        let explore = registry.resolve("explore").unwrap();
        assert_eq!(explore.default_max_turns(&limits()), 50);
        let verifier = registry.resolve("verifier").unwrap();
        assert_eq!(verifier.default_max_turns(&limits()), 50);
        let general = registry.resolve("general").unwrap();
        assert_eq!(general.default_max_turns(&limits()), 200);

        let config = config_with_agent(
            "fixer",
            AgentConfig {
                max_turns: Some(80),
                max_output_tokens: Some(2048),
                ..Default::default()
            },
        );
        let registry = AgentRegistry::from_config(&config).unwrap();
        let fixer = registry.resolve("fixer").unwrap();
        assert_eq!(fixer.default_max_turns(&limits()), 80);
        assert_eq!(fixer.default_max_output_tokens(&limits()), 2048);
    }

    #[test]
    fn custom_agent_explicit_empty_tools_registers_no_tools() {
        for parent in [
            ToolPolicy::Unrestricted,
            ToolPolicy::deny(["Skill"]),
            ToolPolicy::allow_only(["Read", "Grep"]),
        ] {
            let config = config_with_agent(
                "empty",
                AgentConfig {
                    tools: Some(Vec::new()),
                    ..Default::default()
                },
            );
            let agents = Arc::new(AgentRegistry::from_config(&config).unwrap());
            let spawner = make_spawner(config, parent).with_agents(agents);
            let spec = spawner.resolve_child_spec(&typed_task(Some("empty"))).unwrap();
            let names = tool_names(&spec.tool_policy);
            assert!(names.is_empty(), "tools=[] must allow no tools, got {names:?}");
            for tool in ["Read", "Write", "Edit", "ExecCommand", "Grep", "Glob", "Spawn"] {
                assert!(!spec.tool_policy.allows(tool), "tools=[] must not allow {tool}");
            }
            assert_eq!(spec.agent_type.as_deref(), Some("empty"));
        }

        // read_only with tools=[] stays an empty tool set as well.
        let config = config_with_agent(
            "empty-readonly",
            AgentConfig {
                tools: Some(Vec::new()),
                read_only: Some(true),
                ..Default::default()
            },
        );
        let agents = Arc::new(AgentRegistry::from_config(&config).unwrap());
        let spawner = make_spawner(config, ToolPolicy::Unrestricted).with_agents(agents);
        let spec = spawner.resolve_child_spec(&typed_task(Some("empty-readonly"))).unwrap();
        assert!(tool_names(&spec.tool_policy).is_empty());
    }

    #[test]
    fn custom_agent_without_tools_inherits_parent() {
        let config = config_with_agent(
            "inherits",
            AgentConfig {
                description: Some("Inherits the parent tool policy".to_string()),
                ..Default::default()
            },
        );
        let agents = Arc::new(AgentRegistry::from_config(&config).unwrap());
        let parent = ToolPolicy::allow_only(["Read", "Grep", "Write"]);
        let spawner = make_spawner(config, parent.clone()).with_agents(agents);
        let spec = spawner.resolve_child_spec(&typed_task(Some("inherits"))).unwrap();
        assert_eq!(tool_names(&spec.tool_policy), vec!["Grep", "Read", "Write"]);
        assert_eq!(spec.tool_policy, parent);

        // deny_tools still narrows an inherited policy.
        let config = config_with_agent(
            "inherits-denied",
            AgentConfig {
                deny_tools: Some(vec!["Write".to_string()]),
                ..Default::default()
            },
        );
        let agents = Arc::new(AgentRegistry::from_config(&config).unwrap());
        let spawner = make_spawner(config, ToolPolicy::Unrestricted).with_agents(agents);
        let spec = spawner
            .resolve_child_spec(&typed_task(Some("inherits-denied")))
            .unwrap();
        assert!(!spec.tool_policy.allows("Write"));
        assert!(spec.tool_policy.allows("Read"));
    }

    #[test]
    fn custom_tools_cannot_widen_parent() {
        let config = config_with_agent(
            "fixer",
            AgentConfig {
                tools: Some(vec![
                    "Read".to_string(),
                    "Write".to_string(),
                    "Edit".to_string(),
                    "ExecCommand".to_string(),
                ]),
                ..Default::default()
            },
        );
        let agents = Arc::new(AgentRegistry::from_config(&config).unwrap());
        let spawner = make_spawner(config, ToolPolicy::allow_only(["Read", "Edit"])).with_agents(agents);
        let spec = spawner.resolve_child_spec(&typed_task(Some("fixer"))).unwrap();
        assert_eq!(tool_names(&spec.tool_policy), vec!["Edit", "Read"]);
        assert!(!spec.tool_policy.allows("Write"));
        assert!(!spec.tool_policy.allows("ExecCommand"));
    }
}

#[cfg(test)]
mod fork_spawner_tests {
    use std::collections::VecDeque;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    use async_trait::async_trait;
    use serde_json::{Value, json};
    use tokio::sync::mpsc;

    use aion_config::compat::ProviderCompat;
    use aion_protocol::ToolApprovalManager;
    use aion_protocol::commands::ApprovalScope;
    use aion_protocol::events::ProtocolEvent;
    use aion_protocol::writer::ProtocolEmitter;
    use aion_providers::{LlmProvider, ProviderError};
    use aion_tools::Tool;
    use aion_tools::background::BackgroundTaskManager;
    use aion_tools::exec_command::ExecCommandTool;
    use aion_tools::registry::ToolRegistry;
    use aion_types::llm::{LlmEvent, LlmRequest};
    use aion_types::message::{ContentBlock, Message, Role, StopReason};
    use aion_types::tool::ToolResult;

    use super::*;
    use crate::cancel::CancelFlag;
    use crate::output::null_sink::NullSink;
    use crate::subagent::approval::SubagentApprovalHandle;
    use crate::subagent::fork::ForkSnapshot;
    use crate::subagent::test_support::test_config;

    enum Step {
        ToolUse {
            id: &'static str,
            name: &'static str,
            input: Value,
        },
        Text(&'static str),
    }

    struct StepProvider {
        steps: Mutex<VecDeque<Step>>,
        requests: Mutex<Vec<LlmRequest>>,
    }

    impl StepProvider {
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
    impl LlmProvider for StepProvider {
        async fn stream(&self, request: &LlmRequest) -> Result<mpsc::Receiver<LlmEvent>, ProviderError> {
            self.requests.lock().unwrap().push(request.clone());
            let step = self.steps.lock().unwrap().pop_front().unwrap_or(Step::Text("done"));
            let (tx, rx) = mpsc::channel(8);
            match step {
                Step::ToolUse { id, name, input } => {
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
                Step::Text(text) => {
                    tx.try_send(LlmEvent::TextDelta(text.to_string())).unwrap();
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

    struct StubTool {
        name: &'static str,
        calls: Arc<AtomicUsize>,
    }

    #[async_trait]
    impl Tool for StubTool {
        fn name(&self) -> &str {
            self.name
        }

        fn description(&self) -> &str {
            "stub tool"
        }

        fn input_schema(&self) -> Value {
            json!({"type": "object"})
        }

        fn is_concurrency_safe(&self, _input: &Value) -> bool {
            true
        }

        async fn execute(&self, _input: Value) -> ToolResult {
            self.calls.fetch_add(1, Ordering::SeqCst);
            ToolResult {
                content: format!("{} ok", self.name),
                is_error: false,
            }
        }

        fn category(&self) -> aion_protocol::events::ToolCategory {
            aion_protocol::events::ToolCategory::Info
        }
    }

    fn stub(name: &'static str) -> (Box<StubTool>, Arc<AtomicUsize>) {
        let calls = Arc::new(AtomicUsize::new(0));
        (
            Box::new(StubTool {
                name,
                calls: Arc::clone(&calls),
            }),
            calls,
        )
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
                    .find(|event| event.get("type").and_then(Value::as_str) == Some(event_type))
                {
                    return event;
                }
                assert!(
                    tokio::time::Instant::now() < deadline,
                    "timed out waiting for {event_type}"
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

    fn fork_task() -> SubAgentConfig {
        SubAgentConfig {
            name: "forker".to_string(),
            prompt: "do fork work".to_string(),
            max_turns: 5,
            max_tokens: 1024,
            system_prompt: None,
            agent_type: Some("fork".to_string()),
        }
    }

    fn snapshot(
        system_prompt: &str,
        model: &str,
        tool_policy: ToolPolicy,
        tools: ToolRegistry,
        messages: Vec<Message>,
    ) -> ForkSnapshot {
        ForkSnapshot {
            system_prompt: system_prompt.to_string(),
            messages,
            model: model.to_string(),
            tool_policy,
            tools,
            max_tokens: Some(4096),
            thinking: None,
            compat: ProviderCompat::anthropic_defaults(),
            parent_context_usage: 123,
        }
    }

    fn user_message(text: &str) -> Message {
        Message::new(Role::User, vec![ContentBlock::Text { text: text.to_string() }])
    }

    #[test]
    fn resolve_child_spec_rejects_fork() {
        let spawner = AgentSpawner::new(
            StepProvider::new(vec![]),
            test_config(),
            std::env::temp_dir(),
            ToolPolicy::Unrestricted,
        );
        let error = spawner
            .resolve_child_spec(&fork_task())
            .err()
            .expect("fork must not use the six-tool child path");
        assert_eq!(error, "fork agents require the fork path");
    }

    #[tokio::test]
    async fn build_fork_engine_inherits_prompt_model_and_policy() {
        let provider = StepProvider::new(vec![Step::Text("fork done")]);
        let mut config = test_config();
        config.system_prompt = Some("PARENT CONFIG PROMPT".to_string());
        let workspace = tempfile::tempdir().unwrap();
        let mut tools = ToolRegistry::new();
        tools.register(stub("Read").0);
        tools.register(stub("Spawn").0);
        let policy = ToolPolicy::deny(["Spawn"]);
        let snapshot = snapshot(
            "SNAPSHOT SYSTEM PROMPT",
            "snapshot-model",
            policy.clone(),
            tools,
            vec![user_message("inherited context")],
        );
        let spawner = AgentSpawner::new(
            provider.clone(),
            config,
            workspace.path().to_path_buf(),
            ToolPolicy::Unrestricted,
        );
        let mut engine =
            spawner.build_fork_engine(&fork_task(), &snapshot, Arc::new(CancelFlag::new()), Arc::new(NullSink));
        let result = engine.run(&snapshot.first_user_message("do fork work"), "m1").await;
        assert!(result.is_ok(), "fork run should succeed");
        let request = &provider.requests()[0];
        assert_eq!(request.model, "snapshot-model");
        assert_eq!(request.system, "SNAPSHOT SYSTEM PROMPT");
        assert_eq!(request.max_tokens, Some(4096), "fork inherits snapshot max_tokens");
        assert_eq!(request.messages[0].role, Role::User);
        let first_text = match &request.messages[0].content[0] {
            ContentBlock::Text { text } => text.as_str(),
            _ => panic!("expected text block"),
        };
        assert_eq!(first_text, "inherited context");
        let tool_names: Vec<&str> = request.tools.iter().map(|tool| tool.name.as_str()).collect();
        assert_eq!(tool_names, vec!["Read"], "snapshot policy filters defs");
    }

    #[tokio::test]
    async fn build_fork_engine_approval_inherits_parent_channel() {
        let provider = StepProvider::new(vec![
            Step::ToolUse {
                id: "call_write",
                name: "Write",
                input: json!({}),
            },
            Step::Text("approved done"),
        ]);
        let mut config = test_config();
        config.tools.auto_approve = false;
        let workspace = tempfile::tempdir().unwrap();
        let mut tools = ToolRegistry::new();
        tools.register(stub("Write").0);
        let snapshot = snapshot(
            "SNAPSHOT SYSTEM PROMPT",
            "snapshot-model",
            ToolPolicy::Unrestricted,
            tools,
            vec![user_message("history")],
        );

        let manager = Arc::new(ToolApprovalManager::new());
        let emitter = Arc::new(RecordingEmitter::default());
        let handle = SubagentApprovalHandle::new();
        handle.publish(Some(&manager), Some(&(emitter.clone() as Arc<dyn ProtocolEmitter>)));
        let spawner = AgentSpawner::new(
            provider,
            config,
            workspace.path().to_path_buf(),
            ToolPolicy::Unrestricted,
        )
        .with_approval_handle(handle);
        let mut engine =
            spawner.build_fork_engine(&fork_task(), &snapshot, Arc::new(CancelFlag::new()), Arc::new(NullSink));
        let runner = tokio::spawn(async move {
            let message = snapshot.first_user_message("write something");
            engine.run(&message, "m-approval").await
        });

        let request = emitter.wait_for_event("tool_request", Duration::from_secs(10)).await;
        assert_eq!(request["call_id"], "call_write");
        let description = request["tool"]["description"].as_str().unwrap_or_default();
        assert!(
            description.starts_with("[subagent forker]"),
            "fork approval request must carry the originating sub-agent prefix: {description}"
        );
        manager.approve("call_write", ApprovalScope::Once);
        let result = runner.await.unwrap().expect("fork run completes");
        assert_eq!(result.text, "approved done");
    }

    #[tokio::test]
    async fn build_fork_engine_denies_spawn_and_management_tools() {
        let provider = StepProvider::new(vec![
            Step::ToolUse {
                id: "call_list",
                name: "ListAgents",
                input: json!({}),
            },
            Step::ToolUse {
                id: "call_spawn",
                name: "Spawn",
                input: json!({}),
            },
            Step::ToolUse {
                id: "call_stop",
                name: "TaskStop",
                input: json!({}),
            },
            Step::Text("denied done"),
        ]);
        let workspace = tempfile::tempdir().unwrap();
        let mut tools = ToolRegistry::new();
        let (list, list_calls) = stub("ListAgents");
        let (spawn, spawn_calls) = stub("Spawn");
        let (stop, stop_calls) = stub("TaskStop");
        tools.register(list);
        tools.register(spawn);
        tools.register(stop);
        let snapshot = snapshot(
            "SYS",
            "m",
            ToolPolicy::Unrestricted,
            tools,
            vec![user_message("history")],
        );
        let spawner = AgentSpawner::new(
            provider.clone(),
            test_config(),
            workspace.path().to_path_buf(),
            ToolPolicy::Unrestricted,
        );
        let mut engine =
            spawner.build_fork_engine(&fork_task(), &snapshot, Arc::new(CancelFlag::new()), Arc::new(NullSink));
        let result = engine
            .run(&snapshot.first_user_message("try managing"), "m-deny")
            .await
            .unwrap();
        assert_eq!(result.text, "denied done");
        assert_eq!(list_calls.load(Ordering::SeqCst), 0);
        assert_eq!(spawn_calls.load(Ordering::SeqCst), 0);
        assert_eq!(stop_calls.load(Ordering::SeqCst), 0);

        let requests = provider.requests();
        assert!(
            requests.len() >= 3,
            "each rejected tool round still returns to the model"
        );
        let last_request = requests.last().unwrap();
        let all_text = format!("{:?}", last_request.messages);
        assert!(all_text.contains("not available to forked sub-agents"), "{all_text}");
        assert!(
            all_text.contains("cannot spawn or manage other sub-agents"),
            "{all_text}"
        );
        assert!(all_text.contains("cannot manage background tasks"), "{all_text}");
    }

    #[tokio::test]
    async fn build_fork_engine_keeps_parent_tool_defs_except_exec_instance() {
        let provider = StepProvider::new(vec![Step::Text("done")]);
        let workspace = tempfile::tempdir().unwrap();
        let mut tools = ToolRegistry::new();
        tools.register(stub("Read").0);
        tools.register(Box::new(ExecCommandTool::new_with_background_tasks(
            workspace.path().to_path_buf(),
            Vec::new(),
            Arc::new(BackgroundTaskManager::with_temp_dir()),
        )));
        let snapshot = snapshot(
            "SYS",
            "m",
            ToolPolicy::Unrestricted,
            tools,
            vec![user_message("history")],
        );
        let parent_defs = snapshot.tools.to_tool_defs();
        let spawner = AgentSpawner::new(
            provider.clone(),
            test_config(),
            workspace.path().to_path_buf(),
            ToolPolicy::Unrestricted,
        );
        let mut engine =
            spawner.build_fork_engine(&fork_task(), &snapshot, Arc::new(CancelFlag::new()), Arc::new(NullSink));
        engine.run(&snapshot.first_user_message("go"), "m-defs").await.unwrap();
        let request = &provider.requests()[0];
        let signature = |defs: &[aion_types::tool::ToolDef]| -> Vec<(String, String, String, bool)> {
            defs.iter()
                .map(|def| {
                    (
                        def.name.clone(),
                        def.description.clone(),
                        serde_json::to_string(&def.input_schema).unwrap(),
                        def.deferred,
                    )
                })
                .collect()
        };
        assert_eq!(signature(&request.tools), signature(&parent_defs));
    }
}
