//! Manager wiring over in-memory fakes: proves the seams are driven correctly
//! by an `update` pass, independent of any real source/cache/ESP/initrd
//! mechanism. In particular it exercises the copy-out model: kept kernels are
//! imported from the read-only source into the durable cache, and reaping hits
//! the cache, never the source (`/usr`).

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::rc::Rc;

use boot_manager::esp::EspWriter;
use boot_manager::initrd::{InitrdArtifact, InitrdProvider};
use boot_manager::journal::BootJournal;
use boot_manager::kernel::Kernel;
use boot_manager::policy::RetentionConfig;
use boot_manager::store::{KernelArtifacts, KernelCache, KernelSource};
use boot_manager::{Error, Manager};

/// Read-only `/usr` discovery.
struct FakeSource {
    kernels: Vec<Kernel>,
    tips: BTreeMap<String, String>,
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
                image: PathBuf::from(format!("/usr/lib/kernels/{kver}.erofs")),
                signature: None,
                devel: None,
            }))
        } else {
            Ok(None)
        }
    }
}

/// boot-manager's durable cache, with shared state so the test can inspect what
/// was imported/evicted after the `Manager` has taken ownership.
#[derive(Clone, Default)]
struct FakeCache {
    held: Rc<RefCell<BTreeMap<String, Kernel>>>,
    imported: Rc<RefCell<Vec<String>>>,
    materialized: Rc<RefCell<Vec<String>>>,
    evicted: Rc<RefCell<Vec<String>>>,
}

impl KernelCache for FakeCache {
    fn list(&self) -> Result<Vec<Kernel>, Error> {
        Ok(self.held.borrow().values().cloned().collect())
    }
    fn import(&mut self, kernel: &Kernel, _from: &KernelArtifacts) -> Result<(), Error> {
        self.held.borrow_mut().insert(kernel.kver.clone(), kernel.clone());
        self.imported.borrow_mut().push(kernel.kver.clone());
        Ok(())
    }
    fn materialize(&mut self, kver: &str) -> Result<(), Error> {
        self.materialized.borrow_mut().push(kver.to_string());
        Ok(())
    }
    fn evict(&mut self, kver: &str) -> Result<(), Error> {
        self.held.borrow_mut().remove(kver);
        self.evicted.borrow_mut().push(kver.to_string());
        Ok(())
    }
    fn vmlinuz(&self, kver: &str) -> Result<PathBuf, Error> {
        Ok(PathBuf::from(format!("/var/lib/boot-manager/kernels/{kver}/vmlinuz")))
    }
    fn modules_dir(&self, kver: &str) -> Result<PathBuf, Error> {
        Ok(PathBuf::from(format!("/var/lib/boot-manager/kernels/{kver}/lib/modules/{kver}")))
    }
}

/// Records shared with the test so it can inspect the ESP after the `Manager`
/// has taken ownership of the writer.
#[derive(Clone)]
struct FakeEsp {
    /// kver -> initrd key that was placed for it.
    placed: Rc<RefCell<BTreeMap<String, String>>>,
    default: Rc<RefCell<Option<String>>>,
    /// Make `set_default` fail: "efivars" as unreachable EFI variables, anything
    /// else as an ordinary ESP error.
    refuse_default: Option<&'static str>,
    /// Whether this loader counts boot attempts (systemd-boot with `tries > 0`).
    counted: bool,
}

/// Defaults model systemd-boot as deployed: boot counting on.
impl Default for FakeEsp {
    fn default() -> Self {
        FakeEsp {
            placed: Rc::default(),
            default: Rc::default(),
            refuse_default: None,
            counted: true,
        }
    }
}

