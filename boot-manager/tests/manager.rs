//! Manager wiring over in-memory fakes: proves the seams are driven correctly
//! by an `update` pass, independent of any real source/cache/ESP/initrd
//! mechanism. In particular it exercises the copy-out model: kept kernels are
//! imported from the read-only source into the durable cache, and reaping hits
//! the cache, never the source (`/usr`).

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::rc::Rc;

use boot_manager::esp::{DefaultEntry, EspWriter};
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
    /// kvers whose `<kver>.devel.erofs` sits in `/usr` too.
    devel: BTreeSet<String>,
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
                devel: self.devel.contains(kver).then(|| PathBuf::from(format!("/usr/lib/kernels/{kver}.devel.erofs"))),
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
    /// kver -> local-modules fingerprint, as DKMS would leave behind.
    local: Rc<RefCell<BTreeMap<String, String>>>,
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
    fn local_modules(&self, kver: &str) -> Result<Option<String>, Error> {
        Ok(self.local.borrow().get(kver).cloned())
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
#[derive(Clone, Default)]
struct FakeEsp {
    /// kver -> initrd key that was placed for it.
    placed: Rc<RefCell<BTreeMap<String, String>>>,
    default: Rc<RefCell<Option<String>>>,
    oneshot: Rc<RefCell<Option<String>>>,
    /// A saved default outside our token, reported instead of `default`.
    foreign: Option<&'static str>,
    /// Make `set_default` and `arm_trial` fail: "efivars" as unreachable EFI
    /// variables, anything else as an ordinary ESP error.
    refuse_default: Option<&'static str>,
    /// Every boot-counting try is spent, so `arm_trial` declines.
    spent: bool,
    /// How many kernels fit on the ESP; None for unbounded.
    slots: Option<usize>,
    /// "ensure <kver>" / "remove <kver>", in call order.
    log: Rc<RefCell<Vec<String>>>,
}

impl FakeEsp {
    fn refusal(&self, verb: &str) -> Result<(), Error> {
        match self.refuse_default {
            Some("efivars") => Err(Error::EfiVarsUnavailable("efivarfs is not mounted".into())),
            Some(other) => Err(Error::Esp(format!("bootctl {verb} failed ({other})"))),
            None => Ok(()),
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
        self.log.borrow_mut().push(format!("ensure {}", kernel.kver));
        let mut placed = self.placed.borrow_mut();
        if self.slots.is_some_and(|n| placed.len() >= n && !placed.contains_key(&kernel.kver)) {
            return Err(Error::EspFull(format!("no room for {}", kernel.kver)));
        }
        // Records the initrd key placed, or "<none>" for the no-initrd tier.
        let key = initrd.map_or_else(|| "<none>".to_string(), |a| a.key.clone());
        placed.insert(kernel.kver.clone(), key);
        Ok(())
    }
    fn remove(&mut self, kernel: &Kernel) -> Result<(), Error> {
        self.log.borrow_mut().push(format!("remove {}", kernel.kver));
        self.placed.borrow_mut().remove(&kernel.kver);
        Ok(())
    }
    fn default_entry(&self) -> Result<DefaultEntry, Error> {
        if let Some(id) = self.foreign {
            return Ok(DefaultEntry::Foreign(id.to_string()));
        }
        Ok(self.default.borrow().clone().map_or(DefaultEntry::Unset, DefaultEntry::Ours))
    }
    fn set_default(&mut self, kernel: &Kernel) -> Result<(), Error> {
        self.refusal("set-default")?;
        *self.default.borrow_mut() = Some(kernel.kver.clone());
        Ok(())
    }
    fn arm_trial(&mut self, kernel: &Kernel) -> Result<bool, Error> {
        if self.spent {
            return Ok(false);
        }
        self.refusal("set-oneshot")?;
        *self.oneshot.borrow_mut() = Some(kernel.kver.clone());
        Ok(true)
    }
}

/// Shared with the test so it can read back the keep-set it was asked to
/// retain, if it was asked.
#[derive(Default, Clone)]
struct FakeInitrd {
    retained: Rc<RefCell<Option<BTreeSet<String>>>>,
    regenerated: Rc<RefCell<Vec<String>>>,
    /// kver -> the local-modules fingerprint each resolve was handed.
    seen_local: Rc<RefCell<BTreeMap<String, Option<String>>>>,
}

impl InitrdProvider for FakeInitrd {
    fn resolve(&mut self, kernel: &Kernel, _modules_dir: &Path) -> Result<Option<InitrdArtifact>, Error> {
        self.seen_local.borrow_mut().insert(kernel.kver.clone(), kernel.local_modules.clone());
        Ok(Some(InitrdArtifact {
            path: PathBuf::from(format!("/var/cache/boot-manager/{}.img", kernel.kver)),
            key: format!("hash-{}", kernel.kver),
            fresh: false,
        }))
    }

    fn retain(&mut self, keep: &BTreeSet<String>) -> Result<(), Error> {
        *self.retained.borrow_mut() = Some(keep.clone());
        Ok(())
    }

    fn regenerate(&mut self, kernel: &Kernel, modules_dir: &Path) -> Result<Option<InitrdArtifact>, Error> {
        self.regenerated.borrow_mut().push(kernel.kver.clone());
        let art = self.resolve(kernel, modules_dir)?;
        Ok(art.map(|a| InitrdArtifact { fresh: true, ..a }))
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
        devel: BTreeSet::new(),
    }
}

#[test]
fn keeps_tip_plus_extra_and_reaps_the_rest() {
    let journal = FakeJournal {
        running: Some("6.18.2-stable".to_string()),
        good: ["6.18.2-stable".to_string(), "6.18.1-stable".to_string()].into(),
        ..FakeJournal::default()
    };
    let initrd = FakeInitrd::default();
    let mut mgr = Manager::new(
        source(),
        FakeCache::default(),
        FakeEsp::default(),
        initrd.clone(),
        journal,
        RetentionConfig { extra: 1 },
    );
    let report = mgr.update().unwrap();

    // tip+last-good (6.18.2) and one extra booted (6.18.1) kept; 6.18.0 reaped.
    assert!(!report.gc_skipped);
    assert_eq!(report.reaped, vec!["6.18.0-stable".to_string()]);
    assert_eq!(report.default.as_deref(), Some("6.18.2-stable"));
    // F1 of the 2026-10-27 boot-manager review: the initrd cache is told
    // what is kept, so the reaped kernel's initrds go too.
    assert_eq!(
        *initrd.retained.borrow(),
        Some(BTreeSet::from(["6.18.1-stable".to_string(), "6.18.2-stable".to_string()]))
    );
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
        FakeInitrd::default(),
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
        FakeInitrd::default(),
        journal,
        RetentionConfig { extra: 0 },
    );
    mgr.update().unwrap();

    assert!(!cache.imported.borrow().contains(&"6.18.2-stable".to_string()));
}

#[test]
fn a_devel_image_arriving_later_joins_the_cached_kernel() {
    // The kernel was imported before its dev package was installed; the next
    // pass must bring the build tree in too, or dkms loses it once /usr reaps.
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
    let mut src = source();
    src.devel.insert("6.18.2-stable".to_string());
    let mut mgr = Manager::new(
        src,
        cache.clone(),
        FakeEsp::default(),
        FakeInitrd::default(),
        journal,
        RetentionConfig { extra: 0 },
    );
    mgr.update().unwrap();

    assert_eq!(cache.imported.borrow().as_slice(), ["6.18.2-stable".to_string()]);
}

#[test]
fn kept_kernel_survives_usr_being_reaped() {
    // /usr no longer has the kernel (an upgrade reaped it), but the cache does.
    // It must still be kept and placed, proving durability lives in the cache.
    let empty_source = FakeSource { kernels: vec![], tips: BTreeMap::new(), devel: BTreeSet::new() };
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
        FakeInitrd::default(),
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
        FakeInitrd::default(),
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
        FakeInitrd::default(),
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
        FakeInitrd::default(),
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
        FakeInitrd::default(),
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
        FakeInitrd::default(),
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
        FakeInitrd::default(),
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
    let initrd = FakeInitrd::default();
    let mut mgr = Manager::new(
        source(),
        FakeCache::default(),
        esp.clone(),
        initrd.clone(),
        journal,
        RetentionConfig { extra: 0 },
    );
    let report = mgr.update().unwrap();

    assert!(report.gc_skipped);
    assert!(report.reaped.is_empty());
    assert!(initrd.retained.borrow().is_none(), "no reap, so no initrd is dropped either");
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
        FakeInitrd::default(),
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
        FakeInitrd::default(),
        journal,
        RetentionConfig { extra: 0 },
    );

    let err = mgr.update().unwrap_err();
    assert!(matches!(err, Error::Esp(_)), "{err}");
}

