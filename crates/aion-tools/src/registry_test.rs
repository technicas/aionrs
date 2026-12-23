use super::*;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Tool;
    use aion_protocol::events::ToolCategory;
    use aion_types::tool::ToolResult;
    use async_trait::async_trait;

    /// A minimal Tool implementation used only in tests
    struct MockTool {
        tool_name: String,
        tool_description: String,
        tool_category: ToolCategory,
    }

    #[async_trait]
    impl Tool for MockTool {
        fn name(&self) -> &str {
            &self.tool_name
        }

        fn description(&self) -> &str {
            &self.tool_description
        }

        fn input_schema(&self) -> serde_json::Value {
            serde_json::json!({"type": "object"})
        }

        fn is_concurrency_safe(&self, _input: &serde_json::Value) -> bool {
            true
        }

        async fn execute(&self, _input: serde_json::Value) -> ToolResult {
            ToolResult {
                content: "ok".to_string(),
                is_error: false,
            }
        }

        fn category(&self) -> ToolCategory {
            self.tool_category
        }
    }

    /// Helper to create a MockTool with the given name and description
    fn make_tool(name: &str, description: &str) -> Box<MockTool> {
        Box::new(MockTool {
            tool_name: name.to_string(),
            tool_description: description.to_string(),
            tool_category: ToolCategory::Info,
        })
    }

    fn make_tool_with_category(name: &str, description: &str, category: ToolCategory) -> Box<MockTool> {
        Box::new(MockTool {
            tool_name: name.to_string(),
            tool_description: description.to_string(),
            tool_category: category,
        })
    }

    #[test]
    fn test_register_and_get() {
        let mut registry = ToolRegistry::new();
        registry.register(make_tool("my_tool", "does something"));

        let found = registry.get("my_tool");
        assert!(found.is_some(), "registered tool should be retrievable by name");
        assert_eq!(found.unwrap().name(), "my_tool");
    }

    #[test]
    fn test_get_nonexistent_returns_none() {
        let registry = ToolRegistry::new();

        let result = registry.get("ghost");
        assert!(result.is_none(), "looking up an unregistered name should return None");
    }

    #[test]
    fn test_tool_names() {
        let mut registry = ToolRegistry::new();
        registry.register(make_tool("alpha", "first tool"));
        registry.register(make_tool("beta", "second tool"));
        registry.register(make_tool("gamma", "third tool"));

        let mut names = registry.tool_names();
        names.sort(); // sort for a stable assertion order
        assert_eq!(names, vec!["alpha", "beta", "gamma"]);
    }

    #[test]
    fn test_to_tool_defs() {
        let mut registry = ToolRegistry::new();
        registry.register(make_tool("tool_a", "description A"));
        registry.register(make_tool("tool_b", "description B"));

        let defs = registry.to_tool_defs();
        assert_eq!(
            defs.len(),
            2,
            "to_tool_defs should return one entry per registered tool"
        );

        // Collect (name, description) pairs for assertion independent of order
        let mut pairs: Vec<(&str, &str)> = defs.iter().map(|d| (d.name.as_str(), d.description.as_str())).collect();
        pairs.sort();

        assert_eq!(pairs[0], ("tool_a", "description A"));
        assert_eq!(pairs[1], ("tool_b", "description B"));

        // Verify the input_schema field is populated correctly
        let expected_schema = serde_json::json!({"type": "object"});
        for def in &defs {
            assert_eq!(def.input_schema, expected_schema);
        }
    }

    // --- to_tool_defs_filtered tests ---

    #[test]
    fn filtered_by_category_returns_matching_tools() {
        let mut registry = ToolRegistry::new();
        registry.register(make_tool_with_category("Read", "read files", ToolCategory::Info));
        registry.register(make_tool_with_category("Write", "write files", ToolCategory::Edit));
        registry.register(make_tool_with_category(
            "ExecCommand",
            "run commands",
            ToolCategory::Exec,
        ));
        registry.register(make_tool_with_category(
            "ExitPlanMode",
            "exit plan mode",
            ToolCategory::Info,
        ));

        let defs = registry.to_tool_defs_filtered(|t| t.category() == ToolCategory::Info);

        let names: Vec<&str> = defs.iter().map(|d| d.name.as_str()).collect();
        assert!(names.contains(&"Read"));
        assert!(names.contains(&"ExitPlanMode"));
        assert!(!names.contains(&"Write"));
        assert!(!names.contains(&"ExecCommand"));
    }

    #[test]
    fn filtered_by_name_excludes_specific_tool() {
        let mut registry = ToolRegistry::new();
        registry.register(make_tool("alpha", "first"));
        registry.register(make_tool("beta", "second"));
        registry.register(make_tool("gamma", "third"));

        let defs = registry.to_tool_defs_filtered(|t| t.name() != "beta");

        let names: Vec<&str> = defs.iter().map(|d| d.name.as_str()).collect();
        assert_eq!(names.len(), 2);
        assert!(names.contains(&"alpha"));
        assert!(names.contains(&"gamma"));
        assert!(!names.contains(&"beta"));
    }

    #[test]
    fn filtered_accept_all_matches_to_tool_defs() {
        let mut registry = ToolRegistry::new();
        registry.register(make_tool("a", "tool a"));
        registry.register(make_tool("b", "tool b"));

        let all = registry.to_tool_defs();
        let filtered = registry.to_tool_defs_filtered(|_| true);

        assert_eq!(all.len(), filtered.len());
        for (a, f) in all.iter().zip(filtered.iter()) {
            assert_eq!(a.name, f.name);
        }
    }

    #[test]
    fn filtered_reject_all_returns_empty() {
        let mut registry = ToolRegistry::new();
        registry.register(make_tool("a", "tool a"));

        let defs = registry.to_tool_defs_filtered(|_| false);
        assert!(defs.is_empty());
    }

    #[test]
    fn filtered_empty_registry_returns_empty() {
        let registry = ToolRegistry::new();
        let defs = registry.to_tool_defs_filtered(|_| true);
        assert!(defs.is_empty());
    }

    // --- deferred flag tests ---

    /// A minimal Tool that overrides is_deferred() to return true
    struct DeferredMockTool {
        tool_name: String,
    }

    #[async_trait]
    impl Tool for DeferredMockTool {
        fn name(&self) -> &str {
            &self.tool_name
        }

        fn description(&self) -> &str {
            "a deferred tool"
        }

        fn input_schema(&self) -> serde_json::Value {
            serde_json::json!({"type": "object", "properties": {"x": {"type": "string"}}})
        }

        fn is_concurrency_safe(&self, _input: &serde_json::Value) -> bool {
            true
        }

        fn is_deferred(&self) -> bool {
            true
        }

        async fn execute(&self, _input: serde_json::Value) -> ToolResult {
            ToolResult {
                content: "ok".to_string(),
                is_error: false,
            }
        }

        fn category(&self) -> ToolCategory {
            ToolCategory::Info
        }
    }

    #[test]
    fn to_tool_defs_includes_deferred_flag() {
        let mut registry = ToolRegistry::new();
        registry.register(make_tool("core_tool", "a core tool"));
        let defs = registry.to_tool_defs();
        assert!(!defs[0].deferred, "default tools should not be deferred");
    }

    #[test]
    fn insert_or_replace_adds_new_and_replaces_existing_by_name() {
        let mut registry = ToolRegistry::new();
        registry.register(make_tool("alpha", "old alpha"));
        registry.register(make_tool("beta", "beta"));

        registry.insert_or_replace(make_tool("gamma", "new gamma"));
        assert_eq!(registry.tool_names(), vec!["alpha", "beta", "gamma"]);

        registry.insert_or_replace(make_tool("alpha", "new alpha"));
        assert_eq!(registry.tool_names(), vec!["alpha", "beta", "gamma"]);
        let replaced = registry.get("alpha").expect("alpha present");
        assert_eq!(replaced.description(), "new alpha");
    }

    #[test]
    fn to_tool_defs_deferred_tool_flagged() {
        let mut registry = ToolRegistry::new();
        registry.register(Box::new(DeferredMockTool {
            tool_name: "lazy_tool".to_string(),
        }));
        let defs = registry.to_tool_defs();
        assert!(defs[0].deferred, "deferred tool should have deferred=true");
    }
}

