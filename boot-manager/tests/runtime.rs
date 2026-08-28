//! Serving the running kernel's modules at boot: `mount_running_modules` must
//! materialize from the cache and bind exactly once, stay free on re-runs, and
//! refuse to paper over a running kernel the cache has never heard of.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use boot_manager::kernel::Kernel;
use boot_manager::store::{KernelArtifacts, KernelCache};
use boot_manager::{mount_running_modules, running_kver, Error, MemoryMounter};

mod common;
use common::tempdir;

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
    let tmp = tempdir().unwrap();
    let mut cache = FakeCache::new(&tmp.path().join("cache"), &["7.1.5-stable"]);
    let mut mounter = MemoryMounter::default();
    let root = tmp.path().join("lib/modules");

    let report = mount_running_modules(&mut cache, &mut mounter, "7.1.5-stable", &root).unwrap();

    assert!(report.mounted);
    assert_eq!(report.target, root.join("7.1.5-stable"));
    assert!(cache.materialized.contains("7.1.5-stable"));
    assert!(mounter.ops.iter().any(|o| o.starts_with("bind ")), "{:?}", mounter.ops);
    assert!(mounter.mounts().contains(&root.join("7.1.5-stable")));
}

// Re-running must be free: the boot unit and the post-transaction path both
// call this, and the second one has nothing to do.
#[test]
fn an_existing_bind_is_left_alone() {
    let tmp = tempdir().unwrap();
    let mut cache = FakeCache::new(&tmp.path().join("cache"), &["7.1.5-stable"]);
    let mut mounter = MemoryMounter::default();
    let root = tmp.path().join("lib/modules");

    mount_running_modules(&mut cache, &mut mounter, "7.1.5-stable", &root).unwrap();
    let ops_after_first = mounter.ops.len();
    let again = mount_running_modules(&mut cache, &mut mounter, "7.1.5-stable", &root).unwrap();

    assert!(!again.mounted);
    assert_eq!(mounter.ops.len(), ops_after_first, "second pass must do nothing");
}

// A running kernel with no cached copy is a real fault: say so now rather
// than at the first hotplug that needs a driver.
#[test]
fn an_uncached_running_kernel_is_an_error() {
    let tmp = tempdir().unwrap();
    let mut cache = FakeCache::new(&tmp.path().join("cache"), &["7.1.5-stable"]);
    let mut mounter = MemoryMounter::default();
    let root = tmp.path().join("lib/modules");

    let err = mount_running_modules(&mut cache, &mut mounter, "9.9.9-ghost", &root);
    assert!(err.is_err());
    assert!(mounter.ops.is_empty(), "nothing should have been mounted");
}

#[test]
fn running_kver_trims_the_osrelease_newline() {
    let tmp = tempdir().unwrap();
    let f = tmp.path().join("osrelease");
    std::fs::write(&f, "7.1.5-stable\n").unwrap();
    assert_eq!(running_kver(&f).unwrap(), "7.1.5-stable");
}

#[test]
fn an_empty_osrelease_is_an_unknown_running_kernel() {
    let tmp = tempdir().unwrap();
    let f = tmp.path().join("osrelease");
    std::fs::write(&f, "\n").unwrap();
    assert!(matches!(running_kver(&f), Err(Error::RunningKernelUnknown)));
}
