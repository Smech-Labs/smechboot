use std::collections::BTreeMap;

use boot_manager::kernel::Kernel;
use boot_manager::policy::{compute_keep_set, KeepReason, RetentionConfig};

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