impl EspWriter for FakeEsp {
    fn ensure(
        &mut self,
        kernel: &Kernel,
        _vmlinuz: &Path,
        initrd: Option<&InitrdArtifact>,
    ) -> Result<(), Error> {
        // Records the initrd key placed, or "<none>" for the no-initrd tier.
        let key = initrd.map_or_else(|| "<none>".to_string(), |a| a.key.clone());
        self.placed.borrow_mut().insert(kernel.kver.clone(), key);
        Ok(())
    }
    fn remove(&mut self, kernel: &Kernel) -> Result<(), Error> {
        self.placed.borrow_mut().remove(&kernel.kver);
        Ok(())
    }
    fn default_entry(&self) -> Result<Option<String>, Error> {
        Ok(self.default.borrow().clone())
    }
    fn set_default(&mut self, kernel: &Kernel) -> Result<(), Error> {
        match self.refuse_default {
            Some("efivars") => return Err(Error::EfiVarsUnavailable("efivarfs is not mounted".into())),
            Some(other) => return Err(Error::Esp(format!("bootctl set-default failed ({other})"))),
            None => {}
        }
        *self.default.borrow_mut() = Some(kernel.kver.clone());
        Ok(())
    }
    fn counts_boots(&self) -> bool {
        self.counted
    }
}

#[derive(Default)]
struct FakeInitrd;

impl InitrdProvider for FakeInitrd {
    fn resolve(&mut self, kernel: &Kernel, _modules_dir: &Path) -> Result<Option<InitrdArtifact>, Error> {
        Ok(Some(InitrdArtifact {
            path: PathBuf::from(format!("/var/cache/boot-manager/{}.img", kernel.kver)),
            key: format!("hash-{}", kernel.kver),
        }))
    }
}

#[derive(Default)]
struct FakeJournal {
    running: Option<String>,
    good: BTreeSet<String>,
    /// Shared with the test so it can read back what the pass recorded.
    seeded: Rc<RefCell<Option<String>>>,
}

impl BootJournal for FakeJournal {
    fn running_kver(&self) -> Result<Option<String>, Error> {
        Ok(self.running.clone())
    }
    fn is_booted_ok(&self, kver: &str) -> Result<bool, Error> {
        Ok(self.good.contains(kver))
    }
    fn report_booted(&mut self, kver: &str) -> Result<(), Error> {
        self.good.insert(kver.to_string());
        Ok(())
    }
    fn seeded_default(&self) -> Result<Option<String>, Error> {
        Ok(self.seeded.borrow().clone())
    }
    fn record_seeded_default(&mut self, kver: &str) -> Result<(), Error> {
        *self.seeded.borrow_mut() = Some(kver.to_string());
        Ok(())
    }
}

fn source() -> FakeSource {
    FakeSource {
        kernels: vec![
            Kernel::new("6.18.2-stable", "stable", 2),
            Kernel::new("6.18.1-stable", "stable", 1),
            Kernel::new("6.18.0-stable", "stable", 0),
        ],
        tips: [("stable".to_string(), "6.18.2-stable".to_string())].into(),
    }
}

#[test]
fn keeps_tip_plus_extra_and_reaps_the_rest() {
    let journal = FakeJournal {
        running: Some("6.18.2-stable".to_string()),
        good: ["6.18.2-stable".to_string(), "6.18.1-stable".to_string()].into(),
        ..FakeJournal::default()
    };
    let mut mgr = Manager::new(
        source(),
        FakeCache::default(),
        FakeEsp::default(),
        FakeInitrd,
        journal,
        RetentionConfig { extra: 1 },
    );
    let report = mgr.update().unwrap();

    // tip+last-good (6.18.2) and one extra booted (6.18.1) kept; 6.18.0 reaped.
    assert!(!report.gc_skipped);
    assert_eq!(report.reaped, vec!["6.18.0-stable".to_string()]);
    assert_eq!(report.default.as_deref(), Some("6.18.2-stable"));
}

