//! `EfiVarEntryDefault` outside a systemd-boot EFI environment.

use boot_manager::systemd_boot::{decode_efivar_string, EfiVarEntryDefault, EntryDefault};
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

const DEFAULT_VAR: &str = "LoaderEntryDefault-4a67b082-0a4c-41cf-b6c7-440b29bb8c4f";

fn efivar(s: &str) -> Vec<u8> {
    let mut raw = vec![0x07, 0, 0, 0];
    for u in s.encode_utf16() {
        raw.extend_from_slice(&u.to_le_bytes());
    }
    raw.extend_from_slice(&[0, 0]);
    raw
}

/// The decode every saved-default decision starts from: an off-by-one here
/// would read every real pick as unset (re-seeded) or foreign (ignored).
#[test]
fn get_reads_a_real_variable_layout() {
    let dir = TempDir::new().unwrap();
    std::fs::write(dir.path().join(DEFAULT_VAR), efivar("abcd-7.2.5-stable.conf")).unwrap();
    let d = EfiVarEntryDefault::default().with_efivars(dir.path());
    assert_eq!(d.get().unwrap().as_deref(), Some("abcd-7.2.5-stable.conf"));
}

#[test]
fn a_variable_with_no_value_is_unset() {
    for len in 0..=4 {
        assert_eq!(decode_efivar_string(&[7u8, 0, 0, 0][..len]), None, "{len} bytes");
    }
    assert_eq!(decode_efivar_string(&efivar("")), None);
}

#[test]
fn an_odd_trailing_byte_is_ignored() {
    let mut raw = efivar("abc");
    raw.truncate(raw.len() - 2);
    raw.push(b'x');
    assert_eq!(decode_efivar_string(&raw).as_deref(), Some("abc"));
}

#[test]
fn a_missing_terminator_keeps_the_whole_string() {
    let mut raw = efivar("abc");
    raw.truncate(raw.len() - 2);
    assert_eq!(decode_efivar_string(&raw).as_deref(), Some("abc"));
}

#[test]
fn an_embedded_nul_ends_the_string() {
    let mut raw = efivar("ab");
    raw.truncate(raw.len() - 2);
    raw.extend_from_slice(&[0, 0, b'c', 0, 0, 0]);
    assert_eq!(decode_efivar_string(&raw).as_deref(), Some("ab"));
}

#[test]
fn a_lone_surrogate_decodes_lossily_without_panicking() {
    let raw = [7, 0, 0, 0, 0x00, 0xd8, b'a', 0, 0, 0];
    assert_eq!(decode_efivar_string(&raw).as_deref(), Some("\u{fffd}a"));
}
