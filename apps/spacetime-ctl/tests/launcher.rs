//! Structural tests for the one-command launcher in `scripts/run-desktop.sh`.
//!
//! The launcher is the documented way to start the app, so it is the first thing a new checkout
//! runs and the easiest thing to leave broken: nothing else in the workspace compiles it. These
//! tests do not run a window. They pin the properties that make the script safe to recommend --
//! that it fails loudly and early when there is no display, and that it never silently drops the
//! profile the caller asked for.

use std::path::PathBuf;
use std::process::Command;

fn script() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../scripts/run-desktop.sh")
        .canonicalize()
        .unwrap_or_else(|error| panic!("scripts/run-desktop.sh must exist: {error}"))
}

fn run_without_display(args: &[&str]) -> std::process::Output {
    Command::new("bash")
        .arg(script())
        .args(args)
        .env_remove("DISPLAY")
        .env_remove("WAYLAND_DISPLAY")
        .output()
        .expect("the launcher must be runnable")
}

#[test]
fn launcher_is_executable_and_parses() {
    let path = script();
    let text = std::fs::read_to_string(&path).expect("the launcher must be readable");
    assert!(
        text.starts_with("#!/usr/bin/env bash"),
        "the launcher must keep a bash shebang: scripts are invoked directly, not via `sh`"
    );
    assert!(
        text.contains("set -euo pipefail"),
        "the launcher must fail fast rather than continue past a broken build"
    );

    let status = Command::new("bash")
        .arg("-n")
        .arg(&path)
        .status()
        .expect("bash must be available");
    assert!(status.success(), "the launcher must parse as bash");
}

#[test]
fn launcher_explains_a_missing_display_instead_of_failing_inside_the_graphics_stack() {
    let output = run_without_display(&[]);
    assert_eq!(
        output.status.code(),
        Some(2),
        "a headless launch must exit 2 rather than abort inside eframe"
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("no graphical display"),
        "the headless guard must name the cause, got: {stderr}"
    );
    assert!(
        stderr.contains("--cli"),
        "the guard must point at the headless alternative, got: {stderr}"
    );
}

#[test]
fn launcher_help_documents_every_mode() {
    let output = Command::new("bash")
        .arg(script())
        .arg("--help")
        .output()
        .expect("the launcher must be runnable");
    assert!(output.status.success(), "`--help` must succeed");
    let help = String::from_utf8_lossy(&output.stdout);
    for needle in ["--release", "--cli", "run-desktop.sh"] {
        assert!(
            help.contains(needle),
            "`--help` must document {needle}, got: {help}"
        );
    }
    assert!(
        !help.contains("set -euo pipefail"),
        "`--help` must print the header comment, not the program body: {help}"
    );
}

/// `--cli --release` once built the debug profile and then executed the debug binary, so the flag
/// meant one thing for the window and another for the CLI. Both modes must honour it.
#[test]
fn launcher_honours_release_in_both_modes() {
    let text = std::fs::read_to_string(script()).expect("the launcher must be readable");
    for (index, line) in text.lines().enumerate() {
        if line.trim_start().starts_with('#') {
            continue;
        }
        if line.contains("cargo build") {
            // The profile is passed on the following continuation line.
            let window: Vec<&str> = text.lines().skip(index).take(3).collect();
            let joined = window.join(" ");
            assert!(
                joined.contains("--profile \"$profile\""),
                "run-desktop.sh:{} builds without passing the selected profile: {joined}",
                index + 1
            );
        }
        assert!(
            !line.contains("target/debug/") || line.contains("$out"),
            "run-desktop.sh:{} hardcodes the debug output directory, which drops --release: {line}",
            index + 1
        );
    }
}
