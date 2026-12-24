use aion_config::shell::ShellKind;

use super::*;

fn sh(command: &str) -> SleepAnalysis {
    analyze(command, ShellKind::Sh)
}

#[test]
fn posix_sleep_forms_are_detected_with_suffixes_and_decimals() {
    let plain = sh("sleep 30");
    assert_eq!(plain.total_ms, Some(30_000));
    assert!(!plain.unbounded);
    assert!(plain.exceeds(10_000));

    let minutes = sh("sleep 5m");
    assert_eq!(minutes.total_ms, Some(300_000));
    assert!(minutes.exceeds(10_000));

    let seconds_suffix = sh("sleep 12s");
    assert_eq!(seconds_suffix.total_ms, Some(12_000));

    let hours = sh("sleep 1h");
    assert_eq!(hours.total_ms, Some(3_600_000));

    let days = sh("sleep 1d");
    assert_eq!(days.total_ms, Some(86_400_000));

    let half = sh("sleep 0.5");
    assert_eq!(half.total_ms, Some(500));
    assert!(!half.exceeds(10_000));
    assert!(half.has_sleep());
}

#[test]
fn powershell_sleep_forms_are_detected() {
    let secs = analyze("Start-Sleep -Seconds 30", ShellKind::PowerShell);
    assert_eq!(secs.total_ms, Some(30_000));
    assert!(secs.exceeds(10_000));

    let millis = analyze("Start-Sleep -Milliseconds 11500", ShellKind::PowerShell);
    assert_eq!(millis.total_ms, Some(11_500));

    let colon = analyze("Start-Sleep -Seconds:30", ShellKind::PowerShell);
    assert_eq!(colon.total_ms, Some(30_000));

    let positional = analyze("Start-Sleep 30", ShellKind::PowerShell);
    assert_eq!(positional.total_ms, Some(30_000));

    let prefix = analyze("Start-Sleep -milli 10500", ShellKind::PowerShell);
    assert_eq!(prefix.total_ms, Some(10_500));

    let short_millis = analyze("Start-Sleep -m 500", ShellKind::PowerShell);
    assert_eq!(short_millis.total_ms, Some(500));
    assert!(!short_millis.exceeds(10_000));

    let short_millis_prefix = analyze("Start-Sleep -mi 9000", ShellKind::PowerShell);
    assert_eq!(short_millis_prefix.total_ms, Some(9_000));
    assert!(!short_millis_prefix.exceeds(10_000));

    let long_millis = analyze("Start-Sleep -m 15000", ShellKind::PowerShell);
    assert_eq!(long_millis.total_ms, Some(15_000));
    assert!(long_millis.exceeds(10_000));

    let short_seconds = analyze("Start-Sleep -s 30", ShellKind::PowerShell);
    assert_eq!(short_seconds.total_ms, Some(30_000));
    assert!(short_seconds.exceeds(10_000));

    let case_insensitive = analyze("start-sleep -seconds 12", ShellKind::PowerShell);
    assert_eq!(case_insensitive.total_ms, Some(12_000));

    let alias = analyze("sleep 30", ShellKind::PowerShell);
    assert_eq!(alias.total_ms, Some(30_000));
}

#[test]
fn cmd_timeout_t_is_detected_only_in_cmd_or_cmd_wrapper() {
    let direct = analyze("timeout /t 30 /nobreak", ShellKind::Cmd);
    assert_eq!(direct.total_ms, Some(30_000));
    assert!(direct.exceeds(10_000));

    let wrapped = analyze("cmd /c \"timeout /t 30 /nobreak\"", ShellKind::PowerShell);
    assert_eq!(wrapped.total_ms, Some(30_000));

    // Unix `timeout 30 curl x` is a timeout wrapper, not a sleep.
    let unix = sh("timeout 30 curl x");
    assert!(!unix.has_sleep(), "{unix:?}");

    // `timeout` without `/t` in cmd is not a sleep form.
    let cmd_other = analyze("timeout 30", ShellKind::Cmd);
    assert!(!cmd_other.has_sleep(), "{cmd_other:?}");
}

