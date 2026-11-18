use std::collections::BTreeMap;

use boot_manager::kernel::Kernel;
use boot_manager::policy::{
    choose_default, choose_trial, compute_keep_set, squeeze, DefaultChoice, KeepDecision, KeepReason,
    RetentionConfig, Saved, SavedDefault, SeedReason,
};

fn tips(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
    pairs.iter().map(|(t, v)| (t.to_string(), v.to_string())).collect()
}

fn kept_kvers(kernels: &[Kernel], running: Option<&str>, t: &BTreeMap<String, String>, x: usize) -> Vec<String> {
    let d = compute_keep_set(kernels, running, t, &RetentionConfig { extra: x });
    let mut v: Vec<String> = d.keep.iter().map(|k| k.kernel.kver.clone()).collect();
    v.sort();
    v
}

#[test]
fn unbooted_extra_flavor_keeps_exactly_its_tip() {
    // The -debug case: installed, current, never booted -> one copy, ever.
    let kernels = vec![
        Kernel::new("6.18.2-stable", "stable", 2).booted(true),
        Kernel::new("6.18.1-stable", "stable", 1).booted(true),
        Kernel::new("6.18.2-debug", "mainline-debug", 2), // never booted
    ];
    let t = tips(&[("stable", "6.18.2-stable"), ("mainline-debug", "6.18.2-debug")]);
    let kept = kept_kvers(&kernels, Some("6.18.2-stable"), &t, 0);
    assert!(kept.contains(&"6.18.2-debug".to_string()));
    // Only the tip of the debug flavor survives; no older debug retained.
    assert_eq!(kept.iter().filter(|k| k.ends_with("-debug")).count(), 1);
}

#[test]
fn booting_the_extra_flavor_lets_history_retain_it() {
    let kernels = vec![
        Kernel::new("6.18.2-debug", "mainline-debug", 2).booted(true),
        Kernel::new("6.18.1-debug", "mainline-debug", 1).booted(true),
    ];
    let t = tips(&[("mainline-debug", "6.18.2-debug")]);
    // X=1: keep tip/last-good (6.18.2) plus one extra booted (6.18.1).
    let kept = kept_kvers(&kernels, Some("6.18.2-debug"), &t, 1);
    assert_eq!(kept.len(), 2);
}

#[test]
fn running_kernel_is_never_reaped_even_if_not_tip() {
    let kernels = vec![
        Kernel::new("6.18.2-stable", "stable", 2).booted(true), // tip
        Kernel::new("6.18.0-stable", "stable", 0).booted(true), // running, old
    ];
    let t = tips(&[("stable", "6.18.2-stable")]);
    let d = compute_keep_set(&kernels, Some("6.18.0-stable"), &t, &RetentionConfig { extra: 0 });
    let running = d.keep.iter().find(|k| k.kernel.kver == "6.18.0-stable").unwrap();
    assert!(running.reasons.contains(&KeepReason::Running));
    assert!(d.reap.is_empty());
}

#[test]
fn extra_knob_bounds_history_depth() {
    let kernels = vec![
        Kernel::new("6.18.4-stable", "stable", 4).booted(true),
        Kernel::new("6.18.3-stable", "stable", 3).booted(true),
        Kernel::new("6.18.2-stable", "stable", 2).booted(true),
        Kernel::new("6.18.1-stable", "stable", 1).booted(true),
    ];
    let t = tips(&[("stable", "6.18.4-stable")]);
    // X=1 -> last-good (4) + 1 extra (3); 2 and 1 reaped.
    let d = compute_keep_set(&kernels, Some("6.18.4-stable"), &t, &RetentionConfig { extra: 1 });
    let reaped: Vec<&str> = d.reap.iter().map(|k| k.kver.as_str()).collect();
    assert_eq!(reaped, vec!["6.18.2-stable", "6.18.1-stable"]);
}

#[test]
fn tip_survives_with_no_boot_history() {
    let kernels = vec![Kernel::new("6.18.2-stable", "stable", 2)]; // never booted
    let t = tips(&[("stable", "6.18.2-stable")]);
    let d = compute_keep_set(&kernels, None, &t, &RetentionConfig { extra: 0 });
    assert_eq!(d.keep.len(), 1);
    assert!(d.keep[0].reasons.contains(&KeepReason::Tip));
    assert!(d.reap.is_empty());
}

