//! The CLI surface itself, exercised by running the built binary: version,
//! verbose tracing, help, and exit codes. Cargo hands the path over
//! `CARGO_BIN_EXE_*`, and a child process is what makes the real stderr
//! trace observable.

use std::process::{Command, Output};

mod common;
use common::TempDir;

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
fn help_documents_the_verbose_flag() {
    let text = stderr(&run(&["--help"]));
    assert!(text.contains("-v, --verbose"), "help is missing -v:\n{text}");
}

#[test]
fn quiet_by_default_reports_only_on_stdout() {
    let state = TempDir::new().unwrap();
    let out = run(&["report-booted", "7.1.3-stable", "--state", state.path().to_str().unwrap()]);
    assert!(out.status.success(), "{}", stderr(&out));
    assert_eq!(stdout(&out), "marked 7.1.3-stable booted-ok\n");
    assert_eq!(stderr(&out), "", "nothing should reach stderr without -v");
}

#[test]
fn verbose_traces_to_stderr_leaving_the_report_untouched() {
    // The flag is global, so it must work on either side of the subcommand.
    for form in [
        vec!["-v", "report-booted", "7.1.3-stable", "--state"],
        vec!["report-booted", "7.1.3-stable", "--verbose", "--state"],
    ] {
        let state = TempDir::new().unwrap();
        let mut args = form.clone();
        args.push(state.path().to_str().unwrap());
        let out = run(&args);
        assert!(out.status.success(), "{form:?}: {}", stderr(&out));

        // stdout is the contract: identical with and without -v.
        assert_eq!(stdout(&out), "marked 7.1.3-stable booted-ok\n", "{form:?}");

        let trace = stderr(&out);
        assert!(trace.starts_with("+ "), "{form:?}: trace is not prefixed:\n{trace}");
        assert!(trace.contains(env!("CARGO_PKG_VERSION")), "{form:?}: {trace}");
        // The library side traces too, not just the CLI.
        assert!(trace.contains("journal: marker"), "{form:?}: {trace}");
        assert!(trace.contains("booted/7.1.3-stable"), "{form:?}: {trace}");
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
