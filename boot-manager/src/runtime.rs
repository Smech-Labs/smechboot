//! Serving the running kernel's modules at boot.
//!
//! `update` materializes every kept kernel -- image mounted read-only, writable
//! overlay stacked over its `lib/modules/<kver>` -- but those mounts live in the
//! kernel's mount table, not on disk, so a reboot takes them with it. Without
//! something to re-establish them, `/lib/modules/<kver>` on a freshly booted
//! system is empty and every `modprobe`, every udev `MODALIAS` hotplug, and
//! every `request_module` from the kernel itself fails. That is why the urlinux
//! kernel package still ships a loose `/usr/lib/modules/<kver>` alongside the
//! contract's erofs -- a violation kept alive purely by this gap.
//!
//! [`mount_running_modules`] closes it: materialize the *running* kernel from
//! the cache, then bind the merged tree onto `/lib/modules/<kver>` where
//! everything looks for it. Idempotent, so re-running it is free, and it never
//! touches a kernel other than the one that is actually running -- the rest of
//! the keep-set is `update`'s business.

use std::path::{Path, PathBuf};

use crate::store::KernelCache;
use crate::var_cache::Mounter;
use crate::vlog;
use crate::Error;

/// Where the kernel and its userspace look for modules. Not `/usr/lib/modules`:
/// this is the path baked into modprobe and into the kernel's own
/// `request_module` call, and on a usrmerge system it resolves there anyway.
pub const MODULES_ROOT: &str = "/lib/modules";

/// Where the running `uname -r` is read from. Owned here, so the CLI and the
/// journal cannot drift apart on it.
pub const OSRELEASE: &str = "/proc/sys/kernel/osrelease";

/// Result of one pass, for the caller to log.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MountReport {
    pub kver: String,
    /// The `/lib/modules/<kver>` the tree is now served at.
    pub target: PathBuf,
    /// False when the bind was already in place and nothing was done.
    pub mounted: bool,
}

/// Materialize `kver` from the cache and bind its merged module tree at
/// `<modules_root>/<kver>`.
///
/// `modules_root` is [`MODULES_ROOT`] in production; tests pass a tmpdir.
/// Errors rather than silently doing nothing when the running kernel is not in
/// the cache: a system whose modules are missing should say so at boot, not
/// fail obscurely later at the first hotplug.
pub fn mount_running_modules<C, M>(
    cache: &mut C,
    mounter: &mut M,
    kver: &str,
    modules_root: &Path,
) -> Result<MountReport, Error>
where
    C: KernelCache,
    M: Mounter,
{
    let target = modules_root.join(kver);
    if mounter.is_mounted(&target)? {
        vlog!("{} is already a mount point", target.display());
        return Ok(MountReport { kver: kver.to_string(), target, mounted: false });
    }

    // Idempotent in the cache too: a no-op when update already did it this
    // boot, which is the common case for the post-transaction path.
    cache.materialize(kver)?;
    let source = cache.modules_dir(kver)?;

    crate::fsops::mkdir_p(&target).map_err(Error::Store)?;
    vlog!("bind {} -> {}", source.display(), target.display());
    mounter.bind(&source, &target)?;
    Ok(MountReport { kver: kver.to_string(), target, mounted: true })
}

/// The running `uname -r`, read from `/proc/sys/kernel/osrelease`.
pub fn running_kver(osrelease: &Path) -> Result<String, Error> {
    let raw = std::fs::read_to_string(osrelease)
        .map_err(|e| Error::Store(format!("read {}: {e}", osrelease.display())))?;
    let kver = raw.trim();
    if kver.is_empty() {
        return Err(Error::RunningKernelUnknown);
    }
    Ok(kver.to_string())
}