// --- default selection ------------------------------------------------------
//
// The rule is pure, so it is exercised here rather than through a fully-wired
// Manager with five fakes: the saved pick wins while it is still kept, the
// running type's tip repairs a dangling one, and an unknown running kernel
// never touches the saved default at all.

fn decide<'a>(kernels: &'a [Kernel], running: Option<&str>, t: &BTreeMap<String, String>) -> KeepDecision<'a> {
    compute_keep_set(kernels, running, t, &RetentionConfig { extra: 1 })
}

fn stable_pair() -> Vec<Kernel> {
    vec![
        Kernel::new("6.18.2-stable", "stable", 2).booted(true),
        Kernel::new("6.18.1-stable", "stable", 1).booted(true),
    ]
}

fn saved<'a>(current: Option<&'a str>, seeded: Option<&'a str>) -> SavedDefault<'a> {
    SavedDefault { saved: current.map_or(Saved::Unset, Saved::Ours), seeded }
}

fn foreign(seeded: Option<&str>) -> SavedDefault<'_> {
    SavedDefault { saved: Saved::Foreign, seeded }
}

/// The upgrade just installed 6.18.2; only 6.18.1 has booted.
fn untried_tip() -> Vec<Kernel> {
    vec![
        Kernel::new("6.18.2-stable", "stable", 2),
        Kernel::new("6.18.1-stable", "stable", 1).booted(true),
    ]
}

fn seeded_kver(choice: DefaultChoice<'_>, want: SeedReason) -> String {
    match choice {
        DefaultChoice::Seed(k, why) => {
            assert_eq!(why, want, "seeded for the wrong reason");
            k.kver.clone()
        }
        other => panic!("expected a seed, got {other:?}"),
    }
}

/// A pick whose kver is not the one we recorded came from a human at the menu.
/// It stands even though the tip has moved past it.
#[test]
fn a_deliberate_user_pick_is_never_moved() {
    let kernels = stable_pair();
    let t = tips(&[("stable", "6.18.2-stable")]);
    let d = decide(&kernels, Some("6.18.2-stable"), &t);
    assert_eq!(
        choose_default(&d, "stable", saved(Some("6.18.1-stable"), Some("6.18.2-stable"))),
        DefaultChoice::Keep("6.18.1-stable")
    );
}

/// Our own seed, with the tip now past it: advance. Without this the saved
/// default freezes on whichever kernel it was first seeded with, and a machine
/// silently reverts to an old kernel after every upgrade.
#[test]
fn our_own_seed_follows_the_tip() {
    let kernels = stable_pair();
    let t = tips(&[("stable", "6.18.2-stable")]);
    let d = decide(&kernels, Some("6.18.2-stable"), &t);
    let choice = choose_default(&d, "stable", saved(Some("6.18.1-stable"), Some("6.18.1-stable")));
    assert_eq!(seeded_kver(choice, SeedReason::TipMoved), "6.18.2-stable");
}

/// No record yet: read as ours (it predates the record, and boot-manager was
/// the only writer). This is what unfreezes installs that upgraded into the
/// record-keeping version.
#[test]
fn an_unrecorded_seed_is_adopted_and_follows_the_tip() {
    let kernels = stable_pair();
    let t = tips(&[("stable", "6.18.2-stable")]);
    let d = decide(&kernels, Some("6.18.2-stable"), &t);
    let choice = choose_default(&d, "stable", saved(Some("6.18.1-stable"), None));
    assert_eq!(seeded_kver(choice, SeedReason::TipMoved), "6.18.2-stable");
}

/// Already on the tip: nothing to do. Guards against a pointless firmware write
/// every single pass.
#[test]
fn a_seed_already_on_the_tip_is_left_alone() {
    let kernels = stable_pair();
    let t = tips(&[("stable", "6.18.2-stable")]);
    let d = decide(&kernels, Some("6.18.2-stable"), &t);
    assert_eq!(
        choose_default(&d, "stable", saved(Some("6.18.2-stable"), Some("6.18.2-stable"))),
        DefaultChoice::Keep("6.18.2-stable")
    );
}

