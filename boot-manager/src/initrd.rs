//! Initrd seam.
//!
//! Whether a kernel needs an initrd at all -- and if so, who builds it -- varies
//! per composition consumer (see `docs/DESIGN.md` section 10), so it is a seam
//! rather than a baked-in choice. The `update` pass picks a backend per its
//! config; two tiers are supported:
//!
//! - *none* ([`NoInitrd`]) -- the kernel reaches root unaided (built-in storage
//!   and fs drivers, simple or cmdline-assembled root). The entry carries no
//!   `initrd` line. Fastest boot; the compose-fhs "no initrd whatsoever" case.
//! - *host* -- shell out to a generic generator (dracut, mkinitcpio, ...) for
//!   unknown hardware or complex root topologies.
//!
//! A *thin* tier is parsed but rejected at config time: the atomic slice root
//! is assembled by systemd-in-initrd in a prebuilt UKI (`docs/DESIGN.md` 7, 9).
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
    /// Hash of the inputs that produced it (kver and generator template). It
    /// names the cache file, so a generating backend detects its own hit by
    /// path; the ESP records it beside its copy and recopies when it changes.
    pub key: String,
    /// Built by this resolve rather than found in the cache. The key alone
    /// cannot tell a rebuild under unchanged inputs from the image the ESP
    /// already holds, so the ESP recopies a fresh artifact regardless.
    pub fresh: bool,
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

    /// Drop what this provider cached for every kernel version not in `keep`:
    /// the ones a pass reaped, and any a pass before this method existed left
    /// behind. Tier *none* caches nothing.
    fn retain(&mut self, _keep: &std::collections::BTreeSet<String>) -> Result<(), Error> {
        Ok(())
    }

    /// [`Self::resolve`], but build anew even on a cache hit: the generator's
    /// own tooling or config changed in a way the key does not see. The cached
    /// image is replaced only once the new one is built. A backend that
    /// generates nothing resolves as usual.
    fn regenerate(
        &mut self,
        kernel: &Kernel,
        modules_dir: &Path,
    ) -> Result<Option<InitrdArtifact>, Error> {
        self.resolve(kernel, modules_dir)
    }
}

/// Remove every `<dir>/<kver>` directory whose kver is not in `keep`. An entry
/// that is not a directory, or not named like a kernel version, is not ours
/// and is left alone; one that cannot be removed, or a `dir` that cannot be
/// read, is warned about and skipped, so a stuck entry never fails the pass
/// that reaped its kernel.
pub fn retain_kvers(dir: &Path, keep: &std::collections::BTreeSet<String>) -> Result<(), Error> {
    let entries = match crate::fsops::read_dir_or_empty(dir) {
        Ok(entries) => entries,
        Err(e) => {
            eprintln!("warning: cannot prune the cached initrds: {e}");
            return Ok(());
        }
    };
    for entry in entries {
        let Ok(kver) = entry.file_name().into_string() else { continue };
        let is_dir = std::fs::symlink_metadata(entry.path()).is_ok_and(|m| m.is_dir());
        if keep.contains(&kver) || !is_dir || crate::kernel::valid_kver(&kver).is_err() {
            continue;
        }
        match crate::fsops::remove_dir_idem(&entry.path()) {
            Ok(()) => crate::vlog!("{kver}: removed its cached initrds"),
            Err(e) => eprintln!("warning: cannot remove the cached initrds of {kver}: {e}"),
        }
    }
    Ok(())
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
        }
    }

    fn regenerate(
        &mut self,
        kernel: &Kernel,
        modules_dir: &Path,
    ) -> Result<Option<InitrdArtifact>, Error> {
        match self {
            InitrdBackend::None(p) => p.regenerate(kernel, modules_dir),
            InitrdBackend::Host(p) => p.regenerate(kernel, modules_dir),
        }
    }

    fn retain(&mut self, keep: &std::collections::BTreeSet<String>) -> Result<(), Error> {
        match self {
            InitrdBackend::None(p) => p.retain(keep),
            InitrdBackend::Host(p) => p.retain(keep),
        }
    }
}
