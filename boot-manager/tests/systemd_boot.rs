//! systemd-boot adapter: file-level behavior on a temp `$BOOT`, plus a full
//! `Manager` pass driving it so you can watch the menu roll with the keep-set.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use boot_manager::esp::{DefaultEntry, EspWriter};
use boot_manager::initrd::{InitrdArtifact, InitrdProvider};
use boot_manager::journal::BootJournal;
use boot_manager::kernel::Kernel;
use boot_manager::policy::RetentionConfig;
use boot_manager::store::{KernelArtifacts, KernelCache, KernelSource};
use boot_manager::systemd_boot::{
    release_name, statvfs_free, EntryDefault, MemoryEntryDefault, SystemdBootConfig, SystemdBootEsp,
};
use boot_manager::{Error, Manager};

mod common;
use common::tempdir;

fn write(path: &Path, bytes: &[u8]) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, bytes).unwrap();
}

fn cfg(boot: &Path) -> SystemdBootConfig {
    SystemdBootConfig {
        boot_root: boot.to_path_buf(),
        entry_token: "abcd".to_string(),
        cmdline: "root=LABEL=root ro".to_string(),
        timeout: 5,
        logo_text: true,
        tries: 0,
        name: None,
    }
}

/// Same, with systemd-boot boot counting on.
fn counting_cfg(boot: &Path) -> SystemdBootConfig {
    SystemdBootConfig { tries: 3, ..cfg(boot) }
}

fn entry_names(boot: &Path) -> Vec<String> {
    let mut v: Vec<String> = fs::read_dir(boot.join("loader/entries"))
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    v.sort();
    v
}

fn staged_kernel(cache: &Path, kver: &str) -> PathBuf {
    let vmlinuz = cache.join(kver).join("vmlinuz");
    write(&vmlinuz, b"VMLINUZ");
    vmlinuz
}

#[test]
fn ensure_writes_entry_images_and_loader_conf_idempotently() {
    let boot = tempdir().unwrap();
    let cache = tempdir().unwrap();
    let initrd_src = tempdir().unwrap();

    let k = Kernel::new("6.18.2-stable", "stable", 2);
    let vmlinuz = cache.path().join("6.18.2-stable/vmlinuz");
    write(&vmlinuz, b"VMLINUZ");
    let initrd = InitrdArtifact {
        path: initrd_src.path().join("6.18.2-stable.img"),
        key: "hash".to_string(),
        fresh: false,
    };
    write(&initrd.path, b"INITRD");

    let mut esp = SystemdBootEsp::new(cfg(boot.path()), MemoryEntryDefault::default());
    esp.ensure(&k, &vmlinuz, Some(&initrd)).unwrap();

    let entry = boot.path().join("loader/entries/abcd-6.18.2-stable.conf");
    let body = fs::read_to_string(&entry).unwrap();
    assert!(body.contains("linux      /abcd/6.18.2-stable/linux"), "{body}");
    assert!(body.contains("initrd     /abcd/6.18.2-stable/initrd"), "{body}");
    assert!(body.contains("sort-key   stable"), "{body}");
    assert!(body.contains("options    root=LABEL=root ro"), "{body}");

    // Images copied out of the cache / from the resolved artifact.
    assert_eq!(fs::read(boot.path().join("abcd/6.18.2-stable/linux")).unwrap(), b"VMLINUZ");
    assert_eq!(fs::read(boot.path().join("abcd/6.18.2-stable/initrd")).unwrap(), b"INITRD");

    // `default @saved` boots the last-booted entry wherever no default is saved.
    assert_eq!(
        fs::read_to_string(boot.path().join("loader/loader.conf")).unwrap(),
        "default @saved\ntimeout 5\nlogo-text yes\n"
    );

    // Second pass is a no-op (no panic, files unchanged).
    esp.ensure(&k, &vmlinuz, Some(&initrd)).unwrap();
    assert_eq!(fs::read_to_string(&entry).unwrap(), body);
}

