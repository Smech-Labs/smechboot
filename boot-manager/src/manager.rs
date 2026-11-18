//! Orchestration: wire the seams to the keep-set and run an update pass.

use std::collections::{BTreeMap, BTreeSet};

use crate::esp::{DefaultEntry, EspWriter};
use crate::initrd::InitrdProvider;
use crate::journal::BootJournal;
use crate::kernel::Kernel;
use crate::policy::{
    choose_default, choose_trial, compute_keep_set, squeeze, DefaultChoice, KeepDecision, KeepReason,
    RetentionConfig, SavedDefault,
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
    /// Kept kernels whose initrd was rebuilt on request.
    pub regenerated: Vec<String>,
    /// The unproven tip armed to boot once on the next start.
    pub trial: Option<String>,
    /// The tip that would have been armed, and why the firmware's variables
    /// were out of reach.
    pub trial_unsaved: Option<(String, String)>,
    /// Kernels kept only by `extra`, given up because the ESP had no room.
    pub squeezed: Vec<String>,
    /// True when the running kernel was unknown, so reaping was skipped.
    pub gc_skipped: bool,
}

/// Every candidate kernel with its boot marker, the running kver, and which of
/// the candidates are already cached.
struct Survey {
    kernels: Vec<Kernel>,
    running: Option<String>,
    cached: BTreeSet<String>,
}

