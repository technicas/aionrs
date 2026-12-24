//! Heuristic detection of foreground sleep / wait commands for `ExecCommand`.
//!
//! This is deliberately a conservative textual analysis, not a full shell
//! parser: it splits top-level statements, recognizes the common sleep forms at
//! command position (including simple shell wrappers), sums sequential waits
//! and treats loops with sleeps or unparseable durations as unbounded.

use aion_config::shell::ShellKind;

/// Result of analyzing a command for blocking waits.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SleepAnalysis {
    /// Sum of recognized fixed sleep durations in milliseconds.
    pub total_ms: Option<u64>,
    /// True when a loop contains a sleep or a sleep duration could not be
    /// parsed (conservative: callers should reject these in the foreground).
    pub unbounded: bool,
    /// Sample statements for user-facing error messages.
    pub samples: Vec<String>,
}

impl SleepAnalysis {
    /// Whether the command contains any recognized sleep/wait form.
    pub fn has_sleep(&self) -> bool {
        self.total_ms.is_some() || self.unbounded
    }

    /// Whether a foreground invocation should be rejected at `limit_ms`.
    pub fn exceeds(&self, limit_ms: u64) -> bool {
        if limit_ms == 0 {
            return false;
        }
        self.unbounded || self.total_ms.is_some_and(|ms| ms >= limit_ms)
    }
}

/// Analyze `command` for a shell of the given kind.
pub fn analyze(command: &str, shell: ShellKind) -> SleepAnalysis {
    analyze_inner(command, shell, 0)
}

#[derive(Default)]
struct Accumulator {
    total_ms: Option<u64>,
    unbounded: bool,
    samples: Vec<String>,
}

impl Accumulator {
    fn add_known(&mut self, ms: u64, sample: String) {
        self.total_ms = Some(self.total_ms.unwrap_or(0).saturating_add(ms));
        self.samples.push(sample);
    }

    fn add_unknown(&mut self, sample: String) {
        self.unbounded = true;
        self.samples.push(sample);
    }

    fn merge(&mut self, other: SleepAnalysis) {
        if let Some(ms) = other.total_ms {
            self.total_ms = Some(self.total_ms.unwrap_or(0).saturating_add(ms));
        }
        self.unbounded |= other.unbounded;
        self.samples.extend(other.samples);
    }

    fn has_sleep(&self) -> bool {
        self.total_ms.is_some() || self.unbounded
    }

    fn finish(self) -> SleepAnalysis {
        let mut samples = self.samples;
        samples.dedup();
        SleepAnalysis {
            total_ms: self.total_ms,
            unbounded: self.unbounded,
            samples,
        }
    }
}

fn analyze_inner(command: &str, shell: ShellKind, depth: usize) -> SleepAnalysis {
    let statements = split_statements(command);
    let mut acc = Accumulator::default();
    let mut loop_present = false;

    for tokens in statements {
        if let Some(first) = tokens.first() {
            let lower = first.to_ascii_lowercase();
            if matches!(lower.as_str(), "while" | "until" | "for" | "foreach" | "do") {
                loop_present = true;
            }
        }
        process_statement(&tokens, shell, depth, &mut acc);
    }

    if loop_present && acc.has_sleep() {
        acc.unbounded = true;
    }
    acc.finish()
}

