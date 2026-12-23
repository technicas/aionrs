use super::*;

#[cfg(test)]
mod tests {
    use super::*;

    fn default_limits() -> SubagentLimits {
        SubagentLimits {
            max_parallel: 5,
            max_turns: 200,
            max_output_tokens: 4096,
            max_total: 32,
        }
    }

    #[test]
    fn spawn_description_includes_delegation_judgement() {
        let description = build_description(&default_limits());
        assert!(description.contains("self-contained briefing"), "{description}");
        assert!(description.contains("file paths and line references"), "{description}");
        assert!(description.contains("do not delegate the thinking"), "{description}");
        assert!(description.contains("foreground"), "{description}");
        assert!(description.contains("run_in_background=true"), "{description}");
        assert!(description.contains("do not poll"), "{description}");
        assert!(description.contains("SendMessage"), "{description}");
        assert!(description.contains("ResumeAgent"), "{description}");
        assert!(description.contains("synthesize"), "{description}");
    }

    #[test]
    fn spawn_description_keeps_limits_and_exclusions() {
        let description = build_description(&default_limits());
        assert!(description.contains("Maximum 5 sub-agents per call"));
        assert!(description.contains("up to 200 model turns"));
        assert!(description.contains("4096 token output limit"));
        assert!(description.contains("Do NOT use for tasks that need shared state"));
    }
}