#[cfg(test)]
mod clone_tests {
    use super::*;
    use crate::Tool;
    use aion_protocol::events::ToolCategory;
    use aion_types::tool::ToolResult;
    use async_trait::async_trait;

    struct NamedTool {
        name: &'static str,
        description: &'static str,
        calls: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    }

    #[async_trait]
    impl Tool for NamedTool {
        fn name(&self) -> &str {
            self.name
        }

        fn description(&self) -> &str {
            self.description
        }

        fn input_schema(&self) -> serde_json::Value {
            serde_json::json!({"type": "object"})
        }

        fn is_concurrency_safe(&self, _input: &serde_json::Value) -> bool {
            true
        }

        async fn execute(&self, _input: serde_json::Value) -> ToolResult {
            self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            ToolResult {
                content: "ok".to_string(),
                is_error: false,
            }
        }

        fn category(&self) -> ToolCategory {
            ToolCategory::Info
        }
    }

    fn tool(name: &'static str, description: &'static str) -> Box<NamedTool> {
        Box::new(NamedTool {
            name,
            description,
            calls: std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0)),
        })
    }

    fn data_ptr(registry: &ToolRegistry, name: &str) -> *const () {
        registry.get(name).expect("tool present") as *const dyn Tool as *const ()
    }

    #[test]
    fn clone_shares_tool_instances() {
        let mut parent = ToolRegistry::new();
        let calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        parent.register(Box::new(NamedTool {
            name: "shared",
            description: "shared tool",
            calls: std::sync::Arc::clone(&calls),
        }));
        parent.register(tool("other", "other tool"));

        let cloned = parent.clone();
        assert_eq!(cloned.tool_names(), parent.tool_names());
        assert_eq!(data_ptr(&parent, "shared"), data_ptr(&cloned, "shared"));
        assert_eq!(data_ptr(&parent, "other"), data_ptr(&cloned, "other"));

        // Executing through either registry hits the same instance.
        let rt = tokio::runtime::Builder::new_current_thread().build().unwrap();
        rt.block_on(async {
            parent.get("shared").unwrap().execute(serde_json::json!({})).await;
            cloned.get("shared").unwrap().execute(serde_json::json!({})).await;
        });
        assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 2);
    }

    #[test]
    fn insert_or_replace_on_clone_does_not_affect_parent() {
        let mut parent = ToolRegistry::new();
        parent.register(tool("alpha", "parent alpha"));
        let mut cloned = parent.clone();

        cloned.insert_or_replace(tool("alpha", "cloned alpha"));
        cloned.insert_or_replace(tool("added", "only in clone"));

        assert_eq!(parent.get("alpha").unwrap().description(), "parent alpha");
        assert_eq!(cloned.get("alpha").unwrap().description(), "cloned alpha");
        assert!(parent.get("added").is_none());
        assert!(cloned.get("added").is_some());
        assert_eq!(parent.tool_names(), vec!["alpha"]);
        assert_eq!(cloned.tool_names(), vec!["alpha", "added"]);
        assert_ne!(data_ptr(&parent, "alpha"), data_ptr(&cloned, "alpha"));
    }

    #[test]
    fn register_box_and_get_behaviour_unchanged() {
        let mut registry = ToolRegistry::new();
        registry.register(tool("first", "first tool"));
        registry.register(tool("second", "second tool"));
        assert_eq!(registry.tool_names(), vec!["first", "second"]);
        assert_eq!(registry.get("first").unwrap().description(), "first tool");
        assert!(registry.get("missing").is_none());

        let defs = registry.to_tool_defs();
        assert_eq!(defs.len(), 2);
        assert_eq!(defs[1].name, "second");
        assert_eq!(defs[1].description, "second tool");

        let filtered = registry.to_tool_defs_filtered(|tool| tool.name() == "second");
        assert_eq!(filtered.len(), 1);
        assert_eq!(filtered[0].name, "second");
    }
}
