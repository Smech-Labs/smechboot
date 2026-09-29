//! /etc/boot-manager.toml: never panic, and a config that parses is one an
//! update pass can act on.

#[test]
fn config_parse() {
    bolero::check!().for_each(|input: &[u8]| {
        let Ok(text) = std::str::from_utf8(input) else { return };
        if let Ok(cfg) = boot_manager::Config::parse(text) {
            assert!(!cfg.boot_root.as_os_str().is_empty());
            if cfg.initrd.tier == boot_manager::InitrdTier::Host {
                assert!(!cfg.initrd.template.is_empty());
            }
            if let Some(c) = &cfg.cmdline {
                assert!(!c.contains('\n'));
            }
        }
    });
}
