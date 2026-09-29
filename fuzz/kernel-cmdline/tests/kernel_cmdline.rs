//! /etc/kernel/cmdline becomes one `options` line: whatever the file holds, the
//! result is one line of single-space-separated arguments, and it is stable
//! when read again.

use boot_manager::config::parse_kernel_cmdline;

#[test]
fn kernel_cmdline() {
    bolero::check!().for_each(|input: &[u8]| {
        let Ok(text) = std::str::from_utf8(input) else { return };
        if let Some(c) = parse_kernel_cmdline(text) {
            assert!(!c.is_empty());
            assert!(!c.contains(['\n', '\r']), "{c:?}");
            assert_eq!(c, c.split_whitespace().collect::<Vec<_>>().join(" "));
            if !c.starts_with('#') {
                assert_eq!(parse_kernel_cmdline(&c).as_deref(), Some(c.as_str()));
            }
        }
    });
}
