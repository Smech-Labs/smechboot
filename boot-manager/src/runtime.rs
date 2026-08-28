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

    std::fs::create_dir_all(&target)
        .map_err(|e| Error::Store(format!("mkdir {}: {e}", target.display())))?;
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::kernel::Kernel;
    use crate::store::KernelArtifacts;
    use crate::var_cache::MemoryMounter;
    use std::collections::BTreeSet;

    /// Cache stub: records what was asked of it and hands back a fixed dir.
    struct FakeCache {
        modules: PathBuf,
        materialized: BTreeSet<String>,
        known: BTreeSet<String>,
    }

    impl FakeCache {
        fn new(modules: &Path, known: &[&str]) -> Self {
            FakeCache {
                modules: modules.to_path_buf(),
                materialized: BTreeSet::new(),
                known: known.iter().map(|s| s.to_string()).collect(),
            }
        }
    }

    impl KernelCache for FakeCache {
        fn list(&self) -> Result<Vec<Kernel>, Error> {
            Ok(Vec::new())
        }
        fn import(&mut self, _k: &Kernel, _from: &KernelArtifacts) -> Result<(), Error> {
            Ok(())
        }
        fn materialize(&mut self, kver: &str) -> Result<(), Error> {
            if !self.known.contains(kver) {
                return Err(Error::Store(format!("{kver} not cached")));
            }
            self.materialized.insert(kver.to_string());
            Ok(())
        }
        fn evict(&mut self, _kver: &str) -> Result<(), Error> {
            Ok(())
        }
        fn vmlinuz(&self, _kver: &str) -> Result<PathBuf, Error> {
            Ok(PathBuf::from("/dev/null"))
        }
        fn modules_dir(&self, kver: &str) -> Result<PathBuf, Error> {
            Ok(self.modules.join(kver))
        }
    }

    #[test]
    fn materializes_then_binds_the_running_kernel() {
        let tmp = tempdir();
        let mut cache = FakeCache::new(&tmp.join("cache"), &["7.1.5-stable"]);
        let mut mounter = MemoryMounter::default();
        let root = tmp.join("lib/modules");

        let report =
            mount_running_modules(&mut cache, &mut mounter, "7.1.5-stable", &root).unwrap();

        assert!(report.mounted);
        assert_eq!(report.target, root.join("7.1.5-stable"));
        assert!(cache.materialized.contains("7.1.5-stable"));
        assert!(mounter.ops.iter().any(|o| o.starts_with("bind ")), "{:?}", mounter.ops);
        assert!(mounter.mounts().contains(&root.join("7.1.5-stable")));
        cleanup(&tmp);
    }

    // Re-running must be free: the boot unit and the post-transaction path both
    // call this, and the second one has nothing to do.
    #[test]
    fn an_existing_bind_is_left_alone() {
        let tmp = tempdir();
        let mut cache = FakeCache::new(&tmp.join("cache"), &["7.1.5-stable"]);
        let mut mounter = MemoryMounter::default();
        let root = tmp.join("lib/modules");

        mount_running_modules(&mut cache, &mut mounter, "7.1.5-stable", &root).unwrap();
        let ops_after_first = mounter.ops.len();
        let again =
            mount_running_modules(&mut cache, &mut mounter, "7.1.5-stable", &root).unwrap();

        assert!(!again.mounted);
        assert_eq!(mounter.ops.len(), ops_after_first, "second pass must do nothing");
        cleanup(&tmp);
    }

    // A running kernel with no cached copy is a real fault: say so now rather
    // than at the first hotplug that needs a driver.
    #[test]
    fn an_uncached_running_kernel_is_an_error() {
        let tmp = tempdir();
        let mut cache = FakeCache::new(&tmp.join("cache"), &["7.1.5-stable"]);
        let mut mounter = MemoryMounter::default();
        let root = tmp.join("lib/modules");

        let err = mount_running_modules(&mut cache, &mut mounter, "9.9.9-ghost", &root);
        assert!(err.is_err());
        assert!(mounter.ops.is_empty(), "nothing should have been mounted");
        cleanup(&tmp);
    }

    #[test]
    fn running_kver_trims_the_osrelease_newline() {
        let tmp = tempdir();
        let f = tmp.join("osrelease");
        std::fs::write(&f, "7.1.5-stable\n").unwrap();
        assert_eq!(running_kver(&f).unwrap(), "7.1.5-stable");
        cleanup(&tmp);
    }

    #[test]
    fn an_empty_osrelease_is_an_unknown_running_kernel() {
        let tmp = tempdir();
        let f = tmp.join("osrelease");
        std::fs::write(&f, "\n").unwrap();
        assert!(matches!(running_kver(&f), Err(Error::RunningKernelUnknown)));
        cleanup(&tmp);
    }

    fn tempdir() -> PathBuf {
        let base = std::env::temp_dir().join(format!(
            "boot-manager-runtime-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        std::fs::create_dir_all(&base).unwrap();
        base
    }

    fn cleanup(p: &Path) {
        let _ = std::fs::remove_dir_all(p);
    }
}
