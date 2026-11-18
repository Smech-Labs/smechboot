//! boot-manager CLI.
//!
//! - `update` -- the main reconcile pass: roll the boot menu to the keep-set,
//!   copying kept kernels out of `/usr` into the `/var` cache and onto the ESP,
//!   reaping the rest. Invoked from the kernel package's post-transaction
//!   trigger (see `docs/KERNEL-PACKAGE-CONTRACT.md`) and configured entirely by
//!   `/etc/boot-manager.toml`.
//! - `mount-modules` -- invoked once per boot, early, to serve the running
//!   kernel's modules from the cache at `/lib/modules/<kver>`. The mounts
//!   `update` makes live in the kernel's mount table, so a reboot drops them.
//! - `report-booted` -- invoked once per boot from the boot-assessment unit
//!   (after `boot-complete.target`) to mark the running kernel known-good, which
//!   gates demotion of the prior good kernel (see `docs/DESIGN.md` 6.2), then
//!   let the saved default follow it (6.3).

#![forbid(unsafe_code)]

use std::path::Path;
use std::process::ExitCode;

use boot_manager::config::{parse_kernel_cmdline, Config, InitrdTier};
use boot_manager::journal::BootJournal;
use boot_manager::var_journal::VarJournal;
use boot_manager::var_journal::RunningSource;
use boot_manager::vlog;
use boot_manager::manager::list_or_none;
use boot_manager::{
    mount_running_modules, CommandGenerator, EfiVarEntryDefault,
    HostInitrd, InitrdBackend, Manager, Microcode, MounterBackend, NoInitrd, RetentionConfig, SystemMounter,
    release_name, SystemdBootConfig, SystemdBootEsp, UpdateReport, UsrKernelSource, VarKernelCache, MODULES_ROOT,
    VERSION,
};

const DEFAULT_STATE: &str = "/var/lib/boot-manager";
const DEFAULT_CONFIG: &str = "/etc/boot-manager.toml";
const USR_DEFAULT: &str = UsrKernelSource::DEFAULT_DIR;

fn main() -> ExitCode {
    // -v is global, so it is stripped wherever it appears: `boot-manager -v
    // update` and `boot-manager update -v` are the same invocation, and no
    // subcommand parser has to know about it.
    let mut args: Vec<String> = std::env::args().collect();
    let verbose = args.iter().any(|a| a == "-v" || a == "--verbose");
    args.retain(|a| a != "-v" && a != "--verbose");
    boot_manager::verbose::set(verbose);

    match args.get(1).map(String::as_str) {
        Some("update") => update(&args[2..]),
        Some("mount-modules") => mount_modules(&args[2..]),
        Some("report-booted") => report_booted(&args[2..]),
        None | Some("-h" | "--help" | "help") => {
            usage();
            ExitCode::SUCCESS
        }
        Some("-V" | "--version" | "version") => {
            println!("boot-manager {VERSION}");
            ExitCode::SUCCESS
        }
        Some(other) => {
            eprintln!("boot-manager: unknown subcommand {other:?}\n");
            usage();
            ExitCode::FAILURE
        }
    }
}