#[test]
fn ensure_omits_initrd_when_none_and_clears_stale_copy() {
    let boot = tempdir().unwrap();
    let cache = tempdir().unwrap();

    let k = Kernel::new("6.18.2-stable", "stable", 2);
    let vmlinuz = cache.path().join("6.18.2-stable/vmlinuz");
    write(&vmlinuz, b"VMLINUZ");

    let mut esp = SystemdBootEsp::new(cfg(boot.path()), MemoryEntryDefault::default());
    esp.ensure(&k, &vmlinuz, None).unwrap();

    // Tier 1: entry has vmlinuz but no initrd line, and no initrd file is placed.
    let entry = boot.path().join("loader/entries/abcd-6.18.2-stable.conf");
    let body = fs::read_to_string(&entry).unwrap();
    assert!(body.contains("linux      /abcd/6.18.2-stable/linux"), "{body}");
    assert!(!body.contains("initrd"), "no-initrd entry must carry no initrd line: {body}");
    assert!(!boot.path().join("abcd/6.18.2-stable/initrd").exists());

    // A later pass that supplies an initrd adds it; dropping it again clears the
    // stale copy so the entry never points at a dead file.
    let initrd = InitrdArtifact { path: cache.path().join("i.img"), key: "h".into(), fresh: false };
    write(&initrd.path, b"INITRD");
    esp.ensure(&k, &vmlinuz, Some(&initrd)).unwrap();
    assert!(boot.path().join("abcd/6.18.2-stable/initrd").exists());
    assert!(fs::read_to_string(&entry).unwrap().contains("initrd     /abcd/6.18.2-stable/initrd"));

    esp.ensure(&k, &vmlinuz, None).unwrap();
    assert!(!boot.path().join("abcd/6.18.2-stable/initrd").exists());
    assert!(!fs::read_to_string(&entry).unwrap().contains("initrd"));
}

#[test]
fn remove_retires_entry_and_images() {
    let boot = tempdir().unwrap();
    let cache = tempdir().unwrap();
    let initrd_src = tempdir().unwrap();

    let k = Kernel::new("6.18.2-stable", "stable", 2);
    let vmlinuz = cache.path().join("6.18.2-stable/vmlinuz");
    write(&vmlinuz, b"VMLINUZ");
    let initrd = InitrdArtifact { path: initrd_src.path().join("i.img"), key: "h".into(), fresh: false };
    write(&initrd.path, b"INITRD");

    let mut esp = SystemdBootEsp::new(cfg(boot.path()), MemoryEntryDefault::default());
    esp.ensure(&k, &vmlinuz, Some(&initrd)).unwrap();
    assert!(boot.path().join("abcd/6.18.2-stable/linux").exists());

    esp.remove(&k).unwrap();
    assert!(!boot.path().join("loader/entries/abcd-6.18.2-stable.conf").exists());
    assert!(!boot.path().join("abcd/6.18.2-stable").exists());
    // Idempotent: removing again is fine.
    esp.remove(&k).unwrap();
}

#[test]
fn default_roundtrips_and_reports_foreign_entries() {
    let boot = tempdir().unwrap();

    let mut esp = SystemdBootEsp::new(cfg(boot.path()), MemoryEntryDefault::default());
    let k = Kernel::new("6.18.2-mainline-debug", "mainline-debug", 2); // dashed kver
    esp.set_default(&k).unwrap();
    assert_eq!(esp.default_entry().unwrap(), DefaultEntry::Ours("6.18.2-mainline-debug".into()));

    // A default outside our token is reported as foreign, never as unset: the
    // manager must not mistake it for a default it may seed.
    let foreign = SystemdBootEsp::new(
        cfg(boot.path()),
        MemoryEntryDefault { current: Some("other-9.9.9-stable.conf".to_string()), oneshot: None },
    );
    assert_eq!(
        foreign.default_entry().unwrap(),
        DefaultEntry::Foreign("other-9.9.9-stable.conf".into())
    );
    let unset = SystemdBootEsp::new(cfg(boot.path()), MemoryEntryDefault::default());
    assert_eq!(unset.default_entry().unwrap(), DefaultEntry::Unset);
}

// --- end-to-end: Manager rolls the menu over the real adapter ---------------

/// Read-only `/usr`: vmlinuz files live under `<usr>/<kver>/vmlinuz`.
struct FakeSource {
    kernels: Vec<Kernel>,
    tips: BTreeMap<String, String>,
    usr: PathBuf,
}
impl KernelSource for FakeSource {
    fn list(&self) -> Result<Vec<Kernel>, Error> {
        Ok(self.kernels.clone())
    }
    fn tips(&self) -> Result<BTreeMap<String, String>, Error> {
        Ok(self.tips.clone())
    }
    fn artifacts(&self, kver: &str) -> Result<Option<KernelArtifacts>, Error> {
        if self.kernels.iter().any(|k| k.kver == kver) {
            Ok(Some(KernelArtifacts {
                image: self.usr.join(format!("{kver}.erofs")),
                signature: None,
                devel: None,
            }))
        } else {
            Ok(None)
        }
    }
}

