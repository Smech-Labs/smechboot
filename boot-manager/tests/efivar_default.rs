//! `EfiVarEntryDefault` outside a systemd-boot EFI environment.

use boot_manager::systemd_boot::{EfiVarEntryDefault, EntryDefault};
use boot_manager::Error;
mod common;
use common::TempDir;

/// A plain directory where efivarfs belongs is what a host that never loaded the
/// module looks like. `set` has to say so rather than run bootctl, whose failure
/// is an ordinary ESP error and fails the pass.
#[test]
fn set_without_an_efivarfs_mount_is_unavailable_not_an_esp_failure() {
    let dir = TempDir::new().unwrap();
    let mut d = EfiVarEntryDefault::default().with_efivars(dir.path());
    match d.set("abcd-7.2.5-stable.conf") {
        Err(Error::EfiVarsUnavailable(why)) => assert!(why.contains("not an efivarfs mount"), "{why}"),
        other => panic!("expected EfiVarsUnavailable, got {other:?}"),
    }
}

#[test]
fn a_missing_efivars_dir_is_unavailable() {
    let dir = TempDir::new().unwrap();
    let mut d = EfiVarEntryDefault::default().with_efivars(dir.path().join("absent"));
    assert!(matches!(d.set("abcd-7.2.5-stable.conf"), Err(Error::EfiVarsUnavailable(_))));
}

#[test]
fn get_without_efivarfs_reads_as_unset() {
    let dir = TempDir::new().unwrap();
    let d = EfiVarEntryDefault::default().with_efivars(dir.path());
    assert_eq!(d.get().unwrap(), None);
}
