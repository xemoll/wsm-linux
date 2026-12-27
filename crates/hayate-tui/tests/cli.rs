//! Process-level checks for the `hayate-tui` binary.

use std::process::{Command, Stdio};

fn run(args: &[&str]) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_hayate-tui"))
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .expect("run hayate-tui")
}

#[test]
fn refuses_to_start_without_a_tty() {
    let output = run(&[]);

    assert_eq!(output.status.code(), Some(1));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("interactive terminal"),
        "unexpected stderr: {stderr}"
    );
    assert!(!stderr.contains("panicked"), "unexpected stderr: {stderr}");
    assert!(output.stdout.is_empty());
}

#[test]
fn help_and_version_work_without_a_tty() {
    let help = run(&["--help"]);
    assert!(help.status.success());
    let stdout = String::from_utf8_lossy(&help.stdout);
    assert!(stdout.contains("Usage: hayate-tui"), "stdout: {stdout}");
    assert!(stdout.contains("--help"));
    assert!(stdout.contains("--version"));

    let version = run(&["--version"]);
    assert!(version.status.success());
    let stdout = String::from_utf8_lossy(&version.stdout);
    assert!(stdout.starts_with("hayate-tui "), "stdout: {stdout}");
}

#[test]
fn unknown_arguments_fail_with_usage() {
    let output = run(&["--bogus"]);
    assert_eq!(output.status.code(), Some(2));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("unknown argument '--bogus'"), "{stderr}");
    assert!(stderr.contains("Usage: hayate-tui"), "{stderr}");
}
