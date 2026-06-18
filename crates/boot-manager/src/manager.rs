//! Orchestration: wire the seams to the keep-set and run an update pass.

use crate::esp::EspWriter;
use crate::journal::BootJournal;
use crate::policy::{compute_keep_set, KeepReason, RetentionConfig};
use crate::store::SliceStore;
use crate::Error;

#[derive(Debug, Default, Clone)]
pub struct UpdateReport {
    pub kept: Vec<String>,
    pub reaped: Vec<String>,
    pub default: Option<String>,
    /// True when the running kernel was unknown, so reaping was skipped.
    pub gc_skipped: bool,
}

pub struct Manager<S, E, J> {
    store: S,
    esp: E,
    journal: J,
    cfg: RetentionConfig,
}

impl<S: SliceStore, E: EspWriter, J: BootJournal> Manager<S, E, J> {
    pub fn new(store: S, esp: E, journal: J, cfg: RetentionConfig) -> Self {
        Manager { store, esp, journal, cfg }
    }

    /// One reconcile pass: ensure all kept kernels are on the ESP, then -- only
    /// if the running kernel is known -- reap everything outside the keep-set
    /// from both the ESP and the slice store.
    pub fn update(&mut self) -> Result<UpdateReport, Error> {
        let mut kernels = self.store.list()?;
        for k in &mut kernels {
            k.booted_ok = self.journal.is_booted_ok(&k.kver)?;
        }

        let running = self.journal.running_kver()?;
        let tips = self.store.tips()?;
        let decision = compute_keep_set(&kernels, running.as_deref(), &tips, &self.cfg);

        let mut report = UpdateReport::default();

        for keep in &decision.keep {
            self.store.reference(keep.kernel)?;
            self.esp.ensure(keep.kernel)?;
            report.kept.push(keep.kernel.kver.clone());
        }

        // Default selection follows the running kernel's type tip when known.
        if let Some(run) = running.as_deref() {
            let run_type = kernels.iter().find(|k| k.kver == run).map(|k| k.ktype.clone());
            if let Some(t) = run_type {
                if let Some(def) = decision
                    .keep
                    .iter()
                    .find(|kp| kp.kernel.ktype == t && kp.reasons.contains(&KeepReason::Tip))
                {
                    self.esp.set_default(def.kernel)?;
                    report.default = Some(def.kernel.kver.clone());
                }
            }
        }

        if running.is_none() {
            report.gc_skipped = true;
            return Ok(report);
        }

        for k in &decision.reap {
            self.esp.remove(k)?;
            self.store.unreference(k)?;
            report.reaped.push(k.kver.clone());
        }

        Ok(report)
    }
}
