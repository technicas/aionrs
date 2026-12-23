use super::*;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_values_match_existing_subagent_constants() {
        let config = SubagentConfig::default();
        assert_eq!(config.max_parallel, 5);
        assert_eq!(config.max_turns, 200);
        assert_eq!(config.max_output_tokens, 4096);
        assert_eq!(config.max_total, 32);
    }

    #[test]
    fn toml_defaults_fill_missing_fields() {
        let config: SubagentConfig = toml::from_str("max_parallel = 2\n").unwrap();
        assert_eq!(config.max_parallel, 2);
        assert_eq!(config.max_turns, 200);
        assert_eq!(config.max_output_tokens, 4096);
        assert_eq!(config.max_total, 32);
    }

    #[test]
    fn clamp_brings_out_of_range_values_into_bounds() {
        let clamped = SubagentConfig {
            max_parallel: 0,
            max_turns: 5000,
            max_output_tokens: 1,
            max_total: 999,
            ..Default::default()
        }
        .clamped();

        assert_eq!(clamped.max_parallel, SubagentConfig::MIN_MAX_PARALLEL);
        assert_eq!(clamped.max_turns, SubagentConfig::MAX_MAX_TURNS);
        assert_eq!(clamped.max_output_tokens, SubagentConfig::MIN_MAX_OUTPUT_TOKENS);
        assert_eq!(clamped.max_total, SubagentConfig::MAX_MAX_TOTAL);
    }

    #[test]
    fn clamp_keeps_values_within_bounds_unchanged() {
        let config = SubagentConfig {
            max_parallel: 8,
            max_turns: 50,
            max_output_tokens: 512,
            max_total: 10,
            ..Default::default()
        };
        assert_eq!(config.clone().clamped(), config);
    }

    #[test]
    fn config_file_parses_subagent_section() {
        let file: crate::config::ConfigFile = toml::from_str(
            r#"
[subagent]
max_parallel = 3
max_turns = 40
max_output_tokens = 2048
max_total = 12
"#,
        )
        .unwrap();

        assert_eq!(file.subagent.max_parallel, 3);
        assert_eq!(file.subagent.max_turns, 40);
        assert_eq!(file.subagent.max_output_tokens, 2048);
        assert_eq!(file.subagent.max_total, 12);
    }

    #[test]
    fn notify_defaults_are_enabled_with_1000_char_excerpt() {
        let config = SubagentConfig::default();
        assert!(config.notify_parent, "notify_parent must default to true");
        assert_eq!(config.notify_excerpt_chars, 1000);

        let parsed: SubagentConfig = toml::from_str("max_parallel = 2\n").unwrap();
        assert!(parsed.notify_parent);
        assert_eq!(parsed.notify_excerpt_chars, 1000);
    }

    #[test]
    fn notify_settings_parse_and_clamp() {
        let parsed: SubagentConfig = toml::from_str("notify_parent = false\nnotify_excerpt_chars = 250\n").unwrap();
        assert!(!parsed.notify_parent);
        assert_eq!(parsed.notify_excerpt_chars, 250);

        let clamped = SubagentConfig {
            notify_excerpt_chars: 999_999,
            ..Default::default()
        }
        .clamped();
        assert_eq!(clamped.notify_excerpt_chars, SubagentConfig::MAX_NOTIFY_EXCERPT_CHARS);
    }

    #[test]
    fn notify_background_tasks_defaults_true_and_parses_false() {
        let config = SubagentConfig::default();
        assert!(config.notify_background_tasks);

        let parsed: SubagentConfig = toml::from_str("max_parallel = 2\n").unwrap();
        assert!(parsed.notify_background_tasks);

        let disabled: SubagentConfig = toml::from_str("notify_background_tasks = false\n").unwrap();
        assert!(!disabled.notify_background_tasks);

        // Independent from notify_parent.
        let parent_off: SubagentConfig = toml::from_str("notify_parent = false\n").unwrap();
        assert!(parent_off.notify_background_tasks);
    }

    #[test]
    fn approval_modes_default_and_parse() {
        let config = SubagentConfig::default();
        assert_eq!(config.approval_channel, ApprovalChannelMode::Inherit);
        assert_eq!(config.approval_fallback, ApprovalFallbackMode::AutoApprove);

        let parsed: SubagentConfig =
            toml::from_str("approval_channel = \"auto_approve\"\napproval_fallback = \"deny\"\n").unwrap();
        assert_eq!(parsed.approval_channel, ApprovalChannelMode::AutoApprove);
        assert_eq!(parsed.approval_fallback, ApprovalFallbackMode::Deny);

        let inherit_deny: SubagentConfig = toml::from_str("approval_fallback = \"deny\"\n").unwrap();
        assert_eq!(inherit_deny.approval_channel, ApprovalChannelMode::Inherit);
        assert_eq!(inherit_deny.approval_fallback, ApprovalFallbackMode::Deny);
    }
}
