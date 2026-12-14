use super::ToolPolicy;

#[test]
fn unrestricted_policy_allows_every_tool() {
    assert!(ToolPolicy::Unrestricted.allows("ExecCommand"));
}

#[test]
fn allow_only_policy_matches_exact_tool_names() {
    let policy = ToolPolicy::allow_only(["Read", "team_send_message"]);

    assert!(policy.allows("Read"));
    assert!(policy.allows("team_send_message"));
    assert!(!policy.allows("Write"));
    assert!(!policy.allows("read"));
}

#[test]
fn deny_policy_excludes_only_named_tools() {
    let policy = ToolPolicy::deny(["Skill"]);

    assert!(!policy.allows("Skill"));
    // Exact-name matching, same as AllowOnly: a different casing is another name.
    assert!(policy.allows("skill"));
    assert!(policy.allows("Read"));
    assert!(policy.allows("ExecCommand"));
    assert!(policy.allows("mcp_dynamic_tool"));
}

#[test]
fn deny_policy_with_multiple_names_excludes_each_of_them() {
    let policy = ToolPolicy::deny(["Skill", "Spawn"]);

    assert!(!policy.allows("Skill"));
    assert!(!policy.allows("Spawn"));
    assert!(policy.allows("ToolSearch"));
}

#[test]
fn empty_deny_policy_allows_every_tool() {
    let policy = ToolPolicy::deny(Vec::<String>::new());

    assert!(policy.allows("Skill"));
    assert!(policy.allows("Read"));
}