/// The blocker this rule exists for: systemd-boot boots a saved default even
/// once its boot counter is spent, so an unproven tip must not become it. The
/// default stays on the kernel that booted and the tip gets one try instead.
#[test]
fn an_unbooted_tip_is_tried_once_and_the_default_stays_on_the_last_good() {
    let journal = FakeJournal {
        running: Some("6.18.1-stable".to_string()),
        good: ["6.18.1-stable".to_string()].into(),
        seeded: Rc::new(RefCell::new(Some("6.18.1-stable".to_string()))),
    };
    let seeded = journal.seeded.clone();
    let esp = FakeEsp::default();
    *esp.default.borrow_mut() = Some("6.18.1-stable".to_string());
    let mut mgr = Manager::new(
        source(),
        FakeCache::default(),
        esp.clone(),
        FakeInitrd::default(),
        journal,
        RetentionConfig { extra: 1 },
    );
    let report = mgr.update().unwrap();

    assert_eq!(report.default.as_deref(), Some("6.18.1-stable"));
    assert_eq!(esp.default.borrow().as_deref(), Some("6.18.1-stable"));
    assert_eq!(seeded.borrow().as_deref(), Some("6.18.1-stable"));
    assert_eq!(report.trial.as_deref(), Some("6.18.2-stable"));
    assert_eq!(esp.oneshot.borrow().as_deref(), Some("6.18.2-stable"));
}

