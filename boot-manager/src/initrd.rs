//! Initrd seam.
//!
//! Whether a kernel needs an initrd at all -- and if so, who builds it -- varies
//! per composition consumer (see `docs/DESIGN.md` section 10), so it is a seam
//! rather than a baked-in choice. The `update` pass picks a backend per its
//! config; three tiers are supported:
//!
//! - *none* ([`NoInitrd`]) -- the kernel reaches root unaided (built-in storage
//!   and fs drivers, simple or cmdline-assembled root). The entry carries no
//!   `initrd` line. Fastest boot; the compose-fhs "no initrd whatsoever" case.
//! - *thin* -- a small Rust-built initrd baking in a configured kmod set from
//!   the cache's `modules_dir`. Placeholder, not pursued: the atomic slice root
//!   is assembled by systemd-in-initrd in a prebuilt UKI, not a bespoke initrd
//!   (see `docs/DESIGN.md` 7 and 9).
//! - *host* -- shell out to a generic generator (dracut, mkinitcpio, ...) for
//!   unknown hardware or complex root topologies.
//!
//! boot-manager owns host generation: this trait is the single entrance point,
//! driven by `update`, never a per-package generator step. Generated initrds are
//! cached on writable `/var` keyed by an inputs-hash, so resolving regenerates
//! only on a cache miss. An initrd is a *derived* artifact -- its durability
//! follows module durability -- so it needs no store of its own beyond that
//! cache and the ESP copy.

use crate::host_initrd::{Generator, HostInitrd};
use crate::kernel::Kernel;
use crate::Error;
use std::path::{Path, PathBuf};

/// A ready-to-place initrd: bytes with early microcode (`*-ucode.cpio`) already
/// prepended. [`crate::esp::EspWriter`] copies these bytes onto the ESP; it
/// never generates.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InitrdArtifact {
    /// Filesystem path to the assembled initrd.
    pub path: PathBuf,
    /// Hash of the inputs that produced it (kver, engine, config, microcode
    /// set). It names the cache file, so a generating backend detects its own
    /// hit by path and reaps the entries whose key no longer matches; `update`
    /// and the ESP go by existence and never read it.
    pub key: String,
}

pub trait InitrdProvider {
    /// Resolve a ready-to-place initrd for this kernel, or `None` when this
    /// deployment boots without one (tier *none*) -- in which case the ESP entry
    /// omits the `initrd` line entirely.
    ///
    /// Generating backends build into the `/var` cache on a miss; the method
    /// takes `&mut self` because that write is a mutation. `modules_dir` is the
    /// kernel's already-materialized module tree, at a path ending in
    /// `lib/modules/<kver>` ([`crate::store::KernelCache::kmoddir`]) --
    /// generators read modules from there; tier *none* ignores it.
    fn resolve(
        &mut self,
        kernel: &Kernel,
        modules_dir: &Path,
    ) -> Result<Option<InitrdArtifact>, Error>;
}

/// Tier *none*: this deployment boots with no initrd (built-in drivers reach
/// root directly). Always resolves to `None`, so every entry omits `initrd`.
#[derive(Debug, Default, Clone, Copy)]
pub struct NoInitrd;

impl InitrdProvider for NoInitrd {
    fn resolve(
        &mut self,
        _kernel: &Kernel,
        _modules_dir: &Path,
    ) -> Result<Option<InitrdArtifact>, Error> {
        Ok(None)
    }
}

/// The initrd tier `update` selects from config, dispatching to the matching
/// backend at runtime -- so `Manager` stays monomorphic over one provider type
/// with no `dyn`. Generic over the host generator `G` (production wires
/// [`crate::host_initrd::CommandGenerator`]; tests wire a fake).
pub enum InitrdBackend<G: Generator> {
    /// Tier *none*: boot without an initrd.
    None(NoInitrd),
    /// Tier *host*: generate via the configured command template.
    Host(HostInitrd<G>),
    /// Tier *thin*: a small Rust-built initrd. Placeholder only -- selecting it
    /// fails loudly rather than silently booting without the initrd it promised.
    /// The atomic slice consumer assembles its root with systemd-in-initrd in a
    /// prebuilt UKI (see `docs/DESIGN.md` sections 7 and 9), so a bespoke thin
    /// initrd is not currently pursued; this variant is kept as a seam.
    Thin,
}

impl<G: Generator> InitrdProvider for InitrdBackend<G> {
    fn resolve(
        &mut self,
        kernel: &Kernel,
        modules_dir: &Path,
    ) -> Result<Option<InitrdArtifact>, Error> {
        match self {
            InitrdBackend::None(p) => p.resolve(kernel, modules_dir),
            InitrdBackend::Host(p) => p.resolve(kernel, modules_dir),
            InitrdBackend::Thin => {
                Err(Error::Initrd("thin initrd tier is configured but not yet implemented".into()))
            }
        }
    }
}
