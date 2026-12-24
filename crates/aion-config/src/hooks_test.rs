use super::*;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::shell::{ShellKind, default_shell};
    use serde_json::json;

    fn make_hook(name: &str, tool_match: Vec<&str>, command: &str) -> HookDef {
        HookDef {
            name: name.to_string(),
            tool_match: tool_match.into_iter().map(|s| s.to_string()).collect(),
            file_match: vec![],
            matcher: None,
            command: command.to_string(),
            timeout_ms: 30_000,
        }
    }

    fn slow_stdout_command(message: &str) -> String {
        match default_shell().kind {
            ShellKind::PowerShell => {
                format!("Write-Output {message}; Start-Sleep -Seconds 10")
            }
            ShellKind::Cmd => format!("echo {message} & ping -n 11 127.0.0.1 > nul"),
            ShellKind::Bash | ShellKind::Zsh | ShellKind::Sh => {
                format!("printf '{message}\\n'; sleep 10")
            }
        }
    }

    fn env_equals_command(name: &str, expected: &str) -> String {
        match default_shell().kind {
            ShellKind::PowerShell => {
                format!("if ($env:{name} -eq '{expected}') {{ exit 0 }} else {{ exit 1 }}")
            }
            ShellKind::Cmd => {
                format!(r#"if "%{name}%"=="{expected}" (exit /b 0) else (exit /b 1)"#)
            }
            ShellKind::Bash | ShellKind::Zsh | ShellKind::Sh => {
                format!(r#"[ "${name}" = "{expected}" ]"#)
            }
        }
    }

    // --- Pure logic tests ---

    #[test]
    fn test_hook_matches_exact_tool_name() {
        let hook = make_hook("test", vec!["Read"], "echo ok");
        let input = json!({});
        assert!(matches_tool(&hook, "Read", &input));
    }

    #[test]
    fn test_hook_matches_glob_pattern() {
        let hook = make_hook("test", vec!["Read*"], "echo ok");
        let input = json!({});
        assert!(matches_tool(&hook, "ReadFile", &input));
    }

    #[test]
    fn test_hook_no_match() {
        let hook = make_hook("test", vec!["Write"], "echo ok");
        let input = json!({});
        assert!(!matches_tool(&hook, "Read", &input));
    }

    #[test]
    fn test_has_hooks_empty() {
        let engine = HookEngine::new(HooksConfig::default(), std::env::temp_dir());
        assert!(!engine.has_hooks());
    }

    #[test]
    fn test_has_hooks_with_config() {
        let config = HooksConfig {
            pre_tool_use: vec![make_hook("pre", vec!["*"], "echo ok")],
            ..Default::default()
        };
        let engine = HookEngine::new(config, std::env::temp_dir());
        assert!(engine.has_hooks());
    }

    // --- Shell command tests ---

    #[tokio::test]
    async fn test_pre_hook_allows_execution() {
        let config = HooksConfig {
            pre_tool_use: vec![make_hook("allow", vec!["Read"], "echo ok")],
            ..Default::default()
        };
        let engine = HookEngine::new(config, std::env::temp_dir());
        let result = engine.run_pre_tool_use("Read", &json!({})).await;
        assert!(result.is_ok());
    }

    #[tokio::test]
    async fn test_pre_hook_receives_runtime_env() {
        let config = HooksConfig {
            pre_tool_use: vec![make_hook(
                "runtime-env",
                vec!["Read"],
                &env_equals_command("AION_RUNTIME_ENV_TEST", "hook-value"),
            )],
            ..Default::default()
        };
        let engine = HookEngine::new_with_env(
            config,
            std::env::temp_dir(),
            vec![("AION_RUNTIME_ENV_TEST".to_string(), "hook-value".to_string())],
        );

        let result = engine.run_pre_tool_use("Read", &json!({})).await;

        assert!(result.is_ok());
    }

    #[tokio::test]
    async fn test_hook_vars_override_runtime_env() {
        let config = HooksConfig {
            pre_tool_use: vec![make_hook(
                "tool-env",
                vec!["Read"],
                &env_equals_command("TOOL_NAME", "Read"),
            )],
            ..Default::default()
        };
        let engine = HookEngine::new_with_env(
            config,
            std::env::temp_dir(),
            vec![("TOOL_NAME".to_string(), "from-runtime".to_string())],
        );

        let result = engine.run_pre_tool_use("Read", &json!({})).await;

        assert!(result.is_ok());
    }

    #[tokio::test]
    async fn test_pre_hook_blocks_on_nonzero_exit() {
        let config = HooksConfig {
            pre_tool_use: vec![make_hook("blocker", vec!["Read"], "exit 1")],
            ..Default::default()
        };
        let engine = HookEngine::new(config, std::env::temp_dir());
        let result = engine.run_pre_tool_use("Read", &json!({})).await;
        assert!(result.is_err());
        assert!(matches!(result.unwrap_err(), HookError::Blocked { .. }));
    }

    #[tokio::test]
    async fn test_post_hook_runs_after_tool() {
        let config = HooksConfig {
            post_tool_use: vec![make_hook("post", vec!["Read"], "echo done")],
            ..Default::default()
        };
        let engine = HookEngine::new(config, std::env::temp_dir());
        let messages = engine.run_post_tool_use("Read", &json!({}), "output").await;
        assert!(!messages.is_empty());
        assert!(messages[0].contains("done"));
    }

    #[tokio::test]
    async fn test_hook_timeout() {
        let config = HooksConfig {
            pre_tool_use: vec![HookDef {
                name: "slow".to_string(),
                tool_match: vec!["Read".to_string()],
                file_match: vec![],
                matcher: None,
                command: "sleep 2".to_string(),
                timeout_ms: 100,
            }],
            ..Default::default()
        };
        let engine = HookEngine::new(config, std::env::temp_dir());
        let result = engine.run_pre_tool_use("Read", &json!({})).await;
        assert!(result.is_err());
        assert!(matches!(result.unwrap_err(), HookError::Timeout { .. }));
    }

    #[tokio::test]
    async fn test_hook_timeout_preserves_stdout_emitted_before_timeout() {
        let command = slow_stdout_command("hook_stdout_before_timeout");
        // On Windows the timeout includes PowerShell startup, which can take
        // over a second under parallel test load; leave generous headroom
        // while the command still sleeps far longer than the timeout.
        let timeout_ms = if cfg!(windows) { 5000 } else { 100 };

        let result = run_hook_command(&command, &HashMap::new(), timeout_ms, &std::env::temp_dir()).await;

        let err = match result {
            Ok(_) => panic!("hook command should time out"),
            Err(err) => err,
        };
        let message = err.to_string();
        assert!(
            message.contains(&format!("Hook timed out after {timeout_ms}ms")),
            "timeout message missing: {message}"
        );
        assert!(
            message.contains("hook_stdout_before_timeout"),
            "stdout emitted before timeout should be preserved, got: {message}"
        );
    }
}

// ---------------------------------------------------------------------------
// Phase 11 tests — merge_hooks() (TC-11.30 ~ TC-11.38)
// ---------------------------------------------------------------------------

#[cfg(test)]
mod phase11_tests {
    use super::*;

    fn make_hook(name: &str) -> HookDef {
        HookDef {
            name: name.to_string(),
            tool_match: vec![],
            file_match: vec![],
            matcher: None,
            command: "echo ok".to_string(),
            timeout_ms: 30_000,
        }
    }

    fn make_config_pre(names: &[&str]) -> HooksConfig {
        HooksConfig {
            pre_tool_use: names.iter().map(|n| make_hook(n)).collect(),
            ..Default::default()
        }
    }

    // TC-11.30: pre_tool_use count accumulates correctly
    #[test]
    fn tc_11_30_pre_tool_use_count_accumulates() {
        let mut engine = HookEngine::new(make_config_pre(&["pre-a"]), std::env::temp_dir());
        let additional = HooksConfig {
            pre_tool_use: vec![make_hook("pre-b"), make_hook("pre-c")],
            ..Default::default()
        };
        engine.merge_hooks(additional);
        assert_eq!(engine.config.pre_tool_use.len(), 3);
    }

    // TC-11.31: post_tool_use count accumulates correctly
    #[test]
    fn tc_11_31_post_tool_use_count_accumulates() {
        let mut engine = HookEngine::new(HooksConfig::default(), std::env::temp_dir());
        let additional = HooksConfig {
            post_tool_use: vec![make_hook("post-a")],
            ..Default::default()
        };
        engine.merge_hooks(additional);
        assert_eq!(engine.config.post_tool_use.len(), 1);
    }

    // TC-11.32: stop count accumulates correctly
    #[test]
    fn tc_11_32_stop_count_accumulates() {
        let initial = HooksConfig {
            stop: vec![make_hook("stop-a")],
            ..Default::default()
        };
        let mut engine = HookEngine::new(initial, std::env::temp_dir());
        let additional = HooksConfig {
            stop: vec![make_hook("stop-b")],
            ..Default::default()
        };
        engine.merge_hooks(additional);
        assert_eq!(engine.config.stop.len(), 2);
    }

    // TC-11.33: merging empty config doesn't change existing hooks
    #[test]
    fn tc_11_33_merge_empty_does_not_change_existing() {
        let mut engine = HookEngine::new(make_config_pre(&["pre-a", "pre-b"]), std::env::temp_dir());
        engine.merge_hooks(HooksConfig::default());
        assert_eq!(engine.config.pre_tool_use.len(), 2);
    }

    // TC-11.34: has_hooks() is true after merging
    #[test]
    fn tc_11_34_has_hooks_true_after_merge() {
        let mut engine = HookEngine::new(HooksConfig::default(), std::env::temp_dir());
        assert!(!engine.has_hooks(), "precondition: engine starts with no hooks");
        engine.merge_hooks(make_config_pre(&["pre-a"]));
        assert!(engine.has_hooks(), "TC-11.34: has_hooks must be true after merge");
    }

    // TC-11.35: multiple successive merges accumulate correctly (different names)
    #[test]
    fn tc_11_35_successive_merges_accumulate() {
        let mut engine = HookEngine::new(HooksConfig::default(), std::env::temp_dir());
        engine.merge_hooks(make_config_pre(&["a"]));
        engine.merge_hooks(make_config_pre(&["b"]));
        engine.merge_hooks(make_config_pre(&["c"]));
        assert_eq!(engine.config.pre_tool_use.len(), 3);
    }

    // TC-11.36: merging stop hooks does not affect pre_tool_use
    #[test]
    fn tc_11_36_merge_stop_does_not_affect_pre() {
        let mut engine = HookEngine::new(make_config_pre(&["pre-a"]), std::env::temp_dir());
        let additional = HooksConfig {
            stop: vec![make_hook("stop-x")],
            ..Default::default()
        };
        engine.merge_hooks(additional);
        assert_eq!(engine.config.pre_tool_use.len(), 1, "TC-11.36: pre unchanged");
        assert_eq!(engine.config.stop.len(), 1, "TC-11.36: stop added");
    }

    // TC-11.37: same-name hook not duplicated (idempotent dedup — C-4)
    #[test]
    fn tc_11_37_same_name_hook_not_duplicated() {
        let mut engine = HookEngine::new(HooksConfig::default(), std::env::temp_dir());
        let config = make_config_pre(&["skill:my-skill:pre_tool_use:0"]);
        engine.merge_hooks(config.clone());
        engine.merge_hooks(config);
        assert_eq!(
            engine.config.pre_tool_use.len(),
            1,
            "TC-11.37: same-name hook must not be duplicated"
        );
    }

    // TC-11.38: different-name hooks both appended (no false dedup — C-4)
    #[test]
    fn tc_11_38_different_name_hooks_both_appended() {
        let mut engine = HookEngine::new(HooksConfig::default(), std::env::temp_dir());
        engine.merge_hooks(make_config_pre(&["hook-a"]));
        engine.merge_hooks(make_config_pre(&["hook-b"]));
        assert_eq!(
            engine.config.pre_tool_use.len(),
            2,
            "TC-11.38: different-name hooks must both be appended"
        );
    }

    // Tool input is DATA, never command text: a model-controlled path full of
    // shell metacharacters must not execute anything.
    #[cfg(unix)]
    #[tokio::test]
    async fn tc_11_39_tool_input_metacharacters_are_not_executed() {
        let dir = tempfile::tempdir().unwrap();
        let marker = dir.path().join("pwned");
        let config = HooksConfig {
            pre_tool_use: vec![make_hook("echo-path", vec![], "echo $TOOL_INPUT_FILE_PATH")],
            ..Default::default()
        };
        let engine = HookEngine::new(config, dir.path().to_path_buf());
        let input = json!({ "file_path": format!("x; touch {}", marker.display()) });

        engine.run_pre_tool_use("Read", &input).await.unwrap();

        assert!(
            !marker.exists(),
            "a metacharacter in TOOL_INPUT_FILE_PATH must never reach the shell as syntax"
        );
    }
}

// ---------------------------------------------------------------------------
// Lifecycle event tests (REQ-050 phase A)
// ---------------------------------------------------------------------------

#[cfg(test)]
mod lifecycle_tests {
    use super::*;
    use crate::shell::{ShellKind, default_shell};
    use serde_json::json;

    fn hook(name: &str, command: &str) -> HookDef {
        HookDef {
            name: name.to_string(),
            tool_match: vec![],
            file_match: vec![],
            matcher: None,
            command: command.to_string(),
            timeout_ms: 30_000,
        }
    }

    fn hook_with_matcher(name: &str, matcher: &str, command: &str) -> HookDef {
        HookDef {
            matcher: Some(matcher.to_string()),
            ..hook(name, command)
        }
    }

    fn echo_env_command(name: &str) -> String {
        match default_shell().kind {
            ShellKind::PowerShell => format!("Write-Output $env:{name}"),
            ShellKind::Cmd => format!("echo %{name}%"),
            ShellKind::Bash | ShellKind::Zsh | ShellKind::Sh => format!("printf '%s' \"${name}\""),
        }
    }

    fn messages_of(outcome: HookOutcome) -> Vec<HookOutputMessage> {
        match outcome {
            HookOutcome::Completed { messages } => messages,
            other => panic!("expected Completed, got {other:?}"),
        }
    }

    fn event_config(event: HookEvent, hooks: Vec<HookDef>) -> HooksConfig {
        let mut config = HooksConfig::default();
        match event {
            HookEvent::PreToolUse => config.pre_tool_use = hooks,
            HookEvent::PostToolUse => config.post_tool_use = hooks,
            HookEvent::PostToolUseFailure => config.post_tool_use_failure = hooks,
            HookEvent::Stop => config.stop = hooks,
            HookEvent::SessionStart => config.session_start = hooks,
            HookEvent::UserPromptSubmit => config.user_prompt_submit = hooks,
            HookEvent::PreCompact => config.pre_compact = hooks,
            HookEvent::SubagentStart => config.subagent_start = hooks,
            HookEvent::SubagentStop => config.subagent_stop = hooks,
            HookEvent::PermissionRequest => config.permission_request = hooks,
            HookEvent::TurnEnd => config.turn_end = hooks,
            HookEvent::SessionEnd => config.session_end = hooks,
            HookEvent::PostCompact => config.post_compact = hooks,
            HookEvent::PermissionDenied => config.permission_denied = hooks,
            HookEvent::Notification => config.notification = hooks,
            HookEvent::TaskCreated => config.task_created = hooks,
            HookEvent::TaskCompleted => config.task_completed = hooks,
            HookEvent::StopFailure => config.stop_failure = hooks,
        }
        config
    }

    fn ctx_for(event: HookEvent) -> HookContext {
        match event {
            HookEvent::PreToolUse | HookEvent::PostToolUse | HookEvent::PostToolUseFailure => {
                HookContext::tool("Read", &json!({ "file_path": "a.rs" })).with_tool_output("out")
            }
            HookEvent::PermissionRequest => HookContext::tool("Write", &json!({})).with_permission_category("edit"),
            HookEvent::Stop => HookContext::default(),
            HookEvent::SessionStart => HookContext::session_start("startup", Some("sess-1")),
            HookEvent::UserPromptSubmit => HookContext::user_prompt("hello prompt", Some("sess-1")),
            HookEvent::PreCompact => HookContext::pre_compact("auto", 1234, Some("sess-1")),
            HookEvent::SubagentStart => HookContext::subagent_start(Some("sa_1"), "worker", "foreground"),
            HookEvent::SubagentStop => {
                HookContext::subagent_stop(Some("sa_1"), "worker", "background", "completed", Some(3))
            }
            HookEvent::TurnEnd => HookContext::turn_end("completed", Some(2), Some("sess-1")),
            HookEvent::SessionEnd => HookContext::session_end("exit", Some("sess-1")),
            HookEvent::PostCompact => {
                HookContext::post_compact("auto", "autocompact", 1000, 400, None, Some(3), Some("sess-1"))
            }
            HookEvent::PermissionDenied => {
                HookContext::permission_denied("Write", &json!({ "file_path": "a.rs" }), "edit", "approval", "denied")
            }
            HookEvent::Notification => HookContext::notification("background_notice", "notice text", Some("sess-1")),
            HookEvent::TaskCreated => {
                HookContext::task_created("t1", "pending", "subject", "-", false, "", Some("sess-1"))
            }
            HookEvent::TaskCompleted => {
                HookContext::task_completed("t1", "completed", "subject", "owner", Some("sess-1"))
            }
            HookEvent::StopFailure => {
                HookContext::stop_failure("failed", "provider_error", "provider down", Some("sess-1"))
            }
        }
    }

    // --- TOML parsing ---

    #[test]
    fn parse_all_hook_events_from_toml() {
        let toml_text = r#"
[[pre_tool_use]]
name = "pre"
command = "echo pre"

[[post_tool_use]]
name = "post"
command = "echo post"

[[post_tool_use_failure]]
name = "failure"
tool_match = ["Write"]
command = "echo failure"

[[stop]]
name = "stop"
command = "echo stop"

[[session_start]]
name = "start"
matcher = "startup|resume"
command = "echo start"

[[user_prompt_submit]]
name = "prompt"
command = "echo prompt"

[[pre_compact]]
name = "compact"
matcher = "auto"
command = "echo compact"

[[subagent_start]]
name = "sub-start"
command = "echo sub-start"

[[subagent_stop]]
name = "sub-stop"
command = "echo sub-stop"

[[permission_request]]
name = "permission"
tool_match = ["ExecCommand"]
command = "echo permission"

[[turn_end]]
name = "turn-end"
matcher = "completed|failed"
command = "echo turn-end"

[[session_end]]
name = "session-end"
matcher = "exit"
command = "echo session-end"

[[post_compact]]
name = "post-compact"
matcher = "auto|manual"
command = "echo post-compact"

[[permission_denied]]
name = "permission-denied"
tool_match = ["Write"]
command = "echo permission-denied"

[[notification]]
name = "notification"
matcher = "background_notice"
command = "echo notification"

[[task_created]]
name = "task-created"
matcher = "t*"
command = "echo task-created"

[[task_completed]]
name = "task-completed"
matcher = "t*"
command = "echo task-completed"

[[stop_failure]]
name = "stop-failure"
matcher = "failed|interrupted"
command = "echo stop-failure"
"#;
        let config: HooksConfig = toml::from_str(toml_text).expect("all eighteen events must parse");
        assert_eq!(config.pre_tool_use[0].name, "pre");
        assert_eq!(config.post_tool_use[0].name, "post");
        assert_eq!(config.post_tool_use_failure[0].tool_match, vec!["Write"]);
        assert_eq!(config.stop[0].name, "stop");
        assert_eq!(config.session_start[0].matcher.as_deref(), Some("startup|resume"));
        assert_eq!(config.user_prompt_submit[0].name, "prompt");
        assert_eq!(config.pre_compact[0].matcher.as_deref(), Some("auto"));
        assert_eq!(config.subagent_start[0].name, "sub-start");
        assert_eq!(config.subagent_stop[0].name, "sub-stop");
        assert_eq!(config.permission_request[0].tool_match, vec!["ExecCommand"]);
        assert_eq!(config.turn_end[0].matcher.as_deref(), Some("completed|failed"));
        assert_eq!(config.session_end[0].matcher.as_deref(), Some("exit"));
        assert_eq!(config.post_compact[0].matcher.as_deref(), Some("auto|manual"));
        assert_eq!(config.permission_denied[0].tool_match, vec!["Write"]);
        assert_eq!(config.notification[0].matcher.as_deref(), Some("background_notice"));
        assert_eq!(config.task_created[0].matcher.as_deref(), Some("t*"));
        assert_eq!(config.task_completed[0].matcher.as_deref(), Some("t*"));
        assert_eq!(config.stop_failure[0].matcher.as_deref(), Some("failed|interrupted"));
        assert_eq!(HookEvent::ALL.len(), 18);
        for event in HookEvent::ALL {
            assert_eq!(event.hooks(&config).len(), 1, "event {} missing", event.as_str());
        }
    }

    #[test]
    fn parse_legacy_three_event_toml_unchanged() {
        let toml_text = r#"
[[pre_tool_use]]
name = "pre"
tool_match = ["Write"]
command = "echo pre"
timeout_ms = 5000

[[post_tool_use]]
name = "post"
command = "echo post"

[[stop]]
name = "stop"
command = "echo stop"
"#;
        let config: HooksConfig = toml::from_str(toml_text).expect("legacy config must parse");
        assert_eq!(config.pre_tool_use.len(), 1);
        assert_eq!(config.pre_tool_use[0].timeout_ms, 5000);
        assert_eq!(config.post_tool_use.len(), 1);
        assert_eq!(config.stop.len(), 1);
        assert!(config.post_tool_use_failure.is_empty());
        assert!(config.session_start.is_empty());
        assert!(config.user_prompt_submit.is_empty());
        assert!(config.pre_compact.is_empty());
        assert!(config.subagent_start.is_empty());
        assert!(config.subagent_stop.is_empty());
        assert!(config.permission_request.is_empty());
    }

    #[test]
    fn parse_unknown_event_is_ignored() {
        let toml_text = r#"
[[unknown_future_event]]
name = "n"
command = "echo n"

[[pre_tool_use]]
name = "pre"
command = "echo pre"
"#;
        let config: HooksConfig = toml::from_str(toml_text).expect("unknown event must be ignored");
        assert_eq!(config.pre_tool_use.len(), 1);
    }

    #[test]
    fn default_timeout_is_30s_for_new_events() {
        let config: HooksConfig = toml::from_str("[[session_start]]\nname = \"s\"\ncommand = \"echo s\"\n").unwrap();
        assert_eq!(config.session_start[0].timeout_ms, 30_000);
        assert!(config.session_start[0].matcher.is_none());
    }

    // --- has_hooks / merge_hooks across all events ---

    #[test]
    fn has_hooks_covers_every_event() {
        for event in HookEvent::ALL {
            let config = event_config(event, vec![hook("h", "echo ok")]);
            let engine = HookEngine::new(config, std::env::temp_dir());
            assert!(engine.has_hooks(), "has_hooks must be true for {}", event.as_str());
            assert!(
                engine.has_event_hooks(event),
                "has_event_hooks must be true for {}",
                event.as_str()
            );
            for other in HookEvent::ALL {
                if other != event {
                    assert!(
                        !engine.has_event_hooks(other),
                        "{} must not report hooks for {}",
                        event.as_str(),
                        other.as_str()
                    );
                }
            }
        }
    }

    #[test]
    fn merge_hooks_covers_every_event_with_dedup() {
        let mut engine = HookEngine::new(HooksConfig::default(), std::env::temp_dir());
        for event in HookEvent::ALL {
            engine.merge_hooks(event_config(event, vec![hook("shared-name", "echo ok")]));
        }
        for event in HookEvent::ALL {
            assert_eq!(event.hooks(&engine.config).len(), 1, "event {}", event.as_str());
        }
        // Same names again must not duplicate.
        for event in HookEvent::ALL {
            engine.merge_hooks(event_config(event, vec![hook("shared-name", "echo ok")]));
        }
        for event in HookEvent::ALL {
            assert_eq!(
                event.hooks(&engine.config).len(),
                1,
                "dedup failed for {}",
                event.as_str()
            );
        }
        // A new name appends.
        engine.merge_hooks(event_config(HookEvent::PreCompact, vec![hook("second", "echo ok")]));
        assert_eq!(engine.config.pre_compact.len(), 2);
    }

    // --- matcher semantics ---

    #[test]
    fn matcher_matches_alternatives_and_globs() {
        assert!(matches_matcher(None, Some("startup")));
        assert!(matches_matcher(Some(""), Some("startup")));
        assert!(matches_matcher(Some("startup"), Some("startup")));
        assert!(!matches_matcher(Some("resume"), Some("startup")));
        assert!(matches_matcher(Some("startup|resume"), Some("resume")));
        assert!(matches_matcher(Some("startup, resume"), Some("resume")));
        assert!(matches_matcher(Some("start*"), Some("startup")));
        assert!(matches_matcher(Some("startup"), None), "no subject ignores matcher");
    }

    #[tokio::test]
    async fn matcher_filters_non_tool_events() {
        let config = HooksConfig {
            session_start: vec![
                hook_with_matcher("only-startup", "startup", "echo on-startup"),
                hook_with_matcher("only-resume", "resume", "echo on-resume"),
                hook_with_matcher("both", "startup|resume", "echo on-both"),
                hook("all", "echo on-all"),
            ],
            ..Default::default()
        };
        let engine = HookEngine::new(config, std::env::temp_dir());

        let startup_ctx = HookContext::session_start("startup", None);
        let compact_ctx = HookContext::session_start("compact", None);
        let (startup_outcome, compact_outcome) = tokio::join!(
            engine.run_event(HookEvent::SessionStart, &startup_ctx),
            engine.run_event(HookEvent::SessionStart, &compact_ctx),
        );
        let startup = messages_of(startup_outcome);
        let names: Vec<&str> = startup.iter().map(|m| m.hook.as_str()).collect();
        assert_eq!(names, vec!["only-startup", "both", "all"]);

        let compact = messages_of(compact_outcome);
        let names: Vec<&str> = compact.iter().map(|m| m.hook.as_str()).collect();
        assert_eq!(names, vec!["all"]);
    }

    #[tokio::test]
    async fn matcher_filters_permission_request_by_tool_name() {
        let config = HooksConfig {
            permission_request: vec![
                hook_with_matcher("only-write", "Write", "exit 1"),
                hook_with_matcher("only-read", "Read", "exit 1"),
            ],
            ..Default::default()
        };
        let engine = HookEngine::new(config, std::env::temp_dir());
        let write_ctx = HookContext::tool("Write", &json!({}));
        let read_ctx = HookContext::tool("Read", &json!({}));
        let bash_ctx = HookContext::tool("ExecCommand", &json!({}));
        let (write_outcome, read_outcome, bash_outcome) = tokio::join!(
            engine.run_event(HookEvent::PermissionRequest, &write_ctx),
            engine.run_event(HookEvent::PermissionRequest, &read_ctx),
            engine.run_event(HookEvent::PermissionRequest, &bash_ctx),
        );
        assert!(matches!(write_outcome, HookOutcome::Blocked { .. }));
        assert!(matches!(read_outcome, HookOutcome::Blocked { .. }));
        assert!(matches!(bash_outcome, HookOutcome::Completed { .. }));
    }

    #[tokio::test]
    async fn tool_filters_are_ignored_for_lifecycle_events() {
        let mut restricted = hook("restricted", "echo ran");
        restricted.tool_match = vec!["Write".to_string()];
        restricted.file_match = vec!["*.rs".to_string()];
        let config = HooksConfig {
            pre_compact: vec![restricted],
            ..Default::default()
        };
        let engine = HookEngine::new(config, std::env::temp_dir());
        let messages = messages_of(
            engine
                .run_event(HookEvent::PreCompact, &HookContext::pre_compact("auto", 10, None))
                .await,
        );
        assert_eq!(messages.len(), 1);
        assert_eq!(messages[0].hook, "restricted");
        assert_eq!(messages[0].text, "ran");
    }

    // --- env variables ---

    #[tokio::test]
    async fn event_env_contains_event_and_hook_name() {
        let config = HooksConfig {
            session_start: vec![hook("start-hook", &echo_env_command("HOOK_EVENT"))],
            ..Default::default()
        };
        let engine = HookEngine::new(config, std::env::temp_dir());
        let messages = messages_of(
            engine
                .run_event(HookEvent::SessionStart, &HookContext::session_start("startup", None))
                .await,
        );
        assert_eq!(messages[0].text, "session_start");
        let env = engine.build_env(
            HookEvent::SessionStart,
            &engine.config.session_start[0],
            &HookContext::default(),
        );
        assert_eq!(env["HOOK_HOOK_NAME"], "start-hook");
    }

    #[tokio::test]
    async fn session_start_env_values() {
        let config = HooksConfig {
            session_start: vec![hook("echo-source", &echo_env_command("SESSION_SOURCE"))],
            ..Default::default()
        };
        let engine = HookEngine::new(config, std::env::temp_dir());
        let messages = messages_of(
            engine
                .run_event(HookEvent::SessionStart, &HookContext::session_start("resume", None))
                .await,
        );
        assert_eq!(messages[0].text, "resume");
        let env = engine.build_env(
            HookEvent::SessionStart,
            &engine.config.session_start[0],
            &HookContext::session_start("resume", Some("s-42")),
        );
        assert_eq!(env["SESSION_SOURCE"], "resume");
        assert_eq!(env["SESSION_ID"], "s-42");
    }

    #[tokio::test]
    async fn user_prompt_submit_env_and_stdout() {
        let config = HooksConfig {
            user_prompt_submit: vec![hook("echo-prompt", &echo_env_command("USER_PROMPT"))],
            ..Default::default()
        };
        let engine = HookEngine::new(config, std::env::temp_dir());
        let messages = messages_of(
            engine
                .run_event(
                    HookEvent::UserPromptSubmit,
                    &HookContext::user_prompt("fix the bug", Some("s-1")),
                )
                .await,
        );
        assert_eq!(messages[0].text, "fix the bug");
        assert_eq!(messages[0].stdout, "fix the bug");
    }

    #[tokio::test]
    async fn pre_compact_env_values() {
        let config = HooksConfig {
            pre_compact: vec![hook("echo-trigger", &echo_env_command("COMPACT_TRIGGER"))],
            ..Default::default()
        };
        let engine = HookEngine::new(config, std::env::temp_dir());
        let ctx = HookContext::pre_compact("manual", 4321, Some("s-9"));
        let messages = messages_of(engine.run_event(HookEvent::PreCompact, &ctx).await);
        assert_eq!(messages[0].text, "manual");
        let env = engine.build_env(HookEvent::PreCompact, &engine.config.pre_compact[0], &ctx);
        assert_eq!(env["CONTEXT_TOKENS"], "4321");
        assert_eq!(env["SESSION_ID"], "s-9");
    }

    #[tokio::test]
    async fn subagent_env_values() {
        let config = HooksConfig {
            subagent_stop: vec![hook("echo-status", &echo_env_command("SUBAGENT_STATUS"))],
            ..Default::default()
        };
        let engine = HookEngine::new(config, std::env::temp_dir());
        let ctx = HookContext::subagent_stop(Some("sa_abc"), "worker", "background", "failed", Some(7));
        let messages = messages_of(engine.run_event(HookEvent::SubagentStop, &ctx).await);
        assert_eq!(messages[0].text, "failed");
        let env = engine.build_env(HookEvent::SubagentStop, &engine.config.subagent_stop[0], &ctx);
        assert_eq!(env["SUBAGENT_ID"], "sa_abc");
        assert_eq!(env["SUBAGENT_NAME"], "worker");
        assert_eq!(env["SUBAGENT_MODE"], "background");
        assert_eq!(env["SUBAGENT_STATUS"], "failed");
        assert_eq!(env["SUBAGENT_TURNS"], "7");

        let start_ctx = HookContext::subagent_start(None, "fg-worker", "foreground");
        let start_env = engine.build_env(HookEvent::SubagentStart, &engine.config.subagent_stop[0], &start_ctx);
        assert_eq!(start_env["SUBAGENT_MODE"], "foreground");
        assert_eq!(start_env["SUBAGENT_NAME"], "fg-worker");
        assert!(!start_env.contains_key("SUBAGENT_STATUS"));
    }

    #[tokio::test]
    async fn post_tool_use_failure_env_contains_output() {
        let config = HooksConfig {
            post_tool_use_failure: vec![hook("echo-output", &echo_env_command("TOOL_OUTPUT"))],
            ..Default::default()
        };
        let engine = HookEngine::new(config, std::env::temp_dir());
        let ctx = HookContext::tool("Write", &json!({})).with_tool_output("boom");
        let messages = messages_of(engine.run_event(HookEvent::PostToolUseFailure, &ctx).await);
        assert_eq!(messages[0].text, "boom");
    }

    #[tokio::test]
    async fn permission_request_env_contains_category() {
        let config = HooksConfig {
            permission_request: vec![hook("echo-cat", &echo_env_command("PERMISSION_CATEGORY"))],
            ..Default::default()
        };
        let engine = HookEngine::new(config, std::env::temp_dir());
        let ctx = HookContext::tool("Write", &json!({})).with_permission_category("edit");
        let messages = messages_of(engine.run_event(HookEvent::PermissionRequest, &ctx).await);
        assert_eq!(messages[0].text, "edit");
    }

    // --- blocking vs non-blocking semantics ---

    #[tokio::test]
    async fn user_prompt_submit_blocks_on_nonzero_exit() {
        let config = HooksConfig {
            user_prompt_submit: vec![hook("guard", "exit 1")],
            ..Default::default()
        };
        let engine = HookEngine::new(config, std::env::temp_dir());
        let outcome = engine
            .run_event(HookEvent::UserPromptSubmit, &HookContext::user_prompt("hi", None))
            .await;
        assert!(matches!(outcome, HookOutcome::Blocked { .. }), "got {outcome:?}");
    }

    #[tokio::test]
    async fn user_prompt_submit_timeout_is_failed_timed_out() {
        let config = HooksConfig {
            user_prompt_submit: vec![HookDef {
                timeout_ms: 100,
                ..hook("slow", "sleep 2")
            }],
            ..Default::default()
        };
        let engine = HookEngine::new(config, std::env::temp_dir());
        let outcome = engine
            .run_event(HookEvent::UserPromptSubmit, &HookContext::user_prompt("hi", None))
            .await;
        match outcome {
            HookOutcome::Failed { timed_out, .. } => assert!(timed_out),
            other => panic!("expected timout failure, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn permission_request_blocks_on_nonzero_and_allows_on_zero() {
        let blocking = HookEngine::new(
            HooksConfig {
                permission_request: vec![hook("deny", "exit 1")],
                ..Default::default()
            },
            std::env::temp_dir(),
        );
        let allowing = HookEngine::new(
            HooksConfig {
                permission_request: vec![hook("allow", "exit 0")],
                ..Default::default()
            },
            std::env::temp_dir(),
        );
        let ctx = HookContext::tool("Read", &json!({}));
        let (blocked, allowed) = tokio::join!(
            blocking.run_event(HookEvent::PermissionRequest, &ctx),
            allowing.run_event(HookEvent::PermissionRequest, &ctx),
        );
        assert!(matches!(blocked, HookOutcome::Blocked { .. }));
        assert!(matches!(allowed, HookOutcome::Completed { .. }));
    }

    #[tokio::test]
    async fn non_blocking_events_never_return_blocked() {
        async fn run(event: HookEvent) -> (HookEvent, HookOutcome) {
            let engine = HookEngine::new(event_config(event, vec![hook("fails", "exit 1")]), std::env::temp_dir());
            let outcome = engine.run_event(event, &ctx_for(event)).await;
            (event, outcome)
        }

        // Run the independent event probes concurrently so Windows shell
        // startup does not multiply the wall time by the number of events.
        let results = tokio::join!(
            run(HookEvent::PostToolUse),
            run(HookEvent::PostToolUseFailure),
            run(HookEvent::Stop),
            run(HookEvent::SessionStart),
            run(HookEvent::PreCompact),
            run(HookEvent::SubagentStart),
            run(HookEvent::SubagentStop),
        );
        for (event, outcome) in [
            results.0, results.1, results.2, results.3, results.4, results.5, results.6,
        ] {
            assert!(
                matches!(outcome, HookOutcome::Completed { .. }),
                "{} must not block: {outcome:?}",
                event.as_str()
            );
        }
    }

    #[tokio::test]
    async fn non_blocking_event_records_error_message_on_failure() {
        let engine = HookEngine::new(
            HooksConfig {
                session_start: vec![HookDef {
                    timeout_ms: 100,
                    ..hook("slow", "sleep 2")
                }],
                ..Default::default()
            },
            std::env::temp_dir(),
        );
        let messages = messages_of(
            engine
                .run_event(HookEvent::SessionStart, &HookContext::session_start("startup", None))
                .await,
        );
        assert_eq!(messages.len(), 1);
        assert!(messages[0].text.starts_with("error: "), "got: {}", messages[0].text);
        assert!(messages[0].stdout.is_empty());
    }

    // --- env cap / truncation ---

    #[test]
    fn env_payloads_are_truncated_to_cap() {
        let config = HooksConfig::default();
        let engine = HookEngine::new(config, std::env::temp_dir());
        let hook = hook("cap", "exit 0");

        let huge_prompt = "x".repeat(MAX_HOOK_TEXT_BYTES + 5_000);
        let ctx = HookContext::user_prompt(&huge_prompt, None);
        let env = engine.build_env(HookEvent::UserPromptSubmit, &hook, &ctx);
        let value = &env["USER_PROMPT"];
        assert!(value.len() <= MAX_HOOK_TEXT_BYTES);
        assert!(value.ends_with("[truncated]"));

        let huge_cmd = "y".repeat(MAX_HOOK_TEXT_BYTES * 2);
        let tool_ctx = HookContext::tool("ExecCommand", &json!({ "command": huge_cmd }));
        let env = engine.build_env(HookEvent::PreToolUse, &hook, &tool_ctx);
        assert!(env["TOOL_INPUT"].len() <= MAX_HOOK_TEXT_BYTES);
        assert!(env["TOOL_INPUT_COMMAND"].len() <= MAX_HOOK_TEXT_BYTES);
        assert!(env["TOOL_INPUT_COMMAND"].ends_with("[truncated]"));
    }

    #[test]
    fn truncate_hook_text_respects_char_boundaries() {
        let cjk = "中".repeat(MAX_HOOK_TEXT_BYTES); // 3 bytes each, over limit
        let truncated = truncate_hook_text(&cjk, MAX_HOOK_TEXT_BYTES);
        assert!(truncated.len() <= MAX_HOOK_TEXT_BYTES);
        assert!(truncated.ends_with("[truncated]"));
        assert!(truncated.is_char_boundary(truncated.len()));
        // Short values are untouched.
        assert_eq!(truncate_hook_text("short", 64), "short");
    }
}

#[cfg(test)]
mod later_event_tests {
    use std::sync::{Arc, Mutex};

    use serde_json::json;

    use super::*;
    use crate::shell::{ShellKind, default_shell};

    #[derive(Default)]
    struct RecordingObserver {
        notices: Mutex<Vec<HookEventNotice>>,
    }

    impl RecordingObserver {
        fn notices(&self) -> Vec<HookEventNotice> {
            self.notices.lock().unwrap().clone()
        }
    }

    impl HookObserver for RecordingObserver {
        fn on_hook_event(&self, notice: &HookEventNotice) {
            self.notices.lock().unwrap().push(notice.clone());
        }
    }

    fn hook_with(name: &str, matcher: Option<&str>, command: &str, timeout_ms: u64) -> HookDef {
        HookDef {
            name: name.to_string(),
            tool_match: Vec::new(),
            file_match: Vec::new(),
            matcher: matcher.map(ToString::to_string),
            command: command.to_string(),
            timeout_ms,
        }
    }

    fn env_equals_command(name: &str, expected: &str) -> String {
        match default_shell().kind {
            ShellKind::PowerShell => {
                format!("if ($env:{name} -eq '{expected}') {{ exit 0 }} else {{ exit 1 }}")
            }
            ShellKind::Cmd => format!(r#"if "%{name}%"=="{expected}" (exit /b 0) else (exit /b 1)"#),
            ShellKind::Bash | ShellKind::Zsh | ShellKind::Sh => format!(r#"[ "${name}" = "{expected}" ]"#),
        }
    }

    fn slow_command() -> String {
        match default_shell().kind {
            ShellKind::PowerShell => "Start-Sleep -Seconds 2".to_string(),
            ShellKind::Cmd => "ping -n 3 127.0.0.1 > nul".to_string(),
            ShellKind::Bash | ShellKind::Zsh | ShellKind::Sh => "sleep 2".to_string(),
        }
    }

    fn echo_command(text: &str) -> String {
        match default_shell().kind {
            ShellKind::PowerShell => format!("Write-Output '{text}'"),
            ShellKind::Cmd => format!("echo {text}"),
            _ => format!("printf '{text}\\n'"),
        }
    }

    #[tokio::test]
    async fn turn_end_matches_status_and_exposes_env() {
        let config = HooksConfig {
            turn_end: vec![
                hook_with(
                    "on-failed",
                    Some("failed"),
                    &env_equals_command("TURN_STATUS", "failed"),
                    5_000,
                ),
                hook_with(
                    "on-completed",
                    Some("completed"),
                    &env_equals_command("TURN_TURNS", "3"),
                    5_000,
                ),
            ],
            ..Default::default()
        };
        let engine = HookEngine::new(config, std::env::temp_dir());

        let failed_ctx = HookContext::turn_end("failed", None, Some("sess-1"));
        let completed_ctx = HookContext::turn_end("completed", Some(3), Some("sess-1"));
        let (failed, completed) = tokio::join!(
            engine.run_event(HookEvent::TurnEnd, &failed_ctx),
            engine.run_event(HookEvent::TurnEnd, &completed_ctx),
        );
        assert!(matches!(failed, HookOutcome::Completed { .. }));
        assert!(matches!(completed, HookOutcome::Completed { .. }));
    }

    #[tokio::test]
    async fn session_end_matches_reason_and_exposes_env() {
        let config = HooksConfig {
            session_end: vec![hook_with(
                "on-exit",
                Some("exit"),
                &env_equals_command("SESSION_END_REASON", "exit"),
                5_000,
            )],
            ..Default::default()
        };
        let engine = HookEngine::new(config, std::env::temp_dir());

        let exit = engine
            .run_event(HookEvent::SessionEnd, &HookContext::session_end("exit", Some("sess-1")))
            .await;
        assert!(matches!(exit, HookOutcome::Completed { .. }));

        // A non-matching reason must not run the hook at all (no notices).
        let observer = Arc::new(RecordingObserver::default());
        let engine = engine.with_observer(observer.clone());
        let other = engine
            .run_event(HookEvent::SessionEnd, &HookContext::session_end("clear", None))
            .await;
        assert!(matches!(other, HookOutcome::Completed { ref messages } if messages.is_empty()));
        assert!(observer.notices().is_empty(), "matcher must filter the hook");
    }

    #[tokio::test]
    async fn observer_receives_ran_blocked_and_timed_out_notices_without_payloads() {
        let observer = Arc::new(RecordingObserver::default());
        let config = HooksConfig {
            post_tool_use: vec![hook_with("ok", None, &echo_command("hook-output"), 15_000)],
            pre_tool_use: vec![hook_with("deny", None, "exit 1", 15_000)],
            turn_end: vec![hook_with("slow", None, &slow_command(), 300)],
            ..Default::default()
        };
        let engine = HookEngine::new(config, std::env::temp_dir()).with_observer(observer.clone());

        let post_ctx = HookContext::tool("Write", &json!({ "file_path": "secret.rs" })).with_tool_output("secret body");
        let outcome = engine.run_event(HookEvent::PostToolUse, &post_ctx).await;
        assert!(matches!(outcome, HookOutcome::Completed { .. }));
        let block_ctx = HookContext::tool("Bash", &json!({}));
        let outcome = engine.run_event(HookEvent::PreToolUse, &block_ctx).await;
        assert!(matches!(outcome, HookOutcome::Blocked { .. }));
        let outcome = engine
            .run_event(HookEvent::TurnEnd, &HookContext::turn_end("completed", Some(1), None))
            .await;
        assert!(matches!(outcome, HookOutcome::Completed { .. }));

        let notices = observer.notices();
        assert_eq!(notices.len(), 3, "{notices:?}");
        assert_eq!(notices[0].event, HookEvent::PostToolUse);
        assert_eq!(notices[0].hook, "ok");
        assert_eq!(notices[0].action, HookAction::Ran);
        assert_eq!(notices[0].level, HookNoticeLevel::Info);
        assert_eq!(notices[0].tool.as_deref(), Some("Write"));

        assert_eq!(notices[1].event, HookEvent::PreToolUse);
        assert_eq!(notices[1].action, HookAction::Blocked);
        assert_eq!(notices[1].level, HookNoticeLevel::Warn);
        assert_eq!(notices[1].tool.as_deref(), Some("Bash"));

        assert_eq!(notices[2].event, HookEvent::TurnEnd);
        assert_eq!(notices[2].action, HookAction::TimedOut);
        assert_eq!(notices[2].level, HookNoticeLevel::Warn);
        assert!(notices[2].tool.is_none());

        let debug = format!("{notices:?}");
        assert!(!debug.contains("secret.rs"), "notice leaked tool input: {debug}");
        assert!(!debug.contains("secret body"), "notice leaked tool output: {debug}");
        assert!(!debug.contains("hook-output"), "notice leaked hook stdout: {debug}");
    }

    #[test]
    fn hook_stdout_injection_joins_non_empty_stdout_and_truncates() {
        let empty = HookOutputMessage {
            hook: "quiet".to_string(),
            text: "".to_string(),
            stdout: "   ".to_string(),
        };
        assert_eq!(hook_stdout_injection(&[empty]), "");

        let first = HookOutputMessage {
            hook: "a".to_string(),
            text: "stderr note".to_string(),
            stdout: "ctx-a".to_string(),
        };
        let second = HookOutputMessage {
            hook: "b".to_string(),
            text: "".to_string(),
            stdout: " ctx-b ".to_string(),
        };
        assert_eq!(
            hook_stdout_injection(&[first, second]),
            "[hook:a] ctx-a\n\n[hook:b] ctx-b"
        );

        let huge = HookOutputMessage {
            hook: "big".to_string(),
            text: String::new(),
            stdout: "x".repeat(MAX_HOOK_TEXT_BYTES * 2),
        };
        let injected = hook_stdout_injection(&[huge]);
        assert!(injected.len() <= MAX_HOOK_TEXT_BYTES, "len={}", injected.len());
        assert!(injected.ends_with("...[truncated]"));
    }
}

#[cfg(test)]
mod tool_input_key_tests {
    use serde_json::json;

    use super::*;

    fn hook(name: &str) -> HookDef {
        HookDef {
            name: name.to_string(),
            tool_match: Vec::new(),
            file_match: Vec::new(),
            matcher: None,
            command: "exit 0".to_string(),
            timeout_ms: 5_000,
        }
    }

    #[test]
    fn tool_input_command_reads_exec_command_cmd_key() {
        let engine = HookEngine::new(HooksConfig::default(), std::env::temp_dir());
        let ctx = HookContext::tool("ExecCommand", &json!({ "cmd": "echo p1069-probe" }));
        let env = engine.build_env(HookEvent::PreToolUse, &hook("probe"), &ctx);
        assert_eq!(
            env.get("TOOL_INPUT_COMMAND").map(String::as_str),
            Some("echo p1069-probe")
        );
        assert_eq!(env.get("TOOL_NAME").map(String::as_str), Some("ExecCommand"));
    }

    #[test]
    fn tool_input_command_keeps_command_key_and_prefers_it() {
        let engine = HookEngine::new(HooksConfig::default(), std::env::temp_dir());

        let command_ctx = HookContext::tool("CustomThing", &json!({ "command": "ls -la" }));
        let env = engine.build_env(HookEvent::PreToolUse, &hook("probe"), &command_ctx);
        assert_eq!(env.get("TOOL_INPUT_COMMAND").map(String::as_str), Some("ls -la"));

        let both_ctx = HookContext::tool("ExecCommand", &json!({ "command": "primary", "cmd": "fallback" }));
        let env = engine.build_env(HookEvent::PreToolUse, &hook("probe"), &both_ctx);
        assert_eq!(
            env.get("TOOL_INPUT_COMMAND").map(String::as_str),
            Some("primary"),
            "`command` keeps priority when both keys are present"
        );

        let none_ctx = HookContext::tool("Read", &json!({ "file_path": "a.rs" }));
        let env = engine.build_env(HookEvent::PreToolUse, &hook("probe"), &none_ctx);
        assert!(!env.contains_key("TOOL_INPUT_COMMAND"));
        assert_eq!(env.get("TOOL_INPUT_FILE_PATH").map(String::as_str), Some("a.rs"));
    }

    #[test]
    fn non_string_cmd_key_is_ignored() {
        let engine = HookEngine::new(HooksConfig::default(), std::env::temp_dir());
        let ctx = HookContext::tool("ExecCommand", &json!({ "cmd": 42 }));
        let env = engine.build_env(HookEvent::PreToolUse, &hook("probe"), &ctx);
        assert!(!env.contains_key("TOOL_INPUT_COMMAND"));
    }

    #[test]
    fn other_extracted_keys_still_match_their_tool_schemas() {
        let engine = HookEngine::new(HooksConfig::default(), std::env::temp_dir());
        let hook = hook("probe");

        for tool in ["Read", "Write", "Edit", "ViewImage"] {
            let ctx = HookContext::tool(tool, &json!({ "file_path": "src/lib.rs" }));
            let env = engine.build_env(HookEvent::PreToolUse, &hook, &ctx);
            assert_eq!(
                env.get("TOOL_INPUT_FILE_PATH").map(String::as_str),
                Some("src/lib.rs"),
                "{tool} file_path extraction"
            );
        }
        for tool in ["Grep", "Glob"] {
            let ctx = HookContext::tool(tool, &json!({ "pattern": "fn main" }));
            let env = engine.build_env(HookEvent::PreToolUse, &hook, &ctx);
            assert_eq!(
                env.get("TOOL_INPUT_PATTERN").map(String::as_str),
                Some("fn main"),
                "{tool} pattern extraction"
            );
        }
    }
}

#[cfg(test)]
mod new_event_tests {
    use std::collections::HashMap;
    use std::sync::{Arc, Mutex};

    use serde_json::json;

    use super::*;

    fn hook(name: &str) -> HookDef {
        HookDef {
            name: name.to_string(),
            tool_match: Vec::new(),
            file_match: Vec::new(),
            matcher: None,
            command: "echo ok".to_string(),
            timeout_ms: 5_000,
        }
    }

    #[test]
    fn all_reports_eighteen_events() {
        assert_eq!(HookEvent::ALL.len(), 18);
        let names: Vec<&str> = HookEvent::ALL.iter().map(|event| event.as_str()).collect();
        for expected in [
            "post_compact",
            "permission_denied",
            "notification",
            "task_created",
            "task_completed",
            "stop_failure",
        ] {
            assert!(names.contains(&expected), "missing {expected} in {names:?}");
        }
        let mut unique = names.clone();
        unique.sort_unstable();
        unique.dedup();
        assert_eq!(unique.len(), 18, "event names must be unique: {names:?}");
    }

    #[test]
    fn new_events_are_advisory() {
        for event in [
            HookEvent::PostCompact,
            HookEvent::PermissionDenied,
            HookEvent::Notification,
            HookEvent::TaskCreated,
            HookEvent::TaskCompleted,
            HookEvent::StopFailure,
        ] {
            assert!(!event.is_blocking(), "{} must be advisory", event.as_str());
        }
    }

    #[test]
    fn only_permission_denied_uses_tool_matching_among_new_events() {
        assert!(HookEvent::PermissionDenied.uses_tool_matching());
        for event in [
            HookEvent::PostCompact,
            HookEvent::Notification,
            HookEvent::TaskCreated,
            HookEvent::TaskCompleted,
            HookEvent::StopFailure,
        ] {
            assert!(
                !event.uses_tool_matching(),
                "{} must not use tool matching",
                event.as_str()
            );
        }
    }

    #[test]
    fn new_event_subjects() {
        assert_eq!(HookEvent::PostCompact.subject(), "compact trigger");
        assert_eq!(HookEvent::PermissionDenied.subject(), "tool name");
        assert_eq!(HookEvent::Notification.subject(), "notification type");
        assert_eq!(HookEvent::TaskCreated.subject(), "task id");
        assert_eq!(HookEvent::TaskCompleted.subject(), "task id");
        assert_eq!(HookEvent::StopFailure.subject(), "stop status");
    }

    #[test]
    fn build_env_exposes_post_compact_variables() {
        let engine = HookEngine::new(HooksConfig::default(), std::env::temp_dir());
        let ctx = HookContext::post_compact("auto", "microcompact", 1000, 400, Some(600), None, Some("sess-1"));
        let env = engine.build_env(HookEvent::PostCompact, &hook("pc"), &ctx);
        assert_eq!(env.get("HOOK_EVENT").map(String::as_str), Some("post_compact"));
        assert_eq!(env.get("COMPACT_TRIGGER").map(String::as_str), Some("auto"));
        assert_eq!(env.get("COMPACT_STRATEGY").map(String::as_str), Some("microcompact"));
        assert_eq!(env.get("CONTEXT_TOKENS_BEFORE").map(String::as_str), Some("1000"));
        assert_eq!(env.get("CONTEXT_TOKENS_AFTER").map(String::as_str), Some("400"));
        assert_eq!(env.get("COMPACT_FREED_TOKENS").map(String::as_str), Some("600"));
        assert!(!env.contains_key("COMPACT_MESSAGES_SUMMARIZED"));
        assert_eq!(env.get("SESSION_ID").map(String::as_str), Some("sess-1"));

        let autocompact = HookContext::post_compact("manual", "autocompact", 2000, 500, None, Some(9), None);
        let env = engine.build_env(HookEvent::PostCompact, &hook("pc"), &autocompact);
        assert_eq!(env.get("COMPACT_TRIGGER").map(String::as_str), Some("manual"));
        assert_eq!(env.get("COMPACT_STRATEGY").map(String::as_str), Some("autocompact"));
        assert_eq!(env.get("COMPACT_MESSAGES_SUMMARIZED").map(String::as_str), Some("9"));
        assert!(!env.contains_key("COMPACT_FREED_TOKENS"));
        assert!(!env.contains_key("SESSION_ID"));
    }

    #[test]
    fn build_env_exposes_permission_denied_variables_and_tool_fields() {
        let engine = HookEngine::new(HooksConfig::default(), std::env::temp_dir());
        let ctx = HookContext::permission_denied(
            "Write",
            &json!({ "file_path": "src/a.rs", "content": "x" }),
            "edit",
            "approval",
            "user rejected",
        );
        let env = engine.build_env(HookEvent::PermissionDenied, &hook("pd"), &ctx);
        assert_eq!(env.get("HOOK_EVENT").map(String::as_str), Some("permission_denied"));
        assert_eq!(env.get("TOOL_NAME").map(String::as_str), Some("Write"));
        assert_eq!(env.get("TOOL_INPUT_FILE_PATH").map(String::as_str), Some("src/a.rs"));
        assert!(env.get("TOOL_INPUT").is_some_and(|input| input.contains("src/a.rs")));
        assert_eq!(env.get("PERMISSION_CATEGORY").map(String::as_str), Some("edit"));
        assert_eq!(
            env.get("PERMISSION_DENIED_SOURCE").map(String::as_str),
            Some("approval")
        );
        assert_eq!(
            env.get("PERMISSION_DENIED_REASON").map(String::as_str),
            Some("user rejected")
        );
    }

    #[test]
    fn build_env_exposes_notification_variables() {
        let engine = HookEngine::new(HooksConfig::default(), std::env::temp_dir());
        let ctx = HookContext::notification("background_notice", "task sa_1 finished", Some("sess-2"));
        let env = engine.build_env(HookEvent::Notification, &hook("nt"), &ctx);
        assert_eq!(
            env.get("NOTIFICATION_TYPE").map(String::as_str),
            Some("background_notice")
        );
        assert_eq!(
            env.get("NOTIFICATION_TEXT").map(String::as_str),
            Some("task sa_1 finished")
        );
        assert_eq!(env.get("SESSION_ID").map(String::as_str), Some("sess-2"));
        assert!(!env.contains_key("TOOL_NAME"));
    }

    #[test]
    fn build_env_exposes_task_created_and_completed_variables() {
        let engine = HookEngine::new(HooksConfig::default(), std::env::temp_dir());
        let created = HookContext::task_created("t2", "pending", "ship it", "worker-a", true, "t1", Some("s"));
        let env = engine.build_env(HookEvent::TaskCreated, &hook("tc"), &created);
        assert_eq!(env.get("TASK_ID").map(String::as_str), Some("t2"));
        assert_eq!(env.get("TASK_STATUS").map(String::as_str), Some("pending"));
        assert_eq!(env.get("TASK_SUBJECT").map(String::as_str), Some("ship it"));
        assert_eq!(env.get("TASK_OWNER").map(String::as_str), Some("worker-a"));
        assert_eq!(env.get("TASK_BLOCKED").map(String::as_str), Some("true"));
        assert_eq!(env.get("TASK_BLOCKED_BY").map(String::as_str), Some("t1"));
        assert_eq!(env.get("SESSION_ID").map(String::as_str), Some("s"));

        let completed = HookContext::task_completed("t2", "completed", "ship it", "worker-a", None);
        let env = engine.build_env(HookEvent::TaskCompleted, &hook("td"), &completed);
        assert_eq!(env.get("TASK_ID").map(String::as_str), Some("t2"));
        assert_eq!(env.get("TASK_STATUS").map(String::as_str), Some("completed"));
        assert_eq!(env.get("TASK_SUBJECT").map(String::as_str), Some("ship it"));
        assert_eq!(env.get("TASK_OWNER").map(String::as_str), Some("worker-a"));
        assert!(!env.contains_key("TASK_BLOCKED"));
        assert!(!env.contains_key("TASK_BLOCKED_BY"));
    }

    #[test]
    fn build_env_exposes_stop_failure_variables() {
        let engine = HookEngine::new(HooksConfig::default(), std::env::temp_dir());
        let ctx = HookContext::stop_failure("failed", "provider_error", "provider down", Some("sess-3"));
        let env = engine.build_env(HookEvent::StopFailure, &hook("sf"), &ctx);
        assert_eq!(env.get("STOP_STATUS").map(String::as_str), Some("failed"));
        assert_eq!(env.get("STOP_ERROR_KIND").map(String::as_str), Some("provider_error"));
        assert_eq!(env.get("STOP_ERROR_MESSAGE").map(String::as_str), Some("provider down"));
        assert_eq!(env.get("SESSION_ID").map(String::as_str), Some("sess-3"));
        assert!(!env.contains_key("TURN_STATUS"));
    }

    #[test]
    fn build_env_omits_missing_new_event_variables_and_truncates_long_values() {
        let engine = HookEngine::new(HooksConfig::default(), std::env::temp_dir());

        let empty = HookContext::default();
        for event in [
            HookEvent::PostCompact,
            HookEvent::PermissionDenied,
            HookEvent::Notification,
            HookEvent::TaskCreated,
            HookEvent::TaskCompleted,
            HookEvent::StopFailure,
        ] {
            let env = engine.build_env(event, &hook("empty"), &empty);
            assert_eq!(env.get("HOOK_EVENT").map(String::as_str), Some(event.as_str()));
            for key in [
                "COMPACT_STRATEGY",
                "PERMISSION_DENIED_SOURCE",
                "NOTIFICATION_TEXT",
                "TASK_ID",
                "STOP_ERROR_MESSAGE",
            ] {
                assert!(!env.contains_key(key), "{} must omit {key}", event.as_str());
            }
        }

        let long_text = "x".repeat(MAX_HOOK_TEXT_BYTES * 2);
        let notification = HookContext::notification("background_notice", &long_text, None);
        let env = engine.build_env(HookEvent::Notification, &hook("big"), &notification);
        let value = env.get("NOTIFICATION_TEXT").expect("notification text");
        assert!(value.len() <= MAX_HOOK_TEXT_BYTES, "len={}", value.len());
        assert!(value.ends_with("...[truncated]"));

        let denied = HookContext::permission_denied("Spawn", &json!({}), "exec", "pre_tool_use_hook", &long_text);
        let env = engine.build_env(HookEvent::PermissionDenied, &hook("big"), &denied);
        let reason = env.get("PERMISSION_DENIED_REASON").expect("reason");
        assert!(reason.len() <= MAX_HOOK_TEXT_BYTES);
        assert!(reason.ends_with("...[truncated]"));

        let stopped = HookContext::stop_failure("failed", "api_error", &long_text, None);
        let env = engine.build_env(HookEvent::StopFailure, &hook("big"), &stopped);
        let message = env.get("STOP_ERROR_MESSAGE").expect("message");
        assert!(message.len() <= MAX_HOOK_TEXT_BYTES);
        assert!(message.ends_with("...[truncated]"));
    }

    #[test]
    fn merge_and_append_hooks_cover_new_events() {
        let mut engine = HookEngine::new(HooksConfig::default(), std::env::temp_dir());
        let additional = HooksConfig {
            post_compact: vec![hook("pc-a")],
            permission_denied: vec![hook("pd-a")],
            notification: vec![hook("nt-a")],
            task_created: vec![hook("tc-a")],
            task_completed: vec![hook("td-a")],
            stop_failure: vec![hook("sf-a")],
            ..Default::default()
        };
        engine.merge_hooks(additional.clone());
        engine.merge_hooks(additional);
        assert_eq!(engine.config.post_compact.len(), 1);
        assert_eq!(engine.config.permission_denied.len(), 1);
        assert_eq!(engine.config.notification.len(), 1);
        assert_eq!(engine.config.task_created.len(), 1);
        assert_eq!(engine.config.task_completed.len(), 1);
        assert_eq!(engine.config.stop_failure.len(), 1);

        let mut target = HooksConfig {
            post_compact: vec![hook("user-pc")],
            ..Default::default()
        };
        let other = HooksConfig {
            post_compact: vec![hook("project-pc")],
            permission_denied: vec![hook("project-pd")],
            notification: vec![hook("project-nt")],
            task_created: vec![hook("project-tc")],
            task_completed: vec![hook("project-td")],
            stop_failure: vec![hook("project-sf")],
            ..Default::default()
        };
        append_hooks(&mut target, other);
        let names: Vec<&str> = target.post_compact.iter().map(|h| h.name.as_str()).collect();
        assert_eq!(names, vec!["user-pc", "project-pc"]);
        assert_eq!(target.permission_denied.len(), 1);
        assert_eq!(target.notification.len(), 1);
        assert_eq!(target.task_created.len(), 1);
        assert_eq!(target.task_completed.len(), 1);
        assert_eq!(target.stop_failure.len(), 1);
    }

    #[derive(Default)]
    struct WarnLogs {
        events: Mutex<Vec<HashMap<String, String>>>,
    }

    #[derive(Default)]
    struct FieldCollector {
        fields: HashMap<String, String>,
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
    }

    impl tracing::Subscriber for WarnLogs {
        fn register_callsite(&self, _metadata: &'static tracing::Metadata<'static>) -> tracing::subscriber::Interest {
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
            self.events.lock().unwrap().push(collector.fields);
        }

        fn enter(&self, _span: &tracing::span::Id) {}

        fn exit(&self, _span: &tracing::span::Id) {}
    }

    #[test]
    fn warn_ignored_filters_flags_non_tool_new_events_only() {
        let mut post_compact = hook("bad-post-compact");
        post_compact.tool_match = vec!["Read".to_string()];
        let mut notification = hook("bad-notification");
        notification.file_match = vec!["*.rs".to_string()];
        let mut permission_denied = hook("good-permission-denied");
        permission_denied.tool_match = vec!["Write".to_string()];
        let config = HooksConfig {
            post_compact: vec![post_compact],
            notification: vec![notification],
            permission_denied: vec![permission_denied],
            ..Default::default()
        };

        let logs = Arc::new(WarnLogs::default());
        let guard = tracing::subscriber::set_default(logs.clone());
        warn_ignored_filters(&config);
        drop(guard);

        let events = logs.events.lock().unwrap();
        assert_eq!(events.len(), 2, "{events:?}");
        let warned_events: Vec<&str> = events
            .iter()
            .filter_map(|fields| fields.get("event").map(String::as_str))
            .collect();
        assert!(warned_events.contains(&"post_compact"), "{events:?}");
        assert!(warned_events.contains(&"notification"), "{events:?}");
        assert!(!warned_events.contains(&"permission_denied"), "{events:?}");
    }
}
