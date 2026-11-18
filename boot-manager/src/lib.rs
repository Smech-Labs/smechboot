//! boot-manager: kernel and boot-entry custody for atomic, slice-based systems.
//!
//! The policy brain (which kernels to keep) is pure and lives in [`policy`].
//! The mechanism (how kernels are cached, synced to the ESP, and tracked across
//! boots) is expressed as trait seams. `/usr` is a read-only source; boot-manager
//! copies the kernels it keeps into its own durable cache and reaps that, never
//! mutating `/usr`. See `docs/DESIGN.md`.

#![forbid(unsafe_code)]

mod atomic;
pub mod config;
pub mod esp;
mod fsops;
pub mod host_initrd;
pub mod initrd;
pub mod journal;
pub mod kernel;
pub mod manager;
pub mod meta;
pub mod microcode;
pub mod policy;
pub mod runtime;
pub mod store;
pub mod systemd_boot;
pub mod usr_source;
pub mod var_cache;
pub mod var_journal;
pub mod verbose;

/// This crate's version, as declared in `Cargo.toml` -- what `--version` prints.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

pub use config::{Config, InitrdConfig, InitrdTier};
pub use host_initrd::{CommandGenerator, Generator, HostInitrd, MemoryGenerator};
pub use initrd::{InitrdArtifact, InitrdBackend, InitrdProvider, NoInitrd};
pub use microcode::Microcode;
pub use kernel::{Kernel, KernelType};
pub use manager::{Manager, UpdateReport};
pub use store::{KernelArtifacts, KernelCache, KernelSource};
pub use systemd_boot::{
    EfiVarEntryDefault, EntryDefault, MemoryEntryDefault, release_name, SystemdBootConfig, SystemdBootEsp,
};
pub use usr_source::UsrKernelSource;
pub use var_cache::{
    ExtractMounter, FallbackMounter, MemoryMounter, Mounter, MounterBackend, SystemMounter,
    VarKernelCache,
};
pub use var_journal::{RunningSource, VarJournal};
pub use policy::{
    choose_default, choose_trial, compute_keep_set, squeeze, DefaultChoice, Keep, KeepDecision,
    KeepReason, RetentionConfig, Saved, SavedDefault, SeedReason,
};
pub use runtime::{mount_running_modules, MountReport, MODULES_ROOT, OSRELEASE};

#[derive(Debug)]
pub enum Error {
    Store(String),
    Esp(String),
    /// The ESP has no room for a kernel. Distinct from `Esp` so an `update`
    /// can give up an `extra` kernel and try again.
    EspFull(String),
    /// The firmware's EFI variables are out of reach, so the saved default
    /// cannot be written. Distinct from `Esp` so an `update` can carry on.
    EfiVarsUnavailable(String),
    Initrd(String),
    Journal(String),
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Error::Store(m) => write!(f, "store: {m}"),
            Error::Esp(m) => write!(f, "esp: {m}"),
            Error::EspFull(m) => write!(f, "esp: full: {m}"),
            Error::EfiVarsUnavailable(m) => write!(f, "esp: EFI variables unavailable: {m}"),
            Error::Initrd(m) => write!(f, "initrd: {m}"),
            Error::Journal(m) => write!(f, "boot journal: {m}"),
        }
    }
}

impl std::error::Error for Error {}
