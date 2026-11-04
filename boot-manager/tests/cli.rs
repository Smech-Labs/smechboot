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

/// Offline, `/` is the build host. A template that names `{sysroot}` wants
/// the image's root, so running it against the builder's dracut modules and
/// config would bake the wrong system's initrd -- refuse unless it is given.
#[test]
fn offline_host_tier_naming_sysroot_needs_sysroot() {
    let state = TempDir::new().unwrap();
    let usr = TempDir::new().unwrap();
    let boot = TempDir::new().unwrap();
    let cfg = state.path().join("boot-manager.toml");
    std::fs::write(
        &cfg,
        format!(
            "boot_root = \"{}\"\nentry_token = \"tok\"\ncmdline = \"root=LABEL=r ro\"\n\n\
             [initrd]\ntier = \"host\"\ntemplate = [\"dracut\", \"--sysroot\", \"{{sysroot}}\", \"{{output}}\"]\n",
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
    assert!(!out.status.success(), "offline {{sysroot}} without --sysroot must not be accepted");
    let text = stderr(&out);
    assert!(text.contains("--sysroot"), "error should name the missing flag:\n{text}");
    assert!(!boot.path().join("loader").exists(), "the pass started anyway");

    let mut with: Vec<&str> = args.to_vec();
    with.extend(["--sysroot", usr.path().to_str().unwrap()]);
    let out = run(&with);
    assert!(out.status.success(), "with --sysroot the pass runs:\n{}", stderr(&out));
}

fn have_erofs_tools() -> bool {
    ["mkfs.erofs", "fsck.erofs"].iter().all(|t| Command::new(t).arg("--help").output().is_ok())
}

/// The install-time pass on hardware that needs an initrd to reach root: the
/// offline pass reads the module tree out of the image for the generator,
/// substitutes `{sysroot}`, points the entry at the result, and leaves no
/// uncompressed module tree behind in the image's `/var`.
#[test]
fn offline_host_tier_generates_from_the_extracted_module_tree() {
    if !have_erofs_tools() {
        eprintln!("skip: erofs-utils not installed");
        return;
    }
    const KVER: &str = "7.1.5-stable";
    let work = TempDir::new().unwrap();
    let root = work.path().join("root");
    let usr = root.join("usr/lib/kernels");
    let state = root.join("var/lib/boot-manager");
    let boot = root.join("boot");
    for d in [&usr, &state, &boot] {
        std::fs::create_dir_all(d).unwrap();
    }

    let src = work.path().join("src");
    let modules = src.join("lib/modules").join(KVER);
    std::fs::create_dir_all(modules.join("kernel/drivers/mmc")).unwrap();
    std::fs::write(src.join("vmlinuz"), b"KERNEL").unwrap();
    std::fs::write(modules.join("modules.dep"), b"kernel/drivers/mmc/sdhci.ko:\n").unwrap();
    std::fs::write(modules.join("kernel/drivers/mmc/sdhci.ko"), b"ko").unwrap();
    let image = usr.join(format!("{KVER}.erofs"));
    let out = Command::new("mkfs.erofs").arg(&image).arg(&src).output().unwrap();
    assert!(out.status.success(), "mkfs.erofs: {}", stderr(&out));
    std::fs::write(usr.join(format!("{KVER}.meta")), "type = \"stable\"\nrelease = 1\n").unwrap();
    std::os::unix::fs::symlink(format!("{KVER}.erofs"), usr.join("default-stable")).unwrap();

    // Stands in for dracut: applies dracut-ng's own --kmoddir checks (the
    // basename is the kver, the parent ends in /lib/modules/), then records
    // what it was handed and what it found.
    let generator = work.path().join("gen.sh");
    std::fs::write(
        &generator,
        format!(
            "#!/bin/sh\nset -e\n\
             [ \"${{2##*/}}\" = {KVER} ] || {{ echo \"kmoddir basename: $2\" >&2; exit 1; }}\n\
             case \"${{2%/*}}/\" in */lib/modules/) ;; *) echo \"kmoddir parent: $2\" >&2; exit 1 ;; esac\n\
             printf 'sysroot=%s\\n' \"$1\" > \"$3\"\n\
             cat \"$2/modules.dep\" >> \"$3\"\n"
        ),
    )
    .unwrap();
    std::fs::set_permissions(&generator, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();

    let cfg = work.path().join("boot-manager.toml");
    std::fs::write(
        &cfg,
        format!(
            "boot_root = \"{}\"\nentry_token = \"tok\"\ncmdline = \"root=LABEL=r ro\"\n\n\
             [initrd]\ntier = \"host\"\ntemplate = [\"{}\", \"{{sysroot}}\", \"{{modules_dir}}\", \"{{output}}\"]\n",
            boot.display(),
            generator.display()
        ),
    )
    .unwrap();

    let out = run(&[
        "update",
        "--offline",
        "--config",
        cfg.to_str().unwrap(),
        "--state",
        state.to_str().unwrap(),
        "--usr",
        usr.to_str().unwrap(),
        "--sysroot",
        root.to_str().unwrap(),
    ]);
    assert!(out.status.success(), "offline host-tier pass failed:\n{}", stderr(&out));

    let entries: Vec<_> = std::fs::read_dir(boot.join("loader/entries")).unwrap().map(|e| e.unwrap().path()).collect();
    assert_eq!(entries.len(), 1, "{entries:?}");
    let entry = std::fs::read_to_string(&entries[0]).unwrap();
    let line = entry.lines().find(|l| l.starts_with("initrd")).expect("the entry carries an initrd");
    let placed = boot.join(line.split_whitespace().nth(1).unwrap().trim_start_matches('/'));
    let initrd = std::fs::read_to_string(&placed).unwrap();
    assert!(initrd.contains(&format!("sysroot={}", root.display())), "{initrd}");
    assert!(initrd.contains("sdhci.ko"), "the generator saw the real module tree:\n{initrd}");

    let modules_dir = state.join("kernels").join(KVER).join("modules");
    assert!(modules_dir.is_dir(), "the overlay mount point stays for the first boot");
    assert_eq!(
        std::fs::read_dir(&modules_dir).unwrap().count(),
        0,
        "the extracted tree is gone, so it cannot shadow the first boot's overlay"
    );
    assert!(
        state.join("initrds").join(KVER).read_dir().unwrap().count() == 1,
        "the initrd stays cached for the first live pass to reuse"
    );

    // The generator is upgraded in place: same path, so the same template and
    // key. A plain pass keeps the cached initrd; only --regenerate-initrd picks
    // the new generator up, and carries it onto the ESP.
    let script = std::fs::read_to_string(&generator).unwrap();
    std::fs::write(&generator, script.replace("sysroot=%s", "upgraded sysroot=%s")).unwrap();
    let again = |extra: &[&str]| {
        let mut args = vec![
            "update",
            "--offline",
            "--config",
            cfg.to_str().unwrap(),
            "--state",
            state.to_str().unwrap(),
            "--usr",
            usr.to_str().unwrap(),
            "--sysroot",
            root.to_str().unwrap(),
        ];
        args.extend_from_slice(extra);
        let out = run(&args);
        assert!(out.status.success(), "{}", stderr(&out));
        out
    };

    let plain = again(&[]);
    assert!(!stdout(&plain).contains("regenerated"), "{}", stdout(&plain));
    assert!(!std::fs::read_to_string(&placed).unwrap().contains("upgraded"));

    let forced = again(&["--regenerate-initrd"]);
    assert!(stdout(&forced).contains(&format!("initrd:  regenerated {KVER}")), "{}", stdout(&forced));
    assert!(std::fs::read_to_string(&placed).unwrap().contains("upgraded"));
    assert_eq!(state.join("initrds").join(KVER).read_dir().unwrap().count(), 1, "replaced, not added");
}

/// Offline, /etc/machine-id and /etc/kernel/cmdline are the build host's.
/// Falling back to them would bake the builder's identity and root= into
/// somebody else's image, so a config missing either is refused.
fn offline_without(missing: &str) -> (Output, TempDir) {
    let state = TempDir::new().unwrap();
    let usr = TempDir::new().unwrap();
    let boot = TempDir::new().unwrap();
    let cfg = state.path().join("boot-manager.toml");
    let mut text = format!("boot_root = \"{}\"\n", boot.path().display());
    if missing != "entry_token" {
        text.push_str("entry_token = \"tok\"\n");
    }
    if missing != "cmdline" {
        text.push_str("cmdline = \"root=LABEL=r ro\"\n");
    }
    std::fs::write(&cfg, text).unwrap();
    let mut args = vec![
        "update",
        "--offline",
        "--config",
        cfg.to_str().unwrap(),
        "--state",
        state.path().to_str().unwrap(),
        "--usr",
        usr.path().to_str().unwrap(),
    ];
    if missing != "sysroot" {
        args.extend(["--sysroot", usr.path().to_str().unwrap()]);
    }
    let out = run(&args);
    (out, boot)
}

#[test]
fn offline_refuses_the_build_hosts_machine_id() {
    let (out, boot) = offline_without("entry_token");
    assert!(!out.status.success());
    let text = stderr(&out);
    assert!(text.contains("--offline needs entry_token"), "{text}");
    assert!(std::fs::read_dir(boot.path()).unwrap().next().is_none(), "the pass started anyway");
}

#[test]
fn offline_refuses_the_build_hosts_cmdline() {
    let (out, boot) = offline_without("cmdline");
    assert!(!out.status.success());
    let text = stderr(&out);
    assert!(text.contains("--offline needs cmdline"), "{text}");
    assert!(std::fs::read_dir(boot.path()).unwrap().next().is_none(), "the pass started anyway");
}

/// Early microcode comes from the sysroot's firmware tree; the build host's
/// would be the wrong images for somebody else's machine.
#[test]
fn offline_refuses_the_build_hosts_microcode() {
    let (out, boot) = offline_without("sysroot");
    assert!(!out.status.success());
    let text = stderr(&out);
    assert!(text.contains("--offline needs --sysroot: early microcode"), "{text}");
    assert!(std::fs::read_dir(boot.path()).unwrap().next().is_none(), "the pass started anyway");
}

#[test]
fn offline_runs_with_both_named() {
    let (out, _boot) = offline_without("nothing");
    assert!(out.status.success(), "{}", stderr(&out));
}

fn running_kver() -> String {
    std::fs::read_to_string("/proc/sys/kernel/osrelease").unwrap().trim().to_string()
}

/// Marking the running kernel also settles the default. An empty --usr and
/// cache leave no candidate, so this never reaches the host's firmware.
#[test]
fn report_booted_for_the_running_kernel_settles_the_default() {
    let state = TempDir::new().unwrap();
    let usr = TempDir::new().unwrap();
    let cfg = state.path().join("boot-manager.toml");
    std::fs::write(&cfg, "boot_root = \"/nonexistent\"\nentry_token = \"tok\"\n").unwrap();
    let kver = running_kver();

    let out = run(&[
        "report-booted",
        "--config",
        cfg.to_str().unwrap(),
        "--state",
        state.path().to_str().unwrap(),
        "--usr",
        usr.path().to_str().unwrap(),
    ]);

    assert!(out.status.success(), "{}", stderr(&out));
    assert_eq!(stdout(&out), format!("marked {kver} booted-ok\n"));
    assert!(state.path().join("booted").join(&kver).exists());
}

/// The marker is what retention depends on: a default step that cannot run
/// fails the command but leaves the kernel marked good.
#[test]
fn report_booted_keeps_the_marker_when_the_default_step_fails() {
    let state = TempDir::new().unwrap();
    let kver = running_kver();

    let out = run(&["report-booted", "--config", "/nonexistent.toml", "--state", state.path().to_str().unwrap()]);

    assert!(!out.status.success());
    let text = stderr(&out);
    assert!(text.contains(&format!("marked {kver} booted-ok, but the default was not updated")), "{text}");
    assert!(state.path().join("booted").join(&kver).exists());
}

/// A live pass with nothing to manage: the machine-id and cmdline come from
/// the config, and with no candidate the firmware is never read.
#[test]
fn a_live_update_with_no_kernels_reports_empty() {
    let state = TempDir::new().unwrap();
    let usr = TempDir::new().unwrap();
    let boot = TempDir::new().unwrap();
    let cfg = state.path().join("boot-manager.toml");
    std::fs::write(
        &cfg,
        format!("boot_root = \"{}\"\nentry_token = \"tok\"\ncmdline = \"root=LABEL=r\"\n", boot.path().display()),
    )
    .unwrap();

    let out = run(&[
        "update",
        "--config",
        cfg.to_str().unwrap(),
        "--state",
        state.path().to_str().unwrap(),
        "--usr",
        usr.path().to_str().unwrap(),
    ]);

    assert!(out.status.success(), "{}", stderr(&out));
    assert_eq!(stdout(&out), "kept:    --\nreaped:  --\n");
}

#[test]
fn an_unknown_flag_is_an_error_in_every_subcommand() {
    for cmd in ["update", "mount-modules", "report-booted"] {
        let out = run(&[cmd, "--frobnicate"]);
        assert!(!out.status.success(), "{cmd} accepted an unknown flag");
        let text = stderr(&out);
        assert!(text.starts_with(&format!("{cmd}: unknown flag \"--frobnicate\"")), "{cmd}: {text}");
    }
}

/// The running kernel was never imported into this state dir, so there is
/// nothing to serve; the error names it instead of mounting anything.
#[test]
fn mount_modules_for_a_kernel_not_in_the_cache_fails() {
    let state = TempDir::new().unwrap();
    let root = TempDir::new().unwrap();
    let out = run(&[
        "mount-modules",
        "--state",
        state.path().to_str().unwrap(),
        "--modules-root",
        root.path().to_str().unwrap(),
    ]);

    assert!(!out.status.success());
    let text = stderr(&out);
    assert!(text.starts_with("mount-modules: ") && text.contains(&running_kver()), "{text}");
    assert!(!root.path().join(running_kver()).exists(), "nothing was mounted or created");
}

/// Marking a kernel other than the running one repairs the record and never
/// touches the default, so no config or ESP is read.
#[test]
fn report_booted_for_another_kver_only_marks_it() {
    let state = TempDir::new().unwrap();
    let out = run(&["report-booted", "1.2.3-other", "--config", "/nonexistent.toml", "--state", state.path().to_str().unwrap()]);

    assert!(out.status.success(), "{}", stderr(&out));
    assert_eq!(stdout(&out), "marked 1.2.3-other booted-ok\n");
    assert!(state.path().join("booted/1.2.3-other").exists());
}