#[test]
fn copies_kept_out_to_cache_and_reaps_only_the_cache() {
    let journal = FakeJournal {
        running: Some("6.18.2-stable".to_string()),
        good: ["6.18.2-stable".to_string(), "6.18.1-stable".to_string()].into(),
        ..FakeJournal::default()
    };
    let cache = FakeCache::default();
    let mut mgr = Manager::new(
        source(),
        cache.clone(),
        FakeEsp::default(),
        FakeInitrd,
        journal,
        RetentionConfig { extra: 1 },
    );
    mgr.update().unwrap();

    // Kept kernels were imported out of /usr into the cache; the reaped one was
    // never imported and the cache no longer holds it.
    let imported: BTreeSet<_> = cache.imported.borrow().iter().cloned().collect();
    assert_eq!(
        imported,
        BTreeSet::from(["6.18.1-stable".to_string(), "6.18.2-stable".to_string()])
    );
    assert_eq!(cache.evicted.borrow().as_slice(), ["6.18.0-stable".to_string()]);
    assert!(!cache.held.borrow().contains_key("6.18.0-stable"));

    // Every kept kernel is made resident -- the menu is a bootability promise,
    // so modules are materialized, not left lazy.
    let materialized: BTreeSet<_> = cache.materialized.borrow().iter().cloned().collect();
    assert_eq!(
        materialized,
        BTreeSet::from(["6.18.1-stable".to_string(), "6.18.2-stable".to_string()])
    );
}

#[test]
fn already_cached_kernel_is_not_reimported() {
    // The cache already durably holds the tip; a fresh `update` must not import
    // it again (idempotence -- a unique kver pins the bytes).
    let cache = FakeCache::default();
    cache.held.borrow_mut().insert(
        "6.18.2-stable".to_string(),
        Kernel::new("6.18.2-stable", "stable", 2),
    );
    let journal = FakeJournal {
        running: Some("6.18.2-stable".to_string()),
        good: ["6.18.2-stable".to_string()].into(),
        ..FakeJournal::default()
    };
    let mut mgr = Manager::new(
        source(),
        cache.clone(),
        FakeEsp::default(),
        FakeInitrd,
        journal,
        RetentionConfig { extra: 0 },
    );
    mgr.update().unwrap();

    assert!(!cache.imported.borrow().contains(&"6.18.2-stable".to_string()));
}

#[test]
fn kept_kernel_survives_usr_being_reaped() {
    // /usr no longer has the kernel (an upgrade reaped it), but the cache does.
    // It must still be kept and placed, proving durability lives in the cache.
    let empty_source = FakeSource { kernels: vec![], tips: BTreeMap::new() };
    let cache = FakeCache::default();
    cache.held.borrow_mut().insert(
        "6.18.2-stable".to_string(),
        Kernel::new("6.18.2-stable", "stable", 2),
    );
    let esp = FakeEsp::default();
    let journal = FakeJournal {
        running: Some("6.18.2-stable".to_string()),
        good: ["6.18.2-stable".to_string()].into(),
        ..FakeJournal::default()
    };
    let mut mgr = Manager::new(
        empty_source,
        cache.clone(),
        esp.clone(),
        FakeInitrd,
        journal,
        RetentionConfig { extra: 0 },
    );
    let report = mgr.update().unwrap();

    assert_eq!(report.kept, vec!["6.18.2-stable".to_string()]);
    assert!(report.reaped.is_empty());
    assert!(esp.placed.borrow().contains_key("6.18.2-stable"));
    // No re-import needed -- it was already cached.
    assert!(cache.imported.borrow().is_empty());
}

#[test]
fn esp_is_placed_with_the_resolved_artifact_key() {
    let journal = FakeJournal {
        running: Some("6.18.2-stable".to_string()),
        good: ["6.18.2-stable".to_string()].into(),
        ..FakeJournal::default()
    };
    let esp = FakeEsp::default();
    let mut mgr = Manager::new(
        source(),
        FakeCache::default(),
        esp.clone(),
        FakeInitrd,
        journal,
        RetentionConfig { extra: 0 },
    );
    mgr.update().unwrap();

    // The ESP got exactly the key the provider resolved for that kver -- proving
    // the manager sources the initrd from the provider, not the ESP.
    let placed = esp.placed.borrow();
    assert_eq!(placed.get("6.18.2-stable").map(String::as_str), Some("hash-6.18.2-stable"));
    // A reaped kernel was never placed.
    assert!(!placed.contains_key("6.18.0-stable"));
}