/// First boot of a fresh install: nothing saved yet, one older kernel proven.
/// The seed goes to the proven one and the tip is tried on top.
#[test]
fn an_unset_default_seeds_the_last_good_and_tries_the_tip() {
    let journal = FakeJournal {
        running: Some("6.18.1-stable".to_string()),
        good: ["6.18.1-stable".to_string()].into(),
        ..FakeJournal::default()
    };
    let esp = FakeEsp::default();
    let mut mgr = Manager::new(
        source(),
        FakeCache::default(),
        esp.clone(),
        FakeInitrd::default(),
        journal,
        RetentionConfig { extra: 1 },
    );
    let report = mgr.update().unwrap();

    assert_eq!(esp.default.borrow().as_deref(), Some("6.18.1-stable"));
    assert_eq!(esp.oneshot.borrow().as_deref(), Some("6.18.2-stable"));
    assert_eq!(report.trial.as_deref(), Some("6.18.2-stable"));
}

#[test]
fn a_tip_with_no_tries_left_is_not_armed_again() {
    let journal = FakeJournal {
        running: Some("6.18.1-stable".to_string()),
        good: ["6.18.1-stable".to_string()].into(),
        ..FakeJournal::default()
    };
    let esp = FakeEsp { spent: true, ..FakeEsp::default() };
    *esp.default.borrow_mut() = Some("6.18.1-stable".to_string());
    let mut mgr = Manager::new(
        source(),
        FakeCache::default(),
        esp.clone(),
        FakeInitrd::default(),
        journal,
        RetentionConfig { extra: 1 },
    );
    let report = mgr.update().unwrap();

    assert_eq!(report.trial, None);
    assert_eq!(*esp.oneshot.borrow(), None);
    assert_eq!(esp.default.borrow().as_deref(), Some("6.18.1-stable"));
}

