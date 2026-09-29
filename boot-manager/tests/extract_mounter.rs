//! The compose-time `Mounter`: materialize a kernel without privilege.
//!
//! These build a real erofs with `mkfs.erofs` and read it back with
//! `fsck.erofs`, because the whole point of the backend is that it works where
//! `mount -t erofs -o loop` does not -- a fake extractor would prove nothing
//! about that. Both tools ship in erofs-utils; the tests skip when they are
//! absent rather than failing on a machine that lacks them.

use std::fs;
use std::path::Path;
use std::process::Command;

use boot_manager::store::KernelCache;
use boot_manager::{ExtractMounter, Kernel, KernelArtifacts, Mounter, VarKernelCache};
mod common;
use common::TempDir;

const KVER: &str = "7.1.5-stable";
const VMLINUZ: &[u8] = b"\x7fELF-not-really-a-kernel";

fn have_erofs_tools() -> bool {
    ["mkfs.erofs", "fsck.erofs"]
        .iter()
        .all(|t| Command::new(t).arg("--help").output().is_ok())
}

/// A kernel erofs shaped like the real thing: `/vmlinuz` at the root plus a
/// module tree, so a test can tell "extracted only vmlinuz" from "unpacked
/// everything".
fn build_image(dir: &Path) -> std::path::PathBuf {
    let src = dir.join("src");
    let modules = src.join("lib/modules").join(KVER);
    fs::create_dir_all(&modules).unwrap();
    fs::write(src.join("vmlinuz"), VMLINUZ).unwrap();
    fs::write(modules.join("modules.dep"), b"# depmod output\n").unwrap();
    fs::write(modules.join("fake.ko"), vec![0u8; 4096]).unwrap();

    let image = dir.join(format!("{KVER}.erofs"));
    let out = Command::new("mkfs.erofs").arg(&image).arg(&src).output().unwrap();
    assert!(out.status.success(), "mkfs.erofs: {}", String::from_utf8_lossy(&out.stderr));
    image
}

#[test]
fn materialize_extracts_vmlinuz_without_mounting() {
    if !have_erofs_tools() {
        eprintln!("skip: erofs-utils not installed");
        return;
    }
    let usr = TempDir::new().unwrap();
    let state = TempDir::new().unwrap();
    let image = build_image(usr.path());

    let mut cache = VarKernelCache::new(state.path(), ExtractMounter::default());
    let k = Kernel::new(KVER, "stable", 20260801);
    cache
        .import(&k, &KernelArtifacts { image, signature: None, devel: None })
        .unwrap();
    cache.materialize(KVER).unwrap();

    let vmlinuz = cache.vmlinuz(KVER).unwrap();
    assert_eq!(fs::read(&vmlinuz).unwrap(), VMLINUZ, "the real kernel bytes, read out of the image");
}

/// The backend deliberately materializes less than a mount would: unpacking the
/// whole depmod'd module tree into the image being built would duplicate --
/// uncompressed -- the image.erofs sitting right beside it. `mount-modules`
/// establishes the real tree on first boot.
#[test]
fn materialize_does_not_unpack_the_module_tree() {
    if !have_erofs_tools() {
        eprintln!("skip: erofs-utils not installed");
        return;
    }
    let usr = TempDir::new().unwrap();
    let state = TempDir::new().unwrap();
    let image = build_image(usr.path());

    let mut cache = VarKernelCache::new(state.path(), ExtractMounter::default());
    cache
        .import(
            &Kernel::new(KVER, "stable", 20260801),
            &KernelArtifacts { image, signature: None, devel: None },
        )
        .unwrap();
    cache.materialize(KVER).unwrap();

    let image_mnt = state.path().join("kernels").join(KVER).join("image");
    assert!(!image_mnt.join("lib").exists(), "the module tree must not be unpacked into the image");
    let modules_dir = cache.modules_dir(KVER).unwrap();
    assert!(modules_dir.is_dir(), "the mount point still resolves to a real path");
    assert_eq!(
        fs::read_dir(&modules_dir).unwrap().count(),
        0,
        "and it is empty -- no overlay is assembled offline"
    );
}

