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

/// The thin tier is a seam with no implementation behind it. Selecting it must
/// fail before the pass starts touching anything -- resolving happens per
/// kernel, by which point one has already been imported and mounted.
#[test]
fn a_thin_initrd_tier_is_refused_before_the_pass_runs() {
    let state = TempDir::new().unwrap();
    let usr = TempDir::new().unwrap();
    let boot = TempDir::new().unwrap();
    let cfg = state.path().join("boot-manager.toml");
    std::fs::write(
        &cfg,
        format!(
            "boot_root = \"{}\"\nentry_token = \"tok\"\ncmdline = \"root=LABEL=r ro\"\n\n[initrd]\ntier = \"thin\"\n",
            boot.path().display()
        ),
    )
    .unwrap();

    let out = run(&[
        "update",
        "--offline",
        "--config",
        cfg.to_str().unwrap(),
        "--state",
        state.path().to_str().unwrap(),
        "--usr",
        usr.path().to_str().unwrap(),
    ]);

    assert!(!out.status.success(), "thin tier must not be accepted");
    let text = stderr(&out);
    assert!(text.contains("thin"), "error should name the tier:\n{text}");
    // Nothing may have been written to the ESP before the refusal.
    assert!(!boot.path().join("loader").exists(), "the pass started anyway");
}

/// A flag that swallows its value leaves the next flag unparsed, so every
/// subcommand must reject a trailing valueless flag the same way.
#[test]
fn a_flag_missing_its_value_is_an_error_in_every_subcommand() {
    for args in [
        vec!["update", "--state"],
        vec!["mount-modules", "--state"],
        vec!["report-booted", "--state"],
        vec!["mount-modules", "--modules-root"],
    ] {
        let out = run(&args);
        assert!(!out.status.success(), "{args:?} should have failed");
        let text = stderr(&out);
        assert!(text.contains("needs a value"), "{args:?}: {text}");
        assert!(text.starts_with(args[0]), "{args:?} should be prefixed: {text}");
    }
}

/// The compose pass extracts vmlinuz and nothing else, so a generator would be
/// handed an empty module tree -- and would still produce an initrd, with no
/// drivers in it, that the pass then points a boot entry at. The image would
/// fail at boot on somebody else's machine, so refuse the combination up front.
#[test]
fn offline_refuses_an_initrd_tier_that_reads_modules() {
    let state = TempDir::new().unwrap();
    let usr = TempDir::new().unwrap();
    let boot = TempDir::new().unwrap();
    let cfg = state.path().join("boot-manager.toml");
    std::fs::write(
        &cfg,
        format!(
            "boot_root = \"{}\"\nentry_token = \"tok\"\ncmdline = \"root=LABEL=r ro\"\n\n\
             [initrd]\ntier = \"host\"\ntemplate = [\"dracut\", \"{{output}}\"]\n",
            boot.path().display()
        ),
    )
    .unwrap();

    let args = [
        "update",
        "--offline",
        "--config",
        cfg.to_str().unwrap(),
        "--state",
        state.path().to_str().unwrap(),
        "--usr",
        usr.path().to_str().unwrap(),
    ];
    let out = run(&args);

    assert!(!out.status.success(), "offline + host tier must not be accepted");
    let text = stderr(&out);
    assert!(text.contains("--offline"), "error should name the mode:\n{text}");
    assert!(text.contains("host"), "error should name the tier:\n{text}");
    assert!(!boot.path().join("loader").exists(), "the pass started anyway");

    // The same config is fine on a live run -- it is the combination that is
    // refused, not the tier.
    let live: Vec<&str> = args.iter().copied().filter(|a| *a != "--offline").collect();
    let text = stderr(&run(&live));
    assert!(!text.contains("initrd tier"), "the host tier must be fine live:\n{text}");
}