/// A user's pin says which kernel to boot; a one-shot would override it.
#[test]
fn a_user_pin_suppresses_the_trial() {
    let journal = FakeJournal {
        running: Some("6.18.0-stable".to_string()),
        good: ["6.18.1-stable".to_string(), "6.18.0-stable".to_string()].into(),
        seeded: Rc::new(RefCell::new(Some("6.18.1-stable".to_string()))),
    };
    let esp = FakeEsp::default();
    *esp.default.borrow_mut() = Some("6.18.0-stable".to_string());
    let mut mgr = Manager::new(
        source(),
        FakeCache::default(),
        esp.clone(),
        FakeInitrd::default(),
        journal,
        RetentionConfig { extra: 1 },
    );
    let report = mgr.update().unwrap();

    assert_eq!(report.default.as_deref(), Some("6.18.0-stable"));
    assert_eq!(report.trial, None);
    assert_eq!(*esp.oneshot.borrow(), None);
}

/// Unreachable firmware variables cost the trial, not the pass.
#[test]
fn unreachable_efi_variables_leave_the_trial_unarmed_but_finish_the_pass() {
    let journal = FakeJournal {
        running: Some("6.18.1-stable".to_string()),
        good: ["6.18.1-stable".to_string()].into(),
        ..FakeJournal::default()
    };
    let esp = FakeEsp { refuse_default: Some("efivars"), ..FakeEsp::default() };
    *esp.default.borrow_mut() = Some("6.18.1-stable".to_string());
    let mut mgr = Manager::new(
        source(),
        FakeCache::default(),
        esp.clone(),
        FakeInitrd::default(),
        journal,
        RetentionConfig { extra: 0 },
    );
    let report = mgr.update().unwrap();

    assert_eq!(report.trial, None);
    let (kver, why) = report.trial_unsaved.expect("the unarmed tip is reported");
    assert_eq!(kver, "6.18.2-stable");
    assert!(why.contains("not mounted"), "{why}");
    assert_eq!(report.reaped, vec!["6.18.0-stable".to_string()]);
}

#[test]
fn any_other_failure_to_arm_the_trial_fails_the_pass() {
    let journal = FakeJournal {
        running: Some("6.18.1-stable".to_string()),
        good: ["6.18.1-stable".to_string()].into(),
        ..FakeJournal::default()
    };
    let esp = FakeEsp { refuse_default: Some("exit status: 1"), ..FakeEsp::default() };
    *esp.default.borrow_mut() = Some("6.18.1-stable".to_string());
    let mut mgr = Manager::new(
        source(),
        FakeCache::default(),
        esp,
        FakeInitrd::default(),
        journal,
        RetentionConfig { extra: 1 },
    );

    let err = mgr.update().unwrap_err();
    assert!(matches!(err, Error::Esp(_)), "{err}");
}

/// After the trial boot is marked good, `report-booted` moves the default onto
/// it -- without it the next reboot would return to the old kernel until some
/// later kernel install ran `update`.
#[test]
fn settle_default_advances_onto_a_tip_that_just_booted() {
    let journal = FakeJournal {
        running: Some("6.18.2-stable".to_string()),
        good: ["6.18.2-stable".to_string(), "6.18.1-stable".to_string()].into(),
        seeded: Rc::new(RefCell::new(Some("6.18.1-stable".to_string()))),
    };
    let seeded = journal.seeded.clone();
    let cache = FakeCache::default();
    let esp = FakeEsp::default();
    *esp.default.borrow_mut() = Some("6.18.1-stable".to_string());
    let mut mgr = Manager::new(
        source(),
        cache.clone(),
        esp.clone(),
        FakeInitrd::default(),
        journal,
        RetentionConfig { extra: 0 },
    );
    let report = mgr.settle_default().unwrap();

    assert_eq!(report.default.as_deref(), Some("6.18.2-stable"));
    assert_eq!(esp.default.borrow().as_deref(), Some("6.18.2-stable"));
    assert_eq!(seeded.borrow().as_deref(), Some("6.18.2-stable"));
    // Only the default moved: nothing copied, placed, or reaped.
    assert!(cache.imported.borrow().is_empty());
    assert!(cache.evicted.borrow().is_empty());
    assert!(esp.placed.borrow().is_empty());
    assert!(report.reaped.is_empty());
}

