//! The live `Mounter` fallback: a kept kernel whose image the running kernel
//! cannot mount still reaches the menu.
//!
//! The extraction half runs the real `fsck.erofs` against a real `mkfs.erofs`
//! image, as `extract_mounter.rs` does. The primary is a fake, because the case
//! under test is a mount the kernel refuses.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use boot_manager::store::KernelCache;
use boot_manager::{
    Error, ExtractMounter, FallbackMounter, InitrdTier, Kernel, KernelArtifacts, MemoryMounter, Mounter,
    MounterBackend, VarKernelCache,
};
mod common;
use common::TempDir;

const KVER: &str = "7.2.5-stable";
const VMLINUZ: &[u8] = b"\x7fELF-not-really-a-kernel";

fn have_erofs_tools() -> bool {
    ["mkfs.erofs", "fsck.erofs"]
        .iter()
        .all(|t| Command::new(t).arg("--help").output().is_ok())
}

fn build_image(dir: &Path) -> PathBuf {
    let src = dir.join("src");
    let modules = src.join("lib/modules").join(KVER);
    fs::create_dir_all(&modules).unwrap();
    fs::write(src.join("vmlinuz"), VMLINUZ).unwrap();
    fs::write(modules.join("modules.dep"), b"# depmod output\n").unwrap();

    let image = dir.join(format!("{KVER}.erofs"));
    let out = Command::new("mkfs.erofs").arg(&image).arg(&src).output().unwrap();
    assert!(out.status.success(), "mkfs.erofs: {}", String::from_utf8_lossy(&out.stderr));
    image
}

/// A primary whose erofs mounts all fail, the way `mount` does on a kernel built
/// without the compressor the image was packed with.
#[derive(Debug, Default)]
struct RefusingMounter {
    attempts: usize,
    ops: Vec<String>,
}

impl Mounter for RefusingMounter {
    fn mount_erofs(&mut self, _image: &Path, _target: &Path) -> Result<(), Error> {
        self.attempts += 1;
        Err(Error::Store("mount refused: algorithm 3 isn't enabled on this kernel".into()))
    }
    fn mount_overlay(&mut self, _lower: &Path, _upper: &Path, _work: &Path, target: &Path) -> Result<(), Error> {
        self.ops.push(format!("overlay -> {}", target.display()));
        Ok(())
    }
    fn bind(&mut self, source: &Path, target: &Path) -> Result<(), Error> {
        self.ops.push(format!("bind {} -> {}", source.display(), target.display()));
        Ok(())
    }
    fn unmount(&mut self, target: &Path) -> Result<(), Error> {
        self.ops.push(format!("umount {}", target.display()));
        Ok(())
    }
    fn is_mounted(&self, _target: &Path) -> Result<bool, Error> {
        Ok(false)
    }
}

fn imported<M: Mounter>(state: &Path, image: PathBuf, mounter: M) -> VarKernelCache<M> {
    let mut cache = VarKernelCache::new(state, mounter);
    cache
        .import(
            &Kernel::new(KVER, "stable", 20260912),
            &KernelArtifacts { image, signature: None, devel: None },
        )
        .unwrap();
    cache
}

#[test]
fn a_refused_mount_reads_vmlinuz_out_and_stacks_no_overlay() {
    if !have_erofs_tools() {
        eprintln!("skip: erofs-utils not installed");
        return;
    }
    let usr = TempDir::new().unwrap();
    let state = TempDir::new().unwrap();
    let image = build_image(usr.path());
    let fallback = FallbackMounter::new(RefusingMounter::default(), ExtractMounter::default());
    let mut cache = imported(state.path(), image, fallback);

    cache.materialize(KVER).unwrap();

    assert_eq!(fs::read(cache.vmlinuz(KVER).unwrap()).unwrap(), VMLINUZ);
    let modules_dir = cache.modules_dir(KVER).unwrap();
    assert_eq!(fs::read_dir(&modules_dir).unwrap().count(), 0, "no module tree was read out");
    assert!(
        cache.mounter().primary().ops.is_empty(),
        "an overlay over an image that was never mounted must not reach the primary: {:?}",
        cache.mounter().primary().ops
    );
    assert_eq!(cache.extracted_kvers(), vec![KVER.to_string()]);

    cache.evict(KVER).unwrap();
    assert!(cache.mounter().primary().ops.is_empty(), "nothing was mounted, so nothing is unmounted");
    assert!(!state.path().join("kernels").join(KVER).exists());
}

