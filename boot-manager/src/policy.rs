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

/// Give up one kernel kept only by the `extra` knob, when the ESP has no room
/// for the whole keep-set: the oldest such kernel moves from `keep` to `reap`
/// and is returned. `extra` is a ceiling, not a promise -- a full ESP must not
/// stop the tip from landing. None when only the mandatory set (running, tip,
/// last-good) is left, which is never given up.
pub fn squeeze<'a>(decision: &mut KeepDecision<'a>) -> Option<&'a Kernel> {
    let i = decision
        .keep
        .iter()
        .enumerate()
        .filter(|(_, kp)| kp.reasons.iter().all(|r| *r == KeepReason::Extra))
        .min_by(|(_, a), (_, b)| {
            (a.kernel.release, &a.kernel.kver).cmp(&(b.kernel.release, &b.kernel.kver))
        })
        .map(|(i, _)| i)?;
    let victim = decision.keep.remove(i).kernel;
    decision.reap.push(victim);
    Some(victim)
}

/// What to do with the saved default boot entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DefaultChoice<'a> {
    /// The saved pick stands: honor it, write nothing.
    Keep(&'a str),
    /// Seed the saved default to this kernel.
    Seed(&'a Kernel, SeedReason),
    /// Nothing to seed from, or a foreign pick; leave whatever is there alone.
    Leave,
}

/// Why [`DefaultChoice::Seed`] was chosen -- reported so a pass can say which
/// it did rather than leaving the operator to infer it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SeedReason {
    /// Nothing was saved yet.
    Unset,
    /// The saved pick is no longer in the keep-set.
    Reaped,
    /// The saved pick is still ours, and the tip has booted past it.
    TipMoved,
    /// The saved pick is still ours but names another kernel than the newest
    /// that has booted, while the tip has yet to.
    LastGood,
}

impl std::fmt::Display for SeedReason {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            SeedReason::Unset => "unset",
            SeedReason::Reaped => "saved pick reaped",
            SeedReason::TipMoved => "tip moved",
            SeedReason::LastGood => "last good moved",
        })
    }
}

/// What the loader's saved default names, as policy sees it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Saved<'a> {
    Unset,
    /// One of our entries, as its kver.
    Ours(&'a str),
    /// An entry outside our token: another OS or installation, put there by
    /// a human or another tool.
    Foreign,
}

/// What the caller knows about the saved default going into [`choose_default`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SavedDefault<'a> {
    pub saved: Saved<'a>,
    /// The kver boot-manager recorded the last time it set the default; None
    /// when it never has, or when the record predates this field.
    pub seeded: Option<&'a str>,
}

impl SavedDefault<'_> {
    /// Whether boot-manager put the saved pick there, and may move it. See
    /// [`choose_default`] for why an absent record reads as ours.
    pub fn ours(&self) -> bool {
        match self.saved {
            Saved::Unset => true,
            Saved::Ours(current) => self.seeded.is_none_or(|s| s == current),
            Saved::Foreign => false,
        }
    }
}

fn running_tip<'d, 'a>(decision: &'d KeepDecision<'a>, ktype: &str) -> Option<&'d Keep<'a>> {
    decision
        .keep
        .iter()
        .find(|kp| kp.kernel.ktype == ktype && kp.reasons.contains(&KeepReason::Tip))
}

/// Choose the saved default entry (DESIGN.md section 6.3). A pick is ours when
/// it matches [`SavedDefault::seeded`] or no record exists; only ours moves, and
/// only onto the running type's proven pick -- the tip once booted, else its
/// last-good, else the tip -- because systemd-boot boots a saved default even
/// after its boot counter is spent.
pub fn choose_default<'a>(
    decision: &KeepDecision<'a>,
    ktype: &str,
    saved: SavedDefault<'a>,
) -> DefaultChoice<'a> {
    let pick = running_tip(decision, ktype).map(|tip| {
        let good = decision.keep.iter().find(|kp| {
            kp.kernel.ktype == ktype && kp.reasons.contains(&KeepReason::LastGood)
        });
        match good {
            Some(good) if !tip.kernel.booted_ok => (good.kernel, SeedReason::LastGood),
            _ => (tip.kernel, SeedReason::TipMoved),
        }
    });
    let seed = |reason| pick.map_or(DefaultChoice::Leave, |(k, _)| DefaultChoice::Seed(k, reason));

    let current = match saved.saved {
        Saved::Unset => return seed(SeedReason::Unset),
        Saved::Foreign => return DefaultChoice::Leave,
        Saved::Ours(current) => current,
    };
    if !decision.keep.iter().any(|kp| kp.kernel.kver == current) {
        return seed(SeedReason::Reaped);
    }
    match pick {
        Some((k, advance)) if saved.ours() && k.kver != current => DefaultChoice::Seed(k, advance),
        _ => DefaultChoice::Keep(current),
    }
}

/// The unbooted tip to boot once through the loader's one-shot entry, while the
/// saved default is ours and names another kernel. Not when the tip is already
/// running: arming it again would only spend another boot-counting try.
pub fn choose_trial<'a>(
    decision: &KeepDecision<'a>,
    ktype: &str,
    saved: SavedDefault<'_>,
    choice: &DefaultChoice<'a>,
) -> Option<&'a Kernel> {
    let tip = running_tip(decision, ktype)?;
    if tip.kernel.booted_ok || tip.reasons.contains(&KeepReason::Running) {
        return None;
    }
    let default = match choice {
        DefaultChoice::Seed(k, _) => k.kver.as_str(),
        DefaultChoice::Keep(d) if saved.ours() => d,
        DefaultChoice::Keep(_) | DefaultChoice::Leave => return None,
    };
    (default != tip.kernel.kver).then_some(tip.kernel)
}