/// At boot the old kernel came back after a failed trial. Re-arming here would
/// retry the tip on every start; only `update` arms.
#[test]
fn settle_default_never_arms_a_trial() {
    let journal = FakeJournal {
        running: Some("6.18.1-stable".to_string()),
        good: ["6.18.1-stable".to_string()].into(),
        ..FakeJournal::default()
    };
    let esp = FakeEsp::default();
    *esp.default.borrow_mut() = Some("6.18.1-stable".to_string());
    let mut mgr = Manager::new(
        source(),
        FakeCache::default(),
        esp.clone(),
        FakeInitrd::default(),
        journal,
        RetentionConfig { extra: 1 },
    );
    let report = mgr.settle_default().unwrap();

    assert_eq!(report.default.as_deref(), Some("6.18.1-stable"));
    assert_eq!(report.trial, None);
    assert_eq!(*esp.oneshot.borrow(), None);
}

/// Another OS's entry as the default: nothing is written, and no one-shot
/// overrides it.
#[test]
fn a_foreign_default_is_never_overwritten() {
    let journal = FakeJournal {
        running: Some("6.18.1-stable".to_string()),
        good: ["6.18.1-stable".to_string()].into(),
        seeded: Rc::new(RefCell::new(Some("6.18.1-stable".to_string()))),
    };
    let seeded = journal.seeded.clone();
    let esp = FakeEsp { foreign: Some("auto-windows"), ..FakeEsp::default() };
    let mut mgr = Manager::new(
        source(),
        FakeCache::default(),
        esp.clone(),
        FakeInitrd::default(),
        journal,
        RetentionConfig { extra: 1 },
    );
    let report = mgr.update().unwrap();

    assert_eq!(report.default, None);
    assert_eq!(*esp.default.borrow(), None);
    assert_eq!(*esp.oneshot.borrow(), None);
    assert_eq!(seeded.borrow().as_deref(), Some("6.18.1-stable"));
}

#[test]
fn regenerating_rebuilds_every_kept_initrd_and_reports_it() {
    let journal = FakeJournal {
        running: Some("6.18.2-stable".to_string()),
        good: ["6.18.2-stable".to_string(), "6.18.1-stable".to_string()].into(),
        ..FakeJournal::default()
    };
    let initrd = FakeInitrd::default();
    let mut mgr = Manager::new(
        source(),
        FakeCache::default(),
        FakeEsp::default(),
        initrd.clone(),
        journal,
        RetentionConfig { extra: 1 },
    )
    .regenerate_initrds(true);
    let report = mgr.update().unwrap();

    let want = vec!["6.18.1-stable".to_string(), "6.18.2-stable".to_string()];
    assert_eq!(*initrd.regenerated.borrow(), want, "the reaped 6.18.0 is not rebuilt");
    assert_eq!(report.regenerated, want);
}

#[test]
fn a_plain_update_regenerates_nothing() {
    let journal = FakeJournal { running: Some("6.18.2-stable".to_string()), ..FakeJournal::default() };
    let initrd = FakeInitrd::default();
    let mut mgr = Manager::new(
        source(),
        FakeCache::default(),
        FakeEsp::default(),
        initrd.clone(),
        journal,
        RetentionConfig { extra: 1 },
    );
    let report = mgr.update().unwrap();

    assert!(initrd.regenerated.borrow().is_empty());
    assert!(report.regenerated.is_empty());
}

