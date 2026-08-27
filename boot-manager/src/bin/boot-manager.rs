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
//!   gates demotion of the prior good kernel (see `docs/DESIGN.md` 6.2).

use std::path::Path;
use std::process::ExitCode;

use boot_manager::config::{Config, InitrdTier};
use boot_manager::journal::BootJournal;
use boot_manager::var_journal::VarJournal;
use boot_manager::var_journal::RunningSource;
use boot_manager::vlog;
use boot_manager::{
    mount_running_modules, running_kver, CommandGenerator, EfiVarEntryDefault, ExtractMounter,
    HostInitrd, InitrdBackend, Manager, MounterBackend, NoInitrd, RetentionConfig, SystemMounter,
    SystemdBootConfig, SystemdBootEsp, UpdateReport, UsrKernelSource, VarKernelCache, MODULES_ROOT,
    VERSION,
};

const DEFAULT_STATE: &str = "/var/lib/boot-manager";
const OSRELEASE: &str = "/proc/sys/kernel/osrelease";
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
                      [--offline]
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

  boot-manager mount-modules [--state <dir>] [--modules-root <dir>]
      Serve the running kernel's modules from the cache at
      <dir>/<kver> (default {MODULES_ROOT}). Idempotent.

  boot-manager report-booted [<kver>] [--state <dir>]
      Mark a kernel (default: the running one) as successfully booted.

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
    let mut state = DEFAULT_STATE.to_string();
    let mut modules_root = MODULES_ROOT.to_string();

    let mut it = args.iter();
    while let Some(a) = it.next() {
        let taken = match a.as_str() {
            "--state" => it.next().map(|v| state = v.clone()),
            "--modules-root" => it.next().map(|v| modules_root = v.clone()),
            other => {
                eprintln!("mount-modules: unknown flag {other:?}");
                return ExitCode::FAILURE;
            }
        };
        if taken.is_none() {
            eprintln!("mount-modules: {a} needs a value");
            return ExitCode::FAILURE;
        }
    }

    let kver = match running_kver(Path::new(OSRELEASE)) {
        Ok(k) => k,
        Err(e) => {
            eprintln!("mount-modules: {e}");
            return ExitCode::FAILURE;
        }
    };
    vlog!("boot-manager {VERSION}");
    vlog!("state: {state}, running: {kver}");
    let mut cache = VarKernelCache::new(state, SystemMounter::default());
    let mut mounter = SystemMounter::default();
    match mount_running_modules(&mut cache, &mut mounter, &kver, Path::new(&modules_root)) {
        Ok(report) if report.mounted => {
            println!("mounted {} at {}", report.kver, report.target.display());
            ExitCode::SUCCESS
        }
        Ok(report) => {
            println!("{} already served at {}", report.kver, report.target.display());
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("mount-modules: {e}");
            ExitCode::FAILURE
        }
    }
}

// --- update -----------------------------------------------------------------

fn update(args: &[String]) -> ExitCode {
    match run_update(args) {
        Ok(report) => {
            print_report(&report);
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("update: {e}");
            ExitCode::FAILURE
        }
    }
}