#[test]
fn saved_user_pick_is_preserved_when_still_kept() {
    let journal = FakeJournal {
        running: Some("6.18.2-stable".to_string()),
        good: ["6.18.2-stable".to_string(), "6.18.1-stable".to_string()].into(),
        // We last seeded the tip; the saved value has since moved off it, so a
        // human did that at the menu.
        seeded: Rc::new(RefCell::new(Some("6.18.2-stable".to_string()))),
    };
    let seeded = journal.seeded.clone();
    let esp = FakeEsp::default();
    // User previously selected the non-tip 6.18.1 at the menu (@saved).
    *esp.default.borrow_mut() = Some("6.18.1-stable".to_string());
    let mut mgr = Manager::new(
        source(),
        FakeCache::default(),
        esp.clone(),
        FakeInitrd,
        journal,
        RetentionConfig { extra: 1 },
    );
    let report = mgr.update().unwrap();

    // 6.18.1 is still in the keep-set, so the pick is honored, not reset to tip.
    assert_eq!(report.default.as_deref(), Some("6.18.1-stable"));
    assert_eq!(esp.default.borrow().as_deref(), Some("6.18.1-stable"));
    // Nothing was written, so the record still names our own last seed.
    assert_eq!(seeded.borrow().as_deref(), Some("6.18.2-stable"));
}

/// The upgrade case this record exists for: boot-manager seeded the default
/// itself, the tip has since moved, and nobody overrode it -- so the default
/// follows, and the new value is recorded as ours for next time.
#[test]
fn our_own_saved_default_advances_to_the_new_tip_and_is_recorded() {
    let journal = FakeJournal {
        running: Some("6.18.1-stable".to_string()),
        good: ["6.18.2-stable".to_string(), "6.18.1-stable".to_string()].into(),
        seeded: Rc::new(RefCell::new(Some("6.18.1-stable".to_string()))),
    };
    let seeded = journal.seeded.clone();
    let esp = FakeEsp::default();
    *esp.default.borrow_mut() = Some("6.18.1-stable".to_string());
    let mut mgr = Manager::new(
        source(),
        FakeCache::default(),
        esp.clone(),
        FakeInitrd,
        journal,
        RetentionConfig { extra: 1 },
    );
    let report = mgr.update().unwrap();

    assert_eq!(report.default.as_deref(), Some("6.18.2-stable"));
    assert_eq!(esp.default.borrow().as_deref(), Some("6.18.2-stable"));
    assert_eq!(seeded.borrow().as_deref(), Some("6.18.2-stable"));
}

/// An install that predates the record: the saved value is adopted as ours and
/// advances, which is what unfreezes machines already stuck on an old default.
#[test]
fn an_unrecorded_saved_default_is_adopted_and_advances() {
    let journal = FakeJournal {
        running: Some("6.18.1-stable".to_string()),
        good: ["6.18.2-stable".to_string(), "6.18.1-stable".to_string()].into(),
        ..FakeJournal::default()
    };
    let seeded = journal.seeded.clone();
    let esp = FakeEsp::default();
    *esp.default.borrow_mut() = Some("6.18.1-stable".to_string());
    let mut mgr = Manager::new(
        source(),
        FakeCache::default(),
        esp.clone(),
        FakeInitrd,
        journal,
        RetentionConfig { extra: 1 },
    );
    let report = mgr.update().unwrap();

    assert_eq!(report.default.as_deref(), Some("6.18.2-stable"));
    assert_eq!(seeded.borrow().as_deref(), Some("6.18.2-stable"));
}

