//! Orchestration: wire the seams to the keep-set and run an update pass.

use std::collections::{BTreeMap, BTreeSet};

use crate::esp::EspWriter;
use crate::initrd::InitrdProvider;
use crate::journal::BootJournal;
use crate::policy::{
    choose_default, compute_keep_set, DefaultChoice, KeepReason, RetentionConfig, SavedDefault,
};
use crate::store::{KernelCache, KernelSource};
use crate::vlog;
use crate::Error;

#[derive(Debug, Default, Clone)]
pub struct UpdateReport {
    pub kept: Vec<String>,
    pub reaped: Vec<String>,
    pub default: Option<String>,
    /// The tip that would have been seeded as the saved default, and why the
    /// firmware's variables were out of reach. The menu is still complete; the
    /// loader picks by its own ordering.
    pub default_unsaved: Option<(String, String)>,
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

    /// The cache backend, for the caller to inspect after a pass.
    pub fn cache(&self) -> &Cache {
        &self.cache
    }

    /// One reconcile pass: copy every kept kernel out of `/usr` into the cache
    /// and onto the ESP, then -- only if the running kernel is known -- reap
    /// everything outside the keep-set from both the ESP and the cache. `/usr`
    /// is never touched.
    pub fn update(&mut self) -> Result<UpdateReport, Error> {
        // A kept kernel can live in the cache (durable) or in `/usr` (current),
        // and the cache alone outlives a `/usr` reaped by an upgrade -- so the
        // candidate set is the union of both, deduplicated by kver.
        let mut known: BTreeMap<String, _> =
            self.cache.list()?.into_iter().map(|k| (k.kver.clone(), k)).collect();
        let cached: BTreeSet<String> = known.keys().cloned().collect();
        vlog!("cache: {}", list_or_none(cached.iter().map(String::as_str)));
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
            vlog!(
                "keep {} ({})",
                keep.kernel.kver,
                keep.reasons.iter().map(|r| r.to_string()).collect::<Vec<_>>().join("+")
            );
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

        // The rule itself lives in policy; this only reads the saved pick and
        // applies the answer. Skipped entirely when the running kernel is not a
        // candidate -- which is also what keeps a compose-time pass from ever
        // touching the build host's firmware.
        let running_ktype = decision
            .keep
            .iter()
            .find(|kp| kp.reasons.contains(&KeepReason::Running))
            .map(|kp| kp.kernel.ktype.clone());
        if let Some(t) = running_ktype {
            let saved = self.esp.default_entry()?;
            let seeded = self.journal.seeded_default()?;
            let state = SavedDefault {
                current: saved.as_deref(),
                seeded: seeded.as_deref(),
                counted: self.esp.counts_boots(),
            };
            match choose_default(&decision, Some(&t), state) {
                DefaultChoice::Keep(d) => {
                    vlog!("default: keeping the saved pick {d}");
                    report.default = Some(d.to_string());
                }
                DefaultChoice::Seed(k, reason) => {
                    vlog!(
                        "default: {reason}{}; seeding the {t} tip {}",
                        saved.as_deref().map(|d| format!(" (was {d})")).unwrap_or_default(),
                        k.kver
                    );
                    match self.esp.set_default(k) {
                        Ok(()) => {
                            // Only a write that landed is ours to move next
                            // time; a failed one leaves the old record standing.
                            self.journal.record_seeded_default(&k.kver)?;
                            report.default = Some(k.kver.clone());
                        }
                        Err(Error::EfiVarsUnavailable(why)) => {
                            vlog!("default: not saved, {why}");
                            report.default_unsaved = Some((k.kver.clone(), why));
                        }
                        Err(e) => return Err(e),
                    }
                }
                DefaultChoice::Leave => {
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

/// Comma-joined kvers, or `--` when there are none. Shared with the CLI, so the
/// trace and the `update` report render an empty list the same way.
pub fn list_or_none<'a>(items: impl IntoIterator<Item = &'a str>) -> String {
    let joined = items.into_iter().collect::<Vec<_>>().join(", ");
    if joined.is_empty() {
        "--".to_string()
    } else {
        joined
    }
}
