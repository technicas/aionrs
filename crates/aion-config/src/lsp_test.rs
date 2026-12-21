use super::*;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_config_has_no_enabled_languages() {
        let config = LspConfig::default();
        assert!(!config.has_enabled());
        assert!(config.enabled_languages().is_empty());
        assert_eq!(config.language_for_path(Path::new("/a/b.ts")), None);
    }

    #[test]
    fn parses_toml_style_language_tables_via_config_file() {
        let toml_text = r#"
[lsp.typescript]
command = "typescript-language-server"
args = ["--stdio"]

[lsp.rust]
command = "rust-analyzer"
root = "crates"
"#;
        let file: crate::config::ConfigFile = toml::from_str(toml_text).unwrap();
        let config = file.lsp.normalized();
        assert!(config.has_enabled());
        assert_eq!(
            config.enabled("typescript").unwrap().command,
            "typescript-language-server"
        );
        assert_eq!(config.enabled("typescript").unwrap().args, vec!["--stdio".to_string()]);
        assert!(config.enabled("typescript").unwrap().enable);
        assert_eq!(config.enabled("rust").unwrap().root.as_deref(), Some("crates"));
        assert_eq!(config.enabled("rust").unwrap().args, Vec::<String>::new());
    }

    #[test]
    fn enable_false_disables_entry_but_keeps_it_configured() {
        let toml_text = r#"
[lsp.typescript]
command = "typescript-language-server"
args = ["--stdio"]
enable = false
"#;
        let file: crate::config::ConfigFile = toml::from_str(toml_text).unwrap();
        let config = file.lsp.normalized();
        assert!(!config.is_empty());
        assert!(!config.has_enabled());
        assert!(config.enabled("typescript").is_none());
        assert_eq!(config.language_for_path(Path::new("/a/b.ts")), None);
    }

    #[test]
    fn invalid_entries_are_dropped_and_keys_lowercased() {
        let mut servers = BTreeMap::new();
        servers.insert(
            "TypeScript".to_string(),
            LspServerConfig {
                command: "  typescript-language-server  ".to_string(),
                args: vec!["--stdio".to_string()],
                root: Some("   ".to_string()),
                enable: true,
            },
        );
        servers.insert(
            "empty".to_string(),
            LspServerConfig {
                command: "   ".to_string(),
                args: Vec::new(),
                root: None,
                enable: true,
            },
        );
        servers.insert(
            "bad key!".to_string(),
            LspServerConfig {
                command: "server".to_string(),
                args: Vec::new(),
                root: None,
                enable: true,
            },
        );
        let config = LspConfig { servers }.normalized();
        assert_eq!(config.servers.len(), 1);
        assert!(config.servers.contains_key("typescript"));
        assert_eq!(config.servers["typescript"].command, "typescript-language-server");
        assert_eq!(config.servers["typescript"].root, None);
    }

    #[test]
    fn oversized_args_are_bounded() {
        let mut servers = BTreeMap::new();
        servers.insert(
            "rust".to_string(),
            LspServerConfig {
                command: "rust-analyzer".to_string(),
                args: (0..40).map(|i| i.to_string()).collect(),
                root: None,
                enable: true,
            },
        );
        let config = LspConfig { servers }.normalized();
        assert_eq!(config.servers["rust"].args.len(), MAX_LSP_ARGS);
    }

    #[test]
    fn matches_known_language_extensions() {
        let config = LspConfig {
            servers: BTreeMap::from([
                (
                    "typescript".to_string(),
                    LspServerConfig {
                        command: "tls".to_string(),
                        args: vec!["--stdio".to_string()],
                        root: None,
                        enable: true,
                    },
                ),
                (
                    "rust".to_string(),
                    LspServerConfig {
                        command: "rust-analyzer".to_string(),
                        args: Vec::new(),
                        root: None,
                        enable: true,
                    },
                ),
            ]),
        };
        assert_eq!(config.language_for_path(Path::new("src/a.TSX")), Some("typescript"));
        assert_eq!(config.language_for_path(Path::new("src/main.rs")), Some("rust"));
        assert_eq!(config.language_for_path(Path::new("README.md")), None);
    }

    #[test]
    fn unknown_language_key_matches_its_own_extension() {
        let config = LspConfig {
            servers: BTreeMap::from([(
                "zig".to_string(),
                LspServerConfig {
                    command: "zls".to_string(),
                    args: Vec::new(),
                    root: None,
                    enable: true,
                },
            )]),
        };
        assert_eq!(config.language_for_path(Path::new("src/main.zig")), Some("zig"));
        assert_eq!(config.language_for_path(Path::new("src/main.rs")), None);
    }
}