#[test]
fn an_unset_default_is_seeded_with_the_running_types_tip() {
    let kernels = stable_pair();
    let t = tips(&[("stable", "6.18.2-stable")]);
    let d = decide(&kernels, Some("6.18.2-stable"), &t);
    let choice = choose_default(&d, "stable", saved(None, None));
    assert_eq!(seeded_kver(choice, SeedReason::Unset), "6.18.2-stable");
}

/// A dangling pick is repaired whoever wrote it -- a user's included, since the
/// entry it names is gone and honoring it would leave the default pointing at
/// nothing.
#[test]
fn a_dangling_saved_pick_is_repaired_to_the_tip() {
    let kernels = stable_pair();
    let t = tips(&[("stable", "6.18.2-stable")]);
    let d = decide(&kernels, Some("6.18.2-stable"), &t);
    let choice = choose_default(&d, "stable", saved(Some("6.17.0-stable"), Some("6.18.1-stable")));
    assert_eq!(seeded_kver(choice, SeedReason::Reaped), "6.18.2-stable");
}

#[test]
fn the_seed_follows_the_running_type_not_the_other_flavors_tip() {
    let kernels = vec![
        Kernel::new("6.18.2-stable", "stable", 2).booted(true),
        Kernel::new("6.18.2-debug", "mainline-debug", 2).booted(true),
    ];
    let t = tips(&[("stable", "6.18.2-stable"), ("mainline-debug", "6.18.2-debug")]);
    let d = decide(&kernels, Some("6.18.2-debug"), &t);
    let choice = choose_default(&d, "mainline-debug", saved(None, None));
    assert_eq!(seeded_kver(choice, SeedReason::Unset), "6.18.2-debug");
}

/// systemd-boot boots a saved default even after its boot counter is spent,
/// so the default never advances onto a kernel that has yet to boot.
#[test]
fn our_seed_does_not_advance_onto_an_unbooted_tip() {
    let kernels = untried_tip();
    let t = tips(&[("stable", "6.18.2-stable")]);
    let d = decide(&kernels, Some("6.18.1-stable"), &t);
    assert_eq!(
        choose_default(&d, "stable", saved(Some("6.18.1-stable"), Some("6.18.1-stable"))),
        DefaultChoice::Keep("6.18.1-stable")
    );
}

/// ...and once the tip has booted, it has proven itself and the default follows.
#[test]
fn our_seed_advances_once_the_tip_has_booted() {
    let kernels = stable_pair();
    let t = tips(&[("stable", "6.18.2-stable")]);
    let d = decide(&kernels, Some("6.18.2-stable"), &t);
    let choice = choose_default(&d, "stable", saved(Some("6.18.1-stable"), Some("6.18.1-stable")));
    assert_eq!(seeded_kver(choice, SeedReason::TipMoved), "6.18.2-stable");
}

/// An install upgraded from a version that did advance early is left with our
/// own seed on an unproven kernel. It moves back to the one that booted.
#[test]
fn our_seed_on_an_unproven_kernel_moves_back_to_the_last_good() {
    let kernels = untried_tip();
    let t = tips(&[("stable", "6.18.2-stable")]);
    let d = decide(&kernels, Some("6.18.1-stable"), &t);
    let choice = choose_default(&d, "stable", saved(Some("6.18.2-stable"), Some("6.18.2-stable")));
    assert_eq!(seeded_kver(choice, SeedReason::LastGood), "6.18.1-stable");
}

/// A human who pinned the unproven kernel asked for it.
#[test]
fn a_user_pin_on_an_unproven_kernel_stands() {
    let kernels = untried_tip();
    let t = tips(&[("stable", "6.18.2-stable")]);
    let d = decide(&kernels, Some("6.18.1-stable"), &t);
    assert_eq!(
        choose_default(&d, "stable", saved(Some("6.18.2-stable"), Some("6.18.1-stable"))),
        DefaultChoice::Keep("6.18.2-stable")
    );
}

#[test]
fn an_unset_default_with_an_unbooted_tip_seeds_the_last_good() {
    let kernels = untried_tip();
    let t = tips(&[("stable", "6.18.2-stable")]);
    let d = decide(&kernels, Some("6.18.1-stable"), &t);
    let choice = choose_default(&d, "stable", saved(None, None));
    assert_eq!(seeded_kver(choice, SeedReason::Unset), "6.18.1-stable");
}