/// Durable cache backed by real files. import copies the image; materialize
/// "extracts" vmlinuz from it (here the image content stands in for vmlinuz).
struct FakeCache {
    root: PathBuf,
    held: BTreeMap<String, Kernel>,
}
impl KernelCache for FakeCache {
    fn list(&self) -> Result<Vec<Kernel>, Error> {
        Ok(self.held.values().cloned().collect())
    }
    fn import(&mut self, kernel: &Kernel, from: &KernelArtifacts) -> Result<(), Error> {
        let bytes = fs::read(&from.image)
            .map_err(|e| Error::Store(format!("read {}: {e}", from.image.display())))?;
        write(&self.root.join(&kernel.kver).join("image.erofs"), &bytes);
        self.held.insert(kernel.kver.clone(), kernel.clone());
        Ok(())
    }
    fn materialize(&mut self, kver: &str) -> Result<(), Error> {
        // Stand-in for "mount image, expose vmlinuz": copy image bytes to vmlinuz.
        let img = self.root.join(kver).join("image.erofs");
        let bytes = fs::read(&img)
            .map_err(|e| Error::Store(format!("read {}: {e}", img.display())))?;
        write(&self.root.join(kver).join("vmlinuz"), &bytes);
        Ok(())
    }
    fn evict(&mut self, kver: &str) -> Result<(), Error> {
        self.held.remove(kver);
        let _ = fs::remove_dir_all(self.root.join(kver));
        Ok(())
    }
    fn vmlinuz(&self, kver: &str) -> Result<PathBuf, Error> {
        Ok(self.root.join(kver).join("vmlinuz"))
    }
    fn modules_dir(&self, kver: &str) -> Result<PathBuf, Error> {
        Ok(self.root.join(kver).join("modules"))
    }
}

struct FakeInitrd {
    cache: PathBuf,
}
impl InitrdProvider for FakeInitrd {
    fn resolve(&mut self, kernel: &Kernel, _modules_dir: &Path) -> Result<Option<InitrdArtifact>, Error> {
        let path = self.cache.join(format!("{}.img", kernel.kver));
        write(&path, format!("initrd-{}", kernel.kver).as_bytes());
        Ok(Some(InitrdArtifact { path, key: format!("hash-{}", kernel.kver), fresh: false }))
    }
}

struct FakeJournal {
    running: Option<String>,
    good: Vec<String>,
    seeded: Option<String>,
}
impl BootJournal for FakeJournal {
    fn running_kver(&self) -> Result<Option<String>, Error> {
        Ok(self.running.clone())
    }
    fn is_booted_ok(&self, kver: &str) -> Result<bool, Error> {
        Ok(self.good.iter().any(|g| g == kver))
    }
    fn report_booted(&mut self, kver: &str) -> Result<(), Error> {
        self.good.push(kver.to_string());
        Ok(())
    }
    fn seeded_default(&self) -> Result<Option<String>, Error> {
        Ok(self.seeded.clone())
    }
    fn record_seeded_default(&mut self, kver: &str) -> Result<(), Error> {
        self.seeded = Some(kver.to_string());
        Ok(())
    }
}

#[test]
fn manager_rolls_bls_entries_to_match_the_keepset() {
    let boot = tempdir().unwrap();
    let usr = tempdir().unwrap();
    let cache = tempdir().unwrap();
    let initrd_cache = tempdir().unwrap();

    // Populate the read-only source (/usr) with each kernel's erofs image. The
    // image content stands in for the vmlinuz the cache extracts on materialize.
    for kver in ["6.18.2-stable", "6.18.1-stable", "6.18.0-stable"] {
        write(&usr.path().join(format!("{kver}.erofs")), kver.as_bytes());
    }

    let source = FakeSource {
        kernels: vec![
            Kernel::new("6.18.2-stable", "stable", 2),
            Kernel::new("6.18.1-stable", "stable", 1),
            Kernel::new("6.18.0-stable", "stable", 0),
        ],
        tips: [("stable".to_string(), "6.18.2-stable".to_string())].into(),
        usr: usr.path().to_path_buf(),
    };
    let kernel_cache = FakeCache { root: cache.path().to_path_buf(), held: BTreeMap::new() };
    let esp = SystemdBootEsp::new(cfg(boot.path()), MemoryEntryDefault::default());
    let initrd = FakeInitrd { cache: initrd_cache.path().to_path_buf() };
    let journal = FakeJournal {
        running: Some("6.18.2-stable".to_string()),
        good: vec!["6.18.2-stable".to_string(), "6.18.1-stable".to_string()],
        seeded: None,
    };

    let mut mgr = Manager::new(source, kernel_cache, esp, initrd, journal, RetentionConfig { extra: 1 });
    let report = mgr.update().unwrap();

    let entries = boot.path().join("loader/entries");
    // Kept: tip 6.18.2 + one extra booted 6.18.1. Reaped: 6.18.0.
    assert!(entries.join("abcd-6.18.2-stable.conf").exists());
    assert!(entries.join("abcd-6.18.1-stable.conf").exists());
    assert!(!entries.join("abcd-6.18.0-stable.conf").exists());
    assert!(!boot.path().join("abcd/6.18.0-stable").exists());

    // vmlinuz copied /usr -> cache -> $BOOT; initrd from the provider -> $BOOT.
    assert_eq!(fs::read(boot.path().join("abcd/6.18.2-stable/linux")).unwrap(), b"6.18.2-stable");
    assert_eq!(fs::read(boot.path().join("abcd/6.18.2-stable/initrd")).unwrap(), b"initrd-6.18.2-stable");

    // Default seeded to the running type's tip (saved default was unset).
    assert_eq!(report.default.as_deref(), Some("6.18.2-stable"));
    assert!(boot.path().join("loader/loader.conf").exists());
}

