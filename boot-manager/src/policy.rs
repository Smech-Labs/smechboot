//! The keep-set: which kernels survive a GC pass.
//!
//! Pure function, no I/O. This is the part ported from clr-boot-manager's
//! per-type logic, extended with the configurable "extra older kernels" knob
//! (rule c) that CBM lacks.

use std::collections::BTreeMap;

use crate::kernel::Kernel;

#[derive(Debug, Clone)]
pub struct RetentionConfig {
    /// X: how many additional *previously-booted* kernels to retain per type,
    /// beyond the last-known-good one. `0` keeps only the mandatory set.
    pub extra: usize,
}

impl Default for RetentionConfig {
    fn default() -> Self {
        RetentionConfig { extra: 1 }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeepReason {
    /// (a) the currently running kernel.
    Running,
    /// (d)+(e) the current vendor selection for this type (the "tip"); also the
    /// freshly-installed-but-not-yet-booted kernel.
    Tip,
    /// (b) the most recent successfully-booted kernel of this type.
    LastGood,
    /// (c) an additional older booted kernel retained by the `extra` knob.
    Extra,
}

impl std::fmt::Display for KeepReason {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            KeepReason::Running => "running",
            KeepReason::Tip => "tip",
            KeepReason::LastGood => "last-good",
            KeepReason::Extra => "extra",
        })
    }
}

#[derive(Debug, Clone)]
pub struct Keep<'a> {
    pub kernel: &'a Kernel,
    pub reasons: Vec<KeepReason>,
}

#[derive(Debug, Clone)]
pub struct KeepDecision<'a> {
    pub keep: Vec<Keep<'a>>,
    pub reap: Vec<&'a Kernel>,
}

/// Compute the keep/reap split.
///
/// `running` is the running `uname -r` (None if unknown -- the caller must then
/// refuse to act on `reap`). `tips` maps each type to the kver chosen as its
/// current/default selection.
///
/// Output preserves the input order so a pass is deterministic.
pub fn compute_keep_set<'a>(
    kernels: &'a [Kernel],
    running: Option<&str>,
    tips: &BTreeMap<String, String>,
    cfg: &RetentionConfig,
) -> KeepDecision<'a> {
    let mut reasons: BTreeMap<&'a str, Vec<KeepReason>> = BTreeMap::new();

    let mut add = |kver: &'a str, reason: KeepReason| {
        let slot = reasons.entry(kver).or_default();
        if !slot.contains(&reason) {
            slot.push(reason);
        }
    };

    // (a) running. Key off the matched kernel's own kver so all map keys borrow
    // from `kernels` (lifetime 'a), not from the caller-supplied `running`.
    if let Some(run) = running {
        if let Some(k) = kernels.iter().find(|k| k.kver == run) {
            add(&k.kver, KeepReason::Running);
        }
    }

    // (d)+(e) tips, per type.
    for tip_kver in tips.values() {
        if let Some(k) = kernels.iter().find(|k| &k.kver == tip_kver) {
            add(&k.kver, KeepReason::Tip);
        }
    }

    // (b)+(c) booted history, per type.
    let mut by_type: BTreeMap<&str, Vec<&Kernel>> = BTreeMap::new();
    for k in kernels {
        by_type.entry(k.ktype.as_str()).or_default().push(k);
    }
    for group in by_type.values_mut() {
        group.retain(|k| k.booted_ok);
        group.sort_by_key(|k| std::cmp::Reverse(k.release));
        for (i, k) in group.iter().enumerate() {
            match i {
                0 => add(&k.kver, KeepReason::LastGood),
                n if n <= cfg.extra => add(&k.kver, KeepReason::Extra),
                _ => {}
            }
        }
    }

    let mut keep = Vec::new();
    let mut reap = Vec::new();
    for k in kernels {
        match reasons.remove(k.kver.as_str()) {
            Some(rs) => keep.push(Keep { kernel: k, reasons: rs }),
            None => reap.push(k),
        }
    }

    KeepDecision { keep, reap }
}

/// What to do with the saved default boot entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DefaultChoice<'a> {
    /// The saved pick is still in the keep-set: honor it, write nothing.
    Keep(&'a str),
    /// Seed the saved default to this kernel (unset, or the saved one was reaped).
    Seed(&'a Kernel),
    /// Nothing to seed from; leave whatever is there alone.
    Leave,
}

/// Choose the saved default entry.
///
/// systemd-boot uses `default @saved`, so a user's interactive pick persists in
/// firmware. We only seed it when it is unset, or repair it when the saved entry
/// has been reaped -- never clobbering a still-valid choice. The seed is the tip
/// of the *running* kernel's type, so a repair keeps the user on the flavor they
/// are actually running.
///
/// `running_ktype` is None when the running kernel is unknown or is not among
/// the candidates, which leaves the default untouched.
pub fn choose_default<'a>(
    decision: &KeepDecision<'a>,
    running_ktype: Option<&str>,
    saved: Option<&'a str>,
) -> DefaultChoice<'a> {
    let Some(ktype) = running_ktype else {
        return DefaultChoice::Leave;
    };
    if let Some(d) = saved {
        if decision.keep.iter().any(|kp| kp.kernel.kver == d) {
            return DefaultChoice::Keep(d);
        }
    }
    decision
        .keep
        .iter()
        .find(|kp| kp.kernel.ktype == ktype && kp.reasons.contains(&KeepReason::Tip))
        .map_or(DefaultChoice::Leave, |kp| DefaultChoice::Seed(kp.kernel))
}
