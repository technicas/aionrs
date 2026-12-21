use std::collections::BTreeMap;
use std::path::Path;

use serde::{Deserialize, Serialize};

/// Maximum number of arguments accepted per configured language server.
pub const MAX_LSP_ARGS: usize = 32;
/// Maximum length in bytes of a single argument.
pub const MAX_LSP_ARG_BYTES: usize = 4096;
/// Maximum length in bytes of a configured language-server command.
pub const MAX_LSP_COMMAND_BYTES: usize = 1024;

/// One language server entry under `[lsp.<language>]`.
///
/// The server executable is started directly (never through a shell) with the
/// configured `command` and `args`; `root` (optional, relative to the session
/// workspace when not absolute) becomes the server working directory and
/// `rootUri`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LspServerConfig {
    /// Executable name or path of the language server.
    pub command: String,
    /// Arguments passed to the server (for example `["--stdio"]`).
    #[serde(default)]
    pub args: Vec<String>,
    /// Optional workspace root for the server; relative paths resolve against
    /// the session workspace.
    #[serde(default)]
    pub root: Option<String>,
    /// Set to `false` to keep the entry configured but disabled.
    #[serde(default = "default_lsp_enable")]
    pub enable: bool,
}

fn default_lsp_enable() -> bool {
    true
}

/// Language-server configuration: `[lsp.<language>]` tables keyed by language
/// name (`typescript`, `rust`, ...). An empty map means LSP is disabled: no
/// `LSP` tool is registered and edits do no diagnostics work.
///
/// Only the user-level config file may define `[lsp.*]`; project-level
/// `.aionrs.toml` entries are ignored (a repository must not be able to
/// choose which executables aionrs spawns).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(transparent)]
pub struct LspConfig {
    pub servers: BTreeMap<String, LspServerConfig>,
}

impl LspConfig {
    /// Normalize keys and values: lowercase language keys, drop entries with
    /// an empty/oversized command or invalid key, bound argument count/length.
    pub fn normalized(self) -> Self {
        let mut servers = BTreeMap::new();
        for (raw_language, mut server) in self.servers {
            let language = raw_language.trim().to_ascii_lowercase();
            if !valid_language_key(&language) {
                tracing::warn!(
                    target: "aion_config",
                    language = %raw_language,
                    "[lsp] invalid language name; entry ignored"
                );
                continue;
            }
            server.command = server.command.trim().to_string();
            if server.command.is_empty() || server.command.len() > MAX_LSP_COMMAND_BYTES {
                tracing::warn!(
                    target: "aion_config",
                    language = %language,
                    "[lsp] command is empty or too long; entry ignored"
                );
                continue;
            }
            if server.args.len() > MAX_LSP_ARGS {
                tracing::warn!(
                    target: "aion_config",
                    language = %language,
                    configured = server.args.len(),
                    max = MAX_LSP_ARGS,
                    "[lsp] too many args; extra args dropped"
                );
                server.args.truncate(MAX_LSP_ARGS);
            }
            for arg in &mut server.args {
                if arg.len() > MAX_LSP_ARG_BYTES {
                    tracing::warn!(
                        target: "aion_config",
                        language = %language,
                        "[lsp] argument too long; truncated"
                    );
                    let mut end = MAX_LSP_ARG_BYTES;
                    while end > 0 && !arg.is_char_boundary(end) {
                        end -= 1;
                    }
                    arg.truncate(end);
                }
            }
            server.root = server
                .root
                .take()
                .map(|root| root.trim().to_string())
                .filter(|root| !root.is_empty());
            servers.insert(language, server);
        }
        Self { servers }
    }

    /// Whether at least one enabled server entry is configured.
    pub fn has_enabled(&self) -> bool {
        self.servers.values().any(|server| server.enable)
    }

    pub fn is_empty(&self) -> bool {
        self.servers.is_empty()
    }

    /// Enabled entry for a language key.
    pub fn enabled(&self, language: &str) -> Option<&LspServerConfig> {
        self.servers.get(language).filter(|server| server.enable)
    }

    /// Names of all enabled language keys (for error messages / docs).
    pub fn enabled_languages(&self) -> Vec<&str> {
        self.servers
            .iter()
            .filter(|(_, server)| server.enable)
            .map(|(language, _)| language.as_str())
            .collect()
    }

    /// Find the configured language whose server should handle `path`.
    ///
    /// Matches by file extension against a built-in language table, or treats
    /// the configured key itself as the extension (so `[lsp.zig]` matches
    /// `.zig` files without a table entry).
    pub fn language_for_path(&self, path: &Path) -> Option<&str> {
        let extension = path.extension()?.to_string_lossy().to_ascii_lowercase();
        self.servers.iter().find_map(|(language, server)| {
            if !server.enable {
                return None;
            }
            if *language == extension || extensions_for_language(language).contains(&extension.as_str()) {
                Some(language.as_str())
            } else {
                None
            }
        })
    }
}

fn valid_language_key(language: &str) -> bool {
    !language.is_empty()
        && language.len() <= 64
        && language
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '+'))
}

/// Built-in language-name to file-extension table used when matching files to
/// configured `[lsp.<language>]` entries.
fn extensions_for_language(language: &str) -> &'static [&'static str] {
    match language {
        "typescript" => &["ts", "tsx", "mts", "cts"],
        "javascript" => &["js", "jsx", "mjs", "cjs"],
        "rust" => &["rs"],
        "python" => &["py", "pyi"],
        "go" => &["go"],
        "java" => &["java"],
        "c" => &["c", "h"],
        "cpp" | "c++" => &["cpp", "cc", "cxx", "hpp", "hh", "hxx", "h", "c"],
        "csharp" | "c#" => &["cs"],
        "json" => &["json", "jsonc"],
        "yaml" => &["yaml", "yml"],
        "css" => &["css"],
        "scss" => &["scss"],
        "html" => &["html", "htm"],
        "ruby" => &["rb"],
        "php" => &["php"],
        "lua" => &["lua"],
        "kotlin" => &["kt", "kts"],
        "swift" => &["swift"],
        "shellscript" | "bash" | "sh" => &["sh", "bash", "zsh"],
        "toml" => &["toml"],
        "markdown" => &["md", "markdown"],
        _ => &[],
    }
}

#[cfg(test)]
#[path = "lsp_test.rs"]
mod lsp_test;