// --- boot counting ----------------------------------------------------------
//
// systemd-boot decrements the counter by renaming the entry file, and
// systemd-bless-boot drops it on the first good boot. So the name we wrote is
// not the name we find, and every one of these pins a step of that lifecycle.

#[test]
fn a_fresh_entry_carries_the_counter() {
    let boot = tempdir().unwrap();
    let cache = tempdir().unwrap();
    let k = Kernel::new("6.18.2-stable", "stable", 2);
    let vmlinuz = staged_kernel(cache.path(), &k.kver);

    let mut esp = SystemdBootEsp::new(counting_cfg(boot.path()), MemoryEntryDefault::default());
    esp.ensure(&k, &vmlinuz, None).unwrap();

    assert_eq!(entry_names(boot.path()), ["abcd-6.18.2-stable+3.conf"]);
}

/// A kernel the journal already vouches for has nothing left to prove;
/// counting it down again could only demote something known to work.
#[test]
fn a_kernel_already_booted_is_written_settled() {
    let boot = tempdir().unwrap();
    let cache = tempdir().unwrap();
    let k = Kernel::new("6.18.2-stable", "stable", 2).booted(true);
    let vmlinuz = staged_kernel(cache.path(), &k.kver);

    let mut esp = SystemdBootEsp::new(counting_cfg(boot.path()), MemoryEntryDefault::default());
    esp.ensure(&k, &vmlinuz, None).unwrap();

    assert_eq!(entry_names(boot.path()), ["abcd-6.18.2-stable.conf"]);
}

/// The regression the reconstructed path would have caused: an update pass
/// after systemd-boot has spent two tries must edit the file that is there,
/// not write a second one back at the full count.
#[test]
fn ensure_writes_through_a_counter_systemd_boot_already_spent() {
    let boot = tempdir().unwrap();
    let cache = tempdir().unwrap();
    let k = Kernel::new("6.18.2-stable", "stable", 2);
    let vmlinuz = staged_kernel(cache.path(), &k.kver);

    let mut esp = SystemdBootEsp::new(counting_cfg(boot.path()), MemoryEntryDefault::default());
    esp.ensure(&k, &vmlinuz, None).unwrap();
    fs::rename(
        boot.path().join("loader/entries/abcd-6.18.2-stable+3.conf"),
        boot.path().join("loader/entries/abcd-6.18.2-stable+1-2.conf"),
    )
    .unwrap();

    esp.ensure(&k, &vmlinuz, None).unwrap();

    assert_eq!(entry_names(boot.path()), ["abcd-6.18.2-stable+1-2.conf"]);
    let body =
        fs::read_to_string(boot.path().join("loader/entries/abcd-6.18.2-stable+1-2.conf")).unwrap();
    assert!(body.contains("linux      /abcd/6.18.2-stable/linux"), "{body}");
}

/// The FAT repair: bless-boot renames on the ESP and that rename can be lost,
/// after which systemd-boot keeps counting down a kernel that works. The
/// success marker is on the root filesystem, so redo the rename from here.
#[test]
fn ensure_blesses_a_counted_entry_the_journal_vouches_for() {
    let boot = tempdir().unwrap();
    let cache = tempdir().unwrap();
    let k = Kernel::new("6.18.2-stable", "stable", 2);
    let vmlinuz = staged_kernel(cache.path(), &k.kver);

    let mut esp = SystemdBootEsp::new(counting_cfg(boot.path()), MemoryEntryDefault::default());
    esp.ensure(&k, &vmlinuz, None).unwrap();
    assert_eq!(entry_names(boot.path()), ["abcd-6.18.2-stable+3.conf"]);

    // Same kernel, now marked good.
    let booted = Kernel::new("6.18.2-stable", "stable", 2).booted(true);
    esp.ensure(&booted, &vmlinuz, None).unwrap();

    assert_eq!(entry_names(boot.path()), ["abcd-6.18.2-stable.conf"]);
}

#[test]
fn remove_retires_a_counted_entry() {
    let boot = tempdir().unwrap();
    let cache = tempdir().unwrap();
    let k = Kernel::new("6.18.2-stable", "stable", 2);
    let vmlinuz = staged_kernel(cache.path(), &k.kver);

    let mut esp = SystemdBootEsp::new(counting_cfg(boot.path()), MemoryEntryDefault::default());
    esp.ensure(&k, &vmlinuz, None).unwrap();
    esp.remove(&k).unwrap();

    assert!(entry_names(boot.path()).is_empty(), "{:?}", entry_names(boot.path()));
    assert!(!boot.path().join("abcd/6.18.2-stable").exists());
}

