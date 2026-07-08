//! boot-manager CLI.
//!
//! Only `report-booted` is wired so far: it is invoked once per boot from the
//! boot-assessment unit (after `boot-complete.target`) to mark the running
//! kernel as known-good, which is what gates demotion of the prior good kernel
//! (see `docs/DESIGN.md` 6.2). `update` and friends need the slice-store and
//! initrd backends, which are not yet implemented.

use std::process::ExitCode;

use boot_manager::journal::BootJournal;
use boot_manager::var_journal::VarJournal;

const DEFAULT_STATE: &str = "/var/lib/boot-manager";

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().collect();
    match args.get(1).map(String::as_str) {
        Some("report-booted") => report_booted(&args[2..]),
        None | Some("-h" | "--help" | "help") => {
            usage();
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
        "boot-manager -- kernel and boot-entry custody

usage:
  boot-manager report-booted [<kver>] [--state <dir>]
      Mark a kernel (default: the running one) as successfully booted.
      <dir> defaults to {DEFAULT_STATE}.

Other subcommands (update, ...) require slice-store and initrd backends that
are not yet wired in this build."
    );
}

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
