use super::*;

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Duration;
    use serde_json::json;

    // ── Test helpers ────────────────────────────────────────────────────

    fn tool_use_block(id: &str, name: &str) -> ContentBlock {
        ContentBlock::ToolUse {
            id: id.to_string(),
            name: name.to_string(),
            input: json!({}),
            extra: None,
        }
    }

    fn tool_result_block(id: &str, content: &str) -> ContentBlock {
        ContentBlock::ToolResult {
            tool_use_id: id.to_string(),
            content: content.to_string(),
            is_error: false,
        }
    }

    fn text_block(text: &str) -> ContentBlock {
        ContentBlock::Text { text: text.to_string() }
    }

    fn assistant_msg(blocks: Vec<ContentBlock>) -> Message {
        Message::new(Role::Assistant, blocks)
    }

    fn user_msg(blocks: Vec<ContentBlock>) -> Message {
        Message::new(Role::User, blocks)
    }

    fn assistant_msg_at(blocks: Vec<ContentBlock>, ts: chrono::DateTime<Utc>) -> Message {
        Message {
            role: Role::Assistant,
            content: blocks,
            timestamp: Some(ts),
            turn_id: None,
        }
    }

    fn default_config() -> CompactConfig {
        CompactConfig::default()
    }

    // ── build_tool_name_map ─────────────────────────────────────────────

    #[test]
    fn tool_name_map_from_single_assistant() {
        let msgs = vec![assistant_msg(vec![
            tool_use_block("t1", "Read"),
            tool_use_block("t2", "ExecCommand"),
        ])];
        let map = build_tool_name_map(&msgs);
        assert_eq!(map.get("t1").unwrap(), "Read");
        assert_eq!(map.get("t2").unwrap(), "ExecCommand");
    }

    #[test]
    fn tool_name_map_ignores_non_tool_use() {
        let msgs = vec![
            user_msg(vec![text_block("hello")]),
            user_msg(vec![tool_result_block("t1", "output")]),
        ];
        let map = build_tool_name_map(&msgs);
        assert!(map.is_empty());
    }

    // ── is_compactable_and_live ─────────────────────────────────────────

    #[test]
    fn live_compactable_result_returns_true() {
        let tool_names: HashMap<String, String> = [("t1".into(), "Read".into())].into_iter().collect();
        let set: HashSet<&str> = ["Read"].into_iter().collect();
        let protected: HashSet<&str> = HashSet::new();
        let block = tool_result_block("t1", "file content here");
        assert!(is_compactable_and_live(&block, &tool_names, &set, &protected));
    }

    #[test]
    fn protected_result_returns_false() {
        let tool_names: HashMap<String, String> = [("t1".into(), "Read".into())].into_iter().collect();
        let set: HashSet<&str> = ["Read"].into_iter().collect();
        let protected: HashSet<&str> = ["t1"].into_iter().collect();
        let block = tool_result_block("t1", "file content here");
        assert!(!is_compactable_and_live(&block, &tool_names, &set, &protected));
    }

    #[test]
    fn already_cleared_result_returns_false() {
        let tool_names: HashMap<String, String> = [("t1".into(), "Read".into())].into_iter().collect();
        let set: HashSet<&str> = ["Read"].into_iter().collect();
        let protected: HashSet<&str> = HashSet::new();
        let block = tool_result_block("t1", CLEARED_TOOL_RESULT);
        assert!(!is_compactable_and_live(&block, &tool_names, &set, &protected));
    }

    #[test]
    fn non_compactable_tool_returns_false() {
        let tool_names: HashMap<String, String> = [("t1".into(), "Skill".into())].into_iter().collect();
        let set: HashSet<&str> = ["Read", "ExecCommand"].into_iter().collect();
        let protected: HashSet<&str> = HashSet::new();
        let block = tool_result_block("t1", "result");
        assert!(!is_compactable_and_live(&block, &tool_names, &set, &protected));
    }

    #[test]
    fn text_block_returns_false() {
        let tool_names = HashMap::new();
        let set: HashSet<&str> = ["Read"].into_iter().collect();
        let protected: HashSet<&str> = HashSet::new();
        let block = text_block("hello");
        assert!(!is_compactable_and_live(&block, &tool_names, &set, &protected));
    }

    #[test]
    fn unknown_tool_use_id_returns_false() {
        let tool_names = HashMap::new(); // no ToolUse registered
        let set: HashSet<&str> = ["Read"].into_iter().collect();
        let protected: HashSet<&str> = HashSet::new();
        let block = tool_result_block("orphan", "data");
        assert!(!is_compactable_and_live(&block, &tool_names, &set, &protected));
    }

    // ── time_trigger ────────────────────────────────────────────────────

    #[test]
    fn time_trigger_fires_when_gap_exceeded() {
        let old_ts = Utc::now() - Duration::seconds(3700);
        let msgs = vec![assistant_msg_at(vec![text_block("hi")], old_ts)];
        let config = CompactConfig {
            micro_gap_seconds: 3600,
            ..default_config()
        };
        assert!(time_trigger(&msgs, &config));
    }

    #[test]
    fn time_trigger_silent_when_within_gap() {
        let recent_ts = Utc::now() - Duration::seconds(1800);
        let msgs = vec![assistant_msg_at(vec![text_block("hi")], recent_ts)];
        let config = CompactConfig {
            micro_gap_seconds: 3600,
            ..default_config()
        };
        assert!(!time_trigger(&msgs, &config));
    }

    #[test]
    fn time_trigger_silent_when_no_timestamp() {
        let msgs = vec![assistant_msg(vec![text_block("hi")])];
        let config = default_config();
        assert!(!time_trigger(&msgs, &config));
    }

    #[test]
    fn time_trigger_uses_latest_assistant() {
        let old_ts = Utc::now() - Duration::seconds(7200);
        let recent_ts = Utc::now() - Duration::seconds(100);
        let msgs = vec![
            assistant_msg_at(vec![text_block("first")], old_ts),
            assistant_msg_at(vec![text_block("second")], recent_ts),
        ];
        let config = CompactConfig {
            micro_gap_seconds: 3600,
            ..default_config()
        };
        // The most recent assistant (100s ago) is within the gap.
        assert!(!time_trigger(&msgs, &config));
    }

    // ── count_trigger ───────────────────────────────────────────────────

    #[test]
    fn count_trigger_fires_above_threshold() {
        // keep_recent=3, threshold=6. The latest round is protected, so
        // create 8 results to leave 7 consumed results eligible for compaction.
        let mut msgs = Vec::new();
        for i in 0..8 {
            let id = format!("t{i}");
            msgs.push(assistant_msg(vec![tool_use_block(&id, "Read")]));
            msgs.push(user_msg(vec![tool_result_block(&id, "data")]));
        }
        let config = CompactConfig {
            micro_keep_recent: 3,
            ..default_config()
        };
        assert!(count_trigger(&msgs, &config));
    }

    #[test]
    fn count_trigger_silent_at_threshold() {
        // keep_recent=3, threshold=6. Seven results with the latest round
        // protected leave 6 consumed results, exactly at the threshold (not >).
        let mut msgs = Vec::new();
        for i in 0..7 {
            let id = format!("t{i}");
            msgs.push(assistant_msg(vec![tool_use_block(&id, "Read")]));
            msgs.push(user_msg(vec![tool_result_block(&id, "data")]));
        }
        let config = CompactConfig {
            micro_keep_recent: 3,
            ..default_config()
        };
        assert!(!count_trigger(&msgs, &config));
    }

    #[test]
    fn count_trigger_ignores_unconsumed_tool_round() {
        let mut tool_uses = Vec::new();
        let mut tool_results = Vec::new();
        for i in 0..10 {
            let id = format!("current-{i}");
            tool_uses.push(tool_use_block(&id, "ExecCommand"));
            tool_results.push(tool_result_block(&id, "current output"));
        }
        let msgs = vec![assistant_msg(tool_uses), user_msg(tool_results)];
        let config = CompactConfig {
            micro_keep_recent: 5,
            ..default_config()
        };

        assert!(!count_trigger(&msgs, &config));

        // A batch larger than the threshold (5 * 2) must still not trigger.
        let mut tool_uses = Vec::new();
        let mut tool_results = Vec::new();
        for i in 0..12 {
            let id = format!("large-{i}");
            tool_uses.push(tool_use_block(&id, "ExecCommand"));
            tool_results.push(tool_result_block(&id, "current output"));
        }
        let msgs = vec![assistant_msg(tool_uses), user_msg(tool_results)];
        assert!(!count_trigger(&msgs, &config));
    }

    #[test]
    fn count_trigger_mixed_boundary_with_large_protected_round() {
        // Protected results must neither count toward the threshold nor mask
        // the exact consumed-results boundary (trigger is `count > keep * 2`).
        let build = |consumed: usize, protected: usize| {
            let mut msgs = Vec::new();
            for i in 0..consumed {
                let id = format!("h{i}");
                msgs.push(assistant_msg(vec![tool_use_block(&id, "Read")]));
                msgs.push(user_msg(vec![tool_result_block(&id, "history")]));
            }
            let uses: Vec<ContentBlock> = (0..protected)
                .map(|i| tool_use_block(&format!("p{i}"), "ExecCommand"))
                .collect();
            let results: Vec<ContentBlock> = (0..protected)
                .map(|i| tool_result_block(&format!("p{i}"), "current"))
                .collect();
            msgs.push(assistant_msg(uses));
            msgs.push(user_msg(results));
            msgs
        };

        let keep5 = CompactConfig {
            micro_keep_recent: 5,
            ..default_config()
        };
        assert!(!count_trigger(&build(10, 10), &keep5)); // 10 == 5 * 2
        assert!(count_trigger(&build(11, 10), &keep5)); // 11 > 5 * 2

        // Same boundary with keep=3 (threshold 6): the 6/7 split requested by
        // the review, plus a large protected round that must not inflate count.
        let keep3 = CompactConfig {
            micro_keep_recent: 3,
            ..default_config()
        };
        assert!(!count_trigger(&build(6, 10), &keep3)); // 6 == 3 * 2
        assert!(count_trigger(&build(7, 10), &keep3)); // 7 > 3 * 2
    }

    #[test]
    fn protects_mixed_compactable_and_non_compactable_tool_use_batch() {
        let mut msgs = vec![
            assistant_msg(vec![tool_use_block("t0", "Read")]),
            user_msg(vec![tool_result_block("t0", "old-0")]),
            assistant_msg(vec![tool_use_block("t1", "Read")]),
            user_msg(vec![tool_result_block("t1", "old-1")]),
            assistant_msg(vec![
                tool_use_block("p-read", "Read"),
                tool_use_block("p-skill", "Skill"),
            ]),
            user_msg(vec![
                tool_result_block("p-read", "current-read"),
                tool_result_block("p-skill", "current-skill"),
            ]),
        ];
        let config = CompactConfig {
            micro_keep_recent: 1,
            compactable_tools: vec!["Read".into(), "ExecCommand".into()],
            ..default_config()
        };

        let result = microcompact(&mut msgs, &config);
        assert_eq!(result.cleared_count, 1);
        assert_eq!(result.estimated_tokens_freed, "old-0".len() / 4);
        // Only t0 is cleared; t1 stays within keep=1.
        match &msgs[1].content[0] {
            ContentBlock::ToolResult { content, .. } => assert_eq!(content, CLEARED_TOOL_RESULT),
            _ => panic!("expected ToolResult"),
        }
        match &msgs[3].content[0] {
            ContentBlock::ToolResult { content, .. } => assert_eq!(content, "old-1"),
            _ => panic!("expected ToolResult"),
        }
        // Both members of the latest batch are preserved: compactable one is
        // protected, non-compactable one is skipped by tool filter.
        match &msgs[5].content[0] {
            ContentBlock::ToolResult { content, .. } => assert_eq!(content, "current-read"),
            _ => panic!("expected ToolResult"),
        }
        match &msgs[5].content[1] {
            ContentBlock::ToolResult { content, .. } => assert_eq!(content, "current-skill"),
            _ => panic!("expected ToolResult"),
        }
    }

    #[test]
    fn time_trigger_still_protects_unconsumed_tool_round() {
        let old_ts = Utc::now() - Duration::seconds(7200);
        let mut msgs = vec![
            assistant_msg(vec![tool_use_block("t0", "Read")]),
            user_msg(vec![tool_result_block("t0", "old-0")]),
            assistant_msg(vec![tool_use_block("t1", "Read")]),
            user_msg(vec![tool_result_block("t1", "old-1")]),
            assistant_msg_at(vec![tool_use_block("current", "Read")], old_ts),
            user_msg(vec![tool_result_block("current", "current-data")]),
        ];
        let config = CompactConfig {
            micro_enabled: true,
            micro_gap_seconds: 3600,
            micro_keep_recent: 1,
            ..default_config()
        };

        // Only the time trigger fires: 2 consumed results are not > 1 * 2.
        assert!(time_trigger(&msgs, &config));
        assert!(!count_trigger(&msgs, &config));
        assert!(should_microcompact(&msgs, &config));

        let result = microcompact(&mut msgs, &config);
        // Even with an old timestamp on the latest assistant, its tool batch
        // is unconsumed and must survive; of the consumed results keep 1.
        assert_eq!(result.cleared_count, 1);
        assert_eq!(result.estimated_tokens_freed, "old-0".len() / 4);
        match &msgs[1].content[0] {
            ContentBlock::ToolResult { content, .. } => assert_eq!(content, CLEARED_TOOL_RESULT),
            _ => panic!("expected ToolResult"),
        }
        match &msgs[3].content[0] {
            ContentBlock::ToolResult { content, .. } => assert_eq!(content, "old-1"),
            _ => panic!("expected ToolResult"),
        }
        match &msgs[5].content[0] {
            ContentBlock::ToolResult { content, .. } => assert_eq!(content, "current-data"),
            _ => panic!("expected ToolResult"),
        }
    }

    #[test]
    fn unconsumed_ids_come_from_latest_assistant_batch_only() {
        let msgs = vec![
            assistant_msg(vec![tool_use_block("old-1", "Read"), tool_use_block("old-2", "Read")]),
            user_msg(vec![tool_result_block("old-1", "a"), tool_result_block("old-2", "b")]),
            assistant_msg(vec![tool_use_block("current-1", "ExecCommand"), text_block("hi")]),
            user_msg(vec![tool_result_block("current-1", "out")]),
        ];
        let ids = unconsumed_tool_result_ids(&msgs);
        assert_eq!(ids, ["current-1"].into_iter().collect());
    }

    // ── microcompact ────────────────────────────────────────────────────

    #[test]
    fn clears_oldest_keeps_recent() {
        // Five tool results, with the latest round protected. Keep two of the
        // four consumed results, so only the two oldest are cleared.
        let mut msgs = Vec::new();
        for i in 0..5 {
            let id = format!("t{i}");
            msgs.push(assistant_msg(vec![tool_use_block(&id, "Read")]));
            msgs.push(user_msg(vec![tool_result_block(&id, &format!("data-{i}"))]));
        }
        let config = CompactConfig {
            micro_keep_recent: 2,
            ..default_config()
        };

        let result = microcompact(&mut msgs, &config);
        assert_eq!(result.cleared_count, 2);
        assert!(result.estimated_tokens_freed > 0);

        // First two consumed results (indices 1,3) should be cleared.
        for idx in [1, 3] {
            let content = match &msgs[idx].content[0] {
                ContentBlock::ToolResult { content, .. } => content.as_str(),
                _ => panic!("expected ToolResult"),
            };
            assert_eq!(content, CLEARED_TOOL_RESULT);
        }
        // The remaining consumed results and protected current result survive.
        for (idx, expected) in [(5, "data-2"), (7, "data-3"), (9, "data-4")] {
            let content = match &msgs[idx].content[0] {
                ContentBlock::ToolResult { content, .. } => content.as_str(),
                _ => panic!("expected ToolResult"),
            };
            assert_eq!(content, expected);
        }
    }

    #[test]
    fn no_clear_when_below_keep_recent() {
        let mut msgs = vec![
            assistant_msg(vec![tool_use_block("t1", "Read")]),
            user_msg(vec![tool_result_block("t1", "data")]),
        ];
        let config = CompactConfig {
            micro_keep_recent: 5,
            ..default_config()
        };
        let result = microcompact(&mut msgs, &config);
        assert_eq!(result.cleared_count, 0);
        assert_eq!(result.estimated_tokens_freed, 0);
    }

    #[test]
    fn preserves_every_result_in_the_unconsumed_tool_round() {
        let mut msgs = Vec::new();
        for i in 0..6 {
            let id = format!("history-{i}");
            msgs.push(assistant_msg(vec![tool_use_block(&id, "ExecCommand")]));
            msgs.push(user_msg(vec![tool_result_block(&id, &format!("history output {i}"))]));
        }

        let mut current_calls = Vec::new();
        let mut current_results = Vec::new();
        for i in 0..10 {
            let id = format!("current-{i}");
            current_calls.push(tool_use_block(&id, "ExecCommand"));
            current_results.push(tool_result_block(&id, &format!("current output {i}")));
        }
        msgs.push(assistant_msg(current_calls));
        msgs.push(user_msg(current_results));

        let config = CompactConfig {
            micro_keep_recent: 5,
            ..default_config()
        };
        let result = microcompact(&mut msgs, &config);

        assert_eq!(result.cleared_count, 1);
        for i in 0..10 {
            let ContentBlock::ToolResult { content, .. } = &msgs.last().unwrap().content[i] else {
                panic!("expected ToolResult");
            };
            assert_eq!(content, &format!("current output {i}"));
        }
    }

    #[test]
    fn latest_assistant_without_tool_use_protects_nothing() {
        let mut msgs = Vec::new();
        for i in 0..4 {
            let id = format!("t{i}");
            msgs.push(assistant_msg(vec![tool_use_block(&id, "Read")]));
            msgs.push(user_msg(vec![tool_result_block(&id, &format!("data-{i}"))]));
        }
        msgs.push(assistant_msg(vec![text_block("final answer")]));
        let config = CompactConfig {
            micro_keep_recent: 1,
            ..default_config()
        };

        let result = microcompact(&mut msgs, &config);
        // No protected ids: all 4 results are consumed, keep 1 → clear 3.
        assert_eq!(result.cleared_count, 3);
        for (idx, expected) in [
            (1, CLEARED_TOOL_RESULT),
            (3, CLEARED_TOOL_RESULT),
            (5, CLEARED_TOOL_RESULT),
            (7, "data-3"),
        ] {
            let content = match &msgs[idx].content[0] {
                ContentBlock::ToolResult { content, .. } => content.as_str(),
                _ => panic!("expected ToolResult"),
            };
            assert_eq!(content, expected);
        }
    }

    #[test]
    fn skips_non_compactable_tools() {
        let mut msgs = vec![
            assistant_msg(vec![tool_use_block("t0", "Read")]),
            user_msg(vec![tool_result_block("t0", "older-file-data")]),
            assistant_msg(vec![tool_use_block("t1", "Read")]),
            user_msg(vec![tool_result_block("t1", "file-data")]),
            assistant_msg(vec![tool_use_block("t2", "Skill")]),
            user_msg(vec![tool_result_block("t2", "skill-output")]),
            assistant_msg(vec![tool_use_block("t3", "ExecCommand")]),
            user_msg(vec![tool_result_block("t3", "bash-output")]),
        ];
        // compactable_tools does NOT include Skill.
        let config = CompactConfig {
            micro_keep_recent: 1,
            compactable_tools: vec!["Read".into(), "ExecCommand".into()],
            ..default_config()
        };

        let result = microcompact(&mut msgs, &config);
        // Only the oldest consumed Read(t0) should be cleared. The Skill result
        // is non-compactable and ExecCommand(t3) is the protected current round.
        assert_eq!(result.cleared_count, 1);

        // Skill result untouched.
        match &msgs[5].content[0] {
            ContentBlock::ToolResult { content, .. } => {
                assert_eq!(content, "skill-output");
            }
            _ => panic!("expected ToolResult"),
        }
    }

    #[test]
    fn does_not_recleared_already_cleared() {
        let mut msgs = vec![
            assistant_msg(vec![tool_use_block("t0", "Read")]),
            user_msg(vec![tool_result_block("t0", CLEARED_TOOL_RESULT)]),
            assistant_msg(vec![tool_use_block("t1", "Read")]),
            user_msg(vec![tool_result_block("t1", "live-data")]),
            assistant_msg(vec![tool_use_block("t2", "Read")]),
            user_msg(vec![tool_result_block("t2", "current-data")]),
        ];
        let config = CompactConfig {
            micro_keep_recent: 1,
            ..default_config()
        };
        let result = microcompact(&mut msgs, &config);
        // t0 already cleared → not in compactable list.
        // t1 is consumed but remains within the keep budget; t2 is protected.
        assert_eq!(result.cleared_count, 0);
    }

    #[test]
    fn empty_messages_returns_zero() {
        let mut msgs: Vec<Message> = Vec::new();
        let result = microcompact(&mut msgs, &default_config());
        assert_eq!(result.cleared_count, 0);
        assert_eq!(result.estimated_tokens_freed, 0);
    }

    #[test]
    fn message_count_and_order_preserved() {
        let mut msgs = vec![
            assistant_msg(vec![tool_use_block("t1", "Read")]),
            user_msg(vec![tool_result_block("t1", &"a".repeat(100))]),
            assistant_msg(vec![tool_use_block("t2", "Read")]),
            user_msg(vec![tool_result_block("t2", &"b".repeat(100))]),
            assistant_msg(vec![tool_use_block("t3", "Read")]),
            user_msg(vec![tool_result_block("t3", &"c".repeat(100))]),
        ];
        let original_len = msgs.len();
        let config = CompactConfig {
            micro_keep_recent: 1,
            ..default_config()
        };
        microcompact(&mut msgs, &config);

        assert_eq!(msgs.len(), original_len);
        // Roles alternate: Assistant, User, Assistant, User, ...
        for (i, msg) in msgs.iter().enumerate() {
            let expected = if i % 2 == 0 { Role::Assistant } else { Role::User };
            assert_eq!(msg.role, expected);
        }
    }

    #[test]
    fn token_estimate_proportional_to_content() {
        let long_content = "x".repeat(400); // ~100 tokens
        let mut msgs = vec![
            assistant_msg(vec![tool_use_block("t0", "Read")]),
            user_msg(vec![tool_result_block("t0", &long_content)]),
            assistant_msg(vec![tool_use_block("t1", "Read")]),
            user_msg(vec![tool_result_block("t1", "keep")]),
            assistant_msg(vec![tool_use_block("t2", "Read")]),
            user_msg(vec![tool_result_block("t2", "current")]),
        ];
        let config = CompactConfig {
            micro_keep_recent: 1,
            ..default_config()
        };
        let result = microcompact(&mut msgs, &config);
        assert_eq!(result.cleared_count, 1);
        assert_eq!(result.estimated_tokens_freed, 100); // 400 / 4
    }

    // ── should_microcompact ─────────────────────────────────────────────

    #[test]
    fn should_returns_false_when_disabled() {
        let old_ts = Utc::now() - Duration::seconds(7200);
        let msgs = vec![assistant_msg_at(vec![text_block("hi")], old_ts)];
        let config = CompactConfig {
            enabled: false,
            micro_gap_seconds: 3600,
            ..default_config()
        };
        assert!(!should_microcompact(&msgs, &config));
    }

    // #271: microcompact clears early tool results, so models lose earlier
    // output and repeat work. It must stay off unless explicitly enabled.
    #[test]
    fn should_stays_off_by_default_even_with_time_trigger() {
        let old_ts = Utc::now() - Duration::seconds(7200);
        let msgs = vec![assistant_msg_at(vec![text_block("hi")], old_ts)];
        assert!(
            !should_microcompact(&msgs, &default_config()),
            "the default config must not run microcompact"
        );
    }

    #[test]
    fn should_stays_off_by_default_even_with_count_trigger() {
        let mut msgs = Vec::new();
        for i in 0..12 {
            msgs.push(assistant_msg(vec![tool_use_block(&format!("t{i}"), "Read")]));
            msgs.push(user_msg(vec![tool_result_block(&format!("t{i}"), "data")]));
        }
        assert!(!should_microcompact(&msgs, &default_config()));
    }

    #[test]
    fn should_runs_when_micro_enabled() {
        let old_ts = Utc::now() - Duration::seconds(7200);
        let msgs = vec![assistant_msg_at(vec![text_block("hi")], old_ts)];
        let config = CompactConfig {
            micro_enabled: true,
            micro_gap_seconds: 3600,
            ..default_config()
        };
        assert!(should_microcompact(&msgs, &config));
    }

    fn many_compactable_results(count: usize) -> Vec<Message> {
        let mut msgs = Vec::new();
        for i in 0..count {
            msgs.push(assistant_msg(vec![tool_use_block(&format!("t{i}"), "Read")]));
            msgs.push(user_msg(vec![tool_result_block(&format!("t{i}"), "data")]));
        }
        msgs
    }

    #[test]
    fn time_only_mode_triggers_on_gap_even_below_count_threshold() {
        let old_ts = Utc::now() - Duration::seconds(7200);
        let msgs = vec![assistant_msg_at(vec![text_block("hi")], old_ts)];
        let config = CompactConfig {
            micro_enabled: true,
            micro_time_only: true,
            micro_gap_seconds: 3600,
            ..default_config()
        };
        assert!(!count_trigger(&msgs, &config), "count trigger must not be active");
        assert!(should_microcompact(&msgs, &config));
    }

    #[test]
    fn time_only_mode_ignores_count_trigger_when_gap_not_reached() {
        // 12 compactable results would exceed keep_recent * 2 = 10; the latest
        // assistant message has no timestamp so the time trigger cannot fire.
        let msgs = many_compactable_results(12);
        let time_only = CompactConfig {
            micro_enabled: true,
            micro_time_only: true,
            micro_gap_seconds: 3600,
            ..default_config()
        };
        assert!(!should_microcompact(&msgs, &time_only));

        // Same messages with the combined triggers keep the existing behavior.
        let combined = CompactConfig {
            micro_enabled: true,
            micro_time_only: false,
            micro_gap_seconds: 3600,
            ..default_config()
        };
        assert!(should_microcompact(&msgs, &combined));
    }

    #[test]
    fn time_only_mode_requires_micro_enabled() {
        let old_ts = Utc::now() - Duration::seconds(7200);
        let msgs = vec![assistant_msg_at(vec![text_block("hi")], old_ts)];
        let config = CompactConfig {
            micro_enabled: false,
            micro_time_only: true,
            micro_gap_seconds: 3600,
            ..default_config()
        };
        assert!(!should_microcompact(&msgs, &config));
    }

    #[test]
    fn time_only_mode_still_respects_system_enabled() {
        let old_ts = Utc::now() - Duration::seconds(7200);
        let msgs = vec![assistant_msg_at(vec![text_block("hi")], old_ts)];
        let config = CompactConfig {
            enabled: false,
            micro_enabled: true,
            micro_time_only: true,
            micro_gap_seconds: 3600,
            ..default_config()
        };
        assert!(!should_microcompact(&msgs, &config));
    }

    #[test]
    fn time_only_mode_boundary_uses_gap_threshold() {
        let config = CompactConfig {
            micro_enabled: true,
            micro_time_only: true,
            micro_gap_seconds: 600,
            ..default_config()
        };
        let below = vec![assistant_msg_at(
            vec![text_block("hi")],
            Utc::now() - Duration::seconds(599),
        )];
        let at = vec![assistant_msg_at(
            vec![text_block("hi")],
            Utc::now() - Duration::seconds(601),
        )];
        assert!(!should_microcompact(&below, &config));
        assert!(should_microcompact(&at, &config));
    }

    #[test]
    fn keep_recent_floored_at_one() {
        // Even with keep_recent=0, we never clear everything.
        let mut msgs = vec![
            assistant_msg(vec![tool_use_block("t0", "Read")]),
            user_msg(vec![tool_result_block("t0", "data-0")]),
            assistant_msg(vec![tool_use_block("t1", "Read")]),
            user_msg(vec![tool_result_block("t1", "data-1")]),
            assistant_msg(vec![tool_use_block("t2", "Read")]),
            user_msg(vec![tool_result_block("t2", "data-2")]),
        ];
        let config = CompactConfig {
            micro_keep_recent: 0,
            ..default_config()
        };
        let result = microcompact(&mut msgs, &config);
        // Two consumed results, keep at least 1 → clear 1.
        assert_eq!(result.cleared_count, 1);
        // The protected current result (t2) must survive.
        match &msgs[5].content[0] {
            ContentBlock::ToolResult { content, .. } => {
                assert_eq!(content, "data-2");
            }
            _ => panic!("expected ToolResult"),
        }
    }
}
