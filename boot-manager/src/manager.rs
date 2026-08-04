//! Orchestration: wire the seams to the keep-set and run an update pass.

use std::collections::{BTreeMap, BTreeSet};

use crate::esp::EspWriter;
use crate::initrd::InitrdProvider;
use crate::journal::BootJournal;
use crate::policy::{compute_keep_set, KeepReason, RetentionConfig};
use crate::store::{KernelCache, KernelSource};
use crate::vlog;
use crate::Error;

#[derive(Debug, Default, Clone)]
pub struct UpdateReport {
    pub kept: Vec<String>,
    pub reaped: Vec<String>,
    pub default: Option<String>,
    /// True when the running kernel was unknown, so reaping was skipped.
    pub gc_skipped: bool,
}

pub struct Manager<Src, Cache, E, I, J> {
    source: Src,
    cache: Cache,
    esp: E,
    initrd: I,
    journal: J,
    cfg: RetentionConfig,
}

impl<Src, Cache, E, I, J> Manager<Src, Cache, E, I, J>
where
    Src: KernelSource,
    Cache: KernelCache,
    E: EspWriter,
    I: InitrdProvider,
    J: BootJournal,
{
    pub fn new(source: Src, cache: Cache, esp: E, initrd: I, journal: J, cfg: RetentionConfig) -> Self {
        Manager { source, cache, esp, initrd, journal, cfg }
    }

    /// One reconcile pass: copy every kept kernel out of `/usr` into the cache
    /// and onto the ESP, then -- only if the running kernel is known -- reap
    /// everything outside the keep-set from both the ESP and the cache. `/usr`
    /// is never touched.
    pub fn update(&mut self) -> Result<UpdateReport, Error> {
        // A kept kernel can live in the cache (durable) or in `/usr` (current),
        // and the cache alone outlives a `/usr` reaped by an upgrade -- so the
        // candidate set is the union of both, deduplicated by kver.
        let cached_kernels = self.cache.list()?;
        let cached: BTreeSet<String> = cached_kernels.iter().map(|k| k.kver.clone()).collect();
        vlog!("cache: {}", list_or_none(cached.iter().map(String::as_str)));
        let mut known: BTreeMap<String, _> = BTreeMap::new();
        for k in cached_kernels {
            known.insert(k.kver.clone(), k);
        }
        let from_usr = self.source.list()?;
        vlog!("usr:   {}", list_or_none(from_usr.iter().map(|k| k.kver.as_str())));
        for k in from_usr {
            known.entry(k.kver.clone()).or_insert(k);
        }
        let mut kernels: Vec<_> = known.into_values().collect();
        for k in &mut kernels {
            k.booted_ok = self.journal.is_booted_ok(&k.kver)?;
        }
        vlog!(
            "booted-ok: {}",
            list_or_none(kernels.iter().filter(|k| k.booted_ok).map(|k| k.kver.as_str()))
        );

        let running = self.journal.running_kver()?;
        vlog!("running: {}", running.as_deref().unwrap_or("unknown"));
        let tips = self.source.tips()?;
        for (ktype, kver) in &tips {
            vlog!("tip: {ktype} -> {kver}");
        }
        let decision = compute_keep_set(&kernels, running.as_deref(), &tips, &self.cfg);
        for keep in &decision.keep {
            let why: Vec<String> = keep.reasons.iter().map(|r| r.to_string()).collect();
            vlog!("keep {} ({})", keep.kernel.kver, why.join("+"));
        }
        for k in &decision.reap {
            vlog!("reap {}", k.kver);
        }

        let mut report = UpdateReport::default();

        for keep in &decision.keep {
            let kver = &keep.kernel.kver;
            // Copy out of `/usr` into our cache before anything reads it -- this
            // is what lets a kept kernel survive `/usr` being reaped. Skip when
            // already cached (a unique kver pins the bytes).
            if !cached.contains(kver) {
                let arts = self.source.artifacts(kver)?.ok_or_else(|| {
                    Error::Store(format!("{kver} is kept but absent from both the cache and /usr"))
                })?;
                vlog!("{kver}: import from {}", arts.image.display());
                self.cache.import(keep.kernel, &arts)?;
            } else {
                vlog!("{kver}: already in the cache");
            }
            // Make every kept kernel fully resident -- the menu is a promise of
            // bootability, so modules (incl. the overlay for custom/DKMS) are
            // mounted now, not lazily at boot. The host-gen initrd provider also
            // reads its modules from here, so this must precede it.
            self.cache.materialize(kver)?;
            let vmlinuz = self.cache.vmlinuz(kver)?;
            let modules_dir = self.cache.modules_dir(kver)?;
            let initrd = self.initrd.resolve(keep.kernel, &modules_dir)?;
            match &initrd {
                Some(art) => vlog!("{kver}: initrd {}", art.path.display()),
                None => vlog!("{kver}: no initrd (tier none)"),
            }
            self.esp.ensure(keep.kernel, &vmlinuz, initrd.as_ref())?;
            report.kept.push(kver.clone());
        }

        // Default selection. systemd-boot uses `default @saved`, so a user's
        // interactive pick persists in firmware. We only seed the saved default
        // (to the running type's tip) when it is unset, or repair it when the
        // saved entry has been reaped -- never clobbering a still-valid choice.
        if let Some(run) = running.as_deref() {
            let run_type = kernels.iter().find(|k| k.kver == run).map(|k| k.ktype.clone());
            if let Some(t) = run_type {
                let saved = self.esp.default_entry()?;
                let saved_kept =
                    saved.as_deref().is_some_and(|d| decision.keep.iter().any(|kp| kp.kernel.kver == d));
                if saved_kept {
                    vlog!("default: keeping the saved pick {}", saved.as_deref().unwrap_or("--"));
                    report.default = saved;
                } else if let Some(def) = decision
                    .keep
                    .iter()
                    .find(|kp| kp.kernel.ktype == t && kp.reasons.contains(&KeepReason::Tip))
                {
                    vlog!(
                        "default: {} was {}; seeding the {t} tip {}",
                        if saved.is_some() { "saved pick reaped" } else { "unset" },
                        saved.as_deref().unwrap_or("--"),
                        def.kernel.kver
                    );
                    self.esp.set_default(def.kernel)?;
                    report.default = Some(def.kernel.kver.clone());
                } else {
                    vlog!("default: no kept {t} tip to seed from; leaving it alone");
                }
            }
        }

        if running.is_none() {
            vlog!("running kernel unknown: skipping the reap entirely");
            report.gc_skipped = true;
            return Ok(report);
        }

        for k in &decision.reap {
            vlog!("{}: removing from the ESP and evicting from the cache", k.kver);
            self.esp.remove(k)?;
            self.cache.evict(&k.kver)?;
            report.reaped.push(k.kver.clone());
        }

        Ok(report)
    }
}

/// Comma-joined kvers for trace, or `--` when there are none.
fn list_or_none<'a>(items: impl Iterator<Item = &'a str>) -> String {
    let joined = items.collect::<Vec<_>>().join(", ");
    if joined.is_empty() {
        "--".to_string()
    } else {
        joined
    }
}