/// The fallback is a bridge, not a state: once the running kernel can read the
/// image, the next pass has to mount it for real.
#[test]
fn every_pass_retries_the_real_mount() {
    if !have_erofs_tools() {
        eprintln!("skip: erofs-utils not installed");
        return;
    }
    let usr = TempDir::new().unwrap();
    let state = TempDir::new().unwrap();
    let image = build_image(usr.path());
    let fallback = FallbackMounter::new(RefusingMounter::default(), ExtractMounter::default());
    let mut cache = imported(state.path(), image, fallback);

    cache.materialize(KVER).unwrap();
    cache.materialize(KVER).unwrap();

    assert_eq!(cache.mounter().primary().attempts, 2);
}

#[test]
fn a_successful_mount_never_reaches_the_extractor() {
    let usr = TempDir::new().unwrap();
    let state = TempDir::new().unwrap();
    let image = usr.path().join(format!("{KVER}.erofs"));
    fs::write(&image, b"not read by a mounter that succeeds").unwrap();
    let fallback = FallbackMounter::new(
        MemoryMounter::default(),
        ExtractMounter::default().with_extractor("definitely-not-a-real-extractor"),
    );
    let mut cache = imported(state.path(), image, fallback);

    cache.materialize(KVER).unwrap();

    let ops = &cache.mounter().primary().ops;
    assert_eq!(ops.len(), 2, "{ops:?}");
    assert!(ops[0].starts_with("erofs "), "{ops:?}");
    assert!(ops[1].starts_with("overlay "), "{ops:?}");
    assert!(cache.extracted_kvers().is_empty());
}

#[test]
fn a_failed_extraction_reports_both_failures() {
    let usr = TempDir::new().unwrap();
    let state = TempDir::new().unwrap();
    let image = usr.path().join(format!("{KVER}.erofs"));
    fs::write(&image, b"never read").unwrap();
    let fallback = FallbackMounter::new(
        RefusingMounter::default(),
        ExtractMounter::default().with_extractor("definitely-not-a-real-extractor"),
    );
    let mut cache = imported(state.path(), image, fallback);

    let err = cache.materialize(KVER).unwrap_err().to_string();

    assert!(err.contains("algorithm 3 isn't enabled"), "the mount failure is kept: {err}");
    assert!(err.contains("definitely-not-a-real-extractor"), "and so is the extractor's: {err}");
    assert!(cache.extracted_kvers().is_empty());
}

#[test]
fn the_live_backend_falls_back_only_when_the_initrd_reads_no_modules() {
    assert!(matches!(MounterBackend::live(InitrdTier::None), MounterBackend::Fallback(_)));
    assert!(matches!(MounterBackend::live(InitrdTier::Host), MounterBackend::System(_)));
    assert!(matches!(MounterBackend::live(InitrdTier::Thin), MounterBackend::System(_)));
}

/// Offline never mounts, whatever the tier; the tier only decides whether the
/// module tree is read out as well.
#[test]
fn the_offline_backend_always_extracts() {
    assert!(matches!(MounterBackend::offline(InitrdTier::None), MounterBackend::Extract(_)));
    assert!(matches!(MounterBackend::offline(InitrdTier::Host), MounterBackend::Extract(_)));
}

/// The enum forwards to the backend it holds: the offline one refuses a bind
/// and a tmpfs, has nothing to unmount, and accepts an upper anywhere.
#[test]
fn the_backend_enum_forwards_to_its_backend() {
    use boot_manager::Mounter;
    let dir = TempDir::new().unwrap();
    let mut b = MounterBackend::offline(InitrdTier::None);
    assert!(b.bind(dir.path(), dir.path()).unwrap_err().to_string().contains("cannot bind"));
    assert!(b.mount_tmpfs(dir.path()).is_err());
    b.unmount(dir.path()).unwrap();
    assert!(b.upper_supported(dir.path()).unwrap());
    assert!(!b.is_mounted(dir.path()).unwrap());
    assert!(b.fallbacks().is_empty());
}