fn usage() {
    eprintln!(
        "boot-manager {VERSION} -- kernel and boot-entry custody

usage:
  boot-manager update [--config <path>] [--state <dir>] [--usr <dir>]
                      [--offline] [--sysroot <dir>] [--regenerate-initrd]
      Reconcile the boot menu to the keep-set: import kept kernels from
      /usr into the cache and ESP, reap the rest. <path> defaults to
      {DEFAULT_CONFIG}, <dir> to {DEFAULT_STATE}, --usr to
      {USR_DEFAULT}.

      --offline is the image-build pass: no running kernel, so the
      keep-set is ensured and nothing is reaped, and the kernel is read
      out of its erofs with fsck.erofs instead of loop-mounted (which a
      user namespace cannot do). Point --usr, --state and the config's
      boot_root into the tree being composed; entry_token and cmdline
      must be set in the config, since the host's are not the image's.
      With the host initrd tier the module tree is extracted as well,
      for the generator to read, and removed once the pass is done.

      --sysroot names the root filesystem the pass is for, substituted
      for {{sysroot}} in the host initrd template (default /). Offline, a
      template that names {{sysroot}} requires it: the generator would
      otherwise build from the build host's own tooling and config.
      Early microcode is read from <sysroot>/usr/lib/firmware, so
      offline it requires --sysroot too, unless the config sets
      [initrd] microcode = \"none\".

      --regenerate-initrd rebuilds every kept kernel's initrd instead of
      reusing the cached one, and recopies it to the ESP. A cached
      initrd is reused for as long as the kver and the template are
      unchanged, so an update to the generator itself or to its
      config needs this to take effect.

  boot-manager mount-modules [--state <dir>] [--modules-root <dir>]
      Serve the running kernel's modules from the cache at
      <dir>/<kver> (default {MODULES_ROOT}). Idempotent.

  boot-manager report-booted [<kver>] [--config <path>] [--state <dir>]
                             [--usr <dir>]
      Mark a kernel (default: the running one) as successfully booted,
      then move the saved default onto it if it is the newest proven
      kernel and the default is boot-manager's own.

  boot-manager --version
      Print the version and exit.

global:
  -v, --verbose   Trace what is being done -- every kernel found, why each
                  is kept or reaped, and each copy, mount, ESP write and
                  command run. Goes to stderr; accepted anywhere in the
                  command line."
    );
}

// --- mount-modules ----------------------------------------------------------

/// Re-establish the running kernel's `/lib/modules/<kver>` after a boot.
///
/// `update`'s materialization is a set of mounts, and mounts do not survive a
/// reboot -- so without this the tree is empty and every modprobe, udev
/// MODALIAS hotplug and in-kernel request_module fails.
fn mount_modules(args: &[String]) -> ExitCode {
    report("mount-modules", run_mount_modules(args))
}

fn run_mount_modules(args: &[String]) -> Result<String, String> {
    let mut state = DEFAULT_STATE.to_string();
    let mut modules_root = MODULES_ROOT.to_string();

    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--state" => state = next_value(&mut it, "--state")?,
            "--modules-root" => modules_root = next_value(&mut it, "--modules-root")?,
            other => return Err(format!("unknown flag {other:?}")),
        }
    }

    let kver = VarJournal::new(&state)
        .running_kver()
        .map_err(|e| e.to_string())?
        .ok_or("running kernel unknown")?;
    vlog!("boot-manager {VERSION}");
    vlog!("state: {state}, running: {kver}");
    let mut cache = VarKernelCache::new(state, SystemMounter::default());
    let mut mounter = SystemMounter::default();
    let r = mount_running_modules(&mut cache, &mut mounter, &kver, Path::new(&modules_root))
        .map_err(|e| e.to_string())?;
    Ok(if r.mounted {
        format!("mounted {} at {}", r.kver, r.target.display())
    } else {
        format!("{} already served at {}", r.kver, r.target.display())
    })
}

// --- update -----------------------------------------------------------------

fn update(args: &[String]) -> ExitCode {
    report("update", run_update(args).map(|r| render_report(&r)))
}

/// Print a subcommand's outcome, or its error prefixed with the subcommand
/// name. Every subcommand reports the same way.
fn report(cmd: &str, outcome: Result<String, String>) -> ExitCode {
    match outcome {
        Ok(msg) => {
            println!("{msg}");
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("{cmd}: {e}");
            ExitCode::FAILURE
        }
    }
}