/// A repeated compose pass must not re-extract. `is_mounted` is what the cache
/// consults to decide, so it has to report the extraction as already done.
#[test]
fn materialize_is_idempotent() {
    if !have_erofs_tools() {
        eprintln!("skip: erofs-utils not installed");
        return;
    }
    let usr = TempDir::new().unwrap();
    let state = TempDir::new().unwrap();
    let image = build_image(usr.path());

    let mut cache = VarKernelCache::new(state.path(), ExtractMounter::default());
    cache
        .import(
            &Kernel::new(KVER, "stable", 20260801),
            &KernelArtifacts { image, signature: None, devel: None },
        )
        .unwrap();
    cache.materialize(KVER).unwrap();

    // Mark the extracted copy, then re-run: an unconditional re-extract would
    // overwrite the marker.
    let vmlinuz = cache.vmlinuz(KVER).unwrap();
    fs::write(&vmlinuz, b"MARKER").unwrap();
    cache.materialize(KVER).unwrap();
    assert_eq!(fs::read(&vmlinuz).unwrap(), b"MARKER", "second materialize must be a no-op");
}

#[test]
fn is_mounted_is_false_before_extraction() {
    let dir = TempDir::new().unwrap();
    let m = ExtractMounter::default();
    assert!(!m.is_mounted(&dir.path().join("nothing-here")).unwrap());
    assert!(!m.is_mounted(dir.path()).unwrap(), "an empty dir holds no extracted kernel");
}

/// Serving modules needs a running system. Offline the request is a caller
/// mistake, and a silent success would leave an empty /lib/modules/<kver> that
/// only shows up as a boot failure.
#[test]
fn bind_refuses_offline() {
    let dir = TempDir::new().unwrap();
    let mut m = ExtractMounter::default();
    let err = m.bind(&dir.path().join("from"), &dir.path().join("to")).unwrap_err();
    assert!(err.to_string().contains("running system"), "unexpected error: {err}");
}

#[test]
fn a_missing_extractor_is_an_error_not_a_silent_skip() {
    let dir = TempDir::new().unwrap();
    let mut m = ExtractMounter::default().with_extractor("definitely-not-a-real-extractor");
    assert!(m.mount_erofs(&dir.path().join("x.erofs"), &dir.path().join("mnt")).is_err());
}

fn imported_cache(state: &Path, image: std::path::PathBuf, m: ExtractMounter) -> VarKernelCache<ExtractMounter> {
    let mut cache = VarKernelCache::new(state, m);
    cache
        .import(&Kernel::new(KVER, "stable", 20260801), &KernelArtifacts { image, signature: None, devel: None })
        .unwrap();
    cache
}

/// An initrd tier that reads modules gets the real tree offline -- the case of
/// an install onto hardware whose storage driver is a module.
#[test]
fn with_modules_extracts_the_module_tree_into_modules_dir() {
    if !have_erofs_tools() {
        eprintln!("skip: erofs-utils not installed");
        return;
    }
    let usr = TempDir::new().unwrap();
    let state = TempDir::new().unwrap();
    let image = build_image(usr.path());

    let mut cache = imported_cache(state.path(), image, ExtractMounter::default().with_modules());
    cache.materialize(KVER).unwrap();

    let modules_dir = cache.modules_dir(KVER).unwrap();
    assert_eq!(fs::read(modules_dir.join("modules.dep")).unwrap(), b"# depmod output\n");
    assert_eq!(fs::read(modules_dir.join("fake.ko")).unwrap().len(), 4096);
    assert_eq!(fs::read(cache.vmlinuz(KVER).unwrap()).unwrap(), VMLINUZ);
    let image_mnt = state.path().join("kernels").join(KVER).join("image");
    assert!(!image_mnt.join("lib").exists(), "the tree lands only where modules_dir points");
}

