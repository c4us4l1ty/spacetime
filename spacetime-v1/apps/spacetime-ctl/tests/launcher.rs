//! Structural tests for the one-command launcher in `scripts/run-desktop.sh`.
//!
//! The launcher is the documented way to start the app, so it is the first thing a new checkout
//! runs and the easiest thing to leave broken: nothing else in the workspace compiles it. These
//! tests do not run a window. They pin the properties that make the script safe to recommend --
//! that it fails loudly and early when there is no display, and that it never silently drops the
//! profile the caller asked for.

// The launcher is a bash script for Linux, and the README scopes the app to Linux x86-64, so these
// assertions only make sense where bash exists. Elsewhere the file compiles to nothing rather than
// failing for a reason that has nothing to do with the change under test.
#![cfg(unix)]

use std::path::PathBuf;
use std::process::Command;

fn script() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../scripts/run-desktop.sh")
        .canonicalize()
        .unwrap_or_else(|error| panic!("scripts/run-desktop.sh must exist: {error}"))
}

/// Write an executable stub named `cargo` into a scratch directory and return that directory.
///
/// Every behavioural test controls PATH explicitly instead of inheriting one. Asserting "a missing
/// display reports a missing display" against an ambient PATH would in fact assert the toolchain
/// branch on a machine without Rust, and the test would be measuring the machine rather than the
/// script.
fn cargo_stub_dir() -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("cargo-stub");
    std::fs::create_dir_all(&dir).expect("the test scratch directory must be creatable");
    let stub = dir.join("cargo");
    std::fs::write(&stub, "#!/bin/sh\nexit 0\n").expect("the cargo stub must be writable");
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(&stub, std::fs::Permissions::from_mode(0o755))
        .expect("the cargo stub must be executable");
    dir
}

/// Run the launcher with a PATH that does or does not contain a `cargo`, and a chosen display.
///
/// The launcher checks the toolchain before the display, so a test must state which of the two it
/// is exercising. "No cargo" is built by dropping the directories that actually hold a `cargo`
/// executable rather than by replacing PATH wholesale: the script still needs `cat` and `awk`.
fn run_controlling(
    args: &[&str],
    cargo_present: bool,
    display: Option<&str>,
) -> std::process::Output {
    let bash = which("bash").expect("bash must be on PATH to run the launcher");
    let path = std::env::var_os("PATH").unwrap_or_default();

    let search: Vec<PathBuf> = if cargo_present {
        let mut entries = vec![cargo_stub_dir()];
        entries.extend(std::env::split_paths(&path));
        entries
    } else {
        std::env::split_paths(&path)
            .filter(|dir| !dir.join("cargo").exists())
            .collect()
    };

    let mut command = Command::new(bash);
    command
        .arg(script())
        .args(args)
        .env(
            "PATH",
            std::env::join_paths(search).expect("a filtered PATH must be joinable"),
        )
        .env_remove("WAYLAND_DISPLAY")
        .env_remove("DISPLAY");
    if let Some(value) = display {
        command.env("DISPLAY", value);
    }
    command.output().expect("the launcher must be runnable")
}

/// Run the launcher with WAYLAND_DISPLAY set, DISPLAY unset, and a `cargo` visible on PATH.
fn run_controlling_with_wayland(args: &[&str]) -> std::process::Output {
    let bash = which("bash").expect("bash must be on PATH to run the launcher");
    let path = std::env::var_os("PATH").unwrap_or_default();
    let mut search = vec![cargo_stub_dir()];
    search.extend(std::env::split_paths(&path));

    Command::new(bash)
        .arg(script())
        .args(args)
        .env(
            "PATH",
            std::env::join_paths(search).expect("a filtered PATH must be joinable"),
        )
        .env("WAYLAND_DISPLAY", "wayland-0")
        .env_remove("DISPLAY")
        .output()
        .expect("the launcher must be runnable")
}

/// Minimal `which`: the first PATH entry holding an executable with this name.
fn which(name: &str) -> Option<std::path::PathBuf> {
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path)
        .map(|dir| dir.join(name))
        .find(|candidate| candidate.is_file())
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
    let output = run_controlling(&[], true, None);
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

/// Without a toolchain the failure is `cargo: command not found` and exit 127, from inside the
/// build step, with no hint that Rust is the missing piece. The launcher checks first now.
#[test]
fn launcher_explains_a_missing_toolchain() {
    let output = run_controlling(&[], false, Some(":0"));
    assert_eq!(
        output.status.code(),
        Some(2),
        "a launch without cargo must exit 2, not 127 from the build step"
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("no Rust toolchain"),
        "the toolchain guard must name the cause, got: {stderr}"
    );
    assert!(
        stderr.contains("rustup.rs"),
        "the guard must say where to get a toolchain, got: {stderr}"
    );
}

/// The GUI is built with eframe's `x11` feature only. A compositor that exports WAYLAND_DISPLAY but
/// not DISPLAY passes a naive "is any display set" check and then fails inside glutin. The guard
/// has to be about X11.
#[test]
fn launcher_rejects_a_wayland_only_session_because_this_build_has_no_wayland_backend() {
    let output = run_controlling(&[], true, None);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        !stderr.contains("has no native Wayland backend"),
        "a session with neither display must get the plain headless message, got: {stderr}"
    );

    // Now the same run with WAYLAND_DISPLAY set and DISPLAY unset. This needs cargo on PATH so the
    // toolchain guard does not answer first.
    let output = run_controlling_with_wayland(&[]);
    assert_eq!(output.status.code(), Some(2));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("needs X11") && stderr.contains("WAYLAND_DISPLAY"),
        "a Wayland-only session must be told this build has no Wayland backend, got: {stderr}"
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
