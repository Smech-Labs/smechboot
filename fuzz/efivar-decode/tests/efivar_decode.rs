//! efivarfs bytes: decoding never panics, never yields an empty or NUL-bearing
//! string, and a string we encode the way firmware does decodes back to itself.

use boot_manager::systemd_boot::decode_efivar_string;

#[test]
fn efivar_decode() {
    bolero::check!().for_each(|input: &[u8]| {
        if let Some(s) = decode_efivar_string(input) {
            assert!(!s.is_empty() && !s.contains('\0'));
        }

        let Ok(s) = std::str::from_utf8(input) else { return };
        let s = s.split('\0').next().unwrap_or_default();
        let mut raw = vec![7, 0, 0, 0];
        raw.extend(s.encode_utf16().flat_map(u16::to_le_bytes));
        raw.extend([0, 0]);
        let want = (!s.is_empty()).then(|| s.to_string());
        assert_eq!(decode_efivar_string(&raw), want);
    });
}
