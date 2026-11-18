//! Concrete `KernelCache` over `<state>/kernels`, with the mount ops faked.

use std::fs;
use std::path::Path;

use boot_manager::store::KernelCache;
use boot_manager::{meta, Kernel, KernelArtifacts, MemoryMounter, VarKernelCache};
mod common;
use common::TempDir;

/// Fake `/usr`-side artifacts to copy from; the image bytes tag their kver so a
/// skipped re-copy is detectable.
fn artifacts(dir: &Path, kver: &str, with_devel: bool) -> KernelArtifacts {
    let image = dir.join(format!("{kver}.erofs"));
    fs::write(&image, format!("IMAGE:{kver}")).unwrap();
    let devel = with_devel.then(|| {
        let p = dir.join(format!("{kver}.devel.erofs"));
        fs::write(&p, "DEVEL").unwrap();
        p
    });
    KernelArtifacts { image, signature: None, devel }
}

fn setup() -> (TempDir, TempDir, VarKernelCache<MemoryMounter>) {
    let state = TempDir::new().unwrap();
    let usr = TempDir::new().unwrap();
    let cache = VarKernelCache::new(state.path(), MemoryMounter::default());
    (state, usr, cache)
}

#[test]
fn import_copies_bytes_and_meta_then_lists() {
    let (state, usr, mut cache) = setup();
    let k = Kernel::new("7.1.3-stable", "stable", 20260118);
    cache.import(&k, &artifacts(usr.path(), "7.1.3-stable", false)).unwrap();

    let image = state.path().join("kernels/7.1.3-stable/image.erofs");
    assert_eq!(fs::read_to_string(&image).unwrap(), "IMAGE:7.1.3-stable");

    let ks = cache.list().unwrap();
    assert_eq!(ks.len(), 1);
    assert_eq!(ks[0].kver, "7.1.3-stable");
    assert_eq!(ks[0].ktype, "stable");
    assert_eq!(ks[0].release, 20260118);
    assert!(!ks[0].booted_ok, "cache never sets booted_ok; the journal does");
}

#[test]
fn import_copies_optional_devel() {
    let (state, usr, mut cache) = setup();
    let k = Kernel::new("6.18.2-lts-6.18", "lts-6.18", 1);
    cache.import(&k, &artifacts(usr.path(), "6.18.2-lts-6.18", true)).unwrap();
    assert!(state.path().join("kernels/6.18.2-lts-6.18/devel.erofs").exists());
}

/// A devel image installed after its kernel was imported reaches the cache on
/// a later pass, which runs import again over the cached image.
#[test]
fn a_late_devel_import_leaves_the_cached_image_alone() {
    let (state, usr, mut cache) = setup();
    let k = Kernel::new("7.1.3-stable", "stable", 1);
    cache.import(&k, &artifacts(usr.path(), "7.1.3-stable", false)).unwrap();
    let image = state.path().join("kernels/7.1.3-stable/image.erofs");
    let mtime = fs::metadata(&image).unwrap().modified().unwrap();

    let arts = artifacts(usr.path(), "7.1.3-stable", true);
    fs::write(&arts.image, "DIFFERENT:7.1.3-st").unwrap();
    cache.import(&k, &arts).unwrap();
    cache.import(&k, &arts).unwrap();

    let devel = state.path().join("kernels/7.1.3-stable/devel.erofs");
    assert_eq!(fs::read_to_string(devel).unwrap(), "DEVEL");
    assert_eq!(fs::read_to_string(&image).unwrap(), "IMAGE:7.1.3-stable");
    assert_eq!(fs::metadata(&image).unwrap().modified().unwrap(), mtime);
}

#[test]
fn import_is_idempotent_and_never_reclobbers() {
    let (state, usr, mut cache) = setup();
    let k = Kernel::new("7.1.3-stable", "stable", 1);
    let arts = artifacts(usr.path(), "7.1.3-stable", false);
    cache.import(&k, &arts).unwrap();

    // A unique kver pins the bytes: a second import with changed source must not
    // overwrite the cached copy. Same size, so it cannot pass for a torn copy.
    fs::write(&arts.image, "DIFFERENT:7.1.3-st").unwrap();
    cache.import(&k, &arts).unwrap();
    let cached = fs::read_to_string(state.path().join("kernels/7.1.3-stable/image.erofs")).unwrap();
    assert_eq!(cached, "IMAGE:7.1.3-stable");
}