fn run_update(args: &[String]) -> Result<UpdateReport, String> {
    let mut state = DEFAULT_STATE.to_string();
    let mut config_path = DEFAULT_CONFIG.to_string();
    let mut config_explicit = false;
    let mut usr = UsrKernelSource::DEFAULT_DIR.to_string();
    let mut offline = false;

    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--state" => state = next_value(&mut it, "--state")?,
            "--usr" => usr = next_value(&mut it, "--usr")?,
            "--offline" => offline = true,
            "--config" => {
                config_path = next_value(&mut it, "--config")?;
                config_explicit = true;
            }
            other => return Err(format!("unknown flag {other:?}")),
        }
    }

    vlog!("boot-manager {VERSION}");
    vlog!("mode:  {}", if offline { "offline (compose-time)" } else { "live" });
    vlog!("state: {state}");
    vlog!("usr:   {usr}");

    let cfg = load_config(&config_path, config_explicit)?;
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
            cfg.entry_token
                .clone()
                .or_else(|| read_trim("/etc/machine-id"))
                .ok_or("no entry_token in config and /etc/machine-id is missing or empty")?,
            cfg.cmdline
                .clone()
                .or_else(|| read_trim("/etc/kernel/cmdline"))
                .ok_or("no cmdline in config and /etc/kernel/cmdline is missing or empty")?,
        )
    };

    vlog!("entry_token: {entry_token}");
    vlog!("cmdline: {cmdline}");

    let source = UsrKernelSource::new(&usr);
    let mounter = if offline {
        MounterBackend::Extract(ExtractMounter::default())
    } else {
        MounterBackend::System(SystemMounter::default())
    };
    let cache = VarKernelCache::new(state.clone(), mounter);
    // EfiVarEntryDefault is constructed but never reached offline: the manager
    // only touches the saved default when a running kernel is known.
    let esp = SystemdBootEsp::new(
        SystemdBootConfig {
            boot_root: cfg.boot_root.clone(),
            entry_token,
            cmdline,
            timeout: cfg.timeout,
            tries: cfg.tries,
        },
        EfiVarEntryDefault::default(),
    );
    let initrd = build_initrd(&cfg, &state);
    let journal = VarJournal::new(state.clone());
    // No running kernel at build time -- ensure the keep-set, never reap.
    let journal = if offline { journal.with_running(RunningSource::Absent) } else { journal };

    let mut mgr =
        Manager::new(source, cache, esp, initrd, journal, RetentionConfig { extra: cfg.extra });
    mgr.update().map_err(|e| e.to_string())
}

/// Build the configured initrd tier. Production always wires
/// [`CommandGenerator`] behind the host tier.
fn build_initrd(cfg: &Config, state: &str) -> InitrdBackend<CommandGenerator> {
    match cfg.initrd.tier {
        InitrdTier::None => InitrdBackend::None(NoInitrd),
        InitrdTier::Host => {
            InitrdBackend::Host(HostInitrd::new(state.to_string(), cfg.initrd.template.clone(), CommandGenerator))
        }
        InitrdTier::Thin => InitrdBackend::Thin,
    }
}

fn load_config(path: &str, explicit: bool) -> Result<Config, String> {
    match std::fs::read_to_string(path) {
        Ok(text) => {
            vlog!("config: {path}");
            Config::parse(&text).map_err(|e| format!("{path}: {e}"))
        }
        // A missing default config is fine (all-defaults); a missing *named* one
        // is a mistake worth stopping for.
        Err(e) if e.kind() == std::io::ErrorKind::NotFound && !explicit => {
            eprintln!("update: {path} not found; using defaults");
            Ok(Config::default())
        }
        Err(e) => Err(format!("read {path}: {e}")),
    }
}

fn print_report(report: &UpdateReport) {
    if report.gc_skipped {
        println!("running kernel unknown: ensured keep-set, skipped reaping");
    }
    println!("kept:    {}", join_or_dash(&report.kept));
    println!("reaped:  {}", join_or_dash(&report.reaped));
    if let Some(d) = &report.default {
        println!("default: {d}");
    }
}

fn join_or_dash(items: &[String]) -> String {
    if items.is_empty() {
        "--".to_string()
    } else {
        items.join(", ")
    }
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
    let mut kver: Option<String> = None;
    let mut state = DEFAULT_STATE.to_string();

    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--state" => match it.next() {
                Some(v) => state = v.clone(),
                None => {
                    eprintln!("report-booted: --state needs a value");
                    return ExitCode::FAILURE;
                }
            },
            s if s.starts_with('-') => {
                eprintln!("report-booted: unknown flag {s:?}");
                return ExitCode::FAILURE;
            }
            s => kver = Some(s.to_string()),
        }
    }

    let mut journal = VarJournal::new(state);
    let kver = match kver {
        Some(k) => k,
        None => match journal.running_kver() {
            Ok(Some(k)) => k,
            Ok(None) => {
                eprintln!("report-booted: running kernel unknown; pass <kver> explicitly");
                return ExitCode::FAILURE;
            }
            Err(e) => {
                eprintln!("report-booted: {e}");
                return ExitCode::FAILURE;
            }
        },
    };

    vlog!("boot-manager {VERSION}");
    match journal.report_booted(&kver) {
        Ok(()) => {
            println!("marked {kver} booted-ok");
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("report-booted: {e}");
            ExitCode::FAILURE
        }
    }
}
