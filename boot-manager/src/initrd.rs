//! Initrd seam.
//!
//! The initrd source varies per composition consumer (see `docs/DESIGN.md`
//! section 10), so it is a seam rather than a baked-in choice:
//!
//! - *prebuilt* -- sourced from the kernel slice (atomic; reproducible,
//!   optionally a per-kernel x per-target-hardware matrix);
//! - *host-generated* -- built on the system (FHS, package-based).
//!
//! boot-manager owns host generation: this trait is the single entrance point,
//! driven by the `update` pass, never a per-package generator step. dracut is
//! excluded permanently; the engine behind the host-gen backend is pluggable
//! and not yet chosen. Host-generated initrds are cached on writable `/var`
//! keyed by an inputs-hash, so resolving regenerates only on a cache miss. An
//! initrd is a *derived* artifact -- its durability follows module durability
//! -- so it needs no store of its own beyond that cache and the ESP copy.

use std::path::PathBuf;

use crate::kernel::Kernel;
use crate::Error;

/// A ready-to-place initrd: bytes with early microcode (`*-ucode.cpio`) already
/// prepended. [`crate::esp::EspWriter`] copies these bytes onto the ESP; it
/// never generates.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InitrdArtifact {
    /// Filesystem path to the assembled initrd.
    pub path: PathBuf,
    /// Hash of the inputs that produced it (kver, engine, config, microcode
    /// set). Lets `update` skip regeneration and the ESP detect an unchanged
    /// copy.
    pub key: String,
}

pub trait InitrdProvider {
    /// Resolve a ready-to-place initrd for this kernel.
    ///
    /// Prebuilt backends source it from the slice. The host-gen backend
    /// generates into the `/var` cache on a miss; takes `&mut self` because
    /// that write is a mutation. The kernel's `/lib/modules/<kver>` is assumed
    /// already referenced (mounted) by the caller before this runs.
    fn resolve(&mut self, kernel: &Kernel) -> Result<InitrdArtifact, Error>;
}