#[test]
fn materialize_mounts_image_then_overlay_and_is_idempotent() {
    let (_state, usr, mut cache) = setup();
    let k = Kernel::new("7.1.3-stable", "stable", 1);
    cache.import(&k, &artifacts(usr.path(), "7.1.3-stable", false)).unwrap();

    cache.materialize("7.1.3-stable").unwrap();
    let ops = &cache.mounter().ops;
    assert_eq!(ops.len(), 2, "one erofs mount + one overlay mount");
    assert!(ops[0].starts_with("erofs "));
    assert!(ops[0].contains("image.erofs") && ops[0].ends_with("/image"));
    assert!(ops[1].starts_with("overlay "));
    assert!(ops[1].contains("lower=") && ops[1].contains("/image/lib/modules/7.1.3-stable"));
    assert!(ops[1].contains("upper=") && ops[1].contains("work="));
    assert!(ops[1].ends_with("/modules"));

    // Already mounted -> no additional mount operations.
    cache.materialize("7.1.3-stable").unwrap();
    assert_eq!(cache.mounter().ops.len(), 2);
}

#[test]
fn materialize_without_import_errors() {
    let (_state, _usr, mut cache) = setup();
    assert!(cache.materialize("7.1.3-stable").is_err());
}

#[test]
fn evict_unmounts_overlay_before_image_and_removes_bytes() {
    let (state, usr, mut cache) = setup();
    let k = Kernel::new("7.1.3-stable", "stable", 1);
    cache.import(&k, &artifacts(usr.path(), "7.1.3-stable", false)).unwrap();
    cache.materialize("7.1.3-stable").unwrap();

    cache.evict("7.1.3-stable").unwrap();
    let umounts: Vec<&String> = cache.mounter().ops.iter().filter(|o| o.starts_with("umount")).collect();
    assert_eq!(umounts.len(), 2);
    assert!(umounts[0].ends_with("/modules"), "overlay must come down before the image it stacks on");
    assert!(umounts[1].ends_with("/image"));

    assert!(!state.path().join("kernels/7.1.3-stable").exists());
    assert!(cache.list().unwrap().is_empty());

    // Reaping an already-gone kernel is a no-op.
    cache.evict("7.1.3-stable").unwrap();
}

#[test]
fn vmlinuz_and_modules_dir_resolve_under_the_kver() {
    let (_state, _usr, cache) = setup();
    assert!(cache.vmlinuz("7.1.3-stable").unwrap().ends_with("kernels/7.1.3-stable/image/vmlinuz"));
    assert!(cache.modules_dir("7.1.3-stable").unwrap().ends_with("kernels/7.1.3-stable/modules"));
}

#[test]
fn list_skips_half_imported_entries() {
    let (state, usr, mut cache) = setup();
    cache.import(&Kernel::new("7.1.3-stable", "stable", 1), &artifacts(usr.path(), "7.1.3-stable", false)).unwrap();

    // Meta present but image absent (mid-import or mid-reap).
    let ghost = state.path().join("kernels/ghost");
    fs::create_dir_all(&ghost).unwrap();
    fs::write(ghost.join("meta"), meta::render("stable", 9)).unwrap();

    let ks = cache.list().unwrap();
    assert_eq!(ks.len(), 1);
    assert_eq!(ks[0].kver, "7.1.3-stable");
}

#[test]
fn missing_cache_dir_lists_empty() {
    let td = TempDir::new().unwrap();
    let cache = VarKernelCache::new(td.path().join("nonexistent"), MemoryMounter::default());
    assert!(cache.list().unwrap().is_empty());
}

#[test]
fn path_traversal_kvers_are_rejected() {
    let (_state, usr, mut cache) = setup();
    assert!(cache.import(&Kernel::new("../evil", "stable", 1), &artifacts(usr.path(), "evil", false)).is_err());
    assert!(cache.materialize("../evil").is_err());
    assert!(cache.evict("..").is_err());
    assert!(cache.vmlinuz("a/b").is_err());
    assert!(cache.modules_dir("").is_err());
}

fn overlay_setup() -> (TempDir, TempDir, VarKernelCache<MemoryMounter>) {
    let state = TempDir::new().unwrap();
    let usr = TempDir::new().unwrap();
    let mut mounter = MemoryMounter::default();
    mounter.on_overlay = true;
    let cache = VarKernelCache::new(state.path(), mounter);
    (state, usr, cache)
}