#[test]
fn shell_wrappers_are_analyzed_with_the_inner_shell() {
    let ps = analyze("powershell -Command \"Start-Sleep 30\"", ShellKind::PowerShell);
    assert_eq!(ps.total_ms, Some(30_000));

    let pwsh_colon = analyze("pwsh -Command:Start-Sleep 30", ShellKind::PowerShell);
    assert_eq!(pwsh_colon.total_ms, Some(30_000));

    let bash = analyze("bash -c \"sleep 12\"", ShellKind::Sh);
    assert_eq!(bash.total_ms, Some(12_000));
    assert!(bash.exceeds(10_000));
}

#[test]
fn non_command_sleep_words_are_ignored() {
    for command in [
        "echo \"sleep 30\"",
        "echo 'Start-Sleep -Seconds 30'",
        "grep sleep f",
        "rg sleep src/",
    ] {
        let analysis = sh(command);
        assert!(!analysis.has_sleep(), "{command}: {analysis:?}");
    }
}

#[test]
fn sequential_sleeps_are_summed() {
    let combined = sh("sleep 5; sleep 6");
    assert_eq!(combined.total_ms, Some(11_000));
    assert!(combined.exceeds(10_000));

    let chained = sh("echo ready && sleep 5 && sleep 5");
    assert_eq!(chained.total_ms, Some(10_000));
    assert!(chained.exceeds(10_000));
}

#[test]
fn loops_with_sleep_are_unbounded() {
    let posix = sh("while true; do sleep 5; done");
    assert!(posix.unbounded);
    assert!(posix.exceeds(10_000));

    let ps = analyze("while ($true) { Start-Sleep 5 }", ShellKind::PowerShell);
    assert!(ps.unbounded);

    let for_loop = sh("for i in 1 2 3; do sleep 5; done");
    assert!(for_loop.unbounded);

    // A loop without any sleep stays allowed.
    let busy = sh("for i in 1 2 3; do echo $i; done");
    assert!(!busy.has_sleep(), "{busy:?}");
}

#[test]
fn unparseable_durations_are_unbounded_conservatively() {
    for command in ["sleep $N", "sleep ${N}", "sleep 1x", "Start-Sleep -Seconds $n"] {
        let analysis = if command.starts_with("Start-Sleep") {
            analyze(command, ShellKind::PowerShell)
        } else {
            sh(command)
        };
        assert!(analysis.unbounded, "{command}: {analysis:?}");
    }

    let bad_ps_suffix = analyze("Start-Sleep -Seconds 1m", ShellKind::PowerShell);
    assert!(bad_ps_suffix.unbounded, "PowerShell does not support suffix units");

    let ps_sleep_suffix = analyze("sleep 5m", ShellKind::PowerShell);
    assert!(ps_sleep_suffix.unbounded, "PowerShell sleep takes bare seconds");
}

#[test]
fn threshold_boundary_is_inclusive_and_zero_disables_guard() {
    let exact = sh("sleep 10");
    assert_eq!(exact.total_ms, Some(10_000));
    assert!(exact.exceeds(10_000), ">= limit must block");

    let below = sh("sleep 9");
    assert!(!below.exceeds(10_000));

    let zero = sh("sleep 0");
    assert_eq!(zero.total_ms, Some(0));
    assert!(zero.has_sleep(), "sleep 0 is still a sleep statement");
    assert!(!zero.exceeds(10_000));

    let unbounded = sh("sleep $N");
    assert!(unbounded.exceeds(10_000));
    assert!(!unbounded.exceeds(0), "limit 0 disables the guard");
}

#[test]
fn command_prefixes_assignments_and_subshells_are_handled() {
    let prefixed = sh("FOO=1 sleep 30");
    assert_eq!(prefixed.total_ms, Some(30_000));

    let sudo = sh("sudo sleep 30");
    assert_eq!(sudo.total_ms, Some(30_000));

    let subshell = sh("(sleep 30)");
    assert_eq!(subshell.total_ms, Some(30_000));

    let substitution = sh("echo $(sleep 30)");
    assert_eq!(substitution.total_ms, Some(30_000));

    let comment = sh("# sleep 30\necho hi");
    assert!(!comment.has_sleep(), "{comment:?}");
}
