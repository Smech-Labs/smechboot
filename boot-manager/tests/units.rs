//! The shipped systemd units, checked for the ordering trap that put a guest
//! into emergency mode.
//!
//! `boot-manager-modules.service` has to run before anything asks for a module
//! by name, which means before udev's coldplug trigger. Anything it orders
//! itself *after* is therefore also ordered before coldplug -- and
//! `local-fs.target` is not, because a mount named by LABEL= (the ESP, on a
//! composed disk image) resolves to a device unit that only coldplug can
//! produce. Ordering after the target while ordering before coldplug is a
//! cycle; systemd breaks it by letting the device job time out after 90s,
//! which fails the mount, fails local-fs.target, and reaches emergency.target.
//!
//! The dependency the unit actually needs is the mount carrying its state
//! directory, which `RequiresMountsFor=` names directly.

use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;

/// Every `[Unit]` key in a shipped unit, values split the way systemd splits
/// them: repeated keys accumulate, and one key may list several words.
fn unit_section(name: &str) -> BTreeMap<String, Vec<String>> {
    // tests run with CARGO_MANIFEST_DIR = <repo>/boot-manager; systemd/ is a sibling.
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../systemd").join(name);
    let body = fs::read_to_string(&path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()));

    let mut out: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut in_unit = false;
    for line in body.lines().map(str::trim) {
        if line.starts_with('#') || line.is_empty() {
            continue;
        }
        if line.starts_with('[') {
            in_unit = line == "[Unit]";
            continue;
        }
        if !in_unit {
            continue;
        }
        let Some((key, value)) = line.split_once('=') else { continue };
        out.entry(key.trim().to_string())
            .or_default()
            .extend(value.split_whitespace().map(str::to_string));
    }
    out
}

fn units() -> Vec<(&'static str, BTreeMap<String, Vec<String>>)> {
    ["boot-manager-modules.service", "boot-manager-report-booted.service"]
        .into_iter()
        .map(|n| (n, unit_section(n)))
        .collect()
}

fn lists(unit: &BTreeMap<String, Vec<String>>, key: &str, value: &str) -> bool {
    unit.get(key).is_some_and(|v| v.iter().any(|w| w == value))
}

/// The cycle itself: nothing may sit between local-fs.target and coldplug.
#[test]
fn nothing_orders_after_local_fs_and_before_coldplug() {
    for (name, unit) in units() {
        if !lists(&unit, "Before", "systemd-udev-trigger.service") {
            continue;
        }
        for key in ["After", "Requires", "Wants", "BindsTo", "Requisite"] {
            assert!(
                !lists(&unit, key, "local-fs.target"),
                "{name}: {key}=local-fs.target while Before=systemd-udev-trigger.service -- \
                 local-fs.target waits on device units coldplug has not produced yet",
            );
        }
    }
}

/// And the dependency that replaced it, which must still cover the default
/// state directory or the unit can run before /var is there.
#[test]
fn modules_unit_requires_the_mount_carrying_its_state_dir() {
    let unit = unit_section("boot-manager-modules.service");
    let paths = unit.get("RequiresMountsFor").map(Vec::as_slice).unwrap_or(&[]);
    assert!(
        paths.iter().any(|p| "/var/lib/boot-manager".starts_with(p.as_str())),
        "boot-manager-modules.service: RequiresMountsFor={paths:?} does not cover \
         the default state directory /var/lib/boot-manager",
    );
}

/// The ordering the unit exists for, kept explicit so a future edit that drops
/// it fails here rather than on a machine with no modules.
#[test]
fn modules_unit_precedes_every_consumer_of_a_module_name() {
    let unit = unit_section("boot-manager-modules.service");
    for consumer in ["systemd-udev-trigger.service", "systemd-modules-load.service"] {
        assert!(lists(&unit, "Before", consumer), "boot-manager-modules.service: no Before={consumer}");
    }
}