fn run_update(args: &[String]) -> Result<UpdateReport, String> {
    let mut state = DEFAULT_STATE.to_string();
    let mut config: Option<String> = None;
    let mut usr = UsrKernelSource::DEFAULT_DIR.to_string();
    let mut offline = false;
    let mut sysroot: Option<String> = None;
    let mut regenerate_initrd = false;

    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--state" => state = next_value(&mut it, "--state")?,
            "--usr" => usr = next_value(&mut it, "--usr")?,
            "--offline" => offline = true,
            "--regenerate-initrd" => regenerate_initrd = true,
            "--sysroot" => sysroot = Some(next_value(&mut it, "--sysroot")?),
            "--config" => config = Some(next_value(&mut it, "--config")?),
            other => return Err(format!("unknown flag {other:?}")),
        }
    }

    vlog!("boot-manager {VERSION}");
    vlog!("mode:  {}", if offline { "offline (compose-time)" } else { "live" });
    vlog!("state: {state}");
    vlog!("usr:   {usr}");

    let cfg = load_config("update", config.as_deref())?;
    vlog!("boot_root: {}", cfg.boot_root.display());
    vlog!("timeout: {}s, extra: {}", cfg.timeout, cfg.extra);
    vlog!("initrd tier: {}", cfg.initrd.tier);

    // entry_token and cmdline fall back to the kernel-install locations when the
    // config omits them; both are required for a bootable entry.
    //
    // Offline there is no fallback, and that is a safety property rather than an
    // omission: /etc/machine-id and /etc/kernel/cmdline would be the BUILD
    // HOST's, so a silent fallback bakes the builder's identity and root= into
    // somebody else's image. An image builder knows both values; make it say so.
    let (entry_token, cmdline) = if offline {
        (
            cfg.entry_token.clone().ok_or(
                "--offline needs entry_token in the config; the host's /etc/machine-id is not the image's",
            )?,
            cfg.cmdline.clone().ok_or(
                "--offline needs cmdline in the config; the host's /etc/kernel/cmdline is not the image's",
            )?,
        )
    } else {
        (
            live_entry_token(&cfg)?,
            cfg.cmdline
                .clone()
                .or_else(read_kernel_cmdline)
                .ok_or("no cmdline in config and /etc/kernel/cmdline is missing or empty")?,
        )
    };

    vlog!("entry_token: {entry_token}");
    vlog!("cmdline: {cmdline}");

    let source = UsrKernelSource::new(&usr);
    let mounter = if offline {
        MounterBackend::offline(cfg.initrd.tier)
    } else {
        MounterBackend::live(cfg.initrd.tier)
    };
    let cache = VarKernelCache::new(state.clone(), mounter);
    // EfiVarEntryDefault is constructed but never reached offline: the manager
    // only touches the saved default when a running kernel is known.
    let esp = systemd_boot_esp(&cfg, entry_token, cmdline, &usr);
    let initrd = build_initrd(&cfg, &state, sysroot.as_deref(), offline)?;
    let journal = VarJournal::new(state.clone());
    // No running kernel at build time -- ensure the keep-set, never reap.
    let journal = if offline { journal.with_running(RunningSource::Absent) } else { journal };

    let mut mgr = Manager::new(source, cache, esp, initrd, journal, RetentionConfig { extra: cfg.extra })
        .regenerate_initrds(regenerate_initrd);
    let report = mgr.update().map_err(|e| e.to_string())?;
    for kver in mgr.cache().extracted_kvers() {
        eprintln!(
            "update: {kver}: the running kernel cannot mount this image; read vmlinuz out of it \
             instead, and its modules come up when it boots"
        );
    }
    Ok(report)
}

/// Build the configured initrd tier, wrapped in the early-microcode layer.
/// Production always wires [`CommandGenerator`] behind the host tier.
///
/// A tier that cannot work in this mode is rejected here rather than on first
/// use: resolving happens per kernel, well after the pass has imported and
/// mounted one, and a config typo should not leave a machine half-reconciled.
fn build_initrd(
    cfg: &Config,
    state: &str,
    sysroot: Option<&str>,
    offline: bool,
) -> Result<Microcode<InitrdBackend<CommandGenerator>>, String> {
    let tier = match cfg.initrd.tier {
        InitrdTier::Thin => return Err("initrd tier is \"thin\", which is not yet implemented".to_string()),
        InitrdTier::None => InitrdBackend::None(NoInitrd),
        InitrdTier::Host => {
            // The same safety property as entry_token and cmdline: offline, "/"
            // is the build host, and an initrd built from its dracut modules
            // and config is an initrd for the wrong system.
            let names_sysroot = cfg.initrd.template.iter().any(|a| a.contains("{sysroot}"));
            if offline && names_sysroot && sysroot.is_none() {
                return Err("--offline needs --sysroot: the initrd template names {sysroot}, \
                            and / is the build host, not the image"
                    .to_string());
            }
            InitrdBackend::Host(
                HostInitrd::new(state.to_string(), cfg.initrd.template.clone(), CommandGenerator)
                    .with_sysroot(sysroot.unwrap_or("/")),
            )
        }
    };
    if !cfg.initrd.microcode {
        return Ok(Microcode::disabled(tier));
    }
    if offline && sysroot.is_none() {
        return Err("--offline needs --sysroot: early microcode is read from \
                    {sysroot}/usr/lib/firmware, and / is the build host, not the image \
                    (or set [initrd] microcode = \"none\")"
            .to_string());
    }
    Ok(Microcode::new(tier, state.to_string(), sysroot.unwrap_or("/")))
}

