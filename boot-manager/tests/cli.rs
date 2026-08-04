//! The CLI surface itself, exercised by running the built binary: version,
//! help, and exit codes. Cargo hands the path over `CARGO_BIN_EXE_*`.

use std::process::{Command, Output};

const BIN: &str = env!("CARGO_BIN_EXE_boot-manager");

fn run(args: &[&str]) -> Output {
    Command::new(BIN).args(args).output().unwrap()
}

fn stdout(out: &Output) -> String {
    String::from_utf8(out.stdout.clone()).unwrap()
}

fn stderr(out: &Output) -> String {
    String::from_utf8(out.stderr.clone()).unwrap()
}

#[test]
fn version_flag_prints_the_crate_version() {
    let want = format!("boot-manager {}\n", env!("CARGO_PKG_VERSION"));
    for form in ["--version", "-V", "version"] {
        let out = run(&[form]);
        assert!(out.status.success(), "{form} exited {:?}", out.status);
        assert_eq!(stdout(&out), want, "{form}");
    }
}

#[test]
fn version_is_not_a_placeholder() {
    // Guards the workspace-inheritance wiring: a package that forgot
    // `version.workspace = true` reports 0.0.0 here rather than the release.
    let v = env!("CARGO_PKG_VERSION");
    assert_ne!(v, "0.0.0");
    assert!(v.split('.').count() >= 3, "not a semver triple: {v}");
}

#[test]
fn help_lists_the_subcommands_and_the_version() {
    let out = run(&["--help"]);
    assert!(out.status.success());
    let text = stderr(&out);
    for want in ["update", "mount-modules", "report-booted", "--version", env!("CARGO_PKG_VERSION")] {
        assert!(text.contains(want), "help is missing {want:?}:\n{text}");
    }
}

#[test]
fn unknown_subcommand_fails_and_shows_usage() {
    let out = run(&["frobnicate"]);
    assert!(!out.status.success());
    let text = stderr(&out);
    assert!(text.contains("unknown subcommand"), "{text}");
    assert!(text.contains("usage:"), "{text}");
}
