//! Kernel source and cache seams.
//!
//! `/usr` -- RPM packages (FHS) or signed erofs slices (atomic) -- is a
//! read-only SOURCE whose lifetime belongs to the package/slice upgrade
//! mechanism, not to boot-manager: an upgrade reaps `/usr`, taking the old
//! kernel's content with it. boot-manager never writes or deletes under `/usr`
//! and never calls the package manager. Instead it copies the artifacts of the
//! kernels it wants to keep OUT into its own durable cache, reaps THAT cache per
//! the keep-set, and serves both `/boot/efi` and runtime `/lib/modules/<kver>`
//! from the cache. The cache -- not `/usr` -- is the single system of record,
//! identical for FHS and atomic. This is the opposite of clr-boot-manager, which
//! leaves the only copy in `/usr` and `rm -rf`s it there.

use std::collections::BTreeMap;
use std::path::PathBuf;

use crate::kernel::Kernel;
use crate::Error;

/// Paths to one kernel's source images in `/usr/lib/kernels`, handed to the
/// cache to copy out. boot-manager never mutates anything under these paths. See
/// `docs/KERNEL-PACKAGE-CONTRACT.md`.
#[derive(Debug, Clone)]
pub struct KernelArtifacts {
    /// `<kver>.erofs` -- the image carrying vmlinuz, the complete (depmod'd)
    /// `/lib/modules/<kver>`, config, and System.map.
    pub image: PathBuf,
    /// `<kver>.erofs.sig` -- optional detached signature; discovered only, not
    /// yet copied or verified (see SECURITY.md).
    pub signature: Option<PathBuf>,
    /// `<kver>.devel.erofs` -- optional build tree for out-of-tree (DKMS) module
    /// builds; mounted at `/lib/modules/<kver>/build` on demand.
    pub devel: Option<PathBuf>,
}

/// Read-only discovery over `/usr/lib/kernels`. FHS and atomic differ only in how
/// the images get there; discovery is the same directory listing either way.
pub trait KernelSource {
    /// Kernels currently present in `/usr` and importable right now. Type and
    /// release come from each kernel's `<kver>.meta` sidecar.
    fn list(&self) -> Result<Vec<Kernel>, Error>;

    /// Vendor tip per type, as kver -- from the `default-<type>` symlink, never
    /// from version comparison.
    fn tips(&self) -> Result<BTreeMap<String, String>, Error>;

    /// Source image paths for a kver, or None if it is no longer in `/usr` (an
    /// upgrade already reaped it -- a cached copy may still exist).
    fn artifacts(&self, kver: &str) -> Result<Option<KernelArtifacts>, Error>;
}

/// boot-manager's own durable cache, under `/var/lib/boot-manager`. Holds the
/// copied-out kernel images; this is what the keep-set reaps, never `/usr`.
pub trait KernelCache {
    /// Kernels currently held in the cache. Durable: survives `/usr` being
    /// reaped and survives reboots.
    fn list(&self) -> Result<Vec<Kernel>, Error>;

    /// Bring a kernel's image (and optional devel image) into the cache.
    /// Idempotent -- a no-op when already cached, since a unique kver pins the
    /// bytes. Backends may hardlink/reflink on a same-filesystem XFS/btrfs and
    /// MUST fall back to a byte-copy otherwise (other filesystems, atomic's
    /// read-only erofs `/usr`, cross-filesystem imports).
    fn import(&mut self, kernel: &Kernel, from: &KernelArtifacts) -> Result<(), Error>;

    /// Make a cached kernel fully resident: mount its image read-only and
    /// assemble the writable overlay at `modules_dir`, so the kernel is bootable
    /// including custom/DKMS modules. The manager calls this for EVERY kept
    /// kernel -- listing a kernel in the menu promises it is fully bootable.
    /// Idempotent.
    fn materialize(&mut self, kver: &str) -> Result<(), Error>;

    /// Drop a kernel from the cache: unmount, tear down the overlay, remove the
    /// cached bytes. The reap. Idempotent.
    fn evict(&mut self, kver: &str) -> Result<(), Error>;

    /// Path to the cached `vmlinuz` (read out of the image), for `EspWriter` to
    /// copy onto FAT. Valid once the kernel is imported/materialized.
    fn vmlinuz(&self, kver: &str) -> Result<PathBuf, Error>;

    /// The overlay-merged `/lib/modules/<kver>` mount point, for runtime module
    /// loading and the host-generated `InitrdProvider`. Valid once materialized.
    fn modules_dir(&self, kver: &str) -> Result<PathBuf, Error>;

    /// The same tree, at a path that ends in `lib/modules/<kver>`, for an
    /// initrd generator's `{modules_dir}`. dracut refuses a `--kmoddir` shaped
    /// otherwise, and dracut-install places each module in the initrd at the
    /// part of its source path from `/lib/modules/` on. Valid once materialized.
    fn kmoddir(&self, kver: &str) -> Result<PathBuf, Error> {
        self.modules_dir(kver)
    }

    /// A fingerprint of what this machine added to the kernel's module tree
    /// (DKMS builds, a rerun `depmod`), or None when it added nothing. It
    /// changes whenever those files do, which is what tells an initrd built
    /// before a DKMS install from one built after.
    fn local_modules(&self, _kver: &str) -> Result<Option<String>, Error> {
        Ok(None)
    }
}