pub struct Manager<Src, Cache, E, I, J> {
    source: Src,
    cache: Cache,
    esp: E,
    initrd: I,
    journal: J,
    cfg: RetentionConfig,
    regenerate_initrds: bool,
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
        Manager { source, cache, esp, initrd, journal, cfg, regenerate_initrds: false }
    }

    /// Have `update` rebuild every kept kernel's initrd instead of reusing the
    /// cached one: the cache key covers the kver and the generator template,
    /// not the generator's own tooling or config.
    pub fn regenerate_initrds(mut self, yes: bool) -> Self {
        self.regenerate_initrds = yes;
        self
    }

    /// The cache backend, for the caller to inspect after a pass.
    pub fn cache(&self) -> &Cache {
        &self.cache
    }

    /// One reconcile pass: copy every kept kernel out of `/usr` into the cache
    /// and onto the ESP, then -- only if the running kernel is known -- reap
    /// everything outside the keep-set from both the ESP and the cache. `/usr`
    /// is never touched.
    ///
    /// Reaped entries leave the ESP before any kept kernel is copied, so a new
    /// tip gets the room the reap frees. When it still does not fit, kernels
    /// kept only by `extra` are given up, oldest first.
    pub fn update(&mut self) -> Result<UpdateReport, Error> {
        let Survey { kernels, running, cached } = self.survey()?;
        let tips = self.source.tips()?;
        for (ktype, kver) in &tips {
            vlog!("tip: {ktype} -> {kver}");
        }
        let mut decision = compute_keep_set(&kernels, running.as_deref(), &tips, &self.cfg);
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
        let may_reap = running.is_some();
        if may_reap {
            for k in &decision.reap {
                vlog!("{}: removing from the ESP", k.kver);
                self.esp.remove(k)?;
            }
        }

        for keep in decision.keep.clone() {
            let kver = &keep.kernel.kver;
            if report.squeezed.contains(kver) {
                continue;
            }
            // Copy out of `/usr` into our cache before anything reads it -- this
            // is what lets a kept kernel survive `/usr` being reaped. Skip when
            // already cached (a unique kver pins the bytes).
            if !cached.contains(kver) {
                let arts = self.source.artifacts(kver)?.ok_or_else(|| {
                    Error::Store(format!("{kver} is kept but absent from both the cache and /usr"))
                })?;
                vlog!("{kver}: import from {}", arts.image.display());
                self.cache.import(keep.kernel, &arts)?;
            } else if let Some(arts) = self.source.artifacts(kver)?.filter(|a| a.devel.is_some()) {
                // A devel image can arrive after its kernel was first imported
                // (a dev package installed later); import copies only what the
                // cache still lacks.
                vlog!("{kver}: already in the cache, import devel from /usr");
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
            let kmoddir = self.cache.kmoddir(kver)?;
            let initrd = if self.regenerate_initrds {
                vlog!("{kver}: regenerating its initrd");
                self.initrd.regenerate(keep.kernel, &kmoddir)?
            } else {
                self.initrd.resolve(keep.kernel, &kmoddir)?
            };
            if self.regenerate_initrds && initrd.as_ref().is_some_and(|a| a.fresh) {
                report.regenerated.push(kver.clone());
            }
            match &initrd {
                Some(art) => vlog!("{kver}: initrd {}", art.path.display()),
                None => vlog!("{kver}: no initrd (tier none)"),
            }
            loop {
                let why = match self.esp.ensure(keep.kernel, &vmlinuz, initrd.as_ref()) {
                    Ok(()) => {
                        report.kept.push(kver.clone());
                        break;
                    }
                    // A compose-time pass has no running kernel to measure
                    // `extra` against, and an ESP too small for one kernel
                    // is a sizing mistake to report, not to paper over.
                    Err(Error::EspFull(why)) if may_reap => why,
                    Err(e) => return Err(e),
                };
                let Some(victim) = squeeze(&mut decision) else {
                    return Err(Error::EspFull(why));
                };
                vlog!("{}: giving it up, {why}", victim.kver);
                self.esp.remove(victim)?;
                report.kept.retain(|k| *k != victim.kver);
                report.squeezed.push(victim.kver.clone());
                if victim.kver == *kver {
                    break;
                }
            }
        }

        self.apply_default(&decision, &mut report, true)?;

        if !may_reap {
            vlog!("running kernel unknown: skipping the reap entirely");
            report.gc_skipped = true;
            return Ok(report);
        }

        for k in &decision.reap {
            vlog!("{}: evicting from the cache", k.kver);
            self.cache.evict(&k.kver)?;
            if !report.squeezed.contains(&k.kver) {
                report.reaped.push(k.kver.clone());
            }
        }
        // After the reap, so a failed eviction above keeps its initrds too.
        let keep: BTreeSet<String> =
            decision.keep.iter().map(|k| k.kernel.kver.clone()).collect();
        self.initrd.retain(&keep)?;

        Ok(report)
    }

    /// Reconsider the saved default alone: no copies, no reap, no one-shot.
    /// Run after a boot is marked good, since `update` runs only when a kernel
    /// is installed and would otherwise leave a tip that just proved itself
    /// off the default until the next install.
    pub fn settle_default(&mut self) -> Result<UpdateReport, Error> {
        let Survey { kernels, running, .. } = self.survey()?;
        let tips = self.source.tips()?;
        let decision = compute_keep_set(&kernels, running.as_deref(), &tips, &self.cfg);
        let mut report = UpdateReport::default();
        self.apply_default(&decision, &mut report, false)?;
        Ok(report)
    }

    fn survey(&self) -> Result<Survey, Error> {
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
            k.local_modules = self.cache.local_modules(&k.kver)?;
            if let Some(fp) = &k.local_modules {
                vlog!("{}: locally built modules, fingerprint {fp}", k.kver);
            }
        }
        vlog!(
            "booted-ok: {}",
            list_or_none(kernels.iter().filter(|k| k.booted_ok).map(|k| k.kver.as_str()))
        );
        let running = self.journal.running_kver()?;
        vlog!("running: {}", running.as_deref().unwrap_or("unknown"));
        Ok(Survey { kernels, running, cached })
    }

    /// The rule itself lives in policy; this only reads the saved pick and
    /// applies the answer. Skipped entirely when the running kernel is not a
    /// candidate -- which is also what keeps a compose-time pass from ever
    /// touching the build host's firmware.
    fn apply_default(
        &mut self,
        decision: &KeepDecision<'_>,
        report: &mut UpdateReport,
        arm_trial: bool,
    ) -> Result<(), Error> {
        let Some(t) = decision
            .keep
            .iter()
            .find(|kp| kp.reasons.contains(&KeepReason::Running))
            .map(|kp| kp.kernel.ktype.clone())
        else {
            return Ok(());
        };
        let entry = self.esp.default_entry()?;
        let seeded = self.journal.seeded_default()?;
        let state = SavedDefault { saved: entry.as_saved(), seeded: seeded.as_deref() };
        let choice = choose_default(decision, &t, state);
        match &choice {
            DefaultChoice::Keep(d) => {
                vlog!("default: keeping the saved pick {d}");
                report.default = Some(d.to_string());
            }
            DefaultChoice::Seed(k, reason) => {
                let was = match &entry {
                    DefaultEntry::Ours(d) | DefaultEntry::Foreign(d) => format!(" (was {d})"),
                    DefaultEntry::Unset => String::new(),
                };
                vlog!("default: {reason}{was}; seeding {}", k.kver);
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
            DefaultChoice::Leave => match &entry {
                DefaultEntry::Foreign(id) => vlog!("default: {id} is not ours; leaving it alone"),
                _ => vlog!("default: no kept {t} tip to seed from; leaving it alone"),
            },
        }

        if !arm_trial {
            return Ok(());
        }
        let Some(tip) = choose_trial(decision, &t, state, &choice) else {
            return Ok(());
        };
        vlog!("trial: {} has yet to boot; arming it for the next start", tip.kver);
        match self.esp.arm_trial(tip) {
            Ok(true) => report.trial = Some(tip.kver.clone()),
            Ok(false) => {}
            Err(Error::EfiVarsUnavailable(why)) => {
                vlog!("trial: not armed, {why}");
                report.trial_unsaved = Some((tip.kver.clone(), why));
            }
            Err(e) => return Err(e),
        }
        Ok(())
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
