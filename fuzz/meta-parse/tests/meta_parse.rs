//! `.meta` sidecars come off /usr/lib/kernels: never panic, and whatever parses
//! must survive the cache's render-and-reparse unchanged.

#[test]
fn meta_parse() {
    bolero::check!().for_each(|input: &[u8]| {
        let Ok(text) = std::str::from_utf8(input) else { return };
        if let Ok((ktype, release)) = boot_manager::meta::parse(text) {
            let again = boot_manager::meta::parse(&boot_manager::meta::render(&ktype, release));
            assert_eq!(again, Ok((ktype, release)));
        }
    });
}