/// The saved default stores the counter-free entry id (Boot Loader
/// Specification), so it keeps resolving while the file is being renamed.
#[test]
fn the_saved_default_survives_the_renames() {
    let boot = tempdir().unwrap();
    let cache = tempdir().unwrap();
    let k = Kernel::new("6.18.2-stable", "stable", 2);
    let vmlinuz = staged_kernel(cache.path(), &k.kver);

    let mut esp = SystemdBootEsp::new(counting_cfg(boot.path()), MemoryEntryDefault::default());
    esp.ensure(&k, &vmlinuz, None).unwrap();
    esp.set_default(&k).unwrap();

    assert_eq!(esp.default_entry().unwrap(), DefaultEntry::Ours("6.18.2-stable".into()));
}

/// A `+` that is not a counter belongs to the kver -- a mainline build tagged
/// `6.18.2+` must not lose its last character.
#[test]
fn a_kver_ending_in_plus_is_not_read_as_a_counter() {
    let boot = tempdir().unwrap();
    let cache = tempdir().unwrap();
    let k = Kernel::new("6.18.2+", "stable", 2);
    let vmlinuz = staged_kernel(cache.path(), &k.kver);

    let mut esp = SystemdBootEsp::new(cfg(boot.path()), MemoryEntryDefault::default());
    esp.ensure(&k, &vmlinuz, None).unwrap();
    esp.set_default(&k).unwrap();

    assert_eq!(entry_names(boot.path()), ["abcd-6.18.2+.conf"]);
    assert_eq!(esp.default_entry().unwrap(), DefaultEntry::Ours("6.18.2+".into()));
}

/// A [`MemoryEntryDefault`] the test can still read once the adapter owns it.
#[derive(Clone, Default)]
struct SharedDefault(Rc<RefCell<MemoryEntryDefault>>);

impl EntryDefault for SharedDefault {
    fn get(&self) -> Result<Option<String>, Error> {
        self.0.borrow().get()
    }
    fn set(&mut self, entry_id: &str) -> Result<(), Error> {
        self.0.borrow_mut().set(entry_id)
    }
    fn set_oneshot(&mut self, entry_id: &str) -> Result<(), Error> {
        self.0.borrow_mut().set_oneshot(entry_id)
    }
}

/// The one-shot names the counter-free entry id, as the saved default does, and
/// leaves the saved default alone.
#[test]
fn a_fresh_counted_entry_is_armed_by_its_id() {
    let boot = tempdir().unwrap();
    let cache = tempdir().unwrap();
    let k = Kernel::new("6.18.2-stable", "stable", 2);
    let vmlinuz = staged_kernel(cache.path(), &k.kver);
    let vars = SharedDefault::default();

    let mut esp = SystemdBootEsp::new(counting_cfg(boot.path()), vars.clone());
    esp.ensure(&k, &vmlinuz, None).unwrap();
    assert!(esp.arm_trial(&k).unwrap());

    assert_eq!(vars.0.borrow().oneshot.as_deref(), Some("abcd-6.18.2-stable.conf"));
    assert_eq!(vars.0.borrow().current, None);
}

#[test]
fn a_counter_with_tries_left_is_armed() {
    let boot = tempdir().unwrap();
    let cache = tempdir().unwrap();
    let k = Kernel::new("6.18.2-stable", "stable", 2);
    let vmlinuz = staged_kernel(cache.path(), &k.kver);
    let vars = SharedDefault::default();

    let mut esp = SystemdBootEsp::new(counting_cfg(boot.path()), vars.clone());
    esp.ensure(&k, &vmlinuz, None).unwrap();
    fs::rename(
        boot.path().join("loader/entries/abcd-6.18.2-stable+3.conf"),
        boot.path().join("loader/entries/abcd-6.18.2-stable+1-2.conf"),
    )
    .unwrap();

    assert!(esp.arm_trial(&k).unwrap());
    assert_eq!(vars.0.borrow().oneshot.as_deref(), Some("abcd-6.18.2-stable.conf"));
}

/// systemd-boot has spent every try on it: the kernel has failed as often as
/// `tries` allows, and repeated `update` runs must not keep retrying it.
#[test]
fn a_spent_counter_is_not_armed() {
    let boot = tempdir().unwrap();
    let cache = tempdir().unwrap();
    let k = Kernel::new("6.18.2-stable", "stable", 2);
    let vmlinuz = staged_kernel(cache.path(), &k.kver);
    let vars = SharedDefault::default();

    let mut esp = SystemdBootEsp::new(counting_cfg(boot.path()), vars.clone());
    esp.ensure(&k, &vmlinuz, None).unwrap();
    fs::rename(
        boot.path().join("loader/entries/abcd-6.18.2-stable+3.conf"),
        boot.path().join("loader/entries/abcd-6.18.2-stable+0-3.conf"),
    )
    .unwrap();

    assert!(!esp.arm_trial(&k).unwrap());
    assert_eq!(vars.0.borrow().oneshot, None);
}

