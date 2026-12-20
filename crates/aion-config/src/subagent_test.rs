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
}
