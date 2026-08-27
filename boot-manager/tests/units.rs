//! The shipped systemd units, checked for the ordering traps a unit file can
//! carry silently.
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
//! The dependency a unit here actually needs is the mount carrying the path it
//! writes, which `RequiresMountsFor=` names directly.

use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;

type Section = BTreeMap<String, Vec<String>>;
type Unit = BTreeMap<String, Section>;

fn systemd_dir() -> PathBuf {
    // tests run with CARGO_MANIFEST_DIR = <repo>/boot-manager; systemd/ is a sibling.
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../systemd")
}

/// Every key of a shipped unit, by section, split the way systemd splits them:
/// repeated keys accumulate, and one key may list several words.
fn parse(name: &str) -> Unit {
    let path = systemd_dir().join(name);
    let body = fs::read_to_string(&path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()));

    let mut out = Unit::new();
    let mut section = String::new();
    for line in body.lines().map(str::trim) {
        if line.starts_with('#') || line.is_empty() {
            continue;
        }
        if let Some(name) = line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
            section = name.to_string();
            out.entry(section.clone()).or_default();
            continue;
        }
        let Some((key, value)) = line.split_once('=') else { continue };
        out.entry(section.clone())
            .or_default()
            .entry(key.trim().to_string())
            .or_default()
            .extend(value.split_whitespace().map(str::to_string));
    }
    out
}

/// Every unit the Makefile installs, so a new one is covered by being added.
fn units() -> Vec<(String, Unit)> {
    let mut names: Vec<String> = fs::read_dir(systemd_dir())
        .expect("read systemd/")
        .map(|e| e.expect("dir entry").file_name().to_string_lossy().into_owned())
        .filter(|n| n.ends_with(".service"))
        .collect();
    names.sort();
    assert!(names.len() >= 3, "expected the shipped units, found {names:?}");
    names.into_iter().map(|n| { let u = parse(&n); (n, u) }).collect()
}

fn lists(unit: &Unit, section: &str, key: &str, value: &str) -> bool {
    unit.get(section).and_then(|s| s.get(key)).is_some_and(|v| v.iter().any(|w| w == value))
}

fn values<'u>(unit: &'u Unit, section: &str, key: &str) -> &'u [String] {
    unit.get(section).and_then(|s| s.get(key)).map(Vec::as_slice).unwrap_or(&[])
}

fn covers(unit: &Unit, path: &str) -> bool {
    values(unit, "Unit", "RequiresMountsFor").iter().any(|p| path.starts_with(p.as_str()))
}

/// The cycle itself: nothing may sit between local-fs.target and coldplug.
#[test]
fn nothing_orders_after_local_fs_and_before_coldplug() {
    for (name, unit) in units() {
        if !lists(&unit, "Unit", "Before", "systemd-udev-trigger.service") {
            continue;
        }
        for key in ["After", "Requires", "Wants", "BindsTo", "Requisite"] {
            assert!(
                !lists(&unit, "Unit", key, "local-fs.target"),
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
    let unit = parse("boot-manager-modules.service");
    assert!(
        covers(&unit, "/var/lib/boot-manager"),
        "boot-manager-modules.service: RequiresMountsFor={:?} does not cover \
         the default state directory /var/lib/boot-manager",
        values(&unit, "Unit", "RequiresMountsFor"),
    );
}

/// The ordering the modules unit exists for, kept explicit so a future edit
/// that drops it fails here rather than on a machine with no modules.
#[test]
fn modules_unit_precedes_every_consumer_of_a_module_name() {
    let unit = parse("boot-manager-modules.service");
    for consumer in ["systemd-udev-trigger.service", "systemd-modules-load.service"] {
        assert!(
            lists(&unit, "Unit", "Before", consumer),
            "boot-manager-modules.service: no Before={consumer}",
        );
    }
}

/// `update` writes the keep-set to the ESP and its cache to /var. Naming both
/// mounts is the whole reason it runs from a unit rather than straight from a
/// package trigger, which has no way to say what it needs mounted.
#[test]
fn update_unit_requires_both_mounts_it_writes_to() {
    let unit = parse("boot-manager-update.service");
    for path in ["/boot", "/var/lib/boot-manager"] {
        assert!(
            covers(&unit, path),
            "boot-manager-update.service: RequiresMountsFor={:?} does not cover {path}",
            values(&unit, "Unit", "RequiresMountsFor"),
        );
    }
}

/// Type=oneshot is what disables TimeoutStartSec (systemd.service(5)); on any
/// other type the manager default applies and would SIGTERM an import midway.
#[test]
fn update_unit_has_no_start_timeout() {
    let unit = parse("boot-manager-update.service");
    assert_eq!(values(&unit, "Service", "Type"), ["oneshot"]);
    let timeout = values(&unit, "Service", "TimeoutStartSec");
    assert!(
        timeout.is_empty() || timeout == ["infinity"],
        "boot-manager-update.service: TimeoutStartSec={timeout:?} reintroduces a start timeout",
    );
}

/// The marker unit must be installed into a target that is actually reached.
/// `boot-complete.target` is not one: systemd leaves it to whoever is entitled
/// to decide what success means, so a unit installed INTO it is never in the
/// transaction to pull it in, and silently never runs. Requiring it from a
/// unit that multi-user.target pulls is what makes boot-manager that decider
/// wherever no boot loader has -- which is every loader but systemd-boot.
#[test]
fn report_booted_pulls_boot_complete_rather_than_installing_into_it() {
    let unit = parse("boot-manager-report-booted.service");
    assert!(
        !lists(&unit, "Install", "WantedBy", "boot-complete.target"),
        "boot-manager-report-booted.service: WantedBy=boot-complete.target never runs",
    );
    assert!(!values(&unit, "Install", "WantedBy").is_empty(), "not installable at all");
    assert!(lists(&unit, "Unit", "Requires", "boot-complete.target"));
    assert!(lists(&unit, "Unit", "After", "boot-complete.target"));
}

/// Started on demand by whatever installed a kernel. An [Install] section
/// would put it in a preset pass's hands and run it on boots that installed
/// nothing.
#[test]
fn update_unit_is_not_installable() {
    assert!(
        !parse("boot-manager-update.service").contains_key("Install"),
        "boot-manager-update.service: has an [Install] section; it is started on demand",
    );
}