/// Without counting there is no counter to spend; `update` runs once per kernel
/// install, which is what bounds the retries then.
#[test]
fn an_uncounted_entry_is_armed() {
    let boot = tempdir().unwrap();
    let cache = tempdir().unwrap();
    let k = Kernel::new("6.18.2-stable", "stable", 2);
    let vmlinuz = staged_kernel(cache.path(), &k.kver);
    let vars = SharedDefault::default();

    let mut esp = SystemdBootEsp::new(cfg(boot.path()), vars.clone());
    esp.ensure(&k, &vmlinuz, None).unwrap();

    assert!(esp.arm_trial(&k).unwrap());
    assert_eq!(vars.0.borrow().oneshot.as_deref(), Some("abcd-6.18.2-stable.conf"));
}

#[test]
fn a_kernel_with_no_entry_is_not_armed() {
    let boot = tempdir().unwrap();
    let vars = SharedDefault::default();
    let mut esp = SystemdBootEsp::new(counting_cfg(boot.path()), vars.clone());

    assert!(!esp.arm_trial(&Kernel::new("6.18.2-stable", "stable", 2)).unwrap());
    assert_eq!(vars.0.borrow().oneshot, None);
}

/// A kernel copy torn before copies were atomic is shorter than the cached one;
/// ensure redoes it instead of pointing the entry at it forever.
#[test]
fn ensure_redoes_a_torn_kernel_copy() {
    let boot = tempdir().unwrap();
    let cache = tempdir().unwrap();
    let k = Kernel::new("6.18.2-stable", "stable", 2);
    let vmlinuz = staged_kernel(cache.path(), &k.kver);
    write(&boot.path().join("abcd/6.18.2-stable/linux"), b"VML");

    let mut esp = SystemdBootEsp::new(cfg(boot.path()), MemoryEntryDefault::default());
    esp.ensure(&k, &vmlinuz, None).unwrap();

    assert_eq!(fs::read(boot.path().join("abcd/6.18.2-stable/linux")).unwrap(), b"VMLINUZ");
}

/// ENOSPC or an unreadable source mid-copy leaves no `linux` for the next pass
/// to mistake for a whole one, and no staging temp.
#[test]
fn a_failed_kernel_copy_leaves_nothing_behind() {
    let boot = tempdir().unwrap();
    let k = Kernel::new("6.18.2-stable", "stable", 2);

    let mut esp = SystemdBootEsp::new(cfg(boot.path()), MemoryEntryDefault::default());
    assert!(esp.ensure(&k, Path::new("/nonexistent/vmlinuz"), None).is_err());

    let left: Vec<_> = fs::read_dir(boot.path().join("abcd/6.18.2-stable"))
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.file_name())
        .collect();
    assert!(left.is_empty(), "left behind: {left:?}");
}

fn initrd_art(dir: &Path, key: &str, bytes: &[u8]) -> InitrdArtifact {
    let path = dir.join(format!("{key}.img"));
    write(&path, bytes);
    InitrdArtifact { path, key: key.to_string(), fresh: false }
}

/// Editing the generator template rebuilds the initrd under a new key; a kernel
/// already on the menu must boot the new one, not the copy placed before.
#[test]
fn a_changed_initrd_key_is_recopied() {
    let boot = tempdir().unwrap();
    let cache = tempdir().unwrap();
    let k = Kernel::new("6.18.2-stable", "stable", 2);
    let vmlinuz = staged_kernel(cache.path(), &k.kver);
    let kdir = boot.path().join("abcd/6.18.2-stable");

    let mut esp = SystemdBootEsp::new(cfg(boot.path()), MemoryEntryDefault::default());
    esp.ensure(&k, &vmlinuz, Some(&initrd_art(cache.path(), "aaaa", b"OLD-A"))).unwrap();
    assert_eq!(fs::read_to_string(kdir.join("initrd.key")).unwrap(), "aaaa");

    // Same size on purpose: only the key can tell these apart.
    esp.ensure(&k, &vmlinuz, Some(&initrd_art(cache.path(), "bbbb", b"NEW-B"))).unwrap();
    assert_eq!(fs::read(kdir.join("initrd")).unwrap(), b"NEW-B");
    assert_eq!(fs::read_to_string(kdir.join("initrd.key")).unwrap(), "bbbb");

    esp.ensure(&k, &vmlinuz, None).unwrap();
    assert!(!kdir.join("initrd").exists());
    assert!(!kdir.join("initrd.key").exists());
}

