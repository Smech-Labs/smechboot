//! `/var` boot journal backend: marker durability and running-kver sourcing.

use boot_manager::journal::BootJournal;
use boot_manager::var_journal::{RunningSource, VarJournal};

mod common;
use common::tempdir;

#[test]
fn report_booted_then_is_booted_ok() {
    let dir = tempdir().unwrap();
    let mut j = VarJournal::new(dir.path());

    assert!(!j.is_booted_ok("6.18.2-stable").unwrap());
    j.report_booted("6.18.2-stable").unwrap();
    assert!(j.is_booted_ok("6.18.2-stable").unwrap());
    // Unmarked kver stays false.
    assert!(!j.is_booted_ok("6.18.1-stable").unwrap());
    // Idempotent re-mark is fine.
    j.report_booted("6.18.2-stable").unwrap();
    assert!(j.is_booted_ok("6.18.2-stable").unwrap());
}

#[test]
fn running_kver_reads_proc_trimming_newline() {
    let dir = tempdir().unwrap();
    let osrelease = dir.path().join("osrelease");
    std::fs::write(&osrelease, "6.18.2-stable\n").unwrap();

    let j = VarJournal::new(dir.path()).with_running(RunningSource::Proc(osrelease));
    assert_eq!(j.running_kver().unwrap().as_deref(), Some("6.18.2-stable"));
}

#[test]
fn running_kver_is_none_when_source_missing_or_absent() {
    let dir = tempdir().unwrap();

    // Missing proc file -> None (caller must refuse GC).
    let missing = VarJournal::new(dir.path())
        .with_running(RunningSource::Proc(dir.path().join("does-not-exist")));
    assert_eq!(missing.running_kver().unwrap(), None);

    // An empty osrelease names no kernel.
    let osrelease = dir.path().join("osrelease");
    std::fs::write(&osrelease, "\n").unwrap();
    let empty = VarJournal::new(dir.path()).with_running(RunningSource::Proc(osrelease));
    assert_eq!(empty.running_kver().unwrap(), None);

    // Build-time/compose pass -> explicitly None.
    let absent = VarJournal::new(dir.path()).with_running(RunningSource::Absent);
    assert_eq!(absent.running_kver().unwrap(), None);

    // Fixed -> that kver.
    let fixed = VarJournal::new(dir.path()).with_running(RunningSource::Fixed("9.9.9-x".into()));
    assert_eq!(fixed.running_kver().unwrap().as_deref(), Some("9.9.9-x"));
}

#[test]
fn marker_persists_across_journal_instances() {
    let dir = tempdir().unwrap();
    {
        let mut j = VarJournal::new(dir.path());
        j.report_booted("6.18.0-lts").unwrap();
    }
    // A fresh instance (next boot / next `update`) still sees the marker.
    let j = VarJournal::new(dir.path());
    assert!(j.is_booted_ok("6.18.0-lts").unwrap());
}

#[test]
fn path_traversal_kvers_are_rejected() {
    let dir = tempdir().unwrap();
    let mut j = VarJournal::new(dir.path());

    for bad in ["", ".", "..", "../escape", "a/b"] {
        assert!(j.report_booted(bad).is_err(), "{bad:?} should be rejected");
        assert!(j.is_booted_ok(bad).is_err(), "{bad:?} should be rejected");
    }
}

#[test]
fn seeded_default_round_trips_and_survives_a_fresh_instance() {
    let dir = tempdir().unwrap();
    {
        let mut j = VarJournal::new(dir.path());
        // Never seeded: the manager must read this as "no record", not as a
        // kver, so a first pass can adopt whatever the firmware holds.
        assert_eq!(j.seeded_default().unwrap(), None);
        j.record_seeded_default("6.18.1-stable").unwrap();
        // Re-seeding replaces rather than accumulates.
        j.record_seeded_default("6.18.2-stable").unwrap();
    }
    let j = VarJournal::new(dir.path());
    assert_eq!(j.seeded_default().unwrap().as_deref(), Some("6.18.2-stable"));
}

#[test]
fn path_traversal_kvers_are_rejected_by_the_seed_record() {
    let dir = tempdir().unwrap();
    let mut j = VarJournal::new(dir.path());

    for bad in ["", ".", "..", "../escape", "a/b"] {
        assert!(j.record_seeded_default(bad).is_err(), "{bad:?} should be rejected");
    }
}
