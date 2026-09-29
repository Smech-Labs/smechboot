//! Keep-set and default-choice invariants over every small input: up to four
//! kernels across two types, every booted/running/tip combination. Exhaustive
//! rather than sampled, and dependency-free.

use std::collections::BTreeMap;

use boot_manager::kernel::Kernel;
use boot_manager::policy::{
    choose_default, choose_trial, compute_keep_set, DefaultChoice, KeepReason, RetentionConfig,
    Saved, SavedDefault, SeedReason,
};

const TYPES: [&str; 2] = ["a", "b"];

/// Every kernel set of up to four kernels: each one's type and booted flag.
fn kernel_sets() -> Vec<Vec<Kernel>> {
    let mut out = Vec::new();
    for n in 0..=4u32 {
        for bits in 0..(1u32 << (2 * n)) {
            out.push(
                (0..n)
                    .map(|i| {
                        let ktype = TYPES[(bits >> (2 * i) & 1) as usize];
                        Kernel::new(format!("k{i}"), ktype, u64::from(i)).booted(bits >> (2 * i + 1) & 1 == 1)
                    })
                    .collect(),
            );
        }
    }
    out
}

/// Every tip assignment: per type, no tip or any kernel of that type.
fn tip_sets(kernels: &[Kernel]) -> Vec<BTreeMap<String, String>> {
    let mut out = vec![BTreeMap::new()];
    for t in TYPES {
        let mut next = Vec::new();
        for base in &out {
            next.push(base.clone());
            for k in kernels.iter().filter(|k| k.ktype == t) {
                let mut m = base.clone();
                m.insert(t.to_string(), k.kver.clone());
                next.push(m);
            }
        }
        out = next;
    }
    out
}

fn each_case(mut f: impl FnMut(&[Kernel], Option<&str>, &BTreeMap<String, String>, usize)) {
    for kernels in kernel_sets() {
        let runnings: Vec<Option<String>> =
            std::iter::once(None).chain(kernels.iter().map(|k| Some(k.kver.clone()))).collect();
        for tips in tip_sets(&kernels) {
            for running in &runnings {
                for extra in 0..=2 {
                    f(&kernels, running.as_deref(), &tips, extra);
                }
            }
        }
    }
}

#[test]
fn the_keep_set_partitions_its_input_and_keeps_what_it_must() {
    let mut cases = 0;
    each_case(|kernels, running, tips, extra| {
        cases += 1;
        let d = compute_keep_set(kernels, running, tips, &RetentionConfig { extra });
        let mut seen: Vec<&str> =
            d.keep.iter().map(|k| k.kernel.kver.as_str()).chain(d.reap.iter().map(|k| k.kver.as_str())).collect();
        seen.sort();
        let mut want: Vec<&str> = kernels.iter().map(|k| k.kver.as_str()).collect();
        want.sort();
        assert_eq!(seen, want, "keep and reap must partition the input");

        for k in &d.reap {
            assert_ne!(Some(k.kver.as_str()), running, "running reaped: {kernels:?}");
            assert!(!tips.values().any(|t| *t == k.kver), "tip reaped: {kernels:?} {tips:?}");
            // A reaped booted kernel is older than 1+extra booted ones of its type.
            if k.booted_ok {
                let newer = kernels
                    .iter()
                    .filter(|o| o.ktype == k.ktype && o.booted_ok && o.release > k.release)
                    .count();
                assert!(newer > extra, "booted history cut short: {k:?} in {kernels:?}, extra {extra}");
            }
        }
        for t in TYPES {
            let history = d
                .keep
                .iter()
                .filter(|kp| kp.kernel.ktype == t)
                .filter(|kp| kp.reasons.iter().any(|r| matches!(r, KeepReason::LastGood | KeepReason::Extra)))
                .count();
            assert!(history <= 1 + extra, "history over budget for {t}: {kernels:?}");
        }
        assert!(d.keep.iter().all(|kp| !kp.reasons.is_empty()));
    });
    assert!(cases > 10_000, "the enumeration shrank: {cases}");
}

#[test]
fn the_default_is_never_moved_onto_an_unproven_kernel_or_off_someone_elses_pick() {
    each_case(|kernels, running, tips, extra| {
        if extra != 1 {
            return;
        }
        let Some(run) = running.and_then(|r| kernels.iter().find(|k| k.kver == r)) else {
            return;
        };
        let d = compute_keep_set(kernels, running, tips, &RetentionConfig { extra });
        let ktype = run.ktype.as_str();
        let proven_kept = d.keep.iter().any(|kp| kp.kernel.ktype == ktype && kp.kernel.booted_ok);

        let mut currents: Vec<Saved<'_>> = vec![Saved::Unset, Saved::Foreign, Saved::Ours("gone")];
        currents.extend(kernels.iter().map(|k| Saved::Ours(k.kver.as_str())));
        let mut seededs: Vec<Option<&str>> = vec![None, Some("gone")];
        seededs.extend(kernels.iter().map(|k| Some(k.kver.as_str())));

        for &saved in &currents {
            for &seeded in &seededs {
                let s = SavedDefault { saved, seeded };
                let choice = choose_default(&d, ktype, s);
                let ctx = || format!("{kernels:?} run={run:?} tips={tips:?} {s:?} -> {choice:?}");
                match &choice {
                    DefaultChoice::Seed(k, why) => {
                        assert!(d.keep.iter().any(|kp| kp.kernel.kver == k.kver), "seeded outside keep: {}", ctx());
                        assert_eq!(k.ktype, ktype, "seeded another flavor: {}", ctx());
                        if proven_kept {
                            assert!(k.booted_ok, "seeded an unproven kernel: {}", ctx());
                        }
                        if matches!(why, SeedReason::TipMoved | SeedReason::LastGood) {
                            assert!(s.ours(), "moved a pick that is not ours: {}", ctx());
                        }
                        assert!(saved != Saved::Foreign, "overwrote a foreign pick: {}", ctx());
                    }
                    DefaultChoice::Keep(c) => assert_eq!(saved, Saved::Ours(c), "{}", ctx()),
                    DefaultChoice::Leave => {}
                }

                if let Some(t) = choose_trial(&d, ktype, s, &choice) {
                    assert!(!t.booted_ok, "trial of a proven kernel: {}", ctx());
                    assert_ne!(t.kver, run.kver, "trial of the running kernel: {}", ctx());
                    assert_eq!(tips.get(ktype), Some(&t.kver), "trial of a non-tip: {}", ctx());
                    // A seed makes the default ours; otherwise it must already be.
                    let ours_now = s.ours() || matches!(choice, DefaultChoice::Seed(..));
                    assert!(ours_now, "trial over someone else's pick: {}", ctx());
                    let target = match &choice {
                        DefaultChoice::Seed(k, _) => k.kver.as_str(),
                        DefaultChoice::Keep(c) => c,
                        DefaultChoice::Leave => panic!("trial with no default: {}", ctx()),
                    };
                    assert_ne!(target, t.kver, "trial of the default itself: {}", ctx());
                }
            }
        }
    });
}
