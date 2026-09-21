use std::collections::BTreeMap;

use boot_manager::kernel::Kernel;
use boot_manager::policy::{
    choose_default, compute_keep_set, DefaultChoice, KeepDecision, KeepReason, RetentionConfig,
    SavedDefault, SeedReason,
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


/// A saved default under a loader that counts boot attempts -- systemd-boot as
/// boot-manager configures it, and so the default for most of these.
fn saved<'a>(current: Option<&'a str>, seeded: Option<&'a str>) -> SavedDefault<'a> {
    SavedDefault { current, seeded, counted: true }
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
/// It stands even though the tip has moved past it -- that is the whole point
/// of `default @saved`.
#[test]
fn a_deliberate_user_pick_is_never_moved() {
    let kernels = stable_pair();
    let t = tips(&[("stable", "6.18.2-stable")]);
    let d = decide(&kernels, Some("6.18.2-stable"), &t);
    assert_eq!(
        choose_default(&d, Some("stable"), saved(Some("6.18.1-stable"), Some("6.18.2-stable"))),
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
    let choice = choose_default(&d, Some("stable"), saved(Some("6.18.1-stable"), Some("6.18.1-stable")));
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
    let choice = choose_default(&d, Some("stable"), saved(Some("6.18.1-stable"), None));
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
        choose_default(&d, Some("stable"), saved(Some("6.18.2-stable"), Some("6.18.2-stable"))),
        DefaultChoice::Keep("6.18.2-stable")
    );
}

#[test]
fn an_unset_default_is_seeded_with_the_running_types_tip() {
    let kernels = stable_pair();
    let t = tips(&[("stable", "6.18.2-stable")]);
    let d = decide(&kernels, Some("6.18.2-stable"), &t);
    let choice = choose_default(&d, Some("stable"), saved(None, None));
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
    let choice = choose_default(&d, Some("stable"), saved(Some("6.17.0-stable"), Some("6.18.1-stable")));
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
    let choice = choose_default(&d, Some("mainline-debug"), saved(None, None));
    assert_eq!(seeded_kver(choice, SeedReason::Unset), "6.18.2-debug");
}

/// Without boot counting nothing demotes a default that fails to come up, so an
/// unproven tip is not worth the risk -- the GRUB case (`tries = 0`).
#[test]
fn an_uncounted_loader_does_not_advance_onto_an_unbooted_tip() {
    let kernels = vec![
        Kernel::new("6.18.2-stable", "stable", 2), // the new tip, never booted
        Kernel::new("6.18.1-stable", "stable", 1).booted(true),
    ];
    let t = tips(&[("stable", "6.18.2-stable")]);
    let d = decide(&kernels, Some("6.18.1-stable"), &t);
    let state = SavedDefault {
        current: Some("6.18.1-stable"),
        seeded: Some("6.18.1-stable"),
        counted: false,
    };
    assert_eq!(choose_default(&d, Some("stable"), state), DefaultChoice::Keep("6.18.1-stable"));
}

/// ...but once that tip has booted under its own steam, it has proven itself
/// and the default follows -- so an uncounted loader still advances, just later.
#[test]
fn an_uncounted_loader_advances_once_the_tip_has_booted() {
    let kernels = stable_pair(); // both booted
    let t = tips(&[("stable", "6.18.2-stable")]);
    let d = decide(&kernels, Some("6.18.1-stable"), &t);
    let state = SavedDefault {
        current: Some("6.18.1-stable"),
        seeded: Some("6.18.1-stable"),
        counted: false,
    };
    let choice = choose_default(&d, Some("stable"), state);
    assert_eq!(seeded_kver(choice, SeedReason::TipMoved), "6.18.2-stable");
}

/// A compose-time pass has no running kernel, and the build host's saved
/// default is not the image's -- so the answer must be to leave it alone,
/// which is what keeps the manager from ever reading firmware there.
#[test]
fn an_unknown_running_kernel_leaves_the_default_alone() {
    let kernels = stable_pair();
    let t = tips(&[("stable", "6.18.2-stable")]);
    let d = decide(&kernels, None, &t);
    assert_eq!(choose_default(&d, None, saved(None, None)), DefaultChoice::Leave);
    // Even a still-kept saved pick is not reported when nothing is running.
    assert_eq!(choose_default(&d, None, saved(Some("6.18.2-stable"), None)), DefaultChoice::Leave);
}

/// No tip for the running type (the vendor symlink is gone) and the saved pick
/// is dangling: there is nothing trustworthy to seed from, so do nothing rather
/// than guess.
#[test]
fn no_kept_tip_for_the_running_type_leaves_the_default_alone() {
    let kernels = stable_pair();
    let d = decide(&kernels, Some("6.18.2-stable"), &tips(&[]));
    assert_eq!(
        choose_default(&d, Some("stable"), saved(Some("6.17.0-stable"), None)),
        DefaultChoice::Leave
    );
}