/// The extraction stands in for a mount, so it goes when the backend does:
/// left behind, it would duplicate the image uncompressed and sit under the
/// first boot's real overlay.
#[test]
fn with_modules_removes_the_tree_on_drop_and_keeps_the_mount_point() {
    if !have_erofs_tools() {
        eprintln!("skip: erofs-utils not installed");
        return;
    }
    let usr = TempDir::new().unwrap();
    let state = TempDir::new().unwrap();
    let image = build_image(usr.path());

    let mut cache = imported_cache(state.path(), image.clone(), ExtractMounter::default().with_modules());
    cache.materialize(KVER).unwrap();
    let modules_dir = cache.modules_dir(KVER).unwrap();
    drop(cache);

    assert!(modules_dir.is_dir());
    assert_eq!(fs::read_dir(&modules_dir).unwrap().count(), 0);
    let vmlinuz = state.path().join("kernels").join(KVER).join("image/vmlinuz");
    assert!(vmlinuz.exists(), "vmlinuz is the cache's own copy and stays");

    // A second pass redoes the extraction rather than trusting the empty dir.
    let mut cache = imported_cache(state.path(), image, ExtractMounter::default().with_modules());
    cache.materialize(KVER).unwrap();
    assert!(cache.modules_dir(KVER).unwrap().join("modules.dep").exists());
}

#[test]
fn with_modules_without_an_extracted_image_is_an_error() {
    let dir = TempDir::new().unwrap();
    let mut m = ExtractMounter::default().with_modules();
    let lower = dir.path().join("image/lib/modules").join(KVER);
    let err = m.mount_overlay(&lower, &dir.path().join("u"), &dir.path().join("w"), &dir.path().join("m")).unwrap_err();
    assert!(err.to_string().contains("no image was extracted"), "{err}");
}

/// dracut refuses a `--kmoddir` whose basename is not the kver or whose parent
/// is not `.../lib/modules/`, and dracut-install places each module at the
/// part of its path from the first `/lib/modules/` on -- without resolving
/// symlinks. So the generator's path must be shaped that way as a string, and
/// still reach the extracted tree.
#[test]
fn kmoddir_is_shaped_for_dracut_and_reaches_the_tree() {
    if !have_erofs_tools() {
        eprintln!("skip: erofs-utils not installed");
        return;
    }
    let usr = TempDir::new().unwrap();
    let state = TempDir::new().unwrap();
    let image = build_image(usr.path());

    let mut cache = imported_cache(state.path(), image, ExtractMounter::default().with_modules());
    cache.materialize(KVER).unwrap();

    let kmoddir = cache.kmoddir(KVER).unwrap();
    assert!(kmoddir.ends_with(format!("lib/modules/{KVER}")), "{}", kmoddir.display());
    let s = kmoddir.to_string_lossy();
    let at = s.find("/lib/modules/").unwrap();
    assert_eq!(&s[at..], format!("/lib/modules/{KVER}"), "an earlier /lib/modules/ would misplace modules");
    assert_eq!(fs::read(kmoddir.join("modules.dep")).unwrap(), b"# depmod output\n");
    assert!(
        fs::read_link(&kmoddir).unwrap().is_relative(),
        "relative, so it resolves under a sysroot and on the booted system alike"
    );
}

/// An extractor that writes part of vmlinuz and then fails must leave nothing
/// the next pass would take as extracted: is_mounted trusts a vmlinuz that
/// exists.
#[test]
fn a_failed_extraction_leaves_no_vmlinuz() {
    use std::os::unix::fs::PermissionsExt;
    let dir = TempDir::new().unwrap();
    let stub = dir.path().join("fsck.erofs");
    fs::write(
        &stub,
        "#!/bin/sh\nfor a in \"$@\"; do case $a in --extract=*) out=${a#--extract=};; esac; done\n\
         printf PART > \"$out\"\nexit 1\n",
    )
    .unwrap();
    fs::set_permissions(&stub, fs::Permissions::from_mode(0o755)).unwrap();
    let target = dir.path().join("image");

    let mut m = ExtractMounter::default().with_extractor(&stub);
    let err = m.mount_erofs(Path::new("/nonexistent.erofs"), &target).unwrap_err().to_string();
    // The error names the whole command, not just the program.
    assert!(err.contains("--path=/vmlinuz") && err.contains("/nonexistent.erofs"), "{err}");

    assert!(!m.is_mounted(&target).unwrap());
    let left: Vec<_> = fs::read_dir(&target).unwrap().flatten().map(|e| e.file_name()).collect();
    assert!(left.is_empty(), "left behind: {left:?}");
}
