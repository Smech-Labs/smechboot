//! Tier-3 host generation: template substitution, inputs-hash caching, stale
//! reaping, and the no-output guard, all with the generator command faked so no
//! real dracut/mkinitcpio is needed.

use std::path::Path;

use boot_manager::host_initrd::{Generator, HostInitrd, MemoryGenerator};
use boot_manager::initrd::InitrdProvider;
use boot_manager::{Error, Kernel};
mod common;
use common::TempDir;

fn template() -> Vec<String> {
    ["mkinitrd", "--kver", "{kver}", "--kmoddir", "{modules_dir}", "{output}"]
        .iter()
        .map(|s| s.to_string())
        .collect()
}

#[test]
fn generates_on_miss_with_placeholders_substituted() {
    let state = TempDir::new().unwrap();
    let modules = Path::new("/var/lib/boot-manager/kernels/7.1.3-stable/modules");
    let mut host = HostInitrd::new(state.path(), template(), MemoryGenerator::default());
    let k = Kernel::new("7.1.3-stable", "stable", 4);

    let art = host.resolve(&k, modules).unwrap().expect("host tier always produces an initrd");

    // The artifact lands under the cache, keyed by the inputs hash, and exists.
    assert!(art.path.exists());
    assert!(art.path.starts_with(state.path().join("initrds/7.1.3-stable")));
    assert!(art.path.ends_with(format!("{}.img", art.key)));

    // The generator saw exactly one fully-substituted argv -- no placeholders left.
    let calls = &host.generator().calls;
    assert_eq!(calls.len(), 1);
    let argv = &calls[0];
    assert_eq!(argv[0..3], ["mkinitrd", "--kver", "7.1.3-stable"]);
    assert_eq!(argv[4], modules.to_string_lossy());
    // {output} is a staging sibling that keeps the extension, published over
    // the cache path only once the generator succeeded.
    let staged = Path::new(&argv[5]);
    assert_eq!(staged.parent(), art.path.parent());
    assert!(argv[5].ends_with(".img") && staged != art.path, "{}", argv[5]);
    assert!(!staged.exists(), "the staging file was published, not left beside it");
    assert!(argv.iter().all(|a| !a.contains('{')), "no placeholder survived: {argv:?}");
}

#[test]
fn cache_hit_does_not_regenerate() {
    let state = TempDir::new().unwrap();
    let modules = Path::new("/x/modules");
    let mut host = HostInitrd::new(state.path(), template(), MemoryGenerator::default());
    let k = Kernel::new("7.1.3-stable", "stable", 4);

    let first = host.resolve(&k, modules).unwrap().unwrap();
    let second = host.resolve(&k, modules).unwrap().unwrap();

    assert_eq!((&first.path, &first.key), (&second.path, &second.key), "same inputs, same artifact");
    assert!(first.fresh && !second.fresh, "only the build is fresh, not the hit");
    assert_eq!(host.generator().calls.len(), 1, "the second resolve is a cache hit");
}

/// A generator updated in place leaves the key alone, so only an explicit
/// regenerate rebuilds -- over the same path, flagged fresh for the ESP.
#[test]
fn regenerate_rebuilds_a_cached_initrd_in_place() {
    let state = TempDir::new().unwrap();
    let modules = Path::new("/x/modules");
    let mut host = HostInitrd::new(state.path(), template(), MemoryGenerator::default());
    let k = Kernel::new("7.1.3-stable", "stable", 4);

    let cached = host.resolve(&k, modules).unwrap().unwrap();
    std::fs::write(&cached.path, b"OLD").unwrap();
    let rebuilt = host.regenerate(&k, modules).unwrap().unwrap();

    assert_eq!(host.generator().calls.len(), 2, "regenerate ignored the cache hit");
    assert_eq!((&rebuilt.path, &rebuilt.key), (&cached.path, &cached.key));
    assert!(rebuilt.fresh);
    assert_eq!(std::fs::read(&rebuilt.path).unwrap(), b"INITRD");
    let kdir = state.path().join("initrds/7.1.3-stable");
    assert_eq!(std::fs::read_dir(kdir).unwrap().count(), 1, "no staging file left behind");
}

