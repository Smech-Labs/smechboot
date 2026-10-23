//! A LoaderEntryDefault value is firmware state anyone with root or the menu can
//! set: mapping it back to a kver never panics, an id we report as ours is one
//! of our token's, and every id we write for a valid kver reads back as ours.

use boot_manager::esp::{DefaultEntry, EspWriter};
use boot_manager::kernel::{valid_kver, Kernel};
use boot_manager::systemd_boot::{MemoryEntryDefault, SystemdBootConfig, SystemdBootEsp};

fn esp(current: Option<String>) -> SystemdBootEsp<MemoryEntryDefault> {
    let cfg = SystemdBootConfig {
        boot_root: "/nonexistent".into(),
        entry_token: "tok".into(),
        cmdline: String::new(),
        timeout: 0,
        logo_text: true,
        tries: 3,
        name: None,
    };
    SystemdBootEsp::new(cfg, MemoryEntryDefault { current, oneshot: None })
}

#[test]
fn entry_id() {
    bolero::check!().for_each(|input: &[u8]| {
        let Ok(s) = std::str::from_utf8(input) else { return };

        match esp(Some(s.to_string())).default_entry().unwrap() {
            DefaultEntry::Ours(_) => assert!(s.starts_with("tok-"), "{s:?}"),
            DefaultEntry::Foreign(id) => assert_eq!(id, s),
            DefaultEntry::Unset => panic!("a set value read as unset: {s:?}"),
        }

        if valid_kver(s).is_ok() {
            let mut e = esp(None);
            e.set_default(&Kernel::new(s, "t", 0)).unwrap();
            assert_eq!(e.default_entry().unwrap(), DefaultEntry::Ours(s.to_string()));
        }
    });
}