/// Split a command into top-level statements at unquoted separators, brackets
/// and newlines. Quotes are stripped from tokens; quoted text stays inside a
/// single token.
fn split_statements(input: &str) -> Vec<Vec<String>> {
    let mut statements: Vec<Vec<String>> = Vec::new();
    let mut current: Vec<String> = Vec::new();
    let mut token = String::new();
    let mut has_token = false;
    let mut quote: Option<char> = None;
    let mut chars = input.chars().peekable();

    while let Some(ch) = chars.next() {
        if let Some(active) = quote {
            if ch == active {
                quote = None;
            } else if ch == '\\' && active == '"' {
                if let Some(next) = chars.next() {
                    token.push(next);
                    has_token = true;
                }
            } else {
                token.push(ch);
                has_token = true;
            }
            continue;
        }

        match ch {
            '\'' | '"' => {
                quote = Some(ch);
                has_token = true;
            }
            '\\' => {
                if let Some(next) = chars.next() {
                    token.push(ch);
                    token.push(next);
                    has_token = true;
                }
            }
            '#' if !has_token => {
                // Shell-style comment to end of line.
                for next in chars.by_ref() {
                    if next == '\n' {
                        break;
                    }
                }
                push_token(&mut current, &mut token, &mut has_token);
                push_statement(&mut statements, &mut current);
            }
            ' ' | '\t' | '\r' => push_token(&mut current, &mut token, &mut has_token),
            '\n' | ';' => {
                push_token(&mut current, &mut token, &mut has_token);
                push_statement(&mut statements, &mut current);
            }
            '&' => {
                if chars.peek() == Some(&'&') {
                    chars.next();
                    push_token(&mut current, &mut token, &mut has_token);
                    push_statement(&mut statements, &mut current);
                } else {
                    token.push(ch);
                    has_token = true;
                }
            }
            '|' => {
                if chars.peek() == Some(&'|') {
                    chars.next();
                }
                push_token(&mut current, &mut token, &mut has_token);
                push_statement(&mut statements, &mut current);
            }
            '(' | ')' | '{' | '}' => {
                push_token(&mut current, &mut token, &mut has_token);
                push_statement(&mut statements, &mut current);
            }
            _ => {
                token.push(ch);
                has_token = true;
            }
        }
    }
    push_token(&mut current, &mut token, &mut has_token);
    push_statement(&mut statements, &mut current);
    statements
}

fn push_token(current: &mut Vec<String>, token: &mut String, has_token: &mut bool) {
    if *has_token {
        current.push(std::mem::take(token));
        *has_token = false;
    }
}

fn push_statement(statements: &mut Vec<Vec<String>>, current: &mut Vec<String>) {
    if !current.is_empty() {
        statements.push(std::mem::take(current));
    }
}

fn process_statement(tokens: &[String], shell: ShellKind, depth: usize, acc: &mut Accumulator) {
    if tokens.is_empty() || depth > 3 {
        return;
    }
    let start = command_start(tokens);
    if start >= tokens.len() {
        return;
    }
    let command = tokens[start].to_ascii_lowercase();
    let args = &tokens[start + 1..];

    // Simple shell wrappers: analyze the nested script with the inner shell.
    if let Some((inner_shell, flag_index)) = wrapper_flag(&tokens[start..], &command) {
        let flag_token = &tokens[start + flag_index];
        let mut script = String::new();
        if let Some((_, inline)) = flag_token.split_once(':')
            && !inline.is_empty()
        {
            script.push_str(inline);
            script.push(' ');
        }
        let rest = tokens[start + flag_index + 1..].join(" ");
        if !rest.is_empty() {
            script.push_str(&rest);
        }
        if !script.trim().is_empty() {
            let nested = analyze_inner(&script, inner_shell, depth + 1);
            acc.merge(nested);
        }
        return;
    }

    let sample = || normalize_sample(tokens);
    match command.as_str() {
        "sleep" => match parse_sleep_duration(shell, args) {
            Some(Ok(ms)) => acc.add_known(ms, sample()),
            _ => acc.add_unknown(sample()),
        },
        "start-sleep" => match parse_start_sleep(args) {
            Ok(ms) => acc.add_known(ms, sample()),
            Err(()) => acc.add_unknown(sample()),
        },
        "timeout" if shell == ShellKind::Cmd => {
            if let Some(result) = parse_cmd_timeout(args) {
                match result {
                    Ok(ms) => acc.add_known(ms, sample()),
                    Err(()) => acc.add_unknown(sample()),
                }
            }
        }
        _ => {}
    }
}