/// A regenerate whose generator fails keeps the cached image: the next pass
/// still has a bootable initrd to place.
#[test]
fn a_failed_regenerate_keeps_the_cached_initrd() {
    let state = TempDir::new().unwrap();
    let k = Kernel::new("7.1.3-stable", "stable", 4);
    let cached =
        HostInitrd::new(state.path(), template(), MemoryGenerator::default()).resolve(&k, Path::new("/x")).unwrap().unwrap();

    let mut failing = HostInitrd::new(state.path(), template(), WritesThenFails::default());
    assert!(failing.regenerate(&k, Path::new("/x")).is_err());

    assert_eq!(std::fs::read(&cached.path).unwrap(), b"INITRD");
    let again = failing.resolve(&k, Path::new("/x")).unwrap().unwrap();
    assert_eq!(again.path, cached.path);
    assert_eq!(failing.generator().calls, 1, "the resolve after it is a cache hit");
}

#[test]
fn a_changed_template_regenerates_and_reaps_the_stale_image() {
    let state = TempDir::new().unwrap();
    let modules = Path::new("/x/modules");
    let k = Kernel::new("7.1.3-stable", "stable", 4);
    let kdir = state.path().join("initrds/7.1.3-stable");

    let old_key = {
        let mut host = HostInitrd::new(state.path(), template(), MemoryGenerator::default());
        host.resolve(&k, modules).unwrap().unwrap().key
    };

    // A different template hashes to a different key -> regenerate. The old image
    // is reaped so the kver's dir does not accumulate.
    let mut changed = template();
    changed.insert(1, "--force".to_string());
    let mut host = HostInitrd::new(state.path(), changed, MemoryGenerator::default());
    let new_art = host.resolve(&k, modules).unwrap().unwrap();

    assert_ne!(new_art.key, old_key);
    assert!(!kdir.join(format!("{old_key}.img")).exists(), "stale image must be reaped");
    let imgs: Vec<_> = std::fs::read_dir(&kdir).unwrap().map(|e| e.unwrap().file_name()).collect();
    assert_eq!(imgs.len(), 1, "exactly one current image remains: {imgs:?}");
}

/// A generator that runs but writes nothing -- models a template missing
/// `{output}`, so no initrd appears where boot-manager expects it.
#[derive(Default)]
struct SilentGenerator {
    ran: bool,
}
impl Generator for SilentGenerator {
    fn generate(&mut self, _argv: &[String], _output: &Path) -> Result<(), Error> {
        self.ran = true;
        Ok(())
    }
}

#[test]
fn missing_output_from_generator_is_an_error() {
    let state = TempDir::new().unwrap();
    let mut host = HostInitrd::new(state.path(), vec!["noop".to_string()], SilentGenerator::default());
    let k = Kernel::new("7.1.3-stable", "stable", 4);

    let err = host.resolve(&k, Path::new("/x/modules")).unwrap_err();
    assert!(matches!(err, Error::Initrd(_)), "expected an initrd error, got {err:?}");
    assert!(host.generator().ran, "the generator was still invoked");
}

#[test]
fn path_traversal_kvers_are_rejected() {
    let state = TempDir::new().unwrap();
    let mut host = HostInitrd::new(state.path(), template(), MemoryGenerator::default());
    for bad in ["../evil", "..", "a/b", ""] {
        let k = Kernel::new(bad, "stable", 1);
        assert!(host.resolve(&k, Path::new("/x")).is_err(), "{bad:?} must be rejected");
    }
    assert!(host.generator().calls.is_empty(), "a rejected kver never reaches the generator");
}

/// `{sysroot}` is `/` unless set -- the live system is its own root.
#[test]
fn sysroot_defaults_to_slash_and_is_substituted() {
    let template: Vec<String> = ["dracut", "--sysroot", "{sysroot}", "{output}"].iter().map(|s| s.to_string()).collect();
    let k = Kernel::new("7.1.3-stable", "stable", 4);

    let state = TempDir::new().unwrap();
    let mut live = HostInitrd::new(state.path(), template.clone(), MemoryGenerator::default());
    live.resolve(&k, Path::new("/m")).unwrap();
    assert_eq!(live.generator().calls[0][2], "/");

    let state = TempDir::new().unwrap();
    let mut offline =
        HostInitrd::new(state.path(), template, MemoryGenerator::default()).with_sysroot("/mnt/target");
    offline.resolve(&k, Path::new("/m")).unwrap();
    assert_eq!(offline.generator().calls[0][2], "/mnt/target");
}

