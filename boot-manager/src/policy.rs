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
    /// The saved pick stands: honor it, write nothing.
    Keep(&'a str),
    /// Seed the saved default to this kernel.
    Seed(&'a Kernel, SeedReason),
    /// Nothing to seed from; leave whatever is there alone.
    Leave,
}

/// Why [`DefaultChoice::Seed`] was chosen -- reported so a pass can say which
/// of the three it did rather than leaving the operator to infer it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SeedReason {
    /// Nothing was saved yet.
    Unset,
    /// The saved pick is no longer in the keep-set.
    Reaped,
    /// The saved pick is still ours, and the tip has moved past it.
    TipMoved,
}

impl std::fmt::Display for SeedReason {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            SeedReason::Unset => "unset",
            SeedReason::Reaped => "saved pick reaped",
            SeedReason::TipMoved => "tip moved",
        })
    }
}

/// What the caller knows about the saved default going into [`choose_default`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SavedDefault<'a> {
    /// The loader's saved pick, as a kver; None when unset.
    pub current: Option<&'a str>,
    /// The kver boot-manager recorded the last time it set the default; None
    /// when it never has, or when the record predates this field.
    pub seeded: Option<&'a str>,
    /// Whether the loader counts boot attempts and demotes a default that
    /// fails, which is what makes advancing onto an unproven kernel safe.
    pub counted: bool,
}

/// Choose the saved default entry.
///
/// Two writers share one firmware variable: a deliberate menu pick (systemd-boot
/// `d` under `default @saved`) and boot-manager's own seed. The value alone
/// cannot say which wrote it, so [`SavedDefault::seeded`] is the tie-breaker --
/// the kver recorded when boot-manager last set it. Equal means the pick is
/// still ours and may follow the tip; different means a human moved it, and it
/// is then left alone until the entry it names is reaped.
///
/// An absent record reads as ours: it predates the record, and every such value
/// was seeded by boot-manager, which until then was the only writer in the
/// ordinary flow. The alternative -- freezing every existing install on the
/// kernel it happened to be seeded with -- is the failure this rule exists to
/// undo. A deliberate pick made before the record survives one pass at most,
/// and re-pinning it makes it stick for good.
///
/// Advancing onto a kernel that has never booted is only safe where the loader
/// counts attempts ([`SavedDefault::counted`]); without counting there is no
/// fallback, so the tip must have booted successfully at least once first.
///
/// Seeding always targets the tip of the *running* kernel's type, so neither a
/// repair nor an advance moves the user off the flavor they are on.
///
/// `running_ktype` is None when the running kernel is unknown or is not among
/// the candidates, which leaves the default untouched.
pub fn choose_default<'a>(
    decision: &KeepDecision<'a>,
    running_ktype: Option<&str>,
    saved: SavedDefault<'a>,
) -> DefaultChoice<'a> {
    let Some(ktype) = running_ktype else {
        return DefaultChoice::Leave;
    };
    let tip = decision
        .keep
        .iter()
        .find(|kp| kp.kernel.ktype == ktype && kp.reasons.contains(&KeepReason::Tip))
        .map(|kp| kp.kernel);
    let seed = |reason| tip.map_or(DefaultChoice::Leave, |k| DefaultChoice::Seed(k, reason));

    let Some(current) = saved.current else {
        return seed(SeedReason::Unset);
    };
    if !decision.keep.iter().any(|kp| kp.kernel.kver == current) {
        return seed(SeedReason::Reaped);
    }
    let ours = saved.seeded.is_none_or(|s| s == current);
    match tip {
        Some(k) if ours && k.kver != current && (saved.counted || k.booted_ok) => {
            DefaultChoice::Seed(k, SeedReason::TipMoved)
        }
        _ => DefaultChoice::Keep(current),
    }
}