/// Index of the first token that is a command name, skipping assignments and
/// common shell prefixes.
fn command_start(tokens: &[String]) -> usize {
    let mut index = 0;
    while index < tokens.len() {
        let token = tokens[index].as_str();
        let lower = token.to_ascii_lowercase();
        if is_assignment(token)
            || matches!(
                lower.as_str(),
                "sudo"
                    | "env"
                    | "command"
                    | "nohup"
                    | "do"
                    | "then"
                    | "else"
                    | "elif"
                    | "while"
                    | "until"
                    | "for"
                    | "foreach"
                    | "if"
                    | "!"
            )
        {
            index += 1;
            // `sudo -u user`, `env FOO=bar`, `while true` etc. leave the rest to
            // the next iteration; only skip flag-like tokens for sudo/env.
            if matches!(lower.as_str(), "sudo" | "env") {
                while index < tokens.len() && tokens[index].starts_with('-') {
                    index += 1;
                    if index < tokens.len() && !tokens[index].starts_with('-') && lower == "sudo" {
                        // sudo's -u <user> argument
                        index += 1;
                    }
                }
            }
            continue;
        }
        break;
    }
    index
}

fn is_assignment(token: &str) -> bool {
    let Some((name, _value)) = token.split_once('=') else {
        return false;
    };
    !name.is_empty()
        && name.chars().all(|ch| ch.is_ascii_alphanumeric() || ch == '_')
        && name
            .chars()
            .next()
            .is_some_and(|ch| ch.is_ascii_alphabetic() || ch == '_')
}

/// Recognize `powershell|pwsh -Command <script>`, `cmd /C <script>` and
/// `bash|sh|zsh -c <script>`. Returns the inner shell kind and the index (in
/// `statement`) of the flag token.
fn wrapper_flag(statement: &[String], command: &str) -> Option<(ShellKind, usize)> {
    let (inner_shell, flag_match): (ShellKind, fn(&str) -> bool) = match command {
        "powershell" | "pwsh" => (ShellKind::PowerShell, |tok: &str| {
            let lower = tok.to_ascii_lowercase();
            lower == "-command" || lower == "-c" || lower.starts_with("-command:") || lower.starts_with("-c:")
        }),
        "cmd" => (ShellKind::Cmd, |tok: &str| {
            let lower = tok.to_ascii_lowercase();
            lower == "/c" || lower == "/k"
        }),
        "bash" | "sh" | "zsh" => (
            if command == "bash" {
                ShellKind::Bash
            } else if command == "zsh" {
                ShellKind::Zsh
            } else {
                ShellKind::Sh
            },
            |tok: &str| tok.eq_ignore_ascii_case("-c"),
        ),
        _ => return None,
    };
    for (index, token) in statement.iter().enumerate().skip(1) {
        if flag_match(token) {
            return Some((inner_shell, index));
        }
    }
    None
}

fn normalize_sample(tokens: &[String]) -> String {
    let joined = tokens.join(" ");
    let mut out: String = joined.chars().take(80).collect();
    if joined.chars().count() > 80 {
        out.push_str("...");
    }
    out
}

/// Parse a POSIX `sleep` operand list (seconds by default; s/m/h/d suffixes,
/// decimals allowed). PowerShell aliases `sleep` to `Start-Sleep`, which only
/// accepts bare seconds.
fn parse_sleep_duration(shell: ShellKind, args: &[String]) -> Option<Result<u64, ()>> {
    let values: Vec<&String> = args.iter().filter(|arg| !arg.starts_with('-')).collect();
    if values.is_empty() {
        return Some(Err(()));
    }
    let mut total = 0u64;
    for value in values {
        match parse_sleep_operand(shell, value) {
            Ok(ms) => total = total.saturating_add(ms),
            Err(()) => return Some(Err(())),
        }
    }
    Some(Ok(total))
}

