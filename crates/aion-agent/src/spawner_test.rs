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
