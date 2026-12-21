use std::collections::BTreeSet;

/// Runtime authorization policy for tools registered with an agent engine.
///
/// The policy is enforced both when tool definitions are sent to the model and
/// immediately before a requested tool is executed.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum ToolPolicy {
    /// Every registered tool is available.
    #[default]
    Unrestricted,
    /// Only tools whose exact names are present in the set are available.
    AllowOnly(BTreeSet<String>),
    /// Every registered tool except those whose exact names are in the set is
    /// available. Used to exclude specific built-in tools (for example `Skill`
    /// when the host injects its own skill index) without enumerating the rest
    /// of the tool surface, including dynamically registered MCP tools.
    Deny(BTreeSet<String>),
}

impl ToolPolicy {
    pub fn allow_only<I, S>(tool_names: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        Self::AllowOnly(tool_names.into_iter().map(Into::into).collect())
    }

    pub fn deny<I, S>(tool_names: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        Self::Deny(tool_names.into_iter().map(Into::into).collect())
    }

    /// Return a policy that additionally denies `tool_names`.
    ///
    /// Works by narrowing `AllowOnly` sets and extending `Deny` sets; used by
    /// the sub-agent spawner to fail closed when forced approval is enabled
    /// for a tool sub-agents have no approval channel for.
    pub fn denying<I, S>(self, tool_names: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        let denied: Vec<String> = tool_names.into_iter().map(Into::into).collect();
        if denied.is_empty() {
            return self;
        }
        match self {
            Self::Unrestricted => Self::Deny(denied.into_iter().collect()),
            Self::AllowOnly(mut allowed) => {
                for name in &denied {
                    allowed.remove(name);
                }
                Self::AllowOnly(allowed)
            }
            Self::Deny(mut existing) => {
                existing.extend(denied);
                Self::Deny(existing)
            }
        }
    }

    pub fn allows(&self, tool_name: &str) -> bool {
        match self {
            Self::Unrestricted => true,
            Self::AllowOnly(tool_names) => tool_names.contains(tool_name),
            Self::Deny(tool_names) => !tool_names.contains(tool_name),
        }
    }
}

#[cfg(test)]
#[path = "tool_policy_test.rs"]
mod tool_policy_test;