/// A live system's entry token, falling back to the kernel-install location
/// when the config omits it.
fn live_entry_token(cfg: &Config) -> Result<String, String> {
    cfg.entry_token
        .clone()
        .or_else(|| read_trim("/etc/machine-id"))
        .ok_or_else(|| "no entry_token in config and /etc/machine-id is missing or empty".to_string())
}

/// The entry-title name from the target's os-release. `usr` is the kernels
/// directory, `<root>/usr/lib/kernels`, so its parent holds `os-release` -- the
/// image's offline, the running system's live, and never the build host's.
fn target_release_name(usr: &str) -> Option<String> {
    let path = Path::new(usr).parent()?.join("os-release");
    release_name(&std::fs::read_to_string(path).ok()?)
}

fn systemd_boot_esp(
    cfg: &Config,
    entry_token: String,
    cmdline: String,
    usr: &str,
) -> SystemdBootEsp<EfiVarEntryDefault> {
    SystemdBootEsp::new(
        SystemdBootConfig {
            boot_root: cfg.boot_root.clone(),
            entry_token,
            cmdline,
            timeout: cfg.timeout,
            logo_text: cfg.logo_text,
            tries: cfg.tries,
            name: target_release_name(usr),
        },
        EfiVarEntryDefault::default(),
    )
}

fn load_config(cmd: &str, named: Option<&str>) -> Result<Config, String> {
    let explicit = named.is_some();
    let path = named.unwrap_or(DEFAULT_CONFIG);
    match std::fs::read_to_string(path) {
        Ok(text) => {
            vlog!("config: {path}");
            Config::parse(&text).map_err(|e| format!("{path}: {e}"))
        }
        // A missing default config is fine (all-defaults); a missing *named* one
        // is a mistake worth stopping for.
        Err(e) if e.kind() == std::io::ErrorKind::NotFound && !explicit => {
            eprintln!("{cmd}: {path} not found; using defaults");
            Ok(Config::default())
        }
        Err(e) => Err(format!("read {path}: {e}")),
    }
}

fn render_report(report: &UpdateReport) -> String {
    let mut lines = Vec::new();
    if report.gc_skipped {
        lines.push("running kernel unknown: ensured keep-set, skipped reaping".to_string());
    }
    lines.push(format!("kept:    {}", list_or_none(report.kept.iter().map(String::as_str))));
    lines.push(format!("reaped:  {}", list_or_none(report.reaped.iter().map(String::as_str))));
    if !report.squeezed.is_empty() {
        lines.push(format!("squeezed: {} (no room on the ESP; extra kernels given up)", report.squeezed.join(", ")));
    }
    if !report.regenerated.is_empty() {
        lines.push(format!("initrd:  regenerated {}", report.regenerated.join(", ")));
    }
    if let Some(d) = &report.default {
        lines.push(format!("default: {d}"));
    }
    if let Some((kver, why)) = &report.default_unsaved {
        lines.push(format!("default: {kver} not saved ({why}); the loader orders the entries itself"));
    }
    if let Some(kver) = &report.trial {
        lines.push(format!("trial:   {kver} boots once on the next start"));
    }
    if let Some((kver, why)) = &report.trial_unsaved {
        lines.push(format!("trial:   {kver} not armed ({why})"));
    }
    lines.join("\n")
}