fn strs(v: &[&str]) -> Vec<String> {
    v.iter().map(|s| s.to_string()).collect()
}

/// An ESP that holds `slots` kernels, already holding `placed`.
fn esp_with(slots: usize, placed: &[&str]) -> FakeEsp {
    let esp = FakeEsp { slots: Some(slots), ..FakeEsp::default() };
    for k in placed {
        esp.placed.borrow_mut().insert(k.to_string(), format!("hash-{k}"));
    }
    esp
}

/// The ur-framework wedge: a full ESP, a new tip, and an old kernel due to be
/// reaped. Copying first ran out of room and the reap that would have made
/// it never ran -- on that pass or any after.
#[test]
fn the_reap_frees_the_esp_before_a_new_tip_is_copied() {
    let journal = FakeJournal {
        running: Some("6.18.1-stable".to_string()),
        good: ["6.18.1-stable".to_string(), "6.18.0-stable".to_string()].into(),
        ..FakeJournal::default()
    };
    let esp = esp_with(2, &["6.18.0-stable", "6.18.1-stable"]);
    let mut mgr = Manager::new(
        source(),
        FakeCache::default(),
        esp.clone(),
        FakeInitrd::default(),
        journal,
        RetentionConfig { extra: 0 },
    );
    let report = mgr.update().unwrap();

    assert_eq!(report.reaped, strs(&["6.18.0-stable"]));
    assert!(report.squeezed.is_empty());
    let log = esp.log.borrow();
    let at = |op: &str| log.iter().position(|l| l == op).unwrap();
    assert!(at("remove 6.18.0-stable") < at("ensure 6.18.2-stable"), "{log:?}");
    assert_eq!(esp.placed.borrow().keys().cloned().collect::<Vec<_>>(), strs(&["6.18.1-stable", "6.18.2-stable"]));
}

fn four_kernels() -> FakeSource {
    FakeSource {
        kernels: vec![
            Kernel::new("6.18.3-stable", "stable", 3),
            Kernel::new("6.18.2-stable", "stable", 2),
            Kernel::new("6.18.1-stable", "stable", 1),
            Kernel::new("6.18.0-stable", "stable", 0),
        ],
        tips: [("stable".to_string(), "6.18.3-stable".to_string())].into(),
        devel: BTreeSet::new(),
    }
}

fn booted_through_2() -> FakeJournal {
    FakeJournal {
        running: Some("6.18.2-stable".to_string()),
        good: strs(&["6.18.2-stable", "6.18.1-stable", "6.18.0-stable"]).into_iter().collect(),
        ..FakeJournal::default()
    }
}

#[test]
fn a_full_esp_gives_up_the_oldest_extra_so_the_tip_lands() {
    let esp = esp_with(3, &[]);
    let cache = FakeCache::default();
    let initrd = FakeInitrd::default();
    let mut mgr = Manager::new(
        four_kernels(),
        cache.clone(),
        esp.clone(),
        initrd.clone(),
        booted_through_2(),
        RetentionConfig { extra: 2 },
    );
    let report = mgr.update().unwrap();

    assert_eq!(report.squeezed, strs(&["6.18.0-stable"]));
    assert!(report.reaped.is_empty(), "squeezed is reported apart from reaped");
    let mut kept = report.kept.clone();
    kept.sort();
    assert_eq!(kept, strs(&["6.18.1-stable", "6.18.2-stable", "6.18.3-stable"]));
    assert!(esp.placed.borrow().contains_key("6.18.3-stable"));
    assert!(!esp.placed.borrow().contains_key("6.18.0-stable"));
    assert_eq!(cache.evicted.borrow().as_slice(), strs(&["6.18.0-stable"]));
    assert!(!initrd.retained.borrow().as_ref().unwrap().contains("6.18.0-stable"));
    assert_eq!(report.trial.as_deref(), Some("6.18.3-stable"));
}