#[test]
fn a_dangling_pick_with_an_unbooted_tip_is_repaired_to_the_last_good() {
    let kernels = untried_tip();
    let t = tips(&[("stable", "6.18.2-stable")]);
    let d = decide(&kernels, Some("6.18.1-stable"), &t);
    let choice = choose_default(&d, "stable", saved(Some("6.17.0-stable"), None));
    assert_eq!(seeded_kver(choice, SeedReason::Reaped), "6.18.1-stable");
}

/// Nothing of this type has ever booted -- a fresh image -- so the unproven tip
/// is the only thing to name.
#[test]
fn with_nothing_booted_an_unset_default_falls_back_to_the_tip() {
    let kernels = vec![Kernel::new("6.18.2-stable", "stable", 2)];
    let t = tips(&[("stable", "6.18.2-stable")]);
    let d = decide(&kernels, Some("6.18.2-stable"), &t);
    let choice = choose_default(&d, "stable", saved(None, None));
    assert_eq!(seeded_kver(choice, SeedReason::Unset), "6.18.2-stable");
}

/// The last good of *another* flavor is no fallback for this one.
#[test]
fn the_last_good_is_drawn_from_the_running_type_only() {
    let kernels = vec![
        Kernel::new("6.18.2-stable", "stable", 2),
        Kernel::new("6.18.2-debug", "mainline-debug", 2).booted(true),
    ];
    let t = tips(&[("stable", "6.18.2-stable"), ("mainline-debug", "6.18.2-debug")]);
    let d = decide(&kernels, Some("6.18.2-stable"), &t);
    let choice = choose_default(&d, "stable", saved(None, None));
    assert_eq!(seeded_kver(choice, SeedReason::Unset), "6.18.2-stable");
}

/// No tip for the running type (the vendor symlink is gone) and the saved pick
/// is dangling: there is nothing trustworthy to seed from, so do nothing rather
/// than guess.
#[test]
fn no_kept_tip_for_the_running_type_leaves_the_default_alone() {
    let kernels = stable_pair();
    let d = decide(&kernels, Some("6.18.2-stable"), &tips(&[]));
    assert_eq!(
        choose_default(&d, "stable", saved(Some("6.17.0-stable"), None)),
        DefaultChoice::Leave
    );
}

/// No tip for the running type, but the saved pick is still kept: it stands.
#[test]
fn no_kept_tip_keeps_a_still_kept_saved_pick() {
    let kernels = stable_pair();
    let d = decide(&kernels, Some("6.18.2-stable"), &tips(&[]));
    assert_eq!(
        choose_default(&d, "stable", saved(Some("6.18.1-stable"), None)),
        DefaultChoice::Keep("6.18.1-stable")
    );
}

fn trial<'a>(d: &KeepDecision<'a>, s: SavedDefault<'_>) -> Option<String> {
    let choice = choose_default(d, "stable", s);
    choose_trial(d, "stable", s, &choice).map(|k| k.kver.clone())
}

#[test]
fn an_unbooted_tip_is_tried_while_our_default_stays_put() {
    let kernels = untried_tip();
    let t = tips(&[("stable", "6.18.2-stable")]);
    let d = decide(&kernels, Some("6.18.1-stable"), &t);
    let s = saved(Some("6.18.1-stable"), Some("6.18.1-stable"));
    assert_eq!(trial(&d, s).as_deref(), Some("6.18.2-stable"));
    // An unrecorded default reads as ours, so it is tried the same way.
    assert_eq!(trial(&d, saved(Some("6.18.1-stable"), None)).as_deref(), Some("6.18.2-stable"));
}

#[test]
fn a_seeded_last_good_still_tries_the_tip() {
    let kernels = untried_tip();
    let t = tips(&[("stable", "6.18.2-stable")]);
    let d = decide(&kernels, Some("6.18.1-stable"), &t);
    assert_eq!(trial(&d, saved(None, None)).as_deref(), Some("6.18.2-stable"));
}

#[test]
fn a_booted_tip_needs_no_trial() {
    let kernels = stable_pair();
    let t = tips(&[("stable", "6.18.2-stable")]);
    let d = decide(&kernels, Some("6.18.1-stable"), &t);
    assert_eq!(trial(&d, saved(Some("6.18.1-stable"), Some("6.18.1-stable"))), None);
}