fn read_kernel_cmdline() -> Option<String> {
    parse_kernel_cmdline(&std::fs::read_to_string("/etc/kernel/cmdline").ok()?)
}

fn read_trim(path: &str) -> Option<String> {
    std::fs::read_to_string(path)
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

fn next_value<'a>(it: &mut impl Iterator<Item = &'a String>, flag: &str) -> Result<String, String> {
    it.next().cloned().ok_or_else(|| format!("{flag} needs a value"))
}

// --- report-booted ----------------------------------------------------------

fn report_booted(args: &[String]) -> ExitCode {
    report("report-booted", run_report_booted(args))
}

fn run_report_booted(args: &[String]) -> Result<String, String> {
    let mut kver: Option<String> = None;
    let mut state = DEFAULT_STATE.to_string();
    let mut config: Option<String> = None;
    let mut usr = UsrKernelSource::DEFAULT_DIR.to_string();

    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--state" => state = next_value(&mut it, "--state")?,
            "--config" => config = Some(next_value(&mut it, "--config")?),
            "--usr" => usr = next_value(&mut it, "--usr")?,
            s if s.starts_with('-') => return Err(format!("unknown flag {s:?}")),
            s => kver = Some(s.to_string()),
        }
    }

    let mut journal = VarJournal::new(state.clone());
    let running = journal.running_kver().map_err(|e| e.to_string())?;
    let kver = match kver.or_else(|| running.clone()) {
        Some(k) => k,
        None => return Err("running kernel unknown; pass <kver> explicitly".to_string()),
    };

    vlog!("boot-manager {VERSION}");
    // The marker first and on its own: it is what retention depends on, and a
    // default that cannot be moved must not cost the kernel its good standing.
    journal.report_booted(&kver).map_err(|e| e.to_string())?;
    let marked = format!("marked {kver} booted-ok");
    // Marking some other kver by hand is a repair of the record, not a boot, and
    // has no business moving the firmware's default.
    if running.as_deref() != Some(kver.as_str()) {
        return Ok(marked);
    }

    let settled = (|| {
        let cfg = load_config("report-booted", config.as_deref())?;
        // No entry is written here, so the cmdline is never read.
        let esp = systemd_boot_esp(&cfg, live_entry_token(&cfg)?, String::new(), &usr);
        let mut mgr = Manager::new(
            UsrKernelSource::new(&usr),
            VarKernelCache::new(state.clone(), MounterBackend::live(cfg.initrd.tier)),
            esp,
            NoInitrd,
            VarJournal::new(state.clone()),
            RetentionConfig { extra: cfg.extra },
        );
        mgr.settle_default().map_err(|e| e.to_string())
    })();
    match settled {
        Ok(r) => Ok(match (r.default, r.default_unsaved) {
            (_, Some((k, why))) => format!("{marked}; default {k} not saved ({why})"),
            (Some(d), None) => format!("{marked}; default {d}"),
            (None, None) => marked,
        }),
        Err(e) => Err(format!("{marked}, but the default was not updated: {e}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_report_names_every_outcome_it_carries() {
        let r = UpdateReport {
            kept: vec!["b".into(), "a".into()],
            reaped: vec![],
            squeezed: vec!["f".into()],
            regenerated: vec!["b".into()],
            default: Some("b".into()),
            default_unsaved: Some(("c".into(), "no efivarfs".into())),
            trial: Some("d".into()),
            trial_unsaved: Some(("e".into(), "no efivarfs".into())),
            gc_skipped: true,
        };
        assert_eq!(
            render_report(&r),
            "running kernel unknown: ensured keep-set, skipped reaping\n\
             kept:    b, a\n\
             reaped:  --\n\
             squeezed: f (no room on the ESP; extra kernels given up)\n\
             initrd:  regenerated b\n\
             default: b\n\
             default: c not saved (no efivarfs); the loader orders the entries itself\n\
             trial:   d boots once on the next start\n\
             trial:   e not armed (no efivarfs)"
        );
    }
}