/// The installer's pass and the installed system's first pass differ only in
/// where they are rooted. Keying on the substituted argv would make the booted
/// system throw away the initrd its installer built and regenerate it.
#[test]
fn the_cache_key_does_not_depend_on_the_sysroot() {
    let template: Vec<String> = ["dracut", "--sysroot", "{sysroot}", "{output}"].iter().map(|s| s.to_string()).collect();
    let k = Kernel::new("7.1.3-stable", "stable", 4);
    let state = TempDir::new().unwrap();

    let mut offline =
        HostInitrd::new(state.path(), template.clone(), MemoryGenerator::default()).with_sysroot("/mnt/target");
    let built = offline.resolve(&k, Path::new("/m")).unwrap().unwrap();

    let mut live = HostInitrd::new(state.path(), template, MemoryGenerator::default());
    let reused = live.resolve(&k, Path::new("/m")).unwrap().unwrap();
    assert_eq!((built.path, built.key), (reused.path, reused.key));
    assert!(!reused.fresh, "the ESP copy the installer placed stays put");
    assert!(live.generator().calls.is_empty(), "the live pass is a cache hit");
}

/// Writes its output, then fails -- a generator killed mid-run or one that
/// exits non-zero after a partial write.
#[derive(Default)]
struct WritesThenFails {
    calls: usize,
}

impl Generator for WritesThenFails {
    fn generate(&mut self, _argv: &[String], output: &Path) -> Result<(), Error> {
        self.calls += 1;
        std::fs::write(output, b"PARTIAL").unwrap();
        Err(Error::Initrd("generator failed".into()))
    }
}

/// The partial output must not become a cache hit: the next resolve generates
/// again rather than handing the ESP a torn initrd forever.
#[test]
fn a_failed_generation_is_not_cached() {
    let state = TempDir::new().unwrap();
    let mut host = HostInitrd::new(state.path(), template(), WritesThenFails::default());
    let k = Kernel::new("7.1.3-stable", "stable", 4);

    assert!(host.resolve(&k, Path::new("/x")).is_err());
    assert!(host.resolve(&k, Path::new("/x")).is_err());

    assert_eq!(host.generator().calls, 2, "the second resolve regenerated");
    let kdir = state.path().join("initrds/7.1.3-stable");
    let left: Vec<_> = std::fs::read_dir(&kdir).unwrap().flatten().map(|e| e.file_name()).collect();
    assert!(left.is_empty(), "left behind: {left:?}");
}

/// Something that is not a file in a kver's cache dir is not ours to remove,
/// and must not fail the pass either.
#[test]
fn a_stray_directory_in_the_cache_is_left_alone() {
    let state = TempDir::new().unwrap();
    let stray = state.path().join("initrds/7.1.3-stable/stray");
    std::fs::create_dir_all(&stray).unwrap();
    let mut host = HostInitrd::new(state.path(), template(), MemoryGenerator::default());

    host.resolve(&Kernel::new("7.1.3-stable", "stable", 4), Path::new("/x")).unwrap();

    assert!(stray.is_dir());
}

/// A generator failure names the substituted command, so an operator can rerun
/// it by hand.
#[test]
fn a_failing_generator_command_is_named_in_the_error() {
    use boot_manager::host_initrd::CommandGenerator;
    let spawn = CommandGenerator.generate(&["/nonexistent/gen".into(), "--kver".into(), "7.1.3".into()], Path::new("/x"));
    let err = spawn.unwrap_err().to_string();
    assert!(err.contains("/nonexistent/gen --kver 7.1.3"), "{err}");

    let fail = CommandGenerator.generate(&["false".into(), "7.1.3-stable".into()], Path::new("/x"));
    let err = fail.unwrap_err().to_string();
    assert!(err.contains("false 7.1.3-stable"), "{err}");
}