#[test]
fn a_user_pin_is_not_overridden_by_a_trial() {
    let kernels = untried_tip();
    let t = tips(&[("stable", "6.18.2-stable")]);
    let d = decide(&kernels, Some("6.18.1-stable"), &t);
    assert_eq!(trial(&d, saved(Some("6.18.1-stable"), Some("6.18.0-stable"))), None);
}

/// Mid-trial: the tip is running, not yet marked good. Arming it again would
/// spend another try for nothing.
#[test]
fn a_running_tip_is_not_armed_again() {
    let kernels = untried_tip();
    let t = tips(&[("stable", "6.18.2-stable")]);
    let d = decide(&kernels, Some("6.18.2-stable"), &t);
    assert_eq!(trial(&d, saved(Some("6.18.1-stable"), Some("6.18.1-stable"))), None);
}

/// With nothing proven the tip already is the default; a one-shot adds nothing.
#[test]
fn a_tip_that_is_already_the_default_is_not_tried() {
    let kernels = vec![Kernel::new("6.18.2-stable", "stable", 2), Kernel::new("6.18.1-stable", "stable", 1)];
    let t = tips(&[("stable", "6.18.2-stable")]);
    let d = decide(&kernels, Some("6.18.1-stable"), &t);
    assert_eq!(trial(&d, saved(None, None)), None);
}


/// Another OS's entry, put there by a human or another tool: never ours, so it
/// stands even with our record naming something else.
#[test]
fn a_foreign_default_is_left_alone() {
    let kernels = stable_pair();
    let t = tips(&[("stable", "6.18.2-stable")]);
    let d = decide(&kernels, Some("6.18.2-stable"), &t);
    assert_eq!(choose_default(&d, "stable", foreign(Some("6.18.1-stable"))), DefaultChoice::Leave);
    assert_eq!(choose_default(&d, "stable", foreign(None)), DefaultChoice::Leave);
}

#[test]
fn a_foreign_default_suppresses_the_trial() {
    let kernels = untried_tip();
    let t = tips(&[("stable", "6.18.2-stable")]);
    let d = decide(&kernels, Some("6.18.1-stable"), &t);
    assert_eq!(trial(&d, foreign(None)), None);
}

/// These strings are what `-v` prints for each decision.
#[test]
fn reasons_render_for_the_trace() {
    let keep: Vec<String> =
        [KeepReason::Running, KeepReason::Tip, KeepReason::LastGood, KeepReason::Extra].map(|r| r.to_string()).into();
    assert_eq!(keep, ["running", "tip", "last-good", "extra"]);
    let seed: Vec<String> =
        [SeedReason::Unset, SeedReason::Reaped, SeedReason::TipMoved, SeedReason::LastGood].map(|r| r.to_string()).into();
    assert_eq!(seed, ["unset", "saved pick reaped", "tip moved", "last good moved"]);
}

#[test]
fn retention_keeps_one_extra_by_default() {
    assert_eq!(RetentionConfig::default().extra, 1);
}

#[test]
fn squeeze_gives_up_the_oldest_extra_only_kernel() {
    let kernels = vec![
        Kernel::new("6.18.3-stable", "stable", 3),
        Kernel::new("6.18.2-stable", "stable", 2).booted(true),
        Kernel::new("6.18.1-stable", "stable", 1).booted(true),
        Kernel::new("6.18.0-stable", "stable", 0).booted(true),
        Kernel::new("6.17.9-stable", "stable", 9).booted(true),
    ];
    let t = tips(&[("stable", "6.18.3-stable")]);
    // Running an old kernel that `extra` would also keep: it must never go.
    let mut d = compute_keep_set(&kernels, Some("6.18.0-stable"), &t, &RetentionConfig { extra: 3 });
    let order: Vec<_> = std::iter::from_fn(|| squeeze(&mut d).map(|k| k.kver.clone())).collect();

    assert_eq!(order, ["6.18.1-stable", "6.18.2-stable"]);
    let mut left: Vec<_> = d.keep.iter().map(|k| k.kernel.kver.as_str()).collect();
    left.sort();
    // tip, running, last-good (release 9) stay.
    assert_eq!(left, ["6.17.9-stable", "6.18.0-stable", "6.18.3-stable"]);
    assert!(d.reap.iter().any(|k| k.kver == "6.18.1-stable"));
    assert!(d.reap.iter().any(|k| k.kver == "6.18.2-stable"));
}