#[test]
fn a_cache_on_overlayfs_takes_its_upper_from_a_tmpfs() {
    let (state, usr, mut cache) = overlay_setup();
    let k = Kernel::new("7.2.6-stable", "stable", 1);
    cache.import(&k, &artifacts(usr.path(), "7.2.6-stable", false)).unwrap();

    cache.materialize("7.2.6-stable").unwrap();
    let ops = &cache.mounter().ops;
    assert_eq!(ops.len(), 3, "{ops:?}");
    assert!(ops[1].starts_with("tmpfs ") && ops[1].ends_with("/7.2.6-stable/volatile"), "{ops:?}");
    let kdir = state.path().join("kernels/7.2.6-stable");
    assert!(ops[2].contains(&format!("upper={}", kdir.join("volatile/upper").display())), "{ops:?}");
    assert!(ops[2].contains(&format!("work={}", kdir.join("volatile/work").display())), "{ops:?}");
    assert!(!kdir.join("upper").exists(), "no upper on the overlay itself");

    cache.materialize("7.2.6-stable").unwrap();
    assert_eq!(cache.mounter().ops.len(), 3, "the tmpfs is not mounted twice");
}

#[test]
fn evict_takes_the_tmpfs_down_between_the_overlay_and_the_image() {
    let (_state, usr, mut cache) = overlay_setup();
    let k = Kernel::new("7.2.6-stable", "stable", 1);
    cache.import(&k, &artifacts(usr.path(), "7.2.6-stable", false)).unwrap();
    cache.materialize("7.2.6-stable").unwrap();

    cache.evict("7.2.6-stable").unwrap();
    let umounts: Vec<&String> = cache.mounter().ops.iter().filter(|o| o.starts_with("umount")).collect();
    assert_eq!(umounts.len(), 3, "{umounts:?}");
    assert!(umounts[0].ends_with("/modules"));
    assert!(umounts[1].ends_with("/volatile"));
    assert!(umounts[2].ends_with("/image"));
}

#[test]
fn a_cache_on_disk_keeps_its_upper_on_disk() {
    let (state, usr, mut cache) = setup();
    let k = Kernel::new("7.2.6-stable", "stable", 1);
    cache.import(&k, &artifacts(usr.path(), "7.2.6-stable", false)).unwrap();
    cache.materialize("7.2.6-stable").unwrap();
    assert!(!cache.mounter().ops.iter().any(|o| o.starts_with("tmpfs")));
    assert!(state.path().join("kernels/7.2.6-stable/upper").is_dir());
}

#[test]
fn procfs_is_not_an_overlay() {
    use boot_manager::Mounter;
    assert!(boot_manager::SystemMounter::default().upper_supported(Path::new("/proc")).unwrap());
}

#[test]
fn materialize_links_kmoddir_to_the_overlay_and_repairs_it() {
    let state = TempDir::new().unwrap();
    let usr = TempDir::new().unwrap();
    let image = usr.path().join("img.erofs");
    fs::write(&image, b"erofs").unwrap();
    let mut cache = VarKernelCache::new(state.path(), MemoryMounter::default());
    cache
        .import(&Kernel::new("7.1.3-stable", "stable", 1), &KernelArtifacts { image, signature: None, devel: None })
        .unwrap();
    cache.materialize("7.1.3-stable").unwrap();

    let kmoddir = cache.kmoddir("7.1.3-stable").unwrap();
    let modules = cache.modules_dir("7.1.3-stable").unwrap();
    assert!(kmoddir.ends_with("lib/modules/7.1.3-stable"));
    assert_eq!(fs::canonicalize(&kmoddir).unwrap(), fs::canonicalize(&modules).unwrap());

    fs::remove_file(&kmoddir).unwrap();
    std::os::unix::fs::symlink("/nowhere", &kmoddir).unwrap();
    cache.materialize("7.1.3-stable").unwrap();
    assert_eq!(fs::canonicalize(&kmoddir).unwrap(), fs::canonicalize(&modules).unwrap(), "a wrong link is replaced");
}

/// A copy torn before copies were atomic (ENOSPC, power loss) is shorter than
/// its source; the next import redoes it rather than trusting it forever.
#[test]
fn import_redoes_a_torn_copy() {
    let (state, usr, mut cache) = setup();
    let k = Kernel::new("7.1.3-stable", "stable", 1);
    let arts = artifacts(usr.path(), "7.1.3-stable", false);
    let cached = state.path().join("kernels/7.1.3-stable/image.erofs");
    fs::create_dir_all(cached.parent().unwrap()).unwrap();
    fs::write(&cached, "IMAGE:7.1").unwrap();

    cache.import(&k, &arts).unwrap();

    assert_eq!(fs::read_to_string(&cached).unwrap(), "IMAGE:7.1.3-stable");
}

/// A source that cannot be read leaves neither a cached image nor a staging
/// temp behind.
#[test]
fn a_failed_import_copy_leaves_nothing_behind() {
    let (state, usr, mut cache) = setup();
    let k = Kernel::new("7.1.3-stable", "stable", 1);
    let mut arts = artifacts(usr.path(), "7.1.3-stable", false);
    arts.image = usr.path().join("absent.erofs");

    assert!(cache.import(&k, &arts).is_err());

    let kdir = state.path().join("kernels/7.1.3-stable");
    let left: Vec<_> = fs::read_dir(&kdir).map(|d| d.flatten().map(|e| e.file_name()).collect()).unwrap_or_default();
    assert!(left.is_empty(), "left behind: {left:?}");
}