/// F1 of the 2026-11-01 boot-manager review: an unreadable cache root failed
/// the pass after its reap had already completed.
#[test]
fn an_unreadable_cache_root_does_not_fail_retain() {
    use std::os::unix::fs::PermissionsExt;
    let state = TempDir::new().unwrap();
    let initrds = state.path().join("initrds");
    std::fs::create_dir_all(initrds.join("7.0.9-stable")).unwrap();
    std::fs::set_permissions(&initrds, std::fs::Permissions::from_mode(0o000)).unwrap();
    // Root reads through mode 000, so there is no failure to provoke.
    let provoked = std::fs::read_dir(&initrds).is_err();
    let mut host = HostInitrd::new(state.path(), template(), MemoryGenerator::default());

    let got = host.retain(&["7.1.3-stable".to_string()].into());

    std::fs::set_permissions(&initrds, std::fs::Permissions::from_mode(0o755)).unwrap();
    if provoked {
        assert!(got.is_ok(), "{got:?}");
    }
}

/// An orphan that cannot be removed is skipped with a warning; its siblings
/// are still reaped and the pass goes on.
#[test]
fn an_orphan_that_cannot_be_removed_is_skipped() {
    use std::os::unix::fs::PermissionsExt;
    let state = TempDir::new().unwrap();
    let initrds = state.path().join("initrds");
    let stuck = initrds.join("7.0.8-stable/ucode");
    std::fs::create_dir_all(&stuck).unwrap();
    std::fs::write(stuck.join("u0.img"), b"x").unwrap();
    std::fs::create_dir_all(initrds.join("7.0.9-stable")).unwrap();
    std::fs::set_permissions(&stuck, std::fs::Permissions::from_mode(0o555)).unwrap();
    // Root writes through mode 0555, so there is no failure to provoke.
    let provoked = std::fs::write(stuck.join("probe"), b"").is_err();
    let mut host = HostInitrd::new(state.path(), template(), MemoryGenerator::default());

    let got = host.retain(&["7.1.3-stable".to_string()].into());
    let stuck_left = stuck.join("u0.img").exists();

    std::fs::set_permissions(&stuck, std::fs::Permissions::from_mode(0o755)).unwrap();
    assert!(got.is_ok(), "{got:?}");
    assert!(!initrds.join("7.0.9-stable").exists(), "the removable sibling is reaped");
    if provoked {
        assert!(stuck_left, "the stuck orphan stays");
    }
}

/// A machine without DKMS must not rebuild every initrd on upgrade: with no
/// local modules the key is the one the `(kver, template)` hash always gave.
#[test]
fn no_local_modules_keeps_the_key_it_always_had() {
    let state = TempDir::new().unwrap();
    let mut host = HostInitrd::new(state.path(), template(), MemoryGenerator::default());
    let art = host.resolve(&Kernel::new("7.1.3-stable", "stable", 4), Path::new("/x")).unwrap().unwrap();
    assert_eq!(art.key, "5bd8eacfbff796ae");
}

/// A DKMS install changes the kernel's local-modules fingerprint, and the
/// initrd built before it no longer matches: it is rebuilt with the new
/// module in it, and the stale image is reaped.
#[test]
fn locally_built_modules_change_the_key_and_rebuild() {
    let state = TempDir::new().unwrap();
    let modules = Path::new("/x/modules");
    let kdir = state.path().join("initrds/7.1.3-stable");
    let mut host = HostInitrd::new(state.path(), template(), MemoryGenerator::default());
    let plain = Kernel::new("7.1.3-stable", "stable", 4);
    let with = |fp: &str| Kernel { local_modules: Some(fp.to_string()), ..plain.clone() };

    let before = host.resolve(&plain, modules).unwrap().unwrap();
    let after = host.resolve(&with("aaaa"), modules).unwrap().unwrap();
    assert_ne!(after.key, before.key);
    assert!(after.fresh);
    assert!(!kdir.join(format!("{}.img", before.key)).exists(), "stale image must be reaped");

    let again = host.resolve(&with("aaaa"), modules).unwrap().unwrap();
    assert_eq!((again.key.as_str(), again.fresh), (after.key.as_str(), false));
    assert_ne!(host.resolve(&with("bbbb"), modules).unwrap().unwrap().key, after.key);
    assert_eq!(host.generator().calls.len(), 3);
}
