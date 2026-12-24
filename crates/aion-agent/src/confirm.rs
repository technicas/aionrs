use std::collections::HashSet;
use std::io::{self, BufRead, Write};

pub struct ToolConfirmer {
    auto_approve: bool,
    allow_list: HashSet<String>,
    /// Test-only override that short-circuits interactive prompting.
    #[cfg(test)]
    forced_result: Option<ConfirmResult>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConfirmResult {
    Approved,
    Denied,
    Quit,
}

impl ToolConfirmer {
    pub fn new(auto_approve: bool, allow_list: Vec<String>) -> Self {
        Self {
            auto_approve,
            allow_list: allow_list.into_iter().collect(),
            #[cfg(test)]
            forced_result: None,
        }
    }

    /// Test-only: make the next confirmation return `result` without reading
    /// from stdin, so denial/quit branches can be exercised deterministically.
    #[cfg(test)]
    pub(crate) fn set_forced_result(&mut self, result: ConfirmResult) {
        self.forced_result = Some(result);
    }

    /// Returns whether auto-approve is enabled
    pub fn is_auto_approve(&self) -> bool {
        self.auto_approve
    }

    /// Whether `check` would prompt the user for this tool (i.e. neither
    /// auto-approve nor the allow list covers it).
    pub fn needs_confirmation(&self, tool_name: &str) -> bool {
        self.needs_confirmation_with_policy(tool_name, false)
    }

    /// Like [`Self::needs_confirmation`], but `force_prompt` always prompts
    /// even when auto-approve or the allow list would normally approve.
    pub fn needs_confirmation_with_policy(&self, tool_name: &str, force_prompt: bool) -> bool {
        force_prompt || (!self.auto_approve && !self.allow_list.contains(tool_name))
    }

    /// Add a tool name to the allow list at runtime.
    /// Used by skill context modifiers to grant auto-approval for specified tools.
    pub fn add_to_allow_list(&mut self, name: &str) {
        self.allow_list.insert(name.to_string());
    }

    /// Check if the tool needs confirmation. Returns the user's decision.
    pub fn check(&mut self, tool_name: &str, tool_input_display: &str) -> ConfirmResult {
        self.check_with_policy(tool_name, tool_input_display, false)
    }

    /// Like [`Self::check`], but `force_prompt` bypasses auto-approve and the
    /// allow list and never persists an "always" answer to the allow list.
    pub fn check_with_policy(
        &mut self,
        tool_name: &str,
        tool_input_display: &str,
        force_prompt: bool,
    ) -> ConfirmResult {
        if !force_prompt && (self.auto_approve || self.allow_list.contains(tool_name)) {
            return ConfirmResult::Approved;
        }

        #[cfg(test)]
        if let Some(result) = self.forced_result {
            return result;
        }

        eprint!(
            "\n[tool] {}({})\nAllow? [y]es / [n]o / [a]lways / [q]uit > ",
            tool_name, tool_input_display
        );
        io::stderr().flush().unwrap();

        let mut input = String::new();
        if io::stdin().lock().read_line(&mut input).is_err() {
            return ConfirmResult::Denied;
        }

        match input.trim().to_lowercase().as_str() {
            "y" | "yes" | "" => ConfirmResult::Approved,
            "a" | "always" => {
                if !force_prompt {
                    self.allow_list.insert(tool_name.to_string());
                }
                ConfirmResult::Approved
            }
            "q" | "quit" => ConfirmResult::Quit,
            _ => ConfirmResult::Denied,
        }
    }
}

#[cfg(test)]
#[path = "confirm_test.rs"]
mod confirm_test;