/// A regenerated initrd keeps its key -- the inputs did not change, the
/// generator did -- so freshness alone has to carry it onto the ESP.
#[test]
fn a_fresh_initrd_under_the_same_key_is_recopied() {
    let boot = tempdir().unwrap();
    let cache = tempdir().unwrap();
    let k = Kernel::new("6.18.2-stable", "stable", 2);
    let vmlinuz = staged_kernel(cache.path(), &k.kver);
    let kdir = boot.path().join("abcd/6.18.2-stable");

    let mut esp = SystemdBootEsp::new(cfg(boot.path()), MemoryEntryDefault::default());
    esp.ensure(&k, &vmlinuz, Some(&initrd_art(cache.path(), "aaaa", b"OLD-A"))).unwrap();

    let stale = initrd_art(cache.path(), "aaaa", b"NEW-A");
    esp.ensure(&k, &vmlinuz, Some(&stale)).unwrap();
    assert_eq!(fs::read(kdir.join("initrd")).unwrap(), b"OLD-A", "an unchanged key alone is a no-op");

    esp.ensure(&k, &vmlinuz, Some(&InitrdArtifact { fresh: true, ..stale })).unwrap();
    assert_eq!(fs::read(kdir.join("initrd")).unwrap(), b"NEW-A");
    assert_eq!(fs::read_to_string(kdir.join("initrd.key")).unwrap(), "aaaa");
}

/// An ESP populated before the key was recorded has an initrd and no key: it is
/// recopied once, and the key written.
#[test]
fn an_initrd_without_a_recorded_key_is_recopied_once() {
    let boot = tempdir().unwrap();
    let cache = tempdir().unwrap();
    let k = Kernel::new("6.18.2-stable", "stable", 2);
    let vmlinuz = staged_kernel(cache.path(), &k.kver);
    let kdir = boot.path().join("abcd/6.18.2-stable");
    write(&kdir.join("initrd"), b"STALE");

    let mut esp = SystemdBootEsp::new(cfg(boot.path()), MemoryEntryDefault::default());
    esp.ensure(&k, &vmlinuz, Some(&initrd_art(cache.path(), "cccc", b"FRESH"))).unwrap();

    assert_eq!(fs::read(kdir.join("initrd")).unwrap(), b"FRESH");
    assert_eq!(fs::read_to_string(kdir.join("initrd.key")).unwrap(), "cccc");
}

/// Whatever the caller passes, the entry gets exactly one `options` line.
#[test]
fn a_multi_line_cmdline_becomes_one_options_line() {
    let boot = tempdir().unwrap();
    let cache = tempdir().unwrap();
    let k = Kernel::new("6.18.2-stable", "stable", 2);
    let vmlinuz = staged_kernel(cache.path(), &k.kver);
    let config = SystemdBootConfig { cmdline: "quiet\nroot=UUID=abcd  rw\n".to_string(), ..cfg(boot.path()) };

    let mut esp = SystemdBootEsp::new(config, MemoryEntryDefault::default());
    esp.ensure(&k, &vmlinuz, None).unwrap();

    let body = fs::read_to_string(boot.path().join("loader/entries/abcd-6.18.2-stable.conf")).unwrap();
    assert!(body.ends_with("options    quiet root=UUID=abcd rw\n"), "{body}");
    assert_eq!(body.lines().count(), 6, "{body}");
}

/// The title names the release when os-release has one, the kernel type
/// otherwise.
#[test]
fn the_title_names_the_release() {
    let boot = tempdir().unwrap();
    let cache = tempdir().unwrap();
    let k = Kernel::new("6.18.2-stable", "stable", 2);
    let vmlinuz = staged_kernel(cache.path(), &k.kver);
    let config = SystemdBootConfig { name: Some("Bookworm".to_string()), ..cfg(boot.path()) };

    let mut esp = SystemdBootEsp::new(config, MemoryEntryDefault::default());
    esp.ensure(&k, &vmlinuz, None).unwrap();

    let body = fs::read_to_string(boot.path().join("loader/entries/abcd-6.18.2-stable.conf")).unwrap();
    assert!(body.starts_with("title      Bookworm 6.18.2-stable\n"), "{body}");
    assert!(body.contains("sort-key   stable\n"), "{body}");
}

#[test]
fn release_name_reads_version_codename() {
    assert_eq!(release_name("NAME=x\nVERSION_CODENAME=bookworm\n").as_deref(), Some("Bookworm"));
    assert_eq!(release_name("VERSION_CODENAME=\"bookworm\"\n").as_deref(), Some("Bookworm"));
    assert_eq!(release_name("NAME=x\n"), None);
    assert_eq!(release_name("VERSION_CODENAME=\n"), None);
    assert_eq!(release_name("VERSION_CODENAME=a b\n"), None);
}