/// A seed that never reached firmware must not be recorded as ours -- otherwise
/// the next pass would believe it owns a value it never wrote.
#[test]
fn a_seed_that_could_not_be_saved_is_not_recorded() {
    let journal = FakeJournal {
        running: Some("6.18.2-stable".to_string()),
        good: ["6.18.2-stable".to_string()].into(),
        ..FakeJournal::default()
    };
    let seeded = journal.seeded.clone();
    let esp = FakeEsp { refuse_default: Some("efivars"), ..FakeEsp::default() };
    let mut mgr = Manager::new(
        source(),
        FakeCache::default(),
        esp.clone(),
        FakeInitrd,
        journal,
        RetentionConfig { extra: 1 },
    );
    let report = mgr.update().unwrap();

    assert!(report.default_unsaved.is_some());
    assert_eq!(*seeded.borrow(), None);
}

#[test]
fn dangling_saved_default_is_repaired_to_tip() {
    let journal = FakeJournal {
        running: Some("6.18.2-stable".to_string()),
        good: ["6.18.2-stable".to_string()].into(),
        ..FakeJournal::default()
    };
    let esp = FakeEsp::default();
    // Saved pick points at 6.18.0, which extra=0 will reap -> repair to tip.
    *esp.default.borrow_mut() = Some("6.18.0-stable".to_string());
    let mut mgr = Manager::new(
        source(),
        FakeCache::default(),
        esp.clone(),
        FakeInitrd,
        journal,
        RetentionConfig { extra: 0 },
    );
    let report = mgr.update().unwrap();

    assert_eq!(report.default.as_deref(), Some("6.18.2-stable"));
    assert_eq!(esp.default.borrow().as_deref(), Some("6.18.2-stable"));
}

#[test]
fn unknown_running_kernel_skips_reaping_but_still_ensures_keepset() {
    let journal = FakeJournal { running: None, ..FakeJournal::default() };
    let esp = FakeEsp::default();
    let mut mgr = Manager::new(
        source(),
        FakeCache::default(),
        esp.clone(),
        FakeInitrd,
        journal,
        RetentionConfig { extra: 0 },
    );
    let report = mgr.update().unwrap();

    assert!(report.gc_skipped);
    assert!(report.reaped.is_empty());
    // Tip is still ensured even though GC was refused.
    assert!(esp.placed.borrow().contains_key("6.18.2-stable"));
}

/// A host whose firmware variables are out of reach (efivarfs not mounted, or
/// not booted through systemd-boot) still has a complete menu; only the saved
/// default is lost, so the pass must finish and still reap.
#[test]
fn unreachable_efi_variables_leave_the_default_unsaved_but_finish_the_pass() {
    let journal = FakeJournal {
        running: Some("6.18.2-stable".to_string()),
        good: ["6.18.2-stable".to_string()].into(),
        ..FakeJournal::default()
    };
    let esp = FakeEsp { refuse_default: Some("efivars"), ..FakeEsp::default() };
    let mut mgr = Manager::new(
        source(),
        FakeCache::default(),
        esp.clone(),
        FakeInitrd,
        journal,
        RetentionConfig { extra: 0 },
    );
    let report = mgr.update().unwrap();

    assert_eq!(report.default, None);
    let (kver, why) = report.default_unsaved.expect("the unsaved tip is reported");
    assert_eq!(kver, "6.18.2-stable");
    assert!(why.contains("not mounted"), "{why}");
    assert_eq!(report.reaped.len(), 2, "the reap still runs: {:?}", report.reaped);
    assert_eq!(*esp.default.borrow(), None);
}

#[test]
fn any_other_failure_to_save_the_default_still_fails_the_pass() {
    let journal = FakeJournal {
        running: Some("6.18.2-stable".to_string()),
        good: ["6.18.2-stable".to_string()].into(),
        ..FakeJournal::default()
    };
    let esp = FakeEsp { refuse_default: Some("exit status: 1"), ..FakeEsp::default() };
    let mut mgr = Manager::new(
        source(),
        FakeCache::default(),
        esp,
        FakeInitrd,
        journal,
        RetentionConfig { extra: 0 },
    );

    let err = mgr.update().unwrap_err();
    assert!(matches!(err, Error::Esp(_)), "{err}");
}
