use std::collections::BTreeMap;

use boot_manager::kernel::Kernel;
use boot_manager::policy::{
    choose_default, compute_keep_set, DefaultChoice, KeepDecision, KeepReason, RetentionConfig,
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

#[test]
fn a_saved_pick_that_is_still_kept_is_honored() {
    let kernels = stable_pair();
    let t = tips(&[("stable", "6.18.2-stable")]);
    let d = decide(&kernels, Some("6.18.2-stable"), &t);
    // The user picked the older kernel interactively; it is still in the
    // keep-set, so nothing may overwrite that choice.
    assert_eq!(
        choose_default(&d, Some("stable"), Some("6.18.1-stable")),
        DefaultChoice::Keep("6.18.1-stable")
    );
}

#[test]
fn an_unset_default_is_seeded_with_the_running_types_tip() {
    let kernels = stable_pair();
    let t = tips(&[("stable", "6.18.2-stable")]);
    let d = decide(&kernels, Some("6.18.2-stable"), &t);
    match choose_default(&d, Some("stable"), None) {
        DefaultChoice::Seed(k) => assert_eq!(k.kver, "6.18.2-stable"),
        other => panic!("expected a seed, got {other:?}"),
    }
}

#[test]
fn a_dangling_saved_pick_is_repaired_to_the_tip() {
    let kernels = stable_pair();
    let t = tips(&[("stable", "6.18.2-stable")]);
    let d = decide(&kernels, Some("6.18.2-stable"), &t);
    // 6.17.0 was reaped out from under the saved default.
    match choose_default(&d, Some("stable"), Some("6.17.0-stable")) {
        DefaultChoice::Seed(k) => assert_eq!(k.kver, "6.18.2-stable"),
        other => panic!("expected a repair, got {other:?}"),
    }
}

#[test]
fn the_seed_follows_the_running_type_not_the_other_flavors_tip() {
    let kernels = vec![
        Kernel::new("6.18.2-stable", "stable", 2).booted(true),
        Kernel::new("6.18.2-debug", "mainline-debug", 2).booted(true),
    ];
    let t = tips(&[("stable", "6.18.2-stable"), ("mainline-debug", "6.18.2-debug")]);
    let d = decide(&kernels, Some("6.18.2-debug"), &t);
    match choose_default(&d, Some("mainline-debug"), None) {
        DefaultChoice::Seed(k) => assert_eq!(k.kver, "6.18.2-debug"),
        other => panic!("expected the debug tip, got {other:?}"),
    }
}

/// A compose-time pass has no running kernel, and the build host's saved
/// default is not the image's -- so the answer must be to leave it alone,
/// which is what keeps the manager from ever reading firmware there.
#[test]
fn an_unknown_running_kernel_leaves_the_default_alone() {
    let kernels = stable_pair();
    let t = tips(&[("stable", "6.18.2-stable")]);
    let d = decide(&kernels, None, &t);
    assert_eq!(choose_default(&d, None, None), DefaultChoice::Leave);
    // Even a still-kept saved pick is not reported when nothing is running.
    assert_eq!(choose_default(&d, None, Some("6.18.2-stable")), DefaultChoice::Leave);
}

/// No tip for the running type (the vendor symlink is gone) and the saved pick
/// is dangling: there is nothing trustworthy to seed from, so do nothing rather
/// than guess.
#[test]
fn no_kept_tip_for_the_running_type_leaves_the_default_alone() {
    let kernels = stable_pair();
    let d = decide(&kernels, Some("6.18.2-stable"), &tips(&[]));
    assert_eq!(choose_default(&d, Some("stable"), Some("6.17.0-stable")), DefaultChoice::Leave);
}
