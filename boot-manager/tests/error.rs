//! Every error names the subsystem it came from, which is all a caller holding
//! only the string has to go on.

use boot_manager::Error;

#[test]
fn each_error_is_prefixed_with_its_subsystem() {
    for (e, want) in [
        (Error::Store("x".into()), "store: x"),
        (Error::Esp("x".into()), "esp: x"),
        (Error::EspFull("x".into()), "esp: full: x"),
        (Error::EfiVarsUnavailable("x".into()), "esp: EFI variables unavailable: x"),
        (Error::Initrd("x".into()), "initrd: x"),
        (Error::Journal("x".into()), "boot journal: x"),
    ] {
        assert_eq!(e.to_string(), want);
    }
}