#[test]
fn squeezing_can_give_up_the_kernel_being_copied_and_keeps_going() {
    // Release order differs from listing order: 6.18.10 is the older one, and
    // it is the kernel being copied when the ESP fills.
    let source = FakeSource {
        kernels: vec![
            Kernel::new("6.18.1-stable", "stable", 2),
            Kernel::new("6.18.10-stable", "stable", 1),
            Kernel::new("6.18.2-stable", "stable", 3),
        ],
        tips: [("stable".to_string(), "6.18.2-stable".to_string())].into(),
        devel: BTreeSet::new(),
    };
    let journal = FakeJournal {
        running: Some("6.18.2-stable".to_string()),
        good: strs(&["6.18.1-stable", "6.18.10-stable", "6.18.2-stable"]).into_iter().collect(),
        ..FakeJournal::default()
    };
    let esp = esp_with(1, &[]);
    let mut mgr = Manager::new(
        source,
        FakeCache::default(),
        esp.clone(),
        FakeInitrd::default(),
        journal,
        RetentionConfig { extra: 2 },
    );
    let report = mgr.update().unwrap();

    assert_eq!(report.squeezed, strs(&["6.18.10-stable", "6.18.1-stable"]));
    assert_eq!(report.kept, strs(&["6.18.2-stable"]));
    assert_eq!(esp.placed.borrow().keys().cloned().collect::<Vec<_>>(), strs(&["6.18.2-stable"]));
}

#[test]
fn the_mandatory_set_is_never_squeezed() {
    let esp = esp_with(1, &[]);
    let cache = FakeCache::default();
    let mut mgr = Manager::new(
        four_kernels(),
        cache.clone(),
        esp.clone(),
        FakeInitrd::default(),
        booted_through_2(),
        RetentionConfig { extra: 2 },
    );
    let err = mgr.update().unwrap_err();

    assert!(matches!(err, Error::EspFull(_)), "{err}");
    // Both extras went before the pass gave up; the running kernel holds the
    // one slot and the tip has nowhere to go.
    assert_eq!(esp.placed.borrow().keys().cloned().collect::<Vec<_>>(), strs(&["6.18.2-stable"]));
    assert!(cache.evicted.borrow().is_empty(), "a failed pass evicts nothing");
}

#[test]
fn with_the_running_kernel_unknown_a_full_esp_fails_rather_than_squeezes() {
    let journal = FakeJournal { running: None, ..booted_through_2() };
    let esp = esp_with(3, &[]);
    let mut mgr = Manager::new(
        four_kernels(),
        FakeCache::default(),
        esp.clone(),
        FakeInitrd::default(),
        journal,
        RetentionConfig { extra: 2 },
    );
    assert!(matches!(mgr.update().unwrap_err(), Error::EspFull(_)));
    assert!(!esp.log.borrow().iter().any(|l| l.starts_with("remove ")));
}

/// The initrd tier keys on what DKMS built, so it must be told: the cache's
/// fingerprint reaches the provider on the kernel it resolves.
#[test]
fn the_initrd_tier_is_handed_each_kernels_local_modules() {
    let journal = FakeJournal {
        running: Some("6.18.2-stable".to_string()),
        good: ["6.18.2-stable".to_string(), "6.18.1-stable".to_string()].into(),
        ..FakeJournal::default()
    };
    let cache = FakeCache::default();
    cache.local.borrow_mut().insert("6.18.2-stable".to_string(), "f00d".to_string());
    let initrd = FakeInitrd::default();
    let mut mgr = Manager::new(
        source(),
        cache,
        FakeEsp::default(),
        initrd.clone(),
        journal,
        RetentionConfig { extra: 1 },
    );
    mgr.update().unwrap();

    let seen = initrd.seen_local.borrow();
    assert_eq!(seen.get("6.18.2-stable"), Some(&Some("f00d".to_string())));
    assert_eq!(seen.get("6.18.1-stable"), Some(&None));
}
