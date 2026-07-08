//! systemd-boot adapter: file-level behavior on a temp `$BOOT`, plus a full
//! `Manager` pass driving it so you can watch the menu roll with the keep-set.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use boot_manager::esp::EspWriter;
use boot_manager::initrd::{InitrdArtifact, InitrdProvider};
use boot_manager::journal::BootJournal;
use boot_manager::kernel::Kernel;
use boot_manager::policy::RetentionConfig;
use boot_manager::store::{KernelArtifacts, KernelCache, KernelSource};
use boot_manager::systemd_boot::{MemoryEntryDefault, SystemdBootConfig, SystemdBootEsp};
use boot_manager::{Error, Manager};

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
    }
}

#[test]
fn ensure_writes_entry_images_and_loader_conf_idempotently() {
    let boot = tempfile::tempdir().unwrap();
    let cache = tempfile::tempdir().unwrap();
    let initrd_src = tempfile::tempdir().unwrap();

    let k = Kernel::new("6.18.2-stable", "stable", 2);
    let vmlinuz = cache.path().join("6.18.2-stable/vmlinuz");
    write(&vmlinuz, b"VMLINUZ");
    let initrd = InitrdArtifact {
        path: initrd_src.path().join("6.18.2-stable.img"),
        key: "hash".to_string(),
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

    // loader.conf carries `default @saved` so user picks persist.
    assert_eq!(
        fs::read_to_string(boot.path().join("loader/loader.conf")).unwrap(),
        "default @saved\ntimeout 5\n"
    );

    // Second pass is a no-op (no panic, files unchanged).
    esp.ensure(&k, &vmlinuz, Some(&initrd)).unwrap();
    assert_eq!(fs::read_to_string(&entry).unwrap(), body);
}

#[test]
fn ensure_omits_initrd_when_none_and_clears_stale_copy() {
    let boot = tempfile::tempdir().unwrap();
    let cache = tempfile::tempdir().unwrap();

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
    let initrd = InitrdArtifact { path: cache.path().join("i.img"), key: "h".into() };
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
    let boot = tempfile::tempdir().unwrap();
    let cache = tempfile::tempdir().unwrap();
    let initrd_src = tempfile::tempdir().unwrap();

    let k = Kernel::new("6.18.2-stable", "stable", 2);
    let vmlinuz = cache.path().join("6.18.2-stable/vmlinuz");
    write(&vmlinuz, b"VMLINUZ");
    let initrd = InitrdArtifact { path: initrd_src.path().join("i.img"), key: "h".into() };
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
fn default_roundtrips_and_ignores_foreign_entries() {
    let boot = tempfile::tempdir().unwrap();

    let mut esp = SystemdBootEsp::new(cfg(boot.path()), MemoryEntryDefault::default());
    let k = Kernel::new("6.18.2-mainline-debug", "mainline-debug", 2); // dashed kver
    esp.set_default(&k).unwrap();
    assert_eq!(esp.default_entry().unwrap().as_deref(), Some("6.18.2-mainline-debug"));

    // A default written by some other tool (foreign token) reads as unset, so
    // the manager will re-seed rather than trust it.
    let foreign = SystemdBootEsp::new(
        cfg(boot.path()),
        MemoryEntryDefault { current: Some("other-9.9.9-stable.conf".to_string()) },
    );
    assert_eq!(foreign.default_entry().unwrap(), None);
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
        Ok(Some(InitrdArtifact { path, key: format!("hash-{}", kernel.kver) }))
    }
}

struct FakeJournal {
    running: Option<String>,
    good: Vec<String>,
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
}

#[test]
fn manager_rolls_bls_entries_to_match_the_keepset() {
    let boot = tempfile::tempdir().unwrap();
    let usr = tempfile::tempdir().unwrap();
    let cache = tempfile::tempdir().unwrap();
    let initrd_cache = tempfile::tempdir().unwrap();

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