fn upper(state: &Path, kver: &str) -> std::path::PathBuf {
    state.join("kernels").join(kver).join("upper")
}

#[test]
fn a_kernel_with_nothing_built_locally_has_no_fingerprint() {
    let (state, usr, mut cache) = setup();
    let k = Kernel::new("7.1.3-stable", "stable", 1);
    assert_eq!(cache.local_modules(&k.kver).unwrap(), None, "not even cached yet");
    cache.import(&k, &artifacts(usr.path(), &k.kver, false)).unwrap();
    cache.materialize(&k.kver).unwrap();
    assert!(upper(state.path(), &k.kver).is_dir());
    assert_eq!(cache.local_modules(&k.kver).unwrap(), None, "an empty upper is nothing built");
}

#[test]
fn the_fingerprint_follows_the_upper_by_content() {
    let (state, _usr, cache) = setup();
    let kver = "7.1.3-stable";
    let up = upper(state.path(), kver);
    let ko = up.join("updates/dkms/ixgbe.ko");
    fs::create_dir_all(ko.parent().unwrap()).unwrap();
    fs::write(&ko, "KO v1").unwrap();
    fs::write(up.join("modules.dep"), "updates/dkms/ixgbe.ko:\n").unwrap();

    let first = cache.local_modules(kver).unwrap().expect("a DKMS module is local");
    // depmod rewriting the same bytes is no change.
    fs::write(up.join("modules.dep"), "updates/dkms/ixgbe.ko:\n").unwrap();
    assert_eq!(cache.local_modules(kver).unwrap().as_ref(), Some(&first));

    fs::write(&ko, "KO v2").unwrap();
    let rebuilt = cache.local_modules(kver).unwrap().unwrap();
    assert_ne!(rebuilt, first, "a rebuilt module is a change");

    fs::rename(&ko, ko.with_file_name("ixgbe2.ko")).unwrap();
    assert_ne!(cache.local_modules(kver).unwrap().unwrap(), rebuilt, "so is a rename");

    std::os::unix::fs::symlink("ixgbe2.ko", ko.with_file_name("link.ko")).unwrap();
    let linked = cache.local_modules(kver).unwrap().unwrap();
    assert_ne!(linked, rebuilt);

    fs::remove_dir_all(&up).unwrap();
    assert_eq!(cache.local_modules(kver).unwrap(), None);
}

/// A live root keeps the upper on a tmpfs under `volatile/`; DKMS modules
/// built there count the same.
#[test]
fn a_volatile_upper_counts_too() {
    let (state, _usr, cache) = setup();
    let kver = "7.1.3-stable";
    let vol = state.path().join("kernels").join(kver).join("volatile/upper/extra");
    fs::create_dir_all(&vol).unwrap();
    fs::write(vol.join("m.ko"), "KO").unwrap();
    let on_tmpfs = cache.local_modules(kver).unwrap().expect("volatile upper is local");

    let disk = upper(state.path(), kver).join("extra");
    fs::create_dir_all(&disk).unwrap();
    fs::write(disk.join("m.ko"), "KO").unwrap();
    fs::remove_dir_all(state.path().join("kernels").join(kver).join("volatile")).unwrap();
    assert_ne!(cache.local_modules(kver).unwrap().unwrap(), on_tmpfs, "where it lives is part of it");
}

#[test]
fn local_modules_refuses_a_bad_kver() {
    let (_state, _usr, cache) = setup();
    assert!(cache.local_modules("../etc").is_err());
}

/// dkms's namespace leaves an empty `build/` mount point in each kernel's
/// upper even when it builds nothing; that must not cost an initrd rebuild.
#[test]
fn empty_directories_in_the_upper_are_nothing_built() {
    let (state, _usr, cache) = setup();
    let kver = "7.1.3-stable";
    let up = upper(state.path(), kver);
    fs::create_dir_all(up.join("build")).unwrap();
    fs::create_dir_all(up.join("updates/dkms")).unwrap();
    assert_eq!(cache.local_modules(kver).unwrap(), None);

    fs::write(up.join("updates/dkms/ixgbe.ko"), "KO").unwrap();
    let with_module = cache.local_modules(kver).unwrap().expect("a module below counts");
    fs::remove_dir(up.join("build")).unwrap();
    assert_eq!(cache.local_modules(kver).unwrap(), Some(with_module), "the empty build/ never counted");
}
