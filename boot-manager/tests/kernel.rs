//! The kver guard every backend applies before a kver becomes a path, a mount
//! option or a boot-entry line.

use boot_manager::kernel::valid_kver;

#[test]
fn real_kvers_are_accepted() {
    for k in ["7.2.6-stable", "6.18.2-lts-6.18", "6.18.2+", "6.1.0-rc1~exp_2", "a"] {
        assert!(valid_kver(k).is_ok(), "{k:?}");
    }
}

#[test]
fn separators_and_whitespace_are_rejected() {
    for k in ["6.1,upperdir=/x", "6.1:/y", "6.1 x", "6.1\nx", "6.1\tx", "a/b", "a\0b", "", ".", ".."] {
        assert!(valid_kver(k).is_err(), "{k:?}");
    }
}

#[test]
fn an_overlong_kver_is_rejected() {
    assert!(valid_kver(&"a".repeat(255)).is_ok());
    assert!(valid_kver(&"a".repeat(256)).is_err());
}