fn parse_sleep_operand(shell: ShellKind, raw: &str) -> Result<u64, ()> {
    let value = raw.trim();
    if value.is_empty() || value.contains('$') || value.contains('`') {
        return Err(());
    }
    match shell {
        ShellKind::PowerShell => {
            let seconds = parse_positive_number(value).ok_or(())?;
            Ok((seconds * 1000.0).round() as u64)
        }
        _ => {
            let (number, multiplier) = split_duration_suffix(value)?;
            let seconds = parse_positive_number(number).ok_or(())?;
            Ok((seconds * multiplier * 1000.0).round() as u64)
        }
    }
}

fn split_duration_suffix(value: &str) -> Result<(&str, f64), ()> {
    let Some(last) = value.chars().last() else {
        return Err(());
    };
    if last.is_ascii_alphabetic() {
        let multiplier = match last.to_ascii_lowercase() {
            's' => 1.0,
            'm' => 60.0,
            'h' => 3600.0,
            'd' => 86400.0,
            _ => return Err(()),
        };
        Ok((&value[..value.len() - last.len_utf8()], multiplier))
    } else {
        Ok((value, 1.0))
    }
}

fn parse_positive_number(value: &str) -> Option<f64> {
    if value.starts_with('-') || value.starts_with('+') {
        return None;
    }
    let parsed: f64 = value.parse().ok()?;
    if parsed.is_finite() && parsed >= 0.0 {
        Some(parsed)
    } else {
        None
    }
}

/// Parse PowerShell `Start-Sleep` parameters: `-Seconds <n>` / `-Seconds:<n>`
/// / `-sec*`, `-Milliseconds <n>` / `-Milliseconds:<n>` / `-milli*`, their
/// unambiguous parameter prefixes (`-s*` for seconds, `-m*` for milliseconds),
/// and a positional seconds value.
fn parse_start_sleep(args: &[String]) -> Result<u64, ()> {
    let mut total = 0u64;
    let mut found = false;
    let mut index = 0;
    while index < args.len() {
        let token = &args[index];
        let lower = token.to_ascii_lowercase();
        if lower.starts_with("-m") || lower.starts_with("-s") {
            let is_millis = lower.starts_with("-m");
            let (value, consumed_next) = if let Some((_name, inline)) = token.split_once(':') {
                (inline.to_string(), false)
            } else if let Some(next) = args.get(index + 1) {
                (next.clone(), true)
            } else {
                return Err(());
            };
            let number = parse_positive_number(value.trim()).ok_or(())?;
            let ms = if is_millis {
                number.round() as u64
            } else {
                (number * 1000.0).round() as u64
            };
            total = total.saturating_add(ms);
            found = true;
            index += if consumed_next { 2 } else { 1 };
            continue;
        }
        if token.starts_with('-') {
            index += 1;
            continue;
        }
        // Positional argument: seconds.
        let number = parse_positive_number(token.trim()).ok_or(())?;
        total = total.saturating_add((number * 1000.0).round() as u64);
        found = true;
        index += 1;
    }
    if found { Ok(total) } else { Err(()) }
}

/// Parse cmd `timeout /t <seconds> [/nobreak]`. Returns `None` when the
/// statement is not a cmd sleep (`timeout` without `/t`).
fn parse_cmd_timeout(args: &[String]) -> Option<Result<u64, ()>> {
    let mut index = 0;
    while index < args.len() {
        let lower = args[index].to_ascii_lowercase();
        if lower == "/t" {
            let Some(value) = args.get(index + 1) else {
                return Some(Err(()));
            };
            return Some(parse_cmd_seconds(value));
        }
        if let Some(value) = lower.strip_prefix("/t:") {
            return Some(parse_cmd_seconds(value));
        }
        index += 1;
    }
    None
}

fn parse_cmd_seconds(value: &str) -> Result<u64, ()> {
    let trimmed = value.trim();
    if trimmed.contains('$') {
        return Err(());
    }
    let seconds: f64 = trimmed.parse().map_err(|_| ())?;
    if !seconds.is_finite() || seconds < 0.0 {
        return Err(());
    }
    Ok((seconds * 1000.0).round() as u64)
}

#[cfg(test)]
#[path = "sleep_guard_test.rs"]
mod sleep_guard_test;
