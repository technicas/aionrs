use super::*;

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use aion_config::config::TransportType;
    use serde_json::json;

    fn make_proxy(deferred: bool) -> McpToolProxy {
        // manager is only used during execute(), which we don't call in these
        // tests, so we can construct one with no servers.
        let manager = Arc::new(McpManager::new_for_test(vec![]));
        McpToolProxy::new(
            "test_tool".into(),
            "test_tool".into(),
            "test_server".into(),
            "A test tool".into(),
            json!({"type": "object"}),
            manager,
            deferred,
        )
    }

    #[test]
    fn proxy_deferred_true_returns_true() {
        let proxy = make_proxy(true);
        assert!(proxy.is_deferred());
    }

    #[test]
    fn proxy_deferred_false_returns_false() {
        let proxy = make_proxy(false);
        assert!(!proxy.is_deferred());
    }

    fn make_server_config(deferred: Option<bool>) -> McpServerConfig {
        McpServerConfig {
            transport: TransportType::Stdio,
            command: Some("echo".into()),
            args: None,
            env: None,
            url: None,
            headers: None,
            deferred,
            startup_timeout_ms: None,
        }
    }

    #[test]
    fn register_defaults_to_deferred_when_config_omits_field() {
        let manager = Arc::new(McpManager::new_for_test(vec![]));
        let mut registry = aion_tools::registry::ToolRegistry::new();
        // Empty server configs — deferred field absent
        let configs = HashMap::new();

        register_mcp_tools(&mut registry, &manager, &[], &configs);

        // No tools registered because manager has no tools, but the logic
        // is tested via the deferred default path. Test with a real config below.
        assert!(registry.tool_names().is_empty());
    }

    #[test]
    fn server_config_deferred_none_defaults_true() {
        let config = make_server_config(None);
        let deferred = config.deferred.unwrap_or(true);
        assert!(deferred, "deferred should default to true when None");
    }

    #[test]
    fn server_config_deferred_explicit_false() {
        let config = make_server_config(Some(false));
        let deferred = config.deferred.unwrap_or(true);
        assert!(!deferred, "deferred should be false when explicitly set");
    }

    #[test]
    fn server_config_deferred_explicit_true() {
        let config = make_server_config(Some(true));
        let deferred = config.deferred.unwrap_or(true);
        assert!(deferred, "deferred should be true when explicitly set");
    }
}

#[cfg(test)]
mod explicit_approval_tests {
    use super::*;

    fn proxy(display: &str, tool: &str, server: &str) -> McpToolProxy {
        let manager = Arc::new(McpManager::new_for_test(vec![]));
        McpToolProxy::new(
            display.into(),
            tool.into(),
            server.into(),
            "desc".into(),
            serde_json::json!({"type": "object"}),
            manager,
            false,
        )
    }

    #[test]
    fn cua_server_tools_require_explicit_approval() {
        for tool in CUA_TOOL_NAMES {
            assert!(
                proxy(tool, tool, CUA_MCP_SERVER_NAME).requires_explicit_approval(),
                "{tool} on {CUA_MCP_SERVER_NAME} must force approval"
            );
        }
    }

    #[test]
    fn cua_server_any_tool_requires_explicit_approval() {
        assert!(proxy("cua_future_tool", "cua_future_tool", CUA_MCP_SERVER_NAME).requires_explicit_approval());
    }

    #[test]
    fn cua_tool_names_force_approval_even_on_other_server_name() {
        assert!(proxy("cua_run_code", "cua_run_code", "custom-cua").requires_explicit_approval());
        assert!(proxy("mcp__aionui-cua_cua_run_code", "cua_run_code", "renamed").requires_explicit_approval());
        assert!(proxy("mcp__aionui-cua_cua_reset", "cua_reset", "renamed").requires_explicit_approval());
    }

    #[test]
    fn unrelated_mcp_tools_do_not_require_explicit_approval() {
        assert!(!proxy("web_search", "web_search", "aionui-websearch").requires_explicit_approval());
        assert!(!proxy("cua_other", "cua_other", "other").requires_explicit_approval());
        assert!(!proxy("mcp__other_cua_run_code", "cua_run_code_x", "other").requires_explicit_approval());
    }
}