/// An administrator's loader.conf lines are theirs: only `default`, `timeout`
/// and `logo-text` are rewritten, and `editor no` keeps the cmdline editor off.
#[test]
fn loader_conf_keeps_the_administrators_lines() {
    let boot = tempdir().unwrap();
    let cache = tempdir().unwrap();
    let k = Kernel::new("6.18.2-stable", "stable", 2);
    let vmlinuz = staged_kernel(cache.path(), &k.kver);
    let conf = boot.path().join("loader/loader.conf");
    write(&conf, b"# site policy\ndefault other-*\neditor no\ntimeout 30\nlogo-text no\nconsole-mode max\n");

    let mut esp = SystemdBootEsp::new(cfg(boot.path()), MemoryEntryDefault::default());
    esp.ensure(&k, &vmlinuz, None).unwrap();

    assert_eq!(
        fs::read_to_string(&conf).unwrap(),
        "default @saved\ntimeout 5\nlogo-text yes\n# site policy\neditor no\nconsole-mode max\n"
    );
}

/// `logo_text = false` writes `logo-text no` rather than leaving the line out,
/// so a `yes` from an earlier pass does not survive the rewrite.
#[test]
fn logo_text_off_is_written_as_no() {
    let boot = tempdir().unwrap();
    let cache = tempdir().unwrap();
    let k = Kernel::new("6.18.2-stable", "stable", 2);
    let vmlinuz = staged_kernel(cache.path(), &k.kver);
    let conf = boot.path().join("loader/loader.conf");
    write(&conf, b"default @saved\ntimeout 0\nlogo-text yes\n");
    let config = SystemdBootConfig { timeout: 0, logo_text: false, ..cfg(boot.path()) };

    let mut esp = SystemdBootEsp::new(config, MemoryEntryDefault::default());
    esp.ensure(&k, &vmlinuz, None).unwrap();

    assert_eq!(fs::read_to_string(&conf).unwrap(), "default @saved\ntimeout 0\nlogo-text no\n");
}

fn no_room(_: &Path) -> std::io::Result<u64> {
    Ok(0)
}

fn statvfs_fails(_: &Path) -> std::io::Result<u64> {
    Err(std::io::Error::other("no such filesystem"))
}

/// Running out halfway is what left ur-framework a `linux` with no `initrd`
/// and no entry. A kernel that cannot fit is refused before a byte lands.
#[test]
fn a_kernel_that_does_not_fit_is_refused_before_anything_is_written() {
    let boot = tempdir().unwrap();
    let cache = tempdir().unwrap();
    let k = Kernel::new("6.18.2-stable", "stable", 2);
    let vmlinuz = staged_kernel(cache.path(), &k.kver);
    let art = initrd_art(cache.path(), "k1", b"INITRD");

    let mut esp = SystemdBootEsp::new(cfg(boot.path()), MemoryEntryDefault::default())
        .with_free_space(no_room);
    let err = esp.ensure(&k, &vmlinuz, Some(&art)).unwrap_err();

    assert!(matches!(err, Error::EspFull(_)), "{err}");
    assert!(err.to_string().contains("6.18.2-stable needs 2 MiB"), "{err}");
    assert_eq!(fs::read_dir(boot.path()).unwrap().count(), 0, "nothing may land");
}

#[test]
fn a_kernel_already_in_place_needs_no_room() {
    let boot = tempdir().unwrap();
    let cache = tempdir().unwrap();
    let k = Kernel::new("6.18.2-stable", "stable", 2);
    let vmlinuz = staged_kernel(cache.path(), &k.kver);
    let art = initrd_art(cache.path(), "k1", b"INITRD");
    SystemdBootEsp::new(cfg(boot.path()), MemoryEntryDefault::default())
        .ensure(&k, &vmlinuz, Some(&art))
        .unwrap();

    let mut full = SystemdBootEsp::new(cfg(boot.path()), MemoryEntryDefault::default())
        .with_free_space(no_room);
    full.ensure(&k, &vmlinuz, Some(&art)).unwrap();

    // A rebuilt initrd is a new copy, and that needs room again.
    let rebuilt = initrd_art(cache.path(), "k2", b"INITRD2");
    assert!(matches!(full.ensure(&k, &vmlinuz, Some(&rebuilt)), Err(Error::EspFull(_))));
    assert_eq!(fs::read(boot.path().join("abcd/6.18.2-stable/initrd")).unwrap(), b"INITRD");
}

#[test]
fn an_unmeasurable_esp_is_an_ordinary_error() {
    let boot = tempdir().unwrap();
    let cache = tempdir().unwrap();
    let k = Kernel::new("6.18.2-stable", "stable", 2);
    let vmlinuz = staged_kernel(cache.path(), &k.kver);

    let mut esp = SystemdBootEsp::new(cfg(boot.path()), MemoryEntryDefault::default())
        .with_free_space(statvfs_fails);
    let err = esp.ensure(&k, &vmlinuz, None).unwrap_err();
    assert!(matches!(err, Error::Esp(ref m) if m.starts_with("statvfs ")), "{err}");
}

#[test]
fn statvfs_reports_room_on_a_real_filesystem() {
    let dir = tempdir().unwrap();
    assert!(statvfs_free(dir.path()).unwrap() > 0);
    assert!(statvfs_free(&dir.path().join("missing")).is_err());
}
